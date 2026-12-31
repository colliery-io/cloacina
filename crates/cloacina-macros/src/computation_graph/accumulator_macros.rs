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

//! The accumulator proc macros: `#[passthrough_accumulator]`,
//! `#[stream_accumulator]`, `#[batch_accumulator]`, `#[polling_accumulator]`
//! and `#[state_accumulator]`.
//!
//! In an embedded build, each macro generates an accumulator struct. Each
//! macro also submits an `AccumulatorEntry` in each build mode.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::{Ident, ItemFn, LitStr, Token, Type};

/// Emit the `AccumulatorEntry` inventory submission (CLOACINA-T-0896, the Rust
/// cdylib side). Thus a packaged Rust reactor reports the real kind and config
/// of this accumulator. Without it, the shell gives `passthrough`.
///
/// A `cfg` gate selects the path. In library mode, the path goes through
/// `cloacina`. In packaged mode, it goes to `cloacina-workflow-plugin`
/// directly. The reactor and graph submissions do the same.
/// `config_inserts` is a list of `__m.insert(...)` statements that fill the
/// config map, which has `String` keys.
fn accumulator_entry_submission(
    name_str: &str,
    accumulator_type: &str,
    config_inserts: TokenStream,
) -> TokenStream {
    crate::build_mode_scope(quote! {
        #[cfg(not(feature = "packaged"))]
        ::cloacina::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina::cloacina_workflow_plugin::AccumulatorEntry {
                name: #name_str,
                accumulator_type: #accumulator_type,
                config: || {
                    #[allow(unused_mut)]
                    let mut __m: ::std::collections::HashMap<String, String> =
                        ::std::collections::HashMap::new();
                    #config_inserts
                    __m
                },
            }
        }
        #[cfg(feature = "packaged")]
        ::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina_workflow_plugin::AccumulatorEntry {
                name: #name_str,
                accumulator_type: #accumulator_type,
                config: || {
                    #[allow(unused_mut)]
                    let mut __m: ::std::collections::HashMap<String, String> =
                        ::std::collections::HashMap::new();
                    #config_inserts
                    __m
                },
            }
        }
    })
}

/// The parsed arguments of `#[stream_accumulator(type = "...", topic = "...", ...)]`.
struct StreamAccumulatorArgs {
    backend_type: String,
    topic: String,
    group: Option<String>,
    state_type: Option<Type>,
}

impl Parse for StreamAccumulatorArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut backend_type = None;
        let mut topic = None;
        let mut group = None;
        let mut state_type = None;

        while !input.is_empty() {
            // `parse_any`: the first key, `type`, is a keyword, which a plain
            // `Ident` parse refuses (CLOACINA-T-1228).
            let key: Ident = syn::ext::IdentExt::parse_any(input)?;
            input.parse::<Token![=]>()?;

            match key.to_string().as_str() {
                "type" => {
                    let val: LitStr = input.parse()?;
                    backend_type = Some(val.value());
                }
                "topic" => {
                    let val: LitStr = input.parse()?;
                    topic = Some(val.value());
                }
                "group" => {
                    let val: LitStr = input.parse()?;
                    group = Some(val.value());
                }
                "state" => {
                    let ty: Type = input.parse()?;
                    state_type = Some(ty);
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown stream_accumulator argument '{}'", other),
                    ));
                }
            }

            let _ = input.parse::<Token![,]>();
        }

        Ok(StreamAccumulatorArgs {
            backend_type: backend_type.ok_or_else(|| {
                syn::Error::new(proc_macro2::Span::call_site(), "missing 'type' argument")
            })?,
            topic: topic.ok_or_else(|| {
                syn::Error::new(proc_macro2::Span::call_site(), "missing 'topic' argument")
            })?,
            group,
            state_type,
        })
    }
}

/// Generate code for `#[passthrough_accumulator]`.
///
/// It takes a function `fn name(event: EventType) -> OutputType`. It generates
/// a struct that implements `Accumulator`, with no event loop (socket only).
pub fn passthrough_accumulator_impl(
    _args: TokenStream,
    input: TokenStream,
) -> syn::Result<TokenStream> {
    let func: ItemFn = syn::parse2(input)?;
    let fn_name = &func.sig.ident;
    let struct_name = format_ident!("{}Accumulator", pascal_case(&fn_name.to_string()));

    // Extract the function's input and output types from the signature
    let inputs = &func.sig.inputs;
    let output = &func.sig.output;

    // Get the event type from the first parameter
    let event_type = extract_first_param_type(inputs)?;

    // Get the output type from the return type
    let output_type = extract_return_type(output)?;

    let name_str = fn_name.to_string();
    let submission = accumulator_entry_submission(&name_str, "passthrough", quote! {});

    Ok(quote! {
        // Keep the original function (both modes).
        #func

        // A packaged crate does not use this type.
        #[allow(dead_code)]
        pub struct #struct_name;

        #[allow(unexpected_cfgs)]
        const _: () = {
            // Embedded-only: the generated `Accumulator` impl uses `cloacina::` paths
            // and is unused on the packaged path (the host provides the accumulator
            // runtime; the kind + config travel via the `AccumulatorEntry` inventory).
            // Gating it out lets the macro compile in lean packaged crates that don't
            // depend on the `cloacina` umbrella (CLOACINA-T-0896).

            #[cfg(not(feature = "packaged"))]
            #[async_trait::async_trait]
            impl ::cloacina::__macro_support::Accumulator for #struct_name {
                type Output = #output_type;

                fn process(&mut self, event: Vec<u8>) -> Option<Self::Output> {
                    // CLOACINA-T-1210: an event that is not the event type is
                    // logged and counted, not dropped with no sign.
                    let parsed: #event_type = match cloacina::serde_json::from_slice(&event) {
                        Ok(parsed) => parsed,
                        Err(e) => {
                            ::cloacina::__macro_support::record_dropped_event(
                                #name_str, "passthrough", &e,
                            );
                            return None;
                        }
                    };
                    Some(#fn_name(parsed))
                }

                // No run() override — socket-only (passthrough)
            }
        };

        #submission
    })
}

/// Generate code for `#[stream_accumulator(type = "...", topic = "...")]`.
///
/// It takes a function and generates a struct that implements `Accumulator`,
/// with an event loop on a stream backend.
pub fn stream_accumulator_impl(args: TokenStream, input: TokenStream) -> syn::Result<TokenStream> {
    let parsed_args: StreamAccumulatorArgs = syn::parse2(args)?;
    let func: ItemFn = syn::parse2(input)?;
    let fn_name = &func.sig.ident;
    let struct_name = format_ident!("{}Accumulator", pascal_case(&fn_name.to_string()));

    let inputs = &func.sig.inputs;
    let output = &func.sig.output;

    let event_type = extract_first_param_type(inputs)?;
    let output_type = extract_return_type(output)?;

    let backend_type_str = &parsed_args.backend_type;
    let topic_str = &parsed_args.topic;
    let group_str = parsed_args
        .group
        .unwrap_or_else(|| format!("{}_group", fn_name));

    let name_str = fn_name.to_string();
    let submission = accumulator_entry_submission(
        &name_str,
        "stream",
        quote! {
            __m.insert("type".to_string(), #backend_type_str.to_string());
            __m.insert("topic".to_string(), #topic_str.to_string());
            __m.insert("group".to_string(), #group_str.to_string());
        },
    );

    // Check if stateful (has a state parameter)
    let has_state = parsed_args.state_type.is_some();

    if has_state {
        let state_type = parsed_args.state_type.unwrap();
        Ok(quote! {
            #func

            // A packaged crate does not use this type.
            #[allow(dead_code)]
            pub struct #struct_name {
                pub state: #state_type,
                pub backend_type: String,
                pub topic: String,
                pub group: String,
            }

            #[allow(unexpected_cfgs)]
            const _: () = {
                #[cfg(not(feature = "packaged"))]
                impl #struct_name {
                    pub fn new(initial_state: #state_type) -> Self {
                        Self {
                            state: initial_state,
                            backend_type: #backend_type_str.to_string(),
                            topic: #topic_str.to_string(),
                            group: #group_str.to_string(),
                        }
                    }
                }

                #[cfg(not(feature = "packaged"))]
                #[async_trait::async_trait]
                impl ::cloacina::__macro_support::Accumulator for #struct_name {
                    type Output = #output_type;

                    fn process(&mut self, event: Vec<u8>) -> Option<Self::Output> {
                        // CLOACINA-T-1210: logged and counted when dropped.
                        let parsed: #event_type = match cloacina::serde_json::from_slice(&event) {
                            Ok(parsed) => parsed,
                            Err(e) => {
                                ::cloacina::__macro_support::record_dropped_event(
                                    #name_str, "stream", &e,
                                );
                                return None;
                            }
                        };
                        Some(#fn_name(parsed, &mut self.state))
                    }

                    // CLOACINA-T-1228: the state is loaded from the accumulator's
                    // checkpoint at start (the initial state stays when none is
                    // saved) and saved after each event.
                    async fn init(
                        &mut self,
                        ctx: &::cloacina::__macro_support::AccumulatorContext,
                    ) -> Result<(), ::cloacina::__macro_support::AccumulatorError> {
                        if let Some(handle) = &ctx.checkpoint {
                            match handle.load::<#state_type>().await {
                                Ok(Some(saved)) => self.state = saved,
                                Ok(None) => {}
                                Err(e) => ::cloacina::__macro_support::tracing::warn!(
                                    name = %ctx.name,
                                    "stream accumulator state could not be loaded; starting from the initial state: {}",
                                    e
                                ),
                            }
                        }
                        Ok(())
                    }

                    async fn save_state(
                        &mut self,
                        ctx: &::cloacina::__macro_support::AccumulatorContext,
                    ) -> Result<(), ::cloacina::__macro_support::AccumulatorError> {
                        match &ctx.checkpoint {
                            Some(handle) => handle.save(&self.state).await,
                            None => Ok(()),
                        }
                    }
                }
            };

            #submission
        })
    } else {
        Ok(quote! {
            #func

            // A packaged crate does not use this type.
            #[allow(dead_code)]
            pub struct #struct_name {
                pub backend_type: String,
                pub topic: String,
                pub group: String,
            }

            #[allow(unexpected_cfgs)]
            const _: () = {
                #[cfg(not(feature = "packaged"))]
                impl #struct_name {
                    pub fn new() -> Self {
                        Self {
                            backend_type: #backend_type_str.to_string(),
                            topic: #topic_str.to_string(),
                            group: #group_str.to_string(),
                        }
                    }
                }

                #[cfg(not(feature = "packaged"))]
                impl Default for #struct_name {
                    fn default() -> Self {
                        Self::new()
                    }
                }

                #[cfg(not(feature = "packaged"))]
                #[async_trait::async_trait]
                impl ::cloacina::__macro_support::Accumulator for #struct_name {
                    type Output = #output_type;

                    fn process(&mut self, event: Vec<u8>) -> Option<Self::Output> {
                        // CLOACINA-T-1210: logged and counted when dropped.
                        let parsed: #event_type = match cloacina::serde_json::from_slice(&event) {
                            Ok(parsed) => parsed,
                            Err(e) => {
                                ::cloacina::__macro_support::record_dropped_event(
                                    #name_str, "stream", &e,
                                );
                                return None;
                            }
                        };
                        Some(#fn_name(parsed))
                    }
                }
            };

            #submission
        })
    }
}

/// The parsed arguments of `#[polling_accumulator(interval = "...", timeout = "...")]`.
struct PollingAccumulatorArgs {
    interval_str: String,
    /// CLOACINA-T-1378: the time limit of one poll of a packaged accumulator.
    timeout_str: Option<String>,
}

impl Parse for PollingAccumulatorArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut interval_str = None;
        let mut timeout_str = None;

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;

            match key.to_string().as_str() {
                "interval" => {
                    let val: LitStr = input.parse()?;
                    interval_str = Some(val.value());
                }
                "timeout" => {
                    let val: LitStr = input.parse()?;
                    if parse_duration_ms(&val.value())? == 0 {
                        return Err(syn::Error::new(
                            val.span(),
                            "the timeout of a polling_accumulator must be more than zero",
                        ));
                    }
                    timeout_str = Some(val.value());
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown polling_accumulator argument '{}'", other),
                    ));
                }
            }

            let _ = input.parse::<Token![,]>();
        }

        Ok(PollingAccumulatorArgs {
            interval_str: interval_str.ok_or_else(|| {
                syn::Error::new(
                    proc_macro2::Span::call_site(),
                    "missing 'interval' argument (e.g., interval = \"5s\")",
                )
            })?,
            timeout_str,
        })
    }
}

/// Parse a duration string, for example "5s", "100ms" or "1m", into milliseconds.
fn parse_duration_ms(s: &str) -> syn::Result<u64> {
    let s = s.trim();
    if let Some(val) = s.strip_suffix("ms") {
        val.parse::<u64>()
            .map_err(|_| syn::Error::new(proc_macro2::Span::call_site(), "invalid ms value"))
    } else if let Some(val) = s.strip_suffix('s') {
        val.parse::<u64>()
            .map(|v| v * 1000)
            .map_err(|_| syn::Error::new(proc_macro2::Span::call_site(), "invalid s value"))
    } else if let Some(val) = s.strip_suffix('m') {
        val.parse::<u64>()
            .map(|v| v * 60_000)
            .map_err(|_| syn::Error::new(proc_macro2::Span::call_site(), "invalid m value"))
    } else {
        Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            format!("invalid interval '{}'. Use suffix: ms, s, or m", s),
        ))
    }
}

/// Generate code for `#[polling_accumulator(interval = "5s")]`.
///
/// It takes an async function `async fn name() -> Option<OutputType>`. It
/// generates a struct that implements `PollingAccumulator`. In a package, it
/// also gives the poll function to the package shell (CLOACINA-T-1378). There,
/// `timeout = "10s"` is the time limit of one poll.
pub fn polling_accumulator_impl(args: TokenStream, input: TokenStream) -> syn::Result<TokenStream> {
    let parsed_args: PollingAccumulatorArgs = syn::parse2(args)?;
    let func: ItemFn = syn::parse2(input)?;
    let fn_name = &func.sig.ident;
    let struct_name = format_ident!("{}Accumulator", pascal_case(&fn_name.to_string()));

    let output = &func.sig.output;
    let output_type = extract_return_type(output)?;

    // The return type should be Option<T> — extract the inner T
    let inner_type = extract_option_inner(&output_type)?;

    let interval_ms = parse_duration_ms(&parsed_args.interval_str)?;

    let name_str = fn_name.to_string();
    // Carry the ORIGINAL interval string ("5s") — the packaged config parser
    // (`polling_interval_from_config`) re-parses it via `parse_duration_str`.
    let interval_str = &parsed_args.interval_str;
    // CLOACINA-T-1378: the time limit of one poll, when the accumulator sets
    // one. The host reads it (`polling_limit_from_config`).
    let timeout_insert = parsed_args.timeout_str.as_ref().map(|timeout| {
        quote! { __m.insert("timeout".to_string(), #timeout.to_string()); }
    });
    let submission = accumulator_entry_submission(
        &name_str,
        "polling",
        quote! {
            __m.insert("interval".to_string(), #interval_str.to_string());
            #timeout_insert
        },
    );

    // CLOACINA-T-1378: the poll function for the package shell, so a host can
    // run the poll of a packaged accumulator (`invoke_accumulator_poll`). Its
    // value crosses the plugin boundary as JSON text.
    let poll_entry_fn = format_ident!("__cloacina_poll_entry_{}", fn_name);
    let poll_entry = |plugin: TokenStream| {
        quote! {
            #[doc(hidden)]
            fn #poll_entry_fn() -> #plugin::AccumulatorPollFuture {
                ::std::boxed::Box::pin(async {
                    match #fn_name().await {
                        ::core::option::Option::Some(value) => {
                            #plugin::serde_json::to_string(&value)
                                .map(::core::option::Option::Some)
                                .map_err(|e| e.to_string())
                        }
                        ::core::option::Option::None => Ok(::core::option::Option::None),
                    }
                })
            }
            #plugin::inventory::submit! {
                #plugin::PollingAccumulatorEntry {
                    name: #name_str,
                    poll: #poll_entry_fn,
                }
            }
        }
    };
    let poll_entry_packaged = poll_entry(quote! { ::cloacina_workflow_plugin });

    Ok(quote! {
        #func

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(feature = "packaged")]
            const _: () = {
                #poll_entry_packaged
            };
        };

        // A packaged crate does not use this type.
        #[allow(dead_code)]
        pub struct #struct_name;

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(not(feature = "packaged"))]
            #[async_trait::async_trait]
            impl ::cloacina::__macro_support::PollingAccumulator for #struct_name {
                type Output = #inner_type;

                async fn poll(&mut self) -> Option<Self::Output> {
                    #fn_name().await
                }

                fn interval(&self) -> std::time::Duration {
                    std::time::Duration::from_millis(#interval_ms)
                }
            }
        };

        #submission
    })
}

/// The parsed arguments of `#[batch_accumulator(flush_interval = "...")]`.
struct BatchAccumulatorArgs {
    flush_interval_str: String,
    max_buffer_size: Option<usize>,
}

impl Parse for BatchAccumulatorArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut flush_interval_str = None;
        let mut max_buffer_size = None;

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;

            match key.to_string().as_str() {
                "flush_interval" => {
                    let val: LitStr = input.parse()?;
                    flush_interval_str = Some(val.value());
                }
                "max_buffer_size" => {
                    let val: syn::LitInt = input.parse()?;
                    max_buffer_size = Some(val.base10_parse::<usize>()?);
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown batch_accumulator argument '{}'", other),
                    ));
                }
            }

            let _ = input.parse::<Token![,]>();
        }

        Ok(BatchAccumulatorArgs {
            flush_interval_str: flush_interval_str.ok_or_else(|| {
                syn::Error::new(
                    proc_macro2::Span::call_site(),
                    "missing 'flush_interval' argument",
                )
            })?,
            max_buffer_size,
        })
    }
}

/// Generate code for `#[batch_accumulator(flush_interval = "5s")]`.
///
/// It takes a function `fn name(events: Vec<EventType>) -> Option<OutputType>`.
/// It generates a struct that implements `BatchAccumulator`.
pub fn batch_accumulator_impl(args: TokenStream, input: TokenStream) -> syn::Result<TokenStream> {
    let parsed_args: BatchAccumulatorArgs = syn::parse2(args)?;
    let func: ItemFn = syn::parse2(input)?;
    let fn_name = &func.sig.ident;
    let struct_name = format_ident!("{}Accumulator", pascal_case(&fn_name.to_string()));

    let inputs = &func.sig.inputs;
    let output = &func.sig.output;

    let event_type = extract_first_param_type(inputs)?;
    // Event type is Vec<T> — extract inner T
    let inner_event_type = extract_vec_inner(&event_type)?;

    let output_type = extract_return_type(output)?;
    // Return type is Option<T> — extract inner T
    let inner_output_type = extract_option_inner(&output_type)?;

    let flush_interval_ms = parse_duration_ms(&parsed_args.flush_interval_str)?;

    let max_buffer_size_expr = match parsed_args.max_buffer_size {
        Some(size) => quote! { Some(#size) },
        None => quote! { None },
    };

    let name_str = fn_name.to_string();
    // Carry the ORIGINAL flush_interval string ("5s") + max_buffer_size — the
    // packaged config parser (`batch_config_from_config`) re-parses them.
    let flush_interval_str = &parsed_args.flush_interval_str;
    let mut config_inserts =
        quote! { __m.insert("flush_interval".to_string(), #flush_interval_str.to_string()); };
    if let Some(max) = parsed_args.max_buffer_size {
        config_inserts
            .extend(quote! { __m.insert("max_buffer_size".to_string(), #max.to_string()); });
    }
    let submission = accumulator_entry_submission(&name_str, "batch", config_inserts);

    Ok(quote! {
        #func

        // A packaged crate does not use this type.
        #[allow(dead_code)]
        pub struct #struct_name;

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(not(feature = "packaged"))]
            #[async_trait::async_trait]
            impl ::cloacina::__macro_support::BatchAccumulator for #struct_name {
                type Output = #inner_output_type;

                fn process_batch(&mut self, events: Vec<Vec<u8>>) -> Option<Self::Output> {
                    // CLOACINA-T-1210: each event that is not the event type is
                    // logged and counted; the batch keeps the others.
                    let parsed: Vec<#inner_event_type> = events
                        .iter()
                        .filter_map(|raw| match cloacina::serde_json::from_slice(raw) {
                            Ok(parsed) => Some(parsed),
                            Err(e) => {
                                ::cloacina::__macro_support::record_dropped_event(
                                    #name_str, "batch", &e,
                                );
                                None
                            }
                        })
                        .collect();
                    #fn_name(parsed)
                }
            }

            #[cfg(not(feature = "packaged"))]
            impl #struct_name {
                pub fn config() -> ::cloacina::__macro_support::BatchAccumulatorConfig {
                    ::cloacina::__macro_support::BatchAccumulatorConfig {
                        flush_interval: Some(std::time::Duration::from_millis(#flush_interval_ms)),
                        max_buffer_size: #max_buffer_size_expr,
                    }
                }
            }
        };

        #submission
    })
}

/// Get the inner type `T` of `Vec<T>`.
fn extract_vec_inner(ty: &Type) -> syn::Result<Type> {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
        && segment.ident == "Vec"
        && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
    {
        return Ok(inner.clone());
    }
    Err(syn::Error::new(
        proc_macro2::Span::call_site(),
        "batch_accumulator function's first parameter must be Vec<T>",
    ))
}

/// Get the inner type `T` of `Option<T>`.
fn extract_option_inner(ty: &Type) -> syn::Result<Type> {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
        && segment.ident == "Option"
        && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
    {
        return Ok(inner.clone());
    }
    Err(syn::Error::new(
        proc_macro2::Span::call_site(),
        "polling_accumulator function must return Option<T>",
    ))
}

/// The parsed arguments of `#[state_accumulator(capacity = N)]`.
struct StateAccumulatorArgs {
    capacity: i32,
}

impl Parse for StateAccumulatorArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut capacity = None;

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;

            match key.to_string().as_str() {
                "capacity" => {
                    let neg = input.peek(Token![-]);
                    if neg {
                        input.parse::<Token![-]>()?;
                        let lit: syn::LitInt = input.parse()?;
                        capacity = Some(-(lit.base10_parse::<i32>()?));
                    } else {
                        let lit: syn::LitInt = input.parse()?;
                        capacity = Some(lit.base10_parse::<i32>()?);
                    }
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown state_accumulator argument '{}'", other),
                    ));
                }
            }

            let _ = input.parse::<Token![,]>();
        }

        Ok(StateAccumulatorArgs {
            capacity: capacity.ok_or_else(|| {
                syn::Error::new(
                    proc_macro2::Span::call_site(),
                    "missing 'capacity' argument",
                )
            })?,
        })
    }
}

/// Generate code for `#[state_accumulator(capacity = N)]`.
///
/// It takes a function `fn name() -> VecDeque<T>`, with a body. It generates
/// a `StateAccumulator<T>` that the data access layer persists.
///
/// ```rust,ignore
/// #[state_accumulator(capacity = 10)]
/// fn previous_outputs() -> VecDeque<DecisionOutput> { VecDeque::new() }
/// ```
pub fn state_accumulator_impl(args: TokenStream, input: TokenStream) -> syn::Result<TokenStream> {
    let parsed_args: StateAccumulatorArgs = syn::parse2(args)?;
    let func: ItemFn = syn::parse2(input)?;
    let fn_name = &func.sig.ident;
    let struct_name = format_ident!("{}StateAccumulator", pascal_case(&fn_name.to_string()));

    let output = &func.sig.output;
    let return_type = extract_return_type(output)?;

    // Extract the inner type T from VecDeque<T>
    let inner_type = extract_vecdeque_inner(&return_type)?;

    let capacity = parsed_args.capacity;
    let name_str = fn_name.to_string();
    let submission = accumulator_entry_submission(
        &name_str,
        "state",
        quote! { __m.insert("capacity".to_string(), #capacity.to_string()); },
    );

    Ok(quote! {
        #func

        // A packaged crate does not use this type.
        #[allow(dead_code)]
        pub struct #struct_name;

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(not(feature = "packaged"))]
            impl #struct_name {
                pub fn create() -> ::cloacina::__macro_support::StateAccumulator<#inner_type> {
                    ::cloacina::__macro_support::StateAccumulator::new(#capacity)
                }

                pub fn name() -> &'static str {
                    #name_str
                }
            }
        };

        #submission
    })
}

/// Get the inner type `T` of `VecDeque<T>`.
fn extract_vecdeque_inner(ty: &Type) -> syn::Result<Type> {
    if let syn::Type::Path(type_path) = ty
        && let Some(segment) = type_path.path.segments.last()
        && segment.ident == "VecDeque"
        && let syn::PathArguments::AngleBracketed(args) = &segment.arguments
        && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
    {
        return Ok(inner.clone());
    }
    Err(syn::Error::new(
        proc_macro2::Span::call_site(),
        "state_accumulator function must return VecDeque<T>",
    ))
}

/// Convert snake_case to PascalCase.
fn pascal_case(s: &str) -> String {
    s.split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect()
}

/// Get the type of the first function parameter.
fn extract_first_param_type(
    inputs: &syn::punctuated::Punctuated<syn::FnArg, Token![,]>,
) -> syn::Result<Type> {
    let first = inputs.first().ok_or_else(|| {
        syn::Error::new(
            proc_macro2::Span::call_site(),
            "accumulator function must have at least one parameter (event type)",
        )
    })?;

    match first {
        syn::FnArg::Typed(pat_type) => Ok((*pat_type.ty).clone()),
        syn::FnArg::Receiver(_) => Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "accumulator function cannot have &self parameter",
        )),
    }
}

/// Get the return type of a function signature.
fn extract_return_type(output: &syn::ReturnType) -> syn::Result<Type> {
    match output {
        syn::ReturnType::Type(_, ty) => Ok((**ty).clone()),
        syn::ReturnType::Default => Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            "accumulator function must have a return type",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pascal_case() {
        assert_eq!(pascal_case("alpha"), "Alpha");
        assert_eq!(pascal_case("my_accumulator"), "MyAccumulator");
        assert_eq!(pascal_case("a_b_c"), "ABC");
    }

    /// CLOACINA-T-1378: in a package, the macro gives the poll function to
    /// the package shell. The entry of the accumulator carries the interval
    /// and the time limit.
    #[test]
    fn a_polling_accumulator_gives_its_poll_function_to_the_package_shell() {
        let out = polling_accumulator_impl(
            quote! { interval = "5s", timeout = "10s" },
            quote! { async fn rate() -> Option<Rate> { None } },
        )
        .expect("expands")
        .to_string();
        assert!(out.contains("PollingAccumulatorEntry"), "{out}");
        assert!(out.contains("__cloacina_poll_entry_rate"), "{out}");
        assert!(out.contains("\"interval\""), "{out}");
        assert!(out.contains("\"timeout\""), "{out}");
        assert!(out.contains("\"10s\""), "{out}");

        let no_limit = polling_accumulator_impl(
            quote! { interval = "5s" },
            quote! { async fn rate() -> Option<Rate> { None } },
        )
        .expect("expands")
        .to_string();
        assert!(!no_limit.contains("\"timeout\""), "{no_limit}");
    }

    #[test]
    fn a_polling_accumulator_refuses_a_timeout_of_zero_or_an_unknown_argument() {
        let function = || quote! { async fn rate() -> Option<Rate> { None } };
        let zero = polling_accumulator_impl(quote! { interval = "5s", timeout = "0s" }, function())
            .expect_err("zero");
        assert!(zero.to_string().contains("more than zero"), "{zero}");
        let unknown =
            polling_accumulator_impl(quote! { interval = "5s", limit = "1s" }, function())
                .expect_err("unknown");
        assert!(
            unknown
                .to_string()
                .contains("unknown polling_accumulator argument 'limit'"),
            "{unknown}"
        );
    }
}
