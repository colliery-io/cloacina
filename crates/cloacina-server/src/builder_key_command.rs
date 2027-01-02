/*
 *  Copyright 2027 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! `cloacina-server builder-key`: how an operator lists, changes and revokes
//! the builder keys of a tenant (CLOACINA-T-1779). It also gives the current key
//! to a compiler that runs all the time (CLOACINA-T-1781). It works on the
//! database, next to a server that runs. No route of the API does this work.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use uuid::Uuid;

use cloacina::UniversalUuid;
use cloacina::dal::unified::audit_events::{NewAuditEvent, OUTCOME_OK};
use cloacina::database::{Database, DatabaseAdmin, GLOBAL_SCHEMA};
use cloacina::security::{
    BuilderKeyInfo, BuilderKeyKind, BuilderKeyStore, SecretResolverConfigError,
    SecretStoreResolver, tenant_org_id,
};

/// The subcommands of `builder-key`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum BuilderKeyCommand {
    /// Print each builder key of a tenant: the id, the kind, the state, the
    /// time and the fingerprint. It prints no private key.
    List {
        /// The name of the tenant.
        #[arg(long)]
        tenant: String,
    },
    /// Make a new builder key for a tenant. The next build signs with it. The
    /// old key stays trusted, so the packages that have a build keep running.
    /// Needs the `CLOACINA_SECRET_KEK` of the server.
    Rotate {
        /// The name of the tenant.
        #[arg(long)]
        tenant: String,
    },
    /// Stop the trust in an old builder key or in the key of a compiler. The
    /// builds that it signed do not verify any more. The command
    /// refuses the current key: change that one first.
    Revoke {
        /// The name of the tenant.
        #[arg(long)]
        tenant: String,
        /// The id of the key, from `builder-key list`.
        #[arg(long)]
        key_id: Uuid,
    },
    /// Write the current builder key of a tenant to a file, for the
    /// `--builder-key-file` of a compiler that runs all the time. Only the user
    /// of the command can read the file. The command makes the key when the
    /// tenant has none. Without the `CLOACINA_SECRET_KEK` of the server, the
    /// tenant has no key, and the file is empty.
    Export {
        /// The name of the tenant.
        #[arg(long)]
        tenant: String,
        /// The file. The command replaces it.
        #[arg(long)]
        output: PathBuf,
        /// The seconds to try again, for a server that did not make its
        /// tables or the tenant yet. 0: one try.
        #[arg(long, default_value_t = 0)]
        wait_s: u64,
    },
}

/// The time between two tries of `export`.
const RETRY: Duration = Duration::from_secs(2);

impl BuilderKeyCommand {
    fn tenant(&self) -> &str {
        match self {
            Self::List { tenant }
            | Self::Rotate { tenant }
            | Self::Revoke { tenant, .. }
            | Self::Export { tenant, .. } => tenant,
        }
    }

    fn wait(&self) -> Duration {
        match self {
            Self::Export { wait_s, .. } => Duration::from_secs(*wait_s),
            _ => Duration::ZERO,
        }
    }
}

/// Runs `command` on the database `database_url` and gives the text to print.
///
/// # Errors
///
/// Returns an error when the database has no such tenant, or when the key is
/// not one of the tenant. Returns an error when `rotate` finds no valid
/// `CLOACINA_SECRET_KEK`, or when a database operation fails. Returns an error
/// when `export` cannot write its file.
pub async fn run(database_url: &str, command: &BuilderKeyCommand) -> Result<String> {
    let end = Instant::now() + command.wait();
    loop {
        match run_once(database_url, command).await {
            Err(e) if Instant::now() < end => {
                eprintln!("{e:#}. The next try is in {} s", RETRY.as_secs());
                tokio::time::sleep(RETRY).await;
            }
            end => return end,
        }
    }
}

async fn run_once(database_url: &str, command: &BuilderKeyCommand) -> Result<String> {
    let database = Database::try_new_with_schema(database_url, "cloacina", 1, None)
        .and_then(|db| db.with_search_path_head(GLOBAL_SCHEMA))
        .context("the database does not open")?;
    let tenant = command.tenant();
    anyhow::ensure!(
        DatabaseAdmin::new(database.clone())
            .is_migrated_tenant_schema(tenant)
            .await?,
        "the database has no tenant '{tenant}'"
    );
    let store = crate::builder_keys::store(&database);
    let org_id = tenant_org_id(tenant);
    match command {
        BuilderKeyCommand::List { .. } => list(&store, org_id).await,
        BuilderKeyCommand::Rotate { .. } => {
            let kek = SecretStoreResolver::kek_from_env()
                .context("the command needs the secrets key of the server")?;
            let fingerprint = store.rotate(org_id, &kek).await?.fingerprint();
            audit(&database, tenant, "builder_key.rotate", &fingerprint).await?;
            Ok(format!("new builder key: {fingerprint}"))
        }
        BuilderKeyCommand::Revoke { key_id, .. } => {
            store.revoke(org_id, UniversalUuid(*key_id)).await?;
            audit(&database, tenant, "builder_key.revoke", &key_id.to_string()).await?;
            Ok(format!("revoked: {key_id}"))
        }
        BuilderKeyCommand::Export { output, .. } => {
            let kek = match SecretStoreResolver::kek_from_env() {
                Ok(kek) => kek,
                Err(SecretResolverConfigError::MissingEnv(_)) => {
                    write_private(output, "")?;
                    return Ok(format!(
                        "no CLOACINA_SECRET_KEK, so the tenant has no builder key. {} is empty",
                        output.display()
                    ));
                }
                Err(e) => return Err(e.into()),
            };
            let key = store.ensure(org_id, &kek).await?;
            let fingerprint = key.fingerprint();
            write_private(output, &key.to_secret_text())?;
            audit(&database, tenant, "builder_key.export", &fingerprint).await?;
            Ok(format!("{}: builder key {fingerprint}", output.display()))
        }
    }
}

/// Writes `text` to `path`, a file that only this user can read. A reader
/// finds the whole text or the old file.
fn write_private(path: &Path, text: &str) -> Result<()> {
    let folder = match path.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    let write = || -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(text.as_bytes())?;
        file.persist(path)?;
        Ok(())
    };
    write().with_context(|| path.display().to_string())
}

/// Writes one row to the audit record. The command has no API key, so the actor
/// is `server`.
async fn audit(database: &Database, tenant: &str, action: &str, target: &str) -> Result<()> {
    cloacina::dal::DAL::new(database.clone())
        .audit_events()
        .insert(NewAuditEvent {
            tenant_id: Some(tenant.to_string()),
            actor_key_id: "server".to_string(),
            actor_key_name: "server".to_string(),
            actor_identity: None,
            action: action.to_string(),
            target_kind: "builder_key".to_string(),
            target: Some(target.to_string()),
            outcome: OUTCOME_OK.to_string(),
            detail: serde_json::json!({}),
        })
        .await
        .context("the change is made, but its audit row is not written")
}

async fn list(store: &BuilderKeyStore, org_id: UniversalUuid) -> Result<String> {
    let lines: Vec<String> = store.list(org_id).await?.iter().map(line).collect();
    Ok(if lines.is_empty() {
        "the tenant has no builder key".to_string()
    } else {
        lines.join("\n")
    })
}

fn line(key: &BuilderKeyInfo) -> String {
    let kind = match key.kind {
        BuilderKeyKind::Current => "current",
        BuilderKeyKind::Former => "former",
        BuilderKeyKind::Compiler => "compiler",
    };
    let state = match &key.revoked_at {
        None => "trusted".to_string(),
        Some(at) => format!("revoked {}", at.to_rfc3339()),
    };
    format!(
        "{}  {kind}  {state}  made {}  {}",
        key.id.0,
        key.created_at.to_rfc3339(),
        key.fingerprint
    )
}
