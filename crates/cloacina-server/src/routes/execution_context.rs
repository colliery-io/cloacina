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

//! The context values of an execution (CLOACINA-T-1507).
//!
//! A run stores its contexts in the `contexts` table of the tenant's schema.
//! `workflow_executions.context_id` names the context the run started with;
//! when the run ends, the scheduler points it at the context of the task that
//! ended last. `task_execution_metadata.context_id` names the context that
//! each task returned (the last attempt).
//!
//! A stored context holds no secret value by design: a `{"$secret": name}`
//! binding goes into the alias map under `__cloacina_secret_refs__`, names
//! only. A task can still write a value that it read with
//! `context.secret(...)` into its context. So the route reads the tenant's
//! stored secrets and replaces each string that holds a value of one of them.
//! It also replaces the top-level value of each encrypted input of the
//! workflow.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};

use axum::{
    Extension, Json,
    extract::{Path, State},
    response::{IntoResponse, Response},
};
use cloacina::database::universal_types::UniversalUuid;
use cloacina_api_types::{ExecutionContextResponse, StoredContext, TaskContextDetail};
use serde_json::Value;
use tracing::warn;

use crate::AppState;
use crate::routes::auth::AuthenticatedKey;
use crate::routes::error::ApiError;

/// The largest context, in bytes, that the answer gives with its values.
pub const MAX_CONTEXT_BYTES: usize = 1024 * 1024;
/// The largest sum of context sizes, in bytes, that one answer gives with
/// their values.
pub const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
/// The key of the marker that takes the place of a redacted value.
pub const REDACTED_KEY: &str = "$redacted";
/// The reason of a value that holds a value of a stored secret.
const REASON_SECRET: &str = "secret";
/// The reason of the value of an encrypted input of the workflow.
const REASON_ENCRYPTED_INPUT: &str = "encrypted_input";

/// GET /tenants/:tenant_id/executions/:id/context — the context values of an
/// execution (CLOACINA-T-1507).
#[utoipa::path(
    get,
    path = "/v1/tenants/{tenant_id}/executions/{exec_id}/context",
    summary = "Read the context of an execution",
    description = "The context values of the execution, and the context that each task returned. The server replaces each string that holds a value of a stored secret of the tenant, and the value of each encrypted input, with `{\"$redacted\": \"<reason>\"}`. A context larger than 1 MiB comes without values, with `truncated`. After 4 MiB of contexts, the next contexts also come without values.",
    tag = "executions",
    params(
        ("tenant_id" = String, Path, description = "Tenant identifier"),
        ("exec_id" = String, Path, description = "Execution UUID"),
    ),
    responses(
        (status = 200, description = "The stored contexts of the execution", body = ExecutionContextResponse),
        (status = 400, description = "Invalid execution ID. Codes: `invalid_request`.", body = cloacina_api_types::ErrorBody),
        (status = 401, description = "No key, or the key is not valid, is revoked or has expired. Codes: `unauthorized`, `key_expired`.", body = cloacina_api_types::ErrorBody),
        (status = 403, description = "The key is not of this tenant, or its role lacks the permission. Codes: `tenant_access_denied`, `insufficient_permissions`.", body = cloacina_api_types::ErrorBody),
        (status = 404, description = "Execution not found. Codes: `execution_not_found`.", body = cloacina_api_types::ErrorBody),
        (status = 500, description = "Internal error, or the server cannot read the tenant's stored secrets to check the values. Codes: `internal_error`.", body = cloacina_api_types::ErrorBody),
    ),
    security(("api_key" = []))
)]
pub async fn get_execution_context(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthenticatedKey>,
    Path((tenant_id, exec_id)): Path<(String, String)>,
) -> Response {
    let Ok(id) = uuid::Uuid::parse_str(&exec_id) else {
        return ApiError::bad_request("invalid_request", "invalid execution ID").into_response();
    };
    let tenant_db = match state
        .tenant_databases
        .resolve(&tenant_id, &state.database)
        .await
    {
        Ok(db) => db,
        Err(e) => return ApiError::internal_logged("tenant database error", &e).into_response(),
    };
    let dal = cloacina::dal::DAL::new(tenant_db.clone());
    let run = UniversalUuid(id);

    let execution = match dal.workflow_execution().get_by_id(run).await {
        Ok(execution) => execution,
        Err(e) => {
            return ApiError::not_found("execution_not_found", format!("{}", e)).into_response();
        }
    };
    let rows = match dal.task_execution_metadata().list_for_workflow(run).await {
        Ok(rows) => rows,
        Err(e) => {
            return ApiError::internal_logged("read task contexts failed", &e).into_response();
        }
    };
    let redactor = match Redactor::for_run(&tenant_id, &tenant_db, &execution.workflow_name).await {
        Ok(redactor) => redactor,
        Err(why) => {
            return ApiError::internal_logged("execution context not checked for secrets", &why)
                .into_response();
        }
    };

    // The size each task recorded, by context, so a context over the cap is
    // not read.
    let known_sizes: HashMap<UniversalUuid, i64> = rows
        .iter()
        .filter_map(|row| Some((row.context_id?, row.context_size_bytes?)))
        .collect();
    let mut budget = Budget::new(MAX_CONTEXT_BYTES, MAX_TOTAL_BYTES);
    let mut texts: HashMap<UniversalUuid, String> = HashMap::new();

    let context = match execution.context_id {
        Some(context_id) => {
            let known = known_sizes.get(&context_id).copied();
            match read_context(&dal, context_id, known, &mut texts, &mut budget, &redactor).await {
                Ok(view) => Some(view),
                Err(e) => return e.into_response(),
            }
        }
        None => None,
    };
    let mut tasks = Vec::with_capacity(rows.len());
    for row in rows {
        let context = match row.context_id {
            Some(context_id) => {
                match read_context(
                    &dal,
                    context_id,
                    row.context_size_bytes,
                    &mut texts,
                    &mut budget,
                    &redactor,
                )
                .await
                {
                    Ok(view) => Some(view),
                    Err(e) => return e.into_response(),
                }
            }
            None => None,
        };
        tasks.push(TaskContextDetail {
            task_id: row.task_execution_id.0.to_string(),
            task_name: row.task_name,
            context,
        });
    }

    Json(ExecutionContextResponse {
        tenant_id,
        execution_id: exec_id,
        context,
        tasks,
        max_context_bytes: MAX_CONTEXT_BYTES as i64,
        max_total_bytes: MAX_TOTAL_BYTES as i64,
    })
    .into_response()
}

/// Read one stored context, unless its known size is over the budget, and
/// make its view.
async fn read_context(
    dal: &cloacina::dal::DAL,
    context_id: UniversalUuid,
    known_size: Option<i64>,
    texts: &mut HashMap<UniversalUuid, String>,
    budget: &mut Budget,
    redactor: &Redactor,
) -> Result<StoredContext, ApiError> {
    if let Some(size) = known_size.and_then(|s| usize::try_from(s).ok())
        && !budget.admits(size)
    {
        return Ok(truncated(size));
    }
    let text = match texts.entry(context_id) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => entry.insert(
            dal.context()
                .read_text(context_id)
                .await
                .map_err(|e| ApiError::internal_logged("read context failed", &e))?,
        ),
    };
    view(text, budget, redactor)
        .map_err(|e| ApiError::internal_logged("stored context is not JSON", &e))
}

/// The caps of one answer, and what it has used.
struct Budget {
    per_context: usize,
    total: usize,
    used: usize,
}

impl Budget {
    fn new(per_context: usize, total: usize) -> Self {
        Self {
            per_context,
            total,
            used: 0,
        }
    }

    /// `true` when a context of `size` bytes fits in the answer.
    fn admits(&self, size: usize) -> bool {
        size <= self.per_context && self.used.saturating_add(size) <= self.total
    }
}

/// The view of a context the answer gives without its values.
fn truncated(size: usize) -> StoredContext {
    StoredContext {
        value: None,
        size_bytes: size as i64,
        truncated: true,
        redacted: Vec::new(),
    }
}

/// The view of the stored JSON text of a context: its values, redacted, when
/// it fits in the budget.
fn view(
    text: &str,
    budget: &mut Budget,
    redactor: &Redactor,
) -> Result<StoredContext, serde_json::Error> {
    let size = text.len();
    if !budget.admits(size) {
        return Ok(truncated(size));
    }
    budget.used += size;
    let mut value: Value = serde_json::from_str(text)?;
    let redacted = redactor.redact(&mut value);
    Ok(StoredContext {
        value: Some(value),
        size_bytes: size as i64,
        truncated: false,
        redacted,
    })
}

/// What the route does not give in clear.
#[derive(Default)]
struct Redactor {
    /// The names of the encrypted inputs of the workflow: the route redacts
    /// the values of these top-level keys.
    encrypted_inputs: BTreeSet<String>,
    /// The non-empty field values of the tenant's stored secrets.
    secret_values: Vec<String>,
}

impl Redactor {
    /// The redactor of a run of `workflow` in `tenant`: the workflow's
    /// encrypted inputs and the values of the tenant's stored secrets.
    ///
    /// An error when the server cannot list the tenant's stored secrets.
    /// Also an error when the tenant has stored secrets and the server has
    /// no KEK to read them. The route then gives nothing that it did not
    /// check. The redactor leaves out a secret that does not decrypt, with a
    /// warning: no task can read it either.
    // Cognitive complexity 29 (limit 25), 8 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn for_run(
        tenant: &str,
        tenant_db: &cloacina::Database,
        workflow: &str,
    ) -> Result<Self, String> {
        let mut redactor = Self::default();

        let storage = cloacina::dal::UnifiedRegistryStorage::new(tenant_db.clone());
        match cloacina::registry::workflow_registry::WorkflowRegistryImpl::new(
            storage,
            tenant_db.clone(),
        ) {
            Ok(registry) => match registry.get_workflow_declared_params(workflow).await {
                Ok(params) => {
                    redactor.encrypted_inputs = params
                        .into_iter()
                        .filter(|p| p.encrypted)
                        .map(|p| p.name)
                        .collect();
                }
                Err(e) => warn!(%workflow, error = %e, "declared inputs not read"),
            },
            Err(e) => warn!(%workflow, error = %e, "workflow registry not opened"),
        }

        let org = cloacina::security::tenant_org_id(tenant);
        let store =
            cloacina::security::SecretStore::new(cloacina::dal::DAL::new(tenant_db.clone()));
        let secrets = store
            .list_secrets_metadata(org)
            .await
            .map_err(|e| format!("list the stored secrets: {e}"))?;
        if secrets.is_empty() {
            return Ok(redactor);
        }
        let kek = cloacina::security::SecretStoreResolver::kek_from_env()
            .map_err(|e| format!("the tenant has stored secrets and no KEK to read them: {e}"))?;
        for secret in secrets {
            match store.resolve_secret(org, &secret.name, &kek).await {
                Ok(fields) => redactor
                    .secret_values
                    .extend(fields.into_values().filter(|v| !v.is_empty())),
                Err(e) => warn!(
                    secret = %secret.name,
                    error = %e,
                    "stored secret not read; contexts are not checked for its values"
                ),
            }
        }
        Ok(redactor)
    }

    /// Replace each value not given in clear with a marker. Returns the JSON
    /// pointer of each marker.
    fn redact(&self, value: &mut Value) -> Vec<String> {
        let mut pointers = Vec::new();
        if let Value::Object(map) = value
            && !self.any_key_holds_secret(map)
        {
            for (key, item) in map.iter_mut() {
                let pointer = format!("/{}", escape(key));
                if self.encrypted_inputs.contains(key) {
                    *item = marker(REASON_ENCRYPTED_INPUT);
                    pointers.push(pointer);
                } else {
                    self.walk(item, pointer, &mut pointers);
                }
            }
            return pointers;
        }
        self.walk(value, String::new(), &mut pointers);
        pointers
    }

    fn walk(&self, value: &mut Value, pointer: String, pointers: &mut Vec<String>) {
        match value {
            Value::String(s) if self.holds_secret(s) => {
                *value = marker(REASON_SECRET);
                pointers.push(pointer);
            }
            // A key cannot be replaced on its own: the whole object goes.
            Value::Object(map) if self.any_key_holds_secret(map) => {
                *value = marker(REASON_SECRET);
                pointers.push(pointer);
            }
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    self.walk(item, format!("{pointer}/{}", escape(key)), pointers);
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    self.walk(item, format!("{pointer}/{index}"), pointers);
                }
            }
            _ => {}
        }
    }

    fn holds_secret(&self, s: &str) -> bool {
        self.secret_values.iter().any(|v| s.contains(v.as_str()))
    }

    fn any_key_holds_secret(&self, map: &serde_json::Map<String, Value>) -> bool {
        map.keys().any(|k| self.holds_secret(k))
    }
}

fn marker(reason: &str) -> Value {
    serde_json::json!({ REDACTED_KEY: reason })
}

/// A key as a JSON pointer token (RFC 6901).
fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redactor(inputs: &[&str], values: &[&str]) -> Redactor {
        Redactor {
            encrypted_inputs: inputs.iter().map(|s| s.to_string()).collect(),
            secret_values: values.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn a_string_that_holds_a_secret_value_is_replaced() {
        let r = redactor(&[], &["hunter2"]);
        let mut value = serde_json::json!({
            "pw": "hunter2",
            "dsn": "u:hunter2@h",
            "deep": {"list": [1, "hunter2x", "fine"]},
            "n": 7,
        });
        let mut pointers = r.redact(&mut value);
        pointers.sort();
        assert_eq!(pointers, ["/deep/list/1", "/dsn", "/pw"]);
        let m = serde_json::json!({"$redacted": "secret"});
        assert_eq!(
            value,
            serde_json::json!({
                "pw": m, "dsn": m, "deep": {"list": [1, m, "fine"]}, "n": 7,
            })
        );
    }

    #[test]
    fn an_encrypted_input_is_replaced_at_the_top_level_only() {
        let r = redactor(&["token"], &[]);
        let mut value = serde_json::json!({"token": "abc", "inner": {"token": "keep"}});
        assert_eq!(r.redact(&mut value), ["/token"]);
        assert_eq!(
            value["token"],
            serde_json::json!({"$redacted": "encrypted_input"})
        );
        assert_eq!(value["inner"]["token"], "keep");
    }

    #[test]
    fn an_object_with_a_key_that_holds_a_secret_is_replaced_whole() {
        let r = redactor(&[], &["hunter2"]);
        let mut value = serde_json::json!({"by_pw": {"hunter2": 1}, "ok": 1});
        assert_eq!(r.redact(&mut value), ["/by_pw"]);
        let mut top = serde_json::json!({"hunter2": 1});
        assert_eq!(r.redact(&mut top), [""]);
        assert_eq!(top, serde_json::json!({"$redacted": "secret"}));
    }

    #[test]
    fn a_pointer_escapes_tilde_and_slash() {
        let r = redactor(&[], &["s3cret"]);
        let mut value = serde_json::json!({"a/b~c": "s3cret"});
        assert_eq!(r.redact(&mut value), ["/a~1b~0c"]);
    }

    #[test]
    fn nothing_is_replaced_with_no_secret_and_no_input() {
        let r = redactor(&[], &[]);
        let mut value = serde_json::json!({"a": "", "b": ["x"]});
        assert!(r.redact(&mut value).is_empty());
        assert_eq!(value, serde_json::json!({"a": "", "b": ["x"]}));
    }

    #[test]
    fn a_context_over_a_cap_comes_without_values() {
        let r = redactor(&[], &[]);
        let mut budget = Budget::new(10, 15);
        let small = view(r#"{"a":1}"#, &mut budget, &r).unwrap();
        assert!(!small.truncated);
        assert_eq!(small.size_bytes, 7);
        assert_eq!(small.value, Some(serde_json::json!({"a": 1})));

        // Over the cap of one context.
        let big = view(r#"{"a":"0123456"}"#, &mut budget, &r).unwrap();
        assert!(big.truncated);
        assert_eq!(big.value, None);
        assert_eq!(big.size_bytes, 15);

        // Fits the cap of one context, but not what is left of the total.
        let late = view(r#"{"bb":22}"#, &mut budget, &r).unwrap();
        assert!(late.truncated, "7 + 9 > 15");
        // A smaller one still fits.
        assert!(!view("{}", &mut budget, &r).unwrap().truncated);
        assert_eq!(budget.used, 9);
    }
}
