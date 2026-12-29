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

//! The schema check of the compiler at start (CLOACINA-T-1087).
//!
//! The compiler runs no migration: only the server migrates. At start, the
//! compiler reads its schema and writes nothing:
//!
//! - When the schema has each migration of this binary, the compiler starts.
//! - When the schema does not have some migrations, the compiler waits. The
//!   server has not migrated it yet, or the server is older. The compiler
//!   logs both releases each 30 seconds, for up to 10 minutes. Then it exits
//!   with an error. So a compiler that starts or upgrades before the server
//!   changes no schema.
//! - When the schema is too new for this binary (more than one minor ahead),
//!   the compiler exits at once, with both releases.
//!
//! A schema that the compiler cannot read counts as behind, and the compiler
//! waits for it. Examples are no database yet, or no grant.
//!
//! Before that check, a compiler with a tenant schema looks if the schema
//! exists (CLOACINA-T-1626). PostgreSQL takes a `search_path` that names a
//! schema that does not exist, and each table name then resolves in
//! `public`. So without this look, the check above read `public` and passed,
//! and the compiler built the packages of `public`. A standing compiler
//! waits for its schema with no time limit, and logs the name each 30
//! seconds. A one-shot compiler exits.

use std::future::Future;
use std::time::{Duration, Instant};

use cloacina::Database;
use cloacina::database::schema_release::{
    CompilerSchema, RELEASE, SchemaStatus, compiler_check, schema_status,
};
use tracing::{info, warn};

/// How long and how often the compiler waits for its schema.
#[derive(Debug, Clone)]
pub struct WaitSettings {
    /// The longest wait for the migration of the server. Default 10 minutes.
    pub limit: Duration,
    /// How often the compiler reads the schema. Default 2 seconds.
    pub poll: Duration,
    /// How often the compiler logs the wait. Default 30 seconds.
    pub log_every: Duration,
}

impl Default for WaitSettings {
    fn default() -> Self {
        Self {
            limit: Duration::from_secs(600),
            poll: Duration::from_secs(2),
            log_every: Duration::from_secs(30),
        }
    }
}

/// What a compiler does when its tenant schema does not exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingSchema {
    /// Wait for the schema, with no time limit: a standing compiler. An
    /// operator can create the tenant after the compiler starts.
    Wait,
    /// Give an error at once: a one-shot compiler.
    Fail,
}

/// What a compiler with no tenant schema yet does and says. The text is in
/// the log and in `/v1/status`.
pub fn missing_schema_message(schema: &str) -> String {
    format!(
        "the schema '{schema}' of --tenant-schema does not exist. The compiler builds nothing \
         until the tenant exists: create the tenant (cloacinactl tenant create {schema}), or \
         start the compiler with the correct name"
    )
}

/// Wait until the tenant schema `schema` of `database` exists
/// (CLOACINA-T-1626). `on_missing` runs one time, when the first read finds
/// no schema: the status route takes its state from it.
///
/// `Err` comes at once with [`MissingSchema::Fail`] when the schema does not
/// exist. It also comes when the database gives no answer for the whole
/// `settings.limit`.
pub async fn wait_for_tenant_schema(
    database: &Database,
    schema: &str,
    missing: MissingSchema,
    settings: &WaitSettings,
    on_missing: impl FnOnce(),
) -> Result<(), String> {
    wait_until_exists(schema, missing, settings, on_missing, || async {
        database
            .tenant_schema_exists()
            .await
            .map(|present| present.unwrap_or(true))
    })
    .await
}

/// [`wait_for_tenant_schema`] with `exists` in place of the database. The
/// tests give it.
pub async fn wait_until_exists<F, Fut>(
    schema: &str,
    missing: MissingSchema,
    settings: &WaitSettings,
    on_missing: impl FnOnce(),
    mut exists: F,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<bool, String>>,
{
    let started = Instant::now();
    let mut on_missing = Some(on_missing);
    let mut unread_since: Option<Instant> = None;
    let mut log = LogEvery::new(settings.log_every);
    loop {
        match exists().await {
            Ok(true) => {
                if on_missing.is_none() {
                    log_schema_exists_now(schema, started.elapsed());
                }
                return Ok(());
            }
            Ok(false) => {
                unread_since = None;
                let message = missing_schema_message(schema);
                if missing == MissingSchema::Fail {
                    return Err(format!("the compiler does not start: {message}"));
                }
                if let Some(first) = on_missing.take() {
                    first();
                }
                if log.due() {
                    log_schema_missing(schema, started.elapsed(), &message);
                }
            }
            Err(e) => {
                let unread = unread_since.get_or_insert_with(Instant::now).elapsed();
                if unread >= settings.limit {
                    return Err(unread_error(schema, &e, unread));
                }
                if log.due() {
                    log_schema_unread(schema, settings.limit, &e);
                }
            }
        }
        tokio::time::sleep(settings.poll).await;
    }
}

/// For a compiler that runs, after a database call failed
/// (CLOACINA-T-1686). A tenant schema that no longer exists means that an
/// operator removed the tenant. Then `on_gone` runs, and the function waits
/// as [`wait_until_exists`] does, with one log line each
/// `settings.log_every`. It returns `true` when it waited. It returns
/// `false` at once when the schema exists or the database does not say: the
/// failure has a different cause.
pub async fn wait_while_gone<F, Fut>(
    schema: &str,
    settings: &WaitSettings,
    on_gone: impl FnOnce(),
    mut exists: F,
) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<bool, String>>,
{
    if exists().await != Ok(false) {
        return false;
    }
    on_gone();
    // The wait ends with an error only when the database gives no answer for
    // the whole limit. The caller then goes on, and its next database call
    // says what is wrong.
    if let Err(e) = wait_until_exists(schema, MissingSchema::Wait, settings, || {}, exists).await {
        warn!(tenant_schema = %schema, "the wait for the tenant schema ended: {e}");
    }
    true
}

fn log_schema_exists_now(schema: &str, waited: Duration) {
    info!(
        tenant_schema = %schema,
        waited_s = waited.as_secs(),
        "the tenant schema exists now; the compiler goes on"
    );
}

fn log_schema_missing(schema: &str, waited: Duration, message: &str) {
    warn!(
        tenant_schema = %schema,
        waited_s = waited.as_secs(),
        "waiting for the tenant schema: {message}"
    );
}

fn log_schema_unread(schema: &str, limit: Duration, cause: &str) {
    warn!(
        tenant_schema = %schema,
        limit_s = limit.as_secs(),
        "waiting for the database to say if the tenant schema exists: {cause}"
    );
}

/// The error of a database that did not say for `unread` if `schema` exists.
fn unread_error(schema: &str, cause: &str, unread: Duration) -> String {
    format!(
        "the compiler does not start: the database does not say if the schema '{schema}' \
         exists ({cause}). Waited {} s",
        unread.as_secs()
    )
}

/// Says when a log line is due: the first time, then one time each `every`.
struct LogEvery {
    every: Duration,
    last: Option<Instant>,
}

impl LogEvery {
    fn new(every: Duration) -> Self {
        Self { every, last: None }
    }

    /// True when a line is due. It then starts the next interval.
    fn due(&mut self) -> bool {
        let due = self.last.is_none_or(|at| at.elapsed() >= self.every);
        if due {
            self.last = Some(Instant::now());
        }
        due
    }
}

/// Wait until the schema of `database` has each migration of this binary.
/// `Err` names both releases. It comes when the schema is too new, or still
/// behind at the end of the wait.
pub async fn wait_for_schema(database: &Database, settings: &WaitSettings) -> Result<(), String> {
    wait_with(RELEASE, settings, || schema_status(database)).await
}

/// [`wait_for_schema`] for release `own`, with `read` in place of the
/// database. The tests give both.
pub async fn wait_with<F, Fut>(
    own: &str,
    settings: &WaitSettings,
    mut read: F,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<SchemaStatus, String>>,
{
    let started = Instant::now();
    let mut last_log: Option<Instant> = None;
    loop {
        let reason = match read().await {
            Ok(status) => match compiler_check(own, status.written_by.as_deref(), status.pending) {
                CompilerSchema::Ready => {
                    info!(
                        binary_release = %own,
                        schema_release = status.written_by.as_deref().unwrap_or("none"),
                        "schema check passed; the compiler runs no migration"
                    );
                    return Ok(());
                }
                CompilerSchema::TooNew(message) => {
                    return Err(format!("the compiler does not start: {message}"));
                }
                CompilerSchema::Behind { message, .. } => message,
            },
            Err(e) => format!(
                "the schema cannot be read ({e}); this compiler is {own}. The compiler runs no \
                 migration: start or upgrade the server, which migrates the schema"
            ),
        };
        let waited = started.elapsed();
        if waited >= settings.limit {
            return Err(format!(
                "the compiler does not start: {reason}. Waited {} s",
                waited.as_secs()
            ));
        }
        if last_log.is_none_or(|at| at.elapsed() >= settings.log_every) {
            warn!(
                waited_s = waited.as_secs(),
                limit_s = settings.limit.as_secs(),
                "waiting for the server to migrate the schema: {reason}"
            );
            last_log = Some(Instant::now());
        }
        tokio::time::sleep(settings.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn quick() -> WaitSettings {
        WaitSettings {
            limit: Duration::from_millis(300),
            poll: Duration::from_millis(10),
            log_every: Duration::from_millis(100),
        }
    }

    fn status(written_by: Option<&str>, pending: usize) -> Result<SchemaStatus, String> {
        Ok(SchemaStatus {
            written_by: written_by.map(str::to_string),
            pending,
        })
    }

    /// When the compiler starts first on an empty database, it waits. It
    /// starts when the server has migrated the schema.
    #[tokio::test]
    async fn the_compiler_waits_for_the_server_then_starts() {
        let reads = AtomicUsize::new(0);
        let result = wait_with("0.13.0", &quick(), || {
            let n = reads.fetch_add(1, Ordering::SeqCst);
            async move {
                match n {
                    0 => Err("relation does not exist".to_string()),
                    1 | 2 => status(None, 73),
                    _ => status(Some("0.13.0"), 0),
                }
            }
        })
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(reads.load(Ordering::SeqCst), 4);
    }

    /// A schema that stays behind stops the compiler at the end of the wait,
    /// with both releases.
    #[tokio::test]
    async fn a_schema_still_behind_at_the_limit_stops_the_compiler() {
        let started = Instant::now();
        let error = wait_with("0.14.0", &quick(), || async { status(Some("0.13.2"), 2) })
            .await
            .unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(
            error.contains("0.14.0") && error.contains("0.13.2"),
            "{error}"
        );
    }

    /// A schema too new stops the compiler at once, with both releases.
    #[tokio::test]
    async fn a_schema_too_new_stops_the_compiler_at_once() {
        let reads = AtomicUsize::new(0);
        let error = wait_with("0.13.0", &quick(), || {
            reads.fetch_add(1, Ordering::SeqCst);
            async { status(Some("0.15.0"), 0) }
        })
        .await
        .unwrap_err();
        assert_eq!(reads.load(Ordering::SeqCst), 1, "no wait");
        assert!(
            error.contains("0.15.0") && error.contains("0.13.0"),
            "{error}"
        );
    }

    /// CLOACINA-T-1626: a standing compiler waits for a tenant schema that
    /// does not exist, says so one time, and starts when the schema appears.
    #[tokio::test]
    async fn a_missing_tenant_schema_is_waited_for_and_then_the_compiler_starts() {
        let reads = AtomicUsize::new(0);
        let told = AtomicUsize::new(0);
        let result = wait_until_exists(
            "acme",
            MissingSchema::Wait,
            &quick(),
            || {
                told.fetch_add(1, Ordering::SeqCst);
            },
            || {
                let n = reads.fetch_add(1, Ordering::SeqCst);
                async move { Ok(n >= 3) }
            },
        )
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(reads.load(Ordering::SeqCst), 4);
        assert_eq!(told.load(Ordering::SeqCst), 1);
    }

    /// CLOACINA-T-1686: an operator removes the tenant of a compiler that
    /// runs. The compiler says so one time, waits, and goes on when the schema is back.
    #[tokio::test]
    async fn a_running_compiler_waits_while_its_tenant_schema_is_gone() {
        let reads = AtomicUsize::new(0);
        let told = AtomicUsize::new(0);
        let waited = wait_while_gone(
            "acme",
            &quick(),
            || {
                told.fetch_add(1, Ordering::SeqCst);
            },
            || {
                let n = reads.fetch_add(1, Ordering::SeqCst);
                async move { Ok(n >= 3) }
            },
        )
        .await;
        assert!(waited);
        assert_eq!(reads.load(Ordering::SeqCst), 4);
        assert_eq!(told.load(Ordering::SeqCst), 1);
    }

    /// A failed database call with the schema in place, or with a database
    /// that does not say, is not a removed tenant: no wait.
    #[tokio::test]
    async fn a_running_compiler_does_not_wait_when_its_schema_is_not_gone() {
        for answer in [Ok(true), Err("no connection".to_string())] {
            let reads = AtomicUsize::new(0);
            let waited = wait_while_gone(
                "acme",
                &quick(),
                || panic!("the schema is not gone"),
                || {
                    reads.fetch_add(1, Ordering::SeqCst);
                    let answer = answer.clone();
                    async move { answer }
                },
            )
            .await;
            assert!(!waited);
            assert_eq!(reads.load(Ordering::SeqCst), 1);
        }
    }

    /// The wait for a missing tenant schema has no time limit: the compiler
    /// still waits after `limit`.
    #[tokio::test]
    async fn the_wait_for_a_missing_tenant_schema_has_no_time_limit() {
        let settings = quick();
        let wait = wait_until_exists(
            "acme",
            MissingSchema::Wait,
            &settings,
            || {},
            || async { Ok(false) },
        );
        let still_waits = tokio::time::timeout(settings.limit * 3, wait).await;
        assert!(still_waits.is_err(), "the wait ended: {still_waits:?}");
    }

    /// A schema that exists needs one read, and `on_missing` does not run.
    #[tokio::test]
    async fn a_tenant_schema_that_exists_needs_one_read() {
        let reads = AtomicUsize::new(0);
        let result = wait_until_exists(
            "acme",
            MissingSchema::Wait,
            &quick(),
            || panic!("the schema exists"),
            || {
                reads.fetch_add(1, Ordering::SeqCst);
                async { Ok(true) }
            },
        )
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
    }

    /// A one-shot compiler does not wait: the error names the schema.
    #[tokio::test]
    async fn a_one_shot_compiler_stops_at_once_on_a_missing_tenant_schema() {
        let reads = AtomicUsize::new(0);
        let error = wait_until_exists(
            "acme",
            MissingSchema::Fail,
            &quick(),
            || panic!("a one-shot compiler has no status route"),
            || {
                reads.fetch_add(1, Ordering::SeqCst);
                async { Ok(false) }
            },
        )
        .await
        .unwrap_err();
        assert_eq!(reads.load(Ordering::SeqCst), 1, "no wait");
        assert!(
            error.contains("the schema 'acme' of --tenant-schema does not exist"),
            "{error}"
        );
    }

    /// A database that never answers stops the compiler at the limit.
    #[tokio::test]
    async fn a_database_with_no_answer_stops_the_compiler_at_the_limit() {
        let started = Instant::now();
        let error = wait_until_exists(
            "acme",
            MissingSchema::Wait,
            &quick(),
            || panic!("the database gave no answer"),
            || async { Err("connection refused".to_string()) },
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(
            error.contains("connection refused") && error.contains("'acme'"),
            "{error}"
        );
    }

    /// The compiler of the previous minor starts on a schema one minor ahead.
    #[tokio::test]
    async fn a_schema_one_minor_ahead_starts() {
        assert_eq!(
            wait_with("0.13.0", &quick(), || async { status(Some("0.14.1"), 0) }).await,
            Ok(())
        );
    }
}
