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

//! The unified `#[workflow]` attribute macro.
//!
//! Put it on a `pub mod` that contains `#[task]` functions. The macro finds
//! the tasks, checks the dependencies and generates the registration code.
//!
//! - Without the `packaged` feature (embedded mode), it emits
//!   `inventory::submit!` entries. `cloacina::Runtime::seed_from_inventory`
//!   reads them at run time.
//! - With the `packaged` feature (packaged mode), it generates the fidius
//!   plugin code of the package.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use std::collections::{HashMap, HashSet};
use syn::{
    Expr, Ident, ItemMod, LitStr, Result as SynResult, Token,
    parse::{Parse, ParseStream},
};

use crate::packaged_workflow::{
    build_package_graph_data, compile_checks_skipped, detect_package_cycles,
    find_similar_package_task_names,
};
use crate::registry::with_registry;
use crate::tasks::TaskAttributes;

/// The attributes of the unified `#[workflow]` macro.
///
/// # Fields
///
/// * `name` - The unique name of the workflow. The workflow must have it.
/// * `tenant` - The tenant (optional, default "public").
/// * `description` - An optional description.
/// * `author` - The optional author.
#[derive(Default)]
pub struct UnifiedWorkflowAttributes {
    pub name: String,
    pub tenant: String,
    pub description: Option<String>,
    pub author: Option<String>,
    /// COLLIERY-I-0101 / T-A: the names of the triggers that this workflow subscribes
    /// to. At load time, the reconciler binds each named trigger to this
    /// workflow. This list replaces the `[[triggers]]` table of the manifest,
    /// which T-E removes.
    pub triggers: Vec<String>,
    /// CLOACINA-T-1224: `reactor("name", when = "...")` entries of `triggers`.
    pub reactor_subscriptions: Vec<ReactorSubscriptionAttr>,
    /// CLOACINA-T-1045: `priority = N`, 0 (the highest) to 10. `None` is the
    /// default priority, 5.
    pub priority: Option<u8>,
    /// COLLIERY-I-0127 / CLOACINA-T-0756: the declared workflow params, from
    /// `#[workflow(params( name: Type [= default], … ))]`. The input-interface
    /// FFI entry point shows them as `InputSlot`s with JSON Schema types.
    pub params: Vec<WorkflowParam>,
    /// COLLIERY-I-0132 / CLOACINA-T-0859: the declared required secrets, from
    /// `#[workflow(secrets( name1, name2, … ))]`. Each secret is an encrypted
    /// `InputSlot` (marker `encrypted: true`) next to the params. Thus the
    /// manifest and the FFI metadata list the secrets that the workflow needs.
    /// A `{"$secret": "name"}` reference binds a secret for each instance.
    pub secrets: Vec<String>,
}

/// One `reactor("name", when = "...")` entry of the `triggers` of a workflow
/// (CLOACINA-T-1224).
pub struct ReactorSubscriptionAttr {
    pub reactor: String,
    pub when: Option<String>,
    pub span: Span,
}

/// One declared workflow parameter (COLLIERY-I-0127). With `default = None`,
/// the caller must give the param. With `Some(expr)`, the param is optional,
/// with that default.
pub struct WorkflowParam {
    pub name: String,
    pub ty: syn::Type,
    pub default: Option<syn::Expr>,
}

/// CLOACINA-T-0829: one `constructor!(...)` declaration in a `#[workflow]` module.
/// It puts a packaged constructor into the DAG as a primitive node.
///
/// The consumer form:
///
/// ```rust,ignore
/// constructor!(
///     id = "greet",                    // the DAG node id other tasks depend on
///     from = "acme/text@0.1",          // the provider package (name[@version])
///     constructor = "prefix",          // which constructor inside the provider
///     config = { prefix = "hello, " }, // bound once at load
///     dependencies = ["load_user"],    // wired into the DAG like a #[task]
///     runtime = "wasm",                // optional trust-tier pin (CLOACINA-T-0920)
/// );
/// ```
struct ConstructorNodeDecl {
    /// The DAG node ID. Dependent tasks refer to it. It is not the name of the
    /// constructor in the provider manifest.
    id: String,
    /// The reference to the provider package: `name[@version]`.
    from: String,
    /// The constructor in the provider, by its name in the provider manifest.
    constructor: String,
    /// `config = { key = expr, … }`, bound one time at load (key and value expression).
    config: Vec<(String, Expr)>,
    /// The IDs of the upstream DAG nodes that this constructor depends on.
    dependencies: Vec<String>,
    /// `grants = { http=[..], tcp=[..], fs=[..], env=[..], secrets=[..] }`: the tenant
    /// capability grants as raw `(kind, patterns)` pairs (CLOACINA-T-0834). With
    /// no grants, the constructor gets no access.
    grants: Vec<(String, Vec<String>)>,
    /// CLOACINA-T-0920: the optional `runtime = "wasm" | "native"` trust-tier pin.
    /// With a pin, the load fails if the runtime of the resolved provider is
    /// different. Thus a provider that changes its runtime in a new version
    /// cannot silently change the trust tier of the consumer. `"native"` also
    /// states that `grants` are advisory only on that tier.
    runtime: Option<String>,
}

/// Parse a `runtime = "wasm" | "native"` trust-tier pin (CLOACINA-T-0920).
/// `constructor!(...)`, `#[reactor(...)]` and `#[trigger(...)]` use it, so the
/// grammar is the same on each surface. Any other value is a compile error.
/// The pin must be exact, so a typo never becomes "no pin".
pub(crate) fn parse_runtime_pin(input: ParseStream) -> SynResult<String> {
    let lit: LitStr = input.parse()?;
    let value = lit.value();
    if !matches!(value.as_str(), "wasm" | "native") {
        return Err(syn::Error::new(
            lit.span(),
            format!("unknown runtime '{value}'. Valid runtimes: \"wasm\", \"native\""),
        ));
    }
    Ok(value)
}

/// Parse a `grants = { http=[..], tcp=[..], fs=[..], env=[..], secrets=[..] }` block
/// into raw `(kind, patterns)` pairs (CLOACINA-T-0834 / [[CLOACINA-D-0014]]).
///
/// This is the grammar of the tenant capability grants. Each consumer surface
/// uses it: `constructor!`, `#[reactor]` and `#[trigger]`. The `secrets` kind
/// is the allow-list of named secrets (CLOACINA-T-0860, design D-3). Each entry
/// is the name of a secret that the constructor can resolve. The constructor
/// cannot resolve other secrets.
///
/// The caller has already read the `grants` identifier and the `=`. An
/// unknown grant kind is a compile error.
pub(crate) fn parse_grants_block(input: ParseStream) -> SynResult<Vec<(String, Vec<String>)>> {
    let content;
    syn::braced!(content in input);
    let mut grants: Vec<(String, Vec<String>)> = Vec::new();
    while !content.is_empty() {
        let gkey: Ident = content.parse()?;
        let kind = gkey.to_string();
        if !matches!(kind.as_str(), "http" | "tcp" | "fs" | "env" | "secrets") {
            return Err(syn::Error::new(
                gkey.span(),
                format!("unknown grant kind '{kind}'. Valid kinds: http, tcp, fs, env, secrets"),
            ));
        }
        content.parse::<Token![=]>()?;
        let list;
        syn::bracketed!(list in content);
        let mut patterns: Vec<String> = Vec::new();
        while !list.is_empty() {
            patterns.push(list.parse::<LitStr>()?.value());
            if !list.is_empty() {
                list.parse::<Token![,]>()?;
            }
        }
        grants.push((kind, patterns));
        if !content.is_empty() {
            content.parse::<Token![,]>()?;
        }
    }
    Ok(grants)
}

/// Parse a `config = { key = expr, … }` block into `(key, expr)` pairs.
/// `constructor!(...)`, `#[reactor(...)]` and `#[trigger(...)]` use it. The
/// load binds each value to the config field of the same name.
pub(crate) fn parse_config_block(input: ParseStream) -> SynResult<Vec<(String, Expr)>> {
    let content;
    syn::braced!(content in input);
    let mut config = Vec::new();
    while !content.is_empty() {
        let key: Ident = content.parse()?;
        content.parse::<Token![=]>()?;
        let value: Expr = content.parse()?;
        config.push((key.to_string(), value));
        if !content.is_empty() {
            content.parse::<Token![,]>()?;
        }
    }
    Ok(config)
}

/// Parse a `["a", "b"]` list of string literals. `dependencies` of `#[task]`
/// and of `constructor!(...)` use it.
pub(crate) fn parse_string_list(input: ParseStream) -> SynResult<Vec<String>> {
    let content;
    syn::bracketed!(content in input);
    let mut list = Vec::new();
    while !content.is_empty() {
        list.push(content.parse::<LitStr>()?.value());
        if !content.is_empty() {
            content.parse::<Token![,]>()?;
        }
    }
    Ok(list)
}

/// Parse a string literal that is not empty. An empty one is the error
/// `message`.
pub(crate) fn parse_non_empty_lit(input: ParseStream, message: &str) -> SynResult<LitStr> {
    let lit: LitStr = input.parse()?;
    if lit.value().is_empty() {
        return Err(syn::Error::new(lit.span(), message));
    }
    Ok(lit)
}

/// Set `slot` to the value that `parse` gives. If `slot` already has a
/// value, the attribute `key` is a duplicate: the result is the error
/// "duplicate '`key`' field", and `parse` does not run.
pub(crate) fn set_once<T>(
    slot: &mut Option<T>,
    key: &Ident,
    parse: impl FnOnce() -> SynResult<T>,
) -> SynResult<()> {
    if slot.is_some() {
        return Err(syn::Error::new(
            key.span(),
            format!("duplicate '{key}' field"),
        ));
    }
    *slot = Some(parse()?);
    Ok(())
}

impl Parse for ConstructorNodeDecl {
    fn parse(input: ParseStream) -> SynResult<Self> {
        let mut id: Option<String> = None;
        let mut from: Option<String> = None;
        let mut constructor: Option<String> = None;
        let mut config: Vec<(String, Expr)> = Vec::new();
        let mut dependencies: Vec<String> = Vec::new();
        let mut grants: Vec<(String, Vec<String>)> = Vec::new();
        let mut runtime: Option<String> = None;

        while !input.is_empty() {
            let key: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            match key.to_string().as_str() {
                "id" => id = Some(input.parse::<LitStr>()?.value()),
                "from" => from = Some(input.parse::<LitStr>()?.value()),
                "constructor" => constructor = Some(input.parse::<LitStr>()?.value()),
                "grants" => grants = parse_grants_block(input)?,
                "runtime" => runtime = Some(parse_runtime_pin(input)?),
                "config" => config.extend(parse_config_block(input)?),
                "dependencies" => dependencies.extend(parse_string_list(input)?),
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!(
                            "unknown constructor! field '{}'. Valid fields: id, from, \
                             constructor, config, dependencies, grants, runtime",
                            other
                        ),
                    ));
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        let id =
            id.ok_or_else(|| syn::Error::new(Span::call_site(), "constructor! requires an `id`"))?;
        let from = from.ok_or_else(|| {
            syn::Error::new(Span::call_site(), "constructor! requires a `from` provider")
        })?;
        let constructor = constructor.ok_or_else(|| {
            syn::Error::new(
                Span::call_site(),
                "constructor! requires a `constructor` name",
            )
        })?;

        Ok(ConstructorNodeDecl {
            id,
            from,
            constructor,
            config,
            dependencies,
            grants,
            runtime,
        })
    }
}

/// True if `item` is a call of `constructor!(...)`. The `#[workflow]` macro
/// lowers this consumer form and removes it from the module.
fn is_constructor_macro(item: &syn::Item) -> bool {
    matches!(item, syn::Item::Macro(m) if m.mac.path.is_ident("constructor"))
}

impl Parse for UnifiedWorkflowAttributes {
    fn parse(input: ParseStream) -> SynResult<Self> {
        let mut attrs = UnifiedWorkflowAttributes {
            tenant: "public".to_string(),
            ..Default::default()
        };
        let mut name = None;

        while !input.is_empty() {
            let field_name: Ident = input.parse()?;
            // COLLIERY-I-0127 / COLLIERY-I-0132: `params(..)` and
            // `secrets(..)` use call syntax (parens), not `field = value`.
            if field_name == "secrets" {
                attrs.parse_secrets(input)?;
            } else if field_name == "params" {
                attrs.parse_params(input)?;
            } else {
                input.parse::<Token![=]>()?;
                if field_name == "name" {
                    name = Some(input.parse::<LitStr>()?.value());
                } else {
                    attrs.parse_field(&field_name, input)?;
                }
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        attrs.name = name.ok_or_else(|| {
            syn::Error::new(Span::call_site(), "#[workflow] requires 'name' attribute")
        })?;
        Ok(attrs)
    }
}

impl UnifiedWorkflowAttributes {
    /// Parse the value of a `field = value` attribute other than `name`. The
    /// caller has read the field name and the `=`.
    fn parse_field(&mut self, field_name: &Ident, input: ParseStream) -> SynResult<()> {
        match field_name.to_string().as_str() {
            "tenant" => self.tenant = input.parse::<LitStr>()?.value(),
            "description" => self.description = Some(input.parse::<LitStr>()?.value()),
            "author" => self.author = Some(input.parse::<LitStr>()?.value()),
            "triggers" => self.parse_triggers(input)?,
            // CLOACINA-T-1045: 0 (the highest) to 10; a value outside
            // the scale is a compile error at the attribute.
            "priority" => self.priority = Some(crate::tasks::parse_priority(input)?),
            _ => {
                return Err(syn::Error::new(
                    field_name.span(),
                    format!(
                        "Unknown attribute: '{}'. Valid attributes: name, tenant, description, author, triggers, priority, params, secrets",
                        field_name
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Parse `secrets( name1, name2, … )` (COLLIERY-I-0132). Each name is a
    /// required encrypted input.
    fn parse_secrets(&mut self, input: ParseStream) -> SynResult<()> {
        let content;
        syn::parenthesized!(content in input);
        while !content.is_empty() {
            let sname: Ident = content.parse()?;
            let sname_str = sname.to_string();
            if self.secrets.contains(&sname_str) {
                return Err(syn::Error::new(
                    sname.span(),
                    format!("duplicate workflow secret: '{}'", sname_str),
                ));
            }
            if self.params.iter().any(|p| p.name == sname_str) {
                return Err(syn::Error::new(
                    sname.span(),
                    format!("secret '{}' collides with a declared param name", sname_str),
                ));
            }
            self.secrets.push(sname_str);
            if !content.is_empty() {
                content.parse::<Token![,]>()?;
            }
        }
        Ok(())
    }

    /// Parse `params( name: Type [= default], … )` (COLLIERY-I-0127).
    fn parse_params(&mut self, input: ParseStream) -> SynResult<()> {
        let content;
        syn::parenthesized!(content in input);
        while !content.is_empty() {
            let (pname, param) = parse_workflow_param(&content)?;
            self.check_param_name(&pname)?;
            self.params.push(param);
            if !content.is_empty() {
                content.parse::<Token![,]>()?;
            }
        }
        Ok(())
    }

    /// Refuse a param whose name is already a param or a secret.
    fn check_param_name(&self, pname: &Ident) -> SynResult<()> {
        let pname_str = pname.to_string();
        if self.params.iter().any(|p| p.name == pname_str) {
            return Err(syn::Error::new(
                pname.span(),
                format!("duplicate workflow param: '{}'", pname_str),
            ));
        }
        if self.secrets.contains(&pname_str) {
            return Err(syn::Error::new(
                pname.span(),
                format!("param '{}' collides with a declared secret name", pname_str),
            ));
        }
        Ok(())
    }

    /// Parse `triggers = ["t1", reactor("pricing", when = "...")]`. A string
    /// names a trigger; `reactor(..)` subscribes the workflow to a reactor
    /// (CLOACINA-T-1224).
    fn parse_triggers(&mut self, input: ParseStream) -> SynResult<()> {
        let content;
        syn::bracketed!(content in input);
        while !content.is_empty() {
            if content.peek(LitStr) {
                let lit: LitStr = content.parse()?;
                self.triggers.push(lit.value());
            } else {
                self.add_reactor_subscription(parse_reactor_subscription(&content)?)?;
            }
            if !content.is_empty() {
                content.parse::<Token![,]>()?;
            }
        }
        Ok(())
    }

    /// Add a `reactor(..)` entry of `triggers`. Each reactor can be in the
    /// list one time only.
    fn add_reactor_subscription(&mut self, sub: ReactorSubscriptionAttr) -> SynResult<()> {
        if self
            .reactor_subscriptions
            .iter()
            .any(|s| s.reactor == sub.reactor)
        {
            return Err(syn::Error::new(
                sub.span,
                format!(
                    "reactor '{}' is listed more than once in triggers",
                    sub.reactor
                ),
            ));
        }
        self.reactor_subscriptions.push(sub);
        Ok(())
    }
}

/// Parse one `name: Type [= default]` entry of `params(..)`. The result has
/// the name token too, for the span of an error.
fn parse_workflow_param(content: ParseStream) -> SynResult<(Ident, WorkflowParam)> {
    let pname: Ident = content.parse()?;
    content.parse::<Token![:]>()?;
    let ty: syn::Type = content.parse()?;
    let default = if content.peek(Token![=]) {
        content.parse::<Token![=]>()?;
        Some(content.parse::<syn::Expr>()?)
    } else {
        None
    };
    let param = WorkflowParam {
        name: pname.to_string(),
        ty,
        default,
    };
    Ok((pname, param))
}

/// Parse `reactor("name")` or `reactor("name", when = "<CEL>")` in the
/// `triggers` list of a workflow (CLOACINA-T-1224). The load of the package
/// checks the CEL condition; this parser does not.
fn parse_reactor_subscription(input: ParseStream) -> SynResult<ReactorSubscriptionAttr> {
    let kind: Ident = input.parse()?;
    if kind != "reactor" {
        return Err(syn::Error::new(
            kind.span(),
            format!(
                "unknown entry '{kind}' in triggers. An entry is a trigger name (\"nightly\") \
                 or reactor(\"name\", when = \"<CEL>\")"
            ),
        ));
    }
    let args;
    syn::parenthesized!(args in input);
    let name: LitStr = args.parse()?;
    let reactor = name.value();
    if reactor.trim().is_empty() {
        return Err(syn::Error::new(name.span(), "reactor name cannot be empty"));
    }
    let mut when = None;
    if !args.is_empty() {
        args.parse::<Token![,]>()?;
    }
    while !args.is_empty() {
        let key: Ident = args.parse()?;
        args.parse::<Token![=]>()?;
        match key.to_string().as_str() {
            "when" => {
                let lit: LitStr = args.parse()?;
                if lit.value().trim().is_empty() {
                    return Err(syn::Error::new(
                        lit.span(),
                        "`when` cannot be empty; leave it out to start the workflow on every fire",
                    ));
                }
                when = Some(lit.value());
            }
            other => {
                return Err(syn::Error::new(
                    key.span(),
                    format!("unknown reactor(..) argument '{other}'. Valid: when"),
                ));
            }
        }
        if !args.is_empty() {
            args.parse::<Token![,]>()?;
        }
    }
    Ok(ReactorSubscriptionAttr {
        reactor,
        when,
        span: name.span(),
    })
}

/// The entry point of the `#[workflow]` attribute macro.
pub fn workflow_attr(args: TokenStream, input: TokenStream) -> TokenStream {
    workflow_attr2(args.into(), input.into()).into()
}

/// [`workflow_attr`] on `proc_macro2` tokens, so unit tests can call it.
pub(crate) fn workflow_attr2(args: TokenStream2, input: TokenStream2) -> TokenStream2 {
    let attrs = match syn::parse2::<UnifiedWorkflowAttributes>(args) {
        Ok(a) => a,
        Err(e) => return e.to_compile_error(),
    };

    let input_mod = match syn::parse2::<ItemMod>(input) {
        Ok(m) => m,
        Err(e) => {
            return syn::Error::new(
                Span::call_site(),
                format!("#[workflow] must be applied to a module: {}", e),
            )
            .to_compile_error();
        }
    };

    generate_workflow_attr(attrs, input_mod)
}

/// Generate the unified workflow implementation.
///
/// In embedded mode (no `packaged` feature), the output has:
/// - The original module with all its task functions.
/// - A function that makes the workflow.
/// - `inventory::submit!` entries for the workflow and its tasks.
///   `Runtime::seed_from_inventory` reads them at run time.
fn generate_workflow_attr(attrs: UnifiedWorkflowAttributes, input: ItemMod) -> TokenStream2 {
    let mod_name = &input.ident;
    let mod_vis = &input.vis;
    let mod_attrs = &input.attrs;

    let workflow_name = &attrs.name;
    let tenant = &attrs.tenant;
    let description = attrs.description.as_deref().unwrap_or("").to_string();
    let author = attrs.author.as_deref().unwrap_or("").to_string();

    let items: &[syn::Item] = match &input.content {
        Some((_, items)) => items,
        None => &[],
    };

    let nodes = match scan_module_nodes(items, workflow_name) {
        Ok(nodes) => nodes,
        Err(error) => return error,
    };

    if nodes.tasks.is_empty() && nodes.constructor_nodes.is_empty() {
        return syn::Error::new(
            mod_name.span(),
            "#[workflow] module must contain at least one #[task] function or constructor!(…) node",
        )
        .to_compile_error();
    }

    if let Err(error) = check_workflow_graph(mod_name, workflow_name, &nodes) {
        return error;
    }

    // Generate fingerprint
    let fingerprint = calculate_workflow_fingerprint(workflow_name, items);

    // Build graph data
    let graph_data_json =
        build_package_graph_data(&nodes.tasks, &nodes.task_dependencies, workflow_name);

    // Generate the module items (original content preserved).
    //
    // CLOACINA-T-0734: auto-injecting `use super::*;` here was tried and reverted
    // — it makes every existing workflow module's own `use super::*;` a
    // redundant glob and emits an `unused_imports` warning across the whole
    // codebase. The net ergonomic win (dropping one line) isn't worth the
    // warning noise unless we also sweep the manual imports out everywhere; the
    // signature de-ceremony (bare `Context` / `Result<()>`) is the substantive
    // win and lands without that side effect.
    // CLOACINA-T-0829: strip the `constructor!(…)` invocations — they are lowered to
    // DAG-node registration (below), not re-emitted as module items.
    let module_items = if input.content.is_some() {
        let kept: Vec<&syn::Item> = items
            .iter()
            .filter(|it| !is_constructor_macro(it))
            .collect();
        quote! { #(#kept)* }
    } else {
        quote! {}
    };

    // COLLIERY-I-0101 / T-C: TaskEntry inventory submissions emitted unconditionally
    // so the unified `cloacina::package!()` shell can walk them in packaged
    // cdylib builds. Embedded mode also needs them (Runtime::new() seeds
    // tasks from inventory).
    let task_inventory_entries =
        build_task_inventory_entries(tenant, workflow_name, mod_name, &nodes.tasks);

    // CLOACINA-T-0829: constructor!(…) DAG nodes register as TaskEntry's too (so the
    // executor resolves them via Runtime::get_task), but only in EMBEDDED mode —
    // the consumer form resolves + loads a WASM provider through cloacina's loader,
    // which a packaged (cdylib) build does not link. Packaged-mode constructor
    // nodes are a noted follow-on.
    let constructor_inventory_entries =
        build_constructor_inventory_entries(tenant, workflow_name, &nodes.constructor_nodes);

    let workflow_descriptor_entry = workflow_descriptor_entry(
        &attrs,
        &description,
        &author,
        &fingerprint,
        &graph_data_json,
    );

    // Generate embedded registration (when `packaged` feature is NOT active)
    let embedded_registration = generate_embedded_registration(
        mod_name,
        workflow_name,
        tenant,
        &description,
        &author,
        &fingerprint,
        &nodes.tasks,
        &nodes.task_dependencies,
        &nodes.constructor_nodes,
        attrs.priority,
    );

    // Generate packaged FFI exports (when `packaged` feature IS active)
    let packaged_registration = generate_packaged_registration(
        mod_name,
        workflow_name,
        &description,
        &author,
        &fingerprint,
        &graph_data_json,
        &nodes.tasks,
        &nodes.task_dependencies,
        &attrs.triggers,
    );

    // COLLIERY-I-0101 / T-C: per-macro `_ffi` plugin emission stripped. The unified
    // `cloacina::package!()` shell at the crate root is now the sole path
    // that produces a CloacinaPlugin export. Packaged cdylibs MUST declare
    // `cloacina::package!();` at the crate root for fidius to find them.
    let _ = packaged_registration;

    let embedded_registration = crate::build_mode_scope(quote! {
        #[cfg(not(feature = "packaged"))]
        const _: () = {
            #embedded_registration
        };
    });

    quote! {
        #(#mod_attrs)*
        #mod_vis mod #mod_name {
            #module_items
        }

        // COLLIERY-I-0101 / T-C: TaskEntry + WorkflowDescriptorEntry inventory
        // submissions fire in BOTH packaged and embedded modes. The unified
        // `cloacina::package!()` shell walks these from packaged cdylibs.
        #(#task_inventory_entries)*

        // CLOACINA-T-0829: constructor!(…) node registrations (embedded-only).
        #(#constructor_inventory_entries)*

        #workflow_descriptor_entry

        #embedded_registration
    }
}

/// The nodes that a `#[workflow]` module declares.
struct ModuleNodes {
    /// The function of each `#[task]`, by task ID.
    tasks: HashMap<String, syn::Ident>,
    /// The dependencies of each `#[task]`, by task ID.
    task_dependencies: HashMap<String, Vec<String>>,
    /// CLOACINA-T-0829: the `constructor!(...)` consumer declarations.
    constructor_nodes: Vec<ConstructorNodeDecl>,
}

/// Find the `#[task]` functions and the `constructor!(…)` nodes of the module
/// items. An error is the `compile_error!` output of the macro.
fn scan_module_nodes(
    items: &[syn::Item],
    workflow_name: &str,
) -> Result<ModuleNodes, TokenStream2> {
    let mut nodes = ModuleNodes {
        tasks: HashMap::new(),
        task_dependencies: HashMap::new(),
        constructor_nodes: Vec::new(),
    };
    for item in items {
        if let syn::Item::Macro(item_macro) = item
            && is_constructor_macro(item)
        {
            let decl = syn::parse2::<ConstructorNodeDecl>(item_macro.mac.tokens.clone())
                .map_err(|e| e.to_compile_error())?;
            nodes.constructor_nodes.push(decl);
        } else if let syn::Item::Fn(item_fn) = item
            && let Some(task_attrs) = task_attributes_of(item_fn)
        {
            nodes.add_task(&item_fn.sig.ident, task_attrs, workflow_name)?;
        }
    }
    Ok(nodes)
}

/// The attributes of the first `#[task]` attribute of `item_fn`. `None` if the
/// function has no `#[task]`, or if its attributes do not parse: such a
/// function is not a node of the workflow.
fn task_attributes_of(item_fn: &syn::ItemFn) -> Option<TaskAttributes> {
    let attr = item_fn
        .attrs
        .iter()
        .find(|attr| attr.path().is_ident("task"))?;
    // A bare `#[task]` (no parens) is a `Meta::Path`, so
    // `parse_args` fails — fall back to default attrs rather
    // than dropping the task from the DAG entirely
    // (CLOACINA-T-0732). `#[task(...)]` parses normally.
    match &attr.meta {
        syn::Meta::Path(_) => Some(TaskAttributes::default()),
        _ => attr.parse_args::<TaskAttributes>().ok(),
    }
}

impl ModuleNodes {
    /// Add the task of the function `fn_name`. A task ID is unique per
    /// workflow (CLOACINA-T-1208).
    fn add_task(
        &mut self,
        fn_name: &syn::Ident,
        task_attrs: TaskAttributes,
        workflow_name: &str,
    ) -> Result<(), TokenStream2> {
        // `id` defaults to the function name when omitted
        // (CLOACINA-T-0732). The task proc-macro applies the same
        // default at expansion; the workflow macro reads the
        // attrs directly to build the compile-time DAG, so it
        // must resolve the default here too — otherwise a bare
        // `#[task]` registers under an empty id.
        let task_id = if task_attrs.id.is_empty() {
            fn_name.to_string()
        } else {
            task_attrs.id
        };
        if let Some(first) = self.tasks.get(&task_id) {
            return Err(syn::Error::new(
                fn_name.span(),
                format!(
                    "Duplicate task ID '{}' in workflow '{}': the functions \
                     '{}' and '{}' both have it. A task ID is unique per \
                     workflow.",
                    task_id, workflow_name, first, fn_name
                ),
            )
            .to_compile_error());
        }
        self.tasks.insert(task_id.clone(), fn_name.clone());
        self.task_dependencies
            .insert(task_id, task_attrs.dependencies);
        Ok(())
    }
}

/// Check the dependency graph of the module nodes. An error is the
/// `compile_error!` output of the macro.
///
/// CLOACINA-T-0829: the check takes the #[task] nodes and the constructor!(…)
/// nodes together. Thus a task can depend on a constructor node (and the
/// reverse), and the check covers the dependencies of a constructor node too.
fn check_workflow_graph(
    mod_name: &syn::Ident,
    workflow_name: &str,
    nodes: &ModuleNodes,
) -> Result<(), TokenStream2> {
    let mut combined_deps: HashMap<String, Vec<String>> = nodes.task_dependencies.clone();
    let mut available_ids: HashSet<String> = nodes.tasks.keys().cloned().collect();
    for decl in &nodes.constructor_nodes {
        if available_ids.contains(&decl.id) {
            return Err(syn::Error::new(
                mod_name.span(),
                format!(
                    "constructor!(id = \"{}\") collides with another node id in workflow '{}'",
                    decl.id, workflow_name
                ),
            )
            .to_compile_error());
        }
        available_ids.insert(decl.id.clone());
        combined_deps.insert(decl.id.clone(), decl.dependencies.clone());
    }

    // Validate dependencies and check for cycles, except in the package
    // `cloacina` itself (CLOACINA-T-1198).
    if compile_checks_skipped() {
        return Ok(());
    }
    if let Some(err) = validate_dependencies(workflow_name, &available_ids, &combined_deps) {
        return Err(err);
    }
    if let Err(cycle_error) = detect_package_cycles(&combined_deps) {
        let error_msg = format!(
            "Circular dependency detected in workflow '{}': {}\n\n\
            Hint: Review your task dependencies to eliminate cycles.",
            workflow_name, cycle_error
        );
        return Err(quote! { compile_error!(#error_msg); });
    }
    Ok(())
}

/// The `WorkflowDescriptorEntry` inventory submissions of the workflow.
///
/// COLLIERY-I-0101 / T-C: WorkflowDescriptorEntry carries metadata the shell
/// can't derive from TaskEntry alone (description, author, fingerprint,
/// graph_data, triggers).
///
/// Emitted in both modes (library `cargo run` and packaged cdylib) so
/// `Runtime::new()` and `package!()` both pick it up. The cfg-gated paths
/// resolve through whichever crate the user actually depends on:
/// `cloacina` re-exports `cloacina_workflow_plugin` for library mode;
/// packaged cdylibs depend on `cloacina-workflow-plugin` directly.
fn workflow_descriptor_entry(
    attrs: &UnifiedWorkflowAttributes,
    description: &str,
    author: &str,
    fingerprint: &str,
    graph_data_json: &str,
) -> TokenStream2 {
    let workflow_name = &attrs.name;
    let triggers_vec: Vec<String> = attrs.triggers.clone();

    let reactor_subscriptions_embedded = reactor_subscriptions_fn(
        &attrs.reactor_subscriptions,
        quote! { ::cloacina::cloacina_workflow_plugin },
    );
    let reactor_subscriptions_packaged = reactor_subscriptions_fn(
        &attrs.reactor_subscriptions,
        quote! { ::cloacina_workflow_plugin },
    );

    let params_fn_embedded = params_fn(
        &attrs.params,
        &attrs.secrets,
        quote! { ::cloacina::__macro_support },
    );
    let params_fn_packaged = params_fn(
        &attrs.params,
        &attrs.secrets,
        quote! { ::cloacina_workflow::input_interface },
    );

    // CLOACINA-T-1045: the workflow's declared priority, `None` when not set.
    let priority_option = match attrs.priority {
        Some(value) => quote! { ::core::option::Option::Some(#value) },
        None => quote! { ::core::option::Option::None },
    };

    crate::build_mode_scope(quote! {
        #[cfg(not(feature = "packaged"))]
        ::cloacina::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina::cloacina_workflow_plugin::WorkflowDescriptorEntry {
                name: #workflow_name,
                description: #description,
                author: #author,
                fingerprint: #fingerprint,
                graph_data_json: #graph_data_json,
                triggers: || vec![#(#triggers_vec.to_string()),*],
                params: #params_fn_embedded,
                priority: #priority_option,
                reactor_subscriptions: #reactor_subscriptions_embedded,
            }
        }

        #[cfg(feature = "packaged")]
        ::cloacina_workflow_plugin::inventory::submit! {
            ::cloacina_workflow_plugin::WorkflowDescriptorEntry {
                name: #workflow_name,
                description: #description,
                author: #author,
                fingerprint: #fingerprint,
                graph_data_json: #graph_data_json,
                triggers: || vec![#(#triggers_vec.to_string()),*],
                params: #params_fn_packaged,
                priority: #priority_option,
                reactor_subscriptions: #reactor_subscriptions_packaged,
            }
        }
    })
}

/// CLOACINA-T-1224: the `reactor(..)` entries, as a fn the shell calls.
/// `prefix` is the path of the crate of `ReactorSubscriptionDecl`.
fn reactor_subscriptions_fn(
    subscriptions: &[ReactorSubscriptionAttr],
    prefix: TokenStream2,
) -> TokenStream2 {
    let entries: Vec<TokenStream2> = subscriptions
        .iter()
        .map(|s| {
            let reactor = &s.reactor;
            let when = match &s.when {
                Some(w) => quote! { ::core::option::Option::Some(#w.to_string()) },
                None => quote! { ::core::option::Option::None },
            };
            quote! {
                #prefix::ReactorSubscriptionDecl {
                    reactor: #reactor.to_string(),
                    when: #when,
                }
            }
        })
        .collect();
    quote! { || ::std::vec![ #(#entries),* ] }
}

/// COLLIERY-I-0127 / CLOACINA-T-0756: the `params` descriptor fn of the
/// WorkflowDescriptorEntry. `prefix` is the path of the input-interface items:
/// embedded output resolves through the re-export of `cloacina`, packaged
/// output through `cloacina-workflow` directly. The fn runs at
/// metadata-extraction time and produces a JSON array of `InputSlot`
/// (schemars-typed) for the params.
fn params_fn(params: &[WorkflowParam], secrets: &[String], prefix: TokenStream2) -> TokenStream2 {
    let mut slot_exprs: Vec<TokenStream2> = params
        .iter()
        .map(|p| {
            let pname = &p.name;
            let ty = &p.ty;
            match &p.default {
                None => quote! {
                    #prefix::InputSlot::required(#pname, #prefix::schema_for::<#ty>())
                },
                Some(def) => quote! {
                    #prefix::InputSlot::optional(
                        #pname,
                        #prefix::schema_for::<#ty>(),
                        #prefix::default_json(#def),
                    )
                },
            }
        })
        .collect();
    // CLOACINA-T-0859: declared secrets ride alongside params as encrypted
    // slots (`InputSlot::secret` → `encrypted: true`) in the same slot list,
    // so the manifest/FFI metadata carries which secrets are required.
    slot_exprs.extend(secrets.iter().map(|s| {
        quote! { #prefix::InputSlot::secret(#s) }
    }));
    quote! {
        || {
            let slots: ::std::vec::Vec<#prefix::InputSlot> =
                ::std::vec![ #(#slot_exprs),* ];
            #prefix::slots_to_json(&slots)
        }
    }
}

/// Check the task dependencies of the module. `available_ids` holds the
/// `#[task]` IDs and the `constructor!(…)` node IDs of this module
/// (CLOACINA-T-0829). Thus a dependency can point at either node kind.
fn validate_dependencies(
    workflow_name: &str,
    available_ids: &HashSet<String>,
    task_dependencies: &HashMap<String, Vec<String>>,
) -> Option<TokenStream2> {
    for (task_id, dependencies) in task_dependencies {
        for dep in dependencies {
            if !available_ids.contains(dep) {
                // Check the compile-time registry. The lock is always taken,
                // never skipped (CLOACINA-T-1208).
                let known = with_registry(|registry| registry.get_all_task_ids().contains(dep));
                if !known {
                    let available: Vec<String> = available_ids.iter().cloned().collect();
                    let suggestions = find_similar_package_task_names(dep, &available);

                    let mut msg = format!(
                        "Task '{}' in workflow '{}' depends on undefined task '{}'.\n\n",
                        task_id, workflow_name, dep
                    );
                    if !suggestions.is_empty() {
                        msg.push_str(&format!("Did you mean: {}?\n\n", suggestions.join(", ")));
                    }
                    msg.push_str(&format!("Available tasks: [{}]", available.join(", ")));
                    return Some(quote! { compile_error!(#msg); });
                }
            }
        }
    }

    None
}

/// Generate the registration code of embedded mode.
///
/// The output has the task constructors, the workflow constructor, the
/// namespace registration, and the `inventory::submit!` entries that seed
/// the runtime.
#[allow(clippy::too_many_arguments)]
fn generate_embedded_registration(
    mod_name: &syn::Ident,
    workflow_name: &str,
    tenant: &str,
    description: &str,
    author: &str,
    _fingerprint: &str,
    detected_tasks: &HashMap<String, syn::Ident>,
    _task_dependencies: &HashMap<String, Vec<String>>,
    constructor_nodes: &[ConstructorNodeDecl],
    priority: Option<u8>,
) -> TokenStream2 {
    let mod_path_prefix = quote! { #mod_name };
    // CLOACINA-T-1045: the workflow's declared priority.
    let priority_field = match priority {
        Some(value) => quote! { workflow.set_priority(#value); },
        None => quote! {},
    };

    // CLOACINA-T-0829: add each constructor!(…) node to the DAG. The node is the
    // dynamic analog of a #[task]: it carries the author-chosen id + namespaced
    // dependencies, and its `execute` delegates into the loaded WASM constructor.
    let constructor_addition_code: Vec<TokenStream2> = constructor_nodes
        .iter()
        .map(|decl| {
            let load_block = constructor_node_load_block(decl, tenant, workflow_name);
            quote! {
                workflow
                    .add_task(#load_block)
                    .expect("Failed to add constructor node to workflow");
            }
        })
        .collect();

    // Generate workflow constructor
    let task_addition_code: Vec<TokenStream2> = detected_tasks.values().map(|fn_name| {
            let constructor_name = syn::Ident::new(
                &format!("{}_task", fn_name),
                fn_name.span(),
            );
            let task_str = fn_name.to_string();
            let parts: Vec<&str> = task_str.split('_').collect();
            let pascal_case = parts
                .iter()
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        None => String::new(),
                        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    }
                })
                .collect::<String>();
            let struct_name = syn::Ident::new(&format!("{}Task", pascal_case), fn_name.span());

            let rewrite_trigger_rules = generate_trigger_rules_rewrite(tenant, workflow_name);

            quote! {
                {
                    let task = #mod_path_prefix::#constructor_name();
                    let rewritten_trigger_rules = {
                        let task_ref = &task;
                        #rewrite_trigger_rules
                    };
                    let dep_ids = #mod_path_prefix::#struct_name::dependency_task_ids();
                    let pkg_name = env!("CARGO_PKG_NAME");
                    let dep_namespaces: Vec<cloacina_workflow::TaskNamespace> = dep_ids.iter()
                        .map(|dep_id| cloacina_workflow::TaskNamespace::new(
                            #tenant,
                            pkg_name,
                            #workflow_name,
                            dep_id
                        ))
                        .collect();

                    let task_with_deps = task.with_dependencies(dep_namespaces);

                    struct TaskWithNamespacedTriggers<T> {
                        inner: T,
                        rewritten_trigger_rules: serde_json::Value,
                    }

                    #[::cloacina_workflow::__private::async_trait::async_trait]
                    impl<T: cloacina_workflow::Task> cloacina_workflow::Task for TaskWithNamespacedTriggers<T> {
                        async fn execute(&self, context: cloacina_workflow::Context<serde_json::Value>)
                            -> Result<cloacina_workflow::Context<serde_json::Value>, cloacina_workflow::TaskError> {
                            self.inner.execute(context).await
                        }
                        fn id(&self) -> &str { self.inner.id() }
                        fn dependencies(&self) -> &[cloacina_workflow::TaskNamespace] { self.inner.dependencies() }
                        fn retry_policy(&self) -> cloacina_workflow::retry::RetryPolicy { self.inner.retry_policy() }
                        fn trigger_rules(&self) -> serde_json::Value { self.rewritten_trigger_rules.clone() }
                        fn code_fingerprint(&self) -> Option<String> { self.inner.code_fingerprint() }
                        fn requires_handle(&self) -> bool { self.inner.requires_handle() }
                        fn timeout(&self) -> Option<std::time::Duration> { self.inner.timeout() }
                        fn placement(&self) -> cloacina_workflow::TaskPlacement { self.inner.placement() }
                    }

                    workflow.add_task(std::sync::Arc::new(TaskWithNamespacedTriggers {
                        inner: task_with_deps,
                        rewritten_trigger_rules,
                    })).expect("Failed to add task to workflow");
                }
            }
        })
        .collect();

    let safe_name = workflow_name.replace(['-', ' '], "_");
    let workflow_constructor_name = syn::Ident::new(
        &format!("_workflow_{}_constructor", safe_name),
        Span::call_site(),
    );

    let description_field = if !description.is_empty() {
        quote! { workflow.set_description(#description); }
    } else {
        quote! {}
    };

    let author_field = if !author.is_empty() {
        quote! { workflow.add_tag("author", #author); }
    } else {
        quote! {}
    };

    quote! {
        fn #workflow_constructor_name() -> cloacina::Workflow {
            let pkg_name = env!("CARGO_PKG_NAME");

            let mut workflow = cloacina::Workflow::new(#workflow_name);
            workflow.set_tenant(#tenant);
            workflow.set_package(pkg_name);
            #description_field
            #author_field
            #priority_field

            // Add tasks
            #(#task_addition_code)*

            // Add constructor!(…) DAG nodes (CLOACINA-T-0829)
            #(#constructor_addition_code)*

            workflow.validate().expect("Workflow validation failed");
            workflow.finalize()
        }

        cloacina::inventory::submit! {
            cloacina::WorkflowEntry {
                name: #workflow_name,
                constructor: #workflow_constructor_name,
            }
        }
    }
}

/// CLOACINA-T-0829: an expression that gives a cached
/// `Arc<dyn cloacina_workflow::Task>` for one `constructor!(…)` node.
///
/// The expression resolves the provider. It loads the WASM constructor
/// through the loader of `cloacina` and binds `config` one time. It wraps the
/// constructor as a DAG node with the ID of the author and the namespaced
/// dependencies. A `OnceLock` at each call site keeps the loaded node. Thus a
/// new instance of the workflow does not load the component again. A new
/// resolution of the task does not load it again either.
fn constructor_node_load_block(
    decl: &ConstructorNodeDecl,
    tenant: &str,
    workflow_name: &str,
) -> TokenStream2 {
    let id = &decl.id;
    let from = &decl.from;
    let constructor = &decl.constructor;
    let deps = &decl.dependencies;
    // CLOACINA-T-0829: `config = { name = value }` is NAME-keyed (true kwarg
    // semantics). fidius binds `#[config]` via bincode (positional, not
    // self-describing), so the author's WRITTEN order can't be trusted — instead we
    // hand the loader each `(name, value)` pair (value lowered to a `serde_json`
    // literal) and it reorders them into the guest's `#[config]` DECLARATION order
    // (read from the manifest) before serializing the bincode config tuple.
    let cfg_pairs = decl.config.iter().map(|(k, v)| {
        quote! { (#k.to_string(), ::cloacina::serde_json::json!(#v)) }
    });
    // CLOACINA-T-0834: lower `grants = { kind=[..] }` to raw `(kind, patterns)` pairs;
    // the loader translates them to a fidius egress policy + capability allow-list.
    let grant_pairs = decl.grants.iter().map(|(kind, patterns)| {
        quote! {
            (
                #kind.to_string(),
                ::std::vec![ #( #patterns.to_string() ),* ],
            )
        }
    });
    // CLOACINA-T-0920: lower the optional `runtime = "wasm"|"native"` trust-tier pin.
    // It rides the loader's Rust signature, NOT the packaged FFI declaration struct
    // (`ConstructorPackageMetadata` crosses a bincode wire — appending a field would
    // mis-decode every already-built cdylib). Embedded loads therefore carry the pin
    // directly; packaged loads resolve unpinned and are covered by the
    // grants-present-but-unenforced hardening, which keys off `grants` (already on
    // the wire).
    let runtime_pin = match decl.runtime.as_deref() {
        Some("wasm") => quote! {
            ::std::option::Option::Some(
                ::cloacina::__macro_support::ProviderRuntime::Wasm,
            )
        },
        Some("native") => quote! {
            ::std::option::Option::Some(
                ::cloacina::__macro_support::ProviderRuntime::Native,
            )
        },
        _ => quote! { ::std::option::Option::None },
    };

    quote! {
        {
            static __NODE: ::std::sync::OnceLock<
                ::std::sync::Arc<dyn ::cloacina_workflow::Task>,
            > = ::std::sync::OnceLock::new();
            __NODE
                .get_or_init(|| {
                    let pkg_name = env!("CARGO_PKG_NAME");
                    let __deps: ::std::vec::Vec<::cloacina_workflow::TaskNamespace> = ::std::vec![
                        #(
                            ::cloacina_workflow::TaskNamespace::new(
                                #tenant, pkg_name, #workflow_name, #deps,
                            )
                        ),*
                    ];
                    let __config: ::std::vec::Vec<(
                        ::std::string::String,
                        ::cloacina::serde_json::Value,
                    )> = ::std::vec![ #(#cfg_pairs),* ];
                    let __grants = ::cloacina::__macro_support::GrantSpec::from_pairs(
                        ::std::vec![ #(#grant_pairs),* ],
                    );
                    ::cloacina::__macro_support::load_constructor_node_pinned(
                        #id, #from, #constructor, __config, __deps, __grants, #runtime_pin,
                    )
                    .unwrap_or_else(|e| {
                        ::std::panic!("constructor!(id = \"{}\"): {}", #id, e)
                    })
                })
                .clone()
        }
    }
}

/// CLOACINA-T-0829: the inventory submissions for the `constructor!(…)` nodes.
///
/// In embedded mode (`cfg(not(packaged))`), each node gets a `TaskEntry`. The
/// constructor of the entry runs the WASM loader. `Runtime::get_task` uses it
/// to resolve the node at execution time.
///
/// In packaged mode (`cfg(feature = "packaged")`), the cdylib cannot link the
/// WASM loader. Each node then gets a `ConstructorEntry` declaration, with the
/// ID, `from`, `constructor`, config, grants and dependencies. The `package!()`
/// shell puts these into `get_constructor_metadata()`. The server links
/// wasmtime; it resolves and adds the node when it loads the workflow
/// (CLOACINA-T-0832). The function emits both forms, and the `cfg` selects one
/// for each build mode.
fn build_constructor_inventory_entries(
    tenant: &str,
    workflow_name: &str,
    constructor_nodes: &[ConstructorNodeDecl],
) -> Vec<TokenStream2> {
    constructor_nodes
        .iter()
        .map(|decl| {
            let id = &decl.id;
            let from = &decl.from;
            let constructor = &decl.constructor;
            let deps = &decl.dependencies;
            let load_block = constructor_node_load_block(decl, tenant, workflow_name);

            // Packaged-mode declaration: lower config to serde_json pairs (via the
            // plugin crate's re-exported serde_json so the cdylib needs no direct
            // dep) and grants to the raw `(kind, patterns)` pairs.
            let cfg_pairs = decl.config.iter().map(|(k, v)| {
                quote! {
                    (
                        #k.to_string(),
                        ::cloacina_workflow_plugin::serde_json::json!(#v),
                    )
                }
            });
            let grant_pairs = decl.grants.iter().map(|(kind, patterns)| {
                quote! {
                    (
                        #kind.to_string(),
                        ::std::vec![ #( #patterns.to_string() ),* ],
                    )
                }
            });

            crate::build_mode_scope(quote! {
                #[cfg(not(feature = "packaged"))]
                ::cloacina::cloacina_workflow_plugin::inventory::submit! {
                    ::cloacina::cloacina_workflow_plugin::TaskEntry {
                        namespace: || ::cloacina_workflow::TaskNamespace::new(
                            #tenant,
                            env!("CARGO_PKG_NAME"),
                            #workflow_name,
                            #id,
                        ),
                        constructor: || #load_block,
                    }
                }

                #[cfg(feature = "packaged")]
                ::cloacina_workflow_plugin::inventory::submit! {
                    ::cloacina_workflow_plugin::ConstructorEntry {
                        workflow: #workflow_name,
                        id: #id,
                        from: #from,
                        constructor: #constructor,
                        config: || ::std::vec![ #(#cfg_pairs),* ],
                        grants: || ::std::vec![ #(#grant_pairs),* ],
                        dependencies: || ::std::vec![ #( #deps.to_string() ),* ],
                    }
                }
            })
        })
        .collect()
}

/// Build the `inventory::submit!` blocks for each task of the workflow.
///
/// The macro emits them in each build mode, with and without
/// `feature = "packaged"` (T-C / COLLIERY-I-0101). Thus the unified
/// `cloacina::package!()` shell can read `inventory::iter::<TaskEntry>` in a
/// packaged cdylib build.
fn build_task_inventory_entries(
    tenant: &str,
    workflow_name: &str,
    mod_name: &syn::Ident,
    detected_tasks: &HashMap<String, syn::Ident>,
) -> Vec<TokenStream2> {
    let mod_path_prefix = quote! { #mod_name };
    let rewrite_trigger_rules_for_inventory = generate_trigger_rules_rewrite(tenant, workflow_name);

    detected_tasks
        .iter()
        .map(|(task_id, fn_name)| {
            let constructor_name = syn::Ident::new(&format!("{}_task", fn_name), fn_name.span());
            let task_str = fn_name.to_string();
            let parts: Vec<&str> = task_str.split('_').collect();
            let pascal_case = parts
                .iter()
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        None => String::new(),
                        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    }
                })
                .collect::<String>();
            let struct_name = syn::Ident::new(&format!("{}Task", pascal_case), fn_name.span());
            let rewrite_body = rewrite_trigger_rules_for_inventory.clone();
            // The TaskEntry struct-literal body. References to
            // `cloacina_workflow::*` resolve via the leaf authoring crate
            // (always a direct dep). The outer `cloacina_workflow_plugin`
            // path is cfg-conditional below so it resolves through
            // `::cloacina::*` in library mode and directly in packaged mode.
            let task_entry_body = quote! {
                {
                    namespace: || cloacina_workflow::TaskNamespace::new(
                        #tenant,
                        env!("CARGO_PKG_NAME"),
                        #workflow_name,
                        #task_id,
                    ),
                    constructor: || {
                        let task = #mod_path_prefix::#constructor_name();
                        let rewritten_trigger_rules = {
                            let task_ref = &task;
                            #rewrite_body
                        };

                        let dep_ids = #mod_path_prefix::#struct_name::dependency_task_ids();
                        let pkg_name = env!("CARGO_PKG_NAME");
                        let dep_namespaces: Vec<cloacina_workflow::TaskNamespace> = dep_ids
                            .iter()
                            .map(|dep_id| cloacina_workflow::TaskNamespace::new(
                                #tenant,
                                pkg_name,
                                #workflow_name,
                                dep_id,
                            ))
                            .collect();

                        let task_with_deps = task.with_dependencies(dep_namespaces);

                        struct TaskWithNamespacedTriggers<T> {
                            inner: T,
                            rewritten_trigger_rules: serde_json::Value,
                        }

                        #[::cloacina_workflow::__private::async_trait::async_trait]
                        impl<T: cloacina_workflow::Task> cloacina_workflow::Task for TaskWithNamespacedTriggers<T> {
                            async fn execute(
                                &self,
                                context: cloacina_workflow::Context<serde_json::Value>,
                            ) -> Result<cloacina_workflow::Context<serde_json::Value>, cloacina_workflow::TaskError>
                            {
                                self.inner.execute(context).await
                            }
                            fn id(&self) -> &str { self.inner.id() }
                            fn dependencies(&self) -> &[cloacina_workflow::TaskNamespace] {
                                self.inner.dependencies()
                            }
                            fn retry_policy(&self) -> cloacina_workflow::retry::RetryPolicy {
                                self.inner.retry_policy()
                            }
                            fn trigger_rules(&self) -> serde_json::Value {
                                self.rewritten_trigger_rules.clone()
                            }
                            fn code_fingerprint(&self) -> Option<String> {
                                self.inner.code_fingerprint()
                            }
                            fn requires_handle(&self) -> bool {
                                self.inner.requires_handle()
                            }
                            fn timeout(&self) -> Option<std::time::Duration> {
                                self.inner.timeout()
                            }
                            fn placement(&self) -> cloacina_workflow::TaskPlacement {
                                self.inner.placement()
                            }
                        }

                        std::sync::Arc::new(TaskWithNamespacedTriggers {
                            inner: task_with_deps,
                            rewritten_trigger_rules,
                        })
                            as std::sync::Arc<dyn cloacina_workflow::Task>
                    },
                }
            };
            crate::build_mode_scope(quote! {
                #[cfg(not(feature = "packaged"))]
                ::cloacina::cloacina_workflow_plugin::inventory::submit! {
                    ::cloacina::cloacina_workflow_plugin::TaskEntry #task_entry_body
                }

                #[cfg(feature = "packaged")]
                ::cloacina_workflow_plugin::inventory::submit! {
                    ::cloacina_workflow_plugin::TaskEntry #task_entry_body
                }
            })
        })
        .collect()
}

/// Generate the code that rewrites the trigger rules: it puts the task names
/// of the trigger conditions in their namespace.
fn generate_trigger_rules_rewrite(tenant: &str, workflow_name: &str) -> TokenStream2 {
    quote! {
        {
            let trigger_rules = task_ref.trigger_rules();
            let mut rules_json: serde_json::Value = trigger_rules;
            let pkg_name = env!("CARGO_PKG_NAME");

            fn rewrite_task_names_in_value(
                value: &mut serde_json::Value,
                tenant: &str,
                package: &str,
                workflow_name: &str,
            ) {
                match value {
                    serde_json::Value::Object(map) => {
                        if let (Some(condition_type), Some(task_name)) = (
                            map.get("type").and_then(|v| v.as_str()),
                            map.get("task_name").and_then(|v| v.as_str())
                        ) {
                            if matches!(condition_type, "TaskSuccess" | "TaskFailed" | "TaskSkipped") {
                                if !task_name.contains("::") {
                                    let full_name = format!("{}::{}::{}::{}", tenant, package, workflow_name, task_name);
                                    map.insert("task_name".to_string(), serde_json::Value::String(full_name));
                                }
                            }
                        }
                        for (_, v) in map.iter_mut() {
                            rewrite_task_names_in_value(v, tenant, package, workflow_name);
                        }
                    }
                    serde_json::Value::Array(arr) => {
                        for item in arr.iter_mut() {
                            rewrite_task_names_in_value(item, tenant, package, workflow_name);
                        }
                    }
                    _ => {}
                }
            }

            rewrite_task_names_in_value(&mut rules_json, #tenant, pkg_name, #workflow_name);
            rules_json
        }
    }
}

/// Generate the plugin code of packaged mode.
///
/// The output is a fidius `CloacinaPlugin` implementation with the metadata
/// of the package and its entry points. `PackageLoader` loads it at run time.
/// The package name comes from `CARGO_PKG_NAME`.
#[allow(clippy::too_many_arguments)]
fn generate_packaged_registration(
    mod_name: &syn::Ident,
    workflow_name: &str,
    description: &str,
    author: &str,
    fingerprint: &str,
    graph_data_json: &str,
    detected_tasks: &HashMap<String, syn::Ident>,
    task_dependencies: &HashMap<String, Vec<String>>,
    triggers: &[String],
) -> TokenStream2 {
    let package_description = if description.is_empty() {
        format!("Workflow: {}", workflow_name)
    } else {
        description.to_string()
    };
    let package_author = if author.is_empty() {
        "Unknown".to_string()
    } else {
        author.to_string()
    };

    // COLLIERY-I-0101 / T-A: Workflow's trigger subscriptions (string names) flow
    // through to PackageTasksMetadata.triggers; the reconciler binds each
    // named trigger to this workflow at load time.
    let triggers_lits: Vec<String> = triggers.to_vec();

    // Generate task execution match arms
    let mut task_execution_cases = Vec::new();

    for (task_id, fn_name) in detected_tasks.iter() {
        task_execution_cases.push(quote! {
            #task_id => {
                match #fn_name(&mut context).await {
                    Ok(()) => Ok(()),
                    Err(e) => Err(format!("Task '{}' failed: {:?}", #task_id, e))
                }
            }
        });
    }

    // Build task metadata entries for get_task_metadata() response
    let metadata_entries: Vec<_> = detected_tasks
        .iter()
        .enumerate()
        .map(|(i, (task_id, _))| {
            let deps = task_dependencies.get(task_id).cloned().unwrap_or_default();
            let namespaced_id = format!("{{tenant}}::{{pkg}}::{}::{}", workflow_name, task_id);
            let source_location = format!("src/{}.rs", mod_name);
            let dep_strs: Vec<_> = deps.iter().map(|d| quote! { #d.to_string() }).collect();
            let idx = i as u32;

            quote! {
                cloacina_workflow_plugin::TaskMetadataEntry {
                    index: #idx,
                    id: #task_id.to_string(),
                    namespaced_id_template: #namespaced_id.to_string(),
                    dependencies: vec![#(#dep_strs),*],
                    description: format!("Task: {}", #task_id),
                    source_location: #source_location.to_string(),
                    // CLOACINA-T-0897: ask the registered Task impl whether it
                    // takes a handle. Read from inventory rather than tracked
                    // here because the handle parameter is detected by
                    // `#[task]`, one level down — this macro only sees ids.
                    // The host gates its whole handle path on this bit.
                    requires_handle: cloacina_workflow_plugin::inventory::iter::<
                        cloacina_workflow_plugin::TaskEntry,
                    >
                        .into_iter()
                        .map(|entry| (entry.constructor)())
                        .find(|t| cloacina_workflow::Task::id(&**t) == #task_id)
                        .map(|t| cloacina_workflow::Task::requires_handle(&*t))
                        .unwrap_or(false),
                }
            }
        })
        .collect();

    quote! {
        use cloacina_workflow_plugin::__fidius_CloacinaPlugin;
        use cloacina_workflow_plugin::CloacinaPlugin as _;

        /// Workflow plugin implementation for fidius.
        pub struct _WorkflowPlugin;

        #[cloacina_workflow_plugin::plugin_impl(CloacinaPlugin, crate = "cloacina_workflow_plugin")]
        impl cloacina_workflow_plugin::CloacinaPlugin for _WorkflowPlugin {
            fn get_task_metadata(&self) -> Result<cloacina_workflow_plugin::PackageTasksMetadata, cloacina_workflow_plugin::PluginError> {
                Ok(cloacina_workflow_plugin::PackageTasksMetadata {
                    workflow_name: #workflow_name.to_string(),
                    package_name: env!("CARGO_PKG_NAME").to_string(),
                    package_description: Some(#package_description.to_string()),
                    package_author: Some(#package_author.to_string()),
                    workflow_fingerprint: Some(#fingerprint.to_string()),
                    graph_data_json: Some(#graph_data_json.to_string()),
                    tasks: vec![
                        #(#metadata_entries),*
                    ],
                    triggers: vec![#(#triggers_lits.to_string()),*],
                    reactor_subscriptions: Vec::new(),
                })
            }

            fn execute_task(&self, request: cloacina_workflow_plugin::TaskExecutionRequest) -> Result<cloacina_workflow_plugin::TaskExecutionResult, cloacina_workflow_plugin::PluginError> {
                static CDYLIB_RUNTIME: std::sync::OnceLock<cloacina_workflow::__private::tokio::runtime::Runtime> = std::sync::OnceLock::new();

                let rt = CDYLIB_RUNTIME.get_or_init(|| {
                    cloacina_workflow::__private::tokio::runtime::Builder::new_multi_thread()
                        .enable_all()
                        .worker_threads(2)
                        .thread_name("cdylib-worker")
                        .build()
                        .expect("Failed to create cdylib tokio runtime")
                });

                let mut context = cloacina_workflow::Context::from_json(request.context_json)
                    .map_err(|e| cloacina_workflow_plugin::PluginError {
                        code: "CONTEXT_ERROR".to_string(),
                        message: format!("Failed to create context: {}", e),
                        details: None,
                    })?;

                let task_result = rt.block_on(async {
                    match request.task_name.as_str() {
                        #(#task_execution_cases)*
                        _ => Err(format!("Unknown task: {}", request.task_name))
                    }
                });

                match task_result {
                    Ok(()) => {
                        let ctx_json = context.to_json().map_err(|e| cloacina_workflow_plugin::PluginError {
                            code: "SERIALIZATION_ERROR".to_string(),
                            message: format!("Failed to serialize context: {}", e),
                            details: None,
                        })?;
                        Ok(cloacina_workflow_plugin::TaskExecutionResult {
                            success: true,
                            context_json: Some(ctx_json),
                            error: None,
                            removed_keys: context.removed_keys().map(String::from).collect(),
                        })
                    }
                    Err(e) => Ok(cloacina_workflow_plugin::TaskExecutionResult {
                        success: false,
                        context_json: None,
                        error: Some(e),
                        removed_keys: Vec::new(),
                    }),
                }
            }

            fn get_graph_metadata(&self) -> Result<cloacina_workflow_plugin::GraphPackageMetadata, cloacina_workflow_plugin::PluginError> {
                Err(cloacina_workflow_plugin::PluginError {
                    code: "NOT_SUPPORTED".to_string(),
                    message: "This is a workflow package, not a computation graph package".to_string(),
                    details: None,
                })
            }

            fn execute_graph(&self, _request: cloacina_workflow_plugin::GraphExecutionRequest) -> Result<cloacina_workflow_plugin::GraphExecutionResult, cloacina_workflow_plugin::PluginError> {
                Err(cloacina_workflow_plugin::PluginError {
                    code: "NOT_SUPPORTED".to_string(),
                    message: "This is a workflow package, not a computation graph package".to_string(),
                    details: None,
                })
            }

            // T-A / COLLIERY-I-0101: per-macro `_ffi` blocks predate the unified
            // `cloacina::package!()` shell. They report "no reactors" /
            // "no triggers" — packages built against the new shell expose
            // reactor + trigger metadata directly via the shell instead.
            // Method order in the impl block must match trait declaration
            // order (fidius's vtable is positional).
            fn get_reactor_metadata(&self) -> Result<Vec<cloacina_workflow_plugin::ReactorPackageMetadata>, cloacina_workflow_plugin::PluginError> {
                Ok(Vec::new())
            }

            fn get_trigger_metadata(&self) -> Result<Vec<cloacina_workflow_plugin::TriggerPackageMetadata>, cloacina_workflow_plugin::PluginError> {
                Ok(Vec::new())
            }
        }

        cloacina_workflow_plugin::fidius_plugin_registry!();
    }
}

/// The fingerprint of a `#[workflow]` module: its name and its items.
///
/// CLOACINA-T-1260: the hash is SHA-256, not `DefaultHasher`. The algorithm
/// of `DefaultHasher` can change between Rust releases.
///
/// The input has the
/// encoding of the task fingerprint (CLOACINA-T-1211). It is the line
/// `cloacina-workflow-fingerprint-v1`, then each part as
/// `<tag> <byte length>\n<bytes>\n`. The parts are the workflow name (`name`),
/// then each module item in order (`item`). Each part is the token text that
/// `quote` gives. The result is the first 8 bytes of the digest, as 16
/// hexadecimal characters.
pub fn calculate_workflow_fingerprint(workflow_name: &str, items: &[syn::Item]) -> String {
    use sha2::{Digest, Sha256};

    fn part(hasher: &mut Sha256, tag: &str, text: &str) {
        hasher.update(format!("{tag} {}\n", text.len()).as_bytes());
        hasher.update(text.as_bytes());
        hasher.update(b"\n");
    }

    let mut hasher = Sha256::new();
    hasher.update(b"cloacina-workflow-fingerprint-v1\n");
    part(&mut hasher, "name", workflow_name);
    for item in items {
        part(&mut hasher, "item", &quote!(#item).to_string());
    }
    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod fingerprint_tests {
    use super::calculate_workflow_fingerprint;

    // CLOACINA-T-1260: the fingerprint is the first 8 bytes of SHA-256 of a
    // defined input. The pinned value is `shasum -a 256` of this input:
    //   "cloacina-workflow-fingerprint-v1\nname 6\npinned\n\
    //    item 18\nconst A : u8 = 1 ;\n"
    #[test]
    fn the_fingerprint_of_a_fixed_workflow_module_is_pinned() {
        let item: syn::Item = syn::parse_str("const A: u8 = 1;").expect("item parses");
        assert_eq!(
            calculate_workflow_fingerprint("pinned", &[item]),
            "7542635d4857ed1e"
        );
    }

    #[test]
    fn the_fingerprint_changes_with_the_name_and_the_items() {
        let a: syn::Item = syn::parse_str("const A: u8 = 1;").expect("item parses");
        let b: syn::Item = syn::parse_str("const A: u8 = 2;").expect("item parses");
        let base = calculate_workflow_fingerprint("w", std::slice::from_ref(&a));
        assert_ne!(
            base,
            calculate_workflow_fingerprint("v", std::slice::from_ref(&a))
        );
        assert_ne!(base, calculate_workflow_fingerprint("w", &[b]));
    }
}

#[cfg(test)]
mod duplicate_id_tests {
    use super::{UnifiedWorkflowAttributes, generate_workflow_attr};
    use syn::ItemMod;

    fn expand(attrs: &str, module: &str) -> String {
        let attrs: UnifiedWorkflowAttributes = syn::parse_str(attrs).expect("attributes parse");
        let module: ItemMod = syn::parse_str(module).expect("module parses");
        generate_workflow_attr(attrs, module).to_string()
    }

    // CLOACINA-T-1208: a duplicate task ID in one workflow is a compile error.
    #[test]
    fn a_duplicate_task_id_in_one_workflow_is_a_compile_error() {
        let code = expand(
            r#"name = "orders""#,
            r#"mod orders {
                #[task(id = "fetch")]
                async fn fetch_a(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
                #[task(id = "fetch")]
                async fn fetch_b(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
            }"#,
        );
        assert!(code.contains("compile_error"), "generated code: {code}");
        assert!(
            code.contains("Duplicate task ID 'fetch'"),
            "generated code: {code}"
        );
        assert!(code.contains("fetch_a") && code.contains("fetch_b"));
    }

    #[test]
    fn a_bare_task_and_an_explicit_id_of_the_same_name_collide() {
        let code = expand(
            r#"name = "orders""#,
            r#"mod orders {
                #[task]
                async fn fetch(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
                #[task(id = "fetch")]
                async fn other(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
            }"#,
        );
        assert!(
            code.contains("Duplicate task ID 'fetch'"),
            "generated code: {code}"
        );
    }

    #[test]
    fn two_workflows_may_each_have_a_task_fetch() {
        for (name, module) in [
            (
                r#"name = "orders""#,
                r#"mod orders {
                    #[task(id = "fetch")]
                    async fn fetch(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
                }"#,
            ),
            (
                r#"name = "invoices""#,
                r#"mod invoices {
                    #[task(id = "fetch")]
                    async fn fetch(context: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
                }"#,
            ),
        ] {
            let code = expand(name, module);
            assert!(!code.contains("compile_error"), "generated code: {code}");
        }
    }
}

#[cfg(test)]
mod priority_tests {
    use super::UnifiedWorkflowAttributes;

    // CLOACINA-T-1045: `#[workflow(priority = N)]`, 0 (the highest) to 10.
    #[test]
    fn a_workflow_priority_is_parsed_and_one_outside_the_scale_is_refused() {
        let attrs: UnifiedWorkflowAttributes =
            syn::parse_str(r#"name = "orders", priority = 2"#).expect("attributes parse");
        assert_eq!(attrs.priority, Some(2));
        let attrs: UnifiedWorkflowAttributes =
            syn::parse_str(r#"name = "orders""#).expect("attributes parse");
        assert_eq!(attrs.priority, None, "no priority: the default applies");

        for (text, needle) in [
            (r#"name = "orders", priority = 11"#, "priority:"),
            (
                r#"name = "orders", priority = "high""#,
                "priority must be an integer",
            ),
        ] {
            let err = syn::parse_str::<UnifiedWorkflowAttributes>(text)
                .err()
                .unwrap_or_else(|| panic!("`{text}` should be refused"));
            assert!(err.to_string().contains(needle), "`{text}`: {err}");
        }
    }

    // CLOACINA-T-1224: `reactor("name", when = "...")` in `triggers`.
    #[test]
    fn reactor_entries_of_triggers_are_parsed_and_bad_ones_refused() {
        let attrs: UnifiedWorkflowAttributes = syn::parse_str(
            r#"name = "alerts", triggers = ["nightly", reactor("pricing", when = "payload.price > 100"), reactor("orders")]"#,
        )
        .expect("attributes parse");
        assert_eq!(attrs.triggers, vec!["nightly"]);
        let subs: Vec<(String, Option<String>)> = attrs
            .reactor_subscriptions
            .iter()
            .map(|s| (s.reactor.clone(), s.when.clone()))
            .collect();
        assert_eq!(
            subs,
            vec![
                (
                    "pricing".to_string(),
                    Some("payload.price > 100".to_string())
                ),
                ("orders".to_string(), None),
            ]
        );

        for (text, needle) in [
            (
                r#"name = "a", triggers = [reactor("p"), reactor("p")]"#,
                "more than once",
            ),
            (r#"name = "a", triggers = [reactor("")]"#, "cannot be empty"),
            (
                r#"name = "a", triggers = [reactor("p", when = "")]"#,
                "`when` cannot be empty",
            ),
            (
                r#"name = "a", triggers = [reactor("p", filter = "x")]"#,
                "unknown reactor(..) argument",
            ),
            (r#"name = "a", triggers = [graph("p")]"#, "unknown entry"),
        ] {
            let err = syn::parse_str::<UnifiedWorkflowAttributes>(text)
                .err()
                .unwrap_or_else(|| panic!("`{text}` should be refused"));
            assert!(err.to_string().contains(needle), "`{text}`: {err}");
        }
    }
}
