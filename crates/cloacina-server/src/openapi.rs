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

//! The assembly of the OpenAPI document.
//!
//! Each route of the server has a `#[utoipa::path]` annotation. This module
//! collects them into one document. The server serves it at `/openapi.json`,
//! and the `emit-openapi` subcommand writes it. The committed copy is at
//! `docs/public/openapi.json`. The docs site publishes it at its root and
//! renders it as the HTTP API reference. `angreal docs spec-check` fails CI
//! when the two do not agree.
//!
//! Scope: each route that the router mounts. The agent protocol routes
//! (`/v1/agent/*`) are in it with free-form bodies: their types are in
//! `cloacina-fleet-protocol`. The WebSocket routes are in it as upgrade requests (auth
//! and the refusals before the upgrade). The frames after the upgrade are in
//! `docs/src/content/docs/reference/websocket-protocol.md`, because OpenAPI
//! cannot describe them.

use cloacina_api_types::{
    AccumulatorStatus, AgentInfo, BackfillDetail, BackfillFailedInterval, BackfillProgress,
    BackfillSummary, CancelExecutionResponse, CompilerStatus, CreateBackfillRequest,
    CreateInstanceRequest, CreateKeyRequest, CreateTenantRequest, DeclaredSurface,
    DeleteInstanceResponse, ErrorBody, ExecuteRequest, ExecuteResponse, ExecutionContextResponse,
    ExecutionDetail, ExecutionEvent, ExecutionEventsResponse, ExecutionSummary,
    ExecutionTasksResponse, FireMode, FireReactorRequest, FireReactorResponse, GraphNodeDoc,
    GraphNodeKind, GraphStatus, GraphTopology, GraphTopologyEdge, GraphTopologyNode,
    InjectAccumulatorRequest, InjectAccumulatorResponse, InputSlot, KeyCreatedResponse, KeyInfo,
    KeyRevokedResponse, KeyRole, ListResponse, ReactorFire, ReactorFireTimeseries, ReactorStatus,
    RetryBackfillRequest, SecretDeletedResponse, SecretMetadataResponse, StoredContext,
    TaskAttemptErrorDetail, TaskAttemptOutputDetail, TaskContextDetail, TaskExecutionDetail,
    TaskOutputResponse, TaskWaitReason, TenantCreatedResponse, TenantListResponse,
    TenantRemovedResponse, TenantSummary, TriggerDetailResponse, TriggerExecution,
    TriggerPauseResponse, TriggerScheduleInfo, TriggerScheduleSummary, WorkflowDeletedResponse,
    WorkflowDetail, WorkflowInstanceSummary, WorkflowPauseResponse, WorkflowSourceFile,
    WorkflowSourceResponse, WorkflowSummary, WorkflowTaskNode, WorkflowUploadedResponse,
    WorkflowVersionActivatedResponse, WorkflowVersionSummary, WsTicketResponse,
};
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi, ToSchema};

/// The multipart form of a workflow package upload. This type is for the
/// spec only: the handler reads the fields `file` and `signature` by name.
#[derive(ToSchema)]
#[allow(dead_code)] // Only the OpenAPI schema uses this type.
pub struct PackageUploadForm {
    /// The `.cloacina` package archive.
    #[schema(format = Binary, content_media_type = "application/octet-stream")]
    pub file: String,
    /// The detached signature of the archive: the JSON text of the `.sig`
    /// file that `cloacinactl package pack --sign` writes (`version`,
    /// `algorithm`, `package_hash`, `key_fingerprint`, `signature`,
    /// `signed_at`). Ed25519 over the SHA-256 of the archive. The upload needs it
    /// when the server requires signed packages. The server checks it each time
    /// an upload sends it. An upload with no signature leaves out the field: the
    /// field has no null value.
    #[schema(required = false)]
    pub signature: String,
}

/// `GET /openapi.json`: the router serves [`openapi_json`] from a closure.
/// This function is for the spec only, so that the document lists its own
/// route.
#[utoipa::path(
    get,
    path = "/openapi.json",
    summary = "This API document",
    description = "The OpenAPI document of the server, the same one `cloacina-server emit-openapi` writes.",
    tag = "health",
    responses(
        (status = 200, description = "This document", body = Object),
    )
)]
#[allow(dead_code)] // Only the OpenAPI path macro uses this function.
fn openapi_document() {}

/// Adds the bearer API-key security scheme. Each authenticated path refers
/// to it as `api_key`.
struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "api_key",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some(
                        "Cloacina API key, sent as `Authorization: Bearer <key>`. \
                         Tenant scope is carried by the key itself; tenant-scoped \
                         routes additionally name the tenant in the path.",
                    ))
                    .build(),
            ),
        );
    }
}

/// Whether the operation takes a JSON request body.
fn has_json_body(operation: &utoipa::openapi::path::Operation) -> bool {
    matches!(
        operation.request_body.as_ref(),
        Some(utoipa::openapi::RefOr::T(body)) if body.content.contains_key("application/json")
    )
}

/// Adds the answers to a JSON body that the server cannot read
/// (CLOACINA-T-1240) to each operation with a JSON request body. These are
/// `400 invalid_request` when the operation lists no 400, and `413
/// body_too_large`. Both use the `ErrorBody` envelope.
struct BodyErrorAddon;

impl Modify for BodyErrorAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::{ContentBuilder, Ref, ResponseBuilder};
        let answer = |description: &str| {
            ResponseBuilder::new()
                .description(description)
                .content(
                    "application/json",
                    ContentBuilder::new()
                        .schema(Some(Ref::from_schema_name("ErrorBody")))
                        .build(),
                )
                .build()
        };
        for item in openapi.paths.paths.values_mut() {
            let operations = [
                item.get.as_mut(),
                item.put.as_mut(),
                item.post.as_mut(),
                item.delete.as_mut(),
                item.patch.as_mut(),
            ];
            for operation in operations.into_iter().flatten() {
                if !has_json_body(operation) {
                    continue;
                }
                let responses = &mut operation.responses.responses;
                responses.entry("400".to_string()).or_insert_with(|| {
                    answer(
                        "The body is not JSON of the route: bad JSON, a value of the \
                         wrong type, a missing field or no JSON content type. \
                         Codes: `invalid_request`.",
                    )
                    .into()
                });
                responses.entry("413".to_string()).or_insert_with(|| {
                    answer(
                        "The body is larger than the request body limit of the server. \
                         Codes: `body_too_large`.",
                    )
                    .into()
                });
            }
        }
    }
}

/// The OpenAPI document of the server: its info, its paths, its schemas and
/// its tags. [`openapi_json`] serializes it.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "cloacina-server API",
        description = "The HTTP API of the Cloacina server.\n\n\
                       Every route under `/v1` needs an API key in \
                       `Authorization: Bearer <key>`, except the login routes. \
                       A WebSocket upgrade can send a single-use ticket in \
                       `?token=` instead. An error answer has the body \
                       `{\"error\": \"<message>\", \"code\": \"<code>\"}`; each \
                       error response below names the codes it can carry. The \
                       API Error Envelope reference says when each code occurs \
                       and which ones to retry. The frames of the WebSocket \
                       routes are in the WebSocket Protocol reference.",
        license(name = "Apache-2.0", url = "https://www.apache.org/licenses/LICENSE-2.0"),
    ),
    paths(
        crate::health,
        crate::ready,
        crate::metrics,
        openapi_document,
        crate::routes::oidc_auth::oidc_login,
        crate::routes::oidc_auth::oidc_callback,
        crate::routes::login_methods::auth_methods,
        crate::routes::keys::create_key,
        crate::routes::keys::list_keys,
        crate::routes::keys::revoke_key,
        crate::routes::keys::create_ws_ticket,
        crate::routes::keys::create_tenant_key,
        crate::routes::keys::list_tenant_keys,
        crate::routes::keys::revoke_tenant_key,
        crate::routes::keys::update_tenant_key,
        crate::routes::local_auth::local_login,
        crate::routes::local_auth::create_account,
        crate::routes::local_auth::list_accounts,
        crate::routes::local_auth::disable_account,
        crate::routes::local_auth::reset_password,
        crate::routes::secrets::create_secret,
        crate::routes::secrets::rotate_secret,
        crate::routes::secrets::list_secrets,
        crate::routes::secrets::get_secret,
        crate::routes::secrets::delete_secret,
        crate::routes::trusted_keys::add_trusted_key,
        crate::routes::trusted_keys::list_trusted_keys,
        crate::routes::trusted_keys::revoke_trusted_key,
        crate::routes::tenant_settings::get_tenant_settings,
        crate::routes::tenant_settings::update_tenant_settings,
        crate::routes::package_sources::list_package_sources,
        crate::routes::package_sources::set_package_source,
        crate::routes::package_sources::delete_package_source,
        crate::routes::session::refresh,
        crate::routes::session::memberships,
        crate::routes::session::logout,
        crate::routes::session::whoami,
        crate::routes::tenants::create_tenant,
        crate::routes::tenants::list_tenants,
        crate::routes::tenants::remove_tenant,
        crate::routes::tenants_file::get_tenants_file,
        crate::routes::workflows::upload_workflow,
        crate::routes::workflows::list_workflows,
        crate::routes::workflows::get_workflow,
        crate::routes::workflows::get_workflow_source,
        crate::routes::workflows::pause_workflow,
        crate::routes::workflows::resume_workflow,
        crate::routes::workflows::delete_workflow,
        crate::routes::workflows::list_workflow_versions,
        crate::routes::workflows::get_workflow_version,
        crate::routes::workflows::activate_workflow_version,
        crate::routes::workflows::list_packages_needing_new_build,
        crate::routes::instances::create_instance,
        crate::routes::instances::list_instances,
        crate::routes::instances::get_instance,
        crate::routes::instances::delete_instance,
        crate::routes::backfills::create_backfill,
        crate::routes::backfills::list_backfills,
        crate::routes::backfills::get_backfill,
        crate::routes::backfills::cancel_backfill,
        crate::routes::backfills::retry_backfill,
        crate::routes::triggers::list_triggers,
        crate::routes::triggers::get_trigger,
        crate::routes::triggers::pause_trigger,
        crate::routes::triggers::resume_trigger,
        crate::routes::triggers::fire_trigger,
        crate::routes::triggers::get_trigger_interface,
        crate::routes::executions::execute_workflow,
        crate::routes::executions::list_executions,
        crate::routes::executions::get_execution,
        crate::routes::executions::cancel_execution,
        crate::routes::executions::get_execution_events,
        crate::routes::executions::get_execution_tasks,
        crate::routes::executions::get_task_output,
        crate::routes::execution_context::get_execution_context,
        crate::routes::agent::list_agents,
        crate::routes::limits::set_tenant_limit,
        crate::routes::limits::get_tenant_limit,
        crate::routes::limits::clear_tenant_limit,
        crate::routes::limits::set_tenant_priority_limit,
        crate::routes::limits::get_tenant_priority_limit,
        crate::routes::limits::clear_tenant_priority_limit,
        crate::routes::fleet::get_fleet,
        crate::routes::fleet::provision,
        crate::routes::fleet::deprovision,
        crate::routes::agent::register_agent,
        crate::routes::agent::heartbeat_agent,
        crate::routes::agent::replenish_keys,
        crate::routes::agent::renew_key,
        crate::routes::agent::report_result,
        crate::routes::agent::report_undecodable,
        crate::routes::agent::fetch_artifact,
        crate::routes::agent::fetch_source,
        crate::routes::agent::fetch_python_vendor,
        crate::routes::agent::fetch_providers,
        crate::routes::ws::accumulator_ws,
        crate::routes::ws::reactor_ws,
        crate::routes::delivery_ws::delivery_ws,
        crate::routes::pools::list_pools,
        crate::routes::pools::get_pool,
        crate::routes::pools::put_pool,
        crate::routes::pools::delete_pool,
        crate::routes::audit::list_tenant_audit,
        crate::routes::audit::list_audit,
        crate::routes::compiler::compiler_status,
        crate::routes::health_graphs::list_accumulators,
        crate::routes::health_graphs::list_reactors,
        crate::routes::health_graphs::fire_reactor,
        crate::routes::health_graphs::list_reactor_fires,
        crate::routes::health_graphs::reactor_fire_timeseries,
        crate::routes::health_graphs::inject_accumulator,
        crate::routes::health_graphs::get_reactor_interface,
        crate::routes::health_graphs::get_accumulator_interface,
        crate::routes::health_graphs::list_graphs,
        crate::routes::health_graphs::get_graph,
    ),
    components(schemas(
        ErrorBody,
        KeyRole,
        CreateKeyRequest,
        cloacina_api_types::UpdateKeyRequest,
        KeyCreatedResponse,
        crate::routes::local_auth::LocalLoginRequest,
        crate::routes::local_auth::LocalLoginResponse,
        crate::routes::local_auth::CreateAccountRequest,
        crate::routes::local_auth::ResetPasswordRequest,
        crate::routes::local_auth::AccountInfo,
        crate::routes::local_auth::AccountActionResponse,
        cloacina_api_types::CreateSecretRequest,
        cloacina_api_types::RotateSecretRequest,
        SecretMetadataResponse,
        SecretDeletedResponse,
        ListResponse<SecretMetadataResponse>,
        cloacina_api_types::AddTrustedKeyRequest,
        cloacina_api_types::TrustedKeySummary,
        cloacina_api_types::TrustedKeyRevokedResponse,
        ListResponse<cloacina_api_types::TrustedKeySummary>,
        cloacina_api_types::TenantSettingsInfo,
        cloacina_api_types::UpdateTenantSettingsRequest,
        cloacina_api_types::TenantPriorityLimitInfo,
        cloacina_api_types::SetTenantPriorityLimitRequest,
        cloacina_api_types::TenantsFileStatus,
        cloacina_api_types::TenantDeclarationInfo,
        cloacina_api_types::PackageSourceKind,
        cloacina_api_types::SetPackageSourceRequest,
        cloacina_api_types::PackageSourceInfo,
        cloacina_api_types::PackageSourceDeletedResponse,
        ListResponse<cloacina_api_types::PackageSourceInfo>,
        crate::routes::session::LogoutResponse,
        crate::routes::session::WhoamiResponse,
        cloacina_api_types::AuthMethodsResponse,
        cloacina_api_types::LoginMethod,
        cloacina_api_types::ManagedBy,
        KeyInfo,
        KeyRevokedResponse,
        WsTicketResponse,
        ListResponse<KeyInfo>,
        CreateTenantRequest,
        TenantCreatedResponse,
        TenantRemovedResponse,
        TenantSummary,
        ListResponse<TenantSummary>,
        PackageUploadForm,
        WorkflowUploadedResponse,
        WorkflowSummary,
        WorkflowDetail,
        WorkflowTaskNode,
        WorkflowSourceResponse,
        WorkflowSourceFile,
        WorkflowPauseResponse,
        InputSlot,
        DeclaredSurface,
        WorkflowDeletedResponse,
        TenantListResponse<WorkflowSummary>,
        WorkflowVersionSummary,
        WorkflowVersionActivatedResponse,
        TenantListResponse<WorkflowVersionSummary>,
        cloacina_api_types::NeedsNewBuild,
        cloacina_api_types::PackageNeedingNewBuild,
        ListResponse<cloacina_api_types::PackageNeedingNewBuild>,
        cloacina_api_types::PackageSource,
        TriggerScheduleSummary,
        TriggerScheduleInfo,
        TriggerExecution,
        TriggerDetailResponse,
        TriggerPauseResponse,
        TenantListResponse<TriggerScheduleSummary>,
        CreateInstanceRequest,
        WorkflowInstanceSummary,
        DeleteInstanceResponse,
        TenantListResponse<WorkflowInstanceSummary>,
        CreateBackfillRequest,
        RetryBackfillRequest,
        BackfillSummary,
        BackfillProgress,
        BackfillFailedInterval,
        BackfillDetail,
        TenantListResponse<BackfillSummary>,
        ExecuteRequest,
        ExecuteResponse,
        ExecutionSummary,
        cloacina_api_types::ExecutionFailedTask,
        cloacina_api_types::ExecutionWaitingTask,
        ExecutionDetail,
        cloacina_api_types::ExecutionPackage,
        cloacina_api_types::ExecutionTrigger,
        CancelExecutionResponse,
        ExecutionEvent,
        ExecutionEventsResponse,
        TaskExecutionDetail,
        TaskAttemptErrorDetail,
        TaskWaitReason,
        ExecutionTasksResponse,
        TaskAttemptOutputDetail,
        TaskOutputResponse,
        StoredContext,
        TaskContextDetail,
        ExecutionContextResponse,
        TenantListResponse<ExecutionSummary>,
        AgentInfo,
        ListResponse<AgentInfo>,
        cloacina_api_types::AgentPoolSettings,
        cloacina_api_types::AgentEgressRule,
        cloacina_api_types::AgentEgressPort,
        cloacina_api_types::AgentPoolSettingsInfo,
        cloacina_api_types::AgentEgressRuleInfo,
        cloacina_api_types::AgentEgressPortInfo,
        cloacina_api_types::AgentPoolSecretFile,
        cloacina_api_types::AgentPoolSecretFileInfo,
        cloacina_api_types::AgentPoolInfo,
        ListResponse<cloacina_api_types::AgentPoolInfo>,
        cloacina_api_types::AuditEventInfo,
        cloacina_api_types::AuditListResponse,
        CompilerStatus,
        cloacina_api_types::CompilerTenantQueue,
        AccumulatorStatus,
        GraphStatus,
        GraphNodeDoc,
        GraphNodeKind,
        GraphTopology,
        GraphTopologyNode,
        GraphTopologyEdge,
        ReactorStatus,
        ReactorFire,
        ReactorFireTimeseries,
        FireMode,
        FireReactorRequest,
        FireReactorResponse,
        InjectAccumulatorRequest,
        InjectAccumulatorResponse,
        ListResponse<AccumulatorStatus>,
        ListResponse<ReactorFire>,
        ListResponse<GraphStatus>,
        ListResponse<ReactorStatus>,
    )),
    modifiers(&SecurityAddon, &BodyErrorAddon),
    tags(
        (name = "health", description = "Liveness, readiness, metrics and this document. No key."),
        (name = "auth", description = "Login, the caller's session, and the local accounts of a tenant."),
        (name = "keys", description = "API keys: platform keys and the keys of a tenant."),
        (name = "tenants", description = "Create, list and remove tenants (platform admin); read and set the settings of a tenant (tenant admin)."),
        (name = "secrets", description = "The secrets of a tenant. Values are write-only."),
        (name = "trusted-keys", description = "The public keys a tenant trusts to sign packages."),
        (name = "workflows", description = "Workflow packages: upload, versions, pause and resume."),
        (name = "instances", description = "Named instances of a workflow, each with its own params and schedule."),
        (name = "backfills", description = "Runs of a scheduled workflow over past intervals."),
        (name = "executions", description = "Run a workflow, and read or cancel its executions."),
        (name = "triggers", description = "Cron and trigger schedules: read, pause, resume and fire."),
        (name = "graphs", description = "Computation graphs: health of graphs, reactors and accumulators; fire and inject."),
        (name = "websockets", description = "WebSocket upgrade requests. The frames are in the WebSocket Protocol reference."),
        (name = "fleet", description = "Execution agents of a tenant: roster, pools, capacity limit and scaling."),
        (name = "agents", description = "The agent protocol: the routes an execution agent calls. A key of role `agent`."),
        (name = "compiler", description = "Status of the build pipeline. Platform admin."),
        (name = "audit", description = "The audit record: who did what, when, in which tenant."),
    )
)]
pub struct ApiDoc;

/// The pretty-printed OpenAPI document. It is the one source of the runtime
/// `/openapi.json` route and of the `emit-openapi` subcommand. Thus the
/// served spec and the committed spec cannot disagree.
pub fn openapi_json() -> String {
    ApiDoc::openapi()
        .to_pretty_json()
        .expect("OpenAPI document serializes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openapi_document_builds_and_serializes() {
        let json = openapi_json();
        assert!(json.contains("\"openapi\""));
        assert!(json.contains("/v1/tenants/{tenant_id}/executions"));
        assert!(json.contains("api_key"));
    }

    /// CLOACINA-T-1240: each operation with a JSON body lists 400 and 413.
    #[test]
    fn each_json_body_operation_lists_the_body_errors() {
        let doc = ApiDoc::openapi();
        let mut seen = 0;
        for (path, item) in &doc.paths.paths {
            let operations = [&item.get, &item.put, &item.post, &item.delete, &item.patch];
            for operation in operations.into_iter().flatten() {
                if !has_json_body(operation) {
                    continue;
                }
                seen += 1;
                for status in ["400", "413"] {
                    assert!(
                        operation.responses.responses.contains_key(status),
                        "{path} has no {status}"
                    );
                }
            }
        }
        assert!(seen > 10, "only {seen} operations with a JSON body");
    }

    #[test]
    fn spec_version_matches_crate_version() {
        // Lockstep policy (REQ-008): the spec version is the workspace
        // version utoipa picks up from CARGO_PKG_VERSION.
        let doc = ApiDoc::openapi();
        assert_eq!(doc.info.version, env!("CARGO_PKG_VERSION"));
    }

    /// The (method, path) pairs of the document.
    fn documented() -> Vec<(String, String)> {
        let doc = ApiDoc::openapi();
        let mut out = Vec::new();
        for (path, item) in doc.paths.paths.iter() {
            let ops = [
                ("GET", item.get.is_some()),
                ("POST", item.post.is_some()),
                ("PUT", item.put.is_some()),
                ("PATCH", item.patch.is_some()),
                ("DELETE", item.delete.is_some()),
            ];
            for (method, present) in ops {
                if present {
                    out.push((method.to_string(), path.clone()));
                }
            }
        }
        out
    }

    /// Each route that the router mounts is in the document, and each operation
    /// of the document is a mounted route.
    #[test]
    fn the_document_lists_every_mounted_route() {
        let (top, v1) = crate::registered_routes(true);
        let mounted: Vec<(String, String)> = top
            .registered()
            .iter()
            .chain(v1.registered())
            .map(|(m, p)| (m.as_str().to_string(), p.clone()))
            .collect();
        let documented = documented();
        let missing: Vec<_> = mounted.iter().filter(|r| !documented.contains(r)).collect();
        let extra: Vec<_> = documented.iter().filter(|r| !mounted.contains(r)).collect();
        assert!(
            missing.is_empty(),
            "mounted routes not in the document: {missing:?}"
        );
        assert!(
            extra.is_empty(),
            "document operations with no route: {extra:?}"
        );
    }

    /// Each operation has a summary and a description, and each error
    /// response with the error envelope names its codes.
    #[test]
    fn each_operation_has_a_summary_and_its_error_codes() {
        let json: serde_json::Value = serde_json::from_str(&openapi_json()).unwrap();
        for (path, item) in json["paths"].as_object().unwrap() {
            for (method, op) in item.as_object().unwrap() {
                let summary = op["summary"].as_str().unwrap_or_default();
                assert!(!summary.is_empty(), "{method} {path}: no summary");
                assert!(
                    !summary.contains('/'),
                    "{method} {path}: a path in the summary"
                );
                assert!(
                    !op["description"].as_str().unwrap_or_default().is_empty(),
                    "{method} {path}: no description"
                );
                for (status, resp) in op["responses"].as_object().unwrap() {
                    let envelope = resp["content"]["application/json"]["schema"]["$ref"]
                        == "#/components/schemas/ErrorBody";
                    if envelope {
                        let text = resp["description"].as_str().unwrap_or_default();
                        assert!(
                            text.contains("Codes: `"),
                            "{method} {path} {status}: the codes are not named"
                        );
                    }
                }
            }
        }
    }
}
