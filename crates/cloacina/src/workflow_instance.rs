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

//! Parameterized workflow instances (COLLIERY-I-0115).
//!
//! A [`WorkflowInstance`] is a *partial*: a clonable, serializable value of
//! `(workflow name + fully-resolved bound parameters)`. It is NOT a captured
//! closure. The same workflow can run in-process, in a dlopen'd package or
//! on a remote fleet agent. Thus an instance binds only data that travels
//! with the execution (in the `Context`).
//! [`WorkflowInstanceBuilder::build`] takes a snapshot of the defaults.
//! A registered instance is an immutable snapshot: register it again to
//! take new defaults.
//!
//! The params arrive as FLAT top-level context keys. The validated execute
//! path of the server uses the same mapping. The reserved keys of the
//! scheduler (`scheduled_time`, `schedule_id`, `schedule_timezone`,
//! `schedule_expression`, `trigger_name`, `triggered_at`) always win on a
//! conflict, so a binding can never spoof them.

use serde::{Deserialize, Serialize};

use cloacina_api_types::InputSlot;

/// Context keys that the cron/trigger schedulers own. Instance params can
/// never override these: the schedulers write them after the params merge.
pub const RESERVED_FIRE_KEYS: &[&str] = &[
    "scheduled_time",
    "schedule_id",
    "schedule_timezone",
    "schedule_expression",
    "trigger_name",
    "triggered_at",
];

/// Context key for the start of the interval that an execution covers
/// (CLOACINA-T-1020). On a cron execution, the scheduler sets it to the fire
/// time of the expression before `scheduled_time`, as RFC 3339 in UTC.
///
/// This key and [`INTERVAL_END_KEY`] are NOT in [`RESERVED_FIRE_KEYS`].
/// A manual execution sets them. Thus a history load or a new execution of
/// one interval gives the workflow the interval in the same keys as a
/// scheduled execution. On a cron execution, the scheduler writes them after
/// the bound params, so its values win.
pub const INTERVAL_START_KEY: &str = "interval_start";

/// Context key for the end of the interval that an execution covers
/// (CLOACINA-T-1020). On a cron execution it equals `scheduled_time`. See
/// [`INTERVAL_START_KEY`].
pub const INTERVAL_END_KEY: &str = "interval_end";

/// Context key for the id of the backfill that started an execution
/// (CLOACINA-T-1020). The scheduler sets it on each execution of a backfill,
/// next to the interval keys. Not in [`RESERVED_FIRE_KEYS`].
pub const BACKFILL_ID_KEY: &str = "backfill_id";

/// Checks the interval keys of a manual execution (CLOACINA-T-1020).
///
/// An execution with no interval key is fine. An execution that sets one
/// must set both:
/// each an RFC 3339 timestamp, `interval_end` after `interval_start`. The
/// error is a message for the caller.
///
/// # Errors
/// Returns a message when an interval key is not an RFC 3339 string.
/// Returns a message when the context has only one of the two keys.
/// Returns a message when `interval_end` is not after `interval_start`.
pub fn validate_interval_keys(
    context: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), String> {
    let read = |key: &str| -> Result<Option<chrono::DateTime<chrono::FixedOffset>>, String> {
        match context.get(key) {
            None => Ok(None),
            Some(serde_json::Value::String(text)) => chrono::DateTime::parse_from_rfc3339(text)
                .map(Some)
                .map_err(|e| {
                    format!(
                        "{key} must be an RFC 3339 timestamp such as 2026-01-31T06:00:00Z: '{text}' is not ({e})"
                    )
                }),
            Some(other) => Err(format!(
                "{key} must be an RFC 3339 timestamp in a string such as \"2026-01-31T06:00:00Z\": got {other}"
            )),
        }
    };
    let start = read(INTERVAL_START_KEY)?;
    let end = read(INTERVAL_END_KEY)?;
    match (start, end) {
        (None, None) => Ok(()),
        (Some(start), Some(end)) if end > start => Ok(()),
        (Some(start), Some(end)) => Err(format!(
            "{INTERVAL_END_KEY} must be after {INTERVAL_START_KEY}: got {} and {}",
            end.to_rfc3339(),
            start.to_rfc3339()
        )),
        (Some(_), None) => Err(format!(
            "{INTERVAL_START_KEY} is set and {INTERVAL_END_KEY} is not: set both or none"
        )),
        (None, Some(_)) => Err(format!(
            "{INTERVAL_END_KEY} is set and {INTERVAL_START_KEY} is not: set both or none"
        )),
    }
}

/// Errors from the construction or use of a workflow instance.
#[derive(Debug, thiserror::Error)]
pub enum WorkflowInstanceError {
    /// A supplied param that the workflow does not declare. The value is the param name.
    #[error("unknown param '{0}' — the workflow does not declare it")]
    UnknownParam(String),
    /// A required param with no value and no default. The value is the param name.
    #[error("required param '{0}' was not supplied and has no default")]
    MissingParam(String),
    /// A declared secret with no binding. The value is the secret name.
    #[error("{}", missing_secret_ref_message(.0))]
    MissingSecretRef(String),
    /// A param with the name of a reserved scheduler key. The value is the param name.
    #[error("param '{0}' conflicts with the reserved scheduler key of the same name")]
    ReservedParam(String),
    /// A param that failed the check against its schema.
    #[error("param '{name}' failed schema validation: {message}")]
    InvalidParam {
        /// The name of the param.
        name: String,
        /// The text of the schema error.
        message: String,
    },
    /// An encrypted param bound to a literal value, not a secret reference. The value is the
    /// param name.
    #[error(
        "param '{0}' is declared as an encrypted secret and must be bound with a \
         {{\"$secret\": \"name\"}} reference, not a literal value"
    )]
    SecretRequiresRef(String),
    /// A plain param bound to a secret reference. The value is the param name.
    #[error(
        "param '{0}' is not declared as a secret but was bound with a \
         {{\"$secret\": \"name\"}} reference"
    )]
    UnexpectedSecretRef(String),
    /// A param with a secret reference of a bad form.
    #[error("param '{name}' has a malformed secret reference: {message}")]
    MalformedSecretRef {
        /// The name of the param.
        name: String,
        /// The text that says what is wrong with the reference.
        message: String,
    },
    /// The params did not serialize to JSON. The value is the error text.
    #[error("serialization: {0}")]
    Serialization(String),
}

/// The message for a declared secret that the supplied params or context do
/// not bind (CLOACINA-T-1035). It names the secret and shows the reference to
/// add. [`WorkflowInstanceBuilder::build`] and the check of an execute
/// context in the server both use it.
pub fn missing_secret_ref_message(name: &str) -> String {
    format!(
        "secret '{}' is declared by the workflow but not bound: add a reference for it, {}",
        name,
        cloacina_workflow::secret::secret_ref_form(name)
    )
}

/// The instance-param marker key for a secret reference (COLLIERY-I-0132 /
/// CLOACINA-T-0859, design D-4). An instance binds a declared encrypted input with
/// the param value `{"$secret": "secret_name"}`.
pub const SECRET_REF_MARKER: &str = "$secret";

/// Classify an instance-param value as a secret reference.
///
/// Returns:
/// - `Ok(Some(secret_name))` when `value` is exactly `{"$secret": "<name>"}`
///   (a single `$secret` key mapping to a non-empty string);
/// - `Ok(None)` for any value that is not a `$secret` marker object (a plain
///   param);
/// - `Err(message)` when the value *looks like* a secret reference but has
///   a bad form: it has `$secret`, but not as a lone non-empty string key.
///   This gives a clear error, not a silent wrong route.
///
/// # Errors
/// Returns a message when the value has a `$secret` key but is not a valid reference.
pub fn secret_ref_target(value: &serde_json::Value) -> Result<Option<String>, String> {
    let serde_json::Value::Object(map) = value else {
        return Ok(None);
    };
    if !map.contains_key(SECRET_REF_MARKER) {
        return Ok(None);
    }
    if map.len() != 1 {
        return Err(format!(
            "a '{}' reference object must contain only the '{}' key",
            SECRET_REF_MARKER, SECRET_REF_MARKER
        ));
    }
    match map.get(SECRET_REF_MARKER) {
        Some(serde_json::Value::String(name)) if !name.is_empty() => Ok(Some(name.clone())),
        _ => Err(format!(
            "'{}' must reference a non-empty secret name string",
            SECRET_REF_MARKER
        )),
    }
}

/// A fully-resolved, immutable, serializable workflow "partial"
/// (COLLIERY-I-0115 decision #1). Build it with [`WorkflowInstanceBuilder`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowInstance {
    /// The name of the workflow of this instance.
    pub workflow_name: String,
    /// Fully-resolved params, validated against the declared slots: each
    /// supplied param, and the default of each omitted param that has one
    /// (a snapshot at build).
    pub params: serde_json::Map<String, serde_json::Value>,
}

impl WorkflowInstance {
    /// Start the construction of an instance of `workflow_name`.
    pub fn builder(workflow_name: impl Into<String>) -> WorkflowInstanceBuilder {
        WorkflowInstanceBuilder {
            workflow_name: workflow_name.into(),
            supplied: serde_json::Map::new(),
        }
    }

    /// Construct from an ALREADY-RESOLVED param map, and trust the caller.
    /// It is for dynamic surfaces that do not have the declared slots, e.g.
    /// the Python bindings. The validated path is [`Self::builder`].
    pub fn from_resolved(
        workflow_name: impl Into<String>,
        params: serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        Self {
            workflow_name: workflow_name.into(),
            params,
        }
    }

    /// The params of the instance as a `Context`-ready JSON object string.
    /// The register call stores it on the schedule row.
    ///
    /// # Errors
    /// Returns `Serialization` when the params do not serialize to JSON.
    pub fn params_json(&self) -> Result<String, WorkflowInstanceError> {
        serde_json::to_string(&self.params)
            .map_err(|e| WorkflowInstanceError::Serialization(e.to_string()))
    }
}

/// `.param(k, v)` binds values. [`build`](Self::build) validates them
/// against the declared input slots of the workflow and takes a snapshot of
/// the defaults.
pub struct WorkflowInstanceBuilder {
    workflow_name: String,
    supplied: serde_json::Map<String, serde_json::Value>,
}

impl WorkflowInstanceBuilder {
    /// Bind a param value. Values must be serde-serializable data — you can
    /// bind a path, a mode, an ID; not a live handle (decision #1).
    ///
    /// # Errors
    /// Returns `Serialization` when `value` does not serialize to JSON.
    pub fn param(
        mut self,
        name: impl Into<String>,
        value: impl Serialize,
    ) -> Result<Self, WorkflowInstanceError> {
        let name = name.into();
        let value = serde_json::to_value(value)
            .map_err(|e| WorkflowInstanceError::Serialization(e.to_string()))?;
        self.supplied.insert(name, value);
        Ok(self)
    }

    /// Validate against the declared input slots of the workflow and make the
    /// fully-resolved instance:
    /// - unknown supplied param → error
    /// - required (no default) and omitted → error
    /// - omitted with default → default snapshotted NOW (decision #3)
    /// - param named like a reserved scheduler key → error
    ///
    /// # Errors
    /// Returns `UnknownParam` or `ReservedParam` for a bad supplied or declared name.
    /// Returns `MalformedSecretRef`, `SecretRequiresRef` or `UnexpectedSecretRef` for a bad
    /// secret binding.
    /// Returns `MissingSecretRef` or `MissingParam` when a value is missing and has no default.
    pub fn build(self, declared: &[InputSlot]) -> Result<WorkflowInstance, WorkflowInstanceError> {
        for name in self.supplied.keys() {
            if !declared.iter().any(|s| &s.name == name) {
                return Err(WorkflowInstanceError::UnknownParam(name.clone()));
            }
            if RESERVED_FIRE_KEYS.contains(&name.as_str()) {
                return Err(WorkflowInstanceError::ReservedParam(name.clone()));
            }
        }

        let mut resolved = serde_json::Map::new();
        for slot in declared {
            if RESERVED_FIRE_KEYS.contains(&slot.name.as_str()) {
                return Err(WorkflowInstanceError::ReservedParam(slot.name.clone()));
            }
            match self.supplied.get(&slot.name) {
                Some(v) => {
                    // CLOACINA-T-0859: an encrypted slot must be bound with a
                    // `{"$secret": name}` reference (never a literal value, which
                    // would leak into the plaintext context); a plaintext slot
                    // must NOT be bound with a secret reference.
                    let is_ref = secret_ref_target(v)
                        .map_err(|message| WorkflowInstanceError::MalformedSecretRef {
                            name: slot.name.clone(),
                            message,
                        })?
                        .is_some();
                    if slot.encrypted && !is_ref {
                        return Err(WorkflowInstanceError::SecretRequiresRef(slot.name.clone()));
                    }
                    if !slot.encrypted && is_ref {
                        return Err(WorkflowInstanceError::UnexpectedSecretRef(
                            slot.name.clone(),
                        ));
                    }
                    resolved.insert(slot.name.clone(), v.clone());
                }
                None => match &slot.default {
                    Some(d) => {
                        resolved.insert(slot.name.clone(), d.clone());
                    }
                    None if slot.encrypted => {
                        return Err(WorkflowInstanceError::MissingSecretRef(slot.name.clone()));
                    }
                    None if slot.required => {
                        return Err(WorkflowInstanceError::MissingParam(slot.name.clone()));
                    }
                    None => {}
                },
            }
        }

        Ok(WorkflowInstance {
            workflow_name: self.workflow_name,
            params: resolved,
        })
    }
}

/// Puts a value in the context, and replaces a value that is there.
///
/// It looks first: `Context::update` writes a warning for a key that is not
/// there, and a new key is not a fault here (CLOACINA-T-1614).
pub(crate) fn set_context_key(
    context: &mut cloacina_workflow::Context<serde_json::Value>,
    key: &str,
    value: serde_json::Value,
) -> Result<(), cloacina_workflow::ContextError> {
    if context.get(key).is_some() {
        context.update(key, value)
    } else {
        context.insert(key, value)
    }
}

/// Merge the stored instance params of a schedule row into a fire context,
/// as flat top-level keys. The merge SKIPS the reserved scheduler keys: the
/// reserved key always wins. The caller uses `Context::update` semantics, so
/// bound params override a payload from a trigger (OQ-3). The cron and
/// trigger fire paths both use this function.
///
/// # Errors
/// Returns a message when `params_json` is not a JSON object, or a param uses the reserved
/// secret-reference key.
/// Returns a message when a secret reference has a bad form, or a context insert fails.
pub fn merge_instance_params(
    context: &mut crate::Context<serde_json::Value>,
    params_json: &str,
) -> Result<(), String> {
    let params: serde_json::Map<String, serde_json::Value> = serde_json::from_str(params_json)
        .map_err(|e| format!("instance params JSON parse: {}", e))?;

    // CLOACINA-T-0859: `{"$secret": name}` bindings are routed AWAY from the
    // plaintext context. We accumulate only the non-sensitive
    // `local_binding_name -> secret_name` alias here (NAMES only, never values);
    // the resolved secret value never touches the context (NFR-001). The alias
    // map is stored under the reserved `SECRET_REFS_KEY` so the CLOACINA-T-0858 accessor
    // can map a task's declared local name to the concrete secret at fire time.
    let mut secret_refs = serde_json::Map::new();

    for (k, v) in params {
        if RESERVED_FIRE_KEYS.contains(&k.as_str()) {
            continue;
        }
        if k == cloacina_workflow::secret::SECRET_REFS_KEY {
            return Err(format!(
                "instance param '{}' collides with the reserved secret-reference key",
                k
            ));
        }

        match secret_ref_target(&v).map_err(|m| {
            format!(
                "instance param '{}' has a malformed secret reference: {}",
                k, m
            )
        })? {
            // A `$secret` reference: record the alias, keep the value out of the
            // plaintext context entirely.
            Some(secret_name) => {
                secret_refs.insert(k, serde_json::Value::String(secret_name));
            }
            // A plain param: merged as before. Bound params override any
            // same-named key already in the context (e.g. a trigger-produced
            // payload key) — update-or-insert.
            None => {
                set_context_key(context, &k, v)
                    .map_err(|e| format!("instance param '{}' insert: {}", k, e))?;
            }
        }
    }

    if !secret_refs.is_empty() {
        let alias_map = serde_json::Value::Object(secret_refs);
        let key = cloacina_workflow::secret::SECRET_REFS_KEY;
        set_context_key(context, key, alias_map)
            .map_err(|e| format!("secret-reference map insert: {}", e))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(name: &str, required: bool, default: Option<serde_json::Value>) -> InputSlot {
        InputSlot {
            name: name.to_string(),
            required,
            default,
            schema: serde_json::json!({"type": "string"}),
            encrypted: false,
        }
    }

    #[test]
    fn build_resolves_defaults_and_validates() {
        let declared = vec![
            slot("source", true, None),
            slot("mode", false, Some(serde_json::json!("copy"))),
        ];

        // required omitted → error
        let err = WorkflowInstance::builder("sync")
            .build(&declared)
            .unwrap_err();
        assert!(matches!(err, WorkflowInstanceError::MissingParam(_)));

        // unknown → error
        let err = WorkflowInstance::builder("sync")
            .param("nope", "x")
            .unwrap()
            .build(&declared)
            .unwrap_err();
        assert!(matches!(err, WorkflowInstanceError::UnknownParam(_)));

        // defaults snapshot
        let inst = WorkflowInstance::builder("sync")
            .param("source", "/a")
            .unwrap()
            .build(&declared)
            .unwrap();
        assert_eq!(inst.params["source"], serde_json::json!("/a"));
        assert_eq!(inst.params["mode"], serde_json::json!("copy"));

        // serde round-trip (REQ-004)
        let json = serde_json::to_string(&inst).unwrap();
        let back: WorkflowInstance = serde_json::from_str(&json).unwrap();
        assert_eq!(back.params, inst.params);
    }

    #[test]
    fn merge_skips_reserved_and_overrides_payload() {
        let mut ctx: crate::Context<serde_json::Value> = crate::Context::new();
        ctx.insert("from_trigger", serde_json::json!("payload"))
            .unwrap();

        let params = serde_json::json!({
            "source": "/a",
            "from_trigger": "bound-wins",
            "scheduled_time": "spoof-attempt"
        })
        .to_string();
        merge_instance_params(&mut ctx, &params).unwrap();

        assert_eq!(ctx.get("source").cloned().unwrap(), serde_json::json!("/a"));
        // bound param overrides trigger payload (OQ-3)
        assert_eq!(
            ctx.get("from_trigger").cloned().unwrap(),
            serde_json::json!("bound-wins")
        );
        // reserved key skipped — cannot be spoofed by a binding
        assert!(ctx.get("scheduled_time").is_none());
    }

    /// CLOACINA-T-1020: a manual execution (and a bound param) can set the
    /// interval of the execution. The merge still drops the older scheduler
    /// keys in the same payload.
    #[test]
    fn manual_interval_keys_are_checked() {
        let ctx = |v: serde_json::Value| v.as_object().cloned().unwrap();
        let ok = |v| validate_interval_keys(&ctx(v));

        assert!(ok(serde_json::json!({})).is_ok());
        assert!(ok(serde_json::json!({"other": 1})).is_ok());
        assert!(
            ok(serde_json::json!({
                "interval_start": "2026-01-31T05:00:00Z",
                "interval_end": "2026-01-31T06:00:00+00:00"
            }))
            .is_ok()
        );
        // The offsets differ; the instants are compared.
        assert!(
            ok(serde_json::json!({
                "interval_start": "2026-01-31T05:00:00Z",
                "interval_end": "2026-01-31T07:30:00+02:00"
            }))
            .is_ok()
        );

        let e = ok(serde_json::json!({
            "interval_start": "2026-01-31",
            "interval_end": "2026-01-31T06:00:00Z"
        }))
        .unwrap_err();
        assert!(
            e.contains("interval_start must be an RFC 3339 timestamp"),
            "{e}"
        );

        let e = ok(serde_json::json!({
            "interval_start": 1769835600,
            "interval_end": "2026-01-31T06:00:00Z"
        }))
        .unwrap_err();
        assert!(e.contains("in a string"), "{e}");

        let e = ok(serde_json::json!({
            "interval_start": "2026-01-31T06:00:00Z",
            "interval_end": "2026-01-31T06:00:00Z"
        }))
        .unwrap_err();
        assert!(
            e.contains("interval_end must be after interval_start"),
            "{e}"
        );

        let e = ok(serde_json::json!({"interval_start": "2026-01-31T06:00:00Z"})).unwrap_err();
        assert!(e.contains("set both or none"), "{e}");
        let e = ok(serde_json::json!({"interval_end": "2026-01-31T06:00:00Z"})).unwrap_err();
        assert!(e.contains("set both or none"), "{e}");
    }

    #[test]
    fn merge_keeps_the_interval_keys() {
        assert!(!RESERVED_FIRE_KEYS.contains(&INTERVAL_START_KEY));
        assert!(!RESERVED_FIRE_KEYS.contains(&INTERVAL_END_KEY));

        let mut ctx = crate::Context::<serde_json::Value>::new();
        let sent = serde_json::json!({
            "interval_start": "2026-01-01T04:00:00+00:00",
            "interval_end": "2026-01-01T05:00:00+00:00",
            "scheduled_time": "2026-01-01T05:00:00+00:00",
        })
        .to_string();
        merge_instance_params(&mut ctx, &sent).unwrap();

        assert_eq!(
            ctx.get("interval_start").cloned().unwrap(),
            serde_json::json!("2026-01-01T04:00:00+00:00")
        );
        assert_eq!(
            ctx.get("interval_end").cloned().unwrap(),
            serde_json::json!("2026-01-01T05:00:00+00:00")
        );
        assert!(ctx.get("scheduled_time").is_none());
    }

    // ── CLOACINA-T-0859: `$secret` reference routing ───────────────────────────

    fn secret_slot(name: &str) -> InputSlot {
        InputSlot::secret(name)
    }

    #[test]
    fn secret_ref_target_classifies_values() {
        // A well-formed reference.
        assert_eq!(
            secret_ref_target(&serde_json::json!({"$secret": "db_prod"})).unwrap(),
            Some("db_prod".to_string())
        );
        // Plain values are not references.
        assert_eq!(
            secret_ref_target(&serde_json::json!("plain")).unwrap(),
            None
        );
        assert_eq!(
            secret_ref_target(&serde_json::json!({"host": "x"})).unwrap(),
            None
        );
        // Malformed: extra keys, or non-string / empty target.
        assert!(secret_ref_target(&serde_json::json!({"$secret": "a", "x": 1})).is_err());
        assert!(secret_ref_target(&serde_json::json!({"$secret": 5})).is_err());
        assert!(secret_ref_target(&serde_json::json!({"$secret": ""})).is_err());
    }

    #[test]
    fn merge_routes_secret_refs_away_from_plaintext_context() {
        let mut ctx: crate::Context<serde_json::Value> = crate::Context::new();
        let params = serde_json::json!({
            "region": "us-east-1",
            "dst_credentials": {"$secret": "s3_prod"}
        })
        .to_string();
        merge_instance_params(&mut ctx, &params).unwrap();

        // The plain param is merged normally.
        assert_eq!(
            ctx.get("region").cloned().unwrap(),
            serde_json::json!("us-east-1")
        );
        // The `$secret` marker is NOT stored under its own param key.
        assert!(ctx.get("dst_credentials").is_none());
        // Only the non-sensitive NAME→NAME alias is recorded (never the value).
        let refs = ctx
            .get(cloacina_workflow::secret::SECRET_REFS_KEY)
            .cloned()
            .unwrap();
        assert_eq!(refs, serde_json::json!({"dst_credentials": "s3_prod"}));

        // The serialized context carries no secret VALUE — only names.
        let json = ctx.to_json().unwrap();
        assert!(!json.contains("$secret"));
        assert!(json.contains("s3_prod")); // the alias target (a name) is fine
    }

    #[test]
    fn merge_rejects_malformed_secret_ref_and_reserved_key() {
        let mut ctx: crate::Context<serde_json::Value> = crate::Context::new();
        let bad = serde_json::json!({"cred": {"$secret": 3}}).to_string();
        assert!(merge_instance_params(&mut ctx, &bad).is_err());

        let mut ctx2: crate::Context<serde_json::Value> = crate::Context::new();
        let reserved = serde_json::json!({
            cloacina_workflow::secret::SECRET_REFS_KEY: {"x": "y"}
        })
        .to_string();
        assert!(merge_instance_params(&mut ctx2, &reserved).is_err());
    }

    #[test]
    fn build_requires_secret_slot_bound_with_ref() {
        let declared = vec![slot("source", true, None), secret_slot("db")];

        // Encrypted slot left unbound → MissingSecretRef: the message names the
        // secret and shows the reference to add (CLOACINA-T-1035).
        let err = WorkflowInstance::builder("sync")
            .param("source", "/a")
            .unwrap()
            .build(&declared)
            .unwrap_err();
        assert!(matches!(err, WorkflowInstanceError::MissingSecretRef(_)));
        let message = err.to_string();
        assert!(message.contains("secret 'db'"), "{message}");
        assert!(
            message.contains(r#"{"db": {"$secret": "<name of a stored secret>"}}"#),
            "{message}"
        );

        // Encrypted slot bound with a literal value → SecretRequiresRef.
        let err = WorkflowInstance::builder("sync")
            .param("source", "/a")
            .unwrap()
            .param("db", "plaintext-password")
            .unwrap()
            .build(&declared)
            .unwrap_err();
        assert!(matches!(err, WorkflowInstanceError::SecretRequiresRef(_)));

        // Encrypted slot bound with a `$secret` ref → OK; the marker rides in params.
        let inst = WorkflowInstance::builder("sync")
            .param("source", "/a")
            .unwrap()
            .param("db", serde_json::json!({"$secret": "db_prod"}))
            .unwrap()
            .build(&declared)
            .unwrap();
        assert_eq!(inst.params["db"], serde_json::json!({"$secret": "db_prod"}));
    }

    #[test]
    fn build_rejects_secret_ref_on_plaintext_slot() {
        let declared = vec![slot("mode", true, None)];
        let err = WorkflowInstance::builder("sync")
            .param("mode", serde_json::json!({"$secret": "leak"}))
            .unwrap()
            .build(&declared)
            .unwrap_err();
        assert!(matches!(err, WorkflowInstanceError::UnexpectedSecretRef(_)));
    }
}
