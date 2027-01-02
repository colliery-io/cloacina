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

//! The authorization model (CLOACINA-T-1055; first built in COLLIERY-I-0117).
//!
//! The unit is a [`Permission`]: one kind of action on one kind of resource.
//! A [`Role`] is a named set of permissions, fixed in this file. Each route
//! has one [`Row`] in the [`AuthzTable`]. The row gives the [`Scope`] that it
//! applies in and the permission that it needs. It also gives the credential
//! that it accepts and the audit row that it writes.
//!
//! - [`evaluate`] is the matcher: pure, total, default-deny.
//! - [`guard`] is the one middleware of each `/v1` route, also of the
//!   WebSocket upgrades. It finds the row, authenticates, runs the matcher,
//!   calls the handler and writes the audit row.
//! - [`check_coverage`] compares the routes that the router registered with
//!   the table. The server does not start when a route has no row.
//! - [`render_markdown`] gives the tables of the authorization reference page.
//!   A test keeps the page equal to the code.
//!
//! Fail closed: an unknown role holds no permission. The guard refuses a route
//! with no row. The platform admin flag grants each permission except
//! [`Permission::AgentAct`].

use std::collections::HashMap;

use axum::Router;
use axum::extract::{FromRequestParts, MatchedPath, Query, RawPathParams, Request, State};
use axum::handler::Handler;
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::MethodRouter;
use tracing::warn;

use cloacina::database::DatabaseAdmin;

use crate::AppState;
use crate::routes::audit::{self, Action, AuditEvent, actions};
use crate::routes::auth::{AuthenticatedKey, record_auth_span_fields, validate_token};
use crate::routes::error::{ApiError, ErrorCode};

// ---------------------------------------------------------------------------
// Permissions, roles, limits
// ---------------------------------------------------------------------------

/// One kind of action on one kind of resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Permission {
    /// `session.self`: refresh, log out and read the role of the caller's own key.
    SessionSelf,
    /// `ws.ticket`: get a WebSocket ticket.
    WsTicket,
    /// `workflows.read`: list and read packages, their source, versions, instances and backfills.
    WorkflowsRead,
    /// `packages.publish`: upload a package, activate a version, delete a version.
    PackagesPublish,
    /// `workflows.operate`: pause and resume a workflow, create and delete an instance.
    WorkflowsOperate,
    /// `workflows.run`: run a workflow by hand, create, cancel and retry a backfill.
    WorkflowsRun,
    /// `triggers.read`: list and read schedules and triggers.
    TriggersRead,
    /// `triggers.operate`: pause, resume and fire a trigger.
    TriggersOperate,
    /// `executions.read`: list and read executions, their events and tasks, and the `exec_events:<id>` stream.
    ExecutionsRead,
    /// `graphs.read`: read graphs, reactors and accumulators, and read the state of a reactor over its WebSocket.
    GraphsRead,
    /// `reactors.operate`: fire, pause and resume a reactor.
    ReactorsOperate,
    /// `accumulators.inject`: inject an event into an accumulator.
    AccumulatorsInject,
    /// `ops.read`: the `ops_metrics:global` stream.
    OpsRead,
    /// `limits.read`: read the agent limit and the priority limit of the tenant.
    LimitsRead,
    /// `pools.read`: read the agent pools of the tenant.
    PoolsRead,
    /// `fleet.read`: read the fleet view of the tenant.
    FleetRead,
    /// `fleet.scale`: provision and deprovision agents.
    FleetScale,
    /// `agents.read`: read the agent roster.
    AgentsRead,
    /// `keys.manage`: create, list and revoke API keys.
    KeysManage,
    /// `accounts.manage`: create, list and disable local accounts, and reset a password.
    AccountsManage,
    /// `secrets.manage`: read secret metadata, and create, rotate and delete secrets.
    SecretsManage,
    /// `trusted_keys.manage`: add, list and revoke the trusted package-signing keys of the tenant.
    TrustedKeysManage,
    /// `settings.manage`: read and set the settings of the tenant.
    SettingsManage,
    /// `audit.read`: read the audit record.
    AuditRead,
    /// `agent.act`: act as an agent. The platform admin flag does not grant it.
    AgentAct,
    /// `tenants.manage`: create, list and delete tenants.
    TenantsManage,
    /// `compiler.read`: read the status of the compiler.
    CompilerRead,
    /// `limits.manage`: set and clear the agent limit and the priority limit of
    /// a tenant.
    LimitsManage,
    /// `pools.manage`: set and delete an agent pool.
    PoolsManage,
}

impl Permission {
    /// True for the permissions that administer the service or a tenant: who
    /// can act, and with what. The audit record also shows the refused changes
    /// (CLOACINA-T-1789).
    pub const fn administers(self) -> bool {
        matches!(
            self,
            Permission::KeysManage
                | Permission::AccountsManage
                | Permission::SecretsManage
                | Permission::TrustedKeysManage
                | Permission::SettingsManage
                | Permission::TenantsManage
                | Permission::LimitsManage
                | Permission::PoolsManage
        )
    }

    /// All permissions, in the order of the docs table.
    pub const ALL: [Permission; 29] = [
        Permission::SessionSelf,
        Permission::WsTicket,
        Permission::WorkflowsRead,
        Permission::PackagesPublish,
        Permission::WorkflowsOperate,
        Permission::WorkflowsRun,
        Permission::TriggersRead,
        Permission::TriggersOperate,
        Permission::ExecutionsRead,
        Permission::GraphsRead,
        Permission::ReactorsOperate,
        Permission::AccumulatorsInject,
        Permission::OpsRead,
        Permission::LimitsRead,
        Permission::PoolsRead,
        Permission::FleetRead,
        Permission::FleetScale,
        Permission::AgentsRead,
        Permission::KeysManage,
        Permission::AccountsManage,
        Permission::SecretsManage,
        Permission::TrustedKeysManage,
        Permission::SettingsManage,
        Permission::AuditRead,
        Permission::AgentAct,
        Permission::TenantsManage,
        Permission::CompilerRead,
        Permission::LimitsManage,
        Permission::PoolsManage,
    ];

    /// The name in the docs and in deny logs: `resource.verb`.
    pub const fn name(self) -> &'static str {
        match self {
            Permission::SessionSelf => "session.self",
            Permission::WsTicket => "ws.ticket",
            Permission::WorkflowsRead => "workflows.read",
            Permission::PackagesPublish => "packages.publish",
            Permission::WorkflowsOperate => "workflows.operate",
            Permission::WorkflowsRun => "workflows.run",
            Permission::TriggersRead => "triggers.read",
            Permission::TriggersOperate => "triggers.operate",
            Permission::ExecutionsRead => "executions.read",
            Permission::GraphsRead => "graphs.read",
            Permission::ReactorsOperate => "reactors.operate",
            Permission::AccumulatorsInject => "accumulators.inject",
            Permission::OpsRead => "ops.read",
            Permission::LimitsRead => "limits.read",
            Permission::PoolsRead => "pools.read",
            Permission::FleetRead => "fleet.read",
            Permission::FleetScale => "fleet.scale",
            Permission::AgentsRead => "agents.read",
            Permission::KeysManage => "keys.manage",
            Permission::AccountsManage => "accounts.manage",
            Permission::SecretsManage => "secrets.manage",
            Permission::TrustedKeysManage => "trusted_keys.manage",
            Permission::SettingsManage => "settings.manage",
            Permission::AuditRead => "audit.read",
            Permission::AgentAct => "agent.act",
            Permission::TenantsManage => "tenants.manage",
            Permission::CompilerRead => "compiler.read",
            Permission::LimitsManage => "limits.manage",
            Permission::PoolsManage => "pools.manage",
        }
    }

    /// One line for the docs table.
    pub const fn allows(self) -> &'static str {
        match self {
            Permission::SessionSelf => "Refresh, log out and read the role of the caller's own key",
            Permission::WsTicket => "Get a WebSocket ticket",
            Permission::WorkflowsRead => {
                "List and read packages, their source, versions, instances and backfills"
            }
            Permission::PackagesPublish => "Upload a package, activate a version, delete a version",
            Permission::WorkflowsOperate => {
                "Pause and resume a workflow; create and delete an instance"
            }
            Permission::WorkflowsRun => {
                "Run a workflow by hand; create, cancel and retry a backfill"
            }
            Permission::TriggersRead => "List and read schedules and triggers",
            Permission::TriggersOperate => "Pause, resume and fire a trigger",
            Permission::ExecutionsRead => {
                "List and read executions, their events and tasks; the `exec_events:<id>` stream"
            }
            Permission::GraphsRead => {
                "Read graphs, reactors and accumulators; connect to a reactor's WebSocket and read its state"
            }
            Permission::ReactorsOperate => "Fire, pause and resume a reactor",
            Permission::AccumulatorsInject => "Inject an event into an accumulator",
            Permission::OpsRead => "The `ops_metrics:global` stream",
            Permission::LimitsRead => "Read the tenant's agent limit and priority limit",
            Permission::PoolsRead => "Read the tenant's agent pools",
            Permission::FleetRead => "Read the tenant's fleet view",
            Permission::FleetScale => "Provision and deprovision agents",
            Permission::AgentsRead => "Read the agent roster",
            Permission::KeysManage => "Create, list and revoke API keys",
            Permission::AccountsManage => {
                "Create, list and disable local accounts; reset a password"
            }
            Permission::SecretsManage => "Read secret metadata; create, rotate and delete secrets",
            Permission::TrustedKeysManage => {
                "Add, list and revoke the tenant's trusted package-signing keys"
            }
            Permission::SettingsManage => "Read and set the tenant's settings",
            Permission::AuditRead => "Read the audit record",
            Permission::AgentAct => {
                "Act as an agent: register, heartbeat, top up one-time keys, report a result, fetch packages; the `agent:<id>` stream"
            }
            Permission::TenantsManage => "Create, list and delete tenants",
            Permission::CompilerRead => "Read the compiler's status",
            Permission::LimitsManage => "Set and clear a tenant's agent limit and priority limit",
            Permission::PoolsManage => "Set and delete an agent pool",
        }
    }
}

/// The permissions that the platform admin flag does NOT grant.
///
/// The key of a person is not an agent. The bootstrap key cannot register as an
/// agent and cannot take the stream of an agent. Only a key with the role
/// `agent` acts as an agent.
pub const NOT_GRANTED_BY_PLATFORM_FLAG: &[Permission] = &[Permission::AgentAct];

const READ: &[Permission] = &[
    Permission::SessionSelf,
    Permission::WsTicket,
    Permission::WorkflowsRead,
    Permission::TriggersRead,
    Permission::ExecutionsRead,
    Permission::GraphsRead,
    Permission::OpsRead,
    Permission::LimitsRead,
    Permission::PoolsRead,
    Permission::FleetRead,
];

const WRITE: &[Permission] = &[
    Permission::SessionSelf,
    Permission::WsTicket,
    Permission::WorkflowsRead,
    Permission::TriggersRead,
    Permission::ExecutionsRead,
    Permission::GraphsRead,
    Permission::OpsRead,
    Permission::LimitsRead,
    Permission::PoolsRead,
    Permission::FleetRead,
    Permission::PackagesPublish,
    Permission::WorkflowsOperate,
    Permission::WorkflowsRun,
    Permission::TriggersOperate,
    Permission::ReactorsOperate,
    Permission::AccumulatorsInject,
];

const ADMIN: &[Permission] = &[
    Permission::SessionSelf,
    Permission::WsTicket,
    Permission::WorkflowsRead,
    Permission::TriggersRead,
    Permission::ExecutionsRead,
    Permission::GraphsRead,
    Permission::OpsRead,
    Permission::LimitsRead,
    Permission::PoolsRead,
    Permission::FleetRead,
    Permission::PackagesPublish,
    Permission::WorkflowsOperate,
    Permission::WorkflowsRun,
    Permission::TriggersOperate,
    Permission::ReactorsOperate,
    Permission::AccumulatorsInject,
    Permission::FleetScale,
    Permission::AgentsRead,
    Permission::KeysManage,
    Permission::AccountsManage,
    Permission::SecretsManage,
    Permission::TrustedKeysManage,
    Permission::SettingsManage,
    Permission::AuditRead,
];

const AGENT: &[Permission] = &[Permission::AgentAct, Permission::WsTicket];

/// A named set of permissions. The code fixes the four roles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// The role `read`: the read permissions.
    Read,
    /// The role `write`: the permissions of `read`, and the changes to packages,
    /// workflows, triggers, reactors and accumulators.
    Write,
    /// The role `admin`: the permissions of `write`, and the management of keys,
    /// accounts, secrets, trusted keys and settings. It also scales the fleet, and
    /// reads the agent roster and the audit record.
    Admin,
    /// The role `agent`: `agent.act` and `ws.ticket`.
    Agent,
}

impl Role {
    /// All roles.
    pub const ALL: [Role; 4] = [Role::Read, Role::Write, Role::Admin, Role::Agent];

    /// The role of a stored role string. An unknown string is no role: it
    /// holds no permission.
    pub fn parse(role: &str) -> Option<Role> {
        match role {
            "read" => Some(Role::Read),
            "write" => Some(Role::Write),
            "admin" => Some(Role::Admin),
            "agent" => Some(Role::Agent),
            _ => None,
        }
    }

    /// The stored role string of the role. [`Role::parse`] reads it back.
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Read => "read",
            Role::Write => "write",
            Role::Admin => "admin",
            Role::Agent => "agent",
        }
    }

    /// The permissions of the role.
    pub const fn permissions(self) -> &'static [Permission] {
        match self {
            Role::Read => READ,
            Role::Write => WRITE,
            Role::Admin => ADMIN,
            Role::Agent => AGENT,
        }
    }

    /// True when the role holds `permission`.
    pub fn grants(self, permission: Permission) -> bool {
        self.permissions().contains(&permission)
    }

    /// The limits a principal of this role has when its key carries none of
    /// its own.
    pub const fn default_limits(self) -> Limits {
        match self {
            Role::Admin => Limits {
                max_priority: Some(0),
            },
            Role::Write => Limits {
                max_priority: Some(5),
            },
            Role::Read | Role::Agent => Limits { max_priority: None },
        }
    }

    /// A role that a person can hold, through a local account or an OIDC mapping
    /// rule. `agent` is for API keys only.
    pub fn is_for_people(self) -> bool {
        !matches!(self, Role::Agent)
    }
}

/// A numeric attribute of a principal that a route may ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitKind {
    /// The highest priority that the principal can set. 0 is the highest priority
    /// (CLOACINA-T-1045).
    MaxPriority,
}

/// The numeric attributes of a principal. `None` means that the principal
/// cannot set the value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// The highest priority that the principal can set. 0 is the highest priority.
    /// `None` means that the principal cannot set a priority.
    pub max_priority: Option<u8>,
}

impl Limits {
    /// The value of the limit `kind`. `None` means that the principal cannot set
    /// the value.
    pub fn get(&self, kind: LimitKind) -> Option<u8> {
        match kind {
            LimitKind::MaxPriority => self.max_priority,
        }
    }
}

/// What the middleware grants to a request that it lets through: the limits of
/// the principal. The handler of a row with [`Row::limit`] reads it from the
/// request extensions and holds the request to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant {
    /// The limits of the principal.
    pub limits: Limits,
}

// ---------------------------------------------------------------------------
// Principal, scope, matcher
// ---------------------------------------------------------------------------

/// The authenticated subject, as attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Principal {
    /// The key's tenant. `None` is a key with no tenant.
    pub tenant: Option<String>,
    /// The key's role. `None` when the stored role string is not one of the
    /// four: such a key holds no permission.
    pub role: Option<Role>,
    /// The platform admin flag (`AuthenticatedKey::is_admin`).
    pub platform_admin: bool,
    /// The numeric attributes: today the defaults of the role. A key or an OIDC
    /// mapping rule can carry its own (CLOACINA-T-1045).
    pub limits: Limits,
}

impl Principal {
    /// The principal of `key`. The role comes from `key.permissions`. The limits
    /// are the defaults of the role, or the admin defaults for a platform admin.
    /// A `max_priority` on the key replaces the default when the role can set a
    /// priority.
    pub fn from_key(key: &AuthenticatedKey) -> Principal {
        let role = Role::parse(&key.permissions);
        let mut limits = if key.is_admin {
            Role::Admin.default_limits()
        } else {
            role.map(Role::default_limits).unwrap_or_default()
        };
        // CLOACINA-T-1123: a key may carry its own limit. Only a role that
        // may set a priority at all gets one (the key routes refuse it on a
        // `read` or `agent` key).
        if let Some(own) = key.max_priority
            && limits.max_priority.is_some()
        {
            limits.max_priority = Some(own);
        }
        Principal {
            tenant: key.tenant_id.clone(),
            role,
            platform_admin: key.is_admin,
            limits,
        }
    }

    /// True when the principal holds `permission`, whatever the scope.
    pub fn holds(&self, permission: Permission) -> bool {
        let by_role = self.role.is_some_and(|r| r.grants(permission));
        if NOT_GRANTED_BY_PLATFORM_FLAG.contains(&permission) {
            // The named exception: the flag does not make a key an agent.
            return by_role;
        }
        self.platform_admin || by_role
    }
}

/// Where a row applies, before the guard reads the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// No key: liveness, the API document, the login routes.
    Public,
    /// The request needs the platform admin flag.
    Platform,
    /// The tenant that `{tenant_id}` names in the path.
    TenantPath,
    /// The caller's own key: the handler reads the tenant from the key.
    Caller,
}

/// A [`Scope`] with the tenant of the request filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedScope {
    /// The request needs the platform admin flag.
    Platform,
    /// The tenant that the path names.
    Tenant(String),
    /// The caller's own key. The scope has no test of its own.
    Caller,
}

/// What a row needs from the principal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// Nothing: a public row.
    Nothing,
    /// One permission.
    Permission(Permission),
    /// The permission that the `{recipient}` of a delivery stream asks for
    /// ([`permission_for_recipient`]).
    ByRecipient,
}

/// How a row's request proves who it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credential {
    /// None: a public row.
    Nothing,
    /// `Authorization: Bearer <key>`.
    Bearer,
    /// A bearer key, or a single-use ticket in `?token=`: a WebSocket
    /// upgrade from a browser cannot set a header.
    BearerOrTicket,
}

/// The audit row of a route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audit {
    /// A read: no audit row. Only a GET row may say this.
    Read,
    /// The middleware writes a row under `action`. `target` names the path
    /// parameter that is the target when the handler notes none.
    ///
    /// `noted_only`: the middleware writes only the rows that the handler
    /// notes, and no row when it notes none (CLOACINA-A-0027). It is for a
    /// route that changes something worth a row only in some calls.
    Action {
        /// The audited action of the row.
        action: Action,
        /// The name of the path parameter that is the target when the handler notes
        /// none. `None`: no target.
        target: Option<&'static str>,
        /// True when the middleware writes only the rows that the handler notes.
        noted_only: bool,
    },
    /// A change with no audit row, and why.
    NoRow(&'static str),
}

/// The row of one route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    /// Where the row applies.
    pub scope: Scope,
    /// What the row needs from the principal.
    pub need: Need,
    /// How the request of the row proves who it is.
    pub credential: Credential,
    /// The audit row that the route writes.
    pub audit: Audit,
    /// A limit of the principal that the handler holds the request to.
    pub limit: Option<LimitKind>,
    /// True when the middleware also writes a `denied` row for a request that
    /// the handler refuses (CLOACINA-T-1773).
    pub audit_refusals: bool,
}

impl Row {
    const fn new(scope: Scope, need: Need, credential: Credential) -> Row {
        Row {
            scope,
            need,
            credential,
            audit: Audit::Read,
            limit: None,
            audit_refusals: false,
        }
    }

    /// No key needed.
    pub const fn public() -> Row {
        Row::new(Scope::Public, Need::Nothing, Credential::Nothing)
    }

    /// The platform admin flag and `permission`.
    pub const fn platform(permission: Permission) -> Row {
        Row::new(
            Scope::Platform,
            Need::Permission(permission),
            Credential::Bearer,
        )
    }

    /// `permission` in the tenant of the path.
    pub const fn tenant(permission: Permission) -> Row {
        Row::new(
            Scope::TenantPath,
            Need::Permission(permission),
            Credential::Bearer,
        )
    }

    /// `permission` on the caller's own key.
    pub const fn caller(permission: Permission) -> Row {
        Row::new(
            Scope::Caller,
            Need::Permission(permission),
            Credential::Bearer,
        )
    }

    /// The delivery stream: the recipient decides the permission.
    pub const fn by_recipient() -> Row {
        Row::new(Scope::Caller, Need::ByRecipient, Credential::Bearer)
    }

    /// Also accept a single-use ticket (a WebSocket upgrade).
    pub const fn ticket(mut self) -> Row {
        self.credential = Credential::BearerOrTicket;
        self
    }

    /// The middleware writes an audit row under `action`.
    pub const fn audit(mut self, action: Action, target: Option<&'static str>) -> Row {
        self.audit = Audit::Action {
            action,
            target,
            noted_only: false,
        };
        self
    }

    /// The middleware writes an audit row under `action` for each row that
    /// the handler notes, and none when it notes none.
    pub const fn audit_noted(mut self, action: Action) -> Row {
        self.audit = Audit::Action {
            action,
            target: None,
            noted_only: true,
        };
        self
    }

    /// Also writes a `denied` row when the handler refuses the request
    /// (CLOACINA-T-1773). A route that changes something under a
    /// [`Permission::administers`] permission must have it:
    /// [`AuthzTable::faults`] refuses a table without it.
    pub const fn audit_refusals(mut self) -> Row {
        self.audit_refusals = true;
        self
    }

    /// A change that writes no audit row, and why.
    pub const fn no_audit(mut self, why: &'static str) -> Row {
        self.audit = Audit::NoRow(why);
        self
    }

    /// The handler holds the request to this limit of the principal.
    pub const fn limit(mut self, kind: LimitKind) -> Row {
        self.limit = Some(kind);
        self
    }
}

/// Deny reason: the request needs the platform admin flag.
pub const DENY_PLATFORM: &str = "platform_admin_required";
/// Deny reason: the key is not of the tenant in the path.
pub const DENY_TENANT: &str = "tenant_access_denied";
/// Deny reason: the key's role does not hold the permission.
pub const DENY_ROLE: &str = "insufficient_role";

/// The answer of the matcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// The matcher lets the request through.
    Permit,
    /// The matcher refuses the request. The text is the deny reason, such as
    /// [`DENY_ROLE`].
    Deny(&'static str),
}

impl Decision {
    /// True for [`Decision::Permit`].
    pub fn is_permit(&self) -> bool {
        matches!(self, Decision::Permit)
    }
}

/// The matcher. Pure, total, default-deny.
///
/// 1. The scope: `Platform` needs the platform admin flag. `Tenant(t)` needs
///    a key of tenant `t`, or the flag. `Caller` has no test of its own.
/// 2. The permission: the principal's role holds it, or the principal has the
///    flag and the permission is not in [`NOT_GRANTED_BY_PLATFORM_FLAG`].
pub fn evaluate(principal: &Principal, scope: &ResolvedScope, need: Permission) -> Decision {
    match scope {
        ResolvedScope::Platform => {
            if !principal.platform_admin {
                return Decision::Deny(DENY_PLATFORM);
            }
        }
        ResolvedScope::Tenant(tenant) => {
            // A key with no tenant and no flag reaches no tenant.
            let in_tenant = principal.tenant.as_deref() == Some(tenant.as_str());
            if !principal.platform_admin && !in_tenant {
                return Decision::Deny(DENY_TENANT);
            }
        }
        ResolvedScope::Caller => {}
    }
    if principal.holds(need) {
        Decision::Permit
    } else {
        Decision::Deny(DENY_ROLE)
    }
}

/// The matcher for a key, on the caller's own scope. A WebSocket handler calls
/// it for a command that arrives after the upgrade. Thus the check of a command
/// is the same as the check of a REST route.
pub fn authorize_caller(key: &AuthenticatedKey, need: Permission) -> Decision {
    evaluate(&Principal::from_key(key), &ResolvedScope::Caller, need)
}

/// The permission that a delivery stream asks for, by the kind of its
/// recipient. An unknown kind has no permission, and the guard refuses the
/// stream.
pub fn permission_for_recipient(recipient: &str) -> Option<Permission> {
    match recipient.split_once(':').map(|(kind, _)| kind) {
        Some("agent") => Some(Permission::AgentAct),
        Some("exec_events") => Some(Permission::ExecutionsRead),
        Some("ops_metrics") => Some(Permission::OpsRead),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

/// One route and its row.
#[derive(Clone, Debug)]
pub struct RouteRow {
    /// The HTTP method of the route.
    pub method: Method,
    /// The path as the client calls it, with the `/v1` prefix.
    pub path: &'static str,
    /// The authorization row of the route.
    pub row: Row,
}

/// The authorization table: one [`Row`] for each route of the server.
#[derive(Clone, Debug, Default)]
pub struct AuthzTable {
    rows: Vec<RouteRow>,
    index: HashMap<(Method, String), usize>,
    duplicates: Vec<String>,
}

impl AuthzTable {
    /// Adds a row. A second row for one route is a fault, and
    /// [`AuthzTable::faults`] names it.
    pub fn add(&mut self, method: Method, path: &'static str, row: Row) {
        let key = (method.clone(), path.to_string());
        if self.index.contains_key(&key) {
            self.duplicates.push(format!("{method} {path}"));
            return;
        }
        self.index.insert(key, self.rows.len());
        self.rows.push(RouteRow { method, path, row });
    }

    /// The row for `method` on `path`, the path with the `/v1` prefix. `None` when
    /// the table has no row for it.
    pub fn get(&self, method: &Method, path: &str) -> Option<&Row> {
        self.index
            .get(&(method.clone(), path.to_string()))
            .map(|i| &self.rows[*i].row)
    }

    /// The rows in the order of their addition.
    pub fn rows(&self) -> &[RouteRow] {
        &self.rows
    }

    /// The number of rows.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// True when the table has no rows.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The rows that contradict themselves. Empty for a sound table.
    pub fn faults(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .duplicates
            .iter()
            .map(|d| format!("{d}: two rows"))
            .collect();
        for r in &self.rows {
            let name = format!("{} {}", r.method, r.path);
            let has = |param: &str| r.path.contains(&format!("{{{param}}}"));
            let public = r.row.scope == Scope::Public;
            if public != (r.row.need == Need::Nothing)
                || public != (r.row.credential == Credential::Nothing)
            {
                out.push(format!(
                    "{name}: a public row needs nothing; any other row needs a permission and a credential"
                ));
            }
            if r.row.scope == Scope::TenantPath && !has("tenant_id") {
                out.push(format!("{name}: a tenant row with no {{tenant_id}}"));
            }
            if r.row.need == Need::ByRecipient && !has("recipient") {
                out.push(format!("{name}: a recipient row with no {{recipient}}"));
            }
            if r.method != Method::GET && r.row.audit == Audit::Read {
                out.push(format!(
                    "{name}: a route that changes state names its audit action, or says why it has none"
                ));
            }
            if r.method != Method::GET
                && let Need::Permission(p) = r.row.need
                && p.administers()
                && !r.row.audit_refusals
            {
                out.push(format!(
                    "{name}: a route that changes something under `{}` also audits its refusals",
                    p.name()
                ));
            }
            if let Audit::Action {
                target: Some(param),
                ..
            } = r.row.audit
                && !has(param)
            {
                out.push(format!(
                    "{name}: audit target {{{param}}} is not in the path"
                ));
            }
        }
        out
    }
}

/// The table of the server.
pub fn build_authz_table() -> AuthzTable {
    use Permission as P;
    use actions as a;

    let mut t = AuthzTable::default();
    let get = Method::GET;
    let post = Method::POST;
    let put = Method::PUT;
    let delete = Method::DELETE;

    // ----- No key -----
    t.add(get.clone(), "/health", Row::public());
    t.add(get.clone(), "/ready", Row::public());
    t.add(get.clone(), "/metrics", Row::public());
    t.add(get.clone(), "/openapi.json", Row::public());
    // The login routes mint the key that every other route needs. The
    // handler notes the audit row: it knows the key it minted.
    t.add(
        post.clone(),
        "/v1/auth/local/login",
        Row::public().audit(a::AUTH_LOGIN, None),
    );
    t.add(get.clone(), "/v1/auth/oidc/login", Row::public());
    // The sign-in tabs of the UI connect page (CLOACINA-T-1522).
    t.add(get.clone(), "/v1/auth/methods", Row::public());
    t.add(
        get.clone(),
        "/v1/auth/callback",
        Row::public().audit(a::AUTH_LOGIN, None),
    );

    // ----- The caller's own session -----
    t.add(
        post.clone(),
        "/v1/auth/ws-ticket",
        Row::caller(P::WsTicket)
            .no_audit("a ticket lives 60 seconds and changes nothing that lasts"),
    );
    t.add(
        post.clone(),
        "/v1/auth/refresh",
        Row::caller(P::SessionSelf)
            .no_audit("a refresh replaces the caller's key with one of the same scope"),
    );
    t.add(
        post.clone(),
        "/v1/auth/memberships",
        // A row for each tenant that the login enters in this call. A key
        // that replaces a key of the same tenant gets none, like a refresh.
        Row::caller(P::SessionSelf).audit_noted(a::AUTH_LOGIN),
    );
    t.add(
        post.clone(),
        "/v1/auth/logout",
        Row::caller(P::SessionSelf).audit(a::AUTH_LOGOUT, None),
    );
    t.add(get.clone(), "/v1/auth/whoami", Row::caller(P::SessionSelf));

    // ----- Platform -----
    t.add(
        post.clone(),
        "/v1/tenants",
        Row::platform(P::TenantsManage)
            .audit(a::TENANT_CREATE, None)
            .audit_refusals(),
    );
    t.add(get.clone(), "/v1/tenants", Row::platform(P::TenantsManage));
    // CLOACINA-T-1515: the state of the tenants file, as the tenant list.
    t.add(
        get.clone(),
        "/v1/tenants-file",
        Row::platform(P::TenantsManage),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{schema_name}",
        Row::platform(P::TenantsManage)
            .audit(a::TENANT_DELETE, Some("schema_name"))
            .audit_refusals(),
    );
    t.add(
        get.clone(),
        "/v1/compiler/status",
        Row::platform(P::CompilerRead),
    );
    t.add(get.clone(), "/v1/audit", Row::platform(P::AuditRead));
    // CLOACINA-T-1085: the packages of every tenant that need a new publish.
    t.add(
        get.clone(),
        "/v1/packages/needs-new-build",
        Row::platform(P::WorkflowsRead),
    );
    // The global key routes: a tenant admin uses the tenant routes below.
    t.add(
        post.clone(),
        "/v1/auth/keys",
        Row::platform(P::KeysManage)
            .audit(a::KEY_CREATE, None)
            .audit_refusals(),
    );
    t.add(get.clone(), "/v1/auth/keys", Row::platform(P::KeysManage));
    t.add(
        delete.clone(),
        "/v1/auth/keys/{key_id}",
        Row::platform(P::KeysManage)
            .audit(a::KEY_REVOKE, Some("key_id"))
            .audit_refusals(),
    );
    // A limit and a pool set the size, the cloud identity and the network
    // reach of a tenant's agents: the platform sets them, the tenant reads.
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/limits",
        Row::platform(P::LimitsManage)
            .audit(a::LIMIT_SET, Some("tenant_id"))
            .audit_refusals(),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/limits",
        Row::platform(P::LimitsManage)
            .audit(a::LIMIT_CLEAR, Some("tenant_id"))
            .audit_refusals(),
    );
    t.add(
        put.clone(),
        "/v1/tenants/{tenant_id}/limits/priority",
        Row::platform(P::LimitsManage)
            .audit(a::PRIORITY_LIMIT_SET, Some("tenant_id"))
            .audit_refusals(),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/limits/priority",
        Row::platform(P::LimitsManage)
            .audit(a::PRIORITY_LIMIT_CLEAR, Some("tenant_id"))
            .audit_refusals(),
    );
    t.add(
        put.clone(),
        "/v1/tenants/{tenant_id}/pools/{pool}",
        Row::platform(P::PoolsManage)
            .audit(a::POOL_SET, Some("pool"))
            .audit_refusals(),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/pools/{pool}",
        Row::platform(P::PoolsManage)
            .audit(a::POOL_DELETE, Some("pool"))
            .audit_refusals(),
    );

    // ----- Tenant: administration -----
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/audit",
        Row::tenant(P::AuditRead),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/keys",
        Row::tenant(P::KeysManage)
            .audit(a::KEY_CREATE, None)
            .audit_refusals(),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/keys",
        Row::tenant(P::KeysManage),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/keys/{key_id}",
        Row::tenant(P::KeysManage)
            .audit(a::KEY_REVOKE, Some("key_id"))
            .audit_refusals(),
    );
    // CLOACINA-T-1123: the highest priority a key may set.
    t.add(
        Method::PATCH,
        "/v1/tenants/{tenant_id}/keys/{key_id}",
        Row::tenant(P::KeysManage)
            .audit(a::KEY_UPDATE, Some("key_id"))
            .audit_refusals(),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/accounts",
        Row::tenant(P::AccountsManage)
            .audit(a::ACCOUNT_CREATE, None)
            .audit_refusals(),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/accounts",
        Row::tenant(P::AccountsManage),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/accounts/{account_id}",
        Row::tenant(P::AccountsManage)
            .audit(a::ACCOUNT_DISABLE, Some("account_id"))
            .audit_refusals(),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/accounts/{account_id}/password",
        Row::tenant(P::AccountsManage)
            .audit(a::ACCOUNT_PASSWORD_RESET, Some("account_id"))
            .audit_refusals(),
    );
    // Even the names of a secret's fields are sensitive: the reads need the
    // same permission as the writes.
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/secrets",
        Row::tenant(P::SecretsManage)
            .audit(a::SECRET_CREATE, None)
            .audit_refusals(),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/secrets",
        Row::tenant(P::SecretsManage),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/secrets/{name}",
        Row::tenant(P::SecretsManage),
    );
    t.add(
        put.clone(),
        "/v1/tenants/{tenant_id}/secrets/{name}",
        Row::tenant(P::SecretsManage)
            .audit(a::SECRET_ROTATE, Some("name"))
            .audit_refusals(),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/secrets/{name}",
        Row::tenant(P::SecretsManage)
            .audit(a::SECRET_DELETE, Some("name"))
            .audit_refusals(),
    );
    // The keys a tenant trusts for package signing (CLOACINA-A-0018): the
    // tenant admin manages them, and a platform admin for any tenant. The
    // list needs the same permission as the writes, like API keys.
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/trusted-keys",
        Row::tenant(P::TrustedKeysManage)
            .audit(a::TRUSTED_KEY_ADD, None)
            .audit_refusals(),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/trusted-keys",
        Row::tenant(P::TrustedKeysManage),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/trusted-keys/{key_id}",
        Row::tenant(P::TrustedKeysManage)
            .audit(a::TRUSTED_KEY_REVOKE, Some("key_id"))
            .audit_refusals(),
    );
    // CLOACINA-T-1372: the settings of a tenant; the tenant admin sets them,
    // and a platform admin for any tenant.
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/settings",
        Row::tenant(P::SettingsManage),
    );
    t.add(
        Method::PATCH,
        "/v1/tenants/{tenant_id}/settings",
        Row::tenant(P::SettingsManage)
            .audit(a::SETTINGS_SET, Some("tenant_id"))
            .audit_refusals(),
    );
    // CLOACINA-T-1483: the package sources of a tenant are settings too; the
    // tenant admin sets them, and a platform admin for any tenant.
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/package-sources",
        Row::tenant(P::SettingsManage),
    );
    t.add(
        put.clone(),
        "/v1/tenants/{tenant_id}/package-sources/{name}",
        Row::tenant(P::SettingsManage)
            .audit(a::PACKAGE_SOURCE_SET, Some("name"))
            .audit_refusals(),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/package-sources/{name}",
        Row::tenant(P::SettingsManage)
            .audit(a::PACKAGE_SOURCE_DELETE, Some("name"))
            .audit_refusals(),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/fleet/provision",
        Row::tenant(P::FleetScale).audit(a::FLEET_PROVISION, Some("tenant_id")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/fleet/deprovision",
        Row::tenant(P::FleetScale).audit(a::FLEET_DEPROVISION, Some("tenant_id")),
    );
    // The roster: the handler gives a tenant admin its own tenant's agents.
    t.add(get.clone(), "/v1/agents", Row::caller(P::AgentsRead));

    // ----- Tenant: reads -----
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/limits",
        Row::tenant(P::LimitsRead),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/limits/priority",
        Row::tenant(P::LimitsRead),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/pools",
        Row::tenant(P::PoolsRead),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/pools/{pool}",
        Row::tenant(P::PoolsRead),
    );
    t.add(
        get.clone(),
        "/v1/tenants/{tenant_id}/fleet",
        Row::tenant(P::FleetRead),
    );
    for path in [
        "/v1/tenants/{tenant_id}/workflows",
        "/v1/tenants/{tenant_id}/workflows/{name}",
        "/v1/tenants/{tenant_id}/workflows/{name}/source",
        "/v1/tenants/{tenant_id}/workflows/{name}/versions",
        // CLOACINA-T-1576: the detail of one version, in service or not.
        "/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}",
        "/v1/tenants/{tenant_id}/workflows/{name}/instances",
        "/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
        // Backfills (CLOACINA-T-1020): list and read one.
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills",
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}",
    ] {
        t.add(get.clone(), path, Row::tenant(P::WorkflowsRead));
    }
    for path in [
        "/v1/tenants/{tenant_id}/triggers",
        "/v1/tenants/{tenant_id}/triggers/{name}",
        "/v1/tenants/{tenant_id}/triggers/{name}/interface",
    ] {
        t.add(get.clone(), path, Row::tenant(P::TriggersRead));
    }
    for path in [
        "/v1/tenants/{tenant_id}/executions",
        "/v1/tenants/{tenant_id}/executions/{exec_id}",
        "/v1/tenants/{tenant_id}/executions/{exec_id}/events",
        "/v1/tenants/{tenant_id}/executions/{exec_id}/tasks",
        // CLOACINA-T-1091: the output of each attempt, read as the run is.
        "/v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output",
        // CLOACINA-T-1507: the context values of a run, read as the run is.
        "/v1/tenants/{tenant_id}/executions/{exec_id}/context",
    ] {
        t.add(get.clone(), path, Row::tenant(P::ExecutionsRead));
    }

    // ----- Tenant: writes -----
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows",
        Row::tenant(P::PackagesPublish).audit(a::PACKAGE_UPLOAD, None),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate",
        Row::tenant(P::PackagesPublish).audit(a::PACKAGE_ACTIVATE, Some("name")),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/{version}",
        Row::tenant(P::PackagesPublish).audit(a::PACKAGE_DELETE, Some("name")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/pause",
        Row::tenant(P::WorkflowsOperate).audit(a::WORKFLOW_PAUSE, Some("name")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/resume",
        Row::tenant(P::WorkflowsOperate).audit(a::WORKFLOW_RESUME, Some("name")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/instances",
        Row::tenant(P::WorkflowsOperate).audit(a::INSTANCE_CREATE, None),
    );
    t.add(
        delete.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
        Row::tenant(P::WorkflowsOperate).audit(a::INSTANCE_DELETE, Some("instance")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/execute",
        // CLOACINA-T-1045: the run may ask for a priority; the handler holds
        // it to the highest priority the principal may set.
        Row::tenant(P::WorkflowsRun)
            .audit(a::WORKFLOW_RUN, Some("name"))
            .limit(LimitKind::MaxPriority),
    );
    // Backfills (CLOACINA-T-1020) start and stop runs of a workflow by hand.
    // The id of a new backfill is made by the handler, which notes it.
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills",
        Row::tenant(P::WorkflowsRun).audit(a::BACKFILL_CREATE, None),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/cancel",
        Row::tenant(P::WorkflowsRun).audit(a::BACKFILL_CANCEL, Some("id")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/workflows/{name}/backfills/{id}/retry",
        Row::tenant(P::WorkflowsRun).audit(a::BACKFILL_RETRY, Some("id")),
    );
    // CLOACINA-T-1166: cancel a run, as a backfill cancel stops one.
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/executions/{exec_id}/cancel",
        Row::tenant(P::WorkflowsRun).audit(a::EXECUTION_CANCEL, Some("exec_id")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/triggers/{name}/pause",
        Row::tenant(P::TriggersOperate).audit(a::TRIGGER_PAUSE, Some("name")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/triggers/{name}/resume",
        Row::tenant(P::TriggersOperate).audit(a::TRIGGER_RESUME, Some("name")),
    );
    t.add(
        post.clone(),
        "/v1/tenants/{tenant_id}/triggers/{name}/fire",
        Row::tenant(P::TriggersOperate).audit(a::TRIGGER_FIRE, Some("name")),
    );

    // ----- Graphs: the handler reads the tenant from the key -----
    for path in [
        "/v1/health/accumulators",
        "/v1/health/reactors",
        "/v1/health/reactors/{name}/fires",
        "/v1/health/reactors/{name}/fires/timeseries",
        "/v1/health/reactors/{name}/interface",
        "/v1/health/accumulators/{name}/interface",
        "/v1/health/graphs",
        "/v1/health/graphs/{name}",
    ] {
        t.add(get.clone(), path, Row::caller(P::GraphsRead));
    }
    t.add(
        post.clone(),
        "/v1/health/reactors/{name}/fire",
        Row::caller(P::ReactorsOperate).audit(a::REACTOR_FIRE, Some("name")),
    );
    t.add(
        post.clone(),
        "/v1/health/accumulators/{name}/inject",
        Row::caller(P::AccumulatorsInject).audit(a::ACCUMULATOR_INJECT, Some("name")),
    );

    // ----- WebSockets: the upgrade request goes through the same check -----
    // Every frame of the accumulator socket is an inject: the connect needs
    // the permission and is the audited event.
    t.add(
        get.clone(),
        "/v1/ws/accumulator/{name}",
        Row::caller(P::AccumulatorsInject)
            .ticket()
            .audit(a::ACCUMULATOR_CONNECT, Some("name")),
    );
    // A reader may connect and read the state. Fire, pause and resume are
    // checked and audited for each command (`routes/ws.rs`).
    t.add(
        get.clone(),
        "/v1/ws/reactor/{name}",
        Row::caller(P::GraphsRead).ticket(),
    );
    t.add(
        get.clone(),
        "/v1/ws/delivery/{recipient}",
        Row::by_recipient().ticket(),
    );

    // ----- Agents: a key of role `agent` only -----
    t.add(
        post.clone(),
        "/v1/agent/register",
        Row::caller(P::AgentAct).audit(a::AGENT_REGISTER, None),
    );
    t.add(
        post.clone(),
        "/v1/agent/heartbeat",
        Row::caller(P::AgentAct).no_audit("one every few seconds for each agent"),
    );
    t.add(
        post.clone(),
        "/v1/agent/keys",
        Row::caller(P::AgentAct).audit(a::AGENT_KEYS, None),
    );
    t.add(
        post.clone(),
        "/v1/agent/key",
        Row::caller(P::AgentAct).audit(a::AGENT_KEY_RENEW, None),
    );
    t.add(
        post.clone(),
        "/v1/agent/result",
        Row::caller(P::AgentAct)
            .no_audit("one for each task; the execution history holds the outcome"),
    );
    // CLOACINA-T-1058: a packet the agent cannot decode, named by its push id.
    t.add(
        post.clone(),
        "/v1/agent/undecodable",
        Row::caller(P::AgentAct)
            .no_audit("one for each refused packet; the execution history holds the outcome"),
    );
    for path in [
        "/v1/agent/artifact/{digest}",
        "/v1/agent/source/{digest}",
        // CLOACINA-T-1073: the vendored Python dependencies of a package.
        "/v1/agent/python-vendor/{digest}",
        "/v1/agent/providers/{digest}",
    ] {
        t.add(get.clone(), path, Row::caller(P::AgentAct));
    }

    t
}

// ---------------------------------------------------------------------------
// The routes the router registered, and the start-up check
// ---------------------------------------------------------------------------

/// A router that records each route that it registers. Thus the start-up check
/// can compare the routes with the table (axum does not list its routes).
///
/// Each route of the server goes through this type.
pub struct RouteSet<S = AppState> {
    prefix: &'static str,
    router: Router<S>,
    registered: Vec<(Method, String)>,
}

impl<S: Clone + Send + Sync + 'static> RouteSet<S> {
    /// Routes under `prefix` (`""` or `"/v1"`). The paths do not include it.
    pub fn new(prefix: &'static str) -> Self {
        RouteSet {
            prefix,
            router: Router::new(),
            registered: Vec::new(),
        }
    }

    /// Registers `method_router` for `method` on `path`.
    pub fn add(mut self, method: Method, path: &str, method_router: MethodRouter<S>) -> Self {
        self.registered
            .push((method, format!("{}{}", self.prefix, path)));
        self.router = self.router.route(path, method_router);
        self
    }

    /// Registers `handler` for `GET` on `path`.
    pub fn get<H, T>(self, path: &str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::GET, path, axum::routing::get(handler))
    }

    /// Registers `handler` for `POST` on `path`.
    pub fn post<H, T>(self, path: &str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::POST, path, axum::routing::post(handler))
    }

    /// Registers `handler` for `PUT` on `path`.
    pub fn put<H, T>(self, path: &str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::PUT, path, axum::routing::put(handler))
    }

    /// Registers `handler` for `DELETE` on `path`.
    pub fn delete<H, T>(self, path: &str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::DELETE, path, axum::routing::delete(handler))
    }

    /// Registers `handler` for `PATCH` on `path`.
    pub fn patch<H, T>(self, path: &str, handler: H) -> Self
    where
        H: Handler<T, S>,
        T: 'static,
    {
        self.add(Method::PATCH, path, axum::routing::patch(handler))
    }

    /// The routes registered so far, with the prefix.
    pub fn registered(&self) -> &[(Method, String)] {
        &self.registered
    }

    /// The axum router and the routes it holds.
    pub fn into_parts(self) -> (Router<S>, Vec<(Method, String)>) {
        (self.router, self.registered)
    }
}

/// Why the routes and the table do not agree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoverageError {
    /// Routes the router serves that have no row.
    pub routes_without_row: Vec<String>,
    /// Rows for a route the router does not serve.
    pub rows_without_route: Vec<String>,
    /// Rows that contradict themselves ([`AuthzTable::faults`]).
    pub faults: Vec<String>,
}

impl std::fmt::Display for CoverageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "the routes and the authorization table do not agree (routes/authz.rs):"
        )?;
        for r in &self.routes_without_row {
            writeln!(f, "  route with no row: {r}")?;
        }
        for r in &self.rows_without_route {
            writeln!(f, "  row with no route: {r}")?;
        }
        for r in &self.faults {
            writeln!(f, "  bad row: {r}")?;
        }
        Ok(())
    }
}

impl std::error::Error for CoverageError {}

/// Compares the routes that the router registered with the table, in both
/// directions. The server calls it before it listens, and exits on an error.
///
/// # Errors
///
/// Returns a [`CoverageError`] when a registered route has no row, when a row
/// has no registered route, or when the table has faults.
pub fn check_coverage(
    registered: &[(Method, String)],
    table: &AuthzTable,
) -> Result<(), CoverageError> {
    let mut err = CoverageError {
        faults: table.faults(),
        ..Default::default()
    };
    for (method, path) in registered {
        if table.get(method, path).is_none() {
            err.routes_without_row.push(format!("{method} {path}"));
        }
    }
    for r in table.rows() {
        if !registered
            .iter()
            .any(|(m, p)| *m == r.method && p == r.path)
        {
            err.rows_without_route
                .push(format!("{} {}", r.method, r.path));
        }
    }
    err.routes_without_row.sort();
    err.rows_without_route.sort();
    if err == CoverageError::default() {
        Ok(())
    } else {
        Err(err)
    }
}

// ---------------------------------------------------------------------------
// The middleware
// ---------------------------------------------------------------------------

fn deny_response(reason: &str) -> Response {
    let err = match reason {
        DENY_PLATFORM => ApiError::forbidden("admin_required", "admin access required"),
        DENY_TENANT => ApiError::forbidden("tenant_access_denied", "access denied for this tenant"),
        _ => ApiError::forbidden("insufficient_permissions", "insufficient permissions"),
    };
    err.into_response()
}

fn unclassified() -> Response {
    ApiError::forbidden("authz_unclassified", "route not authorized").into_response()
}

/// What a request gives as proof. The guard reads it before any await, because
/// a request body is not `Sync`.
struct Offered {
    /// The value of the `Authorization` header.
    authorization: Option<String>,
    /// The value of `?token=`.
    ticket: Option<String>,
}

impl Offered {
    fn of(request: &Request) -> Offered {
        Offered {
            authorization: request
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            ticket: Query::<crate::routes::ws::WsAuthQuery>::try_from_uri(request.uri())
                .ok()
                .and_then(|q| q.0.token),
        }
    }
}

/// The key of a request, by the credential its row accepts.
async fn authenticate(
    state: &AppState,
    credential: Credential,
    offered: Offered,
) -> Result<Option<AuthenticatedKey>, Box<Response>> {
    use crate::routes::ws::record_ws_auth_failure;
    match credential {
        Credential::Nothing => Ok(None),
        Credential::Bearer => {
            // A REST route takes the exact `Bearer ` prefix, as before.
            let Some(token) = offered
                .authorization
                .as_deref()
                .and_then(|v| v.strip_prefix("Bearer "))
            else {
                return Err(Box::new(
                    ApiError::unauthorized("missing or malformed Authorization header")
                        .into_response(),
                ));
            };
            validate_token(state, token)
                .await
                .map(Some)
                .map_err(|e| Box::new(e.into_response()))
        }
        Credential::BearerOrTicket => {
            let bearer = offered.authorization.as_deref().and_then(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            });
            if let Some(token) = bearer {
                return validate_token(state, token).await.map(Some).map_err(|e| {
                    // CLOACINA-T-1242: the bearer API key is not valid.
                    record_ws_auth_failure("invalid_key");
                    // CLOACINA-T-1083: an expired key keeps its own code.
                    if e.code == crate::routes::auth::KEY_EXPIRED_CODE {
                        return Box::new(e.into_response());
                    }
                    Box::new(ApiError::unauthorized("invalid bearer token").into_response())
                });
            }
            // A value in `?token=` is a single-use ticket, never an API key.
            let Some(ticket) = offered.ticket else {
                record_ws_auth_failure("not_authorized");
                return Err(Box::new(
                    ApiError::unauthorized("missing auth token").into_response(),
                ));
            };
            match state.ws_tickets.consume(&ticket).await {
                Some(key) => Ok(Some(key)),
                None => {
                    record_ws_auth_failure("ticket_expired");
                    Err(Box::new(
                        ApiError::unauthorized("invalid or expired WebSocket ticket")
                            .into_response(),
                    ))
                }
            }
        }
    }
}

fn ran_ok(status: StatusCode) -> bool {
    status.is_success() || status == StatusCode::SWITCHING_PROTOCOLS
}

fn param_of(params: &[(String, String)], name: &str) -> Option<String> {
    params
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
}

/// The path parameters of a refused request that the audit record can hold:
/// a tenant that exists, and a UUID in an ID parameter (CLOACINA-T-1789).
///
/// Each other value is text of the caller. It can be a key or a password that
/// the caller put in the wrong place, and the audit rows stay for ever.
struct KnownParams(Vec<(String, String)>);

impl KnownParams {
    async fn of(state: &AppState, key: &AuthenticatedKey, params: &[(String, String)]) -> Self {
        let mut known = Vec::new();
        for (name, value) in params {
            let keep = match name.as_str() {
                "tenant_id" | "schema_name" => tenant_is_known(state, key, value).await,
                name => (name == "id" || name.ends_with("_id")) && is_uuid(value),
            };
            if keep {
                known.push((name.clone(), value.clone()));
            }
        }
        KnownParams(known)
    }

    /// The template of the route with the known values filled in.
    fn path(&self, template: &str) -> String {
        self.0
            .iter()
            .fold(template.to_string(), |path, (name, value)| {
                path.replace(&format!("{{{name}}}"), value)
            })
    }

    /// The tenant of a `denied` row: the tenant in the path when it exists,
    /// or `default` on a route with no tenant in its path.
    fn tenant(&self, params: &[(String, String)], default: Option<&str>) -> Option<String> {
        if param_of(params, "tenant_id").is_some() {
            return param_of(&self.0, "tenant_id");
        }
        default.map(str::to_string)
    }
}

/// True for the form with hyphens only. The parser of the `uuid` crate also
/// accepts 32 hexadecimal digits, and a secret can have that form.
fn is_uuid(text: &str) -> bool {
    text.len() == 36 && uuid::Uuid::try_parse(text).is_ok()
}

async fn tenant_is_known(state: &AppState, key: &AuthenticatedKey, tenant: &str) -> bool {
    if tenant == "public" || key.tenant_id.as_deref() == Some(tenant) {
        return true;
    }
    match DatabaseAdmin::new(state.database.clone())
        .list_tenant_schemas()
        .await
    {
        Ok(tenants) => tenants.iter().any(|t| t == tenant),
        Err(e) => {
            warn!(error = %e, "audit: could not read the tenants; the row does not name the tenant");
            false
        }
    }
}

/// Writes the audit rows of a request that the handler answered.
#[allow(clippy::too_many_arguments)]
async fn write_audit(
    state: &AppState,
    key: Option<&AuthenticatedKey>,
    row: &Row,
    default_tenant: Option<&str>,
    params: &[(String, String)],
    status: StatusCode,
    code: Option<ErrorCode>,
    notes: audit::Notes,
) {
    let Audit::Action {
        action,
        target,
        noted_only,
    } = row.audit
    else {
        return;
    };
    if notes.noted.is_empty() {
        if noted_only {
            return;
        }
        // The handler noted nothing: the row of the route gives the target.
        // A request with no key and no note (a failed login) has no actor.
        let Some(key) = key else { return };
        if row.audit_refusals && status.is_client_error() {
            let known = KnownParams::of(state, key, params).await;
            let reason = code.map_or("refused", |c| c.0);
            let target = target.and_then(|name| {
                // This answer names a pool that the tenant has.
                let source = if reason == "pool_has_agents" {
                    params
                } else {
                    &known.0
                };
                param_of(source, name)
            });
            let event = AuditEvent::denied(action, target, serde_json::json!({ "reason": reason }));
            let tenant = known.tenant(params, default_tenant);
            audit::record(state, key, tenant.as_deref(), event).await;
            return;
        }
        if !ran_ok(status) {
            return;
        }
        let event = match target.and_then(|name| param_of(params, name)) {
            Some(t) => AuditEvent::ok(action, t),
            None => AuditEvent::ok_untargeted(action),
        };
        audit::record(state, key, default_tenant, event).await;
        return;
    }
    for noted in notes.noted {
        if noted.event.action() != action {
            warn!(
                noted = noted.event.action().name,
                row = action.name,
                "audit: the handler noted another action than its route's row; the row wins"
            );
        }
        let event = noted.event.with_action(action);
        match (noted.actor, key) {
            (Some(actor), _) => {
                audit::record_as(state, actor, noted.tenant.as_deref(), event).await
            }
            (None, Some(key)) => audit::record(state, key, noted.tenant.as_deref(), event).await,
            (None, None) => warn!(
                action = action.name,
                "audit: a note with no actor on a route with no key; no row written"
            ),
        }
    }
}

/// The middleware of each `/v1` route.
///
/// 1. Find the row of the matched route. No row: refused.
/// 2. Authenticate as the row says. The key goes into the request extensions,
///    for the handler.
/// 3. Run the matcher. A refusal on an audited route writes a `denied` row.
/// 4. Call the handler, then write the audit row of the route. A row with
///    [`Row::audit_refusals`] also writes a refusal of the handler.
// Cognitive complexity 36 (limit 25), 15 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let matched_path = match request.extensions().get::<MatchedPath>() {
        // Inside the `/v1` nest the matched path may come with or without
        // the prefix; the table holds the full path.
        Some(mp) if mp.as_str().starts_with("/v1/") => mp.as_str().to_string(),
        Some(mp) => format!("/v1{}", mp.as_str()),
        None => {
            warn!(%method, "authz: no matched path; refused");
            return unclassified();
        }
    };
    let Some(row) = state.authz_table.get(&method, &matched_path).copied() else {
        warn!(%method, path = %matched_path, "authz: route with no row; refused");
        return unclassified();
    };

    let offered = Offered::of(&request);
    let key = match authenticate(&state, row.credential, offered).await {
        Ok(key) => key,
        Err(response) => return *response,
    };

    let (mut parts, body) = request.into_parts();
    let params: Vec<(String, String)> = RawPathParams::from_request_parts(&mut parts, &state)
        .await
        .map(|p| {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let param = |name: &str| param_of(&params, name);
    let mut request = Request::from_parts(parts, body);

    let Some(key) = key else {
        // A public row: nothing to match. The handler notes its own audit
        // row (a login names the key it minted).
        let (response, notes) = audit::collect_notes(next.run(request)).await;
        let status = response.status();
        write_audit(&state, None, &row, None, &params, status, None, notes).await;
        return response;
    };
    record_auth_span_fields(&tracing::Span::current(), &key);
    let principal = Principal::from_key(&key);

    // The scope, and the tenant an audit row of this request belongs to.
    let (scope, tenant) = match row.scope {
        Scope::Platform => (ResolvedScope::Platform, None),
        Scope::Caller => (ResolvedScope::Caller, key.tenant_id.clone()),
        Scope::TenantPath => match param("tenant_id") {
            Some(t) => (ResolvedScope::Tenant(t.clone()), Some(t)),
            None => {
                warn!(path = %matched_path, "authz: a tenant row with no tenant in the path; refused");
                return deny_response(DENY_TENANT);
            }
        },
        Scope::Public => {
            // `AuthzTable::faults` refuses a public row with a credential.
            return unclassified();
        }
    };
    let need = match row.need {
        Need::Permission(p) => Some(p),
        Need::ByRecipient => param("recipient")
            .as_deref()
            .and_then(permission_for_recipient),
        Need::Nothing => None,
    };
    let decision = match need {
        Some(need) => evaluate(&principal, &scope, need),
        // A recipient of no known kind, or a row that needs nothing but has
        // a key: no permission can be held.
        None => Decision::Deny(DENY_ROLE),
    };

    if let Decision::Deny(reason) = decision {
        if row.credential == Credential::BearerOrTicket {
            crate::routes::ws::record_ws_auth_failure("not_authorized");
        }
        if let Audit::Action { action, .. } = row.audit {
            let known = KnownParams::of(&state, &key, &params).await;
            let event = AuditEvent::denied(
                action,
                None,
                serde_json::json!({ "reason": reason, "path": known.path(&matched_path) }),
            );
            let tenant = known.tenant(&params, tenant.as_deref());
            audit::record(&state, &key, tenant.as_deref(), event).await;
        }
        return deny_response(reason);
    }

    request.extensions_mut().insert(key.clone());
    request.extensions_mut().insert(Grant {
        limits: principal.limits,
    });
    let (response, notes) = audit::collect_notes(next.run(request)).await;
    let status = response.status();
    let code = response.extensions().get::<ErrorCode>().copied();
    write_audit(
        &state,
        Some(&key),
        &row,
        tenant.as_deref(),
        &params,
        status,
        code,
        notes,
    )
    .await;
    response
}

// ---------------------------------------------------------------------------
// The docs tables
// ---------------------------------------------------------------------------

fn scope_text(scope: Scope) -> &'static str {
    match scope {
        Scope::Public => "public",
        Scope::Platform => "platform",
        Scope::TenantPath => "tenant in the path",
        Scope::Caller => "caller's key",
    }
}

/// The tables of the authorization reference page: the roles, and each route.
pub fn render_markdown(table: &AuthzTable) -> String {
    let mut out = String::new();
    out.push_str("#### Permissions and roles\n\n");
    out.push_str(
        "| Permission | Allows | `read` | `write` | `admin` | `agent` | Platform admin flag |\n",
    );
    out.push_str("|---|---|---|---|---|---|---|\n");
    for p in Permission::ALL {
        let mark = |yes: bool| if yes { "yes" } else { "" };
        out.push_str(&format!(
            "| `{}` | {} | {} | {} | {} | {} | {} |\n",
            p.name(),
            p.allows(),
            mark(Role::Read.grants(p)),
            mark(Role::Write.grants(p)),
            mark(Role::Admin.grants(p)),
            mark(Role::Agent.grants(p)),
            if NOT_GRANTED_BY_PLATFORM_FLAG.contains(&p) {
                "no"
            } else {
                "yes"
            },
        ));
    }
    out.push_str("\n#### Every route\n\n");
    out.push_str("| Method | Path | Scope | Permission | Audit |\n");
    out.push_str("|---|---|---|---|---|\n");
    for r in table.rows() {
        let need = match r.row.need {
            Need::Nothing => "none".to_string(),
            Need::Permission(p) => format!("`{}`", p.name()),
            Need::ByRecipient => "by recipient".to_string(),
        };
        let audit = match r.row.audit {
            Audit::Read => "none (read)".to_string(),
            Audit::Action {
                action,
                noted_only: true,
                ..
            } => format!("`{}`, only for what the handler notes", action.name),
            Audit::Action { action, .. } => format!("`{}`", action.name),
            Audit::NoRow(why) => format!("none: {why}"),
        };
        out.push_str(&format!(
            "| {} | `{}` | {} | {} | {} |\n",
            r.method,
            r.path,
            scope_text(r.row.scope),
            need,
            audit
        ));
    }
    out
}

#[cfg(test)]
mod tests;
