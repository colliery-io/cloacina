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
//! the builder keys of a tenant (CLOACINA-T-1779). It works on the database,
//! next to a server that runs. No route of the API does this work.

use anyhow::{Context, Result};
use uuid::Uuid;

use cloacina::UniversalUuid;
use cloacina::dal::unified::audit_events::{NewAuditEvent, OUTCOME_OK};
use cloacina::database::{Database, DatabaseAdmin, GLOBAL_SCHEMA};
use cloacina::security::{
    BuilderKeyInfo, BuilderKeyKind, BuilderKeyStore, SecretStoreResolver, tenant_org_id,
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
}

impl BuilderKeyCommand {
    fn tenant(&self) -> &str {
        match self {
            Self::List { tenant } | Self::Rotate { tenant } | Self::Revoke { tenant, .. } => tenant,
        }
    }
}

/// Runs `command` on the database `database_url` and gives the text to print.
///
/// # Errors
///
/// Returns an error when the database has no such tenant, or when the key is
/// not one of the tenant. Returns an error when `rotate` finds no valid
/// `CLOACINA_SECRET_KEK`, or when a database operation fails.
pub async fn run(database_url: &str, command: &BuilderKeyCommand) -> Result<String> {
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
    }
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
