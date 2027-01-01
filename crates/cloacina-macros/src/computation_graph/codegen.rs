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

//! The code generator of `#[computation_graph]`.
//!
//! It takes a checked `GraphIR` and the functions of the module. It produces:
//! 1. The original module, with its functions unchanged.
//! 2. A compiled async function that runs the graph.

use std::collections::{HashMap, HashSet};

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Ident, ItemFn, ItemMod};

use super::graph_ir::{GraphIR, IrEdge, IrNode};
use super::parser::TriggerSpec;

/// The path to `serde_json` for the generated code (CLOACINA-T-0805). Thus a
/// computation graph consumer needs no direct `serde_json` dependency.
///
/// The path goes through `cloacina-computation-graph`, as `cg_runtime_root`
/// does. Each consumer already depends on that crate for the runtime types:
/// a lean or packaged crate, and the umbrella crate too. In `cloacina`
/// itself, the path goes through the re-export of `cloacina`.
fn sj_path(is_cloacina: bool) -> TokenStream {
    if is_cloacina {
        quote! { crate::serde_json }
    } else {
        quote! { cloacina_computation_graph::serde_json }
    }
}

/// Check that the graph and the functions of the module agree. Each node
/// has a function, each function is a node, and a trigger-less graph
/// declares no cache input.
fn validate_graph(
    ir: &GraphIR,
    functions: &HashMap<String, ItemFn>,
    is_triggerless: bool,
) -> syn::Result<()> {
    let function_names: HashSet<String> = functions.keys().cloned().collect();
    let node_names: HashSet<String> = ir.nodes.keys().cloned().collect();

    // Validation: every node in the graph must have a function in the module
    for node_name in &node_names {
        if !function_names.contains(node_name) {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                format!(
                    "node '{}' is referenced in the graph topology but no function with that name exists in the module",
                    node_name
                ),
            ));
        }
    }

    // Validation: every function in the module must appear in the graph (no orphans)
    for fn_name in &function_names {
        if !node_names.contains(fn_name)
            && let Some(func) = functions.get(fn_name)
        {
            return Err(syn::Error::new(
                func.sig.ident.span(),
                format!(
                    "function '{}' exists in the module but is not referenced in the graph topology. \
                         All functions in a computation_graph module must appear in the graph declaration.",
                    fn_name
                ),
            ));
        }
    }

    if is_triggerless {
        for node in ir.nodes.values() {
            if !node.cache_inputs.is_empty() {
                return Err(syn::Error::new(
                    proc_macro2::Span::call_site(),
                    format!(
                        "trigger-less computation graphs cannot declare cache inputs \
                         (node '{}' lists `({})`). Trigger-less graphs receive a \
                         `&Context<Value>` instead of an `InputCache` — entry nodes \
                         should be declared as bare names like `entry -> next` and \
                         their fn signatures should take `(ctx: &Context<Value>)`.",
                        node.name,
                        node.cache_inputs.join(", "),
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Check the graph against the functions of the module, and generate the compiled output.
pub fn generate(ir: &GraphIR, module: &ItemMod) -> syn::Result<TokenStream> {
    // Extract functions from the module
    let functions = extract_functions(module)?;

    // Check for #[node(blocking)] attributes
    let blocking_nodes: HashSet<String> = functions
        .iter()
        .filter(|(_, f)| has_blocking_attr(f))
        .map(|(name, _)| name.clone())
        .collect();

    // Determine path prefix for generated code:
    // Inside cloacina crate: use `crate::computation_graph::`
    // External crates: use `cloacina_computation_graph::`
    let is_cloacina_crate_early = std::env::var("CARGO_CRATE_NAME")
        .map(|n| n == "cloacina")
        .unwrap_or(false);

    // Trigger-less graphs operate on a `Context<Value>` instead of an
    // `InputCache`. They must not declare cache inputs anywhere in the
    // topology — there is no cache for entry nodes to read from. Validate
    // before generating any code so the diagnostic points at the macro
    // invocation rather than a generated identifier.
    let is_triggerless = matches!(&ir.trigger, TriggerSpec::None);
    validate_graph(ir, &functions, is_triggerless)?;

    // Generate the compiled function
    let compiled_fn =
        generate_compiled_function(ir, &blocking_nodes, is_cloacina_crate_early, is_triggerless)?;

    // Get the module name and visibility
    let mod_name = &module.ident;
    let vis = &module.vis;
    let mod_attrs = &module.attrs;

    // Extract module content
    let content = module
        .content
        .as_ref()
        .map(|(_, items)| items.clone())
        .unwrap_or_default();

    // Generate the compiled function name
    let compiled_fn_name = format_ident!("{}_compiled", mod_name);

    // Collect return types from routing nodes so we can `use Type::*` for variant patterns
    let routing_use_stmts = generate_routing_use_stmts(ir, &functions, mod_name);

    // Generate inventory registration for global registry
    let mod_name_str = mod_name.to_string();

    // Path prefix: same absolute path in internal and external builds since
    // cloacina re-exports the computation-graph crate.
    let cg_path = quote! { ::cloacina_computation_graph };
    // Derive per-trigger-form code fragments:
    // - `legacy_acc_names_expr`: expression producing the `accumulator_names`
    //   field of `ComputationGraphRegistration` (legacy, kept for packaging
    //   FFI + reconciler).
    // - `legacy_reaction_mode_expr`: expression producing `reaction_mode`.
    // - `trigger_reactor_expr`: expression producing `Option<String>` for
    //   `trigger_reactor`.
    // - `ffi_accumulator_entries_expr`: expression producing the list of
    //   `AccumulatorDeclarationEntry` values for the packaged FFI metadata.
    // - `ffi_reaction_mode_expr`: expression producing the reaction-mode
    //   string used in packaged FFI metadata.
    // - `type_binding_check`: const block emitted adjacent to the graph that
    //   const-evaluates a subset check between entry accumulators and the
    //   referenced reactor's `ACCUMULATORS` (only non-empty for the split
    //   form).

    let (
        legacy_acc_names_expr,
        legacy_reaction_mode_expr,
        trigger_reactor_expr,
        type_binding_check,
    ) = trigger_fragments(&ir.trigger);

    // Path roots for emitted code differ between in-crate (cloacina) and
    // external consumers; trigger-less code paths additionally need access
    // to `cloacina::Context` and the `TriggerlessGraph*` types defined in
    // cloacina (not in the leaf cg crate).
    let cloacina_root = if is_cloacina_crate_early {
        quote! { crate }
    } else {
        quote! { cloacina }
    };
    let cg_runtime_root = if is_cloacina_crate_early {
        quote! { crate::computation_graph }
    } else {
        quote! { cloacina_computation_graph }
    };
    let sj = sj_path(is_cloacina_crate_early);
    let terminal_node_names: Vec<String> = ir
        .nodes
        .values()
        .filter(|n| n.is_terminal)
        .map(|n| n.name.clone())
        .collect();

    // Serialized node/edge topology for the FFI metadata, so the API/UI can
    // render this graph's DAG. Emitted as a string literal in every
    // ComputationGraphEntry submission below. (CLOACINA-T-0673)
    let graph_data_json_lit = proc_macro2::Literal::string(&graph_topology_json(ir));

    // COLLIERY-I-0127 (CLOACINA-T-0758): derive the input interface — one InputSlot per
    // cache source (accumulator name → boundary type from the consuming node's
    // fn signature). Built once, emitted into every ComputationGraphEntry below
    // with the crate-path appropriate to the build mode. Boundary typing is
    // opt-in: types deriving `JsonSchema` get a rich schema, others a permissive
    // one (via the `SchemaProbe` autoref specialization).
    let source_boundary_types = extract_source_boundary_types(ir, &functions);
    let input_interface_via_cloacina = build_input_interface_fn(
        &source_boundary_types,
        &quote! { ::cloacina::__macro_support },
    );
    let input_interface_via_workflow = build_input_interface_fn(
        &source_boundary_types,
        &quote! { ::cloacina_workflow::input_interface },
    );

    let emit = Emit {
        vis,
        mod_name,
        mod_name_str: &mod_name_str,
        compiled_fn_name: &compiled_fn_name,
        routing_use_stmts: &routing_use_stmts,
        compiled_fn: &compiled_fn,
        sj: &sj,
        trigger_reactor_expr: &trigger_reactor_expr,
        legacy_acc_names_expr: &legacy_acc_names_expr,
        legacy_reaction_mode_expr: &legacy_reaction_mode_expr,
        graph_data_json_lit: &graph_data_json_lit,
        terminal_node_names: &terminal_node_names,
    };
    let (compiled_fn_body, ctor_body) = if is_triggerless {
        emit.triggerless(&cloacina_root, &cg_runtime_root, is_cloacina_crate_early)
    } else if is_cloacina_crate_early {
        emit.triggered_in_cloacina(&input_interface_via_workflow)
    } else {
        emit.triggered_external(&input_interface_via_cloacina, &input_interface_via_workflow)
    };

    // Compile-time graph handle: a unit struct that implements `Graph`.
    // Other macros (notably `#[task(invokes = computation_graph(H))]`)
    // reference graphs by type path through this handle so trigger-less-ness
    // and the registered name can be const-checked at expansion time.
    let handle_ident = format_ident!("__CGHandle_{}", mod_name);
    // For trigger-less graphs, additionally implement `TriggerlessGraph` so
    // `#[task(invokes = computation_graph(H))]` can reach the compiled fn +
    // terminal-name routing through a single trait. Reactor-triggered graphs
    // intentionally do not implement this trait — that's the compile-time
    // gate keeping tasks from invoking them.
    let triggerless_graph_impl = if is_triggerless {
        // CLOACINA-T-0552: TriggerlessGraph trait + types relocated to
        // cloacina-workflow-plugin. Cfg-gated path resolution per the same
        // pattern as the inventory submissions above.
        crate::build_mode_scope(quote! {
            #[cfg(not(feature = "packaged"))]
            impl ::cloacina::cloacina_workflow_plugin::TriggerlessGraph for #handle_ident {
                fn compiled_fn() -> ::cloacina::cloacina_workflow_plugin::TriggerlessGraphFn {
                    ::std::sync::Arc::new(|context: ::cloacina::cloacina_workflow::Context<#sj::Value>| {
                        Box::pin(async move { #compiled_fn_name(&context).await })
                    })
                }
                fn terminal_node_names() -> &'static [&'static str] {
                    &[#(#terminal_node_names),*]
                }
            }
            #[cfg(feature = "packaged")]
            impl ::cloacina_workflow_plugin::TriggerlessGraph for #handle_ident {
                fn compiled_fn() -> ::cloacina_workflow_plugin::TriggerlessGraphFn {
                    ::std::sync::Arc::new(|context: ::cloacina_workflow::Context<#sj::Value>| {
                        Box::pin(async move { #compiled_fn_name(&context).await })
                    })
                }
                fn terminal_node_names() -> &'static [&'static str] {
                    &[#(#terminal_node_names),*]
                }
            }
        })
    } else {
        proc_macro2::TokenStream::new()
    };
    let graph_handle_decl = quote! {
        #[doc(hidden)]
        #[allow(non_camel_case_types)]
        pub struct #handle_ident;

        impl #cg_path::Graph for #handle_ident {
            const NAME: &'static str = #mod_name_str;
            const IS_TRIGGERLESS: bool = #is_triggerless;
        }

        #triggerless_graph_impl
    };

    Ok(quote! {
        #(#mod_attrs)*
        #vis mod #mod_name {
            #(#content)*
        }

        #compiled_fn_body

        // Split form: trigger-reactor type alias (for FFI scoping) +
        // const-eval check that the graph's entry accumulators are a
        // subset of the referenced reactor's ACCUMULATORS. Empty for
        // trigger-less.
        #type_binding_check

        // Compile-time handle struct + Graph trait impl
        #graph_handle_decl

        // Inventory registration. COLLIERY-I-0101 / T-C: gated only on
        // `cfg(not(feature = "packaged"))` for now — the
        // ComputationGraphEntry inventory submission needs to happen in
        // packaged mode too once paths are migrated; see follow-up.
        #ctor_body
    })
}

/// The trigger-form fragments of a graph: the `accumulator_names`, the
/// `reaction_mode` and the `trigger_reactor` of its registration, and the
/// type binding check. The check is empty for both forms now.
fn trigger_fragments(
    trigger: &TriggerSpec,
) -> (TokenStream, TokenStream, TokenStream, TokenStream) {
    match trigger {
        TriggerSpec::ByReactor(reactor_name) => {
            // COLLIERY-I-0101 / T-A: reactor reference is a string name. Compile-time
            // accumulator-subset / reaction-mode lookups via `<TypePath as
            // Reactor>::ACCUMULATORS` are gone — the binding is resolved at
            // load time by the reconciler's runtime contract validator.
            let reactor_name_lit = reactor_name.clone();

            let legacy_accs = quote! { Vec::<String>::new() };
            let legacy_mode = quote! { "when_any".to_string() };
            let trigger_reactor = quote! { Some(#reactor_name_lit.to_string()) };

            (
                legacy_accs,
                legacy_mode,
                trigger_reactor,
                proc_macro2::TokenStream::new(),
            )
        }
        TriggerSpec::None => {
            let legacy_accs = quote! { Vec::<String>::new() };
            let legacy_mode = quote! { "none".to_string() };
            let trigger_reactor = quote! { None::<String> };
            (
                legacy_accs,
                legacy_mode,
                trigger_reactor,
                proc_macro2::TokenStream::new(),
            )
        }
    }
}

/// The parts of the output of `generate` that each form of the compiled
/// function and of its inventory submission uses.
struct Emit<'a> {
    vis: &'a syn::Visibility,
    mod_name: &'a Ident,
    mod_name_str: &'a str,
    compiled_fn_name: &'a Ident,
    routing_use_stmts: &'a [TokenStream],
    compiled_fn: &'a TokenStream,
    sj: &'a TokenStream,
    trigger_reactor_expr: &'a TokenStream,
    legacy_acc_names_expr: &'a TokenStream,
    legacy_reaction_mode_expr: &'a TokenStream,
    graph_data_json_lit: &'a proc_macro2::Literal,
    terminal_node_names: &'a [String],
}

impl Emit<'_> {
    /// The compiled function and the submission of a trigger-less graph.
    fn triggerless(
        &self,
        cloacina_root: &TokenStream,
        cg_runtime_root: &TokenStream,
        is_cloacina_crate_early: bool,
    ) -> (TokenStream, TokenStream) {
        let Emit {
            vis,
            mod_name,
            mod_name_str,
            compiled_fn_name,
            routing_use_stmts,
            compiled_fn,
            sj,
            terminal_node_names,
            ..
        } = self;
        // Trigger-less form: the compiled fn takes a workflow `Context<Value>`
        // and the runtime registration goes into `TriggerlessGraphEntry`.
        //
        // CLOACINA-T-0897: the parameter is emitted for each build mode because
        // its crate path differs per build mode — packaged cdylibs
        // have `cloacina-workflow`/`cloacina-computation-graph` as direct
        // deps but NOT the `cloacina` umbrella; embedded library users have
        // only `cloacina`. The previous single emission hardcoded the
        // umbrella path, so a trigger-less graph never compiled in a
        // packaged crate.
        let fn_body = if is_cloacina_crate_early {
            quote! {
                #vis async fn #compiled_fn_name(
                    context: &#cloacina_root::Context<#sj::Value>,
                ) -> #cg_runtime_root::GraphResult {
                    #[allow(unused_imports)]
                    use #mod_name::*;
                    #(#routing_use_stmts)*
                    #compiled_fn
                }
            }
        } else {
            quote! {
                #[allow(unexpected_cfgs)]
                #vis async fn #compiled_fn_name(
                    #[cfg(not(feature = "packaged"))]
                    context: &::cloacina::cloacina_workflow::Context<#sj::Value>,
                    #[cfg(feature = "packaged")]
                    context: &::cloacina_workflow::Context<#sj::Value>,
                ) -> ::cloacina_computation_graph::GraphResult {
                    #[allow(unused_imports)]
                    use #mod_name::*;
                    #(#routing_use_stmts)*
                    #compiled_fn
                }
            }
        };
        let ctor = crate::build_mode_scope(quote! {
            // CLOACINA-T-0552: TriggerlessGraphEntry submission un-gated for both
            // packaged and embedded modes (was previously embedded-only).
            // Cfg-gated paths so the submission resolves through `cloacina`
            // in library mode and `cloacina-workflow-plugin` direct in
            // packaged mode (COLLIERY-I-0102 follow-up).
            #[cfg(not(feature = "packaged"))]
            ::cloacina::cloacina_workflow_plugin::inventory::submit! {
                ::cloacina::cloacina_workflow_plugin::TriggerlessGraphEntry {
                    name: #mod_name_str,
                    constructor: || ::cloacina::cloacina_workflow_plugin::TriggerlessGraphRegistration {
                        name: #mod_name_str.to_string(),
                        graph_fn: ::std::sync::Arc::new(|context: ::cloacina::cloacina_workflow::Context<#sj::Value>| {
                            Box::pin(async move {
                                #compiled_fn_name(&context).await
                            })
                        }),
                        terminal_node_names: vec![#(#terminal_node_names.to_string()),*],
                    },
                }
            }
            #[cfg(feature = "packaged")]
            ::cloacina_workflow_plugin::inventory::submit! {
                ::cloacina_workflow_plugin::TriggerlessGraphEntry {
                    name: #mod_name_str,
                    constructor: || ::cloacina_workflow_plugin::TriggerlessGraphRegistration {
                        name: #mod_name_str.to_string(),
                        graph_fn: ::std::sync::Arc::new(|context: ::cloacina_workflow::Context<#sj::Value>| {
                            Box::pin(async move {
                                #compiled_fn_name(&context).await
                            })
                        }),
                        terminal_node_names: vec![#(#terminal_node_names.to_string()),*],
                    },
                }
            }
        });
        (fn_body, ctor)
    }

    /// The compiled function and the submission of a triggered graph inside
    /// the `cloacina` crate.
    fn triggered_in_cloacina(
        &self,
        input_interface_via_workflow: &TokenStream,
    ) -> (TokenStream, TokenStream) {
        let Emit {
            vis,
            mod_name,
            mod_name_str,
            compiled_fn_name,
            routing_use_stmts,
            compiled_fn,
            trigger_reactor_expr,
            legacy_acc_names_expr,
            legacy_reaction_mode_expr,
            graph_data_json_lit,
            ..
        } = self;
        // Triggered (split) form, inside cloacina crate.
        let fn_body = quote! {
            #vis async fn #compiled_fn_name(
                cache: &crate::computation_graph::InputCache,
            ) -> crate::computation_graph::GraphResult {
                #[allow(unused_imports)]
                use #mod_name::*;
                #(#routing_use_stmts)*
                #compiled_fn
            }
        };
        let ctor = quote! {
            // COLLIERY-I-0101 / T-C: ComputationGraphEntry submission emits in both
            // packaged and embedded modes so the unified
            // `cloacina::package!()` shell can walk it. (Inside cloacina.)
            cloacina_workflow_plugin::inventory::submit! {
                cloacina_workflow_plugin::ComputationGraphEntry {
                    name: #mod_name_str,
                    constructor: || cloacina_computation_graph::ComputationGraphRegistration {
                        graph_fn: std::sync::Arc::new(|cache: cloacina_computation_graph::InputCache| {
                            Box::pin(async move {
                                #compiled_fn_name(&cache).await
                            })
                        }),
                        trigger_reactor: #trigger_reactor_expr,
                        accumulator_names: #legacy_acc_names_expr,
                        reaction_mode: #legacy_reaction_mode_expr,
                    },
                    graph_data_json: #graph_data_json_lit,
                    input_interface: #input_interface_via_workflow,
                }
            }
        };
        (fn_body, ctor)
    }

    /// The compiled function and the submission of a triggered graph in an
    /// external crate.
    fn triggered_external(
        &self,
        input_interface_via_cloacina: &TokenStream,
        input_interface_via_workflow: &TokenStream,
    ) -> (TokenStream, TokenStream) {
        let Emit {
            vis,
            mod_name,
            mod_name_str,
            compiled_fn_name,
            routing_use_stmts,
            compiled_fn,
            trigger_reactor_expr,
            legacy_acc_names_expr,
            legacy_reaction_mode_expr,
            graph_data_json_lit,
            ..
        } = self;
        // Triggered (split) form, external crate.
        let fn_body = quote! {
            #vis async fn #compiled_fn_name(
                cache: &cloacina_computation_graph::InputCache,
            ) -> cloacina_computation_graph::GraphResult {
                #[allow(unused_imports)]
                use #mod_name::*;
                #(#routing_use_stmts)*
                #compiled_fn
            }
        };
        let ctor = crate::build_mode_scope(quote! {
            // COLLIERY-I-0101 / T-C: ComputationGraphEntry submission emits in both
            // packaged and embedded modes (external crate path). Cfg-gated
            // so library users (only have `cloacina`) and packaged cdylibs
            // (have `cloacina-workflow-plugin` direct) both resolve.
            #[cfg(not(feature = "packaged"))]
            ::cloacina::cloacina_workflow_plugin::inventory::submit! {
                ::cloacina::cloacina_workflow_plugin::ComputationGraphEntry {
                    name: #mod_name_str,
                    constructor: || cloacina_computation_graph::ComputationGraphRegistration {
                        graph_fn: std::sync::Arc::new(|cache: cloacina_computation_graph::InputCache| {
                            Box::pin(async move {
                                #compiled_fn_name(&cache).await
                            })
                        }),
                        trigger_reactor: #trigger_reactor_expr,
                        accumulator_names: #legacy_acc_names_expr,
                        reaction_mode: #legacy_reaction_mode_expr,
                    },
                    graph_data_json: #graph_data_json_lit,
                    input_interface: #input_interface_via_cloacina,
                }
            }
            #[cfg(feature = "packaged")]
            ::cloacina_workflow_plugin::inventory::submit! {
                ::cloacina_workflow_plugin::ComputationGraphEntry {
                    name: #mod_name_str,
                    constructor: || cloacina_computation_graph::ComputationGraphRegistration {
                        graph_fn: std::sync::Arc::new(|cache: cloacina_computation_graph::InputCache| {
                            Box::pin(async move {
                                #compiled_fn_name(&cache).await
                            })
                        }),
                        trigger_reactor: #trigger_reactor_expr,
                        accumulator_names: #legacy_acc_names_expr,
                        reaction_mode: #legacy_reaction_mode_expr,
                    },
                    graph_data_json: #graph_data_json_lit,
                    input_interface: #input_interface_via_workflow,
                }
            }
        });
        (fn_body, ctor)
    }
}

/// Get the named async functions of a module.
fn extract_functions(module: &ItemMod) -> syn::Result<HashMap<String, ItemFn>> {
    let mut functions = HashMap::new();

    if let Some((_, items)) = &module.content {
        for item in items {
            if let syn::Item::Fn(func) = item {
                let name = func.sig.ident.to_string();
                functions.insert(name, func.clone());
            }
        }
    } else {
        return Err(syn::Error::new(
            module.ident.span(),
            "computation_graph module must have inline content (use `mod name { ... }`, not `mod name;`)",
        ));
    }

    Ok(functions)
}

/// COLLIERY-I-0127 (CLOACINA-T-0758): map each cache source (accumulator name) to its
/// boundary type. The type comes from the parameter with the same name in
/// the node function that reads the source. The first declaration wins. The
/// map skips a source with no typed parameter of that name; at emission, it
/// gets a permissive schema (the probe fallback). The loop follows a stable
/// order (`sorted_nodes`), so the order of the emitted slots does not change.
fn extract_source_boundary_types(
    ir: &GraphIR,
    functions: &HashMap<String, ItemFn>,
) -> Vec<(String, syn::Type)> {
    let mut out: Vec<(String, syn::Type)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for node_name in &ir.sorted_nodes {
        let node = match ir.get_node(node_name) {
            Some(n) => n,
            None => continue,
        };
        let func = match functions.get(node_name) {
            Some(f) => f,
            None => continue,
        };
        for input in &node.cache_inputs {
            if !seen.insert(input.clone()) {
                continue;
            }
            if let Some(ty) = param_type_by_name(func, input) {
                out.push((input.clone(), boundary_inner_type(&ty)));
            }
        }
    }
    out
}

/// Find a function parameter by its binding name, and return its declared type.
fn param_type_by_name(func: &ItemFn, name: &str) -> Option<syn::Type> {
    for arg in &func.sig.inputs {
        if let syn::FnArg::Typed(pt) = arg
            && let syn::Pat::Ident(pi) = &*pt.pat
            && pi.ident == name
        {
            return Some((*pt.ty).clone());
        }
    }
    None
}

/// Remove `Option<…>` and references to get the boundary value type
/// (`Option<&AlphaIn>` → `AlphaIn`).
fn boundary_inner_type(ty: &syn::Type) -> syn::Type {
    match ty {
        syn::Type::Reference(r) => boundary_inner_type(&r.elem),
        syn::Type::Path(p) => {
            if let Some(seg) = p.path.segments.last()
                && seg.ident == "Option"
                && let syn::PathArguments::AngleBracketed(args) = &seg.arguments
                && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
            {
                return boundary_inner_type(inner);
            }
            ty.clone()
        }
        _ => ty.clone(),
    }
}

/// Build the `input_interface: fn() -> String` token stream for a
/// `ComputationGraphEntry`. `prefix` is the path to the `input_interface`
/// helpers, which changes with the build mode. Each source becomes an
/// optional `InputSlot`. The opt-in `SchemaProbe` gives its schema. The
/// schema has a type if the boundary derives `JsonSchema`, and is `{}` if not.
/// With no sources, the function is `|| "[]"`.
fn build_input_interface_fn(sources: &[(String, syn::Type)], prefix: &TokenStream) -> TokenStream {
    if sources.is_empty() {
        return quote! { || ::std::string::String::from("[]") };
    }
    let slot_exprs = sources.iter().map(|(name, ty)| {
        quote! {
            #prefix::InputSlot::optional(
                #name,
                {
                    #[allow(unused_imports)]
                    use #prefix::{ProbeFallback as _, ProbeTyped as _};
                    (&#prefix::SchemaProbe::<#ty>::new()).probe_input_schema()
                },
                ::std::option::Option::None,
            )
        }
    });
    quote! {
        || {
            let slots: ::std::vec::Vec<#prefix::InputSlot> = ::std::vec![ #(#slot_exprs),* ];
            #prefix::slots_to_json(&slots)
        }
    }
}

/// True if a function has the `#[node(blocking)]` attribute.
fn has_blocking_attr(func: &ItemFn) -> bool {
    func.attrs.iter().any(|attr| {
        if attr.path().is_ident("node")
            && let Ok(meta) = attr.parse_args::<Ident>()
        {
            return meta == "blocking";
        }
        false
    })
}

/// Generate the body of the compiled async function.
///
/// The nodes outside each route come first, in topological order. Then comes
/// one `match` for each routing node, with the nodes of each route in its arm.
fn generate_compiled_function(
    ir: &GraphIR,
    blocking_nodes: &HashSet<String>,
    is_cloacina_crate: bool,
    is_triggerless: bool,
) -> syn::Result<TokenStream> {
    let sj = sj_path(is_cloacina_crate);
    let entry_nodes = ir.entry_nodes();

    if entry_nodes.is_empty() {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "computation graph has no entry nodes (all nodes have incoming edges — possible cycle)",
        ));
    }

    // Generate cache reads for all accumulator inputs. Trigger-less graphs
    // have no cache, so the block is empty.
    let cache_reads = if is_triggerless {
        TokenStream::new()
    } else {
        generate_cache_reads(ir, is_cloacina_crate)
    };

    let exec_stmts = Execution {
        ir,
        places: place_nodes(ir)?,
        blocking_nodes,
        is_cloacina_crate,
        is_triggerless,
    }
    .nodes_at(&[]);

    // CLOACINA-T-1263: each output carries the name of the terminal that
    // gave it, so a routing graph's output is not matched to a name by its
    // position.
    let graph_result_completed = if is_cloacina_crate {
        quote! { crate::computation_graph::GraphResult::completed_with_names(__terminal_results, __terminal_results_json, __terminal_result_names) }
    } else {
        quote! { cloacina_computation_graph::GraphResult::completed_with_names(__terminal_results, __terminal_results_json, __terminal_result_names) }
    };

    Ok(quote! {
        let mut __terminal_results: Vec<Box<dyn std::any::Any + Send>> = Vec::new();
        let mut __terminal_results_json: Vec<#sj::Value> = Vec::new();
        let mut __terminal_result_names: Vec<String> = Vec::new();
        #cache_reads
        #exec_stmts
        #graph_result_completed
    })
}

/// Generate the `let` bindings that read the cache.
///
/// CLOACINA-T-1212: an input in the cache that does not deserialize to the
/// type its node takes fails the traversal with
/// `GraphError::Deserialization`, which names the input. A missing input
/// stays `None`.
fn generate_cache_reads(ir: &GraphIR, is_cloacina_crate: bool) -> TokenStream {
    let cg_root = if is_cloacina_crate {
        quote! { crate::computation_graph }
    } else {
        quote! { cloacina_computation_graph }
    };
    let mut reads = Vec::new();
    let mut seen_inputs: HashSet<String> = HashSet::new();

    for node in ir.nodes.values() {
        for input in &node.cache_inputs {
            if seen_inputs.insert(input.clone()) {
                let var_name = format_ident!("__cache_{}", input);
                let input_str = input.as_str();
                reads.push(quote! {
                    let #var_name = match cache.get(#input_str) {
                        ::std::option::Option::Some(::std::result::Result::Err(e)) => {
                            return #cg_root::GraphResult::error(
                                #cg_root::GraphError::Deserialization(format!(
                                    "cache input '{}' does not have the type its node takes: {}",
                                    #input_str, e
                                )),
                            );
                        }
                        other => other,
                    };
                });
            }
        }
    }

    quote! { #(#reads)* }
}

/// One arm of the `match` on a routing node.
#[derive(Clone, PartialEq)]
struct Route {
    /// The routing node.
    node: String,
    variant: String,
}

/// The place of each node in the generated code: the routes that must run
/// before it, the outer route first. No route is the top level.
///
/// A node goes in the deepest route of its upstream nodes, where each other
/// upstream value is in scope. A node that needs values of two routes has no
/// such place, because the traversal runs one of them only: this is an error
/// (CLOACINA-T-1592).
fn place_nodes(ir: &GraphIR) -> syn::Result<HashMap<String, Vec<Route>>> {
    let mut places: HashMap<String, Vec<Route>> = HashMap::new();
    for name in &ir.sorted_nodes {
        let mut place: Vec<Route> = Vec::new();
        let mut giver = "";
        for incoming in &ir.nodes[name].edges_in {
            let mut from = places[&incoming.from].clone();
            if let Some(variant) = &incoming.variant {
                from.push(Route {
                    node: incoming.from.clone(),
                    variant: variant.clone(),
                });
            }
            if let Some((a, b)) = place.iter().zip(&from).find(|(a, b)| a != b) {
                return Err(syn::Error::new(
                    proc_macro2::Span::call_site(),
                    format!(
                        "node '{name}' joins two routes: '{giver}' on the route '{}' of '{}', \
                         and '{}' on the route '{}' of '{}'. A traversal does not run the two \
                         routes together, so '{name}' has no value for one of them. Put a \
                         different node after each route.",
                        a.variant, a.node, incoming.from, b.variant, b.node
                    ),
                ));
            }
            if from.len() > place.len() {
                place = from;
                giver = &incoming.from;
            }
        }
        places.insert(name.clone(), place);
    }
    Ok(places)
}

/// What the code generation of the nodes needs.
struct Execution<'a> {
    ir: &'a GraphIR,
    places: HashMap<String, Vec<Route>>,
    blocking_nodes: &'a HashSet<String>,
    is_cloacina_crate: bool,
    is_triggerless: bool,
}

impl Execution<'_> {
    /// Generate the code of the nodes at one place, and of the routes in it.
    ///
    /// The nodes come before each `match`: a node of a route can need the
    /// value of each of them.
    fn nodes_at(&self, place: &[Route]) -> TokenStream {
        let nodes: Vec<&IrNode> = self
            .ir
            .sorted_nodes
            .iter()
            .filter(|name| self.places[*name] == place)
            .map(|name| &self.ir.nodes[name])
            .collect();
        let calls = nodes.iter().map(|node| self.node(node));
        let matches = nodes.iter().flat_map(|node| {
            node.edges_out.iter().filter_map(|edge| match edge {
                IrEdge::Routing { variants } => Some(self.routes(node, variants, place)),
                IrEdge::Linear { .. } => None,
            })
        });
        quote! {
            #(#calls)*
            #(#matches)*
        }
    }

    /// Generate the `match` on the value of a routing node.
    fn routes(
        &self,
        node: &IrNode,
        variants: &[super::graph_ir::GraphRoutingVariant],
        place: &[Route],
    ) -> TokenStream {
        let result_var = format_ident!("__result_{}", node.name);
        let arms = variants.iter().map(|variant| {
            let variant_ident = format_ident!("{}", variant.variant_name);
            let variant_var = format_ident!(
                "__variant_{}_{}_{}",
                node.name,
                variant.variant_name,
                variant.target
            );
            let mut inside = place.to_vec();
            inside.push(Route {
                node: node.name.clone(),
                variant: variant.variant_name.clone(),
            });
            let downstream = self.nodes_at(&inside);
            quote! {
                #variant_ident(#variant_var) => {
                    #downstream
                }
            }
        });
        quote! {
            match #result_var {
                #(#arms)*
            }
        }
    }

    /// Generate the call of one node. A terminal node also gives its result
    /// to the graph.
    fn node(&self, node: &IrNode) -> TokenStream {
        let Execution {
            blocking_nodes,
            is_cloacina_crate,
            is_triggerless,
            ..
        } = *self;
        let sj = sj_path(is_cloacina_crate);
        let fn_ident = format_ident!("{}", node.name);
        let result_var = format_ident!("__result_{}", node.name);
        let is_blocking = blocking_nodes.contains(&node.name);

        // Build the argument list for the function call
        let args = generate_call_args(node, is_triggerless);

        // Generate the function call (with optional spawn_blocking)
        let call = if is_blocking {
            let graph_error_path = if is_cloacina_crate {
                quote! { crate::computation_graph::GraphError::NodeExecution }
            } else {
                quote! { cloacina_computation_graph::GraphError::NodeExecution }
            };
            quote! {
                let #result_var = tokio::task::spawn_blocking(move || {
                    tokio::runtime::Handle::current().block_on(async {
                        #fn_ident(#args).await
                    })
                }).await.map_err(|e| #graph_error_path(
                    format!("blocking node '{}' panicked: {}", stringify!(#fn_ident), e)
                ))?;
            }
        } else {
            quote! {
                let #result_var = #fn_ident(#args).await;
            }
        };

        if !node.edges_out.is_empty() {
            return call;
        }

        // Terminal node — call and push result into __terminal_results.
        // For trigger-less graphs we serialize to `serde_json::Value` at the
        // terminal site so workflow tasks can route outputs back into the
        // context via a cheap downcast-to-Value (rather than relying on the
        // executor knowing every concrete terminal type).
        let node_name_str = node.name.to_string();
        let terminal_push = if is_triggerless {
            quote! {
                __terminal_result_names.push(#node_name_str.to_string());
                let __serialized: #sj::Value =
                    #sj::to_value(&#result_var).unwrap_or_else(|e| {
                        panic!(
                            "trigger-less graph terminal '{}' must produce a value \
                             that implements Serialize: {}",
                            #node_name_str, e
                        )
                    });
                __terminal_results
                    .push(Box::new(__serialized) as Box<dyn std::any::Any + Send>);
            }
        } else {
            // CLOACINA-T-0775: reactor-driven graphs keep the concrete terminal
            // value in `outputs` (so in-process consumers can downcast to the
            // real type) AND record a JSON copy in `outputs_json` for per-fire
            // observability. Serialize by reference first, then move the typed
            // value into the `Any` vec. Fall back to Null rather than panicking
            // if the terminal isn't Serialize — JSON capture is observability,
            // not a routed result.
            quote! {
                __terminal_result_names.push(#node_name_str.to_string());
                let __serialized: #sj::Value =
                    #sj::to_value(&#result_var).unwrap_or(#sj::Value::Null);
                __terminal_results_json.push(__serialized);
                __terminal_results
                    .push(Box::new(#result_var) as Box<dyn std::any::Any + Send>);
            }
        };
        quote! {
            #call
            #terminal_push
        }
    }
}

/// Generate the argument list for a node function call.
fn generate_call_args(node: &IrNode, is_triggerless: bool) -> TokenStream {
    let mut args = Vec::new();

    // Trigger-less entry nodes receive the workflow context directly.
    // Identified by having no incoming edges (and, by trigger-less invariant,
    // no cache inputs either).
    if is_triggerless && node.edges_in.is_empty() {
        args.push(quote! { context });
    }

    // Cache inputs first (accumulator data)
    for input in &node.cache_inputs {
        let var_name = format_ident!("__cache_{}", input);
        args.push(quote! { #var_name.as_ref().map(|r| r.as_ref().ok()).flatten() });
    }

    // Incoming edge data (upstream node outputs)
    for incoming in &node.edges_in {
        let from_var = format_ident!("__result_{}", incoming.from);
        // If this comes from a routing variant, the variable is already the unwrapped variant value
        if let Some(variant) = &incoming.variant {
            let variant_var =
                format_ident!("__variant_{}_{}_{}", incoming.from, variant, node.name);
            args.push(quote! { &#variant_var });
        } else {
            args.push(quote! { &#from_var });
        }
    }

    quote! { #(#args),* }
}

/// Generate `use ModName::ReturnType::*;` for the routing nodes. Thus the
/// enum variant patterns of the match arms resolve.
fn generate_routing_use_stmts(
    ir: &GraphIR,
    functions: &HashMap<String, ItemFn>,
    mod_name: &Ident,
) -> Vec<TokenStream> {
    let mut stmts = Vec::new();

    for node in ir.nodes.values() {
        let has_routing = node
            .edges_out
            .iter()
            .any(|e| matches!(e, IrEdge::Routing { .. }));
        if !has_routing {
            continue;
        }

        if let Some(func) = functions.get(&node.name) {
            // Extract the return type and generate `use mod_name::ReturnType::*;`
            if let syn::ReturnType::Type(_, ty) = &func.sig.output {
                stmts.push(quote! {
                    #[allow(unused_imports)]
                    use #mod_name::#ty::*;
                });
            }
        }
    }

    stmts
}

/// Serialize the nodes and edges of the graph IR to compact JSON for
/// `ComputationGraphEntry.graph_data_json` (CLOACINA-T-0673). The API and the
/// UI use it to draw the DAG of the graph.
/// The shape: `{"nodes":[{"id","inputs":[..]}],"edges":[{"from","to","label":null|"Variant"}]}`.
/// A linear edge has `label: null`, and a routing edge has the variant name.
/// The node order is the topological order of the IR.
pub(super) fn graph_topology_json(ir: &GraphIR) -> String {
    use serde_json::{Value, json};

    let nodes: Vec<Value> = ir
        .sorted_nodes
        .iter()
        .filter_map(|n| ir.nodes.get(n))
        .map(|node| json!({ "id": node.name, "inputs": node.cache_inputs }))
        .collect();

    let mut edges: Vec<Value> = Vec::new();
    for name in &ir.sorted_nodes {
        if let Some(node) = ir.nodes.get(name) {
            for edge in &node.edges_out {
                match edge {
                    IrEdge::Linear { target } => edges.push(json!({
                        "from": node.name,
                        "to": target,
                        "label": Value::Null,
                    })),
                    IrEdge::Routing { variants } => {
                        for v in variants {
                            edges.push(json!({
                                "from": node.name,
                                "to": v.target,
                                "label": v.variant_name,
                            }));
                        }
                    }
                }
            }
        }
    }

    serde_json::to_string(&json!({ "nodes": nodes, "edges": edges })).unwrap_or_default()
}

#[cfg(test)]
mod topology_tests {
    //! Tests of the topology emission (CLOACINA-T-0673). The macro must serialize
    //! the nodes and edges of the `GraphIR` into the JSON that the API and the
    //! UI draw as a DAG.
    use super::super::graph_ir::GraphRoutingVariant;
    use super::{GraphIR, IrEdge, IrNode, TriggerSpec, graph_topology_json};
    use std::collections::HashMap;

    fn node(name: &str, inputs: &[&str], edges: Vec<IrEdge>, terminal: bool) -> IrNode {
        IrNode {
            name: name.to_string(),
            cache_inputs: inputs.iter().map(|s| s.to_string()).collect(),
            edges_out: edges,
            edges_in: vec![],
            is_terminal: terminal,
        }
    }

    #[test]
    fn emits_linear_nodes_and_edges() {
        // compute(alpha) -> output
        let mut nodes = HashMap::new();
        nodes.insert(
            "compute".to_string(),
            node(
                "compute",
                &["alpha"],
                vec![IrEdge::Linear {
                    target: "output".to_string(),
                }],
                false,
            ),
        );
        nodes.insert("output".to_string(), node("output", &[], vec![], true));
        let ir = GraphIR {
            trigger: TriggerSpec::ByReactor("rx".to_string()),
            sorted_nodes: vec!["compute".to_string(), "output".to_string()],
            nodes,
        };

        let v: serde_json::Value = serde_json::from_str(&graph_topology_json(&ir)).unwrap();
        let ns = v["nodes"].as_array().unwrap();
        assert_eq!(ns.len(), 2);
        assert_eq!(ns[0]["id"], "compute");
        assert_eq!(ns[0]["inputs"][0], "alpha");
        let es = v["edges"].as_array().unwrap();
        assert_eq!(es.len(), 1);
        assert_eq!(es[0]["from"], "compute");
        assert_eq!(es[0]["to"], "output");
        assert!(es[0]["label"].is_null(), "linear edges have a null label");
    }

    #[test]
    fn emits_routing_variant_labels() {
        // decision(alpha) => { Trade -> handler, NoAction -> audit }
        let mut nodes = HashMap::new();
        nodes.insert(
            "decision".to_string(),
            node(
                "decision",
                &["alpha"],
                vec![IrEdge::Routing {
                    variants: vec![
                        GraphRoutingVariant {
                            variant_name: "Trade".to_string(),
                            target: "handler".to_string(),
                        },
                        GraphRoutingVariant {
                            variant_name: "NoAction".to_string(),
                            target: "audit".to_string(),
                        },
                    ],
                }],
                false,
            ),
        );
        nodes.insert("handler".to_string(), node("handler", &[], vec![], true));
        nodes.insert("audit".to_string(), node("audit", &[], vec![], true));
        let ir = GraphIR {
            trigger: TriggerSpec::ByReactor("rx".to_string()),
            sorted_nodes: vec![
                "decision".to_string(),
                "handler".to_string(),
                "audit".to_string(),
            ],
            nodes,
        };

        let v: serde_json::Value = serde_json::from_str(&graph_topology_json(&ir)).unwrap();
        let es = v["edges"].as_array().unwrap();
        assert_eq!(es.len(), 2, "one edge per routing variant");
        let labels: Vec<&str> = es.iter().map(|e| e["label"].as_str().unwrap()).collect();
        assert!(
            labels.contains(&"Trade") && labels.contains(&"NoAction"),
            "{es:?}"
        );
    }
}

#[cfg(test)]
mod check_tests {
    //! The checks of `generate` on the graph and the functions of the module
    //! (CLOACINA-T-1556).
    use super::super::graph_ir::IncomingEdge;
    use super::{GraphIR, IrEdge, IrNode, TriggerSpec, generate};
    use std::collections::HashMap;
    use syn::ItemMod;

    /// The graph `compute(alpha) -> output`.
    fn linear(trigger: TriggerSpec, compute_inputs: &[&str]) -> GraphIR {
        let mut nodes = HashMap::new();
        nodes.insert(
            "compute".to_string(),
            IrNode {
                name: "compute".to_string(),
                cache_inputs: compute_inputs.iter().map(|s| s.to_string()).collect(),
                edges_out: vec![IrEdge::Linear {
                    target: "output".to_string(),
                }],
                edges_in: vec![],
                is_terminal: false,
            },
        );
        nodes.insert(
            "output".to_string(),
            IrNode {
                name: "output".to_string(),
                cache_inputs: vec![],
                edges_out: vec![],
                edges_in: vec![IncomingEdge {
                    from: "compute".to_string(),
                    variant: None,
                }],
                is_terminal: true,
            },
        );
        GraphIR {
            trigger,
            sorted_nodes: vec!["compute".to_string(), "output".to_string()],
            nodes,
        }
    }

    fn module(src: &str) -> ItemMod {
        syn::parse_str(src).unwrap()
    }

    const BOTH: &str = "mod graph {
        pub async fn compute(alpha: Option<&f64>) -> f64 { alpha.copied().unwrap_or(0.0) }
        pub async fn output(value: &f64) -> f64 { *value }
    }";

    fn error(ir: &GraphIR, module: &ItemMod) -> String {
        generate(ir, module).unwrap_err().to_string()
    }

    #[test]
    fn a_node_with_no_function_is_refused() {
        let ir = linear(TriggerSpec::ByReactor("rx".to_string()), &["alpha"]);
        let only_compute =
            module("mod graph { pub async fn compute(alpha: Option<&f64>) -> f64 { 0.0 } }");
        assert!(
            error(&ir, &only_compute).contains(
                "node 'output' is referenced in the graph topology but no function with that name exists"
            )
        );
    }

    #[test]
    fn a_function_that_is_no_node_is_refused() {
        let ir = linear(TriggerSpec::ByReactor("rx".to_string()), &["alpha"]);
        let extra = module(
            "mod graph {
                pub async fn compute(alpha: Option<&f64>) -> f64 { 0.0 }
                pub async fn output(value: &f64) -> f64 { *value }
                pub async fn spare(value: &f64) -> f64 { *value }
            }",
        );
        assert!(
            error(&ir, &extra)
                .contains("function 'spare' exists in the module but is not referenced")
        );
    }

    #[test]
    fn a_trigger_less_graph_with_a_cache_input_is_refused() {
        let ir = linear(TriggerSpec::None, &["alpha"]);
        assert!(
            error(&ir, &module(BOTH))
                .contains("trigger-less computation graphs cannot declare cache inputs")
        );
    }

    #[test]
    fn a_graph_that_passes_the_checks_compiles() {
        let ir = linear(TriggerSpec::ByReactor("rx".to_string()), &["alpha"]);
        let out = generate(&ir, &module(BOTH)).unwrap().to_string();
        assert!(out.contains("graph_compiled"), "{out}");
        assert!(out.contains("__CGHandle_graph"), "{out}");
    }

    fn ir(graph: &str) -> GraphIR {
        let topology =
            syn::parse_str(&format!("trigger = reactor(\"rx\"), graph = {{ {graph} }}")).unwrap();
        GraphIR::from_parsed(topology).unwrap()
    }

    /// A module with a function for each name.
    fn functions(names: &[&str]) -> ItemMod {
        let functions: String = names
            .iter()
            .map(|name| format!("pub async fn {name}(v: &f64) -> Out {{ todo!() }}\n"))
            .collect();
        module(&format!("mod graph {{ {functions} }}"))
    }

    /// CLOACINA-T-1592: a chain after a route is inside the arm of the route.
    #[test]
    fn a_chain_after_a_route_target_runs_in_its_arm() {
        let ir = ir("decide(alpha) => { A -> x, B -> z }, x -> y");
        let out = generate(&ir, &functions(&["decide", "x", "y", "z"]))
            .unwrap()
            .to_string();
        let arm_a = out.find("A (__variant_decide_A_x)").expect("arm A");
        let arm_b = out.find("B (__variant_decide_B_z)").expect("arm B");
        let y = out.find("let __result_y = y (& __result_x)").expect("y");
        assert!(arm_a < y && y < arm_b, "{out}");
    }

    #[test]
    fn a_join_of_two_routes_is_refused_with_the_names_of_the_nodes() {
        let two_targets = ir("decide(alpha) => { A -> x, B -> z }, x -> y, z -> y");
        assert_eq!(
            error(&two_targets, &functions(&["decide", "x", "y", "z"])),
            "node 'y' joins two routes: 'x' on the route 'A' of 'decide', and 'z' on the route \
             'B' of 'decide'. A traversal does not run the two routes together, so 'y' has no \
             value for one of them. Put a different node after each route."
        );
        let one_target = ir("decide(alpha) => { A -> x, B -> x }");
        assert!(error(&one_target, &functions(&["decide", "x"])).contains(
            "'decide' on the route 'A' of 'decide', and 'decide' on the route 'B' of 'decide'"
        ));
        let two_routers = ir(
            "one(alpha) => { A -> x, B -> z }, two(alpha) => { C -> v, D -> w }, x -> y, v -> y",
        );
        assert!(
            error(
                &two_routers,
                &functions(&["one", "two", "x", "z", "v", "w", "y"])
            )
            .contains("node 'y' joins two routes")
        );
    }

    /// A node of a route can also use a node outside the routes, whatever the
    /// order of the names.
    #[test]
    fn a_node_outside_the_routes_runs_before_them() {
        let ir = ir("decide(alpha) => { A -> x, B -> z }, zeta(alpha) -> x");
        let out = generate(&ir, &functions(&["decide", "x", "z", "zeta"]))
            .unwrap()
            .to_string();
        let zeta = out.find("let __result_zeta").expect("zeta");
        let routes = out.find("match __result_decide").expect("match");
        assert!(zeta < routes, "{out}");
    }
}
