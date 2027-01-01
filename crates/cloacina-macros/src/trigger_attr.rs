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

//! The `#[trigger]` attribute macro, which declares a trigger.
//!
//! The macro generates a struct that implements the `Trigger` trait. The `on`
//! parameter binds the trigger to a workflow by name.
//!
//! There are three modes:
//! - **Custom poll**: `poll_interval` on an async function. The body of the
//!   function is the poll code.
//! - **Cron**: `cron` on a function. The macro ignores the body; the
//!   framework gives the poll code (CLOACINA-T-0305).
//! - **Provider member**: `from` and `constructor` on a unit struct. A
//!   trigger member of a provider runs the poll (CLOACINA-T-1292).

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{
    Expr, Ident, ItemFn, LitStr, Result as SynResult, Token,
    parse::{Parse, ParseStream},
};

use crate::tasks::to_pascal_case;
use crate::workflow_attr::{
    parse_config_block, parse_grants_block, parse_non_empty_lit, parse_runtime_pin,
};

/// The attributes of the `#[trigger]` macro.
#[derive(Default)]
pub struct TriggerAttributes {
    pub on: String,
    pub poll_interval: Option<String>,
    pub cron: Option<String>,
    pub timezone: Option<String>,
    /// The catch-up policy of the cron schedule: `"skip"` or `"run_all"`
    /// (CLOACINA-T-1020). Cron triggers only.
    pub catchup: Option<String>,
    /// The limit of active runs of the cron schedule, 1 or more
    /// (CLOACINA-T-1020). Cron triggers only.
    pub max_active_runs: Option<u32>,
    pub allow_concurrent: bool,
    pub name: Option<String>,
    /// CLOACINA-T-1292: the provider member that runs this trigger
    /// (`from = "crate@version"`, `constructor = "member"`). Set both or
    /// neither. With them, the attribute goes on a unit struct, not a function.
    pub from: Option<LitStr>,
    pub constructor: Option<LitStr>,
    /// `config = { name = expr, .. }` for the member, bound by name at load.
    pub config: Vec<(String, Expr)>,
    /// `grants = { kind = [..] }`, the grammar of `constructor!(..)`.
    pub grants: Vec<(String, Vec<String>)>,
    /// `runtime = "wasm" | "native"`, the trust-tier pin of `constructor!(..)`.
    pub runtime: Option<String>,
    /// `poll_timeout = "90s"`: the time limit of one poll (CLOACINA-T-1306).
    /// The default of a member trigger is 60 s. A trigger function with none
    /// has the limit of the host (CLOACINA-T-1495). Not with `cron`.
    pub poll_timeout: Option<String>,
}

impl Parse for TriggerAttributes {
    fn parse(input: ParseStream) -> SynResult<Self> {
        let mut attrs = TriggerAttributes::default();
        let mut on = None;

        while !input.is_empty() {
            let field_name: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            if field_name == "on" {
                on = Some(input.parse::<LitStr>()?.value());
            } else {
                attrs.parse_field(&field_name, input)?;
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        attrs.on = on.ok_or_else(|| {
            syn::Error::new(Span::call_site(), "#[trigger] requires 'on' attribute")
        })?;
        attrs.check_schedule()?;
        attrs.check_member()?;
        Ok(attrs)
    }
}

impl TriggerAttributes {
    /// Parse the value of the attribute `field_name`, other than `on`. The
    /// caller has read the name and the `=`.
    fn parse_field(&mut self, field_name: &Ident, input: ParseStream) -> SynResult<()> {
        match field_name.to_string().as_str() {
            "poll_interval" => self.poll_interval = Some(input.parse::<LitStr>()?.value()),
            "cron" => self.cron = Some(input.parse::<LitStr>()?.value()),
            "timezone" => self.timezone = Some(input.parse::<LitStr>()?.value()),
            "catchup" => self.catchup = Some(parse_catchup(input)?),
            "max_active_runs" => self.max_active_runs = Some(parse_max_active_runs(input)?),
            "allow_concurrent" => self.allow_concurrent = input.parse::<syn::LitBool>()?.value(),
            "name" => self.name = Some(input.parse::<LitStr>()?.value()),
            "from" => self.from = Some(parse_non_empty_lit(input, "'from' cannot be empty")?),
            "constructor" => {
                self.constructor =
                    Some(parse_non_empty_lit(input, "'constructor' cannot be empty")?)
            }
            "config" => self.config.extend(parse_config_block(input)?),
            "grants" => self.grants = parse_grants_block(input)?,
            "runtime" => self.runtime = Some(parse_runtime_pin(input)?),
            "poll_timeout" => self.poll_timeout = Some(parse_poll_timeout(input)?),
            _ => {
                return Err(syn::Error::new(
                    field_name.span(),
                    format!(
                        "Unknown attribute: '{}'. Valid: on, poll_interval, cron, timezone, catchup, max_active_runs, allow_concurrent, name, from, constructor, config, grants, runtime, poll_timeout",
                        field_name
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Check the schedule attributes: one of `poll_interval` and `cron`, and
    /// the cron-only attributes with `cron` only.
    fn check_schedule(&self) -> SynResult<()> {
        if self.poll_interval.is_none() && self.cron.is_none() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] requires either 'poll_interval' or 'cron' attribute",
            ));
        }

        if self.poll_interval.is_some() && self.cron.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] cannot have both 'poll_interval' and 'cron' — pick one",
            ));
        }

        if self.cron.is_none() && self.catchup.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] 'catchup' needs 'cron': only a cron schedule has missed fire times",
            ));
        }

        if self.cron.is_none() && self.max_active_runs.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] 'max_active_runs' needs 'cron': it limits the runs of a cron schedule (a poll trigger has 'allow_concurrent')",
            ));
        }
        Ok(())
    }

    /// Check the provider member attributes (CLOACINA-T-1292): `from` and
    /// `constructor` together, the member-only attributes with them only, and
    /// no `cron` with a member.
    fn check_member(&self) -> SynResult<()> {
        if self.from.is_some() != self.constructor.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] needs both 'from' and 'constructor' to use a provider member (e.g. from = \"cloacina-provider-sensor@0.1.0\", constructor = \"file_present\")",
            ));
        }
        if self.constructor.is_none()
            && (!self.config.is_empty() || !self.grants.is_empty() || self.runtime.is_some())
        {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] 'config', 'grants' and 'runtime' are only valid with 'from' and 'constructor'",
            ));
        }
        if self.constructor.is_some() && self.cron.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] with a provider member needs 'poll_interval', not 'cron': a cron schedule has no poll",
            ));
        }
        if self.poll_timeout.is_some() && self.cron.is_some() {
            return Err(syn::Error::new(
                Span::call_site(),
                "#[trigger] 'poll_timeout' needs 'poll_interval', not 'cron': a cron schedule has no poll",
            ));
        }
        Ok(())
    }
}

/// Parse `catchup = "skip" | "run_all"` (CLOACINA-T-1020).
fn parse_catchup(input: ParseStream) -> SynResult<String> {
    let lit: LitStr = input.parse()?;
    let value = lit.value();
    if value != "skip" && value != "run_all" {
        return Err(syn::Error::new(
            lit.span(),
            format!("Invalid catchup: '{}'. Valid: \"skip\", \"run_all\"", value),
        ));
    }
    Ok(value)
}

/// Parse `max_active_runs = N`, 1 or more (CLOACINA-T-1020).
fn parse_max_active_runs(input: ParseStream) -> SynResult<u32> {
    let lit: syn::LitInt = input.parse()?;
    let value: u32 = lit.base10_parse()?;
    if value == 0 || value > i32::MAX as u32 {
        return Err(syn::Error::new(
            lit.span(),
            "Invalid max_active_runs: use a whole number, 1 or more",
        ));
    }
    Ok(value)
}

/// Parse `poll_timeout = "90s"` (CLOACINA-T-1306): a time longer than 0.
fn parse_poll_timeout(input: ParseStream) -> SynResult<String> {
    let lit: LitStr = input.parse()?;
    match parse_duration_ms(&lit.value()) {
        Ok(0) => Err(syn::Error::new(
            lit.span(),
            "Invalid poll_timeout: use a time longer than 0, e.g. \"90s\"",
        )),
        Ok(_) => Ok(lit.value()),
        Err(e) => Err(syn::Error::new(lit.span(), e)),
    }
}

/// The entry point of the `#[trigger]` attribute macro.
pub fn trigger_attr(args: TokenStream, input: TokenStream) -> TokenStream {
    trigger_attr2(args.into(), input.into()).into()
}

/// [`trigger_attr`] on `proc_macro2` tokens, so unit tests can call it.
#[cfg(test)]
fn trigger_attr_tokens(args: TokenStream2, input: TokenStream2) -> String {
    trigger_attr2(args, input).to_string()
}

pub(crate) fn trigger_attr2(args: TokenStream2, input: TokenStream2) -> TokenStream2 {
    let attrs = match syn::parse2::<TriggerAttributes>(args) {
        Ok(a) => a,
        Err(e) => return e.to_compile_error(),
    };

    if attrs.constructor.is_some() {
        // CLOACINA-T-1292: a provider member runs the trigger; the attribute
        // names it on a unit struct.
        let item: syn::ItemStruct = match syn::parse2(input.clone()) {
            Ok(i) => i,
            Err(e) => {
                return syn::Error::new(
                    Span::call_site(),
                    format!(
                        "#[trigger] with 'from' and 'constructor' must be applied to a unit struct (e.g. `pub struct OrdersReady;`): {}",
                        e
                    ),
                )
                .to_compile_error();
            }
        };
        return generate_member_trigger(attrs, item);
    }

    if attrs.cron.is_some() {
        // Cron mode — applied to a function (body ignored, name used as trigger name)
        let input_fn = match syn::parse2::<ItemFn>(input.clone()) {
            Ok(f) => f,
            Err(e) => {
                return syn::Error::new(
                    Span::call_site(),
                    format!("#[trigger] with cron must be applied to a function: {}", e),
                )
                .to_compile_error();
            }
        };
        return generate_cron_trigger(attrs, input_fn);
    }

    let input_fn = match syn::parse2::<ItemFn>(input.clone()) {
        Ok(f) => f,
        Err(e) => {
            return syn::Error::new(
                Span::call_site(),
                format!(
                    "#[trigger] with poll_interval must be applied to an async function: {}",
                    e
                ),
            )
            .to_compile_error();
        }
    };

    generate_custom_trigger(attrs, input_fn)
}

/// CLOACINA-T-1292: a trigger that a provider member runs.
///
/// In an embedded build, the `TriggerEntry` loads the member through the
/// loader of `cloacina` at the first use. It keeps the loaded member, as
/// `constructor!(..)` does for a task member. If the load fails, it panics
/// with the load error, as `constructor!(..)` does.
///
/// In a packaged build, the cdylib cannot load the member. It registers a
/// `ProviderMemberTrigger` with the schedule, and a `TriggerMemberEntry` with
/// the reference. The host loads and polls the member.
fn generate_member_trigger(attrs: TriggerAttributes, item: syn::ItemStruct) -> TokenStream2 {
    if !matches!(item.fields, syn::Fields::Unit) || !item.generics.params.is_empty() {
        return syn::Error::new_spanned(
            &item,
            "#[trigger] with 'from' and 'constructor' must be applied to a unit struct with no generics",
        )
        .to_compile_error();
    }
    let struct_ident = &item.ident;
    let struct_vis = &item.vis;
    let struct_attrs = &item.attrs;
    let trigger_name = attrs
        .name
        .clone()
        .unwrap_or_else(|| struct_ident.to_string());
    let workflow_name = attrs.on.as_str();
    let allow_concurrent = attrs.allow_concurrent;
    let poll_interval_str = attrs.poll_interval.as_deref().unwrap_or("30s");
    let poll_interval_ms = match parse_duration_ms(poll_interval_str) {
        Ok(ms) => ms,
        Err(e) => return syn::Error::new(Span::call_site(), e).to_compile_error(),
    };
    // CLOACINA-T-1306: the time limit of one poll; 60 s when not set.
    let poll_timeout_ms = match attrs.poll_timeout.as_deref().map(parse_duration_ms) {
        None => 60_000u64,
        Some(Ok(ms)) => ms,
        Some(Err(e)) => return syn::Error::new(Span::call_site(), e).to_compile_error(),
    };
    let from = attrs.from.as_ref().expect("checked in parse");
    let constructor = attrs.constructor.as_ref().expect("checked in parse");

    let lib_cfg = attrs.config.iter().map(|(k, v)| {
        quote! { (#k.to_string(), ::cloacina::serde_json::json!(#v)) }
    });
    let pkg_cfg = attrs.config.iter().map(|(k, v)| {
        quote! { (#k.to_string(), ::cloacina_workflow_plugin::serde_json::json!(#v).to_string()) }
    });
    let grant_pairs: Vec<TokenStream2> = attrs
        .grants
        .iter()
        .map(|(kind, patterns)| {
            quote! { (#kind.to_string(), ::std::vec![ #( #patterns.to_string() ),* ]) }
        })
        .collect();
    let runtime_pin = match attrs.runtime.as_deref() {
        Some("wasm") => quote! {
            ::std::option::Option::Some(::cloacina::__macro_support::ProviderRuntime::Wasm)
        },
        Some("native") => quote! {
            ::std::option::Option::Some(::cloacina::__macro_support::ProviderRuntime::Native)
        },
        _ => quote! { ::std::option::Option::None },
    };

    quote! {
        #(#struct_attrs)*
        // Generated for the user's crate, which may not use it.
        #[allow(dead_code)]
        #struct_vis struct #struct_ident;

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(not(feature = "packaged"))]
            ::cloacina::cloacina_workflow_plugin::inventory::submit! {
                ::cloacina::cloacina_workflow_plugin::TriggerEntry {
                    name: #trigger_name,
                    constructor: || {
                        static __MEMBER: ::std::sync::OnceLock<
                            ::std::sync::Arc<dyn cloacina_workflow::Trigger>,
                        > = ::std::sync::OnceLock::new();
                        __MEMBER
                            .get_or_init(|| {
                                let __config: ::std::vec::Vec<(
                                    ::std::string::String,
                                    ::cloacina::serde_json::Value,
                                )> = ::std::vec![ #(#lib_cfg),* ];
                                let __grants = ::cloacina::__macro_support::GrantSpec::from_pairs(
                                    ::std::vec![ #(#grant_pairs),* ],
                                );
                                ::cloacina::__macro_support::load_trigger_constructor_node_pinned_in(
                                    &::cloacina::__macro_support::provider_search_path(),
                                    #trigger_name,
                                    #from,
                                    #constructor,
                                    __config,
                                    __grants,
                                    #runtime_pin,
                                    ::cloacina::__macro_support::TriggerBinding {
                                        poll_interval: ::std::time::Duration::from_millis(#poll_interval_ms),
                                        allow_concurrent: #allow_concurrent,
                                        workflow_name: #workflow_name.to_string(),
                                        cron_expression: ::std::option::Option::None,
                                        poll_timeout: ::std::time::Duration::from_millis(#poll_timeout_ms),
                                    },
                                )
                                .unwrap_or_else(|e| {
                                    ::std::panic!("#[trigger(name = \"{}\")]: {}", #trigger_name, e)
                                })
                            })
                            .clone()
                    },
                }
            }

            #[cfg(feature = "packaged")]
            ::cloacina_workflow_plugin::inventory::submit! {
                ::cloacina_workflow_plugin::TriggerEntry {
                    name: #trigger_name,
                    constructor: || ::std::sync::Arc::new(
                        ::cloacina_workflow_plugin::ProviderMemberTrigger {
                            name: #trigger_name,
                            workflow: #workflow_name,
                            poll_interval_ms: #poll_interval_ms,
                            allow_concurrent: #allow_concurrent,
                            poll_timeout_ms: #poll_timeout_ms,
                        },
                    ) as ::std::sync::Arc<dyn cloacina_workflow::Trigger>,
                }
            }

            #[cfg(feature = "packaged")]
            ::cloacina_workflow_plugin::inventory::submit! {
                ::cloacina_workflow_plugin::TriggerMemberEntry {
                    name: #trigger_name,
                    member: || ::cloacina_workflow_plugin::ProviderMemberRef {
                        from: #from.to_string(),
                        constructor: #constructor.to_string(),
                        config: ::std::vec![ #(#pkg_cfg),* ],
                        grants: ::std::vec![ #(#grant_pairs),* ],
                    },
                }
            }
        };
    }
}

/// Parse a duration string, for example "100ms", "5s", "2m" or "1h", into milliseconds.
fn parse_duration_ms(s: &str) -> Result<u64, String> {
    let s = s.trim();
    if let Some(ms) = s.strip_suffix("ms") {
        ms.parse::<u64>()
            .map_err(|_| format!("Invalid milliseconds: {}", ms))
    } else if let Some(secs) = s.strip_suffix('s') {
        secs.parse::<u64>()
            .map(|v| v * 1000)
            .map_err(|_| format!("Invalid seconds: {}", secs))
    } else if let Some(mins) = s.strip_suffix('m') {
        mins.parse::<u64>()
            .map(|v| v * 60 * 1000)
            .map_err(|_| format!("Invalid minutes: {}", mins))
    } else if let Some(hrs) = s.strip_suffix('h') {
        hrs.parse::<u64>()
            .map(|v| v * 3600 * 1000)
            .map_err(|_| format!("Invalid hours: {}", hrs))
    } else {
        Err(format!(
            "Invalid duration format: '{}'. Use: 100ms, 5s, 2m, 1h",
            s
        ))
    }
}

/// Generate a custom poll trigger. The body of the function is the poll code.
fn generate_custom_trigger(attrs: TriggerAttributes, input_fn: ItemFn) -> TokenStream2 {
    let fn_name = &input_fn.sig.ident;
    let fn_vis = &input_fn.vis;
    let fn_block = &input_fn.block;

    let trigger_name = attrs.name.unwrap_or_else(|| fn_name.to_string());
    let workflow_name = attrs.on.as_str();
    let allow_concurrent = attrs.allow_concurrent;

    let poll_interval_str = attrs.poll_interval.as_deref().unwrap_or("30s");
    let poll_interval_ms = match parse_duration_ms(poll_interval_str) {
        Ok(ms) => ms,
        Err(e) => {
            return syn::Error::new(Span::call_site(), e).to_compile_error();
        }
    };

    // CLOACINA-T-1495: the time limit of one poll. With none, the trait gives
    // `None`, and the host uses its own limit.
    let poll_wait = match attrs.poll_timeout.as_deref().map(parse_duration_ms) {
        None => quote! {},
        Some(Ok(ms)) => quote! {
            fn poll_wait(&self) -> Option<std::time::Duration> {
                Some(std::time::Duration::from_millis(#ms))
            }
        },
        Some(Err(e)) => return syn::Error::new(Span::call_site(), e).to_compile_error(),
    };

    // CLOACINA-T-1308: an optional parameter takes the trigger's cursor.
    // With it, the body returns the cursor for the next poll beside the
    // result: `Result<(TriggerResult, Option<Value>), TriggerError>`.
    let cursor_param = match cursor_parameter(&input_fn) {
        Ok(p) => p,
        Err(e) => return e.to_compile_error(),
    };

    // Generate struct name from function name
    let struct_name = syn::Ident::new(
        &format!("{}Trigger", to_pascal_case(&fn_name.to_string())),
        fn_name.span(),
    );

    let cursor_value = quote! { ::cloacina_workflow::__private::serde_json::Value };
    let (poll_methods, poll_impl, preserved_fn) = match &cursor_param {
        None => (
            quote! {
                async fn poll(&self) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
                    _trigger_poll_impl().await
                }
            },
            quote! {
                async fn _trigger_poll_impl() -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
                    #fn_block
                }
            },
            quote! {
                #fn_vis async fn #fn_name() -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError>
                    #fn_block
            },
        ),
        Some((pat, ty)) => (
            quote! {
                async fn poll(&self) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
                    Ok(_trigger_poll_impl(None).await?.0)
                }

                async fn poll_with_cursor(
                    &self,
                    cursor: Option<#cursor_value>,
                ) -> Result<(cloacina_workflow::TriggerResult, Option<#cursor_value>), cloacina_workflow::TriggerError> {
                    _trigger_poll_impl(cursor).await
                }
            },
            quote! {
                async fn _trigger_poll_impl(#pat: #ty) -> Result<(cloacina_workflow::TriggerResult, Option<#cursor_value>), cloacina_workflow::TriggerError> {
                    #fn_block
                }
            },
            quote! {
                #fn_vis async fn #fn_name(#pat: #ty) -> Result<(cloacina_workflow::TriggerResult, Option<#cursor_value>), cloacina_workflow::TriggerError>
                    #fn_block
            },
        ),
    };

    // Trigger emission targets cdylib-reachable paths.
    // `cloacina_workflow::Trigger` is the (relocated) trait; its `poll()`
    // returns leaf-crate `TriggerResult` / `TriggerError`.
    let embedded_code = quote! {
        #[derive(Debug, Clone)]
        struct #struct_name;

        #[::cloacina_workflow::__private::async_trait::async_trait]
        impl cloacina_workflow::Trigger for #struct_name {
            fn name(&self) -> &str {
                #trigger_name
            }

            fn poll_interval(&self) -> std::time::Duration {
                std::time::Duration::from_millis(#poll_interval_ms)
            }

            fn allow_concurrent(&self) -> bool {
                #allow_concurrent
            }

            fn workflow_name(&self) -> &str {
                #workflow_name
            }

            #poll_wait

            #poll_methods
        }

        #poll_impl

        // CLOACINA-T-0552: TriggerEntry inventory submission emits in BOTH
        // packaged and embedded modes so the unified `cloacina::package!()`
        // shell can walk it from packaged cdylibs. Cfg-gated paths so the
        // submission resolves through the right crate per build mode (library
        // mode uses `cloacina::cloacina_workflow_plugin::*`; packaged mode
        // uses `cloacina_workflow_plugin::*` direct).
        #[cfg(not(feature = "packaged"))]
        ::cloacina::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina::cloacina_workflow_plugin::TriggerEntry {
                name: #trigger_name,
                constructor: || std::sync::Arc::new(#struct_name) as std::sync::Arc<dyn cloacina_workflow::Trigger>,
            }
        }
        #[cfg(feature = "packaged")]
        ::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina_workflow_plugin::TriggerEntry {
                name: #trigger_name,
                constructor: || std::sync::Arc::new(#struct_name) as std::sync::Arc<dyn cloacina_workflow::Trigger>,
            }
        }
    };

    quote! {
        // Preserve original function for direct calls/testing
        #preserved_fn

        // CLOACINA-T-0552: emission un-gated — fires in both packaged and embedded
        // modes. The unified shell macro consumes inventory in packaged
        // builds; the engine's Runtime::new() seeds from inventory in
        // embedded builds.
        #[allow(unexpected_cfgs)]
        const _: () = {
            #embedded_code
        };
    }
}

/// The cursor parameter of a poll trigger function, if it has one
/// (CLOACINA-T-1308). The function has one typed parameter at most, for
/// example `cursor: Option<serde_json::Value>`.
fn cursor_parameter(input_fn: &ItemFn) -> SynResult<Option<(Box<syn::Pat>, Box<syn::Type>)>> {
    let mut params = input_fn.sig.inputs.iter();
    let first = match params.next() {
        None => return Ok(None),
        Some(p) => p,
    };
    if let Some(extra) = params.next() {
        return Err(syn::Error::new_spanned(
            extra,
            "#[trigger] function takes at most one parameter: the cursor, e.g. `cursor: Option<serde_json::Value>`",
        ));
    }
    match first {
        syn::FnArg::Typed(t) => Ok(Some((t.pat.clone(), t.ty.clone()))),
        syn::FnArg::Receiver(r) => Err(syn::Error::new_spanned(
            r,
            "#[trigger] function cannot take `self`; its one parameter is the cursor, e.g. `cursor: Option<serde_json::Value>`",
        )),
    }
}

/// Generate a cron trigger. The schedule expression gives the poll code.
fn generate_cron_trigger(attrs: TriggerAttributes, input_fn: ItemFn) -> TokenStream2 {
    let fn_name = &input_fn.sig.ident;

    let trigger_name = attrs.name.unwrap_or_else(|| fn_name.to_string());
    let workflow_name = attrs.on.as_str();
    let cron_expression = attrs.cron.as_deref().unwrap();
    let timezone = attrs.timezone.as_deref().unwrap_or("UTC");
    let allow_concurrent = attrs.allow_concurrent;
    let catchup_policy = match attrs.catchup.as_deref() {
        Some(policy) => quote! { Some(#policy.to_string()) },
        None => quote! { None },
    };

    let max_active_runs = match attrs.max_active_runs {
        Some(limit) => quote! { Some(#limit) },
        None => quote! { None },
    };

    // Compile-time validation of the cron expression
    // We parse it here to give a compile error if invalid
    if let Err(e) = validate_cron_expression(cron_expression) {
        return syn::Error::new(Span::call_site(), e).to_compile_error();
    }

    let struct_name = syn::Ident::new(
        &format!("{}CronTrigger", to_pascal_case(&fn_name.to_string())),
        fn_name.span(),
    );

    // Poll interval for cron: check every 30 seconds
    let cron_poll_ms: u64 = 30_000;

    let embedded_code = quote! {
        #[derive(Debug, Clone)]
        struct #struct_name {
            evaluator: cloacina_workflow::cron_evaluator::CronEvaluator,
            last_fire: std::sync::Arc<std::sync::Mutex<Option<::cloacina_workflow::__private::chrono::DateTime<::cloacina_workflow::__private::chrono::Utc>>>>,
        }

        impl #struct_name {
            fn new() -> Self {
                let evaluator = cloacina_workflow::cron_evaluator::CronEvaluator::new(
                    #cron_expression,
                    #timezone,
                ).expect("Invalid cron expression — this should have been caught at compile time");

                Self {
                    evaluator,
                    last_fire: std::sync::Arc::new(std::sync::Mutex::new(None)),
                }
            }
        }

        #[::cloacina_workflow::__private::async_trait::async_trait]
        impl cloacina_workflow::Trigger for #struct_name {
            fn name(&self) -> &str {
                #trigger_name
            }

            fn poll_interval(&self) -> std::time::Duration {
                std::time::Duration::from_millis(#cron_poll_ms)
            }

            fn allow_concurrent(&self) -> bool {
                #allow_concurrent
            }

            fn cron_expression(&self) -> Option<String> {
                Some(#cron_expression.to_string())
            }

            fn cron_timezone(&self) -> Option<String> {
                Some(#timezone.to_string())
            }

            fn cron_catchup_policy(&self) -> Option<String> {
                #catchup_policy
            }

            fn cron_max_active_runs(&self) -> Option<u32> {
                #max_active_runs
            }

            fn workflow_name(&self) -> &str {
                #workflow_name
            }

            async fn poll(&self) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
                let now = ::cloacina_workflow::__private::chrono::Utc::now();
                let mut last_fire = self.last_fire.lock().unwrap();

                let check_from = last_fire.unwrap_or(now - ::cloacina_workflow::__private::chrono::Duration::seconds(1));
                match self.evaluator.next_execution(check_from) {
                    Ok(next_run) => {
                        if next_run <= now {
                            *last_fire = Some(now);
                            Ok(cloacina_workflow::TriggerResult::Fire(None))
                        } else {
                            Ok(cloacina_workflow::TriggerResult::Skip)
                        }
                    }
                    Err(e) => {
                        Err(cloacina_workflow::TriggerError::PollError {
                            message: format!("Cron evaluation error: {}", e),
                        })
                    }
                }
            }
        }

        // Cfg-gated path so submission resolves correctly in both library
        // mode (via cloacina re-export) and packaged mode (direct dep).
        #[cfg(not(feature = "packaged"))]
        ::cloacina::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina::cloacina_workflow_plugin::TriggerEntry {
                name: #trigger_name,
                constructor: || std::sync::Arc::new(#struct_name::new()) as std::sync::Arc<dyn cloacina_workflow::Trigger>,
            }
        }
        #[cfg(feature = "packaged")]
        ::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina_workflow_plugin::TriggerEntry {
                name: #trigger_name,
                constructor: || std::sync::Arc::new(#struct_name::new()) as std::sync::Arc<dyn cloacina_workflow::Trigger>,
            }
        }
    };

    quote! {
        // CLOACINA-T-0552: emission un-gated for both packaged and embedded modes.
        #[allow(unexpected_cfgs)]
        const _: () = {
            #embedded_code
        };
    }
}

/// Validate a cron expression at compile time.
fn validate_cron_expression(expr: &str) -> Result<(), String> {
    // Basic validation — check field count and characters
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() < 5 || fields.len() > 7 {
        return Err(format!(
            "Invalid cron expression '{}': expected 5-7 fields (minute hour day month weekday [year] [seconds]), got {}",
            expr,
            fields.len()
        ));
    }

    // Validate each field contains only valid cron characters
    let valid_chars = |c: char| c.is_ascii_digit() || ",-*/".contains(c);
    for (i, field) in fields.iter().enumerate() {
        if !field.chars().all(valid_chars) {
            return Err(format!(
                "Invalid cron expression '{}': field {} ('{}') contains invalid characters",
                expr,
                i + 1,
                field
            ));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    /// CLOACINA-T-1020: the macro reads `catchup` for a cron trigger and puts
    /// it in the generated `cron_catchup_policy()`.
    #[test]
    fn cron_trigger_carries_the_declared_catchup_policy() {
        let attrs: TriggerAttributes = syn::parse2(quote! {
            on = "hourly_table", cron = "0 * * * *", catchup = "run_all"
        })
        .unwrap();
        assert_eq!(attrs.catchup.as_deref(), Some("run_all"));

        let input_fn: ItemFn = syn::parse2(quote! { async fn hourly() {} }).unwrap();
        let generated = generate_cron_trigger(attrs, input_fn)
            .to_string()
            .replace(' ', "");
        assert!(
            generated.contains(
                "fncron_catchup_policy(&self)->Option<String>{Some(\"run_all\".to_string())}"
            ),
            "{generated}"
        );
    }

    #[test]
    fn cron_trigger_with_no_catchup_declares_none() {
        let attrs: TriggerAttributes =
            syn::parse2(quote! { on = "hourly_table", cron = "0 * * * *" }).unwrap();
        assert_eq!(attrs.catchup, None);

        let input_fn: ItemFn = syn::parse2(quote! { async fn hourly() {} }).unwrap();
        let generated = generate_cron_trigger(attrs, input_fn)
            .to_string()
            .replace(' ', "");
        assert!(
            generated.contains("fncron_catchup_policy(&self)->Option<String>{None}"),
            "{generated}"
        );
    }

    /// CLOACINA-T-1020: the macro reads `max_active_runs` for a cron trigger
    /// and puts it in the generated `cron_max_active_runs()`.
    #[test]
    fn cron_trigger_carries_the_declared_max_active_runs() {
        let attrs: TriggerAttributes = syn::parse2(quote! {
            on = "hourly_table", cron = "0 * * * *", catchup = "run_all", max_active_runs = 4
        })
        .unwrap();
        assert_eq!(attrs.max_active_runs, Some(4));

        let input_fn: ItemFn = syn::parse2(quote! { async fn hourly() {} }).unwrap();
        let generated = generate_cron_trigger(attrs, input_fn)
            .to_string()
            .replace(' ', "");
        assert!(
            generated.contains("fncron_max_active_runs(&self)->Option<u32>{Some(4u32)}"),
            "{generated}"
        );

        let attrs: TriggerAttributes =
            syn::parse2(quote! { on = "hourly_table", cron = "0 * * * *" }).unwrap();
        let input_fn: ItemFn = syn::parse2(quote! { async fn hourly() {} }).unwrap();
        let generated = generate_cron_trigger(attrs, input_fn)
            .to_string()
            .replace(' ', "");
        assert!(
            generated.contains("fncron_max_active_runs(&self)->Option<u32>{None}"),
            "{generated}"
        );
    }

    #[test]
    fn max_active_runs_is_checked_at_compile_time() {
        let parse = |tokens| syn::parse2::<TriggerAttributes>(tokens).map(|_| ());
        let err = parse(quote! { on = "wf", cron = "0 * * * *", max_active_runs = 0 }).unwrap_err();
        assert!(err.to_string().contains("Invalid max_active_runs"), "{err}");
        assert!(parse(quote! { on = "wf", cron = "0 * * * *", max_active_runs = "4" }).is_err());
        let err =
            parse(quote! { on = "wf", poll_interval = "5s", max_active_runs = 2 }).unwrap_err();
        assert!(err.to_string().contains("needs 'cron'"), "{err}");
    }

    #[test]
    fn catchup_is_checked_at_compile_time() {
        let parse = |tokens| syn::parse2::<TriggerAttributes>(tokens).map(|_| ());
        // Not a policy.
        let err = parse(quote! { on = "wf", cron = "0 * * * *", catchup = "all" }).unwrap_err();
        assert!(err.to_string().contains("Invalid catchup"), "{err}");
        // A poll trigger has no missed fire times.
        let err =
            parse(quote! { on = "wf", poll_interval = "5s", catchup = "run_all" }).unwrap_err();
        assert!(err.to_string().contains("needs 'cron'"), "{err}");
    }

    /// CLOACINA-T-1292: a trigger from a provider member.
    fn member_attrs() -> TokenStream2 {
        quote! {
            on = "load_orders",
            poll_interval = "30s",
            from = "cloacina-provider-sensor@0.1.0",
            constructor = "file_present",
            config = { path = "/data/in" },
            grants = { fs = ["ro:/data"] },
        }
    }

    #[test]
    fn a_member_trigger_emits_a_loader_call_and_a_packaged_reference() {
        let attrs: TriggerAttributes = syn::parse2(member_attrs()).unwrap();
        let item: syn::ItemStruct = syn::parse2(quote! { pub struct OrdersReady; }).unwrap();
        let out = generate_member_trigger(attrs, item).to_string();
        assert!(
            out.contains("load_trigger_constructor_node_pinned_in"),
            "{out}"
        );
        assert!(out.contains("ProviderMemberTrigger"), "{out}");
        assert!(out.contains("TriggerMemberEntry"), "{out}");
        assert!(
            out.contains("\"OrdersReady\""),
            "the struct names the trigger: {out}"
        );
        assert!(out.contains("30000"), "{out}");
        assert!(out.contains("cloacina-provider-sensor@0.1.0"), "{out}");
    }

    #[test]
    fn a_member_trigger_needs_from_and_constructor_together() {
        let err = syn::parse2::<TriggerAttributes>(quote! {
            on = "w", poll_interval = "5s", from = "p@0.1.0",
        })
        .err()
        .expect("from alone is refused");
        assert!(
            err.to_string().contains("both 'from' and 'constructor'"),
            "{err}"
        );
    }

    #[test]
    fn config_without_a_member_is_refused() {
        let err = syn::parse2::<TriggerAttributes>(quote! {
            on = "w", poll_interval = "5s", config = { a = 1 },
        })
        .err()
        .expect("config alone is refused");
        assert!(err.to_string().contains("only valid with 'from'"), "{err}");
    }

    #[test]
    fn a_member_trigger_with_cron_is_refused() {
        let err = syn::parse2::<TriggerAttributes>(quote! {
            on = "w", cron = "0 * * * *", from = "p@0.1.0", constructor = "c",
        })
        .err()
        .expect("cron with a member is refused");
        assert!(err.to_string().contains("needs 'poll_interval'"), "{err}");
    }

    /// CLOACINA-T-1306: the poll limit of a member trigger is 60 s, or its
    /// `poll_timeout`. It goes to the embedded binding and to the packaged trigger.
    #[test]
    fn a_member_trigger_poll_limit_is_60_seconds_or_its_poll_timeout() {
        let item =
            || -> syn::ItemStruct { syn::parse2(quote! { pub struct OrdersReady; }).unwrap() };
        let attrs: TriggerAttributes = syn::parse2(member_attrs()).unwrap();
        let out = generate_member_trigger(attrs, item()).to_string();
        assert!(out.contains("poll_timeout_ms : 60000u64"), "{out}");
        assert!(
            out.contains("poll_timeout : :: std :: time :: Duration :: from_millis (60000u64)"),
            "{out}"
        );

        let mut tokens = member_attrs();
        tokens.extend(quote! { poll_timeout = "90s", });
        let attrs: TriggerAttributes = syn::parse2(tokens).unwrap();
        let out = generate_member_trigger(attrs, item()).to_string();
        assert!(out.contains("poll_timeout_ms : 90000u64"), "{out}");
    }

    /// CLOACINA-T-1495: a trigger function gives its `poll_timeout` to the
    /// host. With none, the trigger has no limit of its own.
    #[test]
    fn a_trigger_function_gives_its_poll_timeout() {
        let body = || quote! { pub async fn list_store() { todo!() } };
        let with = trigger_attr_tokens(
            quote! { on = "w", poll_interval = "5s", poll_timeout = "90s" },
            body(),
        );
        assert!(with.contains("fn poll_wait"), "{with}");
        assert!(with.contains("from_millis (90000u64)"), "{with}");
        let without = trigger_attr_tokens(quote! { on = "w", poll_interval = "5s" }, body());
        assert!(!without.contains("poll_wait"), "{without}");
    }

    #[test]
    fn poll_timeout_with_cron_or_of_zero_is_refused() {
        let err = syn::parse2::<TriggerAttributes>(quote! {
            on = "w", cron = "0 * * * *", poll_timeout = "90s",
        })
        .err()
        .expect("poll_timeout with cron is refused");
        assert!(err.to_string().contains("needs 'poll_interval'"), "{err}");

        let err = syn::parse2::<TriggerAttributes>(quote! {
            on = "w", poll_interval = "5s", from = "p@0.1.0", constructor = "c",
            poll_timeout = "0s",
        })
        .err()
        .expect("a zero poll_timeout is refused");
        assert!(err.to_string().contains("longer than 0"), "{err}");
    }

    #[test]
    fn a_member_trigger_on_a_function_is_refused() {
        let out = trigger_attr_tokens(member_attrs(), quote! { async fn f() {} });
        assert!(out.contains("compile_error"), "{out}");
        assert!(out.contains("unit struct"), "{out}");
    }

    /// CLOACINA-T-1308: a poll trigger function with no parameter keeps the
    /// old form. It implements only `poll`, so the default method of the trait
    /// gives back the cursor that it got.
    #[test]
    fn a_poll_trigger_without_a_cursor_keeps_the_old_form() {
        let out = trigger_attr_tokens(
            quote! { on = "w", poll_interval = "5s" },
            quote! { async fn f() -> Result<TriggerResult, TriggerError> { Ok(TriggerResult::Skip) } },
        )
        .replace(' ', "");
        assert!(!out.contains("compile_error"), "{out}");
        assert!(out.contains("asyncfnpoll(&self)"), "{out}");
        assert!(!out.contains("poll_with_cursor"), "{out}");
    }

    /// CLOACINA-T-1308: with a cursor parameter, the trigger implements
    /// `poll_with_cursor`. The body returns the result and the next cursor.
    #[test]
    fn a_poll_trigger_with_a_cursor_parameter_takes_and_returns_it() {
        let out = trigger_attr_tokens(
            quote! { on = "w", poll_interval = "5s" },
            quote! {
                async fn f(cursor: Option<serde_json::Value>) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
                    Ok((TriggerResult::Skip, cursor))
                }
            },
        )
        .replace(' ', "");
        assert!(!out.contains("compile_error"), "{out}");
        assert!(
            out.contains("asyncfnpoll_with_cursor(&self,cursor:Option<"),
            "{out}"
        );
        assert!(
            out.contains(
                "async fn _trigger_poll_impl(cursor:Option<serde_json::Value>)"
                    .replace(' ', "")
                    .as_str()
            ),
            "{out}"
        );
        assert!(
            out.contains("Ok(_trigger_poll_impl(None).await?.0)"),
            "{out}"
        );
        assert!(
            out.contains("pubasyncfnf(cursor:Option<serde_json::Value>)")
                || out.contains("asyncfnf(cursor:Option<serde_json::Value>)"),
            "{out}"
        );
    }

    #[test]
    fn a_poll_trigger_with_two_parameters_or_self_is_refused() {
        let out = trigger_attr_tokens(
            quote! { on = "w", poll_interval = "5s" },
            quote! { async fn f(a: Option<serde_json::Value>, b: u8) {} },
        );
        assert!(out.contains("compile_error"), "{out}");
        assert!(out.contains("at most one parameter"), "{out}");

        let out = trigger_attr_tokens(
            quote! { on = "w", poll_interval = "5s" },
            quote! { async fn f(&self) {} },
        );
        assert!(out.contains("compile_error"), "{out}");
        assert!(out.contains("cannot take `self`"), "{out}");
    }
}
