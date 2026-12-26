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

//! The data access of the tables that only cloacina-server uses
//! (CLOACINA-T-1587, ADR CLOACINA-A-0026). It has API keys, sign-in, the
//! agent fleet, the pools, tenant settings and sources, and the retention of
//! run history. The tables stay in `cloacina::database::schema`. This crate
//! is internal to the server and makes no API promise.
//!
//! [`ServiceDal`] adds the accessors to the core [`DAL`], so a call reads
//! `dal.api_keys()` as before. Import the trait to use them.

use cloacina::dal::DAL;
use cloacina::dal::unified::models;

#[cfg(feature = "postgres")]
pub mod agent_desired;
#[cfg(feature = "postgres")]
pub mod agent_limits;
#[cfg(feature = "postgres")]
pub mod agent_pool_scale;
pub mod agent_pools;
#[cfg(feature = "postgres")]
pub mod api_keys;
pub mod fleet_agent_keys;
pub mod fleet_agents;
pub mod fleet_result_inbox;
#[cfg(feature = "postgres")]
pub mod local_accounts;
pub mod login_throttle;
#[cfg(feature = "postgres")]
pub mod oidc_login_flows;
#[cfg(feature = "postgres")]
pub mod oidc_sessions;
pub mod reactor_assignments;
pub mod reactor_checkpoints;
pub mod retention;
#[cfg(feature = "postgres")]
pub mod tenant_declarations;
#[cfg(feature = "postgres")]
pub mod tenant_package_sources;
#[cfg(feature = "postgres")]
pub mod tenant_settings;
#[cfg(feature = "postgres")]
pub mod workflow_secret_refs;
pub mod ws_tickets;
#[cfg(feature = "postgres")]
pub use agent_desired::AgentDesiredDAL;
#[cfg(feature = "postgres")]
pub use agent_limits::AgentLimitsDAL;
#[cfg(feature = "postgres")]
pub use agent_pool_scale::AgentPoolScaleDAL;
#[cfg(feature = "postgres")]
pub use agent_pool_scale::PoolScaleState;
pub use agent_pools::AgentPoolsDAL;
#[cfg(feature = "postgres")]
pub use api_keys::ApiKeyDAL;
pub use fleet_agent_keys::FleetAgentKeyDAL;
pub use fleet_agents::FleetAgentDAL;
pub use fleet_agents::{FleetAgent, FleetAgentRegistration};
pub use fleet_result_inbox::FleetResultInboxDAL;
#[cfg(feature = "postgres")]
pub use local_accounts::LocalAccountDAL;
#[cfg(feature = "postgres")]
pub use local_accounts::{LocalAccount, LoginOutcome};
pub use login_throttle::LoginThrottleDAL;
#[cfg(feature = "postgres")]
pub use oidc_login_flows::OidcLoginFlowDAL;
#[cfg(feature = "postgres")]
pub use oidc_sessions::OidcSessionDAL;
pub use retention::RetentionDAL;
pub use retention::RunHistoryDeleted;
#[cfg(feature = "postgres")]
pub use tenant_declarations::TenantDeclarationsDAL;
#[cfg(feature = "postgres")]
pub use tenant_declarations::{DeclarationStatus, TenantDeclarationRow};
#[cfg(feature = "postgres")]
pub use tenant_package_sources::TenantPackageSourceRow;
#[cfg(feature = "postgres")]
pub use tenant_package_sources::TenantPackageSourcesDAL;
#[cfg(feature = "postgres")]
pub use tenant_settings::TenantSettingsDAL;
pub use ws_tickets::WsTicketAuth;
pub use ws_tickets::WsTicketDAL;

/// The accessors of the DAL modules of this crate, on the core [`DAL`].
pub trait ServiceDal {
    /// Returns an agent-capacity-limits DAL (Postgres only). CLOACINA-T-0808.
    #[cfg(feature = "postgres")]
    fn agent_limits(&self) -> AgentLimitsDAL<'_>;
    /// Returns the DAL of the settings of each tenant (Postgres only).
    /// CLOACINA-T-1372.
    #[cfg(feature = "postgres")]
    fn tenant_settings(&self) -> TenantSettingsDAL<'_>;
    /// Returns the DAL of the package sources of each tenant (Postgres
    /// only). CLOACINA-T-1483.
    #[cfg(feature = "postgres")]
    fn tenant_package_sources(&self) -> TenantPackageSourcesDAL<'_>;
    /// Returns the DAL of the declarations of the tenants file and of its
    /// state (Postgres only). CLOACINA-T-1513.
    #[cfg(feature = "postgres")]
    fn tenant_declarations(&self) -> TenantDeclarationsDAL<'_>;
    /// Returns the DAL of the workflow secrets of the tenant schema
    /// `schema` (Postgres only). CLOACINA-T-1518.
    #[cfg(feature = "postgres")]
    fn workflow_secret_refs(&self, schema: &str)
    -> workflow_secret_refs::WorkflowSecretRefsDAL<'_>;
    /// Returns an agent-desired-count DAL (Postgres only). CLOACINA-T-0809.
    #[cfg(feature = "postgres")]
    fn agent_desired(&self) -> AgentDesiredDAL<'_>;
    /// Returns the autoscaler's per-pool state DAL (Postgres only).
    /// CLOACINA-T-1029.
    #[cfg(feature = "postgres")]
    fn agent_pool_scale(&self) -> AgentPoolScaleDAL<'_>;
    /// Returns an API key DAL (Postgres only).
    #[cfg(feature = "postgres")]
    fn api_keys(&self) -> ApiKeyDAL<'_>;
    /// Returns an OIDC refresh-session DAL (Postgres only). CLOACINA-T-0793.
    #[cfg(feature = "postgres")]
    fn oidc_sessions(&self) -> OidcSessionDAL<'_>;
    /// Returns a local-accounts DAL (Postgres only). CLOACINA-T-0795.
    #[cfg(feature = "postgres")]
    fn local_accounts(&self) -> LocalAccountDAL<'_>;
    /// Returns the login brute-force throttle DAL. CLOACINA-T-0923.
    /// It works on both backends, so tests can check it without PostgreSQL.
    fn login_throttle(&self) -> LoginThrottleDAL<'_>;
    /// Returns the fleet result inbox DAL (CLOACINA-T-1015): agent reports
    /// kept for the server replica that waits for them.
    fn fleet_result_inbox(&self) -> FleetResultInboxDAL<'_>;
    /// The owner agent and epoch of each reactor that runs on an agent
    /// (CLOACINA-T-1317).
    fn reactor_assignments(&self) -> reactor_assignments::ReactorAssignmentsDAL<'_>;
    /// The stored checkpoint of each reactor that runs on an agent
    /// (CLOACINA-T-1379). A tenant table: call it on the tenant's DAL.
    fn reactor_checkpoints(&self) -> reactor_checkpoints::ReactorCheckpointsDAL<'_>;
    /// Returns an OIDC login-flow-state DAL (Postgres only). CLOACINA-T-0801.
    #[cfg(feature = "postgres")]
    fn oidc_login_flows(&self) -> OidcLoginFlowDAL<'_>;
    /// Returns a fleet-agent roster DAL. CLOACINA-T-0916. It stores the
    /// register and heartbeat state for selection across replicas, capacity
    /// views and reclaim.
    fn fleet_agents(&self) -> FleetAgentDAL<'_>;
    /// Returns the DAL of the agents' one-time public secret keys: one pool
    /// per agent, shared by every server replica. CLOACINA-T-1172.
    fn fleet_agent_keys(&self) -> FleetAgentKeyDAL<'_>;
    /// Returns the agent-pools DAL: the settings of each pool of a tenant
    /// (resources, concurrency, image, service account, extra egress, agent
    /// count). CLOACINA-T-1021.
    fn agent_pools(&self) -> AgentPoolsDAL<'_>;
    /// Returns a single-use WebSocket-ticket DAL. CLOACINA-T-0916. The tickets
    /// are in the database, so a ticket from one replica redeems on any other.
    fn ws_tickets(&self) -> WsTicketDAL<'_>;
    /// Returns the run-history retention DAL (CLOACINA-T-1023): bounded
    /// deletes of finished executions and their dependent rows.
    fn retention(&self) -> RetentionDAL<'_>;
}

impl ServiceDal for DAL {
    #[cfg(feature = "postgres")]
    fn agent_limits(&self) -> AgentLimitsDAL<'_> {
        AgentLimitsDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn tenant_settings(&self) -> TenantSettingsDAL<'_> {
        TenantSettingsDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn tenant_package_sources(&self) -> TenantPackageSourcesDAL<'_> {
        TenantPackageSourcesDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn tenant_declarations(&self) -> TenantDeclarationsDAL<'_> {
        TenantDeclarationsDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn workflow_secret_refs(
        &self,
        schema: &str,
    ) -> workflow_secret_refs::WorkflowSecretRefsDAL<'_> {
        workflow_secret_refs::WorkflowSecretRefsDAL::new(self, schema)
    }
    #[cfg(feature = "postgres")]
    fn agent_desired(&self) -> AgentDesiredDAL<'_> {
        AgentDesiredDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn agent_pool_scale(&self) -> AgentPoolScaleDAL<'_> {
        AgentPoolScaleDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn api_keys(&self) -> ApiKeyDAL<'_> {
        ApiKeyDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn oidc_sessions(&self) -> OidcSessionDAL<'_> {
        OidcSessionDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn local_accounts(&self) -> LocalAccountDAL<'_> {
        LocalAccountDAL::new(self)
    }
    fn login_throttle(&self) -> LoginThrottleDAL<'_> {
        LoginThrottleDAL::new(self)
    }
    fn fleet_result_inbox(&self) -> FleetResultInboxDAL<'_> {
        FleetResultInboxDAL::new(self)
    }
    fn reactor_assignments(&self) -> reactor_assignments::ReactorAssignmentsDAL<'_> {
        reactor_assignments::ReactorAssignmentsDAL::new(self)
    }
    fn reactor_checkpoints(&self) -> reactor_checkpoints::ReactorCheckpointsDAL<'_> {
        reactor_checkpoints::ReactorCheckpointsDAL::new(self)
    }
    #[cfg(feature = "postgres")]
    fn oidc_login_flows(&self) -> OidcLoginFlowDAL<'_> {
        OidcLoginFlowDAL::new(self)
    }
    fn fleet_agents(&self) -> FleetAgentDAL<'_> {
        FleetAgentDAL::new(self)
    }
    fn fleet_agent_keys(&self) -> FleetAgentKeyDAL<'_> {
        FleetAgentKeyDAL::new(self)
    }
    fn agent_pools(&self) -> AgentPoolsDAL<'_> {
        AgentPoolsDAL::new(self)
    }
    fn ws_tickets(&self) -> WsTicketDAL<'_> {
        WsTicketDAL::new(self)
    }
    fn retention(&self) -> RetentionDAL<'_> {
        RetentionDAL::new(self)
    }
}
