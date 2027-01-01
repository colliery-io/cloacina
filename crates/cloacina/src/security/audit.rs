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

//! Security audit log events for a SIEM.
//!
//! This module writes a structured audit event for each security operation:
//! - package loads (success and failure);
//! - key operations (create, revoke, trust);
//! - signature verification;
//! - compiler builds, tenant teardown, manual reactor fires, manual
//!   accumulator events and login lockouts.
//!
//! Each event has structured fields that common SIEM systems can read. The
//! functions write the events with the `tracing` crate, at `info` or `warn`.

use super::key_manager::KeyError;
use crate::database::universal_types::UniversalUuid;

#[cfg(feature = "server-internal")]
/// Returns the SHA-256 of a package archive, as lowercase hex. The registry
/// keeps this content hash for a package. The audit record of an upload
/// holds it (CLOACINA-T-1024).
pub fn package_content_hash(package_data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(package_data);
    hex::encode(hasher.finalize())
}

/// The event types of the audit events.
pub mod events {
    /// Package load success event type.
    pub(crate) const PACKAGE_LOAD_SUCCESS: &str = "package.load.success";
    /// Package load failure event type.
    pub(crate) const PACKAGE_LOAD_FAILURE: &str = "package.load.failure";
    /// Package signed event type.
    pub(crate) const PACKAGE_SIGNED: &str = "package.signed";
    /// Package sign failure event type.
    pub(crate) const PACKAGE_SIGN_FAILURE: &str = "package.sign.failure";

    /// Signing key created event type.
    pub(crate) const KEY_SIGNING_CREATED: &str = "key.signing.created";
    /// Signing key revoked event type.
    pub(crate) const KEY_SIGNING_REVOKED: &str = "key.signing.revoked";
    /// Signing key create failure event type.
    pub(crate) const KEY_SIGNING_CREATE_FAILED: &str = "key.signing.create_failed";
    /// Signing key revoke failure event type.
    pub(crate) const KEY_SIGNING_REVOKE_FAILED: &str = "key.signing.revoke_failed";
    /// Signing key exported event type.
    pub(crate) const KEY_EXPORTED: &str = "key.exported";

    /// Trusted key added event type.
    pub(crate) const KEY_TRUSTED_ADDED: &str = "key.trusted.added";
    /// Trusted key revoked event type.
    pub(crate) const KEY_TRUSTED_REVOKED: &str = "key.trusted.revoked";
    /// Trusted key add failure event type.
    pub(crate) const KEY_TRUSTED_ADD_FAILED: &str = "key.trusted.add_failed";
    /// Trusted key revoke failure event type.
    pub(crate) const KEY_TRUSTED_REVOKE_FAILED: &str = "key.trusted.revoke_failed";

    /// Trust ACL granted event type.
    pub(crate) const KEY_TRUST_ACL_GRANTED: &str = "key.trust_acl.granted";
    /// Trust ACL revoked event type.
    pub(crate) const KEY_TRUST_ACL_REVOKED: &str = "key.trust_acl.revoked";
    /// Trust ACL grant failure event type.
    pub(crate) const KEY_TRUST_ACL_GRANT_FAILED: &str = "key.trust_acl.grant_failed";
    /// Trust ACL revoke failure event type.
    pub(crate) const KEY_TRUST_ACL_REVOKE_FAILED: &str = "key.trust_acl.revoke_failed";

    /// Verification success event type.
    pub(crate) const VERIFICATION_SUCCESS: &str = "verification.success";
    /// Verification failure event type.
    pub(crate) const VERIFICATION_FAILURE: &str = "verification.failure";

    #[cfg(feature = "server-internal")]
    /// Compiler build started event type. `cloacina-compiler` writes it once
    /// for each build claim, after it unpacks the source archive and just
    /// before the build starts. CLOACINA-T-0576.
    pub(crate) const COMPILER_BUILD_STARTED: &str = "compiler.build.started";
    #[cfg(feature = "server-internal")]
    /// Compiler build finished event type. The compiler writes it once for
    /// each build claim, on each outcome (`success`, `failed`,
    /// `timeout_killed`). CLOACINA-T-0576.
    pub(crate) const COMPILER_BUILD_FINISHED: &str = "compiler.build.finished";

    #[cfg(feature = "server-internal")]
    /// CLOACINA-T-0581: the event kinds of a tenant teardown. Each step of
    /// `remove_tenant` has one, so an operator can see what happened and
    /// which step failed.
    pub const TENANT_TEARDOWN_KEYS_REVOKED: &str = "tenant.teardown.keys_revoked";
    #[cfg(feature = "server-internal")]
    /// The event of the teardown step that evicts the runner of the tenant.
    pub const TENANT_TEARDOWN_RUNNER_EVICTED: &str = "tenant.teardown.runner_evicted";
    #[cfg(feature = "server-internal")]
    /// The event of the teardown step that evicts the tenant database from the
    /// cache.
    pub const TENANT_TEARDOWN_DB_CACHE_EVICTED: &str = "tenant.teardown.db_cache_evicted";
    #[cfg(feature = "server-internal")]
    /// The teardown removed the compiler, the agents and the fleet rows of the tenant (CLOACINA-T-1095).
    pub const TENANT_TEARDOWN_FLEET_REMOVED: &str = "tenant.teardown.fleet_removed";
    #[cfg(feature = "server-internal")]
    /// The event of the teardown step that removes the rows of the tenant in the
    /// admin schema, its schema and its database user.
    pub const TENANT_TEARDOWN_SCHEMA_DROPPED: &str = "tenant.teardown.schema_dropped";
    #[cfg(feature = "server-internal")]
    pub(crate) const TENANT_TEARDOWN_COMPLETED: &str = "tenant.teardown.completed";
    #[cfg(feature = "server-internal")]
    pub(crate) const TENANT_TEARDOWN_FAILED: &str = "tenant.teardown.failed";

    #[cfg(feature = "server-internal")]
    /// CLOACINA-T-0751: an operator fired a reactor by hand, through the REST
    /// route `POST /v1/health/reactors/{name}/fire`. A manual fire skips the
    /// real event source. The audit log must mark the graph activity as
    /// operator-injected.
    pub(crate) const REACTOR_MANUAL_FIRE: &str = "reactor.manual_fire";

    #[cfg(feature = "server-internal")]
    /// CLOACINA-T-0923: a login throttle key went over its failure limit, and
    /// the server now locks the key. The server writes it only on the lock
    /// **edge**, not on each attempt during the lock. Thus one incident gives
    /// one audit line. The `scope` field tells a username lock from a
    /// source-IP lock.
    pub(crate) const AUTH_LOGIN_LOCKOUT: &str = "auth.login.lockout";

    #[cfg(feature = "server-internal")]
    /// An operator sent an event to an accumulator by hand, through REST
    /// (CLOACINA-T-0753). Like the manual reactor fire, this skips the real
    /// event source, so the audit log marks it operator-injected.
    pub(crate) const ACCUMULATOR_MANUAL_INJECT: &str = "accumulator.manual_inject";
}

/// Logs the creation of a signing key.
pub(crate) fn log_signing_key_created(
    org_id: UniversalUuid,
    key_id: UniversalUuid,
    key_fingerprint: &str,
    key_name: &str,
) {
    tracing::info!(
        event_type = events::KEY_SIGNING_CREATED,
        org_id = %org_id,
        key_id = %key_id,
        key_fingerprint = %key_fingerprint,
        key_name = %key_name,
        "Signing key created"
    );
}

/// Logs the revocation of a signing key.
pub(crate) fn log_signing_key_revoked(
    org_id: UniversalUuid,
    key_id: UniversalUuid,
    key_fingerprint: &str,
    key_name: Option<&str>,
) {
    tracing::warn!(
        event_type = events::KEY_SIGNING_REVOKED,
        org_id = %org_id,
        key_id = %key_id,
        key_fingerprint = %key_fingerprint,
        key_name = key_name.unwrap_or("<unknown>"),
        "Signing key revoked"
    );
}

/// Logs the export of a public key.
pub(crate) fn log_key_exported(key_id: UniversalUuid, key_fingerprint: &str) {
    tracing::info!(
        event_type = events::KEY_EXPORTED,
        key_id = %key_id,
        key_fingerprint = %key_fingerprint,
        "Public key exported"
    );
}

/// Logs the addition of a trusted key.
pub(crate) fn log_trusted_key_added(
    org_id: UniversalUuid,
    key_id: UniversalUuid,
    key_fingerprint: &str,
    key_name: Option<&str>,
) {
    tracing::warn!(
        event_type = events::KEY_TRUSTED_ADDED,
        org_id = %org_id,
        key_id = %key_id,
        key_fingerprint = %key_fingerprint,
        key_name = key_name.unwrap_or("<unnamed>"),
        "Trusted key added"
    );
}

/// Logs the revocation of a trusted key.
pub(crate) fn log_trusted_key_revoked(key_id: UniversalUuid) {
    tracing::warn!(
        event_type = events::KEY_TRUSTED_REVOKED,
        key_id = %key_id,
        "Trusted key revoked"
    );
}

/// Logs a grant of a trust ACL.
pub(crate) fn log_trust_acl_granted(parent_org: UniversalUuid, child_org: UniversalUuid) {
    tracing::warn!(
        event_type = events::KEY_TRUST_ACL_GRANTED,
        parent_org_id = %parent_org,
        child_org_id = %child_org,
        "Trust ACL granted"
    );
}

/// Logs the revocation of a trust ACL.
pub(crate) fn log_trust_acl_revoked(parent_org: UniversalUuid, child_org: UniversalUuid) {
    tracing::warn!(
        event_type = events::KEY_TRUST_ACL_REVOKED,
        parent_org_id = %parent_org,
        child_org_id = %child_org,
        "Trust ACL revoked"
    );
}

/// The reason of a failed key operation, as a fixed word. The text of the
/// error is not in an audit event: it can hold a name or a value that the
/// caller sent.
fn failure_reason(error: &KeyError) -> &'static str {
    match error {
        KeyError::NotFound(_) | KeyError::TrustNotFound => "not_found",
        KeyError::Revoked(_) => "revoked",
        KeyError::DuplicateName(_) | KeyError::TrustAlreadyExists => "already_exists",
        KeyError::InvalidFormat(_) | KeyError::InvalidPem(_) => "invalid_key",
        KeyError::Encryption(_) => "encryption_error",
        KeyError::Decryption(_) => "decryption_error",
        // A trusted key that the owner has already meets the unique constraint.
        KeyError::Database(text) if text.to_lowercase().contains("unique") => "already_exists",
        KeyError::Database(_) => "database_error",
    }
}

/// Logs a failed operation on a signing key or a trusted key. `event_type` is
/// one of the `*_FAILED` constants. A create and an add have no key id yet.
pub(crate) fn log_key_operation_failed(
    event_type: &'static str,
    org_id: UniversalUuid,
    key_id: Option<UniversalUuid>,
    error: &KeyError,
) {
    tracing::warn!(
        event_type = event_type,
        org_id = %org_id,
        key_id = key_id.map_or_else(|| "<none>".to_string(), |id| id.to_string()),
        failure_reason = failure_reason(error),
        "Key operation failed"
    );
}

/// Logs a failed grant or revoke of a trust ACL.
pub(crate) fn log_trust_acl_operation_failed(
    event_type: &'static str,
    parent_org: UniversalUuid,
    child_org: UniversalUuid,
    error: &KeyError,
) {
    tracing::warn!(
        event_type = event_type,
        parent_org_id = %parent_org,
        child_org_id = %child_org,
        failure_reason = failure_reason(error),
        "Trust ACL operation failed"
    );
}

/// Logs the signature of a package.
pub(crate) fn log_package_signed(package_path: &str, package_hash: &str, key_fingerprint: &str) {
    tracing::info!(
        event_type = events::PACKAGE_SIGNED,
        package_path = %package_path,
        package_hash = %package_hash,
        key_fingerprint = %key_fingerprint,
        "Package signed"
    );
}

/// Logs a failure to sign a package.
pub(crate) fn log_package_sign_failed(package_path: &str, error: &str) {
    tracing::error!(
        event_type = events::PACKAGE_SIGN_FAILURE,
        package_path = %package_path,
        error = %error,
        "Package signing failed"
    );
}

/// Logs a package load that succeeded.
pub fn log_package_load_success(
    org_id: UniversalUuid,
    package_path: &str,
    package_hash: &str,
    signer_fingerprint: Option<&str>,
    signature_verified: bool,
) {
    tracing::info!(
        event_type = events::PACKAGE_LOAD_SUCCESS,
        org_id = %org_id,
        package_path = %package_path,
        package_hash = %package_hash,
        signer_fingerprint = signer_fingerprint.unwrap_or("<none>"),
        signature_verified = signature_verified,
        "Package loaded successfully"
    );
}

/// Logs a package load that failed.
pub fn log_package_load_failure(
    org_id: UniversalUuid,
    package_path: &str,
    error: &str,
    failure_reason: &str,
) {
    tracing::warn!(
        event_type = events::PACKAGE_LOAD_FAILURE,
        org_id = %org_id,
        package_path = %package_path,
        error = %error,
        failure_reason = %failure_reason,
        "Package load failed"
    );
}

/// Logs a signature verification that succeeded.
pub(crate) fn log_verification_success(
    org_id: UniversalUuid,
    package_hash: &str,
    signer_fingerprint: &str,
    signer_name: Option<&str>,
) {
    tracing::info!(
        event_type = events::VERIFICATION_SUCCESS,
        org_id = %org_id,
        package_hash = %package_hash,
        signer_fingerprint = %signer_fingerprint,
        signer_name = signer_name.unwrap_or("<unknown>"),
        "Package signature verified successfully"
    );
}

/// Logs a signature verification that failed.
pub(crate) fn log_verification_failure(
    org_id: UniversalUuid,
    package_hash: &str,
    failure_reason: &str,
    signer_fingerprint: Option<&str>,
) {
    tracing::warn!(
        event_type = events::VERIFICATION_FAILURE,
        org_id = %org_id,
        package_hash = %package_hash,
        failure_reason = %failure_reason,
        signer_fingerprint = signer_fingerprint.unwrap_or("<unknown>"),
        "Package signature verification failed"
    );
}

#[cfg(feature = "server-internal")]
/// CLOACINA-T-0581: logs a tenant teardown step that succeeded. `event_type` is
/// one of the `TENANT_TEARDOWN_*` constants. Each step also gives its count of
/// rows or items, for example the number of revoked keys. Thus an operator can
/// quickly check the result.
pub fn log_tenant_teardown_step(
    event_type: &'static str,
    tenant_id: &str,
    count: usize,
    step_duration_ms: u64,
) {
    tracing::info!(
        event_type = event_type,
        tenant_id = %tenant_id,
        count = count,
        step_duration_ms = step_duration_ms,
        "tenant teardown step"
    );
}

#[cfg(feature = "server-internal")]
/// CLOACINA-T-0581: logs the result of the full tenant teardown.
pub fn log_tenant_teardown_outcome(tenant_id: &str, success: bool, total_duration_ms: u64) {
    if success {
        tracing::info!(
            event_type = events::TENANT_TEARDOWN_COMPLETED,
            tenant_id = %tenant_id,
            total_duration_ms = total_duration_ms,
            "tenant teardown completed"
        );
    } else {
        tracing::warn!(
            event_type = events::TENANT_TEARDOWN_FAILED,
            tenant_id = %tenant_id,
            total_duration_ms = total_duration_ms,
            "tenant teardown failed"
        );
    }
}

#[cfg(feature = "server-internal")]
/// Logs the start of a compiler build. `cloacina-compiler` calls it once for
/// each build claim. It calls it after it unpacks the source archive and
/// calculates the content hashes, just before the build starts. CLOACINA-T-0576.
pub fn log_compiler_build_started(
    build_claim_id: UniversalUuid,
    package_name: &str,
    package_version: &str,
    cargo_toml_hash: &str,
    cargo_lock_hash: Option<&str>,
    compiler_instance_id: UniversalUuid,
) {
    tracing::info!(
        event_type = events::COMPILER_BUILD_STARTED,
        build_claim_id = %build_claim_id,
        package_name = %package_name,
        package_version = %package_version,
        cargo_toml_hash = %cargo_toml_hash,
        cargo_lock_hash = cargo_lock_hash.unwrap_or("<none>"),
        compiler_instance_id = %compiler_instance_id,
        "Compiler build started"
    );
}

#[cfg(feature = "server-internal")]
/// Logs the end of a compiler build. The compiler calls it exactly once for
/// each build claim, on each outcome (`success`, `failed`, `timeout_killed`).
/// CLOACINA-T-0576.
///
/// `exit_status` is `Some(code)` only when cargo exits through `exit()`.
/// `exit_signal` is `Some(name)` only when a signal stops cargo. On
/// `timeout_killed`, the compiler itself sends SIGKILL to cargo, and
/// `exit_signal` is `Some("SIGKILL")`. The log shows `failure_reason` as
/// `<none>` on `success`.
#[allow(clippy::too_many_arguments)]
pub fn log_compiler_build_finished(
    build_claim_id: UniversalUuid,
    package_name: &str,
    package_version: &str,
    cargo_toml_hash: &str,
    cargo_lock_hash: Option<&str>,
    compiler_instance_id: UniversalUuid,
    outcome: &str,
    exit_status: Option<i32>,
    exit_signal: Option<&str>,
    wall_clock_ms: u64,
    failure_reason: Option<&str>,
    // COLLIERY-I-0104 (CLOACINA-T-0854): the isolation level this build ACTUALLY ran
    // under — forensics can prove what contained a given build.
    sandbox_level: &str,
) {
    tracing::info!(
        event_type = events::COMPILER_BUILD_FINISHED,
        sandbox_level = %sandbox_level,
        build_claim_id = %build_claim_id,
        package_name = %package_name,
        package_version = %package_version,
        cargo_toml_hash = %cargo_toml_hash,
        cargo_lock_hash = cargo_lock_hash.unwrap_or("<none>"),
        compiler_instance_id = %compiler_instance_id,
        outcome = %outcome,
        exit_status = exit_status
            .map(|c| c.to_string())
            .unwrap_or_else(|| "<none>".to_string()),
        exit_signal = exit_signal.unwrap_or("<none>"),
        wall_clock_ms = wall_clock_ms,
        failure_reason = failure_reason.unwrap_or("<none>"),
        "Compiler build finished"
    );
}

#[cfg(feature = "server-internal")]
/// CLOACINA-T-0751: logs a reactor fire that an operator starts by hand.
///
/// A manual fire skips the real event source, so the audit log must mark the
/// graph activity that follows as operator-injected. `mode` is the fire mode
/// (`force_fire` or `fire_with`). `sources` holds the names of the sources
/// that get values from the operator. It is empty for a force-fire.
pub fn log_reactor_manual_fire(
    reactor: &str,
    key_id: UniversalUuid,
    key_name: &str,
    tenant_id: Option<&str>,
    mode: &str,
    sources: &[String],
) {
    tracing::warn!(
        event_type = events::REACTOR_MANUAL_FIRE,
        reactor = %reactor,
        key_id = %key_id,
        key_name = %key_name,
        tenant_id = tenant_id.unwrap_or("<none>"),
        mode = %mode,
        sources = %sources.join(","),
        operator_injected = true,
        "Operator manually fired reactor"
    );
}

#[cfg(feature = "server-internal")]
/// Logs an event that an operator sends to an accumulator by hand, through REST (CLOACINA-T-0753).
pub fn log_accumulator_manual_inject(
    accumulator: &str,
    key_id: UniversalUuid,
    key_name: &str,
    tenant_id: Option<&str>,
    delivered: usize,
) {
    tracing::warn!(
        event_type = events::ACCUMULATOR_MANUAL_INJECT,
        accumulator = %accumulator,
        key_id = %key_id,
        key_name = %key_name,
        tenant_id = tenant_id.unwrap_or("<none>"),
        delivered = delivered,
        operator_injected = true,
        "Operator manually injected an accumulator event"
    );
}

#[cfg(feature = "server-internal")]
/// Logs a lockout of a local login (CLOACINA-T-0923, COLLIERY-I-0117 OQ-13).
///
/// The server calls it once, on the lock edge. `throttle_key` is the opaque
/// throttle key (`u:<tenant>/<username>` or `ip:<source>`). It is the same
/// value that the throttle table keeps, so an operator can match the audit
/// line to the row. It holds no credential data.
pub fn log_login_lockout(
    throttle_key: &str,
    scope: &str,
    failure_count: i32,
    locked_for_seconds: i64,
) {
    tracing::warn!(
        event_type = events::AUTH_LOGIN_LOCKOUT,
        throttle_key = %throttle_key,
        scope = %scope,
        failure_count = failure_count,
        locked_for_seconds = locked_for_seconds,
        "Local login locked out after repeated failures"
    );
}

/// Captures the log lines of a test. The key manager tests use it too.
#[cfg(test)]
pub(crate) mod capture {
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    pub(crate) struct StringWriter(Arc<Mutex<Vec<u8>>>);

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

    impl StringWriter {
        /// The captured text.
        pub(crate) fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    /// A second subscriber that lives as long as the process. With one alone,
    /// `tracing` asks the thread that is first at a log line whether anybody
    /// wants it. When that is a different test with no subscriber, the line is
    /// off for each thread, and a capture misses it.
    static SECOND: std::sync::LazyLock<tracing::Dispatch> =
        std::sync::LazyLock::new(|| tracing::Dispatch::new(tracing_subscriber::registry()));

    /// Captures the log lines of this thread until the guard drops.
    pub(crate) fn start() -> (tracing::subscriber::DefaultGuard, StringWriter) {
        std::sync::LazyLock::force(&SECOND);
        let writer = StringWriter(Arc::new(Mutex::new(Vec::new())));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(writer.clone())
            .with_ansi(false)
            .finish();
        (tracing::subscriber::set_default(subscriber), writer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_content_hash_is_sha256_hex() {
        assert_eq!(
            package_content_hash(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
    // Helper to capture log output
    fn with_captured_logs<F>(f: F) -> String
    where
        F: FnOnce(),
    {
        let (_guard, writer) = capture::start();
        f();
        writer.text()
    }

    #[test]
    fn test_log_signing_key_created() {
        let output = with_captured_logs(|| {
            log_signing_key_created(
                UniversalUuid::new_v4(),
                UniversalUuid::new_v4(),
                "abc123",
                "test-key",
            );
        });

        assert!(output.contains(events::KEY_SIGNING_CREATED));
        assert!(output.contains("test-key"));
        assert!(output.contains("abc123"));
    }

    #[test]
    fn test_log_verification_failure() {
        let output = with_captured_logs(|| {
            log_verification_failure(
                UniversalUuid::new_v4(),
                "package_hash_123",
                "untrusted_signer",
                Some("fingerprint_abc"),
            );
        });

        assert!(output.contains(events::VERIFICATION_FAILURE));
        assert!(output.contains("untrusted_signer"));
        assert!(output.contains("fingerprint_abc"));
    }

    #[test]
    fn test_log_package_load_success() {
        let output = with_captured_logs(|| {
            log_package_load_success(
                UniversalUuid::new_v4(),
                "/path/to/package.so",
                "hash_123",
                Some("fingerprint_456"),
                true,
            );
        });

        assert!(output.contains(events::PACKAGE_LOAD_SUCCESS));
        assert!(output.contains("/path/to/package.so"));
        assert!(output.contains("signature_verified"));
    }

    #[test]
    fn test_log_trust_acl_granted() {
        let output = with_captured_logs(|| {
            log_trust_acl_granted(UniversalUuid::new_v4(), UniversalUuid::new_v4());
        });

        assert!(output.contains(events::KEY_TRUST_ACL_GRANTED));
        assert!(output.contains("parent_org_id"));
        assert!(output.contains("child_org_id"));
    }

    #[test]
    fn test_event_type_constants() {
        // Verify event type naming convention follows dot notation
        assert!(events::PACKAGE_LOAD_SUCCESS.starts_with("package."));
        assert!(events::KEY_SIGNING_CREATED.starts_with("key."));
        assert!(events::VERIFICATION_SUCCESS.starts_with("verification."));
    }

    #[test]
    fn test_log_signing_key_revoked() {
        let output = with_captured_logs(|| {
            log_signing_key_revoked(
                UniversalUuid::new_v4(),
                UniversalUuid::new_v4(),
                "fp_abc",
                Some("my-key"),
            );
        });
        assert!(output.contains(events::KEY_SIGNING_REVOKED));
        assert!(output.contains("fp_abc"));
        assert!(output.contains("my-key"));
    }

    #[test]
    fn test_log_signing_key_revoked_no_name() {
        let output = with_captured_logs(|| {
            log_signing_key_revoked(
                UniversalUuid::new_v4(),
                UniversalUuid::new_v4(),
                "fp_xyz",
                None,
            );
        });
        assert!(output.contains(events::KEY_SIGNING_REVOKED));
        assert!(output.contains("<unknown>"));
    }

    #[test]
    fn test_log_key_exported() {
        let output = with_captured_logs(|| {
            log_key_exported(UniversalUuid::new_v4(), "fp_export_123");
        });
        assert!(output.contains(events::KEY_EXPORTED));
        assert!(output.contains("fp_export_123"));
    }

    #[test]
    fn test_log_trusted_key_added() {
        let output = with_captured_logs(|| {
            log_trusted_key_added(
                UniversalUuid::new_v4(),
                UniversalUuid::new_v4(),
                "trusted_fp",
                Some("vendor-key"),
            );
        });
        assert!(output.contains(events::KEY_TRUSTED_ADDED));
        assert!(output.contains("trusted_fp"));
        assert!(output.contains("vendor-key"));
    }

    #[test]
    fn test_log_trusted_key_added_no_name() {
        let output = with_captured_logs(|| {
            log_trusted_key_added(
                UniversalUuid::new_v4(),
                UniversalUuid::new_v4(),
                "trusted_fp2",
                None,
            );
        });
        assert!(output.contains(events::KEY_TRUSTED_ADDED));
        assert!(output.contains("<unnamed>"));
    }

    #[test]
    fn test_log_trusted_key_revoked() {
        let output = with_captured_logs(|| {
            log_trusted_key_revoked(UniversalUuid::new_v4());
        });
        assert!(output.contains(events::KEY_TRUSTED_REVOKED));
    }

    #[test]
    fn test_log_trust_acl_revoked() {
        let output = with_captured_logs(|| {
            log_trust_acl_revoked(UniversalUuid::new_v4(), UniversalUuid::new_v4());
        });
        assert!(output.contains(events::KEY_TRUST_ACL_REVOKED));
        assert!(output.contains("parent_org_id"));
        assert!(output.contains("child_org_id"));
    }

    #[test]
    fn test_log_package_signed() {
        let output = with_captured_logs(|| {
            log_package_signed("/tmp/pkg.tar.gz", "hash_abc", "fp_signer");
        });
        assert!(output.contains(events::PACKAGE_SIGNED));
        assert!(output.contains("/tmp/pkg.tar.gz"));
        assert!(output.contains("hash_abc"));
        assert!(output.contains("fp_signer"));
    }

    #[test]
    fn test_log_package_sign_failed() {
        let output = with_captured_logs(|| {
            log_package_sign_failed("/tmp/bad.tar.gz", "key not found");
        });
        assert!(output.contains(events::PACKAGE_SIGN_FAILURE));
        assert!(output.contains("/tmp/bad.tar.gz"));
        assert!(output.contains("key not found"));
    }

    #[test]
    fn test_log_package_load_failure() {
        let output = with_captured_logs(|| {
            log_package_load_failure(
                UniversalUuid::new_v4(),
                "/path/to/bad.so",
                "hash mismatch",
                "tampered",
            );
        });
        assert!(output.contains(events::PACKAGE_LOAD_FAILURE));
        assert!(output.contains("/path/to/bad.so"));
        assert!(output.contains("hash mismatch"));
        assert!(output.contains("tampered"));
    }

    #[test]
    fn test_log_verification_success() {
        let output = with_captured_logs(|| {
            log_verification_success(
                UniversalUuid::new_v4(),
                "pkg_hash_ok",
                "signer_fp_ok",
                Some("trusted-vendor"),
            );
        });
        assert!(output.contains(events::VERIFICATION_SUCCESS));
        assert!(output.contains("pkg_hash_ok"));
        assert!(output.contains("signer_fp_ok"));
        assert!(output.contains("trusted-vendor"));
    }

    #[test]
    fn test_log_verification_success_no_name() {
        let output = with_captured_logs(|| {
            log_verification_success(UniversalUuid::new_v4(), "pkg_hash", "signer_fp", None);
        });
        assert!(output.contains(events::VERIFICATION_SUCCESS));
        assert!(output.contains("<unknown>"));
    }

    #[test]
    fn test_log_verification_failure_no_fingerprint() {
        let output = with_captured_logs(|| {
            log_verification_failure(UniversalUuid::new_v4(), "pkg_hash", "no matching key", None);
        });
        assert!(output.contains(events::VERIFICATION_FAILURE));
        assert!(output.contains("<unknown>"));
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0576: compiler build audit events
    // -----------------------------------------------------------------------

    #[test]
    fn test_log_compiler_build_started_full_payload() {
        let output = with_captured_logs(|| {
            log_compiler_build_started(
                UniversalUuid::new_v4(),
                "my-package",
                "1.2.3",
                "deadbeefcafef00d",
                Some("0123456789abcdef"),
                UniversalUuid::new_v4(),
            );
        });
        assert!(output.contains(events::COMPILER_BUILD_STARTED));
        assert!(output.contains("my-package"));
        assert!(output.contains("1.2.3"));
        assert!(output.contains("deadbeefcafef00d"));
        assert!(output.contains("0123456789abcdef"));
        assert!(output.contains("build_claim_id"));
        assert!(output.contains("compiler_instance_id"));
    }

    #[test]
    fn test_log_compiler_build_started_no_lockfile_renders_none() {
        let output = with_captured_logs(|| {
            log_compiler_build_started(
                UniversalUuid::new_v4(),
                "pkg-without-lock",
                "0.0.1",
                "abc",
                None,
                UniversalUuid::new_v4(),
            );
        });
        assert!(output.contains(events::COMPILER_BUILD_STARTED));
        // The lockfile field should render `<none>` placeholder.
        assert!(output.contains("cargo_lock_hash"));
        assert!(output.contains("<none>"));
    }

    #[test]
    fn test_log_compiler_build_finished_success() {
        let output = with_captured_logs(|| {
            log_compiler_build_finished(
                UniversalUuid::new_v4(),
                "happy-pkg",
                "1.0.0",
                "cafe",
                Some("babe"),
                UniversalUuid::new_v4(),
                "success",
                Some(0),
                None,
                4250,
                None,
                "bwrap",
            );
        });
        assert!(output.contains(events::COMPILER_BUILD_FINISHED));
        assert!(output.contains("outcome=\"success\"") || output.contains("outcome=success"));
        assert!(output.contains("wall_clock_ms"));
        assert!(output.contains("4250"));
        // failure_reason and exit_signal should render <none> on success.
        let none_occurrences = output.matches("<none>").count();
        assert!(
            none_occurrences >= 2,
            "expected at least two <none> placeholders (exit_signal + failure_reason), \
             got: {output}"
        );
    }

    #[test]
    fn test_log_compiler_build_finished_timeout_killed() {
        let output = with_captured_logs(|| {
            log_compiler_build_finished(
                UniversalUuid::new_v4(),
                "slow-pkg",
                "0.1.0",
                "feed",
                None,
                UniversalUuid::new_v4(),
                "timeout_killed",
                None,
                Some("SIGKILL"),
                600_000,
                Some("cargo build exceeded build_timeout"),
                "landlock",
            );
        });
        assert!(output.contains(events::COMPILER_BUILD_FINISHED));
        assert!(
            output.contains("outcome=\"timeout_killed\"")
                || output.contains("outcome=timeout_killed")
        );
        assert!(output.contains("SIGKILL"));
        assert!(output.contains("600000"));
        assert!(output.contains("exceeded build_timeout"));
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0581: tenant teardown audit events
    // -----------------------------------------------------------------------

    #[test]
    fn test_log_tenant_teardown_step_keys_revoked() {
        let output = with_captured_logs(|| {
            log_tenant_teardown_step(events::TENANT_TEARDOWN_KEYS_REVOKED, "acme", 7, 42);
        });
        assert!(output.contains(events::TENANT_TEARDOWN_KEYS_REVOKED));
        assert!(output.contains("acme"));
        assert!(output.contains("count=7"));
        assert!(output.contains("step_duration_ms=42"));
    }

    #[test]
    fn test_log_tenant_teardown_outcome_success() {
        let output = with_captured_logs(|| {
            log_tenant_teardown_outcome("acme", true, 500);
        });
        assert!(output.contains(events::TENANT_TEARDOWN_COMPLETED));
        assert!(output.contains("acme"));
        assert!(output.contains("total_duration_ms=500"));
    }

    #[test]
    fn test_log_tenant_teardown_outcome_failure() {
        let output = with_captured_logs(|| {
            log_tenant_teardown_outcome("acme", false, 200);
        });
        assert!(output.contains(events::TENANT_TEARDOWN_FAILED));
        assert!(output.contains("acme"));
    }

    #[test]
    fn test_log_compiler_build_finished_clean_failure() {
        let output = with_captured_logs(|| {
            log_compiler_build_finished(
                UniversalUuid::new_v4(),
                "broken-pkg",
                "0.0.1",
                "f00d",
                Some("c001"),
                UniversalUuid::new_v4(),
                "failed",
                Some(101),
                None,
                2500,
                Some("dependencies not available offline: unobtanium"),
                "none",
            );
        });
        assert!(output.contains(events::COMPILER_BUILD_FINISHED));
        assert!(output.contains("outcome=\"failed\"") || output.contains("outcome=failed"));
        assert!(output.contains("101"));
        assert!(output.contains("unobtanium"));
    }
}
