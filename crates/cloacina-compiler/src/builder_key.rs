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

//! Where the compiler gets the key that it signs its builds with
//! (CLOACINA-T-1779).
//!
//! - A build Job or a build container gets the key of its tenant from the
//!   server, in [`BUILDER_KEY_ENV`]. With no value it has no key.
//! - A compiler that runs all the time holds its own key. The operator gives
//!   it in [`BUILDER_KEY_ENV`], or the compiler makes one in its home folder at
//!   the first start. It writes only the public key to the database. It never
//!   gets `CLOACINA_SECRET_KEK`: the code of a package runs next to it, and
//!   could read the secrets of each tenant with that key.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use cloacina::database::Database;
use cloacina::security::{BUILDER_KEY_ENV, BuilderKey, BuilderKeyStore, tenant_org_id};
use tracing::{info, warn};

use crate::config::CompilerConfig;

/// The key in [`BUILDER_KEY_ENV`]. `None`: no value, or an empty one.
///
/// # Errors
///
/// Returns an error when the value is not a key. The error does not hold the value.
pub fn builder_key_from_env() -> Result<Option<BuilderKey>> {
    match std::env::var(BUILDER_KEY_ENV) {
        Ok(text) if !text.trim().is_empty() => BuilderKey::from_text(&text)
            .map(Some)
            .with_context(|| BUILDER_KEY_ENV.to_string()),
        Err(std::env::VarError::NotUnicode(_)) => {
            anyhow::bail!("{BUILDER_KEY_ENV} is not text")
        }
        _ => Ok(None),
    }
}

/// The key of a compiler that runs all the time: the one of its
/// environment, or the one of its home folder. The public key goes to the
/// database first, so that the builds verify. When that fails, or an operator revoked the key, the
/// compiler has no key, and the log says why.
pub(crate) async fn own_builder_key(
    config: &CompilerConfig,
    database: &Database,
) -> Option<BuilderKey> {
    let tenant = config.tenant_schema.as_deref().unwrap_or("public");
    let given = config.builder_key.as_ref();
    match registered_key(given, &config.home, tenant, &config.database_url, database).await {
        Ok(key) => {
            info!(tenant, fingerprint = %key.fingerprint(), "the builder key of this compiler");
            Some(key)
        }
        Err(e) => {
            warn!(
                tenant,
                "this compiler has no builder key, so its builds are not signed: {e:#}"
            );
            None
        }
    }
}

async fn registered_key(
    given: Option<&BuilderKey>,
    home: &Path,
    tenant: &str,
    database_url: &str,
    database: &Database,
) -> Result<BuilderKey> {
    let key = match given {
        Some(key) => key.clone(),
        None => key_of_home(home, tenant)?,
    };
    BuilderKeyStore::of_program(database_url, database)
        .await?
        .register_compiler_key(tenant_org_id(tenant), &key)
        .await?;
    Ok(key)
}

/// Reads the key of `tenant` in `home`, or makes it. Each tenant has its own
/// file, because no two tenants share a key.
fn key_of_home(home: &Path, tenant: &str) -> Result<BuilderKey> {
    let path = home.join(format!("builder-key-{tenant}"));
    if let Some(key) = read_key(&path)? {
        return Ok(key);
    }
    std::fs::create_dir_all(home).with_context(|| home.display().to_string())?;
    // A whole file under its name, or none: another compiler can start with
    // the same home.
    let mut file = tempfile::Builder::new()
        .prefix(".builder-key-")
        .tempfile_in(home)
        .with_context(|| home.display().to_string())?;
    file.write_all(BuilderKey::generate().to_secret_text().as_bytes())?;
    file.as_file().sync_all()?;
    if let Err(e) = file.persist_noclobber(&path)
        && e.error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(e.error).with_context(|| path.display().to_string());
    }
    read_key(&path)?.with_context(|| format!("{} is gone", path.display()))
}

fn read_key(path: &Path) -> Result<Option<BuilderKey>> {
    match std::fs::read_to_string(path) {
        Ok(text) => BuilderKey::from_text(&text)
            .map(Some)
            .with_context(|| path.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_keeps_one_key_for_each_tenant() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("new");
        let first = key_of_home(&dir, "public").unwrap();
        assert_eq!(
            key_of_home(&dir, "public").unwrap().public_key(),
            first.public_key()
        );
        assert_ne!(
            key_of_home(&dir, "acme").unwrap().public_key(),
            first.public_key()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(dir.join("builder-key-public")).unwrap();
            assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    /// A compiler on SQLite, with no server. After the start, the database trusts
    /// its own key or the given key. A revoked key gives no key.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_key_of_a_start_is_trusted_in_the_database() {
        use cloacina::dal::DAL;

        let home = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", home.path().join("test.db").display());
        let database = Database::new(&url, "", 1);
        database.run_migrations().await.unwrap();
        let start = async |given: Option<&BuilderKey>| {
            registered_key(given, home.path(), "public", &url, &database).await
        };
        let own = start(None).await.unwrap();
        assert_eq!(start(None).await.unwrap().public_key(), own.public_key());
        let given = BuilderKey::generate();
        let used = start(Some(&given)).await.unwrap();
        assert_eq!(used.public_key(), given.public_key());

        let (store, org) = (
            BuilderKeyStore::new(DAL::new(database.clone())),
            tenant_org_id("public"),
        );
        assert_eq!(
            store.trusted(org).await.unwrap(),
            [own.public_key(), given.public_key()]
        );
        let id = store.list(org).await.unwrap()[1].id;
        store.revoke(org, id).await.unwrap();
        let refused = format!("{:#}", start(Some(&given)).await.unwrap_err());
        assert!(refused.contains("is revoked"), "{refused}");
        assert!(!refused.contains(&given.to_secret_text()));
    }

    #[test]
    fn compilers_that_start_together_in_one_home_get_one_key() {
        let home = tempfile::tempdir().unwrap();
        let keys: Vec<[u8; 32]> = std::thread::scope(|s| {
            let starts: Vec<_> = (0..8)
                .map(|_| s.spawn(|| key_of_home(home.path(), "public").unwrap().public_key()))
                .collect();
            starts.into_iter().map(|t| t.join().unwrap()).collect()
        });
        assert!(keys.iter().all(|k| *k == keys[0]));
    }

    #[test]
    fn a_damaged_key_file_is_an_error_without_its_text() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("builder-key-public"), "not-a-key").unwrap();
        let error = format!("{:#}", key_of_home(home.path(), "public").unwrap_err());
        assert!(error.contains("builder-key-public"), "{error}");
        assert!(!error.contains("not-a-key"), "{error}");
    }
}
