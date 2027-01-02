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

//! Public API contract types for `cloacina-server`.
//!
//! This crate is the single source of truth for each type that crosses the
//! wire between `cloacina-server` and its clients. These are the REST
//! request/response DTOs and the WebSocket message protocols. The server uses
//! these types in its route handlers. The Rust client crate
//! (`cloacina-client`) returns them. The OpenAPI document comes from them.
//!
//! ## Design constraints
//!
//! - **No server internals.** No diesel, no engine types, no axum. Anything
//!   here is public contract — IDs are `String` (UUID-formatted), timestamps
//!   are `String` (RFC 3339), matching what the server has always emitted.
//! - **Wire-format stable.** The serialized output of these types is
//!   byte-compatible with the ad-hoc `serde_json::json!` responses that they
//!   replace. A change here is an API change, and it must go in a release.

#![warn(missing_docs)]

pub mod audit;
pub mod auth;
pub mod backfills;
pub mod common;
pub mod compiler;
pub mod delivery;
pub mod error;
pub mod executions;
pub mod fleet;
pub mod health;
pub mod input_interface;
pub mod instances;
pub mod keys;
pub mod operations;
pub mod package_sources;
pub mod priority;
pub mod reactor;
pub mod resources;
pub mod retry_hint;
pub mod secrets;
pub mod tenants;
pub mod tenants_file;
pub mod triggers;
pub mod trusted_keys;
pub mod version;
pub mod workflows;

pub use audit::{AuditEventInfo, AuditListResponse, ListAuditQuery};
pub use auth::{
    AuthMethodsResponse, DEFAULT_LOGIN_METHOD, DEFAULT_LOGIN_METHODS, LoginMethod,
    parse_login_methods,
};
pub use backfills::{
    BackfillDetail, BackfillFailedInterval, BackfillProgress, BackfillSummary,
    CreateBackfillRequest, ListBackfillsQuery, RetryBackfillRequest,
};
pub use common::{ListResponse, TenantListResponse};
pub use compiler::{CompilerStatus, CompilerTenantQueue};
pub use delivery::{ClientMessage, DELIVERY_PROTOCOL_VERSION, EnvelopeError, ServerMessage};
pub use error::ErrorBody;
pub use executions::{
    CancelExecutionResponse, ExecuteRequest, ExecuteResponse, ExecutionContextResponse,
    ExecutionDetail, ExecutionEvent, ExecutionEventsResponse, ExecutionFailedTask,
    ExecutionPackage, ExecutionSummary, ExecutionTasksResponse, ExecutionTrigger,
    ExecutionWaitingTask, ListExecutionsQuery, StoredContext, TaskAttemptErrorDetail,
    TaskAttemptOutputDetail, TaskContextDetail, TaskExecutionDetail, TaskOutputQuery,
    TaskOutputResponse, TaskWaitReason,
};
pub use fleet::{
    AGENT_POOL_CAPABILITY_PREFIX, AgentEgressPort, AgentEgressPortInfo, AgentEgressRule,
    AgentEgressRuleInfo, AgentInfo, AgentPoolInfo, AgentPoolSecretFile, AgentPoolSecretFileInfo,
    AgentPoolSettings, AgentPoolSettingsInfo, DEFAULT_AGENT_POOL, DEFAULT_AGENT_RESERVED_MEMORY,
    DEFAULT_AGENT_RESERVED_MEMORY_BYTES, FleetScaleInfo, POOL_SECRET_FILES_ROOT,
    SetAgentLimitRequest, TenantAgentLimitInfo, agent_pool_of,
};
pub use health::{
    AccumulatorStatus, GraphNodeDoc, GraphNodeKind, GraphStatus, GraphTopology, GraphTopologyEdge,
    GraphTopologyNode, ReactorFire, ReactorFireTimeseries, ReactorStatus,
};
pub use input_interface::{DeclaredSurface, InputSlot};
pub use instances::{
    CreateInstanceRequest, DeleteInstanceResponse, ListInstancesQuery, WorkflowInstanceSummary,
};
pub use keys::{
    CreateKeyRequest, KeyCreatedResponse, KeyInfo, KeyRevokedResponse, KeyRole, UpdateKeyRequest,
    WsTicketResponse,
};
pub use operations::{OpsMetricsEvent, ReconcilerStatus, ServerHealthLite};
pub use package_sources::{
    PackageSourceDeletedResponse, PackageSourceInfo, PackageSourceKind, SetPackageSourceRequest,
};
pub use priority::{
    DEFAULT_PRIORITY, DEFAULT_PRIORITY_AGING_INTERVAL, HIGHEST_PRIORITY, LOWEST_PRIORITY,
    PriorityGrant, aged_priority, aging_steps, clamp_priority, validate_priority,
};
pub use reactor::{
    FireMode, FireModeInfo, FireReactorRequest, FireReactorResponse, InjectAccumulatorRequest,
    InjectAccumulatorResponse, ReactorCommand, ReactorResponse,
};
pub use resources::{
    MAX_POOL_NAME_LEN, Quantity, TaskPlacement, parse_cpu_millis, parse_memory_bytes,
    validate_pool_name,
};
pub use retry_hint::RetryHint;
pub use secrets::{
    CreateSecretRequest, RotateSecretRequest, SECRET_KIND_KUBERNETES, SECRET_KIND_STORED,
    SecretDeletedResponse, SecretMetadataResponse,
};
pub use tenants::{
    CreateTenantRequest, ManagedBy, SetTenantPriorityLimitRequest, TenantCreatedResponse,
    TenantPriorityLimitInfo, TenantRemovedResponse, TenantSettingsInfo, TenantSummary,
    UpdateTenantSettingsRequest,
};
pub use tenants_file::{TenantDeclarationInfo, TenantsFileStatus};
pub use triggers::{
    FireTriggerRequest, FireTriggerResponse, FiredExecution, ListTriggersQuery, NotStartedWorkflow,
    TriggerDetailResponse, TriggerExecution, TriggerPauseResponse, TriggerScheduleInfo,
    TriggerScheduleSummary,
};
pub use trusted_keys::{AddTrustedKeyRequest, TrustedKeyRevokedResponse, TrustedKeySummary};
pub use workflows::{
    ListWorkflowsQuery, NeedsNewBuild, PackageNeedingNewBuild, PackageSource,
    WorkflowDeletedResponse, WorkflowDetail, WorkflowPauseResponse, WorkflowSourceFile,
    WorkflowSourceResponse, WorkflowSummary, WorkflowTaskNode, WorkflowUploadedResponse,
    WorkflowVersionActivatedResponse, WorkflowVersionSummary,
};
