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

//! The `#[reactor]` attribute macro.
//!
//! Put it on a unit struct. The macro emits:
//! - The struct, unchanged.
//! - `impl cloacina_computation_graph::Reactor for <Struct> { ... }`, with the
//!   declared name, the accumulator list and the reaction mode as `const`s.
//! - An `inventory::submit!` of a `ReactorEntry`, so that the runtime
//!   registry finds the reactor at startup.
//!
//! ```rust,ignore
//! #[reactor(
//!     name = "risk_signals",
//!     accumulators = [alpha, beta],
//!     criteria = when_any(alpha, beta),
//! )]
//! pub struct RiskSignals;
//! ```

use proc_macro::TokenStream;
use proc_macro2::Span;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, Ident, ItemStruct, LitStr, Token, parse2};

/// The parsed arguments of `#[reactor(...)]`.
struct ReactorArgs {
    name: LitStr,
    accumulators: Vec<Ident>,
    criteria_mode: CriteriaMode,
    criteria_accumulators: Vec<Ident>,
    criteria_span: Span,
    /// CLOACINA-T-0830: the optional reference to a packaged reactor constructor.
    /// With `from` and `constructor`, the `evaluate` of the named WASM
    /// constructor decides when the reactor fires, not the built-in `criteria`.
    /// The computation graph scheduler resolves the constructor and installs it
    /// with `Reactor::with_evaluator`. At load, `config = { name = value }` binds
    /// by name, as the `constructor!(...)` consumer form of CLOACINA-T-0829 does.
    from: Option<LitStr>,
    constructor: Option<LitStr>,
    config: Vec<(String, Expr)>,
    /// CLOACINA-T-0834: `grants = { http=[..], tcp=[..], fs=[..], env=[..], secrets=[..] }`.
    /// These are the tenant capability grants of the reactor constructor, as
    /// raw `(kind, patterns)` pairs. The grammar is that of `constructor!(...)`.
    /// They are valid only with a `constructor` reference.
    grants: Vec<(String, Vec<String>)>,
    /// CLOACINA-T-0920: the optional `runtime = "wasm" | "native"` trust-tier pin,
    /// with the grammar and meaning of `constructor!(...)`. It is valid only
    /// with a `constructor` reference.
    runtime: Option<String>,
}

impl std::fmt::Debug for ReactorArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReactorArgs")
            .field("name", &self.name.value())
            .field(
                "accumulators",
                &self
                    .accumulators
                    .iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>(),
            )
            .field("criteria_mode", &self.criteria_mode)
            .field(
                "criteria_accumulators",
                &self
                    .criteria_accumulators
                    .iter()
                    .map(|i| i.to_string())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum CriteriaMode {
    WhenAny,
    WhenAll,
}

impl CriteriaMode {
    fn as_rust_variant(&self) -> proc_macro2::TokenStream {
        match self {
            CriteriaMode::WhenAny => quote! { WhenAny },
            CriteriaMode::WhenAll => quote! { WhenAll },
        }
    }
}

impl Parse for ReactorArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut name: Option<LitStr> = None;
        let mut accumulators: Option<Vec<Ident>> = None;
        let mut criteria: Option<(CriteriaMode, Vec<Ident>, Span)> = None;
        let mut from: Option<LitStr> = None;
        let mut constructor: Option<LitStr> = None;
        let mut config: Vec<(String, Expr)> = Vec::new();
        let mut grants: Vec<(String, Vec<String>)> = Vec::new();
        let mut runtime: Option<String> = None;

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;

            match key.to_string().as_str() {
                "name" => {
                    if name.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate 'name' field"));
                    }
                    let lit: LitStr = input.parse()?;
                    if lit.value().is_empty() {
                        return Err(syn::Error::new(
                            lit.span(),
                            "reactor 'name' cannot be empty",
                        ));
                    }
                    name = Some(lit);
                }
                "accumulators" => {
                    if accumulators.is_some() {
                        return Err(syn::Error::new(
                            key.span(),
                            "duplicate 'accumulators' field",
                        ));
                    }
                    let content;
                    syn::bracketed!(content in input);
                    let idents: Punctuated<Ident, Token![,]> =
                        content.parse_terminated(Ident::parse, Token![,])?;
                    let list: Vec<Ident> = idents.into_iter().collect();
                    if list.is_empty() {
                        return Err(syn::Error::new(
                            key.span(),
                            "reactor 'accumulators' list cannot be empty",
                        ));
                    }
                    // Reject duplicates
                    let mut seen = std::collections::HashSet::new();
                    for id in &list {
                        if !seen.insert(id.to_string()) {
                            return Err(syn::Error::new(
                                id.span(),
                                format!(
                                    "accumulator '{}' listed more than once in reactor declaration",
                                    id
                                ),
                            ));
                        }
                    }
                    accumulators = Some(list);
                }
                "criteria" => {
                    if criteria.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate 'criteria' field"));
                    }
                    let mode_ident: Ident = input.parse()?;
                    let mode_span = mode_ident.span();
                    let mode = match mode_ident.to_string().as_str() {
                        "when_any" => CriteriaMode::WhenAny,
                        "when_all" => CriteriaMode::WhenAll,
                        other => {
                            return Err(syn::Error::new(
                                mode_ident.span(),
                                format!(
                                    "unknown reaction mode '{}', expected 'when_any' or \
                                     'when_all'",
                                    other
                                ),
                            ));
                        }
                    };
                    // CLOACINA-T-0740: the accumulator list is OPTIONAL —
                    // `criteria = when_any` (or `when_any()`) means "all
                    // declared accumulators", killing the restatement the
                    // subset validation used to police. Explicit subsets
                    // still work.
                    let list: Vec<Ident> = if input.peek(syn::token::Paren) {
                        let paren;
                        syn::parenthesized!(paren in input);
                        let idents: Punctuated<Ident, Token![,]> =
                            paren.parse_terminated(Ident::parse, Token![,])?;
                        idents.into_iter().collect()
                    } else {
                        Vec::new()
                    };
                    criteria = Some((mode, list, mode_span));
                }
                "from" => {
                    if from.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate 'from' field"));
                    }
                    let lit: LitStr = input.parse()?;
                    if lit.value().is_empty() {
                        return Err(syn::Error::new(
                            lit.span(),
                            "reactor 'from' provider cannot be empty",
                        ));
                    }
                    from = Some(lit);
                }
                "constructor" => {
                    if constructor.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate 'constructor' field"));
                    }
                    let lit: LitStr = input.parse()?;
                    if lit.value().is_empty() {
                        return Err(syn::Error::new(
                            lit.span(),
                            "reactor 'constructor' name cannot be empty",
                        ));
                    }
                    constructor = Some(lit);
                }
                "config" => {
                    // `config = { key = expr, … }` — bound BY NAME at load.
                    let content;
                    syn::braced!(content in input);
                    while !content.is_empty() {
                        let ckey: Ident = content.parse()?;
                        content.parse::<Token![=]>()?;
                        let cval: Expr = content.parse()?;
                        config.push((ckey.to_string(), cval));
                        if !content.is_empty() {
                            content.parse::<Token![,]>()?;
                        }
                    }
                }
                "grants" => {
                    // CLOACINA-T-0834: same `grants = { kind=[..] }` grammar as
                    // `constructor!(...)`, shared verbatim for cross-surface parity.
                    grants = crate::workflow_attr::parse_grants_block(input)?;
                }
                "runtime" => {
                    // CLOACINA-T-0920: same `runtime = "wasm"|"native"` trust-tier pin
                    // as `constructor!(...)`, shared verbatim for cross-surface parity.
                    runtime = Some(crate::workflow_attr::parse_runtime_pin(input)?);
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown field '{}' in #[reactor(...)] — expected 'name', \
                             'accumulators', 'criteria', 'from', 'constructor', 'config', \
                             'grants', or 'runtime'",
                            other
                        ),
                    ));
                }
            }

            let _ = input.parse::<Token![,]>();
        }

        let name = name.ok_or_else(|| {
            syn::Error::new(
                Span::call_site(),
                "#[reactor] requires a 'name' field (e.g. name = \"risk_signals\")",
            )
        })?;
        let accumulators = accumulators.ok_or_else(|| {
            syn::Error::new(
                Span::call_site(),
                "#[reactor] requires an 'accumulators' field (e.g. accumulators = [alpha, beta])",
            )
        })?;
        let (criteria_mode, criteria_accumulators, criteria_span) = criteria.ok_or_else(|| {
            syn::Error::new(
                Span::call_site(),
                "#[reactor] requires a 'criteria' field (e.g. criteria = when_any(alpha, beta))",
            )
        })?;

        // CLOACINA-T-0740: an empty criteria list = ALL declared accumulators.
        let criteria_accumulators = if criteria_accumulators.is_empty() {
            accumulators.clone()
        } else {
            criteria_accumulators
        };

        // Validate: every criteria accumulator must be in the accumulators list.
        let acc_names: std::collections::HashSet<String> =
            accumulators.iter().map(|i| i.to_string()).collect();
        for ca in &criteria_accumulators {
            if !acc_names.contains(&ca.to_string()) {
                return Err(syn::Error::new(
                    ca.span(),
                    format!(
                        "criteria references accumulator '{}' which is not in the 'accumulators' \
                         list",
                        ca
                    ),
                ));
            }
        }

        // CLOACINA-T-0830: `from`/`constructor` are both-or-neither, and `config`
        // only makes sense when a constructor is named.
        if from.is_some() != constructor.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[reactor] reactor-constructor reference requires BOTH 'from' and \
                 'constructor' (e.g. from = \"acme/gate@0.1\", constructor = \"gate\")",
            ));
        }
        if constructor.is_none() && !config.is_empty() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[reactor] 'config' is only valid alongside a 'constructor' reference",
            ));
        }
        if constructor.is_none() && !grants.is_empty() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[reactor] 'grants' is only valid alongside a 'constructor' reference",
            ));
        }
        if constructor.is_none() && runtime.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[reactor] 'runtime' is only valid alongside a 'constructor' reference",
            ));
        }

        Ok(ReactorArgs {
            name,
            accumulators,
            criteria_mode,
            criteria_accumulators,
            criteria_span,
            from,
            constructor,
            config,
            grants,
            runtime,
        })
    }
}

pub fn reactor_attr(args: TokenStream, input: TokenStream) -> TokenStream {
    let args2 = proc_macro2::TokenStream::from(args);
    let input2 = proc_macro2::TokenStream::from(input);
    match reactor_impl(args2, input2) {
        Ok(output) => output.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

pub(crate) fn reactor_impl(
    args: proc_macro2::TokenStream,
    input: proc_macro2::TokenStream,
) -> syn::Result<proc_macro2::TokenStream> {
    let parsed: ReactorArgs = parse2(args)?;

    // Parse the target as a unit struct. Only unit structs are supported —
    // they give us a zero-size type path that the #[computation_graph] macro
    // can reference without forcing the user to construct an instance.
    let struct_item: ItemStruct = parse2(input)?;
    if !matches!(struct_item.fields, syn::Fields::Unit) {
        return Err(syn::Error::new_spanned(
            &struct_item,
            "#[reactor] must be applied to a unit struct (e.g. `pub struct Name;`)",
        ));
    }
    if !struct_item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &struct_item.generics,
            "#[reactor] structs cannot have generic parameters",
        ));
    }

    let struct_ident = &struct_item.ident;
    let struct_vis = &struct_item.vis;
    let struct_attrs = &struct_item.attrs;

    let reactor_name_lit = &parsed.name;
    let reactor_name_str = parsed.name.value();
    let accumulator_strs: Vec<String> = parsed.accumulators.iter().map(|i| i.to_string()).collect();
    let mode_variant = parsed.criteria_mode.as_rust_variant();
    let mode_str = match parsed.criteria_mode {
        CriteriaMode::WhenAny => "when_any",
        CriteriaMode::WhenAll => "when_all",
    };

    // Path prefix: both internal and external builds resolve through the
    // same absolute crate path now that cloacina re-exports it.
    let cg_path = quote! { ::cloacina_computation_graph };

    // COLLIERY-I-0101 / T-A: ReactorEntry lives in cloacina-workflow-plugin so
    // packaged cdylibs can collect entries at link time. We emit two
    // cfg-gated submissions below so library-mode users (only depend on
    // `cloacina`) can resolve via `::cloacina::cloacina_workflow_plugin::*`
    // and packaged cdylibs (slim crates with `cloacina-workflow-plugin`
    // direct) can resolve via `::cloacina_workflow_plugin::*`.
    let lib_inventory_path = quote! { ::cloacina::cloacina_workflow_plugin::inventory };
    let lib_reactor_entry_path = quote! { ::cloacina::cloacina_workflow_plugin::ReactorEntry };
    let pkg_inventory_path = quote! { ::cloacina_workflow_plugin::inventory };
    let pkg_reactor_entry_path = quote! { ::cloacina_workflow_plugin::ReactorEntry };

    // Sanity: suppress an unused warning on `criteria_span` — it's kept for
    // future diagnostics use.
    let _ = parsed.criteria_span;
    // CLOACINA-T-1189: the accumulators the criteria read. Empty when the
    // criteria name every accumulator, so a reactor whose criteria cover all
    // of them registers as before.
    let criteria_strs: Vec<String> = if parsed
        .accumulators
        .iter()
        .all(|a| parsed.criteria_accumulators.contains(a))
    {
        Vec::new()
    } else {
        parsed
            .criteria_accumulators
            .iter()
            .map(|i| i.to_string())
            .collect()
    };

    // CLOACINA-T-0830: build the optional reactor-constructor reference token for
    // the LIB (embedded) inventory submission. The scheduler resolves it against
    // the CLOACINA-T-0829 provider search path and installs the WASM `evaluate` as the
    // reactor's firing decider. Only emitted in lib mode — provider resolution is
    // an embedded-host concern (behind `constructors-wasm`), not a packaged-cdylib
    // one, so the packaged submission always carries `None`. `config` values are
    // lowered to `serde_json` literals and bound BY NAME at load (CLOACINA-T-0829).
    let lib_constructor_ref = match (&parsed.from, &parsed.constructor) {
        (Some(from_lit), Some(ctor_lit)) => {
            let cfg_pairs = parsed.config.iter().map(|(k, v)| {
                quote! { (#k.to_string(), ::cloacina::serde_json::json!(#v)) }
            });
            // CLOACINA-T-0834: carry the tenant grants as raw `(kind, patterns)` pairs
            // alongside config; the scheduler translates them to a fidius egress
            // policy + capability allow-list at load.
            let grant_pairs = parsed.grants.iter().map(|(kind, patterns)| {
                quote! {
                    (
                        #kind.to_string(),
                        ::std::vec![ #( #patterns.to_string() ),* ],
                    )
                }
            });
            // CLOACINA-T-0920: carry the optional trust-tier pin alongside grants. It
            // stays a `String` on the ref (rather than the contract crate's
            // `ProviderRuntime`) so `cloacina-computation-graph` keeps no dependency
            // on the constructor contract; the loader re-parses it fail-closed.
            let runtime_pin = match parsed.runtime.as_deref() {
                Some(lit) => quote! { ::std::option::Option::Some(#lit.to_string()) },
                None => quote! { ::std::option::Option::None },
            };
            quote! {
                ::std::option::Option::Some(#cg_path::ReactorConstructorRef {
                    from: #from_lit.to_string(),
                    constructor: #ctor_lit.to_string(),
                    config: ::std::vec![ #(#cfg_pairs),* ],
                    grants: ::std::vec![ #(#grant_pairs),* ],
                    runtime: #runtime_pin,
                })
            }
        }
        _ => quote! { ::std::option::Option::None },
    };

    // CLOACINA-T-1292: a packaged build carries the same reference. The
    // cdylib cannot load the member (it does not link the loader), so the
    // `package!()` shell projects the reference into `ReactorPackageMetadata`
    // and the host loads the member from the package's bundled providers. This
    // replaces the CLOACINA-T-1207 compile error. Config values go through the
    // plugin crate's `serde_json`, so the cdylib needs no direct dependency.
    let pkg_constructor_ref = match (&parsed.from, &parsed.constructor) {
        (Some(from_lit), Some(ctor_lit)) => {
            let cfg_pairs = parsed.config.iter().map(|(k, v)| {
                quote! {
                    (
                        #k.to_string(),
                        ::cloacina_workflow_plugin::serde_json::json!(#v),
                    )
                }
            });
            let grant_pairs = parsed.grants.iter().map(|(kind, patterns)| {
                quote! {
                    (
                        #kind.to_string(),
                        ::std::vec![ #( #patterns.to_string() ),* ],
                    )
                }
            });
            let runtime_pin = match parsed.runtime.as_deref() {
                Some(lit) => quote! { ::std::option::Option::Some(#lit.to_string()) },
                None => quote! { ::std::option::Option::None },
            };
            quote! {
                ::std::option::Option::Some(#cg_path::ReactorConstructorRef {
                    from: #from_lit.to_string(),
                    constructor: #ctor_lit.to_string(),
                    config: ::std::vec![ #(#cfg_pairs),* ],
                    grants: ::std::vec![ #(#grant_pairs),* ],
                    runtime: #runtime_pin,
                })
            }
        }
        _ => quote! { ::std::option::Option::None },
    };

    let auto_register_ident = format_ident!(
        "_auto_register_reactor_{}",
        reactor_name_str.replace('-', "_")
    );
    // The above ident isn't actually emitted as a symbol; it's a readability
    // hint. Inventory submissions are anonymous.
    let _ = auto_register_ident;

    Ok(quote! {
        #(#struct_attrs)*
        #struct_vis struct #struct_ident;

        impl #cg_path::Reactor for #struct_ident {
            const NAME: &'static str = #reactor_name_lit;
            const ACCUMULATORS: &'static [&'static str] = &[#(#accumulator_strs),*];
            const REACTION_MODE: #cg_path::ReactionMode = #cg_path::ReactionMode::#mode_variant;
        }

        // COLLIERY-I-0101 / T-A: emitted in both modes so the unified
        // `cloacina::package!()` shell (packaged cdylibs) and
        // `Runtime::new()` (embedded) can walk inventory uniformly.
        // Cfg-gated paths so the right crate path resolves per build mode.
        #[cfg(not(feature = "packaged"))]
        #lib_inventory_path::submit! {
            #lib_reactor_entry_path {
                name: #reactor_name_lit,
                constructor: || #cg_path::ReactorRegistration {
                    name: #reactor_name_lit.to_string(),
                    accumulator_names: vec![#(#accumulator_strs.to_string()),*],
                    accumulator_specs: ::std::vec::Vec::new(),
                    reaction_mode: #cg_path::ReactionMode::#mode_variant,
                    criteria_accumulators: vec![#(#criteria_strs.to_string()),*],
                    constructor: #lib_constructor_ref,
                },
            }
        }

        #[cfg(feature = "packaged")]
        #pkg_inventory_path::submit! {
            #pkg_reactor_entry_path {
                name: #reactor_name_lit,
                constructor: || #cg_path::ReactorRegistration {
                    name: #reactor_name_lit.to_string(),
                    accumulator_names: vec![#(#accumulator_strs.to_string()),*],
                    accumulator_specs: ::std::vec::Vec::new(),
                    reaction_mode: #cg_path::ReactionMode::#mode_variant,
                    criteria_accumulators: vec![#(#criteria_strs.to_string()),*],
                    constructor: #pkg_constructor_ref,
                },
            }
        }

        // Silence `unused` warnings when the struct is referenced only by
        // a graph's `trigger = reactor(T)` clause.
        #[allow(dead_code)]
        const _: &'static str = #mode_str;

    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    #[test]
    fn parse_minimal_reactor_args() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha, beta],
            criteria = when_any(alpha, beta),
        };
        let parsed: ReactorArgs = syn::parse2(args).unwrap();
        assert_eq!(parsed.name.value(), "rx");
        assert_eq!(parsed.accumulators.len(), 2);
        assert_eq!(parsed.criteria_mode, CriteriaMode::WhenAny);
    }

    #[test]
    fn parse_when_all() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha, beta],
            criteria = when_all(alpha, beta),
        };
        let parsed: ReactorArgs = syn::parse2(args).unwrap();
        assert_eq!(parsed.criteria_mode, CriteriaMode::WhenAll);
    }

    #[test]
    fn error_empty_name() {
        let args = quote! {
            name = "",
            accumulators = [alpha],
            criteria = when_any(alpha),
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("cannot be empty"));
    }

    #[test]
    fn error_duplicate_accumulator() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha, alpha],
            criteria = when_any(alpha),
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("listed more than once"));
    }

    #[test]
    fn error_criteria_accumulator_not_declared() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha],
            criteria = when_any(beta),
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("not in the 'accumulators' list"));
    }

    #[test]
    fn error_missing_name() {
        let args = quote! {
            accumulators = [alpha],
            criteria = when_any(alpha),
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("requires a 'name' field"));
    }

    #[test]
    fn error_missing_accumulators() {
        let args = quote! {
            name = "rx",
            criteria = when_any(alpha),
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("requires an 'accumulators' field"));
    }

    #[test]
    fn error_missing_criteria() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha],
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("requires a 'criteria' field"));
    }

    #[test]
    fn error_unknown_field() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha],
            criteria = when_any(alpha),
            bogus = 1,
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("unknown field 'bogus'"));
    }

    #[test]
    fn error_unknown_mode() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha],
            criteria = when_sometimes(alpha),
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("unknown reaction mode"));
    }

    #[test]
    fn impl_emits_on_unit_struct() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha, beta],
            criteria = when_any(alpha, beta),
        };
        let input = quote! { pub struct Rx; };
        let out = reactor_impl(args, input).unwrap().to_string();
        assert!(out.contains("impl"));
        assert!(out.contains("Reactor"));
        assert!(out.contains("\"rx\""));
        assert!(out.contains("\"alpha\""));
        assert!(out.contains("\"beta\""));
        assert!(out.contains("WhenAny"));
    }

    /// CLOACINA-T-1189: the macro registers a criteria list that names fewer
    /// accumulators. For a list that names all of them, it registers none.
    #[test]
    fn impl_registers_the_criteria_accumulators() {
        let out = reactor_impl(
            quote! {
                name = "rx",
                accumulators = [alpha, beta],
                criteria = when_all(alpha),
            },
            quote! { pub struct Rx; },
        )
        .unwrap()
        .to_string();
        assert_eq!(
            out.matches("criteria_accumulators : vec ! [\"alpha\" . to_string ()]")
                .count(),
            2,
            "{out}"
        );

        let out = reactor_impl(
            quote! {
                name = "rx",
                accumulators = [alpha, beta],
                criteria = when_all(beta, alpha),
            },
            quote! { pub struct Rx; },
        )
        .unwrap()
        .to_string();
        assert_eq!(
            out.matches("criteria_accumulators : vec ! []").count(),
            2,
            "{out}"
        );
    }

    // -----------------------------------------------------------------------
    // CLOACINA-T-0830: reactor-constructor reference (from/constructor/config)
    // -----------------------------------------------------------------------

    #[test]
    fn parse_reactor_constructor_ref() {
        let args = quote! {
            name = "gate",
            accumulators = [x],
            criteria = when_any(x),
            from = "acme/gate@0.1",
            constructor = "gate",
            config = { gate = 5.0 },
        };
        let parsed: ReactorArgs = syn::parse2(args).unwrap();
        assert_eq!(parsed.from.as_ref().unwrap().value(), "acme/gate@0.1");
        assert_eq!(parsed.constructor.as_ref().unwrap().value(), "gate");
        assert_eq!(parsed.config.len(), 1);
        assert_eq!(parsed.config[0].0, "gate");
    }

    #[test]
    fn error_from_without_constructor() {
        let args = quote! {
            name = "gate",
            accumulators = [x],
            criteria = when_any(x),
            from = "acme/gate@0.1",
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(err.to_string().contains("BOTH 'from' and 'constructor'"));
    }

    #[test]
    fn error_config_without_constructor() {
        let args = quote! {
            name = "gate",
            accumulators = [x],
            criteria = when_any(x),
            config = { gate = 5.0 },
        };
        let err = syn::parse2::<ReactorArgs>(args).unwrap_err();
        assert!(
            err.to_string()
                .contains("'config' is only valid alongside a 'constructor'")
        );
    }

    #[test]
    fn impl_emits_constructor_ref() {
        let args = quote! {
            name = "gate",
            accumulators = [x],
            criteria = when_any(x),
            from = "acme/gate@0.1",
            constructor = "gate",
            config = { gate = 5.0 },
        };
        let input = quote! { pub struct Gate; };
        let out = reactor_impl(args, input).unwrap().to_string();
        assert!(out.contains("ReactorConstructorRef"));
        assert!(out.contains("\"acme/gate@0.1\""));
        // The packaged submission always carries None for the ref.
        assert!(out.contains("None"));
    }

    #[test]
    fn impl_no_constructor_ref_when_absent() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha],
            criteria = when_any(alpha),
        };
        let input = quote! { pub struct Rx; };
        let out = reactor_impl(args, input).unwrap().to_string();
        assert!(!out.contains("ReactorConstructorRef"));
        // Both submissions emit `constructor: None`.
        assert!(out.contains("constructor"));
        assert!(!out.contains("compile_error"));
    }

    /// CLOACINA-T-1292 replaces the refusal of CLOACINA-T-1207. A packaged
    /// build carries the reference to the provider member, with no compile
    /// error. The config goes through the `serde_json` of the plugin crate.
    #[test]
    fn a_packaged_build_carries_the_constructor_ref() {
        let args = quote! {
            name = "gate",
            accumulators = [x],
            criteria = when_any(x),
            from = "acme/gate@0.1",
            constructor = "gate",
            config = { threshold = 3 },
        };
        let input = quote! { pub struct Gate; };
        let out = reactor_impl(args, input).unwrap().to_string();
        assert!(!out.contains("compile_error"), "{out}");
        let packaged = out
            .find("# [cfg (feature = \"packaged\")]")
            .expect("a packaged submission");
        let pkg = &out[packaged..];
        assert!(pkg.contains("ReactorConstructorRef"), "{out}");
        assert!(pkg.contains("acme/gate@0.1"), "{out}");
        assert!(
            pkg.contains(":: cloacina_workflow_plugin :: serde_json :: json !"),
            "{out}"
        );
    }

    #[test]
    fn rejects_non_unit_struct() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha],
            criteria = when_any(alpha),
        };
        let input = quote! { pub struct Rx { x: u32 } };
        let err = reactor_impl(args, input).unwrap_err();
        assert!(err.to_string().contains("unit struct"));
    }

    #[test]
    fn rejects_generic_struct() {
        let args = quote! {
            name = "rx",
            accumulators = [alpha],
            criteria = when_any(alpha),
        };
        let input = quote! { pub struct Rx<T>; };
        let err = reactor_impl(args, input).unwrap_err();
        assert!(err.to_string().contains("generic"));
    }
}
