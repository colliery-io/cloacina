/*
 *  Copyright 2025-2026 Colliery Software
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

//! The API key check of a bearer request, with an LRU cache.
//!
//! Reads the `Authorization: Bearer <key>` header and hashes the key. Looks in
//! an LRU cache (30 s TTL) first, then in the DAL. The `guard` middleware
//! (`routes/authz.rs`) calls [`validate_token`] for each request. It puts the
//! [`AuthenticatedKey`] in the request extensions.

use lru::LruCache;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::warn;

use cloacina_service_dal::api_keys::ApiKeyInfo;

use crate::AppState;
use crate::routes::error::ApiError;
use cloacina_service_dal::ServiceDal;

/// The data of an authenticated key, in the request extensions.
#[derive(Clone, Debug)]
pub struct AuthenticatedKey {
    /// The id of the key row, a UUID.
    pub key_id: uuid::Uuid,
    /// The name of the key.
    pub name: String,
    /// The role of the key, such as `read` or `agent`.
    pub permissions: String,
    /// The tenant of the key. `None` for a key with no tenant.
    pub tenant_id: Option<String>,
    /// The platform admin flag of the key.
    pub is_admin: bool,
    /// The highest priority that the key can set (CLOACINA-T-1123). `None`: the
    /// default of its role.
    pub max_priority: Option<u8>,
    /// When the key expires. `None`: never.
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// For a renewed agent key, the first key of its line, which holds the agent
    /// (CLOACINA-T-1488, [`ApiKeyInfo::renewed_from`]). `None` for each other key.
    pub renewed_from: Option<uuid::Uuid>,
}

impl From<&ApiKeyInfo> for AuthenticatedKey {
    fn from(info: &ApiKeyInfo) -> Self {
        Self {
            key_id: info.id,
            name: info.name.clone(),
            permissions: info.permissions.clone(),
            tenant_id: info.tenant_id.clone(),
            is_admin: info.is_admin,
            max_priority: info.max_priority,
            expires_at: info.expires_at,
            renewed_from: info.renewed_from(),
        }
    }
}

/// A cache entry, with the time of its insert for the TTL.
struct CachedEntry {
    info: ApiKeyInfo,
    inserted_at: Instant,
}

/// An LRU cache of validated API key hashes, with a TTL.
pub struct KeyCache {
    cache: Mutex<LruCache<String, CachedEntry>>,
    ttl: Duration,
}

impl KeyCache {
    /// Makes a key cache.
    /// The default is 256 entries and a TTL of 30 seconds.
    pub fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            cache: Mutex::new(LruCache::new(
                NonZeroUsize::new(capacity).expect("cache capacity must be > 0"),
            )),
            ttl,
        }
    }

    /// Makes a cache with the default settings (256 entries, 30 s TTL).
    pub fn default_cache() -> Self {
        Self::new(256, Duration::from_secs(30))
    }

    /// Looks up a key hash. Returns `None` in three cases. The cache does not hold
    /// the hash, or the entry is older than the TTL. Or the key's own `expires_at`
    /// has passed (CLOACINA-T-1083). The cache drops an expired key. The next read
    /// goes to the database, which refuses the key.
    pub async fn get(&self, hash: &str) -> Option<ApiKeyInfo> {
        let mut cache = self.cache.lock().await;
        if let Some(entry) = cache.get(hash) {
            let key_expired = entry
                .info
                .expires_at
                .is_some_and(|at| at <= chrono::Utc::now());
            if entry.inserted_at.elapsed() < self.ttl && !key_expired {
                return Some(entry.info.clone());
            }
            // Expired — lazy eviction
            cache.pop(hash);
        }
        None
    }

    /// Puts a validated key in the cache.
    pub async fn insert(&self, hash: String, info: ApiKeyInfo) {
        let mut cache = self.cache.lock().await;
        cache.put(
            hash,
            CachedEntry {
                info,
                inserted_at: Instant::now(),
            },
        );
    }

    /// Removes all entries.
    pub async fn clear(&self) {
        let mut cache = self.cache.lock().await;
        cache.clear();
    }
}

/// The Postgres channel of the key revocation notice (CLOACINA-T-1095). A
/// server that revokes keys sends a notice on it. Each server clears its
/// [`KeyCache`] when a notice arrives. Thus a revoked key fails on each replica
/// at once, not only after the 30 s of the cache.
pub const KEY_REVOKED_CHANNEL: &str = "cloacina_api_keys_revoked";

/// Clears the key cache of this server, and tells the other servers to clear
/// theirs. Call it after a key revocation. An error means that the notice did
/// not go out. The other servers then refuse the keys after at most the TTL of
/// the cache.
///
/// # Errors
///
/// Returns the error text when the database connection or the `pg_notify`
/// query fails. The local cache is clear in both cases.
pub async fn announce_key_revocation(state: &AppState) -> Result<(), String> {
    announce_key_revocation_with(&state.database, &state.key_cache).await
}

/// [`announce_key_revocation`] for code that holds the database and the key
/// cache, but no [`AppState`]: the fleet actuator (CLOACINA-T-1083).
///
/// # Errors
///
/// Returns the error text when the database connection or the `pg_notify`
/// query fails. The function clears `key_cache` before it sends the notice.
pub async fn announce_key_revocation_with(
    database: &cloacina::database::Database,
    key_cache: &KeyCache,
) -> Result<(), String> {
    use diesel::RunQueryDsl;
    key_cache.clear().await;
    let conn = database
        .get_postgres_connection()
        .await
        .map_err(|e| format!("connection: {e}"))?;
    conn.interact(|conn| {
        diesel::sql_query("SELECT pg_notify($1, '')")
            .bind::<diesel::sql_types::Text, _>(KEY_REVOKED_CHANNEL)
            .execute(conn)
    })
    .await
    .map_err(|e| format!("interact: {e}"))?
    .map_err(|e| format!("notify: {e}"))?;
    Ok(())
}

/// [`announce_key_revocation`] after a key revocation, a logout or a refresh
/// (CLOACINA-T-1128). The database already marks the key as revoked. Thus a
/// notice that fails does not fail the request. The function logs the failure,
/// and the other servers refuse the key after at most the TTL of the cache.
pub async fn announce_key_revocation_or_warn(state: &AppState) {
    if let Err(e) = announce_key_revocation(state).await {
        warn!(error = %e, "key revocation notice not sent; other servers refuse the key within the cache TTL");
    }
}

/// The key revocation notice of the fleet actuator (CLOACINA-T-1083). The
/// actuator sends it after it revokes agent keys. The notice logs a send
/// failure. The database marks the keys as revoked, and the other servers
/// refuse them after at most the TTL of the cache.
pub struct DbKeyRevocationNotice {
    database: cloacina::database::Database,
    key_cache: std::sync::Arc<KeyCache>,
}

impl DbKeyRevocationNotice {
    /// Makes a notice that sends on `database` and clears `key_cache`.
    pub fn new(
        database: cloacina::database::Database,
        key_cache: std::sync::Arc<KeyCache>,
    ) -> Self {
        Self {
            database,
            key_cache,
        }
    }
}

#[async_trait::async_trait]
impl crate::actuator::KeyRevocationNotice for DbKeyRevocationNotice {
    async fn announce(&self) {
        if let Err(e) = announce_key_revocation_with(&self.database, &self.key_cache).await {
            warn!(error = %e, "agent key revocation notice not sent; other servers refuse the key within the cache TTL");
        }
    }
}

/// Listens for the key revocation notice, and clears `cache` on each notice.
/// It also clears the cache on each connect and reconnect of the listener,
/// because the listener can miss a notice. Runs until `shutdown` becomes
/// `true`.
#[cfg(feature = "postgres")]
pub fn spawn_key_revocation_listener(
    database_url: String,
    cache: std::sync::Arc<KeyCache>,
    shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let wake = cloacina::delivery::WakeHandle::new();
    tokio::spawn(cloacina::delivery::run_pg_listener(
        database_url,
        KEY_REVOKED_CHANNEL.to_string(),
        wake.clone(),
        shutdown.clone(),
    ));
    let mut shutdown = shutdown;
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = wake.notified() => cache.clear().await,
                res = shutdown.changed() => {
                    if res.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });
}

/// The error code of a key whose expiry has passed (CLOACINA-T-1083).
pub const KEY_EXPIRED_CODE: &str = "key_expired";

/// The 401 answer for a key whose expiry has passed.
pub fn key_expired_response() -> ApiError {
    ApiError::new(
        axum::http::StatusCode::UNAUTHORIZED,
        KEY_EXPIRED_CODE,
        "the API key has expired",
    )
}

/// Validates a bearer API key and returns the data of the authenticated key.
///
/// The HTTP middleware and the WebSocket handlers share this logic. It looks in
/// the LRU cache first, then in the DAL.
///
/// # Errors
///
/// Returns `ApiError` 401 when the key is unknown, revoked or expired. An
/// expired key gets the code `key_expired`. Returns 500 when the key lookup
/// fails.
// Cognitive complexity 28 (limit 25), 7 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn validate_token(state: &AppState, token: &str) -> Result<AuthenticatedKey, ApiError> {
    let hash = cloacina::security::api_keys::hash_api_key(token);

    // Check cache first (avoids DB hit)
    if let Some(info) = state.key_cache.get(&hash).await {
        return Ok(AuthenticatedKey::from(&info));
    }

    // Cache miss — check DB
    let dal = cloacina::dal::DAL::new(state.database.clone());
    match dal.api_keys().validate_hash(&hash).await {
        Ok(Some(info)) => {
            let auth = AuthenticatedKey::from(&info);
            state.key_cache.insert(hash, info).await;
            Ok(auth)
        }
        Ok(None) => {
            // CLOACINA-T-1083: a key past its expiry gets its own code, so
            // its holder knows to get a new key.
            if matches!(dal.api_keys().is_expired_hash(&hash).await, Ok(true)) {
                warn!("API key validation failed — expired key");
                return Err(key_expired_response());
            }
            warn!("API key validation failed — unknown or revoked key");
            // CLOACINA-T-0595 / API-06: canonical ApiError envelope.
            Err(ApiError::unauthorized("invalid or revoked API key"))
        }
        Err(e) => {
            warn!("API key validation error: {}", e);
            Err(ApiError::internal(
                "internal error during authentication".to_string(),
            ))
        }
    }
}

/// CLOACINA-T-0578: attaches `tenant_id`, `key_id` and `role` to the current
/// request span after authentication. Each `tracing::info!`, each `audit::log_*`
/// record and each OTLP span attribute under this request gets the values.
///
/// `request_id_middleware` must declare the fields first as
/// `tracing::field::Empty` on the span. A record of an unknown field does
/// nothing and gives no error (a known risk, named in the risk section of
/// CLOACINA-T-0578).
///
/// Field mapping:
/// - `key_id`: the UUID of the API key. Its cardinality is high, but not more
///   than the number of keys. It is not a Prometheus label.
/// - `tenant_id`: the tenant of the key. With no tenant, an admin key shows as
///   the `<admin>` sentinel, so the logs still show admin actions. Any other
///   key with no tenant shows as `<none>`.
/// - `role`: the `permissions` string (`admin` | `write` | `read` | `agent`).
///   A platform admin key (`is_admin = true`) keeps its own `permissions` value
///   here. The `<admin>` sentinel in `tenant_id` shows that it is an admin.
pub(crate) fn record_auth_span_fields(span: &tracing::Span, auth: &AuthenticatedKey) {
    span.record("key_id", tracing::field::display(&auth.key_id));
    match &auth.tenant_id {
        Some(t) => {
            span.record("tenant_id", tracing::field::display(t));
        }
        None if auth.is_admin => {
            span.record("tenant_id", "<admin>");
        }
        None => {
            span.record("tenant_id", "<none>");
        }
    }
    span.record("role", auth.permissions.as_str());
}

// ---------------------------------------------------------------------------
// Authorization helpers — used by handlers to enforce tenant and admin checks
// ---------------------------------------------------------------------------

impl AuthenticatedKey {
    /// Checks whether this key can access the resources of the given tenant.
    ///
    /// - An admin key (`is_admin=true`) can access each tenant. This includes the
    ///   `"public"` tenant.
    /// - A key of a tenant can access only its own tenant. CLOACINA-T-0817:
    ///   `"public"` is a real named tenant. Thus a `Some("public")` key accesses
    ///   `"public"` through the same-tenant rule below.
    /// - A key that is not an admin and has `tenant_id=None` accesses nothing. The
    ///   only valid `None` key is the bootstrap key, which is `is_admin` and returns
    ///   first. A `None` key that is not an admin does NOT get `"public"`. This
    ///   removed the old rule that `None` was the same as `public`, which mixed the
    ///   admin realm and the public tenant.
    pub fn can_access_tenant(&self, tenant_id: &str) -> bool {
        if self.is_admin {
            return true;
        }
        match &self.tenant_id {
            Some(key_tenant) => key_tenant == tenant_id,
            None => false,
        }
    }

    /// The 403 answer for a refused tenant.
    pub fn forbidden_response() -> ApiError {
        ApiError::forbidden("tenant_access_denied", "access denied for this tenant")
    }

    /// The 403 answer for an operation that only an admin can do.
    pub fn admin_required_response() -> ApiError {
        ApiError::forbidden("admin_required", "admin access required")
    }

    /// The 403 answer for a role that does not have the permission.
    pub fn insufficient_role_response() -> ApiError {
        ApiError::forbidden("insufficient_permissions", "insufficient permissions")
    }
}

// ---------------------------------------------------------------------------
// WebSocket ticket store — short-lived, single-use tickets for WS auth
// ---------------------------------------------------------------------------

use std::collections::HashMap;

/// The first key of the line of a renewed agent key (CLOACINA-T-1488). The
/// ticket row does not have it. After a failed read, the agent gets no socket
/// and tries again.
async fn renewed_from(
    dal: &cloacina::dal::DAL,
    ticket: &cloacina_service_dal::WsTicketAuth,
) -> Option<uuid::Uuid> {
    if ticket.permissions != "agent" {
        return None;
    }
    match dal.api_keys().get_key(ticket.key_id).await {
        Ok(key) => key.and_then(|k| k.renewed_from()),
        Err(e) => {
            warn!(error = %e, "ws-ticket: the agent key could not be read");
            None
        }
    }
}

/// A single-use WebSocket ticket with a time limit. With a ticket, a client
/// does not put a long-lived API key in a query parameter.
struct WsTicket {
    auth: AuthenticatedKey,
    expires_at: Instant,
}

/// The store of single-use WebSocket tickets.
///
/// **The store uses the database when it gets a `Database`** (CLOACINA-T-0916).
/// The tickets are in the `ws_tickets` table. Thus a ticket from one server
/// replica works on ANY replica, with no session affinity. The OIDC login flow
/// works the same way (CLOACINA-T-0801).
///
/// The DAL makes the single use an atomic compare
/// and set. Of many concurrent redeems, also from different replicas, exactly
/// one succeeds. A redeem occurs once per WS connect, so the database round
/// trip needs no fast path in memory.
///
/// Without a database (tests, one process), the store uses a map in memory.
/// The map has a size limit, so many `POST /auth/ws-ticket` calls with no
/// redeem cannot use all the memory. `issue()` removes expired tickets when it
/// runs. On the database path, the `issue` of the DAL removes expired rows.
pub struct WsTicketStore {
    db: Option<cloacina::database::Database>,
    tickets: Mutex<HashMap<String, WsTicket>>,
    ttl: Duration,
    max_capacity: usize,
}

impl WsTicketStore {
    /// A store in memory (one process, tests) with the given TTL.
    pub fn new(ttl: Duration) -> Self {
        Self {
            db: None,
            tickets: Mutex::new(HashMap::new()),
            ttl,
            max_capacity: 1024,
        }
    }

    /// A store in the database (safe with many replicas). CLOACINA-T-0916.
    pub fn with_db(db: cloacina::database::Database, ttl: Duration) -> Self {
        Self {
            db: Some(db),
            tickets: Mutex::new(HashMap::new()),
            ttl,
            max_capacity: 1024,
        }
    }

    /// Issues a ticket for the given authenticated key.
    /// Returns the ticket string (a UUID).
    pub async fn issue(&self, auth: AuthenticatedKey) -> String {
        if let Some(db) = &self.db {
            let dal = cloacina::dal::DAL::new(db.clone());
            match dal
                .ws_tickets()
                .issue(
                    cloacina_service_dal::WsTicketAuth {
                        key_id: auth.key_id,
                        name: auth.name.clone(),
                        permissions: auth.permissions.clone(),
                        tenant_id: auth.tenant_id.clone(),
                        is_admin: auth.is_admin,
                    },
                    self.ttl,
                )
                .await
            {
                Ok(ticket) => return ticket,
                Err(e) => {
                    // Fail closed: an unpersisted ticket must not be handed
                    // out (it would be unredeemable on other replicas). The
                    // fresh UUID below is unknown to every store, so the
                    // client's connect attempt fails cleanly with 401.
                    warn!("ws-ticket persist failed: {e}");
                    return uuid::Uuid::new_v4().to_string();
                }
            }
        }

        let ticket = uuid::Uuid::new_v4().to_string();
        let entry = WsTicket {
            auth,
            expires_at: Instant::now() + self.ttl,
        };
        let mut store = self.tickets.lock().await;

        // Evict expired tickets
        let now = Instant::now();
        store.retain(|_, v| v.expires_at > now);

        // If still at capacity, drop the oldest entry
        if store.len() >= self.max_capacity
            && let Some(oldest_key) = store
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
        {
            store.remove(&oldest_key);
        }

        store.insert(ticket.clone(), entry);
        ticket
    }

    /// Uses a ticket. Returns the authenticated key when the ticket is valid and
    /// not expired. The ticket is for one use: of many concurrent redeems, exactly
    /// one succeeds (on any replica, in database mode).
    pub async fn consume(&self, ticket: &str) -> Option<AuthenticatedKey> {
        if let Some(db) = &self.db {
            let dal = cloacina::dal::DAL::new(db.clone());
            return match dal.ws_tickets().redeem(ticket).await {
                Ok(Some(auth)) => Some(AuthenticatedKey {
                    renewed_from: renewed_from(&dal, &auth).await,
                    expires_at: None,
                    key_id: auth.key_id,
                    name: auth.name,
                    permissions: auth.permissions,
                    tenant_id: auth.tenant_id,
                    is_admin: auth.is_admin,
                    // A ticket opens a stream; a stream sets no priority.
                    max_priority: None,
                }),
                Ok(None) => None,
                Err(e) => {
                    warn!("ws-ticket redeem failed: {e}");
                    None
                }
            };
        }

        let mut store = self.tickets.lock().await;
        if let Some(entry) = store.remove(ticket)
            && entry.expires_at > Instant::now()
        {
            return Some(entry.auth);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_auth(name: &str) -> AuthenticatedKey {
        AuthenticatedKey {
            key_id: uuid::Uuid::new_v4(),
            name: name.to_string(),
            permissions: "read".to_string(),
            tenant_id: None,
            is_admin: false,
            max_priority: None,
            expires_at: None,
            renewed_from: None,
        }
    }

    fn cached_key(expires_at: Option<chrono::DateTime<chrono::Utc>>) -> ApiKeyInfo {
        ApiKeyInfo {
            id: uuid::Uuid::new_v4(),
            name: "k".to_string(),
            permissions: "agent".to_string(),
            created_at: chrono::Utc::now(),
            revoked: false,
            tenant_id: Some("acme".to_string()),
            is_admin: false,
            expires_at,
            issued_via: None,
            max_priority: None,
        }
    }

    /// CLOACINA-T-1083: the key cache drops a key whose expiry has passed, also
    /// in its 30 s. The next request reads the database, which refuses the key.
    #[tokio::test]
    async fn the_key_cache_drops_an_expired_key() {
        let cache = KeyCache::default_cache();
        let now = chrono::Utc::now();
        cache
            .insert(
                "expired".to_string(),
                cached_key(Some(now - chrono::Duration::seconds(1))),
            )
            .await;
        cache
            .insert(
                "valid".to_string(),
                cached_key(Some(now + chrono::Duration::days(1))),
            )
            .await;
        cache.insert("forever".to_string(), cached_key(None)).await;
        assert!(cache.get("expired").await.is_none());
        assert!(cache.get("valid").await.is_some());
        assert!(cache.get("forever").await.is_some());
        // Dropped, not only hidden.
        assert!(cache.cache.lock().await.peek("expired").is_none());
    }

    /// The answer to an expired key: 401 with the code `key_expired`.
    #[test]
    fn an_expired_key_is_answered_401_key_expired() {
        let e = key_expired_response();
        assert_eq!(e.status, axum::http::StatusCode::UNAUTHORIZED);
        assert_eq!(e.code, "key_expired");
    }

    #[tokio::test]
    async fn test_ticket_issue_and_consume() {
        let store = WsTicketStore::new(Duration::from_secs(60));
        let auth = make_auth("test-key");
        let ticket = store.issue(auth.clone()).await;

        let consumed = store.consume(&ticket).await;
        assert!(consumed.is_some(), "valid ticket should be consumed");
        assert_eq!(consumed.unwrap().name, "test-key");
    }

    #[tokio::test]
    async fn test_ticket_single_use() {
        let store = WsTicketStore::new(Duration::from_secs(60));
        let ticket = store.issue(make_auth("key")).await;

        let first = store.consume(&ticket).await;
        assert!(first.is_some(), "first consume should succeed");

        let second = store.consume(&ticket).await;
        assert!(second.is_none(), "second consume should fail (single-use)");
    }

    #[tokio::test]
    async fn test_ticket_invalid_rejected() {
        let store = WsTicketStore::new(Duration::from_secs(60));
        store.issue(make_auth("key")).await;

        let result = store.consume("not-a-real-ticket").await;
        assert!(result.is_none(), "invalid ticket should be rejected");
    }

    #[tokio::test]
    async fn test_ticket_expired_rejected() {
        let store = WsTicketStore::new(Duration::from_millis(1));
        let ticket = store.issue(make_auth("key")).await;

        tokio::time::sleep(Duration::from_millis(10)).await;

        let result = store.consume(&ticket).await;
        assert!(result.is_none(), "expired ticket should be rejected");
    }

    #[tokio::test]
    async fn test_ticket_store_bounded() {
        let store = WsTicketStore::new(Duration::from_secs(60));
        // Override max_capacity for testing
        let store = WsTicketStore {
            max_capacity: 3,
            ..store
        };

        // Issue 4 tickets — store should evict oldest when at capacity
        let _t1 = store.issue(make_auth("key1")).await;
        let _t2 = store.issue(make_auth("key2")).await;
        let _t3 = store.issue(make_auth("key3")).await;
        let t4 = store.issue(make_auth("key4")).await;

        // Store should have at most 3 entries
        let count = store.tickets.lock().await.len();
        assert!(
            count <= 3,
            "store should be bounded to max_capacity, got {}",
            count
        );

        // Most recent ticket should still be valid
        let result = store.consume(&t4).await;
        assert!(
            result.is_some(),
            "most recent ticket should survive eviction"
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0578: span field recording
    // -----------------------------------------------------------------------

    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct StringWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for StringWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for StringWriter {
        type Writer = StringWriter;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// Runs `f` under a `tracing` subscriber that declares the three CLOACINA-T-0578
    /// fields as Empty first. Then captures and returns the output of the
    /// subscriber. In `f`, the current span is the declared span. Thus the
    /// `record(...)` calls attach values.
    fn capture_under_request_span<F>(f: F) -> String
    where
        F: FnOnce(&tracing::Span),
    {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = StringWriter(buffer.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_writer(writer)
            .with_ansi(false)
            .with_target(false)
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!(
                "request",
                tenant_id = tracing::field::Empty,
                key_id = tracing::field::Empty,
                role = tracing::field::Empty,
            );
            let _guard = span.enter();
            f(&span);
            // Emit one event inside the span to force a subscriber flush
            // that includes the recorded fields.
            tracing::info!("span fields probe");
        });

        let bytes = buffer.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    fn make_auth_with(tenant: Option<&str>, is_admin: bool, permissions: &str) -> AuthenticatedKey {
        AuthenticatedKey {
            key_id: uuid::Uuid::new_v4(),
            name: "test".to_string(),
            permissions: permissions.to_string(),
            tenant_id: tenant.map(str::to_string),
            is_admin,
            max_priority: None,
            expires_at: None,
            renewed_from: None,
        }
    }

    #[test]
    fn record_auth_span_fields_tenant_scoped() {
        let auth = make_auth_with(Some("acme"), false, "write");
        let key_id_str = auth.key_id.to_string();
        let output = capture_under_request_span(|span| {
            record_auth_span_fields(span, &auth);
        });
        assert!(
            output.contains("tenant_id=\"acme\"") || output.contains("tenant_id=acme"),
            "expected tenant_id=acme in: {output}"
        );
        assert!(
            output.contains(&key_id_str),
            "expected key_id {key_id_str} in: {output}"
        );
        assert!(
            output.contains("role=\"write\"") || output.contains("role=write"),
            "expected role=write in: {output}"
        );
    }

    #[test]
    fn record_auth_span_fields_admin_sentinel() {
        let auth = make_auth_with(None, true, "admin");
        let output = capture_under_request_span(|span| {
            record_auth_span_fields(span, &auth);
        });
        // Admin god-mode without an explicit tenant renders the <admin>
        // sentinel so admin actions are still distinguishable in logs.
        assert!(
            output.contains("<admin>"),
            "expected <admin> sentinel in: {output}"
        );
        assert!(
            output.contains("role=\"admin\"") || output.contains("role=admin"),
            "expected role=admin in: {output}"
        );
    }

    #[test]
    fn record_auth_span_fields_no_tenant_no_admin() {
        // Global key (no tenant, not admin) — renders <none> sentinel.
        let auth = make_auth_with(None, false, "read");
        let output = capture_under_request_span(|span| {
            record_auth_span_fields(span, &auth);
        });
        assert!(
            output.contains("<none>"),
            "expected <none> sentinel in: {output}"
        );
    }

    #[test]
    fn record_auth_span_fields_unauth_request_leaves_empty() {
        // No call to record_auth_span_fields — fields stay Empty and
        // should not render with concrete values in the captured output.
        let output = capture_under_request_span(|_span| {
            // intentionally no recording
        });
        // Empty fields don't render as "field=<value>"; they're omitted
        // by the fmt subscriber. So the output should NOT contain a
        // populated tenant_id.
        assert!(
            !output.contains("tenant_id=\"") && !output.contains("tenant_id=ac"),
            "unauthenticated request must not show populated tenant_id: {output}"
        );
    }

    #[tokio::test]
    async fn test_ticket_store_evicts_expired_on_issue() {
        let store = WsTicketStore::new(Duration::from_millis(1));

        // Issue tickets that will expire
        store.issue(make_auth("expired1")).await;
        store.issue(make_auth("expired2")).await;

        tokio::time::sleep(Duration::from_millis(10)).await;

        // Issue a new ticket — should evict expired ones
        let store = WsTicketStore {
            db: None,
            tickets: store.tickets,
            ttl: Duration::from_secs(60), // new tickets get long TTL
            max_capacity: store.max_capacity,
        };
        let fresh = store.issue(make_auth("fresh")).await;

        // Only the fresh ticket should remain
        let count = store.tickets.lock().await.len();
        assert_eq!(count, 1, "expired tickets should be evicted on issue");

        let result = store.consume(&fresh).await;
        assert!(result.is_some(), "fresh ticket should be valid");
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0817: `can_access_tenant` after retiring the `None == public`
    // duality. "public" is a first-class named tenant; the admin/bootstrap
    // `None` key keeps god-mode; a non-admin `None` key reaches nothing.
    // -----------------------------------------------------------------------

    #[test]
    fn admin_key_can_access_public_and_any_tenant() {
        // The bootstrap/god key: tenant=None + is_admin.
        let god = make_auth_with(None, true, "admin");
        assert!(god.can_access_tenant("public"));
        assert!(god.can_access_tenant("acme"));
        assert!(god.can_access_tenant("anything-at-all"));
    }

    #[test]
    fn public_tenant_key_accesses_public_only() {
        let public_key = make_auth_with(Some("public"), false, "admin");
        assert!(
            public_key.can_access_tenant("public"),
            "a Some(\"public\") key reaches the public tenant via same-tenant"
        );
        assert!(
            !public_key.can_access_tenant("acme"),
            "the public tenant is isolated from named tenants"
        );
    }

    #[test]
    fn named_tenant_key_accesses_own_tenant_only() {
        let acme = make_auth_with(Some("acme"), false, "write");
        assert!(acme.can_access_tenant("acme"));
        assert!(!acme.can_access_tenant("public"));
        assert!(!acme.can_access_tenant("beta"));
    }

    #[test]
    fn non_admin_none_key_accesses_nothing() {
        // Retired behavior: a non-admin None key used to reach "public".
        let orphan = make_auth_with(None, false, "admin");
        assert!(
            !orphan.can_access_tenant("public"),
            "a non-admin None key must NOT implicitly reach the public tenant"
        );
        assert!(!orphan.can_access_tenant("acme"));
    }
}
