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
//! change. The path check fails when the output names the `cloacina` crate
//! through a deep module path: macro output reaches `cloacina` only through
//! `::cloacina::__macro_support` or a root re-export.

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

#[test]
fn expansions_match_the_snapshots() {
    for (name, tokens) in cases() {
        insta::assert_snapshot!(name, pretty(&tokens));
    }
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
