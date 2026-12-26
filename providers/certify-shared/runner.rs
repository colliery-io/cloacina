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

//! The steps that the certify harnesses of the providers share
//! (CLOACINA-T-1586). A harness includes this file with `#[path]`:
//!
//! ```ignore
//! #[path = "../../../certify-shared/runner.rs"]
//! mod runner;
//! ```
//!
//! The file is not a crate, and no provider publishes it. Each harness gets
//! its dependencies from its own `Cargo.toml`: `cloacina`, `serde_json`,
//! `tokio` and `tracing-subscriber`. A harness uses only some of the steps, so
//! the module allows dead code.

#![allow(dead_code)]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cloacina::database::UniversalUuid;
use cloacina::models::schedule::NewSchedule;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, ProviderRuntime, package_constructor_provider,
};
use cloacina::registry::loader::unpack_provider_archive;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, WorkflowExecutor, WorkflowStatus};
use serde_json::Value;

/// Writes `CERTIFY FAILED: <msg>` to stderr and stops the process with exit
/// code 1.
pub fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("CERTIFY FAILED: {msg}");
    std::process::exit(1);
}

/// Starts the tracing output (`RUST_LOG`, default `cloacina=warn`), runs
/// `certify` on a multi-thread runtime, then writes `CERTIFIED: <provider>`.
/// Set the environment variables of the harness before this call: no other
/// thread runs yet.
pub fn certify_main(provider: &str, certify: impl Future<Output = ()>) {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "cloacina=warn".into()))
        .init();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(certify);
    println!("CERTIFIED: {provider}");
}

/// Packages the provider `name` (the folder `providers/<name>`) with
/// `runtime`, as a release build, and unpacks it into `providers`.
pub fn stage_provider(work: &Path, providers: &Path, name: &str, runtime: ProviderRuntime) {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name);
    let archive = work.join(format!("{name}.cloacina"));
    let mut opts = ProviderPackageOptions::new(crate_dir);
    opts.output = Some(archive.clone());
    opts.release = true;
    opts.runtime = runtime;
    let form = match runtime {
        ProviderRuntime::Native => "as a native provider",
        ProviderRuntime::Wasm => "as a WASM provider",
    };
    println!("==> Packaging {name} {form} (release build)...");
    package_constructor_provider(&opts).unwrap_or_else(|e| fail(format!("package {name}: {e}")));
    unpack_provider_archive(&archive, providers, &[])
        .unwrap_or_else(|e| fail(format!("unpack {name}: {e}")));
}

/// Starts a runner on the database at `url`, with no cron scheduling and no
/// registry reconciler. With `triggers`, the runner polls its triggers every
/// 100 ms.
pub async fn start_runner(url: &str, triggers: bool) -> DefaultRunner {
    let mut config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(triggers)
        .enable_registry_reconciler(false);
    if triggers {
        config = config.trigger_base_poll_interval(Duration::from_millis(100));
    }
    let config = config
        .build()
        .unwrap_or_else(|e| fail(format!("runner config: {e}")));
    DefaultRunner::builder()
        .database_url(url)
        .with_config(config)
        .runtime_arc(Arc::new(cloacina::Runtime::new()))
        .build()
        .await
        .unwrap_or_else(|e| fail(format!("runner: {e}")))
}

/// Runs the workflow `name` with `ctx`. Gives the final context of a
/// completed run, and fails on any other result.
pub async fn run(runner: &DefaultRunner, name: &str, ctx: Context<Value>) -> Context<Value> {
    match runner.execute(name, ctx).await {
        Ok(r) if r.status == WorkflowStatus::Completed => r.final_context,
        Ok(r) => fail(format!("{name}: {:?} {:?}", r.status, r.error_message)),
        Err(e) => fail(format!("{name}: {e}")),
    }
}

/// Runs the workflow `name` with an empty context, and expects it to fail.
/// Gives the last error of the failed task and its number of attempts.
pub async fn run_fails(runner: &DefaultRunner, name: &str) -> (String, i32) {
    let result = match runner.execute(name, Context::new()).await {
        Ok(r) if r.status == WorkflowStatus::Completed => fail(format!("{name}: passed")),
        Ok(r) => r,
        Err(e) => fail(format!("{name}: {e}")),
    };
    let tasks = runner
        .dal()
        .task_execution()
        .get_all_tasks_for_workflow(UniversalUuid::from(result.execution_id))
        .await
        .unwrap_or_else(|e| fail(format!("{name}: task executions: {e}")));
    let failed = tasks
        .iter()
        .find(|t| t.last_error.is_some() || t.error_details.is_some())
        .unwrap_or_else(|| fail(format!("{name}: no task error in {tasks:?}")));
    let error = failed
        .last_error
        .clone()
        .or_else(|| failed.error_details.clone())
        .unwrap_or_default();
    (error, failed.attempt)
}

/// Waits until `done` gives true. Fails after 30 seconds.
pub async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        if Instant::now() > deadline {
            fail(format!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Schedules the trigger `trigger` to start `workflow`, with a poll interval
/// of 200 ms. An upsert keeps a stored cursor. Gives the id of the schedule
/// row.
pub async fn schedule_trigger(
    runner: &DefaultRunner,
    trigger: &str,
    workflow: &str,
) -> UniversalUuid {
    runner
        .dal()
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            trigger,
            workflow,
            Duration::from_millis(200),
        ))
        .await
        .unwrap_or_else(|e| fail(format!("schedule {trigger}: {e}")))
        .id
}

/// The trigger cursor stored on the schedule row `id`.
pub async fn stored_cursor(runner: &DefaultRunner, id: UniversalUuid) -> Option<Value> {
    let row = runner
        .dal()
        .schedule()
        .get_by_id(id)
        .await
        .unwrap_or_else(|e| fail(format!("schedule row: {e}")));
    row.trigger_cursor_value()
        .unwrap_or_else(|e| fail(format!("cursor: {e}")))
}
