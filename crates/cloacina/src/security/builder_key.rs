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

//! The builder keys of each tenant (CLOACINA-T-1779).
//!
//! A builder key is the Ed25519 key that a compiler signs its builds with.
//! Each tenant has its own. A signature does not name the tenant, so with one
//! key for all tenants, a copy of a build in a different tenant would verify.
//!
//! The keys are rows of `signing_keys`. The name of the row says what it is:
//!
//! - [`BuilderKeyKind::Current`]: the key that the server gives to the builds
//!   of the tenant. There is one. The server key (`CLOACINA_SECRET_KEK`)
//!   encrypts its private part, bound to the tenant.
//! - [`BuilderKeyKind::Former`]: a key that a change replaced. Only the public
//!   part stays, so that the builds that it signed still verify.
//! - [`BuilderKeyKind::Compiler`]: the public part of a key that a compiler
//!   holds itself. The server did not start that compiler and cannot give it
//!   a key.
//!
//! No log, error or `Debug` text holds a private key. They name a key by its
//! fingerprint.

use base64::Engine;
use diesel::prelude::*;
use ed25519_dalek::SigningKey;

use super::audit;
use crate::crypto::{
    compute_key_fingerprint, decrypt_bytes_bound, encrypt_bytes_bound, generate_signing_keypair,
};
use crate::dal::unified::DAL;
use crate::dal::unified::models::{NewUnifiedSigningKey, UnifiedSigningKey};
use crate::database::schema::unified::signing_keys;
use crate::database::universal_types::{UniversalBinary, UniversalTimestamp, UniversalUuid};
use crate::database::{Database, WriteTransaction};

/// The environment variable that gives a compiler its builder key: the
/// base64 of 32 bytes. It is not a command line argument, because other
/// processes can read the arguments of a process.
pub const BUILDER_KEY_ENV: &str = "CLOACINA_BUILDER_KEY";

/// The `key_name` of the current key. The table has a unique index on the
/// tenant and the name, so a tenant has at most one.
const CURRENT_NAME: &str = "cloacina:builder";
/// The start of the `key_name` of a former key. The fingerprint follows.
const FORMER_PREFIX: &str = "cloacina:builder-former:";
/// The start of the `key_name` of a key that a compiler holds. The
/// fingerprint follows.
const COMPILER_PREFIX: &str = "cloacina:builder-compiler:";

/// The associated data of the encrypted private key of a tenant. Do not change
/// it: a change makes each stored key unreadable.
fn associated_data(org_id: UniversalUuid) -> Vec<u8> {
    format!("cloacina:builder-key:v1:{}", org_id.0.hyphenated()).into_bytes()
}

/// Why an operation on builder keys failed. No message holds a private key.
#[derive(Debug, thiserror::Error)]
pub enum BuilderKeyError {
    /// The text is not a builder key.
    #[error("the builder key must be the base64 text of 32 bytes")]
    Invalid,
    /// The stored key does not open: the server key is a different one, or
    /// somebody changed the row.
    #[error(
        "the builder key {fingerprint} does not open with this CLOACINA_SECRET_KEK. \
         A start of the server or `cloacina-server builder-key rotate` makes a new one"
    )]
    Unreadable {
        /// The id of the row.
        id: UniversalUuid,
        /// The fingerprint of the public key.
        fingerprint: String,
    },
    /// The server key cannot encrypt: it does not have 32 bytes.
    #[error("the builder key cannot be encrypted: {0}")]
    Encryption(String),
    /// The tenant has no builder key with this id.
    #[error("this tenant has no builder key with the id {0}")]
    NotFound(UniversalUuid),
    /// No revoke of the current key: the next build would sign with a key that
    /// nobody trusts.
    #[error(
        "the key {0} is the current builder key. Change the key first, then revoke the old one"
    )]
    Current(UniversalUuid),
    /// An operator revoked this key. Nobody trusts a build that it signs.
    #[error("the builder key {0} is revoked")]
    Revoked(String),
    /// The database does not open.
    #[error("the database does not open: {0}")]
    Connection(String),
    /// A database operation failed.
    #[error("database error: {0}")]
    Database(#[from] diesel::result::Error),
}

/// A builder key, with its private part. Its `Debug` text shows only the
/// fingerprint.
#[derive(Clone)]
pub struct BuilderKey(SigningKey);

impl std::fmt::Debug for BuilderKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BuilderKey")
            .field(&self.fingerprint())
            .finish()
    }
}

impl BuilderKey {
    /// Makes a new key.
    pub fn generate() -> Self {
        let pair = generate_signing_keypair();
        let seed = pair.private_key.as_slice().try_into();
        Self(SigningKey::from_bytes(seed.expect("a seed has 32 bytes")))
    }

    /// Reads the key from the text that [`BUILDER_KEY_ENV`] holds.
    ///
    /// # Errors
    ///
    /// Returns `BuilderKeyError::Invalid` when `text` is not the base64 of 32 bytes.
    pub fn from_text(text: &str) -> Result<Self, BuilderKeyError> {
        let seed = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .map_err(|_| BuilderKeyError::Invalid)?;
        Self::from_seed(&seed).ok_or(BuilderKeyError::Invalid)
    }

    fn from_seed(seed: &[u8]) -> Option<Self> {
        Some(Self(SigningKey::from_bytes(seed.try_into().ok()?)))
    }

    /// The **private** key as text, for the environment of a build. Do not log
    /// it.
    pub fn to_secret_text(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.0.to_bytes())
    }

    /// The key that signs.
    pub fn signing_key(&self) -> &SigningKey {
        &self.0
    }

    /// The public key.
    pub fn public_key(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    /// The SHA-256 of the public key, as hex.
    pub fn fingerprint(&self) -> String {
        compute_key_fingerprint(&self.public_key())
    }
}

/// What a row of a builder key is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuilderKeyKind {
    /// The server gives this key to the builds of the tenant.
    Current,
    /// A change replaced this key. Its builds still verify.
    Former,
    /// A compiler that the server did not start holds this key.
    Compiler,
}

/// A builder key as the database lists it, with no private part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuilderKeyInfo {
    /// The id of the row.
    pub id: UniversalUuid,
    /// What the key is for.
    pub kind: BuilderKeyKind,
    /// The public key.
    pub public_key: Vec<u8>,
    /// The SHA-256 of the public key, as hex.
    pub fingerprint: String,
    /// The time of the first write of the key.
    pub created_at: UniversalTimestamp,
    /// When an operator revoked the key. `None`: the tenant trusts the key.
    pub revoked_at: Option<UniversalTimestamp>,
}

impl BuilderKeyInfo {
    /// `None` for a signing key that is not a builder key.
    fn from_row(row: UnifiedSigningKey) -> Option<Self> {
        let kind = match row.key_name.as_str() {
            CURRENT_NAME => BuilderKeyKind::Current,
            name if name.starts_with(FORMER_PREFIX) => BuilderKeyKind::Former,
            name if name.starts_with(COMPILER_PREFIX) => BuilderKeyKind::Compiler,
            _ => return None,
        };
        Some(Self {
            id: row.id,
            kind,
            public_key: row.public_key.into_inner(),
            fingerprint: row.key_fingerprint,
            created_at: row.created_at,
            revoked_at: row.revoked_at,
        })
    }
}

/// The builder keys in the database. On a server, give it the pool of the
/// admin user: `signing_keys` is a global table there.
#[derive(Clone)]
pub struct BuilderKeyStore {
    dal: DAL,
}

/// Run a query on either backend, with [`BuilderKeyError`] as the error.
macro_rules! run {
    ($self:ident, |$conn:ident| $body:expr_2021) => {{
        let result: Result<_, BuilderKeyError> =
            crate::interact_on_backend!($self.dal, |$conn| $body);
        result
    }};
}

/// The row of a new key.
fn new_row(
    org_id: UniversalUuid,
    name: String,
    public_key: [u8; 32],
    encrypted_private_key: Vec<u8>,
) -> NewUnifiedSigningKey {
    NewUnifiedSigningKey {
        id: UniversalUuid::new_v4(),
        org_id,
        key_name: name,
        encrypted_private_key: UniversalBinary::new(encrypted_private_key),
        public_key: UniversalBinary::new(public_key.to_vec()),
        key_fingerprint: compute_key_fingerprint(&public_key),
        created_at: UniversalTimestamp::now(),
    }
}

/// A new current key, encrypted for the tenant.
fn new_current(org_id: UniversalUuid, kek: &[u8]) -> Result<NewUnifiedSigningKey, BuilderKeyError> {
    let key = BuilderKey::generate();
    let encrypted = encrypt_bytes_bound(key.0.as_bytes(), kek, &associated_data(org_id))
        .map_err(|e| BuilderKeyError::Encryption(e.to_string()))?;
    Ok(new_row(
        org_id,
        CURRENT_NAME.to_string(),
        key.public_key(),
        encrypted,
    ))
}

/// Opens a stored key. It must be the private part of the public key of the
/// row, which is the one that the others trust.
fn open(row: &UnifiedSigningKey, kek: &[u8]) -> Result<BuilderKey, BuilderKeyError> {
    decrypt_bytes_bound(
        row.encrypted_private_key.as_slice(),
        kek,
        &associated_data(row.org_id),
    )
    .ok()
    .and_then(|seed| BuilderKey::from_seed(&seed))
    .filter(|key| key.public_key().as_slice() == row.public_key.as_slice())
    .ok_or_else(|| BuilderKeyError::Unreadable {
        id: row.id,
        fingerprint: row.key_fingerprint.clone(),
    })
}

/// The database with the keys of the tenants, for a program that the server did
/// not start, such as a compiler. It connects with `url`, and `own` is its
/// database handle. Next to a server, `signing_keys` and `trusted_keys` are
/// global tables, outside the schema of `own`.
///
/// # Errors
///
/// Returns an error when the database does not open.
pub async fn key_database(url: &str, own: &Database) -> Result<Database, BuilderKeyError> {
    #[cfg(feature = "postgres")]
    if own.backend() == crate::database::BackendType::Postgres {
        let schema = Some(crate::database::GLOBAL_SCHEMA);
        let global = Database::try_new_with_schema(url, "", 1, schema)
            .map_err(|e| BuilderKeyError::Connection(e.to_string()))?;
        let exists = global.tenant_schema_exists().await;
        if exists.map_err(BuilderKeyError::Connection)? == Some(true) {
            return Ok(global);
        }
    }
    let _ = url;
    Ok(own.clone())
}

impl BuilderKeyStore {
    /// Makes the store on the database of `dal`.
    pub fn new(dal: DAL) -> Self {
        Self { dal }
    }

    /// The current key of the tenant. It makes one when the tenant has none.
    /// Two servers that call it at the same time get the same key.
    ///
    /// # Errors
    ///
    /// Returns `BuilderKeyError::Unreadable` when the stored key does not open with
    /// `kek`. Returns `BuilderKeyError::Encryption` when `kek` does not have 32
    /// bytes. Returns an error when a database operation fails.
    pub async fn ensure(
        &self,
        org_id: UniversalUuid,
        kek: &[u8],
    ) -> Result<BuilderKey, BuilderKeyError> {
        if let Some(row) = self.current_row(org_id).await? {
            return open(&row, kek);
        }
        self.insert(org_id, new_current(org_id, kek)?).await?;
        // The key of the one that came first, when there were two.
        let row = self.current_row(org_id).await?;
        open(&row.ok_or(diesel::result::Error::NotFound)?, kek)
    }

    /// Like [`Self::ensure`], and it also replaces a stored key that does not
    /// open with `kek`. The second value is the fingerprint of the key that it
    /// replaced.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::ensure`].
    pub async fn ensure_readable(
        &self,
        org_id: UniversalUuid,
        kek: &[u8],
    ) -> Result<(BuilderKey, Option<String>), BuilderKeyError> {
        match self.ensure(org_id, kek).await {
            Err(BuilderKeyError::Unreadable { id, fingerprint }) => {
                self.replace(org_id, id, kek).await?;
                Ok((self.ensure(org_id, kek).await?, Some(fingerprint)))
            }
            key => Ok((key?, None)),
        }
    }

    /// Changes the current key of the tenant. The old key becomes a former key:
    /// its private part goes, and its builds still verify. The old key does not
    /// have to open with `kek`.
    ///
    /// # Errors
    ///
    /// Returns `BuilderKeyError::Encryption` when `kek` does not have 32 bytes.
    /// Returns an error when a database operation fails.
    pub async fn rotate(
        &self,
        org_id: UniversalUuid,
        kek: &[u8],
    ) -> Result<BuilderKey, BuilderKeyError> {
        if let Some(row) = self.current_row(org_id).await? {
            self.replace(org_id, row.id, kek).await?;
        }
        self.ensure(org_id, kek).await
    }

    /// Puts a new key in the place of the current key `old`. It changes nothing
    /// when `old` is not the current key any more: a different server was first.
    async fn replace(
        &self,
        org_id: UniversalUuid,
        old: UniversalUuid,
        kek: &[u8],
    ) -> Result<(), BuilderKeyError> {
        let new = new_current(org_id, kek)?;
        let (id, fingerprint) = (new.id, new.key_fingerprint.clone());
        let replaced = run!(self, |conn| conn.write_transaction(|tx| {
            let current = signing_keys::table
                .filter(signing_keys::id.eq(old))
                .filter(signing_keys::org_id.eq(org_id))
                .filter(signing_keys::key_name.eq(CURRENT_NAME));
            let Some(print) = current
                .select(signing_keys::key_fingerprint)
                .first::<String>(tx)
                .optional()?
            else {
                return Ok(false);
            };
            let moved = diesel::update(
                signing_keys::table
                    .filter(signing_keys::id.eq(old))
                    .filter(signing_keys::key_name.eq(CURRENT_NAME)),
            )
            .set((
                signing_keys::key_name.eq(format!("{FORMER_PREFIX}{print}")),
                signing_keys::encrypted_private_key.eq(UniversalBinary::new(Vec::new())),
            ))
            .execute(tx)?;
            if moved == 0 {
                return Ok(false);
            }
            diesel::insert_into(signing_keys::table)
                .values(&new)
                .execute(tx)?;
            Ok(true)
        }))?;
        if replaced {
            audit::log_signing_key_created(org_id, id, &fingerprint, CURRENT_NAME);
        }
        Ok(())
    }

    /// Writes the public part of a key that a compiler holds, so that its
    /// builds verify. It changes nothing when the tenant has the key already:
    /// after a second call, or for the key that the server holds.
    ///
    /// # Errors
    ///
    /// Returns `BuilderKeyError::Revoked` when an operator revoked this key.
    /// Returns an error when a database operation fails.
    pub async fn register_compiler_key(
        &self,
        org_id: UniversalUuid,
        key: &BuilderKey,
    ) -> Result<(), BuilderKeyError> {
        let fingerprint = key.fingerprint();
        // The server can have given this key to the compiler. Then the tenant
        // trusts it already, and a new row would only make the list longer.
        if self.is_trusted(org_id, &fingerprint).await? {
            return Ok(());
        }
        let row = new_row(
            org_id,
            format!("{COMPILER_PREFIX}{fingerprint}"),
            key.public_key(),
            Vec::new(),
        );
        self.insert(org_id, row).await?;
        // A revoke can come between the two.
        self.is_trusted(org_id, &fingerprint).await.map(drop)
    }

    /// `false` when the tenant does not have the key.
    async fn is_trusted(
        &self,
        org_id: UniversalUuid,
        fingerprint: &str,
    ) -> Result<bool, BuilderKeyError> {
        let mut keys = self.list(org_id).await?;
        keys.retain(|key| key.fingerprint == fingerprint);
        if keys.iter().any(|key| key.revoked_at.is_some()) {
            return Err(BuilderKeyError::Revoked(fingerprint.to_string()));
        }
        Ok(!keys.is_empty())
    }

    /// Each builder key of the tenant, the oldest first. The list includes the
    /// revoked keys.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn list(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Vec<BuilderKeyInfo>, BuilderKeyError> {
        let rows: Vec<UnifiedSigningKey> = run!(self, |conn| Ok(signing_keys::table
            .filter(signing_keys::org_id.eq(org_id))
            .order((signing_keys::created_at, signing_keys::id))
            .load(conn)?))?;
        Ok(rows
            .into_iter()
            .filter_map(BuilderKeyInfo::from_row)
            .collect())
    }

    /// The public keys that verify a build of the tenant. These are the current
    /// key, the former keys and the keys of its compilers, without the revoked
    /// ones.
    ///
    /// # Errors
    ///
    /// Returns an error when the query fails.
    pub async fn trusted(&self, org_id: UniversalUuid) -> Result<Vec<Vec<u8>>, BuilderKeyError> {
        Ok(self
            .list(org_id)
            .await?
            .into_iter()
            .filter(|key| key.revoked_at.is_none())
            .map(|key| key.public_key)
            .collect())
    }

    /// Revokes a former key or the key of a compiler. Its builds do not verify
    /// any more.
    ///
    /// # Errors
    ///
    /// Returns `BuilderKeyError::NotFound` when the tenant has no builder key with
    /// this id. Returns `BuilderKeyError::Current` for the current key. Returns an
    /// error when a database operation fails.
    pub async fn revoke(
        &self,
        org_id: UniversalUuid,
        id: UniversalUuid,
    ) -> Result<(), BuilderKeyError> {
        let key = self
            .list(org_id)
            .await?
            .into_iter()
            .find(|key| key.id == id)
            .ok_or(BuilderKeyError::NotFound(id))?;
        if key.kind == BuilderKeyKind::Current {
            return Err(BuilderKeyError::Current(id));
        }
        let now = UniversalTimestamp::now();
        let revoked = run!(self, |conn| Ok(diesel::update(
            signing_keys::table
                .filter(signing_keys::id.eq(id))
                .filter(signing_keys::revoked_at.is_null()),
        )
        .set(signing_keys::revoked_at.eq(Some(now)))
        .execute(conn)?))?;
        if revoked > 0 {
            audit::log_signing_key_revoked(org_id, id, &key.fingerprint, None);
        }
        Ok(())
    }

    async fn current_row(
        &self,
        org_id: UniversalUuid,
    ) -> Result<Option<UnifiedSigningKey>, BuilderKeyError> {
        run!(self, |conn| Ok(signing_keys::table
            .filter(signing_keys::org_id.eq(org_id))
            .filter(signing_keys::key_name.eq(CURRENT_NAME))
            .first(conn)
            .optional()?))
    }

    /// Inserts `row`, when the tenant has no row of that name.
    async fn insert(
        &self,
        org_id: UniversalUuid,
        row: NewUnifiedSigningKey,
    ) -> Result<(), BuilderKeyError> {
        let (id, name, fingerprint) = (row.id, row.key_name.clone(), row.key_fingerprint.clone());
        let inserted = run!(self, |conn| Ok(diesel::insert_into(signing_keys::table)
            .values(&row)
            .on_conflict((signing_keys::org_id, signing_keys::key_name))
            .do_nothing()
            .execute(conn)?))?;
        if inserted > 0 {
            audit::log_signing_key_created(org_id, id, &fingerprint, &name);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_of_a_key_gives_the_key_back() {
        let key = BuilderKey::generate();
        let read = BuilderKey::from_text(&format!("{}\n", key.to_secret_text())).unwrap();
        assert_eq!(read.public_key(), key.public_key());
    }

    /// An error names no part of the value.
    #[test]
    fn a_text_that_is_not_a_key_is_refused_without_its_value() {
        let short = base64::engine::general_purpose::STANDARD.encode([7u8; 31]);
        for text in ["", "not base64 !", &short] {
            let error = BuilderKey::from_text(text).unwrap_err();
            assert!(matches!(error, BuilderKeyError::Invalid));
            assert!(text.is_empty() || !format!("{error} {error:?}").contains(text));
        }
    }

    /// Each operation writes its audit event. No event, no error and no
    /// `Debug` text holds a private key, as base64 or as hex.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn no_log_error_or_debug_text_holds_a_private_key() {
        use super::audit::{capture, events};

        let store = BuilderKeyStore::new(DAL::new(crate::database::test_database().await));
        let (org, kek) = (UniversalUuid::new_v4(), [1u8; 32]);
        let (guard, log) = capture::start();
        let first = store.ensure(org, &kek).await.unwrap();
        let second = store.rotate(org, &kek).await.unwrap();
        let own = BuilderKey::generate();
        store.register_compiler_key(org, &own).await.unwrap();
        for key in store.list(org).await.unwrap() {
            if key.kind != BuilderKeyKind::Current {
                store.revoke(org, key.id).await.unwrap();
            }
        }
        let refused = store.register_compiler_key(org, &own).await.unwrap_err();
        let unreadable = store.ensure(org, &[2u8; 32]).await.unwrap_err();
        drop(guard);

        let log = log.text();
        for (event, count) in [
            (events::KEY_SIGNING_CREATED, 3),
            (events::KEY_SIGNING_REVOKED, 2),
        ] {
            assert_eq!(log.matches(event).count(), count, "{event}: {log}");
        }
        let text = format!("{log}{refused}{refused:?}{unreadable}{unreadable:?}{first:?}{own:?}");
        for key in [first, second, own] {
            assert!(text.contains(&key.fingerprint()));
            assert!(!text.contains(&key.to_secret_text()));
            assert!(!text.contains(&hex::encode(key.0.to_bytes())));
        }
    }

    /// The encryption binds the private part to its tenant. A row
    /// with the private part of a different tenant, or with a different public
    /// key, does not open.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_row_with_a_part_of_a_different_row_does_not_open() {
        let dal = DAL::new(crate::database::test_database().await);
        let store = BuilderKeyStore::new(dal);
        let (a, b, kek) = (UniversalUuid::new_v4(), UniversalUuid::new_v4(), [1u8; 32]);
        for org in [a, b] {
            store.ensure(org, &kek).await.unwrap();
        }
        let row_a = store.current_row(a).await.unwrap().unwrap();
        let row_b = store.current_row(b).await.unwrap().unwrap();
        let of_other_tenant = UnifiedSigningKey {
            org_id: b,
            ..row_a.clone()
        };
        let other_public_key = UnifiedSigningKey {
            public_key: row_b.public_key.clone(),
            ..row_a.clone()
        };
        for row in [of_other_tenant, other_public_key] {
            assert!(matches!(
                open(&row, &kek),
                Err(BuilderKeyError::Unreadable { .. })
            ));
        }
        open(&row_a, &kek).unwrap();
    }
}
