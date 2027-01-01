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

//! Expansion tests of each macro (CLOACINA-T-1433).
//!
//! Each case expands one macro on a representative input. The snapshots in
//! `src/snapshots/` pin the generated code; `cargo insta review` shows a
//! change. Macro output reaches `cloacina` only through
//! `::cloacina::__macro_support` or a root re-export. The path check fails
//! on a deep module path of `cloacina` in the output.
//!
//! The error cases (CLOACINA-T-1446) give each error path of the attribute
//! parsers one bad input. One snapshot pins the `compile_error!` of each case.

use proc_macro2::{Spacing, TokenStream, TokenTree};
use quote::quote;

/// The root items of `cloacina` that macro output may name. Each one is a
/// re-export at the crate root, not a module of `cloacina`.
const ROOT_API: &[&str] = &[
    "cloacina_workflow",
    "cloacina_workflow_plugin",
    "inventory",
    "serde_json",
    "Workflow",
    "WorkflowEntry",
    "take_task_handle",
    "return_task_handle",
];

/// One expansion of each macro, with a name for its snapshot.
fn cases() -> Vec<(&'static str, TokenStream)> {
    vec![
        (
            "task",
            crate::tasks::task2(
                quote! { dependencies = ["extract"], retry_attempts = 3 },
                quote! {
                    pub async fn transform(context: &mut Context<Value>) -> Result<(), TaskError> {
                        Ok(())
                    }
                },
            ),
        ),
        (
            "task_with_handle",
            crate::tasks::task2(
                quote! {},
                quote! {
                    pub async fn load(
                        context: &mut Context<Value>,
                        handle: &mut TaskHandle,
                    ) -> Result<(), TaskError> {
                        Ok(())
                    }
                },
            ),
        ),
        (
            "task_invokes_graph",
            crate::tasks::task2(
                quote! { invokes = computation_graph("math_graph") },
                quote! {
                    pub async fn run_graph(context: &mut Context<Value>) -> Result<(), TaskError> {
                        Ok(())
                    }
                },
            ),
        ),
        (
            "workflow",
            crate::workflow_attr::workflow_attr2(
                quote! {
                    name = "etl",
                    description = "Extract and fetch",
                    triggers = ["nightly", reactor("rx", when = "true")],
                    params(batch_size: u32 = 500),
                    secrets(warehouse),
                },
                quote! {
                    pub mod etl {
                        use super::*;

                        #[task]
                        pub async fn extract(context: &mut Context<Value>) -> Result<(), TaskError> {
                            Ok(())
                        }

                        constructor!(
                            id = "fetch",
                            from = "acme/http@0.1",
                            constructor = "get",
                            config = { url = "https://example.com" },
                            dependencies = ["extract"],
                            grants = { http = ["example.com"] },
                            runtime = "wasm",
                        );
                    }
                },
            ),
        ),
        (
            "trigger_poll",
            crate::trigger_attr::trigger_attr2(
                quote! { on = "inbox", poll_interval = "5s" },
                quote! {
                    pub async fn check_inbox() -> Result<TriggerResult, TriggerError> {
                        Ok(TriggerResult::Skip)
                    }
                },
            ),
        ),
        (
            "trigger_cron",
            crate::trigger_attr::trigger_attr2(
                quote! { on = "hourly", cron = "0 * * * *" },
                quote! { pub async fn hourly() {} },
            ),
        ),
        (
            "trigger_member",
            crate::trigger_attr::trigger_attr2(
                quote! {
                    on = "sensor_flow",
                    poll_interval = "5s",
                    from = "acme/sensor@0.1.0",
                    constructor = "file_present",
                    config = { path = "/data/in" },
                    grants = { fs = ["/data"] },
                    runtime = "native",
                },
                quote! { pub struct Sensor; },
            ),
        ),
        (
            "reactor",
            crate::reactor_attr::reactor_impl(
                quote! { name = "rx", accumulators = [ticks], criteria = when_any(ticks) },
                quote! { pub struct Rx; },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "computation_graph_reactor",
            crate::computation_graph::computation_graph_impl(
                quote! { trigger = reactor("rx"), graph = { enrich(ticks) -> emit, } },
                quote! {
                    pub mod stream_graph {
                        use super::*;

                        pub async fn enrich(ticks: Option<&Tick>) -> Enriched {
                            Enriched::default()
                        }

                        pub async fn emit(input: &Enriched) -> Emitted {
                            Emitted::default()
                        }
                    }
                },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "computation_graph_triggerless",
            crate::computation_graph::computation_graph_impl(
                quote! { graph = { normalize -> output, } },
                quote! {
                    pub mod math_graph {
                        use super::*;

                        pub async fn normalize(ctx: &Context<serde_json::Value>) -> Normalized {
                            Normalized::default()
                        }

                        pub async fn output(input: &Normalized) -> MathResult {
                            MathResult::default()
                        }
                    }
                },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "passthrough_accumulator",
            crate::computation_graph::accumulator_macros::passthrough_accumulator_impl(
                quote! {},
                quote! { fn ticks(event: Tick) -> Tick { event } },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "stream_accumulator",
            crate::computation_graph::accumulator_macros::stream_accumulator_impl(
                quote! { type = "kafka", topic = "orders" },
                quote! { fn orders(event: Order) -> Order { event } },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "stream_accumulator_with_state",
            crate::computation_graph::accumulator_macros::stream_accumulator_impl(
                quote! { type = "kafka", topic = "orders", state = Totals },
                quote! { fn totals(event: Order, state: &mut Totals) -> Totals { state.clone() } },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "polling_accumulator",
            crate::computation_graph::accumulator_macros::polling_accumulator_impl(
                quote! { interval = "5s", timeout = "10s" },
                quote! { async fn rate() -> Option<Rate> { None } },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "batch_accumulator",
            crate::computation_graph::accumulator_macros::batch_accumulator_impl(
                quote! { flush_interval = "1s", max_buffer_size = 100 },
                quote! { fn fills(events: Vec<Fill>) -> Option<Summary> { None } },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "state_accumulator",
            crate::computation_graph::accumulator_macros::state_accumulator_impl(
                quote! { capacity = 10 },
                quote! { fn history() -> VecDeque<Decision> { VecDeque::new() } },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "constructor",
            crate::constructor_attr::constructor_attr2(
                quote! { kind = task, name = "prefix", version = "0.1.0" },
                quote! {
                    struct Prefix {
                        #[config]
                        prefix: String,
                        #[param(required)]
                        name: String,
                    }
                },
            ),
        ),
        (
            "constructor_provider",
            crate::constructor_provider::constructor_provider2(quote! {
                name = "acme-text",
                version = "0.1.0",
                task = [Prefix],
            }),
        ),
        // CLOACINA-T-1446: the cases below give each attribute of `#[task]`,
        // `#[workflow]`, `#[trigger]` and `#[reactor]` at least one time.
        (
            "task_all_attributes",
            crate::tasks::task2(
                quote! {
                    id = "load",
                    dependencies = ["extract", "transform"],
                    retry_attempts = 5,
                    retry_backoff = "linear",
                    retry_delay_ms = 200,
                    retry_max_delay_ms = 5000,
                    retry_condition = "transient",
                    retry_jitter = false,
                    timeout_seconds = 30,
                    pool = "gpu",
                    cpu = "500m",
                    memory = "512Mi",
                    inline = true,
                    priority = 2,
                    trigger_rules = all(task_success("extract"), task_success("transform")),
                    on_success = notify_ok,
                    on_failure = notify_failed,
                },
                quote! {
                    pub async fn load_rows(context: &mut Context<Value>) -> Result<(), TaskError> {
                        Ok(())
                    }
                },
            ),
        ),
        (
            "task_retry_patterns",
            crate::tasks::task2(
                quote! { retry_patterns = ["rate limit", "5xx"] },
                quote! {
                    pub async fn call_api(context: &mut Context<Value>) -> Result<(), TaskError> {
                        Ok(())
                    }
                },
            ),
        ),
        (
            "task_post_invocation",
            crate::tasks::task2(
                quote! {
                    invokes = computation_graph("math_graph"),
                    post_invocation = after_graph,
                },
                quote! {
                    pub async fn run_math(context: &mut Context<Value>) -> Result<(), TaskError> {
                        Ok(())
                    }
                },
            ),
        ),
        (
            "workflow_all_attributes",
            crate::workflow_attr::workflow_attr2(
                quote! {
                    name = "billing",
                    tenant = "acme",
                    description = "Monthly billing",
                    author = "Sam",
                    triggers = ["monthly", reactor("ledger")],
                    priority = 3,
                    secrets(api_key, db_password),
                    params(region: String, limit: u64 = 10),
                },
                quote! {
                    pub mod billing {
                        use super::*;

                        // One task only: the output lists the tasks in the
                        // order of a hash map.
                        #[task(id = "charge")]
                        pub async fn charge_cards(context: &mut Context<Value>) -> Result<(), TaskError> {
                            Ok(())
                        }
                    }
                },
            ),
        ),
        (
            "trigger_cron_all_attributes",
            crate::trigger_attr::trigger_attr2(
                quote! {
                    on = "billing",
                    cron = "0 2 * * *",
                    timezone = "Europe/London",
                    catchup = "run_all",
                    max_active_runs = 2,
                    allow_concurrent = true,
                    name = "nightly_billing",
                },
                quote! { pub async fn nightly() {} },
            ),
        ),
        (
            "trigger_member_all_attributes",
            crate::trigger_attr::trigger_attr2(
                quote! {
                    on = "sensor_flow",
                    poll_interval = "10s",
                    name = "inbox_sensor",
                    allow_concurrent = true,
                    from = "acme/sensor@0.1.0",
                    constructor = "file_present",
                    config = { path = "/data/in", pattern = "*.csv" },
                    grants = { fs = ["/data"], env = ["HOME"] },
                    runtime = "wasm",
                    poll_timeout = "90s",
                },
                quote! { pub struct InboxSensor; },
            ),
        ),
        (
            "reactor_with_constructor",
            crate::reactor_attr::reactor_impl(
                quote! {
                    name = "gate",
                    accumulators = [alpha, beta],
                    criteria = when_all,
                    from = "acme/gate@0.1",
                    constructor = "gate",
                    config = { threshold = 3 },
                    grants = { http = ["example.com"] },
                    runtime = "native",
                },
                quote! { pub struct Gate; },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
        (
            "reactor_criteria_subset",
            crate::reactor_attr::reactor_impl(
                quote! { name = "subset", accumulators = [alpha, beta], criteria = when_all(alpha) },
                quote! { pub struct Subset; },
            )
            .unwrap_or_else(|e| e.to_compile_error()),
        ),
    ]
}

/// A task function for the error cases.
fn task_fn() -> TokenStream {
    quote! {
        pub async fn t(context: &mut Context<Value>) -> Result<(), TaskError> {
            Ok(())
        }
    }
}

/// `#[task(args)]` on [`task_fn`].
fn task_error(args: TokenStream) -> TokenStream {
    crate::tasks::task2(args, task_fn())
}

/// `#[trigger(args)]` on a poll function.
fn trigger_error(args: TokenStream) -> TokenStream {
    crate::trigger_attr::trigger_attr2(args, quote! { pub async fn t() {} })
}

/// `#[trigger(args)]` on a unit struct, for the provider member form.
fn member_trigger_error(args: TokenStream) -> TokenStream {
    crate::trigger_attr::trigger_attr2(args, quote! { pub struct T; })
}

/// `#[reactor(args)]` on a unit struct.
fn reactor_error(args: TokenStream) -> TokenStream {
    crate::reactor_attr::reactor_impl(args, quote! { pub struct R; })
        .unwrap_or_else(|e| e.to_compile_error())
}

/// `#[workflow(args)]` on a module with one task.
fn workflow_error(args: TokenStream) -> TokenStream {
    crate::workflow_attr::workflow_attr2(
        args,
        quote! {
            pub mod w {
                #[task]
                pub async fn only(context: &mut Context<Value>) -> Result<(), TaskError> {
                    Ok(())
                }
            }
        },
    )
}

/// `#[workflow(name = "w")]` on the module `items`.
fn workflow_module_error(items: TokenStream) -> TokenStream {
    crate::workflow_attr::workflow_attr2(quote! { name = "w" }, quote! { pub mod w { #items } })
}

/// One bad attribute (or attribute set) of each error path of the attribute
/// parsers, with a name (CLOACINA-T-1446). The messages are user-facing: the
/// snapshot pins them.
fn error_cases() -> Vec<(&'static str, TokenStream)> {
    vec![
        // #[task]
        ("task_id_not_a_string", task_error(quote! { id = 5 })),
        ("task_missing_equals", task_error(quote! { id "a" })),
        (
            "task_missing_comma",
            task_error(quote! { id = "a" retry_attempts = 1 }),
        ),
        (
            "task_dependencies_not_a_list",
            task_error(quote! { dependencies = "a" }),
        ),
        (
            "task_dependencies_no_comma",
            task_error(quote! { dependencies = ["a" "b"] }),
        ),
        (
            "task_dependencies_not_strings",
            task_error(quote! { dependencies = [a] }),
        ),
        (
            "task_retry_attempts_not_an_integer",
            task_error(quote! { retry_attempts = "3" }),
        ),
        (
            "task_retry_attempts_too_large",
            task_error(quote! { retry_attempts = 99999999999 }),
        ),
        (
            "task_retry_backoff_unknown",
            task_error(quote! { retry_backoff = "random" }),
        ),
        (
            "task_retry_delay_ms_not_an_integer",
            task_error(quote! { retry_delay_ms = 1.5 }),
        ),
        (
            "task_retry_max_delay_ms_not_an_integer",
            task_error(quote! { retry_max_delay_ms = "x" }),
        ),
        (
            "task_retry_condition_unknown",
            task_error(quote! { retry_condition = "sometimes" }),
        ),
        (
            "task_retry_condition_after_patterns",
            task_error(quote! { retry_patterns = ["x"], retry_condition = "all" }),
        ),
        (
            "task_retry_patterns_after_condition",
            task_error(quote! { retry_condition = "all", retry_patterns = ["x"] }),
        ),
        (
            "task_retry_patterns_not_a_list",
            task_error(quote! { retry_patterns = "x" }),
        ),
        (
            "task_retry_patterns_empty",
            task_error(quote! { retry_patterns = [] }),
        ),
        (
            "task_retry_patterns_not_strings",
            task_error(quote! { retry_patterns = [1] }),
        ),
        (
            "task_retry_jitter_not_a_bool",
            task_error(quote! { retry_jitter = 1 }),
        ),
        (
            "task_timeout_seconds_zero",
            task_error(quote! { timeout_seconds = 0 }),
        ),
        (
            "task_timeout_seconds_not_an_integer",
            task_error(quote! { timeout_seconds = "1" }),
        ),
        (
            "task_pool_bad_name",
            task_error(quote! { pool = "Bad Pool!" }),
        ),
        ("task_pool_not_a_string", task_error(quote! { pool = gpu })),
        ("task_cpu_not_a_string", task_error(quote! { cpu = 4 })),
        ("task_cpu_bad_quantity", task_error(quote! { cpu = "lots" })),
        (
            "task_memory_not_a_string",
            task_error(quote! { memory = 512 }),
        ),
        (
            "task_memory_bad_quantity",
            task_error(quote! { memory = "lots" }),
        ),
        (
            "task_inline_not_a_bool",
            task_error(quote! { inline = "yes" }),
        ),
        (
            "task_priority_not_an_integer",
            task_error(quote! { priority = "high" }),
        ),
        (
            "task_priority_out_of_scale",
            task_error(quote! { priority = 11 }),
        ),
        (
            "task_priority_too_large",
            task_error(quote! { priority = 99999999999999999999 }),
        ),
        (
            "task_trigger_rules_not_an_expr",
            task_error(quote! { trigger_rules = , }),
        ),
        (
            "task_trigger_rules_unknown",
            task_error(quote! { trigger_rules = sometimes }),
        ),
        (
            "task_on_success_not_an_expr",
            task_error(quote! { on_success = , }),
        ),
        (
            "task_on_failure_not_an_expr",
            task_error(quote! { on_failure = , }),
        ),
        (
            "task_invokes_unknown_kind",
            task_error(quote! { invokes = pipeline("g") }),
        ),
        (
            "task_invokes_not_an_ident",
            task_error(quote! { invokes = "g" }),
        ),
        (
            "task_invokes_no_parens",
            task_error(quote! { invokes = computation_graph }),
        ),
        (
            "task_invokes_type_path",
            task_error(quote! { invokes = computation_graph(Graph) }),
        ),
        (
            "task_invokes_two_names",
            task_error(quote! { invokes = computation_graph("a", "b") }),
        ),
        (
            "task_invokes_twice",
            task_error(quote! {
                invokes = computation_graph("a"),
                invokes = computation_graph("b")
            }),
        ),
        (
            "task_post_invocation_twice",
            task_error(quote! { post_invocation = a, post_invocation = b }),
        ),
        (
            "task_unknown_attribute",
            task_error(quote! { colour = "red" }),
        ),
        ("task_not_an_ident", task_error(quote! { "id" = "a" })),
        // #[trigger]
        (
            "trigger_on_missing",
            trigger_error(quote! { poll_interval = "5s" }),
        ),
        (
            "trigger_on_not_a_string",
            trigger_error(quote! { on = w, poll_interval = "5s" }),
        ),
        ("trigger_no_schedule", trigger_error(quote! { on = "w" })),
        (
            "trigger_poll_and_cron",
            trigger_error(quote! { on = "w", poll_interval = "5s", cron = "0 * * * *" }),
        ),
        (
            "trigger_poll_interval_not_a_string",
            trigger_error(quote! { on = "w", poll_interval = 5 }),
        ),
        (
            "trigger_cron_not_a_string",
            trigger_error(quote! { on = "w", cron = 5 }),
        ),
        (
            "trigger_timezone_not_a_string",
            trigger_error(quote! { on = "w", cron = "0 * * * *", timezone = utc }),
        ),
        (
            "trigger_catchup_unknown",
            trigger_error(quote! { on = "w", cron = "0 * * * *", catchup = "later" }),
        ),
        (
            "trigger_catchup_without_cron",
            trigger_error(quote! { on = "w", poll_interval = "5s", catchup = "skip" }),
        ),
        (
            "trigger_max_active_runs_zero",
            trigger_error(quote! { on = "w", cron = "0 * * * *", max_active_runs = 0 }),
        ),
        (
            "trigger_max_active_runs_too_large",
            trigger_error(quote! { on = "w", cron = "0 * * * *", max_active_runs = 3000000000 }),
        ),
        (
            "trigger_max_active_runs_not_an_integer",
            trigger_error(quote! { on = "w", cron = "0 * * * *", max_active_runs = "2" }),
        ),
        (
            "trigger_max_active_runs_without_cron",
            trigger_error(quote! { on = "w", poll_interval = "5s", max_active_runs = 2 }),
        ),
        (
            "trigger_allow_concurrent_not_a_bool",
            trigger_error(quote! { on = "w", poll_interval = "5s", allow_concurrent = "yes" }),
        ),
        (
            "trigger_name_not_a_string",
            trigger_error(quote! { on = "w", poll_interval = "5s", name = n }),
        ),
        (
            "trigger_from_empty",
            member_trigger_error(
                quote! { on = "w", poll_interval = "5s", from = "", constructor = "c" },
            ),
        ),
        (
            "trigger_constructor_empty",
            member_trigger_error(
                quote! { on = "w", poll_interval = "5s", from = "p", constructor = "" },
            ),
        ),
        (
            "trigger_from_without_constructor",
            member_trigger_error(quote! { on = "w", poll_interval = "5s", from = "p" }),
        ),
        (
            "trigger_constructor_without_from",
            member_trigger_error(quote! { on = "w", poll_interval = "5s", constructor = "c" }),
        ),
        (
            "trigger_config_without_member",
            trigger_error(quote! { on = "w", poll_interval = "5s", config = { a = 1 } }),
        ),
        (
            "trigger_grants_without_member",
            trigger_error(quote! { on = "w", poll_interval = "5s", grants = { fs = ["/x"] } }),
        ),
        (
            "trigger_runtime_without_member",
            trigger_error(quote! { on = "w", poll_interval = "5s", runtime = "wasm" }),
        ),
        (
            "trigger_poll_timeout_with_cron",
            trigger_error(quote! { on = "w", cron = "0 * * * *", poll_timeout = "9s" }),
        ),
        (
            "trigger_member_with_cron",
            member_trigger_error(
                quote! { on = "w", cron = "0 * * * *", from = "p", constructor = "c" },
            ),
        ),
        (
            "trigger_config_key_not_an_ident",
            member_trigger_error(quote! {
                on = "w", poll_interval = "5s", from = "p", constructor = "c", config = { "a" = 1 }
            }),
        ),
        (
            "trigger_config_no_comma",
            member_trigger_error(quote! {
                on = "w", poll_interval = "5s", from = "p", constructor = "c", config = { a = 1 b = 2 }
            }),
        ),
        (
            "trigger_grants_unknown_kind",
            member_trigger_error(quote! {
                on = "w", poll_interval = "5s", from = "p", constructor = "c", grants = { net = ["x"] }
            }),
        ),
        (
            "trigger_runtime_unknown",
            member_trigger_error(quote! {
                on = "w", poll_interval = "5s", from = "p", constructor = "c", runtime = "jvm"
            }),
        ),
        (
            "trigger_poll_timeout_zero",
            member_trigger_error(quote! {
                on = "w", poll_interval = "5s", from = "p", constructor = "c", poll_timeout = "0s"
            }),
        ),
        (
            "trigger_poll_timeout_bad",
            member_trigger_error(quote! {
                on = "w", poll_interval = "5s", from = "p", constructor = "c", poll_timeout = "soon"
            }),
        ),
        (
            "trigger_unknown_attribute",
            trigger_error(quote! { on = "w", every = "5s" }),
        ),
        ("trigger_missing_equals", trigger_error(quote! { on "w" })),
        (
            "trigger_missing_comma",
            trigger_error(quote! { on = "w" poll_interval = "5s" }),
        ),
        // #[reactor]
        (
            "reactor_name_missing",
            reactor_error(quote! { accumulators = [a], criteria = when_any }),
        ),
        (
            "reactor_name_twice",
            reactor_error(
                quote! { name = "r", name = "s", accumulators = [a], criteria = when_any },
            ),
        ),
        (
            "reactor_name_empty",
            reactor_error(quote! { name = "", accumulators = [a], criteria = when_any }),
        ),
        (
            "reactor_name_not_a_string",
            reactor_error(quote! { name = r, accumulators = [a], criteria = when_any }),
        ),
        (
            "reactor_accumulators_missing",
            reactor_error(quote! { name = "r", criteria = when_any }),
        ),
        (
            "reactor_accumulators_twice",
            reactor_error(
                quote! { name = "r", accumulators = [a], accumulators = [b], criteria = when_any },
            ),
        ),
        (
            "reactor_accumulators_empty",
            reactor_error(quote! { name = "r", accumulators = [], criteria = when_any }),
        ),
        (
            "reactor_accumulators_repeated",
            reactor_error(quote! { name = "r", accumulators = [a, a], criteria = when_any }),
        ),
        (
            "reactor_accumulators_not_a_list",
            reactor_error(quote! { name = "r", accumulators = a, criteria = when_any }),
        ),
        (
            "reactor_criteria_missing",
            reactor_error(quote! { name = "r", accumulators = [a] }),
        ),
        (
            "reactor_criteria_twice",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, criteria = when_all },
            ),
        ),
        (
            "reactor_criteria_unknown_mode",
            reactor_error(quote! { name = "r", accumulators = [a], criteria = when_some(a) }),
        ),
        (
            "reactor_criteria_not_declared",
            reactor_error(quote! { name = "r", accumulators = [a], criteria = when_any(b) }),
        ),
        (
            "reactor_criteria_not_idents",
            reactor_error(quote! { name = "r", accumulators = [a], criteria = when_any("a") }),
        ),
        (
            "reactor_from_twice",
            reactor_error(quote! {
                name = "r", accumulators = [a], criteria = when_any, from = "p", from = "q", constructor = "c"
            }),
        ),
        (
            "reactor_from_empty",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, from = "", constructor = "c" },
            ),
        ),
        (
            "reactor_constructor_twice",
            reactor_error(quote! {
                name = "r", accumulators = [a], criteria = when_any, from = "p", constructor = "c", constructor = "d"
            }),
        ),
        (
            "reactor_constructor_empty",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, from = "p", constructor = "" },
            ),
        ),
        (
            "reactor_from_without_constructor",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, from = "p" },
            ),
        ),
        (
            "reactor_config_without_constructor",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, config = { x = 1 } },
            ),
        ),
        (
            "reactor_grants_without_constructor",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, grants = { fs = ["/x"] } },
            ),
        ),
        (
            "reactor_runtime_without_constructor",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, runtime = "wasm" },
            ),
        ),
        (
            "reactor_config_key_not_an_ident",
            reactor_error(quote! {
                name = "r", accumulators = [a], criteria = when_any, from = "p", constructor = "c", config = { 1 = 2 }
            }),
        ),
        (
            "reactor_grants_unknown_kind",
            reactor_error(quote! {
                name = "r", accumulators = [a], criteria = when_any, from = "p", constructor = "c", grants = { net = ["x"] }
            }),
        ),
        (
            "reactor_runtime_unknown",
            reactor_error(quote! {
                name = "r", accumulators = [a], criteria = when_any, from = "p", constructor = "c", runtime = "jvm"
            }),
        ),
        (
            "reactor_unknown_field",
            reactor_error(
                quote! { name = "r", accumulators = [a], criteria = when_any, mode = "x" },
            ),
        ),
        ("reactor_missing_equals", reactor_error(quote! { name "r" })),
        // #[workflow] attributes
        (
            "workflow_name_missing",
            workflow_error(quote! { description = "d" }),
        ),
        (
            "workflow_name_not_a_string",
            workflow_error(quote! { name = w }),
        ),
        (
            "workflow_tenant_not_a_string",
            workflow_error(quote! { name = "w", tenant = t }),
        ),
        (
            "workflow_description_not_a_string",
            workflow_error(quote! { name = "w", description = 1 }),
        ),
        (
            "workflow_author_not_a_string",
            workflow_error(quote! { name = "w", author = 1 }),
        ),
        (
            "workflow_unknown_attribute",
            workflow_error(quote! { name = "w", owner = "x" }),
        ),
        (
            "workflow_missing_equals",
            workflow_error(quote! { name "w" }),
        ),
        (
            "workflow_missing_comma",
            workflow_error(quote! { name = "w" tenant = "t" }),
        ),
        (
            "workflow_secret_twice",
            workflow_error(quote! { name = "w", secrets(a, a) }),
        ),
        (
            "workflow_secrets_not_parens",
            workflow_error(quote! { name = "w", secrets = [a] }),
        ),
        (
            "workflow_secret_not_an_ident",
            workflow_error(quote! { name = "w", secrets("a") }),
        ),
        (
            "workflow_secret_collides_with_param",
            workflow_error(quote! { name = "w", params(a: u32), secrets(a) }),
        ),
        (
            "workflow_param_collides_with_secret",
            workflow_error(quote! { name = "w", secrets(a), params(a: u32) }),
        ),
        (
            "workflow_param_twice",
            workflow_error(quote! { name = "w", params(a: u32, a: u64) }),
        ),
        (
            "workflow_param_no_type",
            workflow_error(quote! { name = "w", params(a) }),
        ),
        (
            "workflow_param_no_colon",
            workflow_error(quote! { name = "w", params(a u32) }),
        ),
        (
            "workflow_param_bad_default",
            workflow_error(quote! { name = "w", params(a: u32 = ) }),
        ),
        (
            "workflow_triggers_not_a_list",
            workflow_error(quote! { name = "w", triggers = "t" }),
        ),
        (
            "workflow_triggers_entry_not_an_ident",
            workflow_error(quote! { name = "w", triggers = [5] }),
        ),
        (
            "workflow_triggers_unknown_entry",
            workflow_error(quote! { name = "w", triggers = [pipeline("x")] }),
        ),
        (
            "workflow_triggers_reactor_empty",
            workflow_error(quote! { name = "w", triggers = [reactor(" ")] }),
        ),
        (
            "workflow_triggers_reactor_when_empty",
            workflow_error(quote! { name = "w", triggers = [reactor("r", when = "")] }),
        ),
        (
            "workflow_triggers_reactor_unknown_argument",
            workflow_error(quote! { name = "w", triggers = [reactor("r", whenever = "x")] }),
        ),
        (
            "workflow_triggers_reactor_twice",
            workflow_error(quote! { name = "w", triggers = [reactor("r"), reactor("r")] }),
        ),
        (
            "workflow_priority_not_an_integer",
            workflow_error(quote! { name = "w", priority = "high" }),
        ),
        (
            "workflow_priority_out_of_scale",
            workflow_error(quote! { name = "w", priority = 11 }),
        ),
        // #[workflow] module checks
        (
            "workflow_not_a_module",
            crate::workflow_attr::workflow_attr2(quote! { name = "w" }, quote! { pub fn f() {} }),
        ),
        ("workflow_module_empty", workflow_module_error(quote! {})),
        (
            "workflow_module_task_with_bad_attributes_is_left_out",
            workflow_module_error(quote! {
                #[task(colour = "red")]
                pub async fn a(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
            }),
        ),
        (
            "workflow_module_duplicate_task_id",
            workflow_module_error(quote! {
                #[task(id = "same")]
                pub async fn a(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
                #[task(id = "same")]
                pub async fn b(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
            }),
        ),
        (
            "workflow_module_unknown_dependency",
            workflow_module_error(quote! {
                #[task(dependencies = ["no_such_task_t1446"])]
                pub async fn a(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
            }),
        ),
        (
            "workflow_module_cycle",
            workflow_module_error(quote! {
                #[task(dependencies = ["self_loop_t1446"])]
                pub async fn self_loop_t1446(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
            }),
        ),
        (
            "workflow_module_constructor_collides_with_task",
            workflow_module_error(quote! {
                #[task]
                pub async fn fetch(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
                constructor!(id = "fetch", from = "acme/http@0.1", constructor = "get");
            }),
        ),
        (
            "workflow_module_constructor_id_twice",
            workflow_module_error(quote! {
                constructor!(id = "fetch", from = "acme/http@0.1", constructor = "get");
                constructor!(id = "fetch", from = "acme/http@0.1", constructor = "get");
            }),
        ),
        (
            "workflow_module_constructor_id_missing",
            workflow_module_error(quote! {
                constructor!(from = "acme/http@0.1", constructor = "get");
            }),
        ),
        (
            "workflow_module_constructor_from_missing",
            workflow_module_error(quote! {
                constructor!(id = "fetch", constructor = "get");
            }),
        ),
        (
            "workflow_module_constructor_name_missing",
            workflow_module_error(quote! {
                constructor!(id = "fetch", from = "acme/http@0.1");
            }),
        ),
        (
            "workflow_module_constructor_unknown_field",
            workflow_module_error(quote! {
                constructor!(id = "fetch", from = "acme/http@0.1", constructor = "get", retries = 3);
            }),
        ),
        (
            "workflow_module_constructor_unknown_dependency",
            workflow_module_error(quote! {
                constructor!(
                    id = "fetch",
                    from = "acme/http@0.1",
                    constructor = "get",
                    dependencies = ["no_such_node_t1446"],
                );
            }),
        ),
    ]
}

/// The output as formatted Rust, or as tokens if it does not parse as a file.
fn pretty(tokens: &TokenStream) -> String {
    match syn::parse2::<syn::File>(tokens.clone()) {
        Ok(file) => prettyplease::unparse(&file),
        Err(_) => tokens.to_string(),
    }
}

/// One token of a flat walk of a token stream.
#[derive(PartialEq)]
enum Tok {
    Ident(String),
    /// `::`
    PathSep,
    /// Any other token, and the edges of a group.
    Other,
}

fn flatten(tokens: TokenStream, out: &mut Vec<Tok>) {
    let mut iter = tokens.into_iter().peekable();
    while let Some(tree) = iter.next() {
        match tree {
            TokenTree::Ident(ident) => out.push(Tok::Ident(ident.to_string())),
            TokenTree::Punct(p) if p.as_char() == ':' && p.spacing() == Spacing::Joint => {
                match iter.peek() {
                    Some(TokenTree::Punct(next)) if next.as_char() == ':' => {
                        iter.next();
                        out.push(Tok::PathSep);
                    }
                    _ => out.push(Tok::Other),
                }
            }
            TokenTree::Group(group) => {
                out.push(Tok::Other);
                flatten(group.stream(), out);
                out.push(Tok::Other);
            }
            _ => out.push(Tok::Other),
        }
    }
}

/// True if `ident` can be the segment of a path before `::`: a plain
/// identifier, or `crate`, `self`, `super` or `Self`. Other keywords cannot.
fn is_path_segment(ident: &str) -> bool {
    matches!(ident, "crate" | "self" | "super" | "Self")
        || syn::parse_str::<syn::Ident>(ident).is_ok()
}

/// Each path of the output that starts with the `cloacina` crate, as its
/// segments. `cloacina::{…}` and `cloacina::*` give the segment `cloacina`
/// only.
fn core_paths(tokens: TokenStream) -> Vec<Vec<String>> {
    let mut toks = Vec::new();
    flatten(tokens, &mut toks);
    let mut found = Vec::new();
    for i in 0..toks.len() {
        if toks[i] != Tok::Ident("cloacina".to_string()) {
            continue;
        }
        // `a::cloacina::…` is a path inside another crate or module. After a
        // keyword (`use ::cloacina::…`), the path starts at `cloacina`.
        if i >= 2
            && toks[i - 1] == Tok::PathSep
            && matches!(&toks[i - 2], Tok::Ident(prev) if is_path_segment(prev))
        {
            continue;
        }
        if toks.get(i + 1) != Some(&Tok::PathSep) {
            continue;
        }
        let mut path = vec!["cloacina".to_string()];
        let mut j = i + 2;
        while let Some(Tok::Ident(segment)) = toks.get(j) {
            path.push(segment.clone());
            if toks.get(j + 1) != Some(&Tok::PathSep) {
                break;
            }
            j += 2;
        }
        found.push(path);
    }
    found
}

/// Each path of the output that starts with the `cloacina` crate and names
/// neither `__macro_support` nor a root re-export.
fn deep_core_paths(tokens: TokenStream) -> Vec<String> {
    core_paths(tokens)
        .into_iter()
        .filter(|path| match path.get(1) {
            Some(first) => first != "__macro_support" && !ROOT_API.contains(&first.as_str()),
            // `cloacina::{…}` or `cloacina::*`: not a path the check can read.
            None => true,
        })
        .map(|path| path.join("::"))
        .collect()
}

/// The names that `cloacina::__macro_support` re-exports, read from the
/// source of `cloacina`.
fn macro_support_names() -> Vec<String> {
    fn names(tree: &syn::UseTree, out: &mut Vec<String>) {
        match tree {
            syn::UseTree::Path(p) => names(&p.tree, out),
            syn::UseTree::Name(n) => out.push(n.ident.to_string()),
            syn::UseTree::Rename(r) => out.push(r.rename.to_string()),
            syn::UseTree::Group(g) => g.items.iter().for_each(|t| names(t, out)),
            syn::UseTree::Glob(_) => {}
        }
    }
    let lib = concat!(env!("CARGO_MANIFEST_DIR"), "/../cloacina/src/lib.rs");
    let file = syn::parse_file(&std::fs::read_to_string(lib).unwrap()).unwrap();
    let module = file
        .items
        .iter()
        .find_map(|item| match item {
            syn::Item::Mod(m) if m.ident == "__macro_support" => m.content.as_ref(),
            _ => None,
        })
        .expect("cloacina has a __macro_support module");
    let mut out = Vec::new();
    for item in &module.1 {
        if let syn::Item::Use(u) = item {
            names(&u.tree, &mut out);
        }
    }
    out
}

#[test]
fn each_case_expands_without_an_error() {
    for (name, tokens) in cases() {
        let text = tokens.to_string();
        assert!(!text.contains("compile_error"), "{name}: {text}");
    }
}

/// CLOACINA-T-1614: a `cfg` on the feature `packaged` is inside an item with
/// `allow(unexpected_cfgs)`. An `allow` on the item with the `cfg` has no
/// effect, and an embedded crate then gets a warning at each macro.
#[test]
fn a_cfg_on_the_build_mode_gives_no_warning_in_an_embedded_crate() {
    for (name, tokens) in cases() {
        let file: syn::File = syn::parse2(tokens).expect("the output parses");
        for item in &file.items {
            let code = quote! { #item }.to_string();
            if !code.contains(r#"feature = "packaged""#) {
                continue;
            }
            let at_the_front = code.split_once("allow (unexpected_cfgs)");
            assert!(
                at_the_front.is_some_and(|(before, _)| !before.contains("cfg (")),
                "{name}: {code}"
            );
        }
    }
}

#[test]
fn expansions_match_the_snapshots() {
    for (name, tokens) in cases() {
        insta::assert_snapshot!(name, pretty(&tokens));
    }
}

#[test]
fn each_error_case_gives_a_compile_error() {
    for (name, tokens) in error_cases() {
        let text = tokens.to_string();
        assert!(text.contains("compile_error"), "{name}: {text}");
    }
}

/// The error of each case of [`error_cases`] as one line: the name, then the
/// `compile_error!` tokens. One snapshot holds all of them.
#[test]
fn attribute_errors_match_the_snapshot() {
    let lines: Vec<String> = error_cases()
        .into_iter()
        .map(|(name, tokens)| format!("{name}: {tokens}"))
        .collect();
    insta::assert_snapshot!("attribute_errors", lines.join("\n"));
}

#[test]
fn expansions_name_the_core_crate_only_through_macro_support_or_the_root() {
    let mut deep = Vec::new();
    for (name, tokens) in cases() {
        for path in deep_core_paths(tokens) {
            deep.push(format!("{name}: {path}"));
        }
    }
    assert!(
        deep.is_empty(),
        "deep paths in macro output:\n{}",
        deep.join("\n")
    );
}

#[test]
fn each_macro_support_item_of_the_output_is_re_exported() {
    let exported = macro_support_names();
    let mut missing = Vec::new();
    for (name, tokens) in cases() {
        for path in core_paths(tokens) {
            if path.get(1).map(String::as_str) != Some("__macro_support") {
                continue;
            }
            if let Some(item) = path.get(2)
                && !exported.contains(item)
            {
                missing.push(format!("{name}: {}", path.join("::")));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "not in __macro_support:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_path_check_finds_a_deep_path() {
    let tokens = quote! {
        ::cloacina::registry::loader::provider_search_path();
        cloacina::computation_graph::GraphResult::default();
        use ::cloacina::{dal, models};
        ::cloacina::__macro_support::GrantSpec::from_pairs(vec![]);
        ::cloacina::serde_json::json!(1);
        ::cloacina_workflow::Context::new();
        other::cloacina::deep::path();
    };
    assert_eq!(
        deep_core_paths(tokens),
        vec![
            "cloacina::registry::loader::provider_search_path".to_string(),
            "cloacina::computation_graph::GraphResult::default".to_string(),
            "cloacina".to_string(),
        ]
    );
}
