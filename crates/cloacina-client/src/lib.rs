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

//! Rust client for `cloacina-server` (COLLIERY-I-0112 / CLOACINA-T-0646).
//!
//! This crate holds the client that was private to `cloacinactl`. External
//! services and the CLI now use the same client. The DTOs come from
//! [`cloacina-api-types`]. The handlers of the server make their responses
//! from the same crate, so the request and response shapes cannot drift.
//!
//! [`cloacina-api-types`]: <cloacina_api_types>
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

// CLOACINA-T-1585: CI fails on a public item with no doc, and on a
// function that returns `Result` with no `# Errors` section.
#![warn(missing_docs)]
#![warn(clippy::missing_errors_doc)]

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
    ExecuteResponse, ExecutionContextResponse, ExecutionDetail, ExecutionEventsResponse,
    ExecutionSummary, ExecutionTasksResponse, FireReactorRequest, FireReactorResponse,
    FireTriggerRequest, FireTriggerResponse, FleetScaleInfo, GraphStatus, InjectAccumulatorRequest,
    InjectAccumulatorResponse, KeyCreatedResponse, KeyInfo, KeyRevokedResponse, KeyRole,
    ListResponse, PackageSourceDeletedResponse, PackageSourceInfo, ReactorFire,
    ReactorFireTimeseries, ReactorStatus, RetryBackfillRequest, RotateSecretRequest,
    SecretDeletedResponse, SecretMetadataResponse, SetAgentLimitRequest, SetPackageSourceRequest,
    SetTenantPriorityLimitRequest, TaskOutputResponse, TenantAgentLimitInfo, TenantCreatedResponse,
    TenantListResponse, TenantPriorityLimitInfo, TenantRemovedResponse, TenantSettingsInfo,
    TenantSummary, TriggerDetailResponse, TriggerPauseResponse, TriggerScheduleSummary,
    TrustedKeyRevokedResponse, TrustedKeySummary, UpdateTenantSettingsRequest,
    WorkflowDeletedResponse, WorkflowDetail, WorkflowInstanceSummary, WorkflowPauseResponse,
    WorkflowSourceResponse, WorkflowSummary, WorkflowUploadedResponse,
    WorkflowVersionActivatedResponse, WorkflowVersionSummary, WsTicketResponse,
};

/// The release rules between a server and its clients (CLOACINA-T-1086).
pub use cloacina_api_types::version;

/// Called once, with the server's release, on the first answer that has the
/// header `x-cloacina-version` (CLOACINA-T-1086).
pub type ServerVersionHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Sets the options of a [`Client`] and makes it.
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
    /// Starts the options for the server at this base URL
    /// (e.g. `http://localhost:8080`).
    pub fn new(server: impl Into<String>) -> Self {
        Self {
            server: server.into(),
            ..Default::default()
        }
    }

    /// Reads the options from a `cloacinactl` profile in
    /// `~/.cloacina/config.toml`, or in `home`/config.toml when you give
    /// `home`. Resolves the `env:` and `file:` API key schemes as the CLI does.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Config` when it cannot find the home folder, or
    /// when it cannot read or parse `config.toml`.
    /// It also returns it when the call names no profile and the file has no
    /// `default_profile`, or when the file does not have the profile.
    /// An API key scheme that does not resolve gives the errors of
    /// `resolve_api_key_scheme`.
    pub fn from_cloacinactl_profile(
        home: Option<&std::path::Path>,
        profile: Option<&str>,
    ) -> Result<Self, ClientError> {
        profile::builder_from_profile(home, profile)
    }

    /// The API key. The client sends it as `Authorization: Bearer <key>` on
    /// each request.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// The default tenant of tenant-scoped calls. Not set: `public`, the
    /// tenant of the admin schema, which the server treats specially.
    pub fn tenant(mut self, tenant: impl Into<String>) -> Self {
        self.tenant = Some(tenant.into());
        self
    }

    /// The connect timeout (default 5s).
    pub fn connect_timeout(mut self, d: Duration) -> Self {
        self.connect_timeout = Some(d);
        self
    }

    /// The timeout of a full request (default 30s).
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

    /// Sets the hook that gets the server's release, once (CLOACINA-T-1086).
    /// The release comes from the header `x-cloacina-version` of the first
    /// answer that has it. `cloacinactl` warns in its hook when the minor
    /// release differs.
    pub fn on_server_version(mut self, hook: ServerVersionHook) -> Self {
        self.on_server_version = Some(hook);
        self
    }

    /// Makes the `Client` from these options. The options must have an API key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Config` when the options have no API key.
    /// Returns `ClientError::Transport` when `reqwest` cannot build the HTTP
    /// client.
    pub fn build(self) -> Result<Client, ClientError> {
        let api_key = self
            .api_key
            .ok_or_else(|| ClientError::Config("no API key configured".into()))?;
        // reqwest's wasm builder exposes neither timeout knob — the browser
        // owns connection/request timeouts there (CLOACINA-T-0932).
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

/// Typed client for the REST API and the delivery WebSocket of
/// cloacina-server. A clone is cheap: all the state is behind one `Arc`.
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

impl Client {
    /// The base URL of the server of this client.
    pub fn server(&self) -> &str {
        &self.inner.server
    }

    /// The default tenant segment of tenant-scoped routes: the tenant that
    /// the options set (`--tenant` in the CLI), or `public`.
    pub fn tenant_segment(&self) -> &str {
        self.inner.tenant.as_deref().unwrap_or("public")
    }

    /// The server's release, once an answer has told it (CLOACINA-T-1086).
    pub fn server_version(&self) -> Option<&str> {
        self.inner.server_version.get().map(String::as_str)
    }

    /// Reads the header `x-cloacina-version` of an answer. The client keeps
    /// the first value and gives it to the hook.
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

    /// Typed GET of any path.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        let response = self
            .request(Method::GET, path)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// Typed POST of a JSON body to any path.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Typed PUT of a JSON body to any path.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Typed PATCH of a JSON body to any path (CLOACINA-T-1123).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// DELETE of any path. The client ignores the body of a success response.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Typed DELETE of a path. The typed delete methods use it.
    async fn delete_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, ClientError> {
        let response = self
            .request(Method::DELETE, path)
            .send()
            .await
            .map(|r| self.observe(r))
            .map_err(ClientError::from_reqwest)?;
        Self::parse(response).await
    }

    /// `path` with the query `limit` and `offset`, each one only when given.
    /// The paged list methods use it.
    fn paged(mut path: String, limit: Option<i64>, offset: Option<i64>) -> String {
        let mut sep = '?';
        if let Some(l) = limit {
            path.push_str(&format!("{sep}limit={l}"));
            sep = '&';
        }
        if let Some(o) = offset {
            path.push_str(&format!("{sep}offset={o}"));
        }
        path
    }

    fn tenant_of<'a>(&'a self, tenant: Option<&'a str>) -> &'a str {
        tenant.unwrap_or_else(|| self.tenant_segment())
    }

    // ---- operational ----

    /// Calls `GET /health` and gives the JSON body as it is.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn health(&self) -> Result<Value, ClientError> {
        self.get_json("/health").await
    }

    /// The raw readiness response. A 503 is a state of the server, not an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` only when the request fails.
    /// Each status, 503 included, comes back in the `Ok` value.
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

    /// Makes an API key with this name and role (`POST /v1/auth/keys`).
    /// It sends no expiry, no priority limit, and no platform admin flag.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Makes a platform admin key: no tenant, role `admin`, the platform
    /// admin flag. Needs a platform admin key (CLOACINA-T-1065).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Lists the API keys (`GET /v1/auth/keys`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_keys(&self) -> Result<ListResponse<KeyInfo>, ClientError> {
        self.get_json("/v1/auth/keys").await
    }

    /// Revokes the API key with this id (`DELETE /v1/auth/keys/{key_id}`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn revoke_key(&self, key_id: &str) -> Result<KeyRevokedResponse, ClientError> {
        self.delete_json(&format!("/v1/auth/keys/{key_id}")).await
    }

    /// Makes an API key of one tenant with this name and role.
    /// It calls `create_tenant_key_limited` with no priority limit.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn create_tenant_key(
        &self,
        name: &str,
        role: KeyRole,
        tenant: Option<&str>,
    ) -> Result<KeyCreatedResponse, ClientError> {
        self.create_tenant_key_limited(name, role, tenant, None)
            .await
    }

    /// [`Self::create_tenant_key`] with the highest priority that the key may
    /// set (CLOACINA-T-1123). `None`: the default of its role.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Sets or clears (`None`) the highest priority that a key of one tenant
    /// may set (CLOACINA-T-1123).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Lists the keys of one tenant. A tenant admin key can do this
    /// (CLOACINA-T-0784).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_tenant_keys(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<KeyInfo>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/keys")).await
    }

    /// Revokes a key of one tenant. A tenant admin key can do this
    /// (CLOACINA-T-0784). For the id of a key of a different tenant, or an
    /// unknown id, the server answers not found.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn revoke_tenant_key(
        &self,
        key_id: &str,
        tenant: Option<&str>,
    ) -> Result<KeyRevokedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/keys/{key_id}"))
            .await
    }

    /// Makes a WebSocket ticket. The ticket works one time, for a short
    /// period.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn create_ws_ticket(&self) -> Result<WsTicketResponse, ClientError> {
        self.post_json("/v1/auth/ws-ticket", &Value::Null).await
    }

    // ---- session / local auth (CLOACINA-T-0794/0796/0803) ----
    //
    // These DTOs live in `cloacina-server` (not the shared `cloacina-api-types`
    // contract crate), so the client returns the raw JSON `Value` — the same
    // escape-hatch shape `get_json`/`post_json` already expose for routes whose
    // typed DTO isn't on the wire-contract crate.

    /// Logs in with a username and a password, and returns a new bearer key.
    /// The JSON body has `key`, `tenant_id`, `role` and `expires_at`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// The sign-in methods that the connect page of the UI shows, in the
    /// order of its tabs, and the tab that it opens on (CLOACINA-T-1522).
    /// Needs no key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn auth_methods(
        &self,
    ) -> Result<cloacina_api_types::AuthMethodsResponse, ClientError> {
        self.get_json("/v1/auth/methods").await
    }

    /// Gets a new short-TTL key for the caller before the current key expires.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn refresh(&self) -> Result<Value, ClientError> {
        self.post_json("/v1/auth/refresh", &Value::Null).await
    }

    /// Gets a new short-TTL key for each tenant of the caller's OIDC login:
    /// a list of `{key, tenant, role}`. The keys that the login held before
    /// stop.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn memberships(&self) -> Result<Value, ClientError> {
        self.post_json("/v1/auth/memberships", &Value::Null).await
    }

    /// Revokes the caller's key and ends its login. For an OIDC login, the
    /// key of each other tenant of the login stops too.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn logout(&self) -> Result<Value, ClientError> {
        self.post_json("/v1/auth/logout", &Value::Null).await
    }

    /// The tenant, the role and the admin flag of the caller.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn whoami(&self) -> Result<Value, ClientError> {
        self.get_json("/v1/auth/whoami").await
    }

    // ---- local accounts: tenant-admin management (CLOACINA-T-0797) ----

    /// Lists the local accounts of a tenant. The list never has the password
    /// hash.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_accounts(&self, tenant: Option<&str>) -> Result<Value, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/accounts")).await
    }

    /// Create a local account in a tenant.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Disables a local account. The server keeps the account and its
    /// history.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn disable_account(
        &self,
        account_id: &str,
        tenant: Option<&str>,
    ) -> Result<Value, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/accounts/{account_id}"))
            .await
    }

    /// Sets a new password on a local account, as an admin.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Creates a tenant (`POST /v1/tenants`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn create_tenant(
        &self,
        request: &CreateTenantRequest,
    ) -> Result<TenantCreatedResponse, ClientError> {
        self.post_json("/v1/tenants", request).await
    }

    /// Lists the tenants (`GET /v1/tenants`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_tenants(&self) -> Result<ListResponse<TenantSummary>, ClientError> {
        self.get_json("/v1/tenants").await
    }

    /// Removes the tenant with this schema name (`DELETE
    /// /v1/tenants/{schema_name}`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn remove_tenant(
        &self,
        schema_name: &str,
    ) -> Result<TenantRemovedResponse, ClientError> {
        self.delete_json(&format!("/v1/tenants/{schema_name}"))
            .await
    }

    // ---- audit record (CLOACINA-T-1024) ----

    /// Audit rows of every tenant and of platform actions, newest first
    /// (platform admin key). `query.tenant` narrows to one tenant. Pass a
    /// page's `next_cursor` as `query.cursor` to read the next page.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_audit(
        &self,
        query: &cloacina_api_types::ListAuditQuery,
    ) -> Result<cloacina_api_types::AuditListResponse, ClientError> {
        let mut path = "/v1/audit".to_string();
        path.push_str(&Self::audit_query(query, true));
        self.get_json(&path).await
    }

    /// Audit rows of one tenant, newest first (tenant admin key). The path
    /// names the tenant, so the client does not send `query.tenant`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    // ---- secrets (COLLIERY-I-0132 / CLOACINA-T-0862) ----
    //
    // Reads return metadata only — never a plaintext or ciphertext value.

    /// Lists the metadata of the tenant's secrets: names and timestamps, no
    /// values.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_secrets(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<SecretMetadataResponse>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/secrets")).await
    }

    /// Creates a secret from a `{field: value}` map. Returns the metadata only.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_secret(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<SecretMetadataResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/secrets/{name}"))
            .await
    }

    /// Replaces the field map of a secret. Returns the metadata only.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Deletes a secret.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn delete_secret(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<SecretDeletedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/secrets/{name}"))
            .await
    }

    // ---- trusted keys of package signing (CLOACINA-A-0018) ----
    //
    // The keys a tenant trusts. A tenant admin manages its own tenant's keys;
    // a platform admin names the tenant.

    /// Lists the tenant's trusted keys. A revoked key stays in the list.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_trusted_keys(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<TrustedKeySummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/trusted-keys"))
            .await
    }

    /// Adds an Ed25519 public key (PEM, or the raw key as hex) to the tenant's
    /// trusted keys.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn add_trusted_key(
        &self,
        request: &AddTrustedKeyRequest,
        tenant: Option<&str>,
    ) -> Result<TrustedKeySummary, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/trusted-keys"), request)
            .await
    }

    /// Revokes a trusted key of the tenant, by its id.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn revoke_trusted_key(
        &self,
        key_id: &str,
        tenant: Option<&str>,
    ) -> Result<TrustedKeyRevokedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/trusted-keys/{key_id}"))
            .await
    }

    // ---- workflows ----

    /// Uploads a `.cloacina` package (multipart), with no signature. A server
    /// that requires signed packages refuses it (`signature_required`). For
    /// that server, use [`Self::upload_workflow_signed`].
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn upload_workflow(
        &self,
        package: Vec<u8>,
        tenant: Option<&str>,
    ) -> Result<WorkflowUploadedResponse, ClientError> {
        self.upload_workflow_with(package, None, tenant).await
    }

    /// Uploads a `.cloacina` package with its detached signature
    /// (CLOACINA-A-0018). `signature` is the JSON text of the `.sig` file that
    /// `cloacinactl package pack --sign` writes: Ed25519 over the SHA-256 of
    /// the package. It goes to the server as the `signature` field of the
    /// upload. The private key is not part of it.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Lists the workflows of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_workflows(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<WorkflowSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows")).await
    }

    /// Lists the workflows of a tenant, with the packages that have no
    /// version in service (`include_unbuilt`). Each row has its `build_status`.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_workflows_with_unbuilt(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<WorkflowSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows?include_unbuilt=true"))
            .await
    }

    /// Gets one workflow of a tenant by name.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_workflow(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowDetail, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows/{name}"))
            .await
    }

    /// Deletes one version of a workflow of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn delete_workflow(
        &self,
        name: &str,
        version: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowDeletedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/workflows/{name}/{version}"))
            .await
    }

    /// Every stored version of a package, newest upload first
    /// (CLOACINA-T-1018). `name` is the package name. `NotFound` when the
    /// package has no version.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_workflow_versions(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<WorkflowVersionSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows/{name}/versions"))
            .await
    }

    /// The workflow detail of one version of a package, in service or not
    /// (CLOACINA-T-1576). `NotFound` when the package has no such version.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_workflow_version(
        &self,
        name: &str,
        version: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowDetail, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!(
            "/v1/tenants/{t}/workflows/{name}/versions/{version}"
        ))
        .await
    }

    /// Makes an earlier built version of a package the active one, with no
    /// new build (CLOACINA-T-1018). `NotFound` for an unknown version,
    /// `Server` with status 409 for a version with no successful build.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Lists one page of the trigger schedules of a tenant.
    /// The query has `limit` and `offset` only when you give them.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_triggers(
        &self,
        limit: Option<i64>,
        offset: Option<i64>,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<TriggerScheduleSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&Self::paged(
            format!("/v1/tenants/{t}/triggers"),
            limit,
            offset,
        ))
        .await
    }

    /// One schedule and its recent executions. `name` is a schedule id, which
    /// no other schedule shares, or a trigger name or workflow name.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_trigger(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<TriggerDetailResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/triggers/{name}"))
            .await
    }

    // ---- workflow instances (CLOACINA-T-0894) ----

    /// Creates a named instance of a workflow, with bound params. To create
    /// an instance with no schedule, omit `cron` on the request.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Lists one page of the instances of a workflow of a tenant.
    /// The query has `limit` and `offset` only when you give them.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_instances(
        &self,
        workflow: &str,
        limit: Option<i64>,
        offset: Option<i64>,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<WorkflowInstanceSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&Self::paged(
            format!("/v1/tenants/{t}/workflows/{workflow}/instances"),
            limit,
            offset,
        ))
        .await
    }

    /// Gets one instance of a workflow of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Deletes one instance of a workflow of a tenant.
    /// The client ignores the body of a success response.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Creates a backfill of a workflow: one execution for each fire time of
    /// the cron expression from `start` to `end`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_backfills(
        &self,
        workflow: &str,
        limit: Option<i64>,
        offset: Option<i64>,
        tenant: Option<&str>,
    ) -> Result<TenantListResponse<BackfillSummary>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&Self::paged(
            format!("/v1/tenants/{t}/workflows/{workflow}/backfills"),
            limit,
            offset,
        ))
        .await
    }

    /// One backfill, with its progress and its failed intervals.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Stops a backfill. No new interval gets an execution. The active
    /// executions continue until they end.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Creates a new backfill from the failed intervals of backfill `id`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Starts an execution of the workflow `name` with this context, in the
    /// default tenant.
    /// It asks for no priority.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn execute_workflow(
        &self,
        name: &str,
        context: Value,
    ) -> Result<ExecuteResponse, ClientError> {
        self.execute_workflow_with_priority(name, context, None)
            .await
    }

    /// [`execute_workflow`](Self::execute_workflow) for an execution that
    /// asks for a workflow priority: 0 (the highest) to 10. The server lowers
    /// a priority above the limit of the key and does not refuse it. Read
    /// `priority` and `priority_notice` of the answer.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Lists the executions of a tenant.
    /// Each field of `query` that has a value goes into the query string.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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
        if let Some(p) = &query.id_prefix {
            push("id_prefix", urlencoding::encode(p).into_owned());
        }
        if let Some(s) = &query.since {
            push("since", urlencoding::encode(s).into_owned());
        }
        if let Some(u) = &query.until {
            push("until", urlencoding::encode(u).into_owned());
        }
        if let Some(w) = query.waiting {
            push("waiting", w.to_string());
        }
        self.get_json(&path).await
    }

    /// Gets one execution of a tenant by id.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_execution(
        &self,
        exec_id: &str,
        tenant: Option<&str>,
    ) -> Result<ExecutionDetail, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/executions/{exec_id}"))
            .await
    }

    /// Cancels an execution (CLOACINA-T-1166). Its tasks that wait never
    /// start, and the server tells its tasks that run to stop. The server
    /// does not change an execution that has ended: the answer has
    /// `cancelled: false`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Gets the events of one execution of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_execution_events(
        &self,
        exec_id: &str,
        tenant: Option<&str>,
    ) -> Result<ExecutionEventsResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/executions/{exec_id}/events"))
            .await
    }

    /// Gets the tasks of one execution. `tenant_id` is the tenant of the route.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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
    /// only. Empty when the server did not keep the output of the task.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// The context values of an execution and the context that each task
    /// returned (CLOACINA-T-1507). The server redacts secret values and
    /// gives no values for a context over its cap.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_execution_context(
        &self,
        exec_id: &str,
        tenant: Option<&str>,
    ) -> Result<ExecutionContextResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/executions/{exec_id}/context"))
            .await
    }

    // ---- computation-graph health ----

    /// Lists the status of each accumulator (`GET /v1/health/accumulators`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_accumulators(&self) -> Result<ListResponse<AccumulatorStatus>, ClientError> {
        self.get_json("/v1/health/accumulators").await
    }

    /// Lists the status of each graph (`GET /v1/health/graphs`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_graphs(&self) -> Result<ListResponse<GraphStatus>, ClientError> {
        self.get_json("/v1/health/graphs").await
    }

    /// Gets the status of the graph `name`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_graph(&self, name: &str) -> Result<GraphStatus, ClientError> {
        self.get_json(&format!("/v1/health/graphs/{name}")).await
    }

    /// Lists the status of each reactor (`GET /v1/health/reactors`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_reactors(&self) -> Result<ListResponse<ReactorStatus>, ClientError> {
        self.get_json("/v1/health/reactors").await
    }

    // ---- reactor operator controls (CLOACINA-T-0772) ----

    /// Fires the reactor `name` by hand with this request.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn fire_reactor(
        &self,
        name: &str,
        request: &FireReactorRequest,
    ) -> Result<FireReactorResponse, ClientError> {
        self.post_json(&format!("/v1/health/reactors/{name}/fire"), request)
            .await
    }

    /// Lists the fires of the reactor `name`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_reactor_fires(
        &self,
        name: &str,
    ) -> Result<ListResponse<ReactorFire>, ClientError> {
        self.get_json(&format!("/v1/health/reactors/{name}/fires"))
            .await
    }

    /// Gets the time series of the fires of the reactor `name`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn reactor_fire_timeseries(
        &self,
        name: &str,
    ) -> Result<ReactorFireTimeseries, ClientError> {
        self.get_json(&format!("/v1/health/reactors/{name}/fires/timeseries"))
            .await
    }

    /// Gets the declared interface of the reactor `name`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn reactor_interface(&self, name: &str) -> Result<DeclaredSurface, ClientError> {
        self.get_json(&format!("/v1/health/reactors/{name}/interface"))
            .await
    }

    /// Gets the declared interface of the accumulator `name`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn accumulator_interface(&self, name: &str) -> Result<DeclaredSurface, ClientError> {
        self.get_json(&format!("/v1/health/accumulators/{name}/interface"))
            .await
    }

    /// Sends this request to the inject route of the accumulator `name`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn inject_accumulator(
        &self,
        name: &str,
        request: &InjectAccumulatorRequest,
    ) -> Result<InjectAccumulatorResponse, ClientError> {
        self.post_json(&format!("/v1/health/accumulators/{name}/inject"), request)
            .await
    }

    // ---- workflow & trigger pause/resume + source (CLOACINA-T-0772) ----

    /// Pauses the workflow `name` of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Resumes the workflow `name` of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Gets the source of the workflow `name` of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_workflow_source(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<WorkflowSourceResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/workflows/{name}/source"))
            .await
    }

    /// Pauses the trigger `name` of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Fires a trigger by hand. Each workflow that subscribes to the trigger
    /// gets an execution (CLOACINA-T-0777).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// The declared pass-through interface of a trigger: the union of the
    /// declared params of its subscribers (CLOACINA-T-0777).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn trigger_interface(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<DeclaredSurface, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/triggers/{name}/interface"))
            .await
    }

    /// Resumes the trigger `name` of a tenant.
    /// With `tenant` as `None`, the call uses the default tenant of the client.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Lists the agents of the fleet (`GET /v1/agents`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_agents(&self) -> Result<ListResponse<AgentInfo>, ClientError> {
        self.get_json("/v1/agents").await
    }

    /// Gets the status of the compiler (`GET /v1/compiler/status`).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn compiler_status(&self) -> Result<CompilerStatus, ClientError> {
        self.get_json("/v1/compiler/status").await
    }

    /// The state of the tenants file of the server, and each tenant and
    /// pool it declares (platform admin key, CLOACINA-T-1515).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn tenants_file_status(
        &self,
    ) -> Result<cloacina_api_types::TenantsFileStatus, ClientError> {
        self.get_json("/v1/tenants-file").await
    }

    /// The packages of every tenant that need a new publish after a plugin
    /// interface change (platform admin key).
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_packages_needing_new_build(
        &self,
    ) -> Result<ListResponse<cloacina_api_types::PackageNeedingNewBuild>, ClientError> {
        self.get_json("/v1/packages/needs-new-build").await
    }

    // ---- agent pools ----

    /// Lists the tenant's agent pools. Every tenant has `default`.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_pools(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<AgentPoolInfo>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/pools")).await
    }

    /// Gets one agent pool.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_pool(
        &self,
        pool: &str,
        tenant: Option<&str>,
    ) -> Result<AgentPoolInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/pools/{pool}"))
            .await
    }

    /// Creates an agent pool, or replaces all its settings. Needs a
    /// platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Removes an agent pool. For `default`, clears its settings. The server
    /// answers 409 while the pool has agents. Needs a platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn delete_pool(&self, pool: &str, tenant: Option<&str>) -> Result<(), ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_path(&format!("/v1/tenants/{t}/pools/{pool}"))
            .await
    }

    // ---- tenant fleet size and agent limit (CLOACINA-T-1287) ----

    /// The tenant's fleet size: the desired count, the live count and the
    /// limit.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_fleet(&self, tenant: Option<&str>) -> Result<FleetScaleInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/fleet")).await
    }

    /// Raises the tenant's desired agent count by one. `Server` with status
    /// 409 (`at_capacity`) when the count is at the limit. Needs a tenant
    /// admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn provision_agent(
        &self,
        tenant: Option<&str>,
    ) -> Result<FleetScaleInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/fleet/provision"), &Value::Null)
            .await
    }

    /// Lowers the tenant's desired agent count by one. The count does not go
    /// below zero. Needs a tenant admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn deprovision_agent(
        &self,
        tenant: Option<&str>,
    ) -> Result<FleetScaleInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.post_json(&format!("/v1/tenants/{t}/fleet/deprovision"), &Value::Null)
            .await
    }

    /// The tenant's agent limit: the default, the tenant's exception if it
    /// has one, and the limit that applies.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_tenant_limit(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantAgentLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/limits")).await
    }

    /// Sets the tenant's agent limit, an exception to the default. Needs a
    /// platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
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

    /// Clears the tenant's agent limit, so the default applies again. Needs a
    /// platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn clear_tenant_limit(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantAgentLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/limits")).await
    }

    /// The best priority that the work of the tenant can have. 0 is no limit.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_tenant_priority_limit(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantPriorityLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/limits/priority"))
            .await
    }

    /// Sets the best priority that the work of the tenant can have, 0 to 10.
    /// Needs a platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn set_tenant_priority_limit(
        &self,
        max_priority: u8,
        tenant: Option<&str>,
    ) -> Result<TenantPriorityLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.put_json(
            &format!("/v1/tenants/{t}/limits/priority"),
            &SetTenantPriorityLimitRequest { max_priority },
        )
        .await
    }

    /// Clears the priority limit of the tenant. Needs a platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn clear_tenant_priority_limit(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantPriorityLimitInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/limits/priority"))
            .await
    }

    // ---- tenant settings (CLOACINA-T-1372) ----

    /// The settings of the tenant. Needs the tenant's admin key or a
    /// platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn get_tenant_settings(
        &self,
        tenant: Option<&str>,
    ) -> Result<TenantSettingsInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/settings")).await
    }

    /// Sets the settings that `update` gives. The other settings keep their
    /// value.
    /// Needs the tenant's admin key or a platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn update_tenant_settings(
        &self,
        update: &UpdateTenantSettingsRequest,
        tenant: Option<&str>,
    ) -> Result<TenantSettingsInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.patch_json(&format!("/v1/tenants/{t}/settings"), update)
            .await
    }

    // ---- package sources (CLOACINA-T-1483) ----
    //
    // A credential is write-only: no answer holds it.

    /// The package sources of the tenant. Needs the tenant's admin key or a
    /// platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn list_package_sources(
        &self,
        tenant: Option<&str>,
    ) -> Result<ListResponse<PackageSourceInfo>, ClientError> {
        let t = self.tenant_of(tenant);
        self.get_json(&format!("/v1/tenants/{t}/package-sources"))
            .await
    }

    /// Sets the package source `name`, or replaces it. Needs the tenant's
    /// admin key or a platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn set_package_source(
        &self,
        name: &str,
        request: &SetPackageSourceRequest,
        tenant: Option<&str>,
    ) -> Result<PackageSourceInfo, ClientError> {
        let t = self.tenant_of(tenant);
        self.put_json(&format!("/v1/tenants/{t}/package-sources/{name}"), request)
            .await
    }

    /// Removes the package source `name`. Needs the tenant's admin key or a
    /// platform admin key.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::Transport` when the request fails, or when the
    /// success body does not decode.
    /// A status that is not 2xx gives `Auth`, `NotFound`, `InvalidRequest` or
    /// `Server`, as `ClientError::from_status` maps it.
    pub async fn delete_package_source(
        &self,
        name: &str,
        tenant: Option<&str>,
    ) -> Result<PackageSourceDeletedResponse, ClientError> {
        let t = self.tenant_of(tenant);
        self.delete_json(&format!("/v1/tenants/{t}/package-sources/{name}"))
            .await
    }

    // ---- WebSocket (substrate delivery) ----

    /// Subscribes to the substrate delivery stream of a recipient. The stream
    /// yields each push one time: it drops a row id that it has yielded
    /// before. It acks a push when the consumer asks for the next item. It
    /// reconnects with exponential backoff. See [`ws::SubscribeOptions`].
    pub fn subscribe_delivery(
        &self,
        recipient: &str,
        options: SubscribeOptions,
    ) -> impl futures_util::Stream<Item = Result<DeliveryPush, ClientError>> + '_ + use<'_> {
        ws::subscribe_delivery(self.clone(), recipient.to_string(), options)
    }

    /// Streams the JSON events of one execution. The recipient is
    /// `exec_events:<execution_id>`. `cloacinactl execution follow` shows the
    /// same stream.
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
