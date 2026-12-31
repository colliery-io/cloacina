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

//! The `#[constructor]` authoring macro (CLOACINA-T-0826).
//!
//! An author writes a constructor in the clean form. The macro generates the
//! code that the fidius constructor contract needs. The loader
//! (`crates/cloacina/src/registry/loader/constructor_loader.rs`) reads that
//! contract. The macro generates these items:
//!
//! 1. A generated `Config` struct with the `#[config]` fields, and an
//!    object-safe member (`impl <Kind>Object`). The single method of the member
//!    deserializes the `*Invocation` of the kind. For a task, it reads the
//!    declared `#[param]` fields from the task context, as required or optional.
//!    It runs the author body with the `#[config]` fields bound. Then it
//!    serializes the `*Outcome`. The `#[plugin_interface] <Kind>Constructor`
//!    trait and its `#[plugin_impl]` come from `constructor_provider!`.
//! 2. `__constructor_make`, which decodes the `#[config]` fields one time at
//!    load. The `configure` of the provider shell calls it.
//! 3. The associated function `__constructor_manifest() -> ConstructorManifest`.
//!    The manifest has `primitive_kind`, `name`, `version`, `interface`,
//!    `config_fields`, and `params: Vec<InputSlot>` from the `#[param]` fields.
//!    `params` has the `InputSlot` shape of COLLIERY-I-0127. The macro cannot
//!    write a file. `__provider_manifest()` of the provider shell collects
//!    this manifest, and packaging (CLOACINA-T-0827) writes it to `provider.json`.
//!
//! ## Author surface (the `task` kind, tested from end to end)
//!
//! ```rust,ignore
//! #[constructor(kind = task, name = "prefix", version = "0.1.0")]
//! struct Prefix {
//!     #[config] prefix: String,          // bound once per instance
//!     #[param(required)] name: String,   // declared input, pulled from context
//! }
//! impl Prefix {
//!     fn execute(&self) -> Result<(), ConstructorError> {   // the ONLY thing written
//!         self.set("result", format!("{}{}", self.prefix, self.name));
//!         Ok(())
//!     }
//! }
//! ```
//!
//! ## `fn` or `async fn` (CLOACINA-T-1304)
//!
//! An author can write a `task` `execute` body or a `trigger` `poll` body as
//! `fn` or as `async fn`. The macro does not see the body, because the body is
//! in a different `impl` block. It makes a future from the value that the call
//! gives (`__private::Body`). In both cases, `TaskObject::execute` and
//! `TriggerObject::poll` of the member are async.
//!
//! A `trigger` body also has a cursor (COLLIERY-I-0700 D2). `self.cursor()`
//! gives the value that the last poll returned. `self.set_cursor(v)` sets the
//! value for the next poll. A poll that does not call `set_cursor` keeps the
//! cursor it got. A failed poll returns no cursor.
//!
//! The `__constructor_make` that decodes the config is under a `cfg` gate:
//! `target_arch = "wasm32"`, or a native build with the `native` feature. The
//! other items have no gate. Thus the same crate also compiles on the host
//! without the `native` feature. Packaging or a host harness can then read
//! the manifest without the WASM-only exports.
//!
//! ## Kinds
//!
//! Each kind has its own fidius interface trait and body method. The macro
//! generates all four kinds, and fixtures test them: `task` (CLOACINA-T-0826),
//! `accumulator` and `reactor` (CLOACINA-T-0828), and `trigger` (CLOACINA-T-0829).
//!
//! | kind          | trait                    | body fn    | wire in / out                                  |
//! |---------------|--------------------------|------------|------------------------------------------------|
//! | `task`        | `TaskConstructor`        | `execute`  | `TaskInvocation` / `TaskOutcome`               |
//! | `trigger`     | `TriggerConstructor`     | `poll`     | `TriggerInvocation` / `PollOutcome`            |
//! | `accumulator` | `AccumulatorConstructor` | `ingest`   | `AccumulatorInvocation` / `AccumulatorOutcome` |
//! | `reactor`     | `ReactorConstructor`     | `evaluate` | `ReactorInvocation` / `ReactorOutcome`         |
//!
//! A `task` reads `#[param]` fields from a context and writes outputs with
//! `set`/`get`. An `accumulator` or a `reactor` gets its payload as the body
//! argument. It returns the boundary or the fire context directly. Thus it
//! takes only `#[config]` fields; see [`expand_event_kind`]. A `trigger`
//! ([`expand_trigger`]) gets no task context either, so it also takes only
//! `#[config]` fields. It keeps the `set`/`get` buffer to make the fire context.
//!
//! A consumer uses a constructor in a workflow with `constructor!(...)`. That
//! part of CLOACINA-T-0829 is in `registry::loader::constructor_loader` of
//! `cloacina` and in `workflow_attr` of `cloacina-macros`.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{
    Data, DeriveInput, Fields, Ident, LitStr, Path, Result as SynResult, Token, Type,
    parse::{Parse, ParseStream},
    parse_macro_input,
};

/// The Cloacina primitive that the constructor plugs into.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Task,
    Trigger,
    Accumulator,
    Reactor,
}

impl Kind {
    fn from_ident(id: &Ident) -> SynResult<Self> {
        match id.to_string().as_str() {
            "task" => Ok(Kind::Task),
            "trigger" => Ok(Kind::Trigger),
            "accumulator" => Ok(Kind::Accumulator),
            "reactor" => Ok(Kind::Reactor),
            other => Err(syn::Error::new(
                id.span(),
                format!(
                    "unknown constructor kind `{other}`; expected one of: task, trigger, accumulator, reactor"
                ),
            )),
        }
    }

    /// The default fidius interface name. The `interface` of `package.toml`
    /// and the manifest carry this kebab-case name.
    fn interface(self) -> &'static str {
        match self {
            Kind::Task => "task-constructor",
            Kind::Trigger => "trigger-constructor",
            Kind::Accumulator => "accumulator-constructor",
            Kind::Reactor => "reactor-constructor",
        }
    }

    fn primitive_kind_variant(self) -> Ident {
        let name = match self {
            Kind::Task => "Task",
            Kind::Trigger => "Trigger",
            Kind::Accumulator => "Accumulator",
            Kind::Reactor => "Reactor",
        };
        format_ident!("{name}")
    }
}

/// The parsed arguments of `#[constructor(...)]`.
struct ConstructorArgs {
    kind: Kind,
    name: String,
    version: String,
    /// The path of the constructor contract crate (default `::cloacina_constructor_contract`).
    contract: Path,
    /// The fidius guest crate that the fidius macros get (default `fidius_guest`).
    fidius_crate: String,
    interface: Option<String>,
    /// `None`: the kind's version from the contract crate.
    interface_version: Option<u32>,
    description: Option<String>,
    author: Option<String>,
    /// CLOACINA-T-0904: `mode = stream` on `kind = accumulator` makes the member
    /// a stream accumulator, which owns its loop. The author writes
    /// `fn source(&self) -> impl Iterator<Item = String>`, not the per-event
    /// `fn ingest`. The value is `false` (per-event) for each other case.
    stream: bool,
    /// CLOACINA-T-1323: `acked = true` on a stream accumulator. The author
    /// writes `fn source_acked(&self) -> (impl Iterator<Item = String>, impl
    /// Fn(u64))` in place of `fn source`. The host tells the function how
    /// many items it stored.
    acked: bool,
}

impl Parse for ConstructorArgs {
    fn parse(input: ParseStream) -> SynResult<Self> {
        let mut kind: Option<Kind> = None;
        let mut name: Option<String> = None;
        let mut version: Option<String> = None;
        let mut contract: Option<Path> = None;
        let mut fidius_crate: Option<String> = None;
        let mut interface: Option<String> = None;
        let mut interface_version: Option<u32> = None;
        let mut description: Option<String> = None;
        let mut author: Option<String> = None;
        let mut stream = false;
        let mut acked = false;

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            match key.to_string().as_str() {
                "kind" => {
                    let id: Ident = input.parse()?;
                    kind = Some(Kind::from_ident(&id)?);
                }
                "mode" => {
                    // CLOACINA-T-0904: `mode = stream` (loop-owning) vs the default
                    // `mode = per_event`. Only meaningful for `kind = accumulator`.
                    let id: Ident = input.parse()?;
                    stream = match id.to_string().as_str() {
                        "stream" => true,
                        "per_event" => false,
                        other => {
                            return Err(syn::Error::new(
                                id.span(),
                                format!(
                                    "unknown constructor `mode = {other}`; expected `stream` or `per_event`"
                                ),
                            ));
                        }
                    };
                }
                "acked" => acked = input.parse::<syn::LitBool>()?.value,
                "name" => name = Some(input.parse::<LitStr>()?.value()),
                "version" => version = Some(input.parse::<LitStr>()?.value()),
                "contract" => contract = Some(input.parse::<Path>()?),
                "fidius_crate" => fidius_crate = Some(input.parse::<LitStr>()?.value()),
                "interface" => interface = Some(input.parse::<LitStr>()?.value()),
                "interface_version" => {
                    interface_version = Some(input.parse::<syn::LitInt>()?.base10_parse()?)
                }
                "description" => description = Some(input.parse::<LitStr>()?.value()),
                "author" => author = Some(input.parse::<LitStr>()?.value()),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown #[constructor] argument `{other}`; valid: kind, mode, acked, name, version, contract, fidius_crate, interface, interface_version, description, author"
                        ),
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        let kind =
            kind.ok_or_else(|| syn::Error::new(input.span(), "#[constructor] requires `kind`"))?;
        let name =
            name.ok_or_else(|| syn::Error::new(input.span(), "#[constructor] requires `name`"))?;
        let version = version
            .ok_or_else(|| syn::Error::new(input.span(), "#[constructor] requires `version`"))?;
        let contract =
            contract.unwrap_or_else(|| syn::parse_quote!(::cloacina_constructor_contract));
        let fidius_crate = fidius_crate.unwrap_or_else(|| "fidius_guest".to_string());

        if stream && kind != Kind::Accumulator {
            return Err(syn::Error::new(
                input.span(),
                "`mode = stream` is only supported for `kind = accumulator` (CLOACI-T-0904)",
            ));
        }

        if acked && !stream {
            return Err(syn::Error::new(
                input.span(),
                "`acked = true` is only supported with `mode = stream` (CLOACINA-T-1323)",
            ));
        }

        Ok(ConstructorArgs {
            acked,
            kind,
            name,
            version,
            contract,
            fidius_crate,
            interface,
            interface_version,
            description,
            author,
            stream,
        })
    }
}

impl ConstructorArgs {
    /// The `interface_version` of the manifest. It is the value that the author
    /// gave, or else the version constant of the kind in the contract crate.
    /// Task and trigger are 2 (CLOACINA-T-1304); the other kinds are 1.
    fn interface_version_tokens(&self) -> TokenStream2 {
        if let Some(v) = self.interface_version {
            return quote! { #v };
        }
        let contract = &self.contract;
        let constant = format_ident!(
            "{}",
            match self.kind {
                Kind::Task => "TASK_CONSTRUCTOR_INTERFACE_VERSION",
                Kind::Trigger => "TRIGGER_CONSTRUCTOR_INTERFACE_VERSION",
                Kind::Accumulator if self.stream =>
                    "STREAM_ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION",
                Kind::Accumulator => "ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION",
                Kind::Reactor => "REACTOR_CONSTRUCTOR_INTERFACE_VERSION",
            }
        );
        quote! { #contract::#constant }
    }
}

/// The call of a member body, as a future (CLOACINA-T-1304). The author can
/// write the body as `fn` or as `async fn`. `call` is the body call, for
/// example `__op.execute()`. The result is an expression to `.await`.
fn body_future(contract: &Path, call: TokenStream2) -> TokenStream2 {
    quote! {
        {
            #[allow(unused_imports)]
            use #contract::__private::{AsyncBody as _, SyncBody as _};
            #contract::__private::Body(::std::option::Option::Some(#call)).into_member_future()
        }
    }
}

/// One declared `#[param]` field.
struct ParamField {
    ident: Ident,
    ty: Type,
    required: bool,
    /// The inner `T` of `Option<T>` for an optional param. The schema uses it.
    inner_ty: Type,
}

/// One declared `#[config]` field.
struct ConfigField {
    ident: Ident,
    ty: Type,
    /// The default from `#[config(default = ...)]`, as JSON text.
    default: Option<String>,
}

/// The entry point of the `#[constructor]` attribute macro.
pub fn constructor_attr(args: TokenStream, input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(args as ConstructorArgs);
    let item = parse_macro_input!(input as DeriveInput);

    match expand(args, item) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// [`constructor_attr`] on `proc_macro2` tokens, so unit tests can call it.
#[cfg(test)]
pub(crate) fn constructor_attr2(args: TokenStream2, input: TokenStream2) -> TokenStream2 {
    syn::parse2::<ConstructorArgs>(args)
        .and_then(|args| expand(args, syn::parse2::<DeriveInput>(input)?))
        .unwrap_or_else(|e| e.to_compile_error())
}

fn expand(args: ConstructorArgs, item: DeriveInput) -> SynResult<TokenStream2> {
    match args.kind {
        Kind::Task => expand_task(args, item),
        Kind::Trigger => expand_trigger(args, item),
        // CLOACINA-T-0904: a stream accumulator (`mode = stream`) is a distinct
        // loop-owning shape (author writes `source`, not `ingest`).
        Kind::Accumulator if args.stream => expand_stream_accumulator(args, item),
        Kind::Accumulator | Kind::Reactor => expand_event_kind(args, item),
    }
}

fn expand_task(args: ConstructorArgs, item: DeriveInput) -> SynResult<TokenStream2> {
    let struct_ident = item.ident.clone();
    let struct_vis = item.vis.clone();

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[constructor] does not support generic constructor structs",
        ));
    }

    let data = match &item.data {
        Data::Struct(d) => d,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] must be applied to a struct",
            ));
        }
    };
    let named = match &data.fields {
        Fields::Named(n) => n,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] requires a struct with named fields",
            ));
        }
    };

    // Partition fields into #[config] / #[param] and re-emit them clean.
    let mut config_fields: Vec<ConfigField> = Vec::new();
    let mut param_fields: Vec<ParamField> = Vec::new();
    let mut clean_field_defs: Vec<TokenStream2> = Vec::new();

    for field in &named.named {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new_spanned(field, "field must be named"))?;
        let ty = field.ty.clone();

        let is_config = field.attrs.iter().any(|a| a.path().is_ident("config"));
        let param_attr = field.attrs.iter().find(|a| a.path().is_ident("param"));

        if is_config && param_attr.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "a field cannot be both #[config] and #[param]",
            ));
        }

        // Strip the helper attributes when re-emitting the field.
        let kept_attrs: Vec<&syn::Attribute> = field
            .attrs
            .iter()
            .filter(|a| !a.path().is_ident("config") && !a.path().is_ident("param"))
            .collect();
        let fvis = &field.vis;
        clean_field_defs.push(quote! { #(#kept_attrs)* #fvis #ident: #ty });

        if is_config {
            let default = config_default(field, &ty)?;
            config_fields.push(ConfigField { ident, ty, default });
        } else if let Some(attr) = param_attr {
            let required = parse_param_required(attr)?;
            let inner_ty = if required {
                ty.clone()
            } else {
                option_inner(&ty).ok_or_else(|| {
                    syn::Error::new_spanned(
                        &field.ty,
                        "an optional #[param] field must have type `Option<T>`",
                    )
                })?
            };
            param_fields.push(ParamField {
                ident,
                ty,
                required,
                inner_ty,
            });
        } else {
            return Err(syn::Error::new_spanned(
                field,
                "every #[constructor] field must be marked #[config] or #[param]",
            ));
        }
    }

    let contract = &args.contract;
    let op_name = &args.name;
    let op_version = &args.version;
    let interface = args
        .interface
        .clone()
        .unwrap_or_else(|| args.kind.interface().to_string());
    let interface_version = args.interface_version_tokens();
    let primitive_variant = args.kind.primitive_kind_variant();

    let description_tokens = opt_string(&args.description);
    let author_tokens = opt_string(&args.author);

    // ----- The author struct, re-emitted clean + an output buffer. -----
    let outputs_field = quote! {
        __constructor_outputs:
            ::std::sync::Mutex<::serde_json::Map<::std::string::String, ::serde_json::Value>>
    };
    // CLOACINA-T-1356: the incoming task context, so a body can read a key
    // that its config names (`self.input(..)`).
    let input_field = quote! {
        __constructor_input: ::serde_json::Map<::std::string::String, ::serde_json::Value>
    };
    let clean_struct = quote! {
        #struct_vis struct #struct_ident {
            #(#clean_field_defs,)*
            #outputs_field,
            #input_field,
        }
    };

    // Inherent `set` / `get` over the output buffer (what the author body calls).
    let set_get_impl = quote! {
        impl #struct_ident {
            /// Write an output key into the context the constructor returns.
            // Generated for the user's crate, which may not use it.
            #[allow(dead_code)]
            fn set(
                &self,
                key: impl ::std::convert::Into<::std::string::String>,
                value: impl ::std::convert::Into<::serde_json::Value>,
            ) {
                self.__constructor_outputs
                    .lock()
                    .unwrap_or_else(::std::sync::PoisonError::into_inner)
                    .insert(key.into(), value.into());
            }

            /// Read back a value previously written via `set`.
            #[allow(dead_code)]
            fn get(&self, key: &str) -> ::std::option::Option<::serde_json::Value> {
                self.__constructor_outputs
                    .lock()
                    .unwrap_or_else(::std::sync::PoisonError::into_inner)
                    .get(key)
                    .cloned()
            }

            /// Read a key of the incoming task context (CLOACINA-T-1356), for
            /// a key that is not a declared `#[param]`, such as one a config
            /// field names.
            #[allow(dead_code)]
            fn input(&self, key: &str) -> ::std::option::Option<&::serde_json::Value> {
                self.__constructor_input.get(key)
            }
        }
    };

    // ----- The generated Config (from #[config] fields). -----
    let config_ident = format_ident!("__{}Config", struct_ident);
    let config_field_defs = config_fields.iter().map(|c| {
        let id = &c.ident;
        let ty = &c.ty;
        quote! { pub #id: #ty }
    });
    let config_struct = quote! {
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #struct_vis struct #config_ident {
            #(#config_field_defs,)*
        }
    };

    // ----- Binding code: build the author struct per call. -----
    // Config fields are cloned out of the bound Config (binds once at load).
    let config_binds = config_fields.iter().map(|c| {
        let id = &c.ident;
        quote! { #id: ::std::clone::Clone::clone(&self.cfg.#id) }
    });
    // Param fields are pulled from the task context (required/optional honored).
    let param_binds = param_fields.iter().map(|p| {
        let id = &p.ident;
        let key = id.to_string();
        if p.required {
            let ty = &p.ty;
            quote! {
                #id: match __ctx.get(#key) {
                    ::std::option::Option::Some(__v) => match ::serde_json::from_value::<#ty>(__v.clone()) {
                        ::std::result::Result::Ok(__x) => __x,
                        ::std::result::Result::Err(__e) =>
                            return #contract::TaskOutcome::err(format!("param `{}`: {}", #key, __e)),
                    },
                    ::std::option::Option::None =>
                        return #contract::TaskOutcome::err(format!("context missing required param `{}`", #key)),
                }
            }
        } else {
            let inner = &p.inner_ty;
            quote! {
                #id: match __ctx.get(#key) {
                    ::std::option::Option::Some(__v) => match ::serde_json::from_value::<#inner>(__v.clone()) {
                        ::std::result::Result::Ok(__x) => ::std::option::Option::Some(__x),
                        ::std::result::Result::Err(__e) =>
                            return #contract::TaskOutcome::err(format!("param `{}`: {}", #key, __e)),
                    },
                    ::std::option::Option::None => ::std::option::Option::None,
                }
            }
        }
    });

    // ----- The generated manifest fn (host + wasm). -----
    let slot_exprs = param_fields.iter().map(|p| {
        let key = p.ident.to_string();
        let schema = json_schema_for(&p.inner_ty);
        if p.required {
            quote! { #contract::InputSlot::required(#key, #schema) }
        } else {
            quote! { #contract::InputSlot::optional(#key, #schema, ::std::option::Option::None) }
        }
    });
    let config_fields_lit = config_fields_tokens(contract, &config_fields);
    let configured_ident = format_ident!("__{}Configured", struct_ident);
    let fidius_crate_ident = format_ident!("{}", args.fidius_crate);

    // ----- Associated member metadata (CLOACINA-T-0837). -----
    //
    // Replaces the old free `pub fn __constructor_manifest()` (which name-collided
    // when two `#[constructor]`s shared a crate) with ASSOCIATED fns on the member
    // struct, so N members coexist. The crate-level `constructor_provider!` shell
    // aggregates `__constructor_manifest()` into `provider.json` and dispatches
    // `configure` by `__constructor_name()` → `__constructor_make()`.
    let assoc_impl = quote! {
        impl #struct_ident {
            /// The member's declared constructor name — the `constructor = "<name>"`
            /// selector a consumer writes and the shell dispatches on.
            // Generated for the user's crate, which may not use it.
            #[allow(dead_code)]
            pub fn __constructor_name() -> &'static str { #op_name }

            /// CLOACINA-T-0826/0837: the member's manifest entry. Always `pub` so the
            /// shell's `__provider_manifest()` (and a host packaging harness) can read
            /// it across crates.
            #[allow(dead_code)]
            pub fn __constructor_manifest() -> #contract::ConstructorManifest {
                #contract::ConstructorManifest {
                    name: #op_name.to_string(),
                    version: #op_version.to_string(),
                    primitive_kind: #contract::PrimitiveKind::#primitive_variant,
                    interface: #interface.to_string(),
                    interface_version: #interface_version,
                    params: ::std::vec![ #(#slot_exprs),* ],
                    config_fields: #config_fields_lit,
                    dependencies: ::std::vec::Vec::new(),
                    description: #description_tokens,
                    author: #author_tokens,
                }
            }

            /// Decode this member's bound `#[config]` from the wire bytes (the suite
            /// `configure` payload's per-member config slice) and box it as the
            /// object-safe member the shell dispatches to. WASM-guest only: it uses
            /// fidius's wire codec, which the host build does not link here.
            #[cfg(target_arch = "wasm32")]
            #[allow(dead_code)]
            pub fn __constructor_make(__bytes: &[u8]) -> ::std::boxed::Box<dyn #contract::TaskObject> {
                let __cfg: #config_ident = #fidius_crate_ident::wire::deserialize(__bytes)
                    .expect("constructor member: decode config");
                ::std::boxed::Box::new(#configured_ident { cfg: __cfg })
            }
            // COLLIERY-I-0138 (CLOACINA-T-0902/0903): the NATIVE provider shell (host
            // cdylib, `crate = fidius_core`) dispatches to this on non-wasm.
            // `fidius_core::wire` re-exports the same codec as `fidius_guest::wire`.
            // Gated on the `native` feature so a wasm-only provider's host
            // `emit_manifest` build (no fidius_core dep) doesn't compile it.
            #[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
            #[allow(dead_code)]
            pub fn __constructor_make(__bytes: &[u8]) -> ::std::boxed::Box<dyn #contract::TaskObject> {
                let __cfg: #config_ident = ::fidius_core::wire::deserialize(__bytes)
                    .expect("constructor member: decode config");
                ::std::boxed::Box::new(#configured_ident { cfg: __cfg })
            }
        }
    };

    // ----- The configured member + its object-safe `TaskObject` impl. -----
    //
    // Pure serde — emitted on ALL targets (the fidius `#[plugin_interface]` /
    // `#[plugin_impl]` glue that DRIVES this lives in the `constructor_provider!`
    // shell, so members carry no per-struct fidius interface and N can share one
    // component). The shell holds the selected member as `Box<dyn TaskObject>`.
    let task_body = body_future(contract, quote! { __op.execute() });
    let member_impl = quote! {
        pub struct #configured_ident {
            cfg: #config_ident,
        }

        // CLOACINA-T-1608: a test builds the member from JSON config, with no
        // generated name (`cloacina-testing`).
        #[cfg(not(target_arch = "wasm32"))]
        impl #contract::TaskMember for #struct_ident {
            fn manifest() -> #contract::ConstructorManifest {
                Self::__constructor_manifest()
            }

            fn from_config(
                config: ::serde_json::Value,
            ) -> ::std::result::Result<::std::boxed::Box<dyn #contract::TaskObject>, ::serde_json::Error> {
                let cfg: #config_ident = ::serde_json::from_value(config)?;
                ::std::result::Result::Ok(::std::boxed::Box::new(#configured_ident { cfg }))
            }
        }

        impl #contract::TaskObject for #configured_ident {
            fn execute(&self, invocation_json: String) -> #contract::MemberFuture<'_> {
                ::std::boxed::Box::pin(async move {
                    let __outcome = self.__constructor_run(&invocation_json).await;
                    ::serde_json::to_string(&__outcome)
                        .unwrap_or_else(|e| format!(r#"{{"success":false,"error":"encode: {}"}}"#, e))
                })
            }
        }

        impl #configured_ident {
            async fn __constructor_run(&self, invocation_json: &str) -> #contract::TaskOutcome {
                let __inv: #contract::TaskInvocation = match ::serde_json::from_str(invocation_json) {
                    ::std::result::Result::Ok(v) => v,
                    ::std::result::Result::Err(e) =>
                        return #contract::TaskOutcome::err(format!("decode invocation: {}", e)),
                };
                let mut __ctx: ::serde_json::Map<::std::string::String, ::serde_json::Value> =
                    match ::serde_json::from_str(&__inv.context_json) {
                        ::std::result::Result::Ok(::serde_json::Value::Object(m)) => m,
                        ::std::result::Result::Ok(_) =>
                            return #contract::TaskOutcome::err("context_json is not a JSON object"),
                        ::std::result::Result::Err(e) =>
                            return #contract::TaskOutcome::err(format!("decode context: {}", e)),
                    };

                // Build the author constructor: #[config] bound, #[param] pulled.
                let __op = #struct_ident {
                    #(#config_binds,)*
                    #(#param_binds,)*
                    __constructor_outputs: ::std::sync::Mutex::new(::serde_json::Map::new()),
                    // Last: the param binds above read `__ctx` first.
                    __constructor_input: ::std::mem::take(&mut __ctx),
                };

                // Run the ONLY thing the author wrote (`fn` or `async fn`).
                match #task_body.await {
                    ::std::result::Result::Ok(()) => {
                        let mut __ctx = __op.__constructor_input;
                        for (__k, __v) in __op
                            .__constructor_outputs
                            .into_inner()
                            .unwrap_or_else(::std::sync::PoisonError::into_inner) {
                            __ctx.insert(__k, __v);
                        }
                        match ::serde_json::to_string(&::serde_json::Value::Object(__ctx)) {
                            ::std::result::Result::Ok(s) => #contract::TaskOutcome::ok(s),
                            ::std::result::Result::Err(e) =>
                                #contract::TaskOutcome::err(format!("encode context: {}", e)),
                        }
                    }
                    // CLOACINA-T-1354: a `ConstructorError` keeps its retry hint.
                    ::std::result::Result::Err(e) => {
                        #[allow(unused_imports)]
                        use #contract::__private::{HintedErrorOutcome as _, PlainErrorOutcome as _};
                        (&#contract::__private::ErrorOutcome(&e)).task_outcome()
                    }
                }
            }
        }
    };

    Ok(quote! {
        #clean_struct
        #set_get_impl
        #config_struct
        #assoc_impl
        #member_impl
    })
}

/// The code generation for the `trigger` kind (CLOACINA-T-0829).
///
/// It works as [`expand_task`] does, but for the trigger contract. The WASM
/// method is `poll`, not `execute`. The wire input is [`TriggerInvocation`]
/// and the wire output is [`PollOutcome`]. The author body returns a fire
/// decision; it does not change a task context.
///
/// The host scheduler calls
/// `poll` with no task context: the `TriggerInvocation` carries only the
/// cursor. Thus `#[param]` is a compile error, as for an accumulator or a
/// reactor. Each field must be `#[config]`.
///
/// The author writes only this:
///
/// ```rust,ignore
/// #[constructor(kind = trigger, name = "heartbeat", version = "0.1.0")]
/// struct Heartbeat {
///     #[config] should_fire: bool,
///     #[config] message: String,
/// }
/// impl Heartbeat {
///     // Ok(true) fires (with whatever was `set` into the fire context),
///     // Ok(false) skips this tick.
///     fn poll(&self) -> Result<bool, ConstructorError> {
///         if self.should_fire {
///             self.set("reason", self.message.clone());
///             Ok(true)
///         } else {
///             Ok(false)
///         }
///     }
/// }
/// ```
///
/// `set`/`get` write the fire context, as the output buffer of a task does.
/// On `Ok(true)`, the outputs become the `PollOutcome.context_json` of the fire.
fn expand_trigger(args: ConstructorArgs, item: DeriveInput) -> SynResult<TokenStream2> {
    let struct_ident = item.ident.clone();
    let struct_vis = item.vis.clone();

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[constructor] does not support generic constructor structs",
        ));
    }

    let data = match &item.data {
        Data::Struct(d) => d,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] must be applied to a struct",
            ));
        }
    };
    let named = match &data.fields {
        Fields::Named(n) => n,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] requires a struct with named fields",
            ));
        }
    };

    // A trigger's `poll` receives no task context, so (like accumulator/reactor)
    // all fields must be `#[config]`; `#[param]` is rejected.
    let mut config_fields: Vec<ConfigField> = Vec::new();
    let mut clean_field_defs: Vec<TokenStream2> = Vec::new();

    for field in &named.named {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new_spanned(field, "field must be named"))?;
        let ty = field.ty.clone();

        let is_config = field.attrs.iter().any(|a| a.path().is_ident("config"));
        let has_param = field.attrs.iter().any(|a| a.path().is_ident("param"));

        if has_param {
            return Err(syn::Error::new_spanned(
                field,
                "#[param] is only supported for `kind = task`; a trigger's `poll` \
                 receives no task context — use #[config] fields only",
            ));
        }
        if !is_config {
            return Err(syn::Error::new_spanned(
                field,
                "every trigger #[constructor] field must be marked #[config]",
            ));
        }

        let kept_attrs: Vec<&syn::Attribute> = field
            .attrs
            .iter()
            .filter(|a| !a.path().is_ident("config"))
            .collect();
        let fvis = &field.vis;
        clean_field_defs.push(quote! { #(#kept_attrs)* #fvis #ident: #ty });
        let default = config_default(field, &ty)?;
        config_fields.push(ConfigField { ident, ty, default });
    }

    let contract = &args.contract;
    let op_name = &args.name;
    let op_version = &args.version;
    let interface = args
        .interface
        .clone()
        .unwrap_or_else(|| args.kind.interface().to_string());
    let interface_version = args.interface_version_tokens();
    let primitive_variant = args.kind.primitive_kind_variant();
    let description_tokens = opt_string(&args.description);
    let author_tokens = opt_string(&args.author);

    // ----- The author struct, re-emitted clean + a fire-context output buffer. -----
    let outputs_field = quote! {
        __constructor_outputs:
            ::std::sync::Mutex<::serde_json::Map<::std::string::String, ::serde_json::Value>>
    };
    // The cursor (COLLIERY-I-0700 D2): the value from the last poll, which the
    // body reads with `cursor()` and replaces with `set_cursor(..)`.
    let clean_struct = quote! {
        #struct_vis struct #struct_ident {
            #(#clean_field_defs,)*
            #outputs_field,
            __constructor_cursor:
                ::std::sync::Mutex<::std::option::Option<::serde_json::Value>>,
        }
    };

    // Inherent `set` / `get` over the fire-context buffer (what the author body calls).
    let set_get_impl = quote! {
        impl #struct_ident {
            /// Write a key into the context this trigger fires with.
            // Generated for the user's crate, which may not use it.
            #[allow(dead_code)]
            fn set(
                &self,
                key: impl ::std::convert::Into<::std::string::String>,
                value: impl ::std::convert::Into<::serde_json::Value>,
            ) {
                self.__constructor_outputs
                    .lock()
                    .unwrap_or_else(::std::sync::PoisonError::into_inner)
                    .insert(key.into(), value.into());
            }

            /// Read back a value previously written via `set`.
            #[allow(dead_code)]
            fn get(&self, key: &str) -> ::std::option::Option<::serde_json::Value> {
                self.__constructor_outputs
                    .lock()
                    .unwrap_or_else(::std::sync::PoisonError::into_inner)
                    .get(key)
                    .cloned()
            }

            /// The cursor: the value of the last `set_cursor` of this poll,
            /// else the value the last poll returned. `None` when there is
            /// none.
            #[allow(dead_code)]
            fn cursor(&self) -> ::std::option::Option<::serde_json::Value> {
                self.__constructor_cursor
                    .lock()
                    .unwrap_or_else(::std::sync::PoisonError::into_inner)
                    .clone()
            }

            /// Set the cursor that the next poll gets. JSON `null` clears it.
            /// A poll that does not call this keeps the cursor it got.
            #[allow(dead_code)]
            fn set_cursor(&self, value: impl ::std::convert::Into<::serde_json::Value>) {
                let value = value.into();
                *self
                    .__constructor_cursor
                    .lock()
                    .unwrap_or_else(::std::sync::PoisonError::into_inner) =
                    if value.is_null() { ::std::option::Option::None } else { ::std::option::Option::Some(value) };
            }
        }
    };

    // ----- The generated Config (from #[config] fields). -----
    let config_ident = format_ident!("__{}Config", struct_ident);
    let config_field_defs = config_fields.iter().map(|c| {
        let id = &c.ident;
        let ty = &c.ty;
        quote! { pub #id: #ty }
    });
    let config_struct = quote! {
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #struct_vis struct #config_ident {
            #(#config_field_defs,)*
        }
    };
    let config_binds = config_fields.iter().map(|c| {
        let id = &c.ident;
        quote! { #id: ::std::clone::Clone::clone(&self.cfg.#id) }
    });

    // ----- Member metadata + object-safe impl (CLOACINA-T-0837). Mirrors the task
    // path: associated `__constructor_*` fns + an object-safe `TriggerObject` impl;
    // the fidius `#[plugin_interface]`/`#[plugin_impl]` glue lives in the shell.
    // Triggers carry no params. -----
    let config_fields_lit = config_fields_tokens(contract, &config_fields);
    let configured_ident = format_ident!("__{}Configured", struct_ident);
    let fidius_crate_ident = format_ident!("{}", args.fidius_crate);

    let assoc_impl = quote! {
        impl #struct_ident {
            /// The member's declared constructor name — the `constructor = "<name>"`
            /// selector the shell dispatches on.
            // Generated for the user's crate, which may not use it.
            #[allow(dead_code)]
            pub fn __constructor_name() -> &'static str { #op_name }

            /// CLOACINA-T-0829/0837: the member's manifest entry, aggregated into
            /// `provider.json` by the `constructor_provider!` shell.
            #[allow(dead_code)]
            pub fn __constructor_manifest() -> #contract::ConstructorManifest {
                #contract::ConstructorManifest {
                    name: #op_name.to_string(),
                    version: #op_version.to_string(),
                    primitive_kind: #contract::PrimitiveKind::#primitive_variant,
                    interface: #interface.to_string(),
                    interface_version: #interface_version,
                    params: ::std::vec::Vec::new(),
                    config_fields: #config_fields_lit,
                    dependencies: ::std::vec::Vec::new(),
                    description: #description_tokens,
                    author: #author_tokens,
                }
            }

            /// Decode this member's bound `#[config]` from the suite `configure`
            /// payload's per-member slice and box it as the object-safe member the
            /// shell dispatches to. WASM-guest only (uses fidius's wire codec).
            #[cfg(target_arch = "wasm32")]
            #[allow(dead_code)]
            pub fn __constructor_make(__bytes: &[u8]) -> ::std::boxed::Box<dyn #contract::TriggerObject> {
                let __cfg: #config_ident = #fidius_crate_ident::wire::deserialize(__bytes)
                    .expect("constructor member: decode config");
                ::std::boxed::Box::new(#configured_ident { cfg: __cfg })
            }
            // COLLIERY-I-0138 (CLOACINA-T-0902/0903): NATIVE host-cdylib dispatch (feature-gated).
            #[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
            #[allow(dead_code)]
            pub fn __constructor_make(__bytes: &[u8]) -> ::std::boxed::Box<dyn #contract::TriggerObject> {
                let __cfg: #config_ident = ::fidius_core::wire::deserialize(__bytes)
                    .expect("constructor member: decode config");
                ::std::boxed::Box::new(#configured_ident { cfg: __cfg })
            }
        }
    };

    let trigger_body = body_future(contract, quote! { __op.poll() });
    let member_impl = quote! {
        pub struct #configured_ident {
            cfg: #config_ident,
        }

        // CLOACINA-T-1608: a test builds the member from JSON config, with no
        // generated name (`cloacina-testing`).
        #[cfg(not(target_arch = "wasm32"))]
        impl #contract::TriggerMember for #struct_ident {
            fn manifest() -> #contract::ConstructorManifest {
                Self::__constructor_manifest()
            }

            fn from_config(
                config: ::serde_json::Value,
            ) -> ::std::result::Result<::std::boxed::Box<dyn #contract::TriggerObject>, ::serde_json::Error> {
                let cfg: #config_ident = ::serde_json::from_value(config)?;
                ::std::result::Result::Ok(::std::boxed::Box::new(#configured_ident { cfg }))
            }
        }

        impl #contract::TriggerObject for #configured_ident {
            fn poll(&self, invocation_json: String) -> #contract::MemberFuture<'_> {
                ::std::boxed::Box::pin(async move {
                    let __outcome = self.__constructor_run(&invocation_json).await;
                    ::serde_json::to_string(&__outcome)
                        .unwrap_or_else(|e| format!(r#"{{"fire":false,"error":"encode: {}"}}"#, e))
                })
            }
        }

        impl #configured_ident {
            async fn __constructor_run(&self, invocation_json: &str) -> #contract::PollOutcome {
                // Decode the invocation envelope: it carries the last cursor.
                let __inv = match ::serde_json::from_str::<#contract::TriggerInvocation>(invocation_json) {
                    ::std::result::Result::Ok(v) => v,
                    ::std::result::Result::Err(e) =>
                        return #contract::PollOutcome::err(format!("decode invocation: {}", e)),
                };

                // Build the author constructor: #[config] bound, fire-context empty,
                // the cursor of the last poll.
                let __op = #struct_ident {
                    #(#config_binds,)*
                    __constructor_outputs: ::std::sync::Mutex::new(::serde_json::Map::new()),
                    __constructor_cursor: ::std::sync::Mutex::new(__inv.cursor),
                };

                // Run the ONLY thing the author wrote (`fn` or `async fn`): the
                // fire decision.
                let __decision = #trigger_body.await;
                let __cursor = __op.cursor();
                let __outcome = match __decision {
                    ::std::result::Result::Ok(true) => {
                        let __ctx = ::serde_json::Value::Object(__op
                            .__constructor_outputs
                            .into_inner()
                            .unwrap_or_else(::std::sync::PoisonError::into_inner));
                        match ::serde_json::to_string(&__ctx) {
                            ::std::result::Result::Ok(s) =>
                                #contract::PollOutcome::fire(::std::option::Option::Some(s)),
                            ::std::result::Result::Err(e) =>
                                #contract::PollOutcome::err(format!("encode fire context: {}", e)),
                        }
                    }
                    ::std::result::Result::Ok(false) => #contract::PollOutcome::skip(),
                    ::std::result::Result::Err(e) =>
                        return #contract::PollOutcome::err(format!("{}", e)),
                };
                // A failed poll returns no cursor; the host keeps the old one.
                match (__outcome.error.is_none(), __cursor) {
                    (true, ::std::option::Option::Some(c)) => __outcome.with_cursor(c),
                    _ => __outcome,
                }
            }
        }
    };

    Ok(quote! {
        #clean_struct
        #set_get_impl
        #config_struct
        #assoc_impl
        #member_impl
    })
}

/// The code generation for the `accumulator` and `reactor` kinds (CLOACINA-T-0828).
///
/// The input and output of these kinds are not those of a `task`. The payload
/// is an argument of the author body: the event, or the boundaries that the
/// reactor holds. The body does not read it from a task context.
///
/// The body returns the boundary or the fire context directly; it writes no
/// context keys. Thus these kinds have no output buffer and no `set`/`get`.
/// `#[param]` is a compile error. Each field must be `#[config]`, bound one
/// time at load.
///
/// | kind          | trait                   | body fn    | author signature                                       |
/// |---------------|-------------------------|------------|--------------------------------------------------------|
/// | `accumulator` | `AccumulatorConstructor`| `ingest`   | `fn ingest(&self, event_json: &str)  -> Result<Option<String>, ConstructorError>` |
/// | `reactor`     | `ReactorConstructor`    | `evaluate` | `fn evaluate(&self, boundaries_json: &str) -> Result<Option<String>, ConstructorError>` |
///
/// For the accumulator, `Ok(Some(b))` emits the boundary `b`, and `Ok(None)`
/// emits nothing. For the reactor, `Ok(Some(ctx))` fires with the context
/// `ctx`, and `Ok(None)` does not fire.
fn expand_event_kind(args: ConstructorArgs, item: DeriveInput) -> SynResult<TokenStream2> {
    let is_reactor = args.kind == Kind::Reactor;
    let struct_ident = item.ident.clone();
    let struct_vis = item.vis.clone();

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[constructor] does not support generic constructor structs",
        ));
    }

    let data = match &item.data {
        Data::Struct(d) => d,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] must be applied to a struct",
            ));
        }
    };
    let named = match &data.fields {
        Fields::Named(n) => n,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] requires a struct with named fields",
            ));
        }
    };

    // Accumulator/reactor fields must all be #[config]: their input arrives as
    // the body's argument, so there is no context to pull `#[param]`s from.
    let mut config_fields: Vec<ConfigField> = Vec::new();
    let mut clean_field_defs: Vec<TokenStream2> = Vec::new();

    for field in &named.named {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new_spanned(field, "field must be named"))?;
        let ty = field.ty.clone();

        let is_config = field.attrs.iter().any(|a| a.path().is_ident("config"));
        let has_param = field.attrs.iter().any(|a| a.path().is_ident("param"));

        if has_param {
            return Err(syn::Error::new_spanned(
                field,
                "#[param] is only supported for `kind = task`; an accumulator/reactor \
                 receives its input as the body argument — use #[config] fields only",
            ));
        }
        if !is_config {
            return Err(syn::Error::new_spanned(
                field,
                "every accumulator/reactor #[constructor] field must be marked #[config]",
            ));
        }

        let kept_attrs: Vec<&syn::Attribute> = field
            .attrs
            .iter()
            .filter(|a| !a.path().is_ident("config"))
            .collect();
        let fvis = &field.vis;
        clean_field_defs.push(quote! { #(#kept_attrs)* #fvis #ident: #ty });
        let default = config_default(field, &ty)?;
        config_fields.push(ConfigField { ident, ty, default });
    }

    let contract = &args.contract;
    let op_name = &args.name;
    let op_version = &args.version;
    let interface = args
        .interface
        .clone()
        .unwrap_or_else(|| args.kind.interface().to_string());
    let interface_version = args.interface_version_tokens();
    let primitive_variant = args.kind.primitive_kind_variant();
    let description_tokens = opt_string(&args.description);
    let author_tokens = opt_string(&args.author);

    // ----- The author struct, re-emitted clean (config fields only). -----
    let clean_struct = quote! {
        #struct_vis struct #struct_ident {
            #(#clean_field_defs,)*
        }
    };

    // ----- The generated Config (from #[config] fields). -----
    let config_ident = format_ident!("__{}Config", struct_ident);
    let config_field_defs = config_fields.iter().map(|c| {
        let id = &c.ident;
        let ty = &c.ty;
        quote! { pub #id: #ty }
    });
    let config_struct = quote! {
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #struct_vis struct #config_ident {
            #(#config_field_defs,)*
        }
    };
    // Build the author struct per call, cloning #[config] out of the bound cfg.
    let config_binds = config_fields.iter().map(|c| {
        let id = &c.ident;
        quote! { #id: ::std::clone::Clone::clone(&self.cfg.#id) }
    });

    // ----- Member metadata + object-safe impl (CLOACINA-T-0837). -----
    let config_fields_lit = config_fields_tokens(contract, &config_fields);
    let configured_ident = format_ident!("__{}Configured", struct_ident);
    let fidius_crate_ident = format_ident!("{}", args.fidius_crate);

    // The object-safe member trait + its single method for this kind.
    let object_ident = if is_reactor {
        format_ident!("ReactorObject")
    } else {
        format_ident!("AccumulatorObject")
    };
    let method_ident = if is_reactor {
        format_ident!("evaluate")
    } else {
        format_ident!("ingest")
    };
    let invocation_ty = if is_reactor {
        quote! { #contract::ReactorInvocation }
    } else {
        quote! { #contract::AccumulatorInvocation }
    };
    let payload_field = if is_reactor {
        format_ident!("boundaries_json")
    } else {
        format_ident!("event_json")
    };
    let outcome_ty = if is_reactor {
        quote! { #contract::ReactorOutcome }
    } else {
        quote! { #contract::AccumulatorOutcome }
    };
    // Map the author body's `Result<Option<String>, ConstructorError>` onto the
    // kind's outcome, plus the decode-error + in-wasm encode-failure fallbacks.
    let (ok_some, ok_none, err_outcome, decode_err, encode_fallback) = if is_reactor {
        (
            quote! { #contract::ReactorOutcome { fire: true, context_json: ::std::option::Option::Some(__b), error: ::std::option::Option::None } },
            quote! { #contract::ReactorOutcome { fire: false, context_json: ::std::option::Option::None, error: ::std::option::Option::None } },
            quote! { #contract::ReactorOutcome { fire: false, context_json: ::std::option::Option::None, error: ::std::option::Option::Some(format!("{}", __e)) } },
            quote! { #contract::ReactorOutcome { fire: false, context_json: ::std::option::Option::None, error: ::std::option::Option::Some(format!("decode invocation: {}", __e)) } },
            r#"{{"fire":false,"error":"encode: {}"}}"#,
        )
    } else {
        (
            quote! { #contract::AccumulatorOutcome { boundary_json: ::std::option::Option::Some(__b), error: ::std::option::Option::None } },
            quote! { #contract::AccumulatorOutcome { boundary_json: ::std::option::Option::None, error: ::std::option::Option::None } },
            quote! { #contract::AccumulatorOutcome { boundary_json: ::std::option::Option::None, error: ::std::option::Option::Some(format!("{}", __e)) } },
            quote! { #contract::AccumulatorOutcome { boundary_json: ::std::option::Option::None, error: ::std::option::Option::Some(format!("decode invocation: {}", __e)) } },
            r#"{{"error":"encode: {}"}}"#,
        )
    };
    let encode_fallback = LitStr::new(encode_fallback, proc_macro2::Span::call_site());

    let assoc_impl = quote! {
        impl #struct_ident {
            /// The member's declared constructor name — the `constructor = "<name>"`
            /// selector the shell dispatches on.
            // Generated for the user's crate, which may not use it.
            #[allow(dead_code)]
            pub fn __constructor_name() -> &'static str { #op_name }

            /// CLOACINA-T-0828/0837: the member's manifest entry, aggregated into
            /// `provider.json` by the `constructor_provider!` shell.
            #[allow(dead_code)]
            pub fn __constructor_manifest() -> #contract::ConstructorManifest {
                #contract::ConstructorManifest {
                    name: #op_name.to_string(),
                    version: #op_version.to_string(),
                    primitive_kind: #contract::PrimitiveKind::#primitive_variant,
                    interface: #interface.to_string(),
                    interface_version: #interface_version,
                    params: ::std::vec::Vec::new(),
                    config_fields: #config_fields_lit,
                    dependencies: ::std::vec::Vec::new(),
                    description: #description_tokens,
                    author: #author_tokens,
                }
            }

            /// Decode this member's bound `#[config]` from the suite `configure`
            /// payload's per-member slice and box it as the object-safe member the
            /// shell dispatches to. WASM-guest only (uses fidius's wire codec).
            #[cfg(target_arch = "wasm32")]
            #[allow(dead_code)]
            pub fn __constructor_make(__bytes: &[u8]) -> ::std::boxed::Box<dyn #contract::#object_ident> {
                let __cfg: #config_ident = #fidius_crate_ident::wire::deserialize(__bytes)
                    .expect("constructor member: decode config");
                ::std::boxed::Box::new(#configured_ident { cfg: __cfg })
            }
            // COLLIERY-I-0138 (CLOACINA-T-0902/0903): NATIVE host-cdylib dispatch (feature-gated).
            #[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
            #[allow(dead_code)]
            pub fn __constructor_make(__bytes: &[u8]) -> ::std::boxed::Box<dyn #contract::#object_ident> {
                let __cfg: #config_ident = ::fidius_core::wire::deserialize(__bytes)
                    .expect("constructor member: decode config");
                ::std::boxed::Box::new(#configured_ident { cfg: __cfg })
            }
        }
    };

    let member_impl = quote! {
        pub struct #configured_ident {
            cfg: #config_ident,
        }

        impl #contract::#object_ident for #configured_ident {
            fn #method_ident(&self, invocation_json: String) -> String {
                let __outcome = self.__constructor_run(&invocation_json);
                ::serde_json::to_string(&__outcome)
                    .unwrap_or_else(|e| format!(#encode_fallback, e))
            }
        }

        impl #configured_ident {
            fn __constructor_run(&self, invocation_json: &str) -> #outcome_ty {
                let __inv: #invocation_ty = match ::serde_json::from_str(invocation_json) {
                    ::std::result::Result::Ok(v) => v,
                    ::std::result::Result::Err(__e) => return #decode_err,
                };

                // Build the author constructor with #[config] bound, then run the
                // ONLY thing the author wrote.
                let __op = #struct_ident {
                    #(#config_binds,)*
                };
                match __op.#method_ident(&__inv.#payload_field) {
                    ::std::result::Result::Ok(::std::option::Option::Some(__b)) => #ok_some,
                    ::std::result::Result::Ok(::std::option::Option::None) => #ok_none,
                    ::std::result::Result::Err(__e) => #err_outcome,
                }
            }
        }
    };

    Ok(quote! {
        #clean_struct
        #config_struct
        #assoc_impl
        #member_impl
    })
}

/// The code generation for a stream accumulator, which owns its loop:
/// `#[constructor(kind = accumulator, mode = stream)]` (CLOACINA-T-0904).
///
/// The per-event accumulator ([`expand_event_kind`]) has an `ingest` body.
/// Here, the author writes one source that owns the loop:
/// ```ignore
/// fn source(&self) -> impl Iterator<Item = String>  // each item = one boundary JSON
/// ```
/// Each `String` that the iterator yields is a boundary event. The iterator
/// must own the data that it needs, because it goes to the host stream bridge
/// as a `fidius::Stream<String>`. In edition 2021, an `-> impl Iterator`
/// return cannot borrow `&self`, so the compiler enforces this.
///
/// Each field must be `#[config]`, bound one time at load, as for the
/// per-event accumulator. The output is a [`StreamAccumulatorObject`] with
/// `interface = "stream-accumulator-constructor"`. The server-streaming
/// `source` method of the suite shell wraps the iterator. The loader reads
/// it with `call_streaming`.
fn expand_stream_accumulator(args: ConstructorArgs, item: DeriveInput) -> SynResult<TokenStream2> {
    let struct_ident = item.ident.clone();
    let struct_vis = item.vis.clone();

    if !item.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            "#[constructor] does not support generic constructor structs",
        ));
    }

    let data = match &item.data {
        Data::Struct(d) => d,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] must be applied to a struct",
            ));
        }
    };
    let named = match &data.fields {
        Fields::Named(n) => n,
        _ => {
            return Err(syn::Error::new_spanned(
                &struct_ident,
                "#[constructor] requires a struct with named fields",
            ));
        }
    };

    // Stream accumulator fields must all be #[config] (loop-owning, no per-event
    // context to pull #[param]s from) — same rule as the per-event accumulator.
    let mut config_fields: Vec<ConfigField> = Vec::new();
    let mut clean_field_defs: Vec<TokenStream2> = Vec::new();
    for field in &named.named {
        let ident = field
            .ident
            .clone()
            .ok_or_else(|| syn::Error::new_spanned(field, "field must be named"))?;
        let ty = field.ty.clone();
        let is_config = field.attrs.iter().any(|a| a.path().is_ident("config"));
        if field.attrs.iter().any(|a| a.path().is_ident("param")) {
            return Err(syn::Error::new_spanned(
                field,
                "#[param] is not supported for a stream accumulator — use #[config] fields only",
            ));
        }
        if !is_config {
            return Err(syn::Error::new_spanned(
                field,
                "every stream-accumulator #[constructor] field must be marked #[config]",
            ));
        }
        let kept_attrs: Vec<&syn::Attribute> = field
            .attrs
            .iter()
            .filter(|a| !a.path().is_ident("config"))
            .collect();
        let fvis = &field.vis;
        clean_field_defs.push(quote! { #(#kept_attrs)* #fvis #ident: #ty });
        let default = config_default(field, &ty)?;
        config_fields.push(ConfigField { ident, ty, default });
    }

    let contract = &args.contract;
    let op_name = &args.name;
    let op_version = &args.version;
    // Stream accumulators carry their OWN fidius interface (distinct from the
    // per-event accumulator's), so the loader can take the `call_streaming` path.
    let interface = args
        .interface
        .clone()
        .unwrap_or_else(|| "stream-accumulator-constructor".to_string());
    let interface_version = args.interface_version_tokens();
    let description_tokens = opt_string(&args.description);
    let author_tokens = opt_string(&args.author);

    let clean_struct = quote! {
        #struct_vis struct #struct_ident {
            #(#clean_field_defs,)*
        }
    };

    let config_ident = format_ident!("__{}Config", struct_ident);
    let config_field_defs = config_fields.iter().map(|c| {
        let id = &c.ident;
        let ty = &c.ty;
        quote! { pub #id: #ty }
    });
    let config_struct = quote! {
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        #struct_vis struct #config_ident {
            #(#config_field_defs,)*
        }
    };
    let config_binds = config_fields.iter().map(|c| {
        let id = &c.ident;
        quote! { #id: ::std::clone::Clone::clone(&self.cfg.#id) }
    });

    let config_fields_lit = config_fields_tokens(contract, &config_fields);
    let configured_ident = format_ident!("__{}Configured", struct_ident);
    let fidius_crate_ident = format_ident!("{}", args.fidius_crate);

    let assoc_impl = quote! {
        impl #struct_ident {
            // Generated for the user's crate, which may not use it.
            #[allow(dead_code)]
            pub fn __constructor_name() -> &'static str { #op_name }

            #[allow(dead_code)]
            pub fn __constructor_manifest() -> #contract::ConstructorManifest {
                #contract::ConstructorManifest {
                    name: #op_name.to_string(),
                    version: #op_version.to_string(),
                    // Still an accumulator primitive — the runtime treats it as one;
                    // the stream vs per-event split is carried by `interface`.
                    primitive_kind: #contract::PrimitiveKind::Accumulator,
                    interface: #interface.to_string(),
                    interface_version: #interface_version,
                    params: ::std::vec::Vec::new(),
                    config_fields: #config_fields_lit,
                    dependencies: ::std::vec::Vec::new(),
                    description: #description_tokens,
                    author: #author_tokens,
                }
            }

            // Decode this member's bound config and box it as the object-safe
            // STREAM member the shell dispatches to. (Native-only for now — the
            // stream shell is emitted only on the native target; CLOACINA-T-0904.)
            #[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
            #[allow(dead_code)]
            pub fn __constructor_make(
                __bytes: &[u8],
            ) -> ::std::boxed::Box<dyn #contract::StreamAccumulatorObject> {
                let __cfg: #config_ident = ::fidius_core::wire::deserialize(__bytes)
                    .expect("stream-accumulator member: decode config");
                ::std::boxed::Box::new(#configured_ident { cfg: __cfg })
            }
            // WASM stream-accumulator glue is deferred (CLOACINA-T-0906/0907 wasm parity);
            // reference `fidius_crate_ident` so a wasm build of this crate still
            // resolves the arg without an unused-import style warning.
            #[cfg(target_arch = "wasm32")]
            #[allow(dead_code)]
            fn __stream_wasm_deferred() {
                let _ = ::std::stringify!(#fidius_crate_ident);
            }
        }
    };

    // Build the author constructor with #[config] bound, then start the ONLY
    // thing the author wrote. The returned iterator owns its state
    // (edition-2021 `-> impl Iterator` cannot borrow `&__op`), so it is safe
    // to box as `'static` and let `__op` drop.
    let config_binds: Vec<TokenStream2> = config_binds.collect();
    let source_methods = if args.acked {
        quote! {
            fn source(&self) -> ::std::boxed::Box<dyn ::std::iter::Iterator<Item = String> + Send> {
                #contract::StreamAccumulatorObject::source_acked(self).items
            }

            fn source_acked(&self) -> #contract::AckedSource {
                let __op = #struct_ident {
                    #(#config_binds,)*
                };
                let (__items, __durable) = __op.source_acked();
                #contract::AckedSource {
                    items: ::std::boxed::Box::new(__items),
                    durable: ::std::option::Option::Some(::std::boxed::Box::new(__durable)),
                }
            }
        }
    } else {
        quote! {
            fn source(&self) -> ::std::boxed::Box<dyn ::std::iter::Iterator<Item = String> + Send> {
                let __op = #struct_ident {
                    #(#config_binds,)*
                };
                ::std::boxed::Box::new(__op.source())
            }
        }
    };

    let member_impl = quote! {
        pub struct #configured_ident {
            cfg: #config_ident,
        }

        impl #contract::StreamAccumulatorObject for #configured_ident {
            #source_methods
        }
    };

    Ok(quote! {
        #clean_struct
        #config_struct
        #assoc_impl
        #member_impl
    })
}

/// Parse `#[param]`, `#[param(required)]` or `#[param(optional)]`. A bare
/// `#[param]` means `required`.
fn parse_param_required(attr: &syn::Attribute) -> SynResult<bool> {
    // Bare `#[param]` defaults to required.
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Ok(true);
    }
    let mut required = true;
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("required") {
            required = true;
            Ok(())
        } else if meta.path.is_ident("optional") {
            required = false;
            Ok(())
        } else {
            Err(meta.error("expected `required` or `optional`"))
        }
    })?;
    Ok(required)
}

/// If `ty` is `Option<T>`, return `T`.
fn option_inner(ty: &Type) -> Option<Type> {
    if let Type::Path(tp) = ty {
        let seg = tp.path.segments.last()?;
        if seg.ident == "Option"
            && let syn::PathArguments::AngleBracketed(args) = &seg.arguments
            && let Some(syn::GenericArgument::Type(inner)) = args.args.first()
        {
            return Some(inner.clone());
        }
    }
    None
}

/// A best-effort JSON Schema fragment for a scalar Rust type. It follows the
/// `InputSlot` code generation of COLLIERY-I-0127, a slot with a JSON Schema
/// type. It does not use `schemars`, so the manifest function compiles on a
/// wasm32 guest. An unknown type gets the schema `{}`, with no constraint.
fn json_schema_for(ty: &Type) -> TokenStream2 {
    let last = if let Type::Path(tp) = ty {
        tp.path.segments.last().map(|s| s.ident.to_string())
    } else {
        None
    };
    let t = match last.as_deref() {
        Some("String" | "str") => Some("string"),
        Some("bool") => Some("boolean"),
        Some(
            "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128"
            | "usize",
        ) => Some("integer"),
        Some("f32" | "f64") => Some("number"),
        _ => None,
    };
    match t {
        Some(name) => quote! { ::serde_json::json!({ "type": #name }) },
        None => quote! { ::serde_json::json!({}) },
    }
}

/// The Rust type name that the manifest records for a `#[config]` field
/// (CLOACINA-T-0829). It is the last segment of the path, for example `String`,
/// `i64`, `bool` or `f64`. The consumer encodes the value with bincode as this
/// type, because the config struct of the guest decodes this type. For any
/// other type form, the name is the token text of the type.
fn config_type_name(ty: &Type) -> String {
    if let Type::Path(tp) = ty
        && let Some(seg) = tp.path.segments.last()
    {
        return seg.ident.to_string();
    }
    quote!(#ty).to_string()
}

/// The `Vec<ConfigField>` literal with the `#[config]` fields of a constructor,
/// in the order of declaration (CLOACINA-T-0829). The macro puts it in
/// `__constructor_manifest()`. Thus `constructor!` can bind
/// `config = { name = value }` by name.
fn config_fields_tokens(contract: &Path, config_fields: &[ConfigField]) -> TokenStream2 {
    let exprs = config_fields.iter().map(|c| {
        let name = c.ident.to_string();
        let ty = config_type_name(&c.ty);
        let default = match &c.default {
            Some(d) => quote! { ::std::option::Option::Some(#d.to_string()) },
            None => quote! { ::std::option::Option::None },
        };
        quote! { #contract::ConfigField { name: #name.to_string(), ty: #ty.to_string(), default: #default } }
    });
    quote! { ::std::vec![ #(#exprs),* ] }
}

/// The default of a `#[config]` field, from `#[config(default = <literal>)]`,
/// as JSON text (CLOACINA-T-1355). A bare `#[config]` has no default. The
/// literal must fit the type of the field. Use a string for `String`, and
/// `true` or `false` for `bool`. Use an integer for an integer type, and a
/// number for `f32` or `f64`.
fn config_default(field: &syn::Field, ty: &Type) -> SynResult<Option<String>> {
    let Some(attr) = field.attrs.iter().find(|a| a.path().is_ident("config")) else {
        return Ok(None);
    };
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Ok(None);
    }
    let mut lit: Option<syn::Lit> = None;
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("default") {
            lit = Some(meta.value()?.parse()?);
            Ok(())
        } else {
            Err(meta.error("expected `default = <literal>`"))
        }
    })?;
    let Some(lit) = lit else {
        return Ok(None);
    };
    let ty_name = config_type_name(ty);
    let int_ty = matches!(
        ty_name.as_str(),
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize"
    );
    let json = match (&lit, ty_name.as_str()) {
        (syn::Lit::Str(s), "String" | "str") => {
            serde_json::to_string(&s.value()).expect("a string encodes")
        }
        (syn::Lit::Bool(b), "bool") => b.value.to_string(),
        (syn::Lit::Int(i), _) if int_ty => {
            if ty_name.starts_with('u') && i.base10_digits().starts_with('-') {
                return Err(syn::Error::new_spanned(
                    &lit,
                    "a negative default for an unsigned field",
                ));
            }
            i.base10_digits().to_string()
        }
        (syn::Lit::Int(i), "f32" | "f64") => i.base10_digits().to_string(),
        (syn::Lit::Float(f), "f32" | "f64") => f.base10_digits().to_string(),
        _ => {
            return Err(syn::Error::new_spanned(
                &lit,
                format!("this default does not fit the field's type `{ty_name}`"),
            ));
        }
    };
    Ok(Some(json))
}

/// The tokens `Some("x".to_string())` or `None` for an optional manifest string.
fn opt_string(v: &Option<String>) -> TokenStream2 {
    match v {
        Some(s) => quote! { ::std::option::Option::Some(#s.to_string()) },
        None => quote! { ::std::option::Option::None },
    }
}

#[cfg(test)]
mod config_default_tests {
    //! CLOACINA-T-1355: `#[config(default = ...)]`.
    use super::*;

    fn default_of(field: syn::Field) -> SynResult<Option<String>> {
        let ty = field.ty.clone();
        config_default(&field, &ty)
    }

    fn field(tokens: proc_macro2::TokenStream) -> syn::Field {
        let item: syn::ItemStruct = syn::parse2(quote! { struct S { #tokens } }).unwrap();
        item.fields.into_iter().next().unwrap()
    }

    #[test]
    fn bare_config_has_no_default() {
        assert_eq!(
            default_of(field(quote! { #[config] a: String })).unwrap(),
            None
        );
    }

    #[test]
    fn defaults_that_fit_become_json() {
        assert_eq!(
            default_of(field(quote! { #[config(default = "x")] a: String })).unwrap(),
            Some("\"x\"".into())
        );
        assert_eq!(
            default_of(field(quote! { #[config(default = 7)] a: u64 })).unwrap(),
            Some("7".into())
        );
        assert_eq!(
            default_of(field(quote! { #[config(default = false)] a: bool })).unwrap(),
            Some("false".into())
        );
    }

    #[test]
    fn a_default_that_does_not_fit_is_an_error() {
        for f in [
            field(quote! { #[config(default = 1)] a: String }),
            field(quote! { #[config(default = "1")] a: u64 }),
            field(quote! { #[config(default = 1.5)] a: i64 }),
            field(quote! { #[config(default = -1)] a: u32 }),
            field(quote! { #[config(default = true)] a: f64 }),
        ] {
            let err = default_of(f).unwrap_err().to_string();
            assert!(err.contains("default"), "{err}");
        }
    }

    #[test]
    fn another_key_is_an_error() {
        let err = default_of(field(quote! { #[config(value = 1)] a: u64 }))
            .unwrap_err()
            .to_string();
        assert!(err.contains("default = <literal>"), "{err}");
    }
}
