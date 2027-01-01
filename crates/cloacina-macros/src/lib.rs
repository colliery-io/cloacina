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

#![allow(unexpected_cfgs)]
//! # Cloacina Macros
//!
//! The procedural macros of Cloacina. They generate trait implementations
//! and registration code, and they check the declarations at compile time.
//! Use them through `cloacina` (`use cloacina::{task, workflow};`).
//!
//! | Macro | Applied to | Declares |
//! |---|---|---|
//! | `#[task]` | a function | a task |
//! | `#[workflow]` | a `pub mod` of `#[task]` functions | a workflow |
//! | `#[trigger]` | a function | a poll trigger or a cron trigger |
//! | `#[computation_graph]` | a `mod` of async node functions | a computation graph |
//! | `#[reactor]` | a unit struct | a reactor |
//! | `#[passthrough_accumulator]`, `#[stream_accumulator]`, `#[batch_accumulator]`, `#[polling_accumulator]`, `#[state_accumulator]` | a function | a graph source |
//! | `#[constructor]`, `constructor_provider!` | a struct; a crate | a WASM constructor and its provider |
//!
//! Each macro is a function below: its doc gives the attributes, the
//! defaults and the compile-time rules.
//!
//! An attribute that a macro does not know is a compile error, except on
//! `#[passthrough_accumulator]`, which has no attributes.
//!
//! ## Example
//!
//! ```rust,ignore
//! use cloacina::{task, workflow, Context, TaskError};
//!
//! #[workflow(name = "my_pipeline", description = "Process data")]
//! pub mod my_pipeline {
//!     use super::*;
//!
//!     #[task(id = "fetch", dependencies = [])]
//!     pub async fn fetch(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
//!
//!     #[task(id = "process", dependencies = ["fetch"])]
//!     pub async fn process(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
//! }
//! ```

pub(crate) mod computation_graph;
mod constructor_attr;
mod constructor_provider;
#[cfg(test)]
mod expansion_tests;
pub(crate) mod packaged_workflow;
mod reactor_attr;
mod registry;
pub(crate) mod tasks;
mod trigger_attr;
mod workflow_attr;

use proc_macro::TokenStream;

/// Puts generated items that have a `cfg` on the feature `packaged` in one
/// scope with no name.
///
/// rustc checks a `cfg` of a macro against the features of the crate that
/// uses the macro. An embedded crate has no feature `packaged`, so it got one
/// warning for each `cfg` (CLOACINA-T-1614). An `allow` on the item with the
/// `cfg` has no effect: it must be on an item around it.
fn build_mode_scope(items: proc_macro2::TokenStream) -> proc_macro2::TokenStream {
    quote::quote! {
        #[allow(unexpected_cfgs)]
        const _: () = {
            #items
        };
    }
}

/// Declare a task.
///
/// Put `#[task]` on a function. The attributes set the retry policy, the
/// dependencies, the trigger rules, the placement on a fleet and the
/// callbacks. All attributes are optional: a bare `#[task]` is valid.
///
/// ```rust,ignore
/// #[task(
///     id = "my_task",
///     dependencies = ["dep_a", "dep_b"],
///     retry_attempts = 3,
///     retry_backoff = "exponential",
///     retry_delay_ms = 1000,
///     retry_max_delay_ms = 60000,
///     retry_condition = "all",
///     retry_jitter = true,
///     timeout_seconds = 600,
///     pool = "large",
///     cpu = "4",
///     memory = "32Gi",
///     inline = false,
///     trigger_rules = always,
///     on_success = my_success_handler,
///     on_failure = my_failure_handler,
/// )]
/// pub async fn my_task(context: &mut Context<Value>) -> Result<(), TaskError> {
///     Ok(())
/// }
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `id` | string literal | the function name | The task ID in its workflow. Dependencies refer to this ID. |
/// | `dependencies` | array of string literals | `[]` | The IDs of the tasks that must complete before this task runs. |
/// | `retry_attempts` | integer | `3` | The maximum number of attempts. |
/// | `retry_backoff` | string literal | `"exponential"` | The backoff between retries: `"fixed"`, `"linear"` or `"exponential"`. See Backoff below. |
/// | `retry_delay_ms` | integer | `1000` | The first delay between retries, in milliseconds. |
/// | `retry_max_delay_ms` | integer | `60000` | The maximum delay between retries, in milliseconds. |
/// | `retry_condition` | string literal | `"all"` | The errors that cause a retry: `"never"`, `"all"` or `"transient"`. See Retry conditions below. |
/// | `retry_patterns` | array of string literals | none | Retry only when the error message contains one of these strings. Not with `retry_condition`. See Retry conditions below. |
/// | `retry_jitter` | boolean | `true` | If `true`, each retry delay changes by a random factor from 0.75 to 1.25. |
/// | `timeout_seconds` | integer above 0 | none | The time limit of the task, in seconds. It replaces the limit of the executor for this task: `task_timeout` in process, the server default (`--fleet-task-timeout-s`) on a fleet, where the server maximum caps it. An attempt that runs past the limit fails as a timeout. `0` is a compile error. |
/// | `pool` | string literal | `"default"` | The agent pool of the task on a fleet. A task runs only on an agent of its pool. The name: lowercase letters, digits and `-`, a letter or digit at each end, 40 characters at most. |
/// | `cpu` | string literal | none | The CPU request, a Kubernetes quantity above zero: `"500m"`, `"4"`. The fleet puts the task on an agent with this much CPU free. |
/// | `memory` | string literal | none | The memory request, a Kubernetes quantity above zero: `"512Mi"`, `"32Gi"`. The fleet puts the task on an agent with this much memory free. It is also the memory limit of the task: the agent stops the task if it uses more. |
/// | `inline` | boolean | `false` | On a fleet, the agent runs the task in the agent process, not in a worker process. See Inline tasks below. |
/// | `priority` | integer, 0 to 10 | the priority of the workflow | The priority of the task. 0 is the highest and 10 the lowest. It orders the task among the waiting tasks with the same workflow priority. |
/// | `trigger_rules` | expression | `always` | The rule that decides if the task runs. See Trigger rules below. |
/// | `on_success` | path | none | An async callback that runs after the task succeeds: `async fn(&str, &Context<Value>) -> Result<(), E>`. |
/// | `on_failure` | path | none | An async callback that runs after the task fails: `async fn(&str, &TaskError, &Context<Value>) -> Result<(), E>`. |
/// | `invokes` | `computation_graph("name")` | none | Runs a trigger-less computation graph, by its name, as part of this task. |
/// | `post_invocation` | path | none | An async callback that runs after the invoked graph completes, with the merged context: `async fn(&mut Context<Value>) -> Result<(), E>`. |
///
/// The retry defaults are those of `RetryPolicy::default()`: the macro sets
/// only the attributes that the task gives.
///
/// # Compile-time rules
///
/// - `timeout_seconds = 0` is a compile error.
/// - A `pool` name that breaks the name rule is a compile error.
/// - A `cpu` or `memory` value must be a Kubernetes quantity above zero.
///   Other values are a compile error, for example `"32GB"`, `"0"`, or
///   `cpu = 4` with no quotes. A quantity is a number with no suffix (`"4"`,
///   `"0.5"`). It can also have a decimal suffix (`n`, `u`, `m`, `k`, `M`,
///   `G`, `T`, `P`, `E`). Or it can have a binary suffix (`Ki`, `Mi`, `Gi`,
///   `Ti`, `Pi`, `Ei`).
/// - A `priority` outside 0 to 10 is a compile error.
/// - `invokes` takes only `computation_graph("name")`, with one string
///   literal. `invokes` or `post_invocation` given two times is a compile
///   error.
/// - `post_invocation` without `invokes` is a compile error.
/// - An unknown trigger rule, or a `context_value` without three arguments,
///   is a compile error.
/// - A function with no context parameter is a compile error.
/// - A `retry_backoff` string other than `"fixed"`, `"linear"` or
///   `"exponential"` is a compile error that lists the three values.
/// - A `retry_condition` string other than `"never"`, `"all"` or
///   `"transient"` is a compile error that lists the values and names
///   `retry_patterns`.
/// - An empty `retry_patterns`, a `retry_patterns` that is not a list, and
///   `retry_condition` with `retry_patterns` on one task are compile errors.
///
/// A task ID is unique in its workflow: `#[workflow]` checks the IDs of its
/// module. Two workflows of one crate may each have a task with the same ID.
///
/// # Backoff
///
/// | Value | Delay |
/// |---|---|
/// | `"fixed"` | `retry_delay_ms` before each retry. |
/// | `"linear"` | `retry_delay_ms` times the attempt number (1x, 2x, 3x, ...). |
/// | `"exponential"` | Doubles at each attempt (base 2, multiplier 1.0). |
///
/// `retry_max_delay_ms` caps the delay of each strategy.
///
/// # Retry conditions
///
/// | Value | The task retries |
/// |---|---|
/// | `"never"` | never. |
/// | `"all"` | on all errors. |
/// | `"transient"` | only on transient errors. |
///
/// `retry_patterns = ["rate limit", "5xx"]` gives a list of error patterns:
/// the task retries only when the error message contains one of them. The
/// match is not case-sensitive, and a pattern can contain a comma.
///
/// # Trigger rules
///
/// The macro reads the rule at compile time.
///
/// | Expression | The task runs |
/// |---|---|
/// | `always` | when its dependencies are complete. |
/// | `task_success("task_id")` | only if the named task succeeded. |
/// | `task_failed("task_id")` | only if the named task failed. |
/// | `task_skipped("task_id")` | only if the named task was skipped. |
/// | `context_value("key", operator, value)` | if the comparison of a context value is true. |
/// | `all(cond1, cond2, ...)` | when all conditions are true. |
/// | `any(cond1, cond2, ...)` | when one or more conditions are true. |
/// | `none(cond1, cond2, ...)` | when no condition is true. |
///
/// The `context_value` operators: `equals`, `not_equals`, `greater_than`,
/// `less_than`, `contains`, `not_contains`, `exists`, `not_exists`.
///
/// ```rust,ignore
/// #[task(
///     dependencies = ["process"],
///     trigger_rules = any(
///         task_failed("process"),
///         context_value("force_cleanup", equals, true)
///     )
/// )]
/// pub async fn cleanup(context: &mut Context<Value>) -> Result<(), TaskError> {
///     Ok(())
/// }
/// ```
///
/// # Pool and requests
///
/// `pool`, `cpu` and `memory` say where a task runs on a fleet of agents
/// and how much room it needs.
///
/// - The server counts the requests of the running tasks on each agent. It
///   sends a task to an agent where the request still fits.
/// - The fleet counts CPU in millicores and memory in bytes, and rounds
///   both up.
/// - A memory request is also the limit of the task. A task that asks for
///   `2Gi` and uses more fails with `task exceeded its memory limit of 2Gi`.
///   The other tasks on the agent continue.
/// - A CPU request is not a limit.
/// - A task with no request counts as the share of one slot of its agent.
///   The share is the capacity that the agent offers to tasks, divided by
///   its maximum concurrency. That share is also the memory limit of the task.
/// - At publish, the server refuses a package with a task that names a pool
///   that the tenant does not have. It also refuses a task that asks for more
///   than one agent of its pool can hold. The error names the task.
/// - The in-process executor does not read these attributes.
///
/// # Inline tasks
///
/// On a fleet, a task runs in a worker process. `inline = true` runs it in
/// the agent process.
///
/// - An inline task does not start a process or load the package for each
///   run. The agent loads a package one time and keeps it.
/// - An inline task has no memory limit. At the time limit, the agent stops
///   its wait for the task; a blocking body continues to run.
/// - If an inline task crashes, the agent stops, with all its tasks.
/// - The `pool`, `cpu` and `memory` of an inline task still count for
///   placement.
/// - The in-process executor does not read the attribute.
///
/// # Function signature
///
/// - The first parameter is the context, of type `&mut Context<Value>`. It
///   can have any name.
/// - It returns `Result<(), E>`. `Result<()>` with one type argument reads
///   as `Result<(), TaskError>`.
/// - It is `async` or synchronous.
/// - It can have a second parameter named `handle` or `task_handle`, of type
///   `&mut TaskHandle`. The generated task then returns `true` from
///   `requires_handle()`, and the executor gives it a `TaskHandle` at run
///   time. The handle can release the concurrency slot of the task while it
///   waits (`defer_until`).
///
/// # What `execute` does
///
/// 1. It runs the task function.
/// 2. If the function fails, it turns the error into
///    `TaskError::ExecutionFailed`. The message is the `Debug` text of the
///    error. Then it calls `on_failure` and returns the error.
/// 3. With `invokes`, it runs the graph with a copy of the context. It
///    writes the output of each terminal node into the context under the
///    name of that node. A terminal node that did not run writes no key, for
///    example a node on a branch that the graph did not take. A graph
///    registration that `#[computation_graph]` did not make can give outputs
///    with no names. The task then matches them to the terminal names by
///    position.
/// 4. With `post_invocation`, it calls the callback.
/// 5. It calls `on_success`.
///
/// The task calls `on_failure` and fails in these cases: the runtime has no
/// trigger-less graph with that name, or the graph or `post_invocation`
/// fails. A terminal output that is not a JSON value fails the task the same
/// way; the error names the terminal node. If a callback returns an error,
/// the task writes it to standard error. The result of the task does not
/// change.
///
/// # Generated code
///
/// - The original function, unchanged, so that a test can call it.
/// - A `{PascalCase}Task` struct that implements `cloacina_workflow::Task`,
///   with `new()`, `with_dependencies()`, `create_retry_policy(&self)`,
///   `trigger_rules(&self)`, and the static `dependency_task_ids()` and
///   `code_fingerprint()`.
/// - A `{fn_name}_task()` function that returns a new struct.
///
/// # Code fingerprint
///
/// `code_fingerprint()` is a 16-character hexadecimal hash that the macro
/// makes at compile time. It is the first 8 bytes of SHA-256 of a defined
/// input, so a new Rust release gives the same value. The input is text: the
/// line `cloacina-task-fingerprint-v1`, then each part. A part is
/// `<tag> <byte length>`, a new line, the token text of the part and a new
/// line. The tags are `param`, `return`, `body` and `async`.
///
/// The hash covers each typed parameter (name and type), the return type,
/// the token stream of the body, and the `async` mark. It does not cover the
/// function name, the attributes, the doc comments, or the comments and
/// whitespace of the body. Thus it changes when the body or the signature
/// changes. It does not change when only an attribute, the name or a comment
/// changes. Through the `Task` trait, `code_fingerprint()` returns
/// `Option<String>`.
///
/// # Documentation of a task
///
/// The doc comment of a task is its documentation. A `what:` or `why:`
/// marker at the start of a line sends the text that follows to the `what`
/// or `why` field of the task. The markers are not case-sensitive. With no
/// marker, the full comment is `what`. The compiler reads these fields when
/// it builds a package and shows them as `doc_what` and `doc_why` on
/// `WorkflowTaskNode`. A task with no doc comment adds nothing.
#[proc_macro_attribute]
pub fn task(args: TokenStream, input: TokenStream) -> TokenStream {
    tasks::task(args, input)
}

/// Declare a workflow.
///
/// Put `#[workflow]` on a `pub mod` that contains `#[task]` functions or
/// `constructor!(...)` nodes. The macro finds the tasks, checks the
/// dependencies and generates the registration code.
///
/// ```rust,ignore
/// #[workflow(name = "etl_pipeline", description = "Extract, transform, and load data")]
/// pub mod etl_pipeline {
///     use super::*;
///
///     #[task]
///     pub async fn extract(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
///
///     #[task(dependencies = ["extract"])]
///     pub async fn transform(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
/// }
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error. The error
/// lists the valid attributes.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `name` | string literal | required | The workflow name. Registration and execution use it. |
/// | `description` | string literal | none | A description of the workflow. |
/// | `tenant` | string literal | `"public"` | The tenant of the workflow. |
/// | `author` | string literal | none | The author of the workflow. |
/// | `triggers` | array of string literals and `reactor(..)` entries | none | A string names a trigger that this workflow subscribes to; at load, the reconciler binds it to this workflow. `reactor("name", when = "<CEL>")` subscribes the workflow to a reactor. See Reactor subscriptions below. |
/// | `priority` | integer, 0 to 10 | `5` | The priority of the workflow. 0 is the highest and 10 the lowest. The server dispatches the waiting tasks of a workflow with a higher priority first. Each task gets this priority unless it sets its own. |
/// | `params` | `params(name: Type [= default], ...)` | none | The typed inputs of an execution. See Declared params below. |
/// | `secrets` | `secrets(name1, name2, ...)` | none | The required encrypted inputs. Bind each one at execute time with `{"$secret": "secret-name"}`. |
///
/// # Declared params
///
/// Each param becomes an `InputSlot` with a JSON Schema type, from
/// `schemars`. The workflow shows the slots in `declared_params`, and the
/// web UI shows them as a form in the Run-workflow dialog.
///
/// - `name: Type` is a required param.
/// - `name: Type = expr` is optional, with that default.
///
/// At run time, the declared params do nothing: the execute API checks
/// them. Thus a workflow that a trigger or a cron schedule fires usually
/// gives a default to each param.
///
/// ```rust,ignore
/// #[workflow(
///     name = "etl_pipeline",
///     params(
///         source_id: String,        // required
///         batch_size: u32 = 500,    // optional, default 500
///     ),
///     secrets(warehouse),
/// )]
/// mod etl_pipeline { /* ... */ }
/// ```
///
/// # Reactor subscriptions
///
/// `reactor("name")` or `reactor("name", when = "<CEL>")` in `triggers`
/// subscribes the workflow to a reactor. Each firing of the reactor starts
/// the workflow when the CEL condition `when` holds; it can use `payload`,
/// `reactor` and `tenant`.
///
/// - The macro checks the form only: an empty name, an empty `when`, an
///   unknown argument or a reactor listed two times is a compile error.
/// - The package carries the list in its metadata. When the package loads,
///   the registry reconciler checks each condition and writes one
///   subscription row for each reactor, in the tenant of the package. A
///   condition that is not valid fails the load. When you remove the
///   package, the reconciler deletes the rows.
/// - In embedded use the list has no effect: call
///   `subscribe_workflow_to_reactor`.
///
/// # Compile-time rules
///
/// - The workflow must have a `name`.
/// - The module must contain one or more `#[task]` functions or
///   `constructor!(...)` nodes.
/// - A `priority` outside 0 to 10 is a compile error.
/// - A param name or a secret name given two times is a compile error. A
///   name that is both a param and a secret is a compile error.
/// - Two `#[task]` functions of the module with the same ID are a compile
///   error. The ID is the `id` attribute, or else the function name. The
///   error names both functions.
/// - A dependency on an ID that is not in the workflow is a compile error.
///   The error suggests similar task names.
/// - A dependency cycle (A depends on B and B depends on A) is a compile
///   error.
/// - A `constructor!(id = ...)` node with the ID of another node is a
///   compile error.
///
/// The macro skips the dependency and cycle checks in one package only: the
/// package `cloacina` itself, an exact match on `CARGO_PKG_NAME`. Every other
/// crate gets both checks, whatever its name.
///
/// The workflow fingerprint is a 16-character hash of the module. It uses the
/// SHA-256 encoding of the task fingerprint. The input is the line
/// `cloacina-workflow-fingerprint-v1`, then the part `name` (the workflow
/// name), then one part `item` for each item of the module.
///
/// # Build modes
///
/// | Mode | Feature | Generated code |
/// |---|---|---|
/// | Embedded | none (the default) | `inventory::submit!` entries for the workflow and each task. At startup, `cloacina::Runtime::seed_from_inventory()` reads them and fills the runtime registry. |
/// | Packaged | `packaged`, in the package crate. The compiler adds it to the `Cargo.toml` of the package. | The code of a `.cloacina` package. Put the `cloacina_workflow_plugin::package!()` shell at the root of the library crate. At run time, the reconciler loads the workflow. |
#[proc_macro_attribute]
pub fn workflow(args: TokenStream, input: TokenStream) -> TokenStream {
    workflow_attr::workflow_attr(args, input)
}

/// Declare a trigger that fires a workflow.
///
/// A trigger is a poll trigger or a cron trigger. A provider member can also
/// run a poll trigger: see Provider member below.
///
/// A poll trigger is an async function. Its body is the poll code. The
/// trigger calls it at each `poll_interval`, and it returns
/// `TriggerResult::Fire(context)` or `TriggerResult::Skip`.
///
/// ```rust,ignore
/// #[trigger(on = "inbox_processor", poll_interval = "5s")]
/// pub async fn check_inbox() -> Result<TriggerResult, TriggerError> {
///     if has_new_messages().await? {
///         let mut context = Context::new();
///         context.insert("source", serde_json::json!("inbox")).ok();
///         Ok(TriggerResult::Fire(Some(context)))
///     } else {
///         Ok(TriggerResult::Skip)
///     }
/// }
/// ```
///
/// In the daemon and in embedded use, the poll runs in the process that
/// loaded the package. On a server, the poll runs in a worker process on an
/// agent of the tenant of the package. The agent answers fire or skip.
///
/// A cron trigger takes its schedule from `cron`. The macro uses the
/// function name and ignores the body.
///
/// ```rust,ignore
/// #[trigger(on = "daily_report", cron = "0 2 * * *", timezone = "America/New_York")]
/// pub async fn nightly_report() {}
///
/// // Each missed hour, oldest first, four at a time:
/// #[trigger(on = "build_hourly_table", cron = "0 * * * *", catchup = "run_all", max_active_runs = 4)]
/// fn hourly_table() {}
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error. The error
/// lists the valid keys.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `on` | string literal | required | The name of the workflow that the trigger fires. |
/// | `poll_interval` | string literal | one of `poll_interval` and `cron` is required | The poll interval: `100ms`, `5s`, `2m`, `1h`. |
/// | `cron` | string literal | one of `poll_interval` and `cron` is required | The cron expression: 5 to 7 fields (minute hour day month weekday, then an optional year and seconds). |
/// | `timezone` | string literal | `"UTC"` | The IANA timezone of the cron expression, for example `"America/New_York"`. Cron triggers only. A packaged cron trigger registers its schedule in this timezone. |
/// | `catchup` | string literal | not declared | The catch-up policy of the cron schedule: `"skip"` or `"run_all"`. If not declared, a new schedule gets `skip`, and an existing schedule keeps its policy. |
/// | `max_active_runs` | integer literal | not declared | The maximum number of active runs of the cron schedule, from 1 to 2147483647. At the limit, the scheduler starts no new run, and the schedule stays due. If not declared, a `run_all` schedule runs one fire time at a time, and a `skip` schedule has no limit. |
/// | `allow_concurrent` | boolean | `false` | If `true`, two or more firings can run at the same time. |
/// | `name` | string literal | the function name | The trigger name. Registration and schedule records use it. |
/// | `poll_timeout` | string literal | `"60s"` with a provider member, else the limit of the host | The time limit of one poll. At the limit, the poll fails. Not with `cron`. |
/// | `from` | string literal | none | The provider of the member that runs the trigger, `"name[@version]"`. |
/// | `constructor` | string literal | none | The name of the trigger member in the provider. |
/// | `config` | `{ key = value, ... }` | none | The config of the member, bound by name at load. |
/// | `grants` | `{ http = [...], tcp = [...], fs = [...], env = [...], secrets = [...] }` | none | The tenant capability grants of the member. |
/// | `runtime` | `"wasm"` or `"native"` | none | The trust-tier pin of the member. The load fails if the provider runs on another tier. |
///
/// # Compile-time rules
///
/// - The trigger must have `on`.
/// - The trigger must have exactly one of `poll_interval` and `cron`. Both,
///   or neither, is a compile error.
/// - A cron expression has 5 to 7 fields. Each field holds only `0-9`, `,`,
///   `-`, `*` and `/`.
/// - A poll interval is a whole number with the suffix `ms`, `s`, `m` or
///   `h`.
/// - `catchup` other than `"skip"` or `"run_all"` is a compile error.
/// - `max_active_runs = 0` is a compile error.
/// - `catchup` or `max_active_runs` with `poll_interval` is a compile error.
/// - `from` without `constructor`, or `constructor` without `from`, is a
///   compile error. An empty `from` or `constructor` is a compile error.
/// - `config`, `grants` or `runtime` without `from` and `constructor` is a
///   compile error.
/// - `poll_timeout` with `cron`, or a `poll_timeout` of 0, is a compile
///   error.
/// - A provider member with `cron` is a compile error: use `poll_interval`.
/// - A poll trigger function has no parameter or one parameter (the cursor).
///   Two parameters, or `self`, is a compile error.
///
/// # Cursor
///
/// A poll trigger function can take one parameter, the cursor:
/// `cursor: Option<serde_json::Value>`. It is the cursor that the last poll
/// returned, or `None`. With the parameter, the function returns
/// `Result<(TriggerResult, Option<serde_json::Value>), TriggerError>`: the
/// result and the cursor for the next poll (`None`: no cursor). The
/// scheduler saves the cursor with a fire or a skip. A function without the
/// parameter returns `Result<TriggerResult, TriggerError>` and keeps its
/// cursor.
///
/// # Provider member
///
/// With `from` and `constructor`, a trigger member of a provider runs the
/// poll. Put the attribute on a unit struct with no generics, not on a
/// function. In an embedded build, the runtime loads the member at the first
/// use. In a packaged build, the host loads and polls the member.
///
/// # Reactors
///
/// `#[trigger]` does not bind a workflow to a reactor. A packaged workflow
/// declares its reactor subscriptions in `#[workflow(triggers = [reactor(..)])]`.
/// In embedded use, call
/// `runner.subscribe_workflow_to_reactor(reactor, workflow, tenant, predicate)`.
#[proc_macro_attribute]
pub fn trigger(args: TokenStream, input: TokenStream) -> TokenStream {
    trigger_attr::trigger_attr(args, input)
}

/// Declare a computation graph.
///
/// Put `#[computation_graph]` on a module of async node functions. The
/// attribute declares the topology. The macro checks the graph and compiles
/// it into one async function, `{module_name}_compiled`, that runs the nodes
/// in topological order.
///
/// ```rust,ignore
/// #[computation_graph(
///     trigger = reactor("risk_signals"),
///     graph = {
///         decision(alpha, beta) => {
///             Signal -> output_handler,
///             NoAction -> audit_logger,
///         },
///     }
/// )]
/// pub mod my_strategy {
///     pub async fn decision(alpha: Option<&AlphaData>, beta: Option<&BetaData>) -> DecisionOutcome { todo!() }
///     pub async fn output_handler(signal: &Signal) -> OutputConfirmation { todo!() }
///     pub async fn audit_logger(reason: &NoActionReason) -> AuditRecord { todo!() }
/// }
/// ```
///
/// # Attributes
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `trigger` | `reactor("name")` | none: the graph is trigger-less | The reactor that fires the graph, by the `name` of its `#[reactor]`. The reactor can be in this crate or in a dependency that the runtime registry loads. The reconciler checks the binding at load time, not the macro. |
/// | `graph` | `{ edges }` | required | The topology. See Topology below. |
///
/// # Topology
///
/// | Edge | Meaning |
/// |---|---|
/// | `node(a, b) -> next` | `node` reads the cache inputs `a` and `b` and sends its output to `next`. |
/// | `node -> next` | `node` sends its output to `next`. |
/// | `node(a) => { Variant -> target, ... }` | `node` returns an enum. Each variant goes to its own target. |
///
/// A node can send to many nodes (fan-out), and many nodes can send to one
/// node (fan-in). The macro finds the terminal nodes from the graph: they
/// need no line of their own.
///
/// # Compile-time rules
///
/// - The graph must have `graph`. `trigger` and `graph` are the only fields.
///   A field given two times is a compile error.
/// - `trigger` takes only `reactor("name")`, with one string literal.
/// - The old `react = ...` form is a compile error. Declare a `#[reactor]`
///   and refer to it with `trigger = reactor("name")`.
/// - Each node in the topology must be a function of the module.
/// - Each function of the module must be a node of the topology.
/// - A routing edge needs one or more variants.
/// - A node needs `->` or `=>` after it.
/// - A cycle is a compile error.
/// - A trigger-less graph cannot have cache inputs.
/// - The module must have its content inline (`mod name { ... }`).
///
/// # Trigger-less graphs
///
/// A graph with no `trigger` is trigger-less. A workflow task runs it with
/// `#[task(invokes = computation_graph("name"))]`. The compiled function
/// takes `&Context<Value>`, not an `InputCache`, and an entry node gets the
/// context as its first argument. Each terminal value must implement
/// `Serialize`.
///
/// # Blocking nodes
///
/// `#[node(blocking)]` on a node function runs it with
/// `tokio::task::spawn_blocking`. Use it for CPU-heavy work. If a blocking
/// node panics, the graph returns `GraphError::NodeExecution`.
#[proc_macro_attribute]
pub fn computation_graph(args: TokenStream, input: TokenStream) -> TokenStream {
    computation_graph::computation_graph_attr(args, input)
}

/// Declare a reactor.
///
/// Put `#[reactor]` on a unit struct. A reactor reads its accumulator
/// sources and fires its graphs when its criteria are met. A graph binds to
/// it by name, with `#[computation_graph(trigger = reactor("name"), ...)]`.
/// The name is a string literal; the parser refuses a type path.
///
/// ```rust,ignore
/// #[reactor(
///     name = "risk_signals",
///     accumulators = [alpha, beta],
///     criteria = when_any(alpha, beta),
/// )]
/// pub struct RiskSignals;
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `name` | string literal | required | The reactor name. The runtime registers the reactor under it, and a graph refers to it. |
/// | `accumulators` | `[a, b, ...]` | required | The accumulator sources that the reactor reads. |
/// | `criteria` | `when_any(...)` or `when_all(...)` | required | The firing rule. The list is optional: `when_any` alone means all the accumulators. |
/// | `from` | string literal | none | The provider of a WASM reactor constructor, `"name[@version]"`. |
/// | `constructor` | string literal | none | The name of the reactor constructor in the provider. The `evaluate` of the constructor then replaces `criteria` as the firing rule. |
/// | `config` | `{ key = value, ... }` | none | The config of the reactor constructor, bound by name at load. |
/// | `grants` | `{ http = [...], tcp = [...], fs = [...], env = [...], secrets = [...] }` | none | The tenant capability grants of the reactor constructor. |
/// | `runtime` | `"wasm"` or `"native"` | none | The trust-tier pin of the reactor constructor. The load fails if the provider runs on another tier. |
///
/// # Criteria
///
/// | Mode | The reactor fires when |
/// |---|---|
/// | `when_any` | one or more of the listed sources have new data. |
/// | `when_all` | all the listed sources have new data. |
///
/// The mode reads only the accumulators in its list. With
/// `accumulators = [alpha, beta]` and `criteria = when_all(alpha)`, new data
/// on `beta` alone updates the cache and does not fire. The graph gets the
/// last value of each accumulator.
///
/// A reactor constructor works in an embedded build and in a packaged build
/// (`feature = "packaged"`). In an embedded build, the scheduler loads the
/// constructor. In a packaged build, the package carries the reference to
/// the constructor. The host then loads it from the providers of the package.
///
/// # Compile-time rules
///
/// - The reactor must have `name`, `accumulators` and `criteria`. A field
///   given two times is a compile error.
/// - `name`, `from` and `constructor` cannot be empty.
/// - The `accumulators` list cannot be empty. A name given two times is a
///   compile error.
/// - Each name in `criteria` must be in `accumulators`.
/// - Set both `from` and `constructor`, or neither.
/// - `config`, `grants` and `runtime` are valid only with `constructor`.
/// - A grant kind other than `http`, `tcp`, `fs`, `env` and `secrets` is a
///   compile error. A `runtime` other than `"wasm"` and `"native"` is a
///   compile error.
/// - The struct must be a unit struct with no generic parameters.
///
/// # Generated code
///
/// The macro keeps the struct. It adds an `impl Reactor` with the constants
/// `NAME`, `ACCUMULATORS` and `REACTION_MODE`. It also submits a
/// `ReactorEntry` to `inventory`, so that the runtime registry finds the
/// reactor at startup.
#[proc_macro_attribute]
pub fn reactor(args: TokenStream, input: TokenStream) -> TokenStream {
    reactor_attr::reactor_attr(args, input)
}

/// Declare a constructor: one member of a provider (CLOACINA-T-0826 / CLOACINA-T-0837).
///
/// A provider is a suite of constructors. The macro generates three things
/// for each member:
///
/// - The config struct of the member.
/// - Its object-safe `<Kind>Object` implementation, the body with a JSON wire.
/// - The associated metadata functions `__constructor_name`,
///   `__constructor_manifest` and `__constructor_make`.
///
/// The crate-level [`macro@constructor_provider`] shell collects the members.
/// The macro does not emit the fidius `#[plugin_interface]` or
/// `#[plugin_impl]` glue; the shell does. Thus many constructors can be in
/// one crate, behind one component (CLOACINA-A-0011).
///
/// Put `#[constructor]` on a struct. Mark each field `#[config]` or
/// `#[param]`. The load binds a `#[config]` field one time for each instance.
/// A `#[param(required)]` or `#[param(optional)]` field is a declared input
/// from the task context, for the `task` kind only. The author writes
/// only the body method, for example `execute` for `kind = task`.
///
/// ```rust,ignore
/// #[constructor(kind = task, name = "prefix", version = "0.1.0")]
/// struct Prefix {
///     #[config] prefix: String,
///     #[param(required)] name: String,
/// }
/// impl Prefix {
///     fn execute(&self) -> Result<(), ConstructorError> {
///         self.set("result", format!("{}{}", self.prefix, self.name));
///         Ok(())
///     }
/// }
///
/// // One provider = a suite of members behind one component:
/// constructor_provider!(name = "cloacina-provider-text", version = "0.1.0", task = [Prefix]);
/// ```
///
/// The macro generates all four kinds: `task` (CLOACINA-T-0826), `trigger` (CLOACINA-T-0829),
/// and `accumulator` and `reactor` (CLOACINA-T-0828). The body of a `trigger` returns a
/// fire decision (`Result<bool, ConstructorError>`). It uses `set`/`get` to
/// make the context of the fire.
#[proc_macro_attribute]
pub fn constructor(args: TokenStream, input: TokenStream) -> TokenStream {
    constructor_attr::constructor_attr(args, input)
}

/// Declare a constructor provider: a suite of `#[constructor]` members in
/// one WASM component (CLOACINA-A-0011 / CLOACINA-T-0837).
///
/// The macro takes the listed members, by struct name and grouped by kind.
/// For each kind, it emits the fidius `#[plugin_interface]` and
/// `#[plugin_impl]` shell. The `configure` of the shell selects the member by
/// name. The consumer gives the name with `constructor = "<name>"`, and the
/// `configure` payload carries it. The macro also emits the crate-level
/// `pub fn __provider_manifest() -> ProviderManifest`, which lists each
/// member. A provider with one constructor is a suite of one.
///
/// ```rust,ignore
/// #[constructor(kind = task, name = "read_file", version = "0.1.0")]
/// struct ReadFile { #[config] path: String }
/// // ... impl ReadFile { fn execute(&self) -> Result<(), ConstructorError> { ... } }
///
/// #[constructor(kind = task, name = "write_file", version = "0.1.0")]
/// struct WriteFile { #[config] path: String, #[param(required)] contents: String }
/// // ... impl WriteFile { fn execute(&self) -> Result<(), ConstructorError> { ... } }
///
/// constructor_provider!(
///     name = "cloacina-provider-fs",
///     version = "0.1.0",
///     task = [ReadFile, WriteFile],
/// );
/// ```
#[proc_macro]
pub fn constructor_provider(input: TokenStream) -> TokenStream {
    constructor_provider::constructor_provider(input)
}

/// Declare a passthrough accumulator: a graph source with no event loop.
///
/// ```rust,ignore
/// #[passthrough_accumulator]
/// fn beta(event: PricingUpdate) -> BetaData {
///     BetaData { estimate: event.mid_price }
/// }
/// // Generates BetaAccumulator, which implements Accumulator.
/// ```
///
/// The macro has no attributes, and it ignores the attributes that it gets.
/// The function takes one event and returns the boundary for the reactor.
/// The generated `process()` reads each event as JSON into the parameter
/// type. It drops an event that does not parse.
///
/// Each drop writes a warn log
/// with the accumulator name and the error. It also counts
/// `cloacina_accumulator_events_dropped_total{accumulator, kind}`.
/// `#[stream_accumulator]` and `#[batch_accumulator]` do the same.
///
/// Each accumulator macro emits an `AccumulatorEntry` in each build mode,
/// under the name of the function. The generated struct,
/// `{PascalCase}Accumulator`, exists only in an embedded build. In a
/// packaged build, the host gives the accumulator runtime.
///
/// # Compile-time rules
///
/// - The function has one or more parameters, and no `self`.
/// - The function has a return type.
#[proc_macro_attribute]
pub fn passthrough_accumulator(args: TokenStream, input: TokenStream) -> TokenStream {
    match computation_graph::accumulator_macros::passthrough_accumulator_impl(
        args.into(),
        input.into(),
    ) {
        Ok(output) => output.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Declare a stream accumulator: a graph source that reads a stream, for
/// example a Kafka topic.
///
/// ```rust,ignore
/// #[stream_accumulator(type = "kafka", topic = "market.orderbook")]
/// fn alpha(event: OrderBookUpdate) -> AlphaData {
///     AlphaData { top_high: event.best_ask, top_low: event.best_bid }
/// }
/// // Generates AlphaAccumulator with the stream backend config.
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `type` | string literal | required | The backend type, for example `"kafka"`. |
/// | `topic` | string literal | required | The stream topic. |
/// | `group` | string literal | `"{fn_name}_group"` | The consumer group. |
/// | `state` | type | none | A state type, with `Serialize` and `Deserialize`. The function then takes `(event, &mut State)`, and `new(initial_state)` makes the struct. The state is saved to the checkpoint of the accumulator after each event and loaded at start. |
///
/// The generated `process()` reads each event as JSON, and drops an event
/// that does not parse.
///
/// # Compile-time rules
///
/// - The accumulator must have `type` and `topic`.
/// - The function has one or more parameters, and a return type.
#[proc_macro_attribute]
pub fn stream_accumulator(args: TokenStream, input: TokenStream) -> TokenStream {
    match computation_graph::accumulator_macros::stream_accumulator_impl(args.into(), input.into())
    {
        Ok(output) => output.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Declare a batch accumulator: a graph source that keeps events in a
/// buffer and processes the buffer as one batch at each flush.
///
/// ```rust,ignore
/// #[batch_accumulator(flush_interval = "1s", max_buffer_size = 100)]
/// fn aggregate_fills(events: Vec<FillEvent>) -> Option<AggregatedFills> {
///     if events.is_empty() { return None; }
///     Some(AggregatedFills { total: events.len(), volume: events.iter().map(|e| e.qty).sum() })
/// }
/// // Generates AggregateFillsAccumulator, which implements BatchAccumulator.
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `flush_interval` | string literal | required | The time between flushes: a whole number with the suffix `ms`, `s` or `m`. |
/// | `max_buffer_size` | integer | none | The number of events that starts a flush. |
///
/// A flush also starts on a signal from the reactor after each traversal,
/// and at shutdown. The generated `process_batch` reads each event as JSON
/// and drops an event that does not parse. The generated struct has a
/// `config()` function that returns the `BatchAccumulatorConfig`.
///
/// # Compile-time rules
///
/// - The accumulator must have `flush_interval`, with the suffix `ms`, `s` or `m`.
/// - The parameter is `Vec<T>`.
/// - The function returns `Option<T>`.
#[proc_macro_attribute]
pub fn batch_accumulator(args: TokenStream, input: TokenStream) -> TokenStream {
    match computation_graph::accumulator_macros::batch_accumulator_impl(args.into(), input.into()) {
        Ok(output) => output.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Declare a polling accumulator: a graph source that a timer polls, for a
/// pull source such as a database or an API.
///
/// ```rust,ignore
/// #[polling_accumulator(interval = "5s")]
/// async fn config_source() -> Option<ConfigData> {
///     let data = fetch_config().await;
///     if data.changed() { Some(data) } else { None }
/// }
/// // Generates ConfigSourceAccumulator, which implements PollingAccumulator.
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `interval` | string literal | required | The time between polls: a whole number with the suffix `ms`, `s` or `m`. |
/// | `timeout` | string literal | `"60s"` | The time limit of one poll when the accumulator runs from a package: a whole number more than zero with the suffix `ms`, `s` or `m`. |
///
/// At each poll, `Some(value)` sends a boundary to the reactor, and `None`
/// sends nothing.
///
/// In a package, the host runs the function through the plugin interface of
/// the package (CLOACINA-T-1378). A poll that panics or passes `timeout` sends
/// nothing, and the next interval polls again.
///
/// # Compile-time rules
///
/// - The accumulator must have `interval`, with the suffix `ms`, `s` or `m`.
/// - `timeout` is more than zero, with the suffix `ms`, `s` or `m`.
/// - The function is `async`, takes no parameters and returns `Option<T>`.
#[proc_macro_attribute]
pub fn polling_accumulator(args: TokenStream, input: TokenStream) -> TokenStream {
    match computation_graph::accumulator_macros::polling_accumulator_impl(args.into(), input.into())
    {
        Ok(output) => output.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Declare a state accumulator: a graph source that keeps a list of past
/// values.
///
/// The accumulator saves the list through the data access layer at each
/// write, and loads it at startup. It sends the full list to the reactor as
/// its boundary.
///
/// The function needs a body. The macro reads its name, `capacity`, and
/// the `T` of the return type `VecDeque<T>`.
///
/// ```rust,ignore
/// #[state_accumulator(capacity = 10)]
/// pub fn previous_outputs() -> VecDeque<DecisionOutput> {
///     VecDeque::new()
/// }
/// // Generates PreviousOutputsStateAccumulator with create() and name().
/// ```
///
/// # Attributes
///
/// An attribute that is not in this table is a compile error.
///
/// | Attribute | Type | Default | Meaning |
/// |---|---|---|---|
/// | `capacity` | integer, can be negative | required | The size of the list. See the table below. |
///
/// | `capacity` | Behavior |
/// |---|---|
/// | above 0 | Bounded. At the limit, the accumulator removes the oldest value. |
/// | below 0, for example `-1` | Unbounded. |
/// | `0` | Write-only. The accumulator sends no history to the reactor. |
///
/// # Compile-time rules
///
/// - The accumulator must have `capacity`.
/// - The function has a body and returns `VecDeque<T>`.
#[proc_macro_attribute]
pub fn state_accumulator(args: TokenStream, input: TokenStream) -> TokenStream {
    match computation_graph::accumulator_macros::state_accumulator_impl(args.into(), input.into()) {
        Ok(output) => output.into(),
        Err(err) => err.to_compile_error().into(),
    }
}
