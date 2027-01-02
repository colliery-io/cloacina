/*
 *  Copyright 2026 Colliery Software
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

//! The apply of the tenants file to the database (CLOACINA-T-1515, design
//! CLOACINA-D-0023, section 3.3).
//!
//! [`pass`] checks the file and, if it is valid, applies it:
//!
//! - For a tenant of the file that does not exist, the pass calls
//!   `provision_tenant`, the steps of `POST /v1/tenants`.
//! - The pass adopts a tenant that exists and that no file declares. The
//!   file wins: its values replace the stored ones.
//! - The pass writes the agent limit, `refuse_dirty_packages`, `max_priority` and each pool
//!   as the API writes them. It uses the DAL calls of `routes/limits.rs`
//!   and `routes/tenant_settings.rs`, and `store_pool` of
//!   `PUT .../pools/{pool}`. It does not write a value that is the same, so
//!   a second apply of a file changes no row.
//! - A pool of a declared tenant that the file does not list stays as it
//!   is. The status reports it as not declared.
//! - The pass marks `undeclared` a tenant or a pool that a file declared
//!   and that the file no longer lists. It removes nothing: it calls no
//!   removal of a tenant, a pool or an agent.
//! - The pass makes the workflow secrets of each tenant of the file match
//!   it (CLOACINA-T-1518): the rows of `workflow_secret_refs` in the tenant
//!   schema. The pass deletes a row that the file no longer lists: a grant
//!   taken out of git stops granting. The value stays in the Kubernetes
//!   Secret, which the server never reads. The pass skips an entry whose
//!   name a stored secret of the tenant has, and the report names it.
//!
//! The pass checks the whole file first. One error refuses the whole file:
//! the pass applies nothing, the last good state stays, and the state of
//! the file keeps the errors. An error in the apply of one tenant does not
//! stop the others. The report names the tenant, and the next read tries it
//! again.
//!
//! Each created, adopted, changed or undeclared tenant gets an audit row of
//! the actor `server`. A row names the fields that changed, never a value.

use std::collections::{BTreeMap, BTreeSet};

use cloacina::dal::DAL;
use cloacina::database::DatabaseAdmin;
use cloacina_api_types::{AgentPoolSettings, DEFAULT_AGENT_POOL, TenantDeclarationInfo};
use cloacina_service_dal::tenant_declarations::{DeclarationStatus, TenantDeclarationRow};
use tracing::{info, warn};

use crate::AppState;
use crate::actuator::kubernetes::{AgentResources, namespace_holder};
use crate::actuator::settings;
use crate::autoscaler::limit::{NO_ANSWER, StepLimit};
use crate::oidc::{ClaimMatch, MappingRule};
use crate::routes::audit::{self as audit_record, Actor, AuditEvent, actions};
use crate::routes::pools::{service_account_conflict, store_pool};
use crate::tenant_provision::provision_tenant;

use super::format::{TenantEntry, TenantsFile};
use super::validate::{FileError, parse_and_validate};
use cloacina_service_dal::ServiceDal;

/// The outcome of one pass over a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The database has this file applied already. The pass did nothing.
    Unchanged,
    /// The pass applied the file.
    Applied(ApplyReport),
    /// The file is not valid; the pass applied nothing.
    Refused(Vec<String>),
    /// The pass applied the file, but some tenants failed. The next read
    /// tries again.
    Failed(ApplyReport),
}

impl Outcome {
    /// True when the file needs no new pass while its content stays the
    /// same.
    pub fn is_final(&self) -> bool {
        !matches!(self, Outcome::Failed(_))
    }
}

/// What one apply did, by tenant name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// The tenants that the apply created.
    pub created: Vec<String>,
    /// The tenants that existed with no declaration, and that the file now declares.
    pub adopted: Vec<String>,
    /// The declared tenants that the apply changed.
    pub updated: Vec<String>,
    /// The tenants that left the file. The apply marks them undeclared and does
    /// not remove them.
    pub undeclared_tenants: Vec<String>,
    /// `(tenant, pool)`.
    pub undeclared_pools: Vec<(String, String)>,
    /// `(tenant, error)`.
    pub failed: Vec<(String, String)>,
}

/// The actor of the audit rows of the file: the server itself.
fn server_actor() -> Actor {
    Actor {
        key_id: "server".to_string(),
        key_name: "server".to_string(),
        identity: None,
    }
}

/// The errors that only the database shows. A tenant of the file must not
/// share the Kubernetes namespace of a tenant that exists and is not in the
/// file. `existing` are the tenants of the database.
pub fn namespace_errors(file: &TenantsFile, existing: &[String]) -> Vec<FileError> {
    let in_file: BTreeSet<&str> = file.tenants.iter().map(|t| t.name.as_str()).collect();
    let others: Vec<&str> = existing
        .iter()
        .map(String::as_str)
        .filter(|e| !in_file.contains(e))
        .collect();
    file.tenants
        .iter()
        .enumerate()
        .filter_map(|(i, tenant)| {
            let other = namespace_holder(&tenant.name, others.iter().copied())?;
            let refusal = crate::routes::tenants::namespace_taken(&tenant.name, other);
            Some(FileError {
                path: format!("tenants[{i}]"),
                tenant: Some(tenant.name.clone()),
                message: refusal.message,
            })
        })
        .collect()
}

/// Runs one step of a pass, and gives its error as text. A step that gets no
/// answer in `limit` is an error too (CLOACINA-T-1726).
async fn step<T, E: std::fmt::Display>(
    limit: &StepLimit,
    name: &'static str,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    match limit.run(name, work).await {
        Some(result) => result.map_err(|e| e.to_string()),
        None => Err(NO_ANSWER.to_string()),
    }
}

/// Check the file of `digest` and apply it, unless the database has it
/// applied already. Run it under the advisory lock of the file. `limit` is
/// the time limit of each step.
// Cognitive complexity 64 (limit 25), 15 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn pass(state: &AppState, bytes: &[u8], digest: &str, limit: &StepLimit) -> Outcome {
    let dal = DAL::new(state.database.clone());
    let declarations = dal.tenant_declarations();
    match step(limit, "read the state", declarations.file_state()).await {
        Ok(Some(s))
            if s.applied_digest.as_deref() == Some(digest)
                && s.errors_digest.as_deref() != Some(digest) =>
        {
            return Outcome::Unchanged;
        }
        Ok(_) => {}
        Err(e) => {
            warn!(error = %e, "tenants file: state not read; trying again at the next read");
            return failed_to_start(format!("the state of the file was not read: {e}"));
        }
    }

    let checked = match step(limit, "check the file", check(state, bytes)).await {
        Ok(checked) => checked,
        Err(e) => return failed_to_start(e),
    };
    let file = match checked {
        Ok(file) => file,
        Err(errors) => {
            let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
            let record = declarations.record_file_errors(digest, &errors);
            if let Err(e) = step(limit, "record the errors", record).await {
                warn!(error = %e, "tenants file: errors not recorded");
            }
            metrics::counter!("cloacina_tenants_file_applies_total", "outcome" => "refused")
                .increment(1);
            metrics::gauge!("cloacina_tenants_file_valid").set(0.0);
            warn!(
                digest,
                errors = errors.len(),
                first = errors.first().map(String::as_str).unwrap_or(""),
                "tenants file refused; the last applied file stays in force"
            );
            return Outcome::Refused(errors);
        }
    };
    if file.tenants.is_empty() {
        warn!(
            digest,
            "tenants file declares no tenant (allow_empty: true)"
        );
    }

    let report = apply(state, &file, digest, limit).await;
    metrics::gauge!("cloacina_tenants_file_valid").set(1.0);
    let record = declarations.record_file_applied(digest);
    if let Err(e) = step(limit, "record the apply", record).await {
        warn!(error = %e, "tenants file: apply not recorded");
    }
    metrics::gauge!("cloacina_tenants_file_last_applied_timestamp_seconds")
        .set(chrono::Utc::now().timestamp() as f64);
    limit
        .run("count the undeclared", set_undeclared_gauges(state))
        .await;
    info!(
        digest,
        tenants = file.tenants.len(),
        created = report.created.len(),
        adopted = report.adopted.len(),
        updated = report.updated.len(),
        undeclared = report.undeclared_tenants.len() + report.undeclared_pools.len(),
        failed = report.failed.len(),
        "tenants file applied"
    );
    if report.failed.is_empty() {
        metrics::counter!("cloacina_tenants_file_applies_total", "outcome" => "applied")
            .increment(1);
        Outcome::Applied(report)
    } else {
        let errors: Vec<String> = report
            .failed
            .iter()
            .map(|(tenant, e)| format!("apply of tenant '{tenant}' failed: {e}"))
            .collect();
        let record = declarations.record_file_errors(digest, &errors);
        if let Err(e) = step(limit, "record the errors", record).await {
            warn!(error = %e, "tenants file: apply errors not recorded");
        }
        metrics::counter!("cloacina_tenants_file_applies_total", "outcome" => "failed")
            .increment(1);
        Outcome::Failed(report)
    }
}

/// A pass that could not start: the next read tries again.
fn failed_to_start(error: String) -> Outcome {
    metrics::counter!("cloacina_tenants_file_applies_total", "outcome" => "failed").increment(1);
    Outcome::Failed(ApplyReport {
        failed: vec![("(file)".to_string(), error)],
        ..ApplyReport::default()
    })
}

/// Parse and check the file, with the tenants of the database. The outer
/// error: the function could not read the database.
async fn check(
    state: &AppState,
    bytes: &[u8],
) -> Result<Result<TenantsFile, Vec<FileError>>, String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Ok(Err(vec![FileError::new("(file)", "the file is not UTF-8")]));
    };
    let file = match parse_and_validate(text, &AgentResources::from_env()) {
        Ok(file) => file,
        Err(errors) => return Ok(Err(errors)),
    };
    let existing = DatabaseAdmin::new(state.database.clone())
        .list_tenant_schemas()
        .await
        .map_err(|e| format!("the tenants were not read: {e}"))?;
    let errors = namespace_errors(&file, &existing);
    Ok(if errors.is_empty() {
        Ok(file)
    } else {
        Err(errors)
    })
}

/// How the pass applied a tenant of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Created,
    Adopted,
    Updated,
}

/// Apply a valid file of `digest`: each tenant, then the undeclared ones. When
/// some tenants in a row get no answer in `limit`, the apply ends, and the
/// report names the tenants that it did not try.
// Cognitive complexity 30 (limit 25), 16 with no tracing macro calls. Clippy
// counts the branches in each macro expansion; a split only hides the count.
#[allow(clippy::cognitive_complexity)]
pub async fn apply(
    state: &AppState,
    file: &TenantsFile,
    digest: &str,
    limit: &StepLimit,
) -> ApplyReport {
    let dal = DAL::new(state.database.clone());
    let mut report = ApplyReport::default();
    let declarations = dal.tenant_declarations();
    let rows = match step(limit, "read the declarations", declarations.list()).await {
        Ok(rows) => rows,
        Err(e) => {
            report
                .failed
                .push(("(file)".to_string(), format!("declarations not read: {e}")));
            return report;
        }
    };
    let admin = DatabaseAdmin::new(state.database.clone());
    let existing = match step(limit, "list the tenants", admin.list_tenant_schemas()).await {
        Ok(existing) => existing,
        Err(e) => {
            report
                .failed
                .push(("(file)".to_string(), format!("tenants not read: {e}")));
            return report;
        }
    };

    let mut applied: BTreeSet<&str> = BTreeSet::new();
    let mut entries: Vec<&TenantEntry> = file.tenants.iter().collect();
    limit.start_pass(&mut entries, |entry| &entry.name);
    for entry in entries {
        if limit.gave_up() {
            let not_tried = "not tried: the tenants before it got no answer".to_string();
            report.failed.push((entry.name.clone(), not_tried));
            continue;
        }
        let exists = existing.contains(&entry.name);
        let work = apply_tenant(state, entry, digest, exists, &rows);
        let applying = limit.run_tenant("apply a tenant", &entry.name, work).await;
        match applying.unwrap_or_else(|| Err(NO_ANSWER.to_string())) {
            Ok((change, fields, conflicts)) => {
                applied.insert(&entry.name);
                // CLOACINA-T-1518: a workflow secret that a stored secret
                // shadows is not applied; the others are. The next read
                // tries it again.
                for conflict in conflicts {
                    warn!(tenant = %entry.name, error = %conflict, "tenants file: workflow secret not applied");
                    report.failed.push((entry.name.clone(), conflict));
                }
                match change {
                    Change::Created => report.created.push(entry.name.clone()),
                    Change::Adopted => report.adopted.push(entry.name.clone()),
                    Change::Updated if !fields.is_empty() => {
                        report.updated.push(entry.name.clone())
                    }
                    Change::Updated => {}
                }
            }
            Err(e) => {
                warn!(tenant = %entry.name, error = %e, "tenants file: tenant not applied; trying again at the next read");
                report.failed.push((entry.name.clone(), e));
            }
        }
    }

    // Removal from the file: mark undeclared, never remove.
    let in_file: BTreeMap<&str, &TenantEntry> =
        file.tenants.iter().map(|t| (t.name.as_str(), t)).collect();
    for row in rows
        .iter()
        .filter(|r| r.status == DeclarationStatus::Declared)
    {
        let gone = match (in_file.get(row.tenant_id.as_str()), &row.pool) {
            (None, _) => true,
            (Some(entry), Some(pool)) => {
                applied.contains(row.tenant_id.as_str()) && !entry.pools.contains_key(pool)
            }
            (Some(_), None) => false,
        };
        if !gone || limit.gave_up() {
            continue;
        }
        let work = undeclare(state, row);
        let undeclared = limit.run_tenant("undeclare", &row.tenant_id, work).await;
        if let Err(e) = undeclared.unwrap_or_else(|| Err(NO_ANSWER.to_string())) {
            report.failed.push((row.tenant_id.clone(), e));
            continue;
        }
        match &row.pool {
            None => report.undeclared_tenants.push(row.tenant_id.clone()),
            Some(pool) => report
                .undeclared_pools
                .push((row.tenant_id.clone(), pool.clone())),
        }
    }
    report
}

/// Mark one declared row undeclared, log it and write its audit row.
async fn undeclare(state: &AppState, row: &TenantDeclarationRow) -> Result<(), String> {
    let dal = DAL::new(state.database.clone());
    let changed = dal
        .tenant_declarations()
        .undeclare(&row.tenant_id, row.pool.as_deref())
        .await
        .map_err(|e| format!("not marked undeclared: {e}"))?;
    // CLOACINA-T-1518: the workflow secrets of an undeclared tenant stay,
    // as its pools do; they are marked not declared.
    // A failed mark changes no grant, so it does not stop the undeclare.
    if row.pool.is_none()
        && let Err(e) = dal
            .workflow_secret_refs(&row.tenant_id)
            .undeclare_all()
            .await
    {
        warn!(tenant = %row.tenant_id, error = %e, "tenants file: workflow secrets not marked undeclared");
    }
    if changed {
        warn!(
            tenant = %row.tenant_id,
            pool = row.pool.as_deref().unwrap_or(""),
            "tenant no longer declared in the tenants file; nothing is removed"
        );
        audit_record::record_as(
            state,
            server_actor(),
            Some(&row.tenant_id),
            AuditEvent::ok(actions::TENANT_UNDECLARE, row.tenant_id.as_str())
                .detail(serde_json::json!({ "pool": row.pool })),
        )
        .await;
    }
    Ok(())
}

/// The names of the fields of `old` and `new` whose values differ, each
/// with `prefix`. Field names only, never values.
fn changed_fields(prefix: &str, old: &AgentPoolSettings, new: &AgentPoolSettings) -> Vec<String> {
    let object = |s: &AgentPoolSettings| match serde_json::to_value(s) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    };
    let (old, new) = (object(old), object(new));
    let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    keys.into_iter()
        .filter(|k| old.get(*k) != new.get(*k))
        .map(|k| format!("{prefix}.{k}"))
        .collect()
}

/// Write the agent limit and the settings of the tenant of `entry`, where
/// they differ from the file. It adds the name of each field that changed
/// to `fields`.
async fn apply_limit_and_settings(
    dal: &DAL,
    entry: &TenantEntry,
    fields: &mut Vec<String>,
) -> Result<(), String> {
    let name = entry.name.as_str();
    // The agent limit: as `POST`/`DELETE /v1/tenants/{tenant_id}/limits`.
    // Absent in the file: the server-wide default.
    let limit = dal
        .agent_limits()
        .get_tenant_limit(name)
        .await
        .map_err(|e| format!("limit not read: {e}"))?;
    if limit != entry.max_agents {
        match entry.max_agents {
            Some(max) => dal.agent_limits().set_tenant_limit(name, max).await,
            None => dal
                .agent_limits()
                .clear_tenant_limit(name)
                .await
                .map(|_| ()),
        }
        .map_err(|e| format!("limit not written: {e}"))?;
        fields.push("max_agents".to_string());
    }

    // The settings: as `PATCH /v1/tenants/{tenant_id}/settings`.
    let refuse = entry.refuse_dirty_packages.unwrap_or(false);
    let stored = dal
        .tenant_settings()
        .get(name)
        .await
        .map_err(|e| format!("settings not read: {e}"))?;
    if stored.refuse_dirty_packages != refuse {
        dal.tenant_settings()
            .set_refuse_dirty_packages(name, refuse)
            .await
            .map_err(|e| format!("settings not written: {e}"))?;
        fields.push("refuse_dirty_packages".to_string());
    }

    // The priority limit: as `PUT`/`DELETE .../limits/priority`.
    let max_priority = entry
        .max_priority
        .unwrap_or(cloacina_api_types::HIGHEST_PRIORITY);
    if stored.max_priority != max_priority {
        dal.tenant_settings()
            .set_max_priority(name, max_priority)
            .await
            .map_err(|e| format!("priority limit not written: {e}"))?;
        fields.push("max_priority".to_string());
    }
    Ok(())
}

/// Write the pools of the tenant of `entry` that differ from the file. Each
/// pool of the file must agree on its service account with each pool of
/// the tenant. This includes a pool that the file does not list. It adds
/// the name of each field that changed to `fields`.
async fn apply_pools(
    state: &AppState,
    dal: &DAL,
    entry: &TenantEntry,
    fields: &mut Vec<String>,
) -> Result<(), String> {
    let name = entry.name.as_str();
    // The pools: as `PUT /v1/tenants/{tenant_id}/pools/{pool}`.
    let stored: BTreeMap<String, Option<AgentPoolSettings>> = dal
        .agent_pools()
        .list(name)
        .await
        .map_err(|e| format!("pools not read: {e}"))?
        .into_iter()
        .map(|(pool, text)| (pool, settings::parse_stored(&text).ok()))
        .collect();
    // A pool of the file must agree with each pool of the tenant, also one
    // that the file does not list.
    let mut all: Vec<(String, AgentPoolSettings)> = entry
        .pools
        .iter()
        .map(|(p, s)| (p.clone(), s.clone()))
        .collect();
    all.extend(
        stored
            .iter()
            .filter(|(p, _)| !entry.pools.contains_key(*p))
            .filter_map(|(p, s)| s.clone().map(|s| (p.clone(), s))),
    );
    for (pool, body) in &entry.pools {
        if let Some(conflict) = service_account_conflict(&all, pool, body) {
            return Err(format!("pool '{pool}': {conflict}"));
        }
    }
    for (pool, body) in &entry.pools {
        let current = match stored.get(pool) {
            Some(current) => current.clone(),
            // `default` with no row runs on the defaults: no settings.
            None if pool == DEFAULT_AGENT_POOL => Some(AgentPoolSettings::default()),
            None => None,
        };
        if current.as_ref() == Some(body) {
            continue;
        }
        store_pool(&state.database, name, pool, body)
            .await
            .map_err(|e| format!("pool '{pool}' not written: {e}"))?;
        match current {
            Some(old) => fields.extend(changed_fields(&format!("pools.{pool}"), &old, body)),
            None => fields.push(format!("pools.{pool}")),
        }
    }
    Ok(())
}

/// Apply one tenant of the file. Returns how, and the names of the fields
/// that changed.
async fn apply_tenant(
    state: &AppState,
    entry: &TenantEntry,
    digest: &str,
    exists: bool,
    rows: &[TenantDeclarationRow],
) -> Result<(Change, Vec<String>, Vec<String>), String> {
    let dal = DAL::new(state.database.clone());
    let name = entry.name.as_str();
    let row = |pool: Option<&str>| {
        rows.iter()
            .find(|r| r.tenant_id == name && r.pool.as_deref() == pool)
    };
    let declared = row(None).is_some_and(|r| r.status == DeclarationStatus::Declared);

    let change = if !exists {
        provision_tenant(state, name, None, None)
            .await
            .map_err(|e| format!("not created: {e:?}"))?;
        Change::Created
    } else if declared {
        Change::Updated
    } else {
        Change::Adopted
    };
    let mut fields = Vec::new();

    apply_limit_and_settings(&dal, entry, &mut fields).await?;
    apply_pools(state, &dal, entry, &mut fields).await?;

    let secrets = apply_workflow_secrets(state, entry).await?;
    fields.extend(secrets.fields);

    // The declarations. A row that this file declares already is left as it
    // is, so a second apply changes no row.
    for pool in std::iter::once(None).chain(entry.pools.keys().map(|p| Some(p.as_str()))) {
        let current = row(pool);
        if current
            .is_some_and(|r| r.status == DeclarationStatus::Declared && r.file_digest == digest)
        {
            continue;
        }
        dal.tenant_declarations()
            .declare(name, pool, digest)
            .await
            .map_err(|e| format!("not marked declared: {e}"))?;
    }

    let event = match change {
        Change::Created => Some(
            AuditEvent::ok(actions::TENANT_CREATE, name)
                .detail(serde_json::json!({ "source": "tenants_file", "fields": fields })),
        ),
        Change::Adopted => Some(
            AuditEvent::ok(actions::TENANT_ADOPT, name)
                .detail(serde_json::json!({ "fields": fields })),
        ),
        Change::Updated if !fields.is_empty() => Some(
            AuditEvent::ok(actions::TENANT_UPDATE, name)
                .detail(serde_json::json!({ "fields": fields })),
        ),
        Change::Updated => None,
    };
    if let Some(event) = event {
        info!(tenant = %name, change = ?change, fields = ?fields, "tenants file: tenant applied");
        audit_record::record_as(state, server_actor(), Some(name), event).await;
    }
    Ok((change, fields, secrets.conflicts))
}

/// What [`apply_workflow_secrets`] did for one tenant.
#[derive(Debug, Default)]
struct WorkflowSecretsApplied {
    /// `workflow_secrets.<name>` of each row written or deleted.
    fields: Vec<String>,
    /// One sentence per entry not applied: a stored secret of the tenant has
    /// its name.
    conflicts: Vec<String>,
}

/// The workflow secrets of the tenant (CLOACINA-T-1518, design
/// CLOACINA-D-0023, section 3.6): make the rows of `workflow_secret_refs` in
/// the tenant schema match the file. It deletes a row that the file does
/// not list: a grant taken out of git stops granting. It writes no row that
/// has the same values.
///
/// A name that a stored secret of the tenant has (`POST .../secrets`) is a
/// conflict: the function skips that entry and applies the others. Names
/// only; the server reads no value.
async fn apply_workflow_secrets(
    state: &AppState,
    entry: &TenantEntry,
) -> Result<WorkflowSecretsApplied, String> {
    let name = entry.name.as_str();
    let dal = DAL::new(state.database.clone());
    let refs = dal.workflow_secret_refs(name);
    let current = refs
        .list()
        .await
        .map_err(|e| format!("workflow secrets not read: {e}"))?;
    let mut applied = WorkflowSecretsApplied::default();

    for row in &current {
        if entry.workflow_secrets.iter().any(|s| s.name == row.name) {
            continue;
        }
        refs.delete(&row.name)
            .await
            .map_err(|e| format!("workflow secret '{}' not deleted: {e}", row.name))?;
        info!(tenant = %name, secret.name = %row.name, "tenants file: workflow secret removed");
        applied
            .fields
            .push(format!("workflow_secrets.{}", row.name));
    }
    if entry.workflow_secrets.is_empty() {
        return Ok(applied);
    }

    let stored = stored_secret_names(state, name).await?;
    for secret in &entry.workflow_secrets {
        if stored.contains(&secret.name) {
            applied
                .conflicts
                .push(workflow_secret_conflict(&secret.name));
            continue;
        }
        let changed = refs
            .upsert(&secret.name, &secret.secret, &secret.packages)
            .await
            .map_err(|e| format!("workflow secret '{}' not written: {e}", secret.name))?;
        if changed {
            info!(
                tenant = %name,
                secret.name = %secret.name,
                k8s_secret = %secret.secret,
                packages = ?secret.packages,
                "tenants file: workflow secret applied"
            );
            applied
                .fields
                .push(format!("workflow_secrets.{}", secret.name));
        }
    }
    Ok(applied)
}

/// The text of a workflow secret that a stored secret shadows. Names only.
pub fn workflow_secret_conflict(secret: &str) -> String {
    format!(
        "workflow secret '{secret}' not applied: the tenant has a stored secret of that name \
         (POST /v1/tenants/{{tenant_id}}/secrets). A name is a workflow secret or a stored \
         secret, not both: delete the stored secret or rename the workflow secret"
    )
}

/// The names of the stored secrets of tenant `tenant`. The store keeps the
/// names in plain text, so this needs no KEK.
async fn stored_secret_names(state: &AppState, tenant: &str) -> Result<BTreeSet<String>, String> {
    let db = state
        .tenant_databases
        .resolve(tenant, &state.database)
        .await
        .map_err(|e| format!("tenant database not opened: {e}"))?;
    let store = cloacina::security::SecretStore::new(DAL::new(db));
    let stored = store
        .list_secrets_metadata(cloacina::security::tenant_org_id(tenant))
        .await
        .map_err(|e| format!("stored secrets not read: {e}"))?;
    Ok(stored.into_iter().map(|m| m.name).collect())
}

/// The OIDC allowlist rules of the members of `file` (CLOACINA-T-1521,
/// design CLOACINA-D-0023, note n-3). Each member of each tenant gives one
/// `email:` rule, in the order of the file.
pub fn member_rules(file: &TenantsFile) -> Vec<MappingRule> {
    file.tenants
        .iter()
        .flat_map(|tenant| {
            tenant.members.iter().map(|member| MappingRule {
                claim: ClaimMatch::Email(member.email.clone()),
                tenant: Some(tenant.name.clone()),
                role: member.role.clone(),
                max_priority: member.max_priority,
            })
        })
        .collect()
}

/// Check the file, and put the rules of its members in the allowlist of this
/// replica (CLOACINA-T-1521). They replace the rules of the last file. Each
/// replica does it, also one that does not hold the lock of the apply: the
/// allowlist is in the memory of each server.
///
/// `Ok(Some(n))`: the function installed `n` rules. `Ok(None)`: the file is
/// not valid, and the rules of the last good file stay. `Err`: the function
/// could not read the database; the next read tries again.
///
/// # Errors
///
/// Returns a message when the read of the database fails.
pub async fn install_members(state: &AppState, bytes: &[u8]) -> Result<Option<usize>, String> {
    let Ok(file) = check(state, bytes).await? else {
        return Ok(None);
    };
    let rules = member_rules(&file);
    let count = rules.len();
    state.oidc_policy.replace_file_rules(rules);
    // A count only: an email is personal data.
    info!(
        rules = count,
        tenants = file.tenants.len(),
        "tenants file: member rules installed in the OIDC allowlist"
    );
    Ok(Some(count))
}

/// Each declaration row, and each pool of a declared tenant that no row
/// declares: the status of `GET /v1/tenants-file`.
///
/// # Errors
///
/// Returns a message when the read of the declaration rows or of the pools
/// fails.
pub async fn declarations(state: &AppState) -> Result<Vec<TenantDeclarationInfo>, String> {
    let dal = DAL::new(state.database.clone());
    let rows = dal
        .tenant_declarations()
        .list()
        .await
        .map_err(|e| e.to_string())?;
    let mut out: Vec<TenantDeclarationInfo> = rows
        .iter()
        .map(|r| TenantDeclarationInfo {
            tenant_id: r.tenant_id.clone(),
            pool: r.pool.clone(),
            status: r.status.as_str().to_string(),
            file_digest: Some(r.file_digest.clone()),
            declared_at: Some(r.declared_at.to_rfc3339()),
            updated_at: Some(r.updated_at.to_rfc3339()),
        })
        .collect();
    let declared_tenants = rows
        .iter()
        .filter(|r| r.pool.is_none() && r.status == DeclarationStatus::Declared);
    for tenant in declared_tenants {
        let stored = dal
            .agent_pools()
            .list(&tenant.tenant_id)
            .await
            .map_err(|e| e.to_string())?;
        for (pool, _) in stored {
            let has_row = rows
                .iter()
                .any(|r| r.tenant_id == tenant.tenant_id && r.pool.as_deref() == Some(&pool));
            if !has_row {
                out.push(TenantDeclarationInfo {
                    tenant_id: tenant.tenant_id.clone(),
                    pool: Some(pool),
                    status: DeclarationStatus::Undeclared.as_str().to_string(),
                    file_digest: None,
                    declared_at: None,
                    updated_at: None,
                });
            }
        }
    }
    out.sort_by(|a, b| (&a.tenant_id, &a.pool).cmp(&(&b.tenant_id, &b.pool)));
    Ok(out)
}

/// Describe the metrics of the tenants file. Called once at server start.
pub fn describe_metrics() {
    metrics::describe_counter!(
        "cloacina_tenants_file_applies_total",
        "Passes over a new tenants file (CLOACINA-T-1515), by `outcome`: `applied`, \
         `refused` (the file is not valid; the server applied nothing) or `failed` (the apply \
         of a tenant failed; the next read tries again)."
    );
    metrics::describe_gauge!(
        "cloacina_tenants_file_valid",
        "1 when the last tenants file that this replica checked is valid, 0 when the server \
         refused it (CLOACINA-T-1515)."
    );
    metrics::describe_gauge!(
        "cloacina_tenants_file_last_applied_timestamp_seconds",
        "Unix time of the last apply of the tenants file by this replica (CLOACINA-T-1515)."
    );
    metrics::describe_gauge!(
        "cloacina_tenants_file_undeclared",
        "Tenants and pools that the tenants file does not declare, by `kind` (`tenant`, \
         `pool`). The server removes none of them (CLOACINA-T-1515)."
    );
}

/// Set `cloacina_tenants_file_undeclared{kind}` from [`declarations`].
async fn set_undeclared_gauges(state: &AppState) {
    match declarations(state).await {
        Ok(all) => {
            let undeclared = |pool: bool| {
                all.iter()
                    .filter(|d| d.status == DeclarationStatus::Undeclared.as_str())
                    .filter(|d| d.pool.is_some() == pool)
                    .count() as f64
            };
            metrics::gauge!("cloacina_tenants_file_undeclared", "kind" => "tenant")
                .set(undeclared(false));
            metrics::gauge!("cloacina_tenants_file_undeclared", "kind" => "pool")
                .set(undeclared(true));
        }
        Err(e) => warn!(error = %e, "tenants file: declarations not read for the gauges"),
    }
}
