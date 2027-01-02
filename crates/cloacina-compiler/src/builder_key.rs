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
//! (CLOACINA-T-1779), and the keys of the authors whose packages it builds
//! (CLOACINA-T-1781).
//!
//! - A build Job or a build container gets the key of its tenant from the
//!   server, in [`BUILDER_KEY_ENV`]. With no value it has no key. It gets the
//!   author keys in [`AUTHOR_TRUST_ENV`], because its database role cannot read
//!   them.
//! - A compiler that runs all the time holds its own key. The operator gives
//!   it in [`BUILDER_KEY_ENV`] or in a file, or the compiler makes one in its
//!   home folder at the first start. It writes only the public key to the
//!   database. It never gets `CLOACINA_SECRET_KEK`: the code of a package runs
//!   next to it, and could read the secrets of each tenant with that key. It
//!   reads the author keys from the database at each check.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use cloacina::dal::DAL;
use cloacina::database::Database;
use cloacina::security::{
    AUTHOR_TRUST_ENV, AuthorTrust, BUILDER_KEY_ENV, BuilderKey, BuilderKeyStore, SecurityConfig,
    key_database, tenant_org_id,
};
use tracing::{info, warn};

use crate::config::{AuthorSource, BuilderKeySource, CompilerConfig};

/// The value of `name`. `None`: no value, or an empty one.
fn env_text(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(text) => Ok(Some(text).filter(|text| !text.trim().is_empty())),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!("{name} is not text"),
    }
}

/// The key in [`BUILDER_KEY_ENV`], or else the one in `file`. An empty file
/// means that the server has no key for the tenant.
///
/// # Errors
///
/// Returns an error when the value or the file is not a key, or when the file is
/// missing. The error does not hold the value.
pub fn given_builder_key(file: Option<&Path>) -> Result<BuilderKeySource> {
    if let Some(text) = env_text(BUILDER_KEY_ENV)? {
        let key = BuilderKey::from_text(&text).with_context(|| BUILDER_KEY_ENV.to_string())?;
        return Ok(BuilderKeySource::Given(Box::new(key)));
    }
    let Some(file) = file.filter(|file| !file.as_os_str().is_empty()) else {
        return Ok(BuilderKeySource::Unset);
    };
    let text = std::fs::read_to_string(file).with_context(|| file.display().to_string())?;
    if text.trim().is_empty() {
        return Ok(BuilderKeySource::NoKey);
    }
    let key = BuilderKey::from_text(&text).with_context(|| file.display().to_string())?;
    Ok(BuilderKeySource::Given(Box::new(key)))
}

/// The author keys in [`AUTHOR_TRUST_ENV`]. With no value, the compiler reads
/// them from the database, with the settings of `config`.
///
/// # Errors
///
/// Returns an error when the compiler cannot read the value.
pub fn author_source(config: SecurityConfig) -> Result<AuthorSource> {
    match env_text(AUTHOR_TRUST_ENV)? {
        Some(text) => AuthorTrust::from_text(&text)
            .map(AuthorSource::Given)
            .with_context(|| AUTHOR_TRUST_ENV.to_string()),
        None => Ok(AuthorSource::Database(config)),
    }
}

/// The keys that a compiler works with.
pub(crate) struct Keys {
    /// Who can sign a package.
    pub authors: AuthorTrust,
    /// Signs the builds. `None`: a build has no signature.
    pub builder: Option<BuilderKey>,
}

/// The keys of a build Job.
///
/// # Errors
///
/// Returns an error when the database does not open.
pub(crate) async fn job_keys(config: &CompilerConfig, database: &Database) -> Result<Keys> {
    let authors = match &config.authors {
        AuthorSource::Given(authors) => authors.clone(),
        AuthorSource::Database(security) => {
            let keys = key_database(&config.database_url, database).await?;
            AuthorTrust::of_tenant(tenant(config), keys, security)
        }
    };
    let builder = match &config.builder_key {
        BuilderKeySource::Given(key) => Some((**key).clone()),
        BuilderKeySource::Unset | BuilderKeySource::NoKey => None,
    };
    Ok(Keys { authors, builder })
}

/// The keys of a compiler that runs all the time. Its public key goes to the
/// database first, so that the builds verify. When that fails, or an operator
/// revoked the key, the compiler has no key, and the log says why.
///
/// # Errors
///
/// Returns an error when the database does not open. Returns an error when the
/// compiler requires signatures and has no key.
pub(crate) async fn service_keys(config: &CompilerConfig, database: &Database) -> Result<Keys> {
    let tenant = tenant(config);
    let store = key_database(&config.database_url, database).await?;
    let authors = job_keys(config, database).await?.authors;
    let registered = match &config.builder_key {
        BuilderKeySource::NoKey => Err(anyhow::anyhow!(
            "the server has no builder key for this tenant. Set CLOACINA_SECRET_KEK on the server"
        )),
        given => registered_key(given, &config.home, tenant, store).await,
    };
    let builder = match registered {
        Ok(key) => {
            info!(tenant, fingerprint = %key.fingerprint(), "the builder key of this compiler");
            Some(key)
        }
        Err(e) if authors.required => {
            return Err(
                e.context("--require-signatures needs a builder key, and this compiler has none")
            );
        }
        Err(e) => {
            warn!(
                tenant,
                "this compiler has no builder key, so its builds are not signed: {e:#}"
            );
            None
        }
    };
    Ok(Keys { authors, builder })
}

fn tenant(config: &CompilerConfig) -> &str {
    config.tenant_schema.as_deref().unwrap_or("public")
}

async fn registered_key(
    given: &BuilderKeySource,
    home: &Path,
    tenant: &str,
    keys: Database,
) -> Result<BuilderKey> {
    let key = match given {
        BuilderKeySource::Given(key) => (**key).clone(),
        _ => key_of_home(home, tenant)?,
    };
    BuilderKeyStore::new(DAL::new(keys))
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
        let home = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", home.path().join("test.db").display());
        let database = Database::new(&url, "", 1);
        database.run_migrations().await.unwrap();
        let start = async |given: &BuilderKeySource| {
            registered_key(given, home.path(), "public", database.clone()).await
        };
        let unset = BuilderKeySource::Unset;
        let own = start(&unset).await.unwrap();
        assert_eq!(start(&unset).await.unwrap().public_key(), own.public_key());
        let given = BuilderKey::generate();
        let source = BuilderKeySource::Given(Box::new(given.clone()));
        let used = start(&source).await.unwrap();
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
        let refused = format!("{:#}", start(&source).await.unwrap_err());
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

    /// The chart writes the key of the server to a file before the compiler
    /// starts. An empty file is a server with no key: no key from the home folder.
    #[test]
    fn a_key_file_gives_the_key_of_the_server() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("builder-key");
        assert!(given_builder_key(Some(&file)).is_err());
        std::fs::write(&file, "").unwrap();
        let empty = given_builder_key(Some(&file)).unwrap();
        assert!(matches!(empty, BuilderKeySource::NoKey));
        let key = BuilderKey::generate();
        std::fs::write(&file, key.to_secret_text()).unwrap();
        match given_builder_key(Some(&file)).unwrap() {
            BuilderKeySource::Given(given) => assert_eq!(given.public_key(), key.public_key()),
            other => panic!("{other:?}"),
        }
        let unset = given_builder_key(Some(Path::new(""))).unwrap();
        assert!(matches!(unset, BuilderKeySource::Unset));
    }

    /// A compiler that requires signatures does not start without a key. One
    /// that does not require them starts, and its builds have no signature.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn required_signatures_need_a_builder_key() {
        let home = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", home.path().join("test.db").display());
        let database = Database::new(&url, "", 1);
        database.run_migrations().await.unwrap();
        let mut config = crate::config::tests::config(home.path());
        config.database_url = url;
        config.builder_key = BuilderKeySource::NoKey;
        let keys = service_keys(&config, &database).await.unwrap();
        assert!(keys.builder.is_none() && !keys.authors.required);

        config.authors = AuthorSource::Database(SecurityConfig::require_signatures());
        let error = service_keys(&config, &database).await.err().unwrap();
        let error = format!("{error:#}");
        assert!(error.contains("--require-signatures"), "{error}");
        assert!(error.contains("CLOACINA_SECRET_KEK"), "{error}");

        config.builder_key = BuilderKeySource::Unset;
        let keys = service_keys(&config, &database).await.unwrap();
        assert!(keys.builder.is_some() && keys.authors.required);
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
