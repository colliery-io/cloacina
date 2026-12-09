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

//! `constructor_provider!`: the suite shell of a provider crate (CLOACINA-A-0011 / CLOACINA-T-0837).
//!
//! A provider is a suite. One provider crate compiles to one component. The
//! component exposes many `#[constructor]` members behind one fidius interface
//! for each kind. The `configure` payload carries the name of the member to
//! use. This macro joins the members together.
//!
//! Each `#[constructor]` emits only two things. The first is its object-safe
//! member: `impl <Kind>Object for __<Struct>Configured`. The second is its
//! associated metadata functions: `__constructor_name`, `__constructor_manifest`
//! and `__constructor_make`. This shell connects the members to the fidius glue.
//!
//! For each kind with one or more listed members, the shell emits these items.
//! It emits them for the WASM guest and for a native build (see [`kind_shell`]):
//!   * The `#[plugin_interface] <Kind>Constructor` trait. It is byte-identical
//!     to the declaration of the host loader, so the fidius interface hashes agree.
//!   * The wire type `__Provider<Kind>Configure { name: String, config: Vec<u8> }`.
//!     The host serializes the member name and the config bytes of that member at load.
//!   * The holder `__Provider<Kind> { inner: Option<Box<dyn <Kind>Object>> }` and
//!     its `#[plugin_impl(<Kind>Constructor, config = __Provider<Kind>Configure)]`.
//!     Its single method calls the configured member.
//!   * A `configure(cfg)` that selects the member by `<Member>::__constructor_name()`.
//!     It makes the member with `<Member>::__constructor_make`.
//!
//! The shell also emits one crate-level item, on every target:
//!   * `pub fn __provider_manifest() -> ProviderManifest`. It lists the
//!     `__constructor_manifest()` of each member. Packaging writes it as
//!     `provider.json`, and the loader reads it.
//!
//! A provider with one constructor is a suite of one. A provider with two or
//! more kinds is two or more fidius plugins in one component (fidius
//! multi-plugin). A provider with one kind, the usual case, is one plugin.
//!
//! ```rust,ignore
//! constructor_provider!(
//!     name = "cloacina-provider-fs",
//!     version = "0.1.0",
//!     task = [ReadFile, WriteFile],
//! );
//! ```

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::{
    Ident, LitStr, Path, Result as SynResult, Token, bracketed,
    parse::{Parse, ParseStream},
    parse_macro_input,
    punctuated::Punctuated,
};

/// The four primitive kinds that a provider can expose.
#[derive(Clone, Copy)]
enum Kind {
    Task,
    Trigger,
    Accumulator,
    Reactor,
}

impl Kind {
    /// The fidius interface trait that the shell declares and implements for
    /// this kind. It must match the declaration of the host loader
    /// (`constructor_loader.rs`) exactly.
    fn trait_ident(self) -> Ident {
        format_ident!(
            "{}",
            match self {
                Kind::Task => "TaskConstructor",
                Kind::Trigger => "TriggerConstructor",
                Kind::Accumulator => "AccumulatorConstructor",
                Kind::Reactor => "ReactorConstructor",
            }
        )
    }

    /// The name of the single method of the interface and of the object-safe trait.
    fn method_ident(self) -> Ident {
        format_ident!(
            "{}",
            match self {
                Kind::Task => "execute",
                Kind::Trigger => "poll",
                Kind::Accumulator => "ingest",
                Kind::Reactor => "evaluate",
            }
        )
    }

    /// The object-safe member trait (in the contract crate) that the shell boxes.
    fn object_ident(self) -> Ident {
        format_ident!(
            "{}",
            match self {
                Kind::Task => "TaskObject",
                Kind::Trigger => "TriggerObject",
                Kind::Accumulator => "AccumulatorObject",
                Kind::Reactor => "ReactorObject",
            }
        )
    }

    /// A short, distinct infix for the names of the generated shell types.
    fn shell_infix(self) -> &'static str {
        match self {
            Kind::Task => "Task",
            Kind::Trigger => "Trigger",
            Kind::Accumulator => "Accumulator",
            Kind::Reactor => "Reactor",
        }
    }

    /// If the member method is async (CLOACINA-T-1304). The task `execute` and
    /// the trigger `poll` are async. The accumulator and reactor methods are sync.
    fn is_async(self) -> bool {
        matches!(self, Kind::Task | Kind::Trigger)
    }

    /// The fidius interface version of this kind. It must match the
    /// `<KIND>_CONSTRUCTOR_INTERFACE_VERSION` of the contract crate and the
    /// declaration of the host loader.
    fn interface_version(self) -> u32 {
        if self.is_async() { 2 } else { 1 }
    }

    /// The outcome JSON when a `wasm32-wasip2` build runs an async member that
    /// waits. The guest has no async runtime, so the member cannot finish.
    fn waited_outcome(self) -> &'static str {
        match self {
            Kind::Task => {
                r#"{"success":false,"error":"the member waited, and a wasm32-wasip2 provider cannot wait: build the provider for wasm32-wasip3"}"#
            }
            _ => {
                r#"{"fire":false,"error":"the member waited, and a wasm32-wasip2 provider cannot wait: build the provider for wasm32-wasip3"}"#
            }
        }
    }

    /// The outcome JSON when the shell has no configured member. The loader
    /// checks the name before the call, so this outcome is a safeguard only.
    fn no_member_outcome(self) -> &'static str {
        match self {
            Kind::Task => r#"{"success":false,"error":"provider: no configured member"}"#,
            Kind::Trigger | Kind::Reactor => {
                r#"{"fire":false,"error":"provider: no configured member"}"#
            }
            Kind::Accumulator => r#"{"error":"provider: no configured member"}"#,
        }
    }
}

/// The parsed arguments of `constructor_provider!(...)`.
struct ProviderArgs {
    /// The provider name. With `None`, the name is `env!("CARGO_PKG_NAME")`, the
    /// Cargo package name of the provider crate (CLOACINA-A-0010). Thus the name
    /// that `find_wasm_package` finds is the name that `cargo metadata` gives.
    name: Option<String>,
    /// The provider version. With `None`, the version is `env!("CARGO_PKG_VERSION")`.
    /// Thus the `@version` on `from` matches the Cargo version of the provider crate.
    version: Option<String>,
    /// The file name of the `.wasm` component. With `None`, the macro makes it
    /// from the name: each `-` becomes `_`, and `.wasm` follows.
    component: Option<String>,
    /// The path of the constructor contract crate (default `::cloacina_constructor_contract`).
    contract: Path,
    /// The fidius guest crate that the fidius macros get (default `fidius_guest`).
    fidius_crate: String,
    task: Vec<Ident>,
    trigger: Vec<Ident>,
    accumulator: Vec<Ident>,
    reactor: Vec<Ident>,
    /// CLOACINA-T-0904: the stream accumulator members. A stream accumulator owns
    /// its loop, and its author writes `#[constructor(kind = accumulator, mode = stream)]`.
    /// These members get their own server-streaming `source` interface and
    /// `__ProviderStreamAccumulator` holder, in a native build only. A per-event
    /// accumulator in this list does not compile, because the object traits do
    /// not match. A stream accumulator in `accumulator` does not compile either.
    stream_accumulator: Vec<Ident>,
}

fn parse_ident_list(input: ParseStream) -> SynResult<Vec<Ident>> {
    let content;
    bracketed!(content in input);
    let punct = Punctuated::<Ident, Token![,]>::parse_terminated(&content)?;
    Ok(punct.into_iter().collect())
}

impl Parse for ProviderArgs {
    fn parse(input: ParseStream) -> SynResult<Self> {
        let mut name: Option<String> = None;
        let mut version: Option<String> = None;
        let mut component: Option<String> = None;
        let mut contract: Option<Path> = None;
        let mut fidius_crate: Option<String> = None;
        let mut task: Vec<Ident> = Vec::new();
        let mut trigger: Vec<Ident> = Vec::new();
        let mut accumulator: Vec<Ident> = Vec::new();
        let mut reactor: Vec<Ident> = Vec::new();
        let mut stream_accumulator: Vec<Ident> = Vec::new();

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            match key.to_string().as_str() {
                "name" => name = Some(input.parse::<LitStr>()?.value()),
                "version" => version = Some(input.parse::<LitStr>()?.value()),
                "component" => component = Some(input.parse::<LitStr>()?.value()),
                "contract" => contract = Some(input.parse::<Path>()?),
                "fidius_crate" => fidius_crate = Some(input.parse::<LitStr>()?.value()),
                "task" => task = parse_ident_list(input)?,
                "trigger" => trigger = parse_ident_list(input)?,
                "accumulator" => accumulator = parse_ident_list(input)?,
                "reactor" => reactor = parse_ident_list(input)?,
                "stream_accumulator" => stream_accumulator = parse_ident_list(input)?,
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown constructor_provider! argument `{other}`; valid: name, version, component, contract, fidius_crate, task, trigger, accumulator, reactor, stream_accumulator"
                        ),
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        let contract =
            contract.unwrap_or_else(|| syn::parse_quote!(::cloacina_constructor_contract));
        let fidius_crate = fidius_crate.unwrap_or_else(|| "fidius_guest".to_string());

        if task.is_empty()
            && trigger.is_empty()
            && accumulator.is_empty()
            && reactor.is_empty()
            && stream_accumulator.is_empty()
        {
            return Err(syn::Error::new(
                input.span(),
                "constructor_provider! requires at least one member (task/trigger/accumulator/reactor/stream_accumulator = [..])",
            ));
        }

        Ok(ProviderArgs {
            name,
            version,
            component,
            contract,
            fidius_crate,
            task,
            trigger,
            accumulator,
            reactor,
            stream_accumulator,
        })
    }
}

/// The entry point of the `constructor_provider!` function-like macro.
pub fn constructor_provider(input: TokenStream) -> TokenStream {
    let args = parse_macro_input!(input as ProviderArgs);
    expand(args).into()
}

/// [`constructor_provider`] on `proc_macro2` tokens, so unit tests can call it.
#[cfg(test)]
pub(crate) fn constructor_provider2(input: TokenStream2) -> TokenStream2 {
    syn::parse2::<ProviderArgs>(input)
        .map(expand)
        .unwrap_or_else(|e| e.to_compile_error())
}

fn expand(args: ProviderArgs) -> TokenStream2 {
    let contract = &args.contract;
    let fidius_crate = LitStr::new(&args.fidius_crate, Span::call_site());

    // The provider name defaults to the provider crate's own Cargo package name so
    // build-time (`cargo metadata`) and load-time (`find_wasm_package`) resolve the
    // consumer's `from` against the SAME string (CLOACINA-A-0010). `env!` in the emitted code
    // resolves in the provider crate, i.e. its own `CARGO_PKG_NAME`.
    let name_expr = match &args.name {
        Some(n) => quote! { #n.to_string() },
        None => quote! { ::std::string::String::from(env!("CARGO_PKG_NAME")) },
    };
    // Component filename default (`-`→`_` + `.wasm`); packaging overrides it with the
    // actual built artifact, so this is only a hint.
    let component_expr = match (&args.component, &args.name) {
        (Some(c), _) => quote! { #c.to_string() },
        (None, Some(n)) => {
            let c = format!("{}.wasm", n.replace('-', "_"));
            quote! { #c.to_string() }
        }
        (None, None) => {
            quote! { format!("{}.wasm", env!("CARGO_PKG_NAME").replace('-', "_")) }
        }
    };

    // One fidius shell per KIND present.
    let mut shells: Vec<TokenStream2> = Vec::new();
    for (kind, members) in [
        (Kind::Task, &args.task),
        (Kind::Trigger, &args.trigger),
        (Kind::Accumulator, &args.accumulator),
        (Kind::Reactor, &args.reactor),
    ] {
        if members.is_empty() {
            continue;
        }
        shells.push(kind_shell(kind, members, contract, &fidius_crate));
    }
    // CLOACINA-T-0904: the STREAM accumulator shell (its own server-streaming
    // `source` interface + `__ProviderStreamAccumulator` holder). Native-only for
    // now — wasm streaming parity is deferred (CLOACINA-T-0906/0907).
    if !args.stream_accumulator.is_empty() {
        shells.push(stream_accumulator_shell(&args.stream_accumulator, contract));
    }

    // The crate-level provider manifest — every member across every kind. Pure
    // serde, emitted on all targets (the packaging `emit_manifest` bin reads it).
    let all_members: Vec<&Ident> = args
        .task
        .iter()
        .chain(args.trigger.iter())
        .chain(args.accumulator.iter())
        .chain(args.reactor.iter())
        .chain(args.stream_accumulator.iter())
        .collect();
    let manifest_exprs = all_members
        .iter()
        .map(|m| quote! { #m::__constructor_manifest() });

    let version_expr = match &args.version {
        Some(v) => quote! { #v.to_string() },
        None => quote! { ::std::string::String::from(env!("CARGO_PKG_VERSION")) },
    };

    quote! {
        #(#shells)*

        // COLLIERY-I-0138 (CLOACINA-T-0902/0903): a NATIVE provider is a host cdylib the
        // loader `dlopen`s — it must export `fidius_get_registry` (via dlsym)
        // so `load_library` can enumerate the `#[plugin_impl]` holders. Emitted
        // ONCE per crate, native-only (the wasm path uses component exports, not
        // dlsym). Uses `fidius_core` — the same crate the native shells target.
        #[cfg(all(not(target_arch = "wasm32"), feature = "native"))]
        ::fidius_core::fidius_plugin_registry!();

        /// CLOACINA-A-0011/T-0837: the provider manifest (`provider.json`) — the
        /// `List[Constructor]` index over this suite's members. Packaging's
        /// `emit_manifest` bin serializes this; the loader reads it to select a
        /// member by `constructor = "<name>"`. Emitted on every target.
        // Generated for the user's crate, which may not use it.
        #[allow(dead_code)]
        pub fn __provider_manifest() -> #contract::ProviderManifest {
            #contract::ProviderManifest {
                name: #name_expr,
                version: #version_expr,
                component: #component_expr,
                // Default runtime; the packaging step overrides this to `native`
                // when built via `cloacinactl constructor package --native`
                // (CLOACINA-T-0902 field; CLOACINA-T-0903 native build path sets it).
                runtime: #contract::ProviderRuntime::Wasm,
                constructors: ::std::vec![ #(#manifest_exprs),* ],
            }
        }
    }
}

/// The fidius shell for one kind (CLOACINA-T-0903, CLOACINA-T-1305).
///
/// The shell has the interface, the configure wire type, the holder with its
/// `#[plugin_impl]`, and a `configure` that selects the member by name. This
/// function emits the shell three times, each under its own `cfg`:
///
/// - For `wasm32-wasip2`, with sync exports (`crate = fidius_guest`, gate
///   `all(target_arch = "wasm32", not(target_env = "p3"))`).
/// - For `wasm32-wasip3`, with async task and trigger exports (`crate =
///   fidius_guest`, gate `all(target_arch = "wasm32", target_env = "p3")`).
/// - For the native host (`crate = fidius_core`, gate
///   `all(not(target_arch = "wasm32"), feature = "native")`). This build is a
///   host cdylib. The loader opens it with `load_library` and
///   `PluginHandle::configure_from_loaded`.
///
/// The gates exclude each other, so the `configure` and holder types with the
/// same names never collide. The `#[constructor]` bodies are the same for each
/// target.
fn kind_shell(
    kind: Kind,
    members: &[Ident],
    contract: &Path,
    fidius_crate: &LitStr,
) -> TokenStream2 {
    // `fidius_crate` is the wasm-guest crate (default `fidius_guest`). The native
    // variant targets `fidius_core` — the same crate the host loader re-declares
    // the interface against (constructor_loader.rs `crate = "fidius_core"`).
    let native_crate = LitStr::new("fidius_core", Span::call_site());
    // CLOACINA-T-1305: two WASM shells, by target. `wasm32-wasip2` (WASI 0.2)
    // keeps sync exports; `wasm32-wasip3` (WASI 0.3, `target_env = "p3"`)
    // declares the task and trigger methods `async fn`, so they build as
    // WASI 0.3 async exports.
    let wasm_p2_cfg = quote! { #[cfg(all(target_arch = "wasm32", not(target_env = "p3")))] };
    let wasm_p3_cfg = quote! { #[cfg(all(target_arch = "wasm32", target_env = "p3"))] };
    // COLLIERY-I-0138: the native shell needs `fidius_core`/`fidius_macro` as HOST
    // deps. Gate it behind BOTH not-wasm AND a `native` feature (mirroring the
    // packaged-workflow `packaged` feature) so a WASM-only provider — whose host
    // `emit_manifest` build has no fidius_core — is NOT forced to carry native
    // deps. A native provider crate opts in with `features = ["native"]`.
    let native_cfg = quote! { #[cfg(all(not(target_arch = "wasm32"), feature = "native"))] };

    // CLOACINA-T-1150: the native shell points the provider's `tracing` and
    // `log` at the host's log (the host binds `CloacinaLog` at load). The wasm
    // shell does not.
    let native_log = quote! { #contract::host_log::install(); };
    // CLOACINA-T-1304: the native shell declares the task and trigger methods
    // `async fn` (fidius 0.6 async calls; the provider crate turns on the
    // `async` feature of fidius-core). The `wasm32-wasip2` shell keeps a sync
    // export: it runs the member's future to its end without a runtime.
    // CLOACINA-T-1305: the `wasm32-wasip3` shell declares them `async fn` too
    // (the provider crate turns on the `wasi-p3` feature of fidius-guest and
    // fidius-macro).
    let wasm_p2 = kind_shell_variant(
        kind,
        members,
        contract,
        fidius_crate,
        &wasm_p2_cfg,
        &TokenStream2::new(),
        false,
    );
    let wasm_p3 = kind_shell_variant(
        kind,
        members,
        contract,
        fidius_crate,
        &wasm_p3_cfg,
        &TokenStream2::new(),
        kind.is_async(),
    );
    let native = kind_shell_variant(
        kind,
        members,
        contract,
        &native_crate,
        &native_cfg,
        &native_log,
        kind.is_async(),
    );
    quote! {
        #wasm_p2
        #wasm_p3
        #native
    }
}

/// One copy of the shell of a kind, under one `cfg` gate (see [`kind_shell`]).
///
/// `cfg` is the gate. `fidius_crate` is the fidius crate path for the code that
/// the fidius macros generate for this target. `log_install` runs at the start
/// of `configure` and of each call; it is empty for WASM. If `async_method` is
/// true, the method is an `async fn`. If it is false for a task or a trigger,
/// the sync method runs the future of the member with no runtime.
fn kind_shell_variant(
    kind: Kind,
    members: &[Ident],
    contract: &Path,
    fidius_crate: &LitStr,
    cfg: &TokenStream2,
    log_install: &TokenStream2,
    async_method: bool,
) -> TokenStream2 {
    let trait_ident = kind.trait_ident();
    let method_ident = kind.method_ident();
    let object_ident = kind.object_ident();
    let infix = kind.shell_infix();
    let configure_ty = format_ident!("__Provider{}Configure", infix);
    let holder_ty = format_ident!("__Provider{}", infix);
    let no_member = LitStr::new(kind.no_member_outcome(), Span::call_site());
    let version = proc_macro2::Literal::u32_unsuffixed(kind.interface_version());
    let member_call = quote! {
        #contract::#object_ident::#method_ident(__m.as_ref(), invocation_json)
    };
    // The trait method and its body, by the shape of the method.
    let (signature, call) = if async_method && !log_install.is_empty() {
        // CLOACINA-T-1310: the native member runs on the provider's own
        // runtime; its log lines carry the host's log context of the call, so
        // the host writes them in the caller's span.
        (
            quote! { async fn #method_ident(&self, invocation_json: String) -> String },
            quote! {
                #contract::host_log::in_context(
                    #contract::host_log::context_of(&invocation_json),
                    #member_call,
                )
                .await
            },
        )
    } else if async_method {
        (
            quote! { async fn #method_ident(&self, invocation_json: String) -> String },
            quote! { #member_call.await },
        )
    } else if kind.is_async() {
        let waited = LitStr::new(kind.waited_outcome(), Span::call_site());
        (
            quote! { fn #method_ident(&self, invocation_json: String) -> String },
            quote! {
                #contract::__private::drive_without_runtime(#member_call)
                    .unwrap_or_else(|| #waited.to_string())
            },
        )
    } else {
        (
            quote! { fn #method_ident(&self, invocation_json: String) -> String },
            member_call,
        )
    };

    // The name-dispatch: pick the member whose `__constructor_name()` matches and
    // build it from the per-member config bytes.
    let dispatch_arms = members.iter().map(|m| {
        quote! {
            if __c.name == #m::__constructor_name() {
                return Self { inner: ::std::option::Option::Some(#m::__constructor_make(&__c.config)) };
            }
        }
    });

    quote! {
        // The interface trait — byte-identical to the host loader's re-declaration
        // so the fidius interface hash matches at load.
        #cfg
        #[::fidius_macro::plugin_interface(version = #version, buffer = PluginAllocated, crate = #fidius_crate)]
        pub trait #trait_ident: Send + Sync {
            #signature;
        }

        /// The suite `configure` payload for this kind: `(member-name, that
        /// member's config bytes)`. The host serializes it at load; fidius's
        /// `fidius-configure` decodes it here before name-dispatch.
        #cfg
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        pub struct #configure_ty {
            pub name: ::std::string::String,
            pub config: ::std::vec::Vec<u8>,
        }

        #cfg
        pub struct #holder_ty {
            inner: ::std::option::Option<::std::boxed::Box<dyn #contract::#object_ident>>,
        }

        #cfg
        #[::fidius_macro::plugin_impl(#trait_ident, crate = #fidius_crate, config = #configure_ty)]
        impl #trait_ident for #holder_ty {
            #signature {
                #log_install
                match &self.inner {
                    ::std::option::Option::Some(__m) => #call,
                    ::std::option::Option::None => #no_member.to_string(),
                }
            }
        }

        #cfg
        impl #holder_ty {
            // The fidius `configure` hook: select the member named in the payload
            // and build it once at load.
            fn configure(__c: #configure_ty) -> Self {
                #log_install
                #(#dispatch_arms)*
                Self { inner: ::std::option::Option::None }
            }
        }
    }
}

/// CLOACINA-T-0904: the suite shell for stream accumulators.
///
/// The shell has one server-streaming `source` method
/// (`-> fidius_core::Stream<String>`). The host reads the stream with
/// `PluginHandle::call_streaming`. The shell is native only (`crate =
/// fidius_core`, gated on `feature = "native"`). WASM streaming is future work
/// (CLOACINA-T-0906/0907), so a WASM build of the provider does not have this shell.
///
/// The shell works as [`kind_shell_variant`] does: `configure` selects the
/// member by name and boxes it. The holder method puts the boxed iterator of
/// the member in a `Stream<String>`.
fn stream_accumulator_shell(members: &[Ident], contract: &Path) -> TokenStream2 {
    let native_crate = LitStr::new("fidius_core", Span::call_site());
    let cfg = quote! { #[cfg(all(not(target_arch = "wasm32"), feature = "native"))] };
    let trait_ident = format_ident!("StreamAccumulatorConstructor");
    let configure_ty = format_ident!("__ProviderStreamAccumulatorConfigure");
    let holder_ty = format_ident!("__ProviderStreamAccumulator");

    let dispatch_arms = members.iter().map(|m| {
        quote! {
            if __c.name == #m::__constructor_name() {
                return Self {
                    inner: ::std::option::Option::Some(#m::__constructor_make(&__c.config)),
                    durable: ::std::sync::Mutex::new(::std::option::Option::None),
                };
            }
        }
    });

    quote! {
        // The server-streaming interface — byte-identical to the host loader's
        // re-declaration so the fidius interface hash matches at load. The single
        // `source` method returns a `fidius_core::Stream<String>` (FIDIUS-I-0026),
        // which the host routes through `call_streaming`. The `_seed` arg exists
        // only because a streaming call carries an argument tuple; it is ignored.
        #cfg
        #[::fidius_macro::plugin_interface(version = 2, buffer = PluginAllocated, crate = #native_crate)]
        pub trait #trait_ident: Send + Sync {
            fn source(&self, seed: u64) -> ::fidius_core::Stream<String>;
            // CLOACINA-T-1323: the host stored the first `count` items of the
            // stream. `false`: this source is told nothing.
            fn durable(&self, count: u64) -> bool;
        }

        #cfg
        #[derive(::serde::Serialize, ::serde::Deserialize)]
        pub struct #configure_ty {
            pub name: ::std::string::String,
            pub config: ::std::vec::Vec<u8>,
        }

        #cfg
        pub struct #holder_ty {
            inner: ::std::option::Option<
                ::std::boxed::Box<dyn #contract::StreamAccumulatorObject>,
            >,
            // The function of the stream that `source` started.
            durable: ::std::sync::Mutex<
                ::std::option::Option<::std::boxed::Box<dyn Fn(u64) + Send + Sync>>,
            >,
        }

        #cfg
        #[::fidius_macro::plugin_impl(#trait_ident, crate = #native_crate, config = #configure_ty)]
        impl #trait_ident for #holder_ty {
            fn source(&self, _seed: u64) -> ::fidius_core::Stream<String> {
                // CLOACINA-T-1150: the provider's log lines go to the host's log.
                #contract::host_log::install();
                match &self.inner {
                    ::std::option::Option::Some(__m) => {
                        let __started =
                            #contract::StreamAccumulatorObject::source_acked(__m.as_ref());
                        *self.durable.lock().unwrap_or_else(|e| e.into_inner()) =
                            __started.durable;
                        ::fidius_core::Stream::from_iter(__started.items)
                    }
                    ::std::option::Option::None => {
                        ::fidius_core::Stream::from_iter(::std::iter::empty::<String>())
                    }
                }
            }

            fn durable(&self, count: u64) -> bool {
                match &*self.durable.lock().unwrap_or_else(|e| e.into_inner()) {
                    ::std::option::Option::Some(__durable) => {
                        __durable(count);
                        true
                    }
                    ::std::option::Option::None => false,
                }
            }
        }

        #cfg
        impl #holder_ty {
            fn configure(__c: #configure_ty) -> Self {
                #contract::host_log::install();
                #(#dispatch_arms)*
                Self {
                    inner: ::std::option::Option::None,
                    durable: ::std::sync::Mutex::new(::std::option::Option::None),
                }
            }
        }
    }
}
