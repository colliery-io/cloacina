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

//! Rust client for `cloacina-server` (CLOACI-I-0113 / T-0646).
//!
//! Extracted from `cloacinactl`'s crate-private client so external services
//! consume the same surface the CLI does. DTOs come from
//! [`cloacina-api-types`] — the same crate the server's handlers build their
//! responses from, so request/response shapes cannot drift.
//!
//! ```no_run
//! # async fn demo() -> Result<(), cloacina_client::ClientError> {
//! use cloacina_client::ClientBuilder;
//!
//! let client = ClientBuilder::new("http://localhost:8080")
//!     .api_key("clk_...")
//!     .tenant("public")
//!     .build()?;
//!
//! let accepted = client
//!     .execute_workflow("my_workflow", serde_json::json!({"input": 42}))
//!     .await?;
//!
//! use futures_util::StreamExt;
//! let mut events = std::pin::pin!(client.follow_execution_events(&accepted.execution_id));
//! while let Some(event) = events.next().await {
//!     println!("{:?}", event?);
//! }
//! # Ok(())
//! # }
//! ```

mod error;
mod profile;
mod ws;

pub use cloacina_api_types as types;
pub use error::{ApiErrorDetail, ClientError};
pub use profile::resolve_api_key_scheme;
pub use ws::{DELIVERY_PROTOCOL_VERSION, DeliveryPush, SubscribeOptions};

use std::sync::Arc;
use std::time::Duration;

use reqwest::{Method, Response};
use serde::de::DeserializeOwned;
use serde_json::Value;

use cloacina_api_types::{
    AccumulatorStatus, AddTrustedKeyRequest, AgentInfo, AgentPoolInfo, AgentPoolSettings,
    BackfillDetail, BackfillSummary, CompilerStatus, CreateBackfillRequest, CreateInstanceRequest,
    CreateKeyRequest, CreateSecretRequest, CreateTenantRequest, DeclaredSurface, ExecuteRequest,
    ExecuteResponse, ExecutionDetail, ExecutionEventsResponse, ExecutionSummary,
    ExecutionTasksResponse, FireReactorRequest, FireReactorResponse, FireTriggerRequest,
    FireTriggerResponse, FleetScaleInfo, GraphStatus, InjectAccumulatorRequest,
    InjectAccumulatorResponse, KeyCreatedResponse, KeyInfo, KeyRevokedResponse, KeyRole,
    ListResponse, ReactorFire, ReactorFireTimeseries, ReactorStatus, RetryBackfillRequest,
    RotateSecretRequest, SecretDeletedResponse, SecretMetadataResponse, SetAgentLimitRequest,
    TaskOutputResponse, TenantAgentLimitInfo, TenantCreatedResponse, TenantListResponse,
    TenantRemovedResponse, TenantSettingsInfo, TenantSummary, TriggerDetailResponse,
    TriggerPauseResponse, TriggerScheduleSummary, TrustedKeyRevokedResponse, TrustedKeySummary,
    UpdateTenantSettingsRequest, WorkflowDeletedResponse, WorkflowDetail, WorkflowInstanceSummary,
    WorkflowPauseResponse, WorkflowSourceResponse, WorkflowSummary, WorkflowUploadedResponse,
    WorkflowVersionActivatedResponse, WorkflowVersionSummary, WsTicketResponse,
};

/// The release rules between a server and its clients (CLOACINA-T-1086).
pub use cloacina_api_types::version;

/// Called once, with the server's release, on the first answer that has the
/// header `x-cloacina-version` (CLOACINA-T-1086).
pub type ServerVersionHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Builder for [`Client`].
#[derive(Clone, Default)]
pub struct ClientBuilder {
    server: String,
    api_key: Option<String>,
    tenant: Option<String>,
    connect_timeout: Option<Duration>,
    timeout: Option<Duration>,
    user_agent: Option<String>,
    on_server_version: Option<ServerVersionHook>,
}

impl std::fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("server", &self.server)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("tenant", &self.tenant)
            .field("connect_timeout", &self.connect_timeout)
            .field("timeout", &self.timeout)
            .field("user_agent", &self.user_agent)
            .finish()
    }
}

impl ClientBuilder {
    /// Start a builder for the given server base URL
    /// (e.g. `http://localhost:8080`).
    pub fn new(server: impl Into<String>) -> Self {
        Self {
            server: server.into(),
            ..Default::default()
        }
    }

    /// Build from a `cloacinactl` profile in `~/.cloacina/config.toml`
    /// (or `home`/config.toml when `home` is given). Resolves `env:` and
    /// `file:` API-key schemes exactly like the CLI.
    pub fn from_cloacinactl_profile(
        home: Option<&std::path::Path>,
        profile: Option<&str>,
    ) -> Result<Self, ClientError> {
        profile::builder_from_profile(home, profile)
    }

    /// API key, sent as `Authorization: Bearer <key>` on every request.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Default tenant for tenant-scoped calls (defaults to `public` —
    /// the admin-schema tenant the server treats specially).
    pub fn tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = Some(tenant.into());
        self
    }

    /// Connect timeout (default 5s).
    pub fn connect_timeout(mut self, d: Duration) -> Self {
        self.connect_timeout = Some(d);
        self
    }

    /// Overall request timeout (default 30s).
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = Some(d);
        self
    }

    /// The `user-agent` of each request (default
    /// `cloacina-client/<version>`). CLOACINA-T-1086.
    pub fn user_agent(mut self, agent: impl Into<String>) -> Self {
        self.user_agent = Some(agent.into());
        self
    }

    /// Called once with the server's release, read from the header
    /// `x-cloacina-version` of the first answer that has it
    /// (CLOACINA-T-1086). `cloacinactl` warns there when the minor differs.
    pub fn on_server_version(mut self, hook: ServerVersionHook) -> Self {
        self.on_server_version = Some(hook);
        self
    }

    pub fn build(self) -> Result<Client, ClientError> {
        let api_key = self
            .api_key
            .ok_or_else(|| ClientError::Config("no API key configured".into()))?;
        // reqwest's wasm builder exposes neither timeout knob — the browser
        // owns connection/request timeouts there (CLOACI-T-0932).
        let user_agent = self
            .user_agent
            .clone()
            .unwrap_or_else(|| format!("cloacina-client/{}", env!("CARGO_PKG_VERSION")));
        #[cfg(not(target_arch = "wasm32"))]
        let http = reqwest::Client::builder()
            .connect_timeout(self.connect_timeout.unwrap_or(Duration::from_secs(5)))
            .timeout(self.timeout.unwrap_or(Duration::from_secs(30)))
            .user_agent(user_agent)
            .build()
            .map_err(ClientError::from_reqwest)?;
        #[cfg(target_arch = "wasm32")]
        let http = {
            // The browser sets the user agent.
            let _ = (&self.connect_timeout, &self.timeout, &user_agent);
            reqwest::Client::builder()
                .build()
                .map_err(ClientError::from_reqwest)?
        };
        Ok(Client {
            inner: Arc::new(ClientInner {
                server: self.server.trim_end_matches('/').to_string(),
                api_key,
                tenant: self.tenant,
                http,
                server_version: std::sync::OnceLock::new(),
                on_server_version: self.on_server_version,
            }),
        })
    }
}

struct ClientInner {
    server: String,
    api_key: String,
    tenant: Option<String>,
    http: reqwest::Client,
    /// CLOACINA-T-1086: the server's release, from the first answer with the
    /// header `x-cloacina-version`.
    server_version: std::sync::OnceLock<String>,
    on_server_version: Option<ServerVersionHook>,
}

/// Typed client for the cloacina-server REST API + delivery WebSocket.
/// Cheap to clone (everything behind one `Arc`).
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

impl Client {
    /// Server base URL this client talks to.
    pub fn server(&self) -> &str {
        &self.inner.server
    }

    /// Default tenant segment for tenant-scoped routes — `--tenant` value
    /// or `public`.
    pub fn tenant_segment(&self) -> &str {
        self.inner.tenant.as_deref().unwrap_or("public")
    }

    /// The server's release, once an answer has told it (CLOACINA-T-1086).
    pub fn server_version(&self) -> Option<&str> {
        self.inner.server_version.get().map(String::as_str)
    }

    /// Reads the header `x-cloacina-version` of an answer; the first one
    /// that has it is kept and given to the hook.
    fn observe(&self, response: Response) -> Response {
        if self.inner.server_version.get().is_none()
            && let Some(version) = response
                .headers()
                .get(cloacina_api_types::version::VERSION_HEADER)
                .and_then(|v| v.to_str().ok())
            && self.inner.server_version.set(version.to_string()).is_ok()
            && let Some(hook) = &self.inner.on_server_version
        {
            hook(version);
        }
        response
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.inner.server, path.trim_start_matches('/'))
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        // Tenant rides the URL path (`/tenants/{tenant}/...`), not a
        // header — auth is just the bearer token.
        self.inner
            .http
            .request(method, self.url(path))
            .bearer_auth(&self.inner.api_key)
    }

    async fn parse<T: DeserializeOwned>(response: Response) -> Result<T, ClientError> {
        let status = response.status().as_u16();
        if response.status().is_success() {
            return response
                .json::<T>()
                .await
                .map_err(ClientError::from_reqwest);
        }
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        Err(ClientError::from_status(status, body))
    }

    // ---- generic escape hatches (the surface cloacinactl's verb handlers
    // were built on; kept public so consumers can reach undocumented or
    // bleeding-edge routes) ----

    /// Typed GET of an arbitrary path.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        let response = self
            .request(Method::GET, path)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// Typed POST (JSON body) to an arbitrary path.
    pub async fn post_json<B: serde::Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ClientError> {
        let response = self
            .request(Method::POST, path)
            .json(body)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// Typed PUT (JSON body) to an arbitrary path.
    pub async fn put_json<B: serde::Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ClientError> {
        let response = self
            .request(Method::PUT, path)
            .json(body)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// PATCH a JSON body to an arbitrary path (CLOACINA-T-1123).
    pub async fn patch_json<B: serde::Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, ClientError> {
        let response = self
            .request(Method::PATCH, path)
            .json(body)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// DELETE an arbitrary path, discarding any response body.
    pub async fn delete_path(&self, path: &str) -> Result<(), ClientError> {
        let response = self
            .request(Method::DELETE, path)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        let status = response.status().as_u16();
        if response.status().is_success() {
            return Ok(());
        }
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        Err(ClientError::from_status(status, body))
    }

    fn tenant_of<'a>(&'a self, tenant: Option<&'a str>) -> &'a str {
        tenant.unwrap_or_else(|| self.tenant_segment())
    }

    // ---- operational ----

    pub async fn health(&self) -> Result<Value, ClientError> {
        self.get_json("/health").await
    }

    /// Raw readiness response — 503 is a meaningful state, not an error.
    pub async fn ready(&self) -> Result<(u16, Value), ClientError> {
        let response = self
            .request(Method::GET, "/ready")
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        let status = response.status().as_u16();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        Ok((status, body))
    }

    // ---- keys ----

    pub async fn create_key(
        &self,
        name: &str,
        role: KeyRole,
    ) -> Result<KeyCreatedResponse, ClientError> {
        self.post_json(
            "/v1/auth/keys",
            &CreateKeyRequest {
                name: name.to_string(),
                role,
                platform_admin: false,
                expires_at: None,
                max_priority: None,
            },
        )
        .await
    }

    /// Make a platform admin key: no tenant, role `admin`, the platform
    /// admin flag. Needs a platform admin key (CLOACINA-T-1065).
    pub async fn create_platform_admin_key(
        &self,
        name: &str,
    ) -> Result<KeyCreatedResponse, ClientError> {
        self.post_json(
            "/v1/auth/keys",
            &CreateKeyRequest {
                name: name.to_string(),
                role: KeyRole::Admin,
                platform_admin: true,
                expires_at: None,
                max_priority: None,
            },
        )
        .await
    }

    pub async fn list_keys(&self) -> Result<ListResponse<KeyInfo>, ClientError> {
        self.get_json("/v1/auth/keys").await
    }

    pub async fn revoke_key(&self, key_id: &str) -> Result<KeyRevokedResponse, ClientError> {
        let response = self
            .request(Method::DELETE, &format!("/v1/auth/keys/{key_id}"))
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    pub async fn create_tenant_key(
        &self,
        name: &str,
        role: KeyRole,
        tenant: Option<&str>,
    ) -> Result<KeyCreatedResponse, ClientError> {
        self.create_tenant_key_limited(name, role, tenant, None)
            .await
    }

    /// [`Self::create_tenant_key`] with the highest priority the key may set
    /// (CLOACINA-T-1123). `None`: the default of its role.
    pub async fn create_tenant_key_limited(
        &self,
        name: &str,
        role: KeyRole,
        tenant: Option<&str>,
        max_priority: Option<u8>,
    ) -> Result<KeyCreatedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/keys"),
            &CreateKeyRequest {
                name: name.to_string(),
                role,
                platform_admin: false,
                expires_at: None,
                max_priority,
            },
        )
        .await
    }

    /// Set or clear (`None`) the highest priority a key of one tenant may
    /// set (CLOACINA-T-1123).
    pub async fn update_tenant_key(
        &self,
        key_id: &str,
        max_priority: Option<u8>,
        tenant: Option<&str>,
    ) -> Result<KeyInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.patch_json(
            &format!("/v1/tenants/{t}/keys/{key_id}"),
            &cloacina_api_types::UpdateKeyRequest { max_priority },
        )
        .await
    }

    /// List the keys scoped to one tenant — tenant-admin self-service
    /// (CLOACI-T-0784).
    pub async fn list_tenant_keys(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<KeyInfo>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/keys")).await
    }

    /// Revoke a key owned by one tenant — tenant-admin self-service
    /// (CLOACI-T-0784). A cross-tenant or unknown id is reported as
    /// not-found.
    pub async fn revoke_tenant_key(
        &self,
        key_id: &str,
        tenant: Option<&str>,
    ) -> Result<KeyRevokedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        let response = self
            .request(Method::DELETE, &format!("/v1/tenants/{t}/keys/{key_id}"))
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// Mint a single-use, short-lived WebSocket ticket.
    pub async fn create_ws_ticket(&self) -> Result<WsTicketResponse, ClientError> {
        self.post_json("/v1/auth/ws-ticket", &Value::Null).await
    }

    // ---- session / local auth (CLOACI-T-0794/0796/0803) ----
    //
    // These DTOs live in `cloacina-server` (not the shared `cloacina-api-types`
    // contract crate), so the client returns the raw JSON `Value` — the same
    // escape-hatch shape `get_json`/`post_json` already expose for routes whose
    // typed DTO isn't on the wire-contract crate.

    /// Username/password login — returns a minted bearer key (the JSON body
    /// carries `key`, `tenant_id`, `role`, `expires_at`).
    pub async fn local_login(
        &self,
        username: &str,
        password: &str,
        tenant: Option<&str>,
    ) -> Result<Value, ClientError> {
        let body = serde_json::json!({
            "username": username,
            "password": password,
            "tenant": tenant,
        });
        self.post_json("/v1/auth/local/login", &body).await
    }

    /// Silently re-mint the caller's short-TTL key before it expires.
    pub async fn refresh(&self) -> Result<Value, ClientError> {
        self.post_json("/v1/auth/refresh", &Value::Null).await
    }

    /// Revoke the caller's key + forget any refresh session.
    pub async fn logout(&self) -> Result<Value, ClientError> {
        self.post_json("/v1/auth/logout", &Value::Null).await
    }

    /// The caller's own tenant + role + admin flag.
    pub async fn whoami(&self) -> Result<Value, ClientError> {
        self.get_json("/v1/auth/whoami").await
    }

    // ---- local accounts: tenant-admin management (CLOACI-T-0797) ----

    /// List a tenant's local accounts (never the password hash).
    pub async fn list_accounts(&self, tenant: Option<&str>) -> Result<Value, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/accounts")).await
    }

    /// Create a local account in a tenant.
    pub async fn create_account(
        &self,
        username: &str,
        password: &str,
        role: &str,
        tenant: Option<&str>,
    ) -> Result<Value, ClientError> {
        let t = self.tenant_of(tenant);
        let body = serde_json::json!({
            "username": username,
            "password": password,
            "role": role,
        });
        self.post_json(&format!("/v1/tenants/{t}/accounts"), &body)
            .await
    }

    /// Disable (not hard-delete) a local account, preserving history.
    pub async fn disable_account(
        &self,
        account_id: &str,
        tenant: Option<&str>,
    ) -> Result<Value, ClientError> {
        let t = self.tenant_of(tenant);
        let response = self
            .request(
                Method::DELETE,
                &format!("/v1/tenants/{t}/accounts/{account_id}"),
            )
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// Admin-reset a local account's password.
    pub async fn reset_password(
        &self,
        account_id: &str,
        password: &str,
        tenant: Option<&str>,
    ) -> Result<Value, ClientError> {
        let t = self.tenant_of(tenant);
        let body = serde_json::json!({ "password": password });
        self.post_json(
            &format!("/v1/tenants/{t}/accounts/{account_id}/password"),
            &body,
        )
        .await
    }

    // ---- tenants ----

    pub async fn create_tenant(
        &self,
        request: &CreateTenantRequest,
    ) -> Result<TenantCreatedResponse, ClientError> {
        self.post_json("/v1/tenants", request).await
    }

    pub async fn list_tenants(&self) -> Result<ListResponse<TenantSummary>, ClientError> {
        self.get_json("/v1/tenants").await
    }

    pub async fn remove_tenant(
        &self,
        schema_name: &str,
    ) -> Result<TenantRemovedResponse, ClientError> {
        let response = self
            .request(Method::DELETE, &format!("/v1/tenants/{schema_name}"))
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    // ---- audit record (CLOACINA-T-1024) ----

    /// Audit rows of every tenant and of platform actions, newest first
    /// (platform admin key). `query.tenant` narrows to one tenant. Pass a
    /// page's `next_cursor` as `query.cursor` to read the next page.
    pub async fn list_audit(
        &self,
        query: &cloacina_api_types::ListAuditQuery,
    ) -> Result<cloacina_api_types::AuditListResponse, ClientError> {
        let mut path = "/v1/audit".to_string();
        path.push_str(&Self::audit_query(query, true));
        self.get_json(&path).await
    }

    /// Audit rows of one tenant, newest first (tenant admin key). The tenant
    /// is the path's; `query.tenant` is not sent.
    pub async fn list_tenant_audit(
        &self,
        query: &cloacina_api_types::ListAuditQuery,
        tenant: Option<&str>,
    ) -> Result<cloacina_api_types::AuditListResponse, ClientError> {
        let t = self.tenant_of(tenant);
        let mut path = format!("/v1/tenants/{t}/audit");
        path.push_str(&Self::audit_query(query, false));
        self.get_json(&path).await
    }

    /// The query string of an audit list, each value percent-encoded.
    fn audit_query(query: &cloacina_api_types::ListAuditQuery, with_tenant: bool) -> String {
        let mut pairs: Vec<(&str, String)> = Vec::new();
        let text = [
            ("tenant", query.tenant.as_ref().filter(|_| with_tenant)),
            ("action", query.action.as_ref()),
            ("actor", query.actor.as_ref()),
            ("since", query.since.as_ref()),
            ("until", query.until.as_ref()),
        ];
        for (name, value) in text {
            if let Some(v) = value {
                pairs.push((name, urlencoding::encode(v).into_owned()));
            }
        }
        if let Some(l) = query.limit {
            pairs.push(("limit", l.to_string()));
        }
        if let Some(c) = query.cursor {
            pairs.push(("cursor", c.to_string()));
        }
        let mut out = String::new();
        for (i, (name, value)) in pairs.iter().enumerate() {
            out.push(if i == 0 { '?' } else { '&' });
            out.push_str(&format!("{name}={value}"));
        }
        out
    }

    // ---- secrets (CLOACI-I-0133 / T-0862) ----
    //
    // Reads return metadata only — never a plaintext or ciphertext value.

    /// List the tenant's secret metadata (names + timestamps, no values).
    pub async fn list_secrets(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<SecretMetadataResponse>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/secrets")).await
    }

    /// Create a secret from a `{field: value}` map. Returns metadata only.
    pub async fn create_secret(
        &self,
        request: &CreateSecretRequest,
        tenant: Option<&str>,
    ) -> Result<SecretMetadataResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/secrets"), request)
            .await
    }

    /// One secret's metadata. Never returns a value.
    pub async fn get_secret(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<SecretMetadataResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/secrets/{name}"))
            .await
    }

    /// Rotate a secret's field map in place. Returns metadata only.
    pub async fn rotate_secret(
        &self,
        name: &str,
        request: &RotateSecretRequest,
        tenant: Option<&str>,
    ) -> Result<SecretMetadataResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.put_json(&format!("/v1/tenants/{t}/secrets/{name}"), request)
            .await
    }

    /// Delete a secret.
    pub async fn delete_secret(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<SecretDeletedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        let response = self
            .request(Method::DELETE, &format!("/v1/tenants/{t}/secrets/{name}"))
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    // ---- trusted keys of package signing (CLOACINA-A-0018) ----
    //
    // The keys a tenant trusts. A tenant admin manages its own tenant's keys;
    // a platform admin names the tenant.

    /// List the tenant's trusted keys. A revoked key stays in the list.
    pub async fn list_trusted_keys(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<TrustedKeySummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/trusted-keys"))
            .await
    }

    /// Add an Ed25519 public key (PEM, or the raw key as hex) to the tenant's
    /// trusted keys.
    pub async fn add_trusted_key(
        &self,
        request: &AddTrustedKeyRequest,
        tenant: Option<&str>,
    ) -> Result<TrustedKeySummary, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/trusted-keys"), request)
            .await
    }

    /// Revoke a trusted key of the tenant, by its id.
    pub async fn revoke_trusted_key(
        &self,
        key_id: &str,
        tenant: Option<&str>,
    ) -> Result<TrustedKeyRevokedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        let response = self
            .request(
                Method::DELETE,
                &format!("/v1/tenants/{t}/trusted-keys/{key_id}"),
            )
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    // ---- workflows ----

    /// Upload a `.cloacina` package (multipart), with no signature. A server
    /// that requires signed packages refuses it (`signature_required`): use
    /// [`Self::upload_workflow_signed`].
    pub async fn upload_workflow(
        &self,
        package: Vec<u8>,
        tenant: Option<&str>,
    ) -> Result<WorkflowUploadedResponse, ClientError> {
        self.upload_workflow_with(package, None, tenant).await
    }

    /// Upload a `.cloacina` package with its detached signature
    /// (CLOACINA-A-0018). `signature` is the JSON text of the `.sig` file that
    /// `cloacinactl package pack --sign` writes: Ed25519 over the SHA-256 of
    /// the package. It goes to the server as the `signature` field of the
    /// upload. The private key is not part of it.
    pub async fn upload_workflow_signed(
        &self,
        package: Vec<u8>,
        signature: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowUploadedResponse, ClientError> {
        self.upload_workflow_with(package, Some(signature), tenant)
            .await
    }

    async fn upload_workflow_with(
        &self,
        package: Vec<u8>,
        signature: Option<&str>,
        tenant: Option<&str>,
    ) -> Result<WorkflowUploadedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        let part = reqwest::multipart::Part::bytes(package)
            .file_name("package.cloacina")
            .mime_str("application/octet-stream")
            .map_err(ClientError::from_reqwest)?;
        let mut form = reqwest::multipart::Form::new().part("file", part);
        if let Some(signature) = signature {
            form = form.text("signature", signature.to_string());
        }
        let response = self
            .request(Method::POST, &format!("/v1/tenants/{t}/workflows"))
            .multipart(form)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    pub async fn list_workflows(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<WorkflowSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows")).await
    }

    pub async fn get_workflow(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowDetail, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows/{name}"))
            .await
    }

    pub async fn delete_workflow(
        &self,
        name: &str,
        version: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowDeletedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        let response = self
            .request(
                Method::DELETE,
                &format!("/v1/tenants/{t}/workflows/{name}/{version}"),
            )
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// Every stored version of a package, newest upload first
    /// (CLOACINA-T-1018). `name` is the package name. `NotFound` when the
    /// package has no version.
    pub async fn list_workflow_versions(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<WorkflowVersionSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows/{name}/versions"))
            .await
    }

    /// Make an earlier built version of a package the active one, with no
    /// rebuild (CLOACINA-T-1018). `NotFound` for an unknown version,
    /// `Server` with status 409 for a version with no successful build.
    pub async fn activate_workflow_version(
        &self,
        name: &str,
        version: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowVersionActivatedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{name}/versions/{version}/activate"),
            &Value::Null,
        )
        .await
    }

    // ---- triggers ----

    pub async fn list_triggers(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<TriggerScheduleSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        let mut path = format!("/v1/tenants/{t}/triggers");
        let mut sep = '?';
        if let Some(l) = limit {
            path.push_str(&format!("{sep}limit={l}"));
            sep = '&';
        }
        if let Some(o) = offset {
            path.push_str(&format!("{sep}offset={o}"));
        }
        self.get_json(&path).await
    }

    pub async fn get_trigger(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<TriggerDetailResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/triggers/{name}"))
            .await
    }

    // ---- workflow instances (CLOACI-T-0894) ----

    /// Create a named, param-bound instance of a workflow. Omit `cron` on the
    /// request to create an unscheduled binding.
    pub async fn create_instance(
        &self,
        workflow: &str,
        request: &CreateInstanceRequest,
        tenant: Option<&str>,
    ) -> Result<WorkflowInstanceSummary, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{workflow}/instances"),
            request,
        )
        .await
    }

    pub async fn list_instances(
        &self,
        workflow: &str,
        limit: Option<i64>,
        offset: Option<i64>,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<WorkflowInstanceSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        let mut path = format!("/v1/tenants/{t}/workflows/{workflow}/instances");
        let mut sep = '?';
        if let Some(l) = limit {
            path.push_str(&format!("{sep}limit={l}"));
            sep = '&';
        }
        if let Some(o) = offset {
            path.push_str(&format!("{sep}offset={o}"));
        }
        self.get_json(&path).await
    }

    pub async fn get_instance(
        &self,
        workflow: &str,
        instance: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowInstanceSummary, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!(
            "/v1/tenants/{t}/workflows/{workflow}/instances/{instance}"
        ))
        .await
    }

    pub async fn delete_instance(
        &self,
        workflow: &str,
        instance: &str,
        tenant: Option<&str>,
    ) -> Result<(), ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_path(&format!(
            "/v1/tenants/{t}/workflows/{workflow}/instances/{instance}"
        ))
        .await
    }

    // ---- backfills (CLOACINA-T-1020) ----

    /// Create a backfill of a workflow: one run for each fire time of the
    /// cron expression from `start` to `end`, oldest first.
    pub async fn create_backfill(
        &self,
        workflow: &str,
        request: &CreateBackfillRequest,
        tenant: Option<&str>,
    ) -> Result<BackfillSummary, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{workflow}/backfills"),
            request,
        )
        .await
    }

    /// The backfills of a workflow, newest first, each with its progress.
    pub async fn list_backfills(
        &self,
        workflow: &str,
        limit: Option<i64>,
        offset: Option<i64>,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<BackfillSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        let mut path = format!("/v1/tenants/{t}/workflows/{workflow}/backfills");
        let mut sep = '?';
        if let Some(l) = limit {
            path.push_str(&format!("{sep}limit={l}"));
            sep = '&';
        }
        if let Some(o) = offset {
            path.push_str(&format!("{sep}offset={o}"));
        }
        self.get_json(&path).await
    }

    /// One backfill, with its progress and its failed intervals.
    pub async fn get_backfill(
        &self,
        workflow: &str,
        id: &str,
        tenant: Option<&str>,
    ) -> Result<BackfillDetail, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!(
            "/v1/tenants/{t}/workflows/{workflow}/backfills/{id}"
        ))
        .await
    }

    /// Stop a backfill: no new interval gets a run, active runs end on
    /// their own.
    pub async fn cancel_backfill(
        &self,
        workflow: &str,
        id: &str,
        tenant: Option<&str>,
    ) -> Result<BackfillSummary, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{workflow}/backfills/{id}/cancel"),
            &serde_json::json!({}),
        )
        .await
    }

    /// Create a new backfill from the failed intervals of backfill `id`.
    pub async fn retry_backfill(
        &self,
        workflow: &str,
        id: &str,
        request: &RetryBackfillRequest,
        tenant: Option<&str>,
    ) -> Result<BackfillSummary, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{workflow}/backfills/{id}/retry"),
            request,
        )
        .await
    }

    // ---- executions ----

    pub async fn execute_workflow(
        &self,
        name: &str,
        context: Value,
    ) -> Result<ExecuteResponse, ClientError> {
        self.execute_workflow_with_priority(name, context, None)
            .await
    }

    /// [`execute_workflow`](Self::execute_workflow) for a run that asks for
    /// a workflow priority: 0 (the highest) to 10. A priority above what
    /// the key may set is lowered, not refused: read `priority` and
    /// `priority_notice` of the answer.
    pub async fn execute_workflow_with_priority(
        &self,
        name: &str,
        context: Value,
        priority: Option<u8>,
    ) -> Result<ExecuteResponse, ClientError> {
        let t = self.tenant_segment();
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{name}/execute"),
            &ExecuteRequest {
                context: Some(context),
                priority,
            },
        )
        .await
    }

    pub async fn list_executions(
        &self,
        query: &cloacina_api_types::ListExecutionsQuery,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<ExecutionSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        let mut path = format!("/v1/tenants/{t}/executions");
        let mut sep = '?';
        let mut push = |k: &str, v: String| {
            path.push_str(&format!("{sep}{k}={v}"));
            sep = '&';
        };
        if let Some(s) = &query.status {
            push("status", urlencoding::encode(s).into_owned());
        }
        if let Some(w) = &query.workflow {
            push("workflow", urlencoding::encode(w).into_owned());
        }
        if let Some(l) = query.limit {
            push("limit", l.to_string());
        }
        if let Some(o) = query.offset {
            push("offset", o.to_string());
        }
        self.get_json(&path).await
    }

    pub async fn get_execution(
        &self,
        exec_id: &str,
        tenant: Option<&str>,
    ) -> Result<ExecutionDetail, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/executions/{exec_id}"))
            .await
    }

    /// Cancel a run (CLOACINA-T-1166): its waiting tasks never start and
    /// its running tasks are told to stop. A run that has ended is left as
    /// it is: the answer has `cancelled: false`.
    pub async fn cancel_execution(
        &self,
        exec_id: &str,
        tenant: Option<&str>,
    ) -> Result<cloacina_api_types::CancelExecutionResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/executions/{exec_id}/cancel"),
            &serde_json::json!({}),
        )
        .await
    }

    pub async fn get_execution_events(
        &self,
        exec_id: &str,
        tenant: Option<&str>,
    ) -> Result<ExecutionEventsResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/executions/{exec_id}/events"))
            .await
    }

    pub async fn get_execution_tasks(
        &self,
        tenant_id: &str,
        exec_id: &str,
    ) -> Result<ExecutionTasksResponse, ClientError> {
        self.get_json(&format!(
            "/v1/tenants/{tenant_id}/executions/{exec_id}/tasks"
        ))
        .await
    }

    /// The end of what each attempt of a task wrote on stdout and stderr
    /// (CLOACINA-T-1091), in attempt order; with `attempt`, of that attempt
    /// only. Empty for a task whose output was not kept.
    pub async fn get_task_output(
        &self,
        exec_id: &str,
        task_id: &str,
        attempt: Option<i32>,
        tenant: Option<&str>,
    ) -> Result<TaskOutputResponse, ClientError> {
        let t = self.tenant_of(tenant);
        let mut path = format!("/v1/tenants/{t}/executions/{exec_id}/tasks/{task_id}/output");
        if let Some(attempt) = attempt {
            path.push_str(&format!("?attempt={attempt}"));
        }
        self.get_json(&path).await
    }

    // ---- computation-graph health ----

    pub async fn list_accumulators(&self) -> Result<ListResponse<AccumulatorStatus>, ClientError> {
        self.get_json("/v1/health/accumulators").await
    }

    pub async fn list_graphs(&self) -> Result<ListResponse<GraphStatus>, ClientError> {
        self.get_json("/v1/health/graphs").await
    }

    pub async fn get_graph(&self, name: &str) -> Result<GraphStatus, ClientError> {
        self.get_json(&format!("/v1/health/graphs/{name}")).await
    }

    pub async fn list_reactors(&self) -> Result<ListResponse<ReactorStatus>, ClientError> {
        self.get_json("/v1/health/reactors").await
    }

    // ---- reactor operator controls (CLOACI-T-0772) ----

    pub async fn fire_reactor(
        &self,
        name: &str,
        request: &FireReactorRequest,
    ) -> Result<FireReactorResponse, ClientError> {
        self.post_json(&format!("/v1/health/reactors/{name}/fire"), request)
            .await
    }

    pub async fn list_reactor_fires(
        &self,
        name: &str,
    ) -> Result<ListResponse<ReactorFire>, ClientError> {
        self.get_json(&format!("/v1/health/reactors/{name}/fires"))
            .await
    }

    pub async fn reactor_fire_timeseries(
        &self,
        name: &str,
    ) -> Result<ReactorFireTimeseries, ClientError> {
        self.get_json(&format!("/v1/health/reactors/{name}/fires/timeseries"))
            .await
    }

    pub async fn reactor_interface(&self, name: &str) -> Result<DeclaredSurface, ClientError> {
        self.get_json(&format!("/v1/health/reactors/{name}/interface"))
            .await
    }

    pub async fn accumulator_interface(&self, name: &str) -> Result<DeclaredSurface, ClientError> {
        self.get_json(&format!("/v1/health/accumulators/{name}/interface"))
            .await
    }

    pub async fn inject_accumulator(
        &self,
        name: &str,
        request: &InjectAccumulatorRequest,
    ) -> Result<InjectAccumulatorResponse, ClientError> {
        self.post_json(&format!("/v1/health/accumulators/{name}/inject"), request)
            .await
    }

    // ---- workflow & trigger pause/resume + source (CLOACI-T-0772) ----

    pub async fn pause_workflow(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowPauseResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{name}/pause"),
            &Value::Null,
        )
        .await
    }

    pub async fn resume_workflow(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowPauseResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/workflows/{name}/resume"),
            &Value::Null,
        )
        .await
    }

    pub async fn get_workflow_source(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowSourceResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows/{name}/source"))
            .await
    }

    pub async fn pause_trigger(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<TriggerPauseResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/triggers/{name}/pause"),
            &Value::Null,
        )
        .await
    }

    /// Manually fire a trigger — fans out to every subscribed workflow
    /// (CLOACI-T-0777).
    pub async fn fire_trigger(
        &self,
        name: &str,
        request: &FireTriggerRequest,
        tenant: Option<&str>,
    ) -> Result<FireTriggerResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/triggers/{name}/fire"), request)
            .await
    }

    /// A trigger's declared pass-through interface — the union of its
    /// subscribers' declared params (CLOACI-T-0777).
    pub async fn trigger_interface(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<DeclaredSurface, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/triggers/{name}/interface"))
            .await
    }

    pub async fn resume_trigger(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<TriggerPauseResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/triggers/{name}/resume"),
            &Value::Null,
        )
        .await
    }

    // ---- fleet / compiler ----

    pub async fn list_agents(&self) -> Result<ListResponse<AgentInfo>, ClientError> {
        self.get_json("/v1/agents").await
    }

    pub async fn compiler_status(&self) -> Result<CompilerStatus, ClientError> {
        self.get_json("/v1/compiler/status").await
    }

    /// The packages of every tenant that need a new publish after a plugin
    /// interface change (platform admin key).
    pub async fn list_packages_needing_new_build(
        &self,
    ) -> Result<ListResponse<cloacina_api_types::PackageNeedingNewBuild>, ClientError> {
        self.get_json("/v1/packages/needs-new-build").await
    }

    // ---- agent pools ----

    /// List the tenant's agent pools. Every tenant has `default`.
    pub async fn list_pools(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<AgentPoolInfo>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/pools")).await
    }

    /// Get one agent pool.
    pub async fn get_pool(
        &self,
        pool: &str,
        tenant: Option<&str>,
    ) -> Result<AgentPoolInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/pools/{pool}"))
            .await
    }

    /// Create an agent pool, or replace its settings as a whole. Needs a
    /// platform-admin key.
    pub async fn put_pool(
        &self,
        pool: &str,
        settings: &AgentPoolSettings,
        tenant: Option<&str>,
    ) -> Result<AgentPoolInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.put_json(&format!("/v1/tenants/{t}/pools/{pool}"), settings)
            .await
    }

    /// Remove an agent pool (for `default`: clear its settings). The server
    /// answers 409 while the pool has agents. Needs a platform-admin key.
    pub async fn delete_pool(&self, pool: &str, tenant: Option<&str>) -> Result<(), ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_path(&format!("/v1/tenants/{t}/pools/{pool}"))
            .await
    }

    // ---- tenant fleet size and agent limit (CLOACINA-T-1287) ----

    /// The tenant's fleet size: the desired count, the live count and the
    /// limit.
    pub async fn get_fleet(&self, tenant: Option<&str>) -> Result<FleetScaleInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/fleet")).await
    }

    /// Raise the tenant's desired agent count by one. `Server` with status
    /// 409 (`at_capacity`) when the count is at the limit. Needs a tenant
    /// admin key.
    pub async fn provision_agent(
        &self,
        tenant: Option<&str>,
    ) -> Result<FleetScaleInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/fleet/provision"), &Value::Null)
            .await
    }

    /// Lower the tenant's desired agent count by one; it does not go below
    /// zero. Needs a tenant admin key.
    pub async fn deprovision_agent(
        &self,
        tenant: Option<&str>,
    ) -> Result<FleetScaleInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/fleet/deprovision"), &Value::Null)
            .await
    }

    /// The tenant's agent limit: the default, the tenant's exception if one
    /// is set, and the limit that applies.
    pub async fn get_tenant_limit(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantAgentLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/limits")).await
    }

    /// Set the tenant's agent limit, an exception to the default. Needs a
    /// platform admin key.
    pub async fn set_tenant_limit(
        &self,
        max_agents: u32,
        tenant: Option<&str>,
    ) -> Result<TenantAgentLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(
            &format!("/v1/tenants/{t}/limits"),
            &SetAgentLimitRequest { max_agents },
        )
        .await
    }

    /// Clear the tenant's agent limit; the default applies again. Needs a
    /// platform admin key.
    pub async fn clear_tenant_limit(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantAgentLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        let response = self
            .request(Method::DELETE, &format!("/v1/tenants/{t}/limits"))
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    // ---- tenant settings (CLOACINA-T-1372) ----

    /// The settings of the tenant. Needs the tenant's admin key or a
    /// platform admin key.
    pub async fn get_tenant_settings(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantSettingsInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/settings")).await
    }

    /// Set the settings that `update` gives; the others keep their value.
    /// Needs the tenant's admin key or a platform admin key.
    pub async fn update_tenant_settings(
        &self,
        update: &UpdateTenantSettingsRequest,
        tenant: Option<&str>,
    ) -> Result<TenantSettingsInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.patch_json(&format!("/v1/tenants/{t}/settings"), update)
            .await
    }

    // ---- WebSocket (substrate delivery) ----

    /// Subscribe to the substrate delivery stream for a recipient. Yields
    /// each push exactly once (dedup on row id), acking after yield;
    /// reconnects with exponential backoff. See [`ws::SubscribeOptions`].
    pub fn subscribe_delivery(
        &self,
        recipient: &str,
        options: SubscribeOptions,
    ) -> impl futures_util::Stream<Item = Result<DeliveryPush, ClientError>> + '_ + use<'_> {
        ws::subscribe_delivery(self.clone(), recipient.to_string(), options)
    }

    /// Stream the JSON events of one workflow execution — recipient
    /// convention `exec_events:<execution_id>`, the same stream
    /// `cloacinactl execution follow` renders.
    pub fn follow_execution_events(
        &self,
        execution_id: &str,
    ) -> impl futures_util::Stream<Item = Result<Value, ClientError>> + '_ + use<'_> {
        self.follow_execution_events_with(execution_id, SubscribeOptions::default())
    }

    /// [`follow_execution_events`](Self::follow_execution_events) with
    /// explicit subscription options (reconnect policy, backoff).
    pub fn follow_execution_events_with(
        &self,
        execution_id: &str,
        options: SubscribeOptions,
    ) -> impl futures_util::Stream<Item = Result<Value, ClientError>> + '_ + use<'_> {
        ws::follow_execution_events(self.clone(), execution_id.to_string(), options)
    }
}
