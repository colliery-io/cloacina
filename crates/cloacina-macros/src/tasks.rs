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

//! Code generation for the `#[task]` attribute. It parses and checks the
//! arguments of the attribute. Then it writes the task struct, its `Task`
//! impl, the retry policy, the trigger rules and the code fingerprint.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::quote;
use syn::{
    Expr, FnArg, GenericArgument, Ident, ItemFn, LitStr, Pat, PathArguments, Result as SynResult,
    ReturnType, Token, Type,
    parse::{Parse, ParseStream},
};

use crate::registry::{TaskInfo, with_registry};

/// The values of `retry_backoff` (CLOACINA-T-1221).
const RETRY_BACKOFFS: [&str; 3] = ["fixed", "linear", "exponential"];
/// The values of `retry_condition` (CLOACINA-T-1221).
const RETRY_CONDITIONS: [&str; 3] = ["never", "all", "transient"];

/// The attributes of `#[task]`.
///
/// # Fields
///
/// * `id` - The task ID. If the task does not give one, the ID is the function name.
/// * `dependencies` - The IDs of the tasks that this task depends on.
///
/// A retry attribute that the task does not set takes its value from
/// `RetryPolicy::default()` (CLOACINA-T-1234).
///
/// * `retry_attempts` - The maximum number of attempts (default: 3).
/// * `retry_backoff` - The backoff: "fixed", "linear" or "exponential" (default: "exponential").
/// * `retry_delay_ms` - The first delay between retries, in milliseconds (default: 1000).
/// * `retry_max_delay_ms` - The maximum delay between retries, in milliseconds (default: 60000).
/// * `retry_condition` - The errors that cause a retry: "never", "all" or "transient".
/// * `retry_patterns` - The task retries when the error message holds one of these strings, for example `["rate limit", "5xx"]`.
/// * `retry_jitter` - If `true`, each retry delay gets random jitter (default: true).
/// * `timeout_seconds` - The time limit of the task, in seconds. With none, the limit of the executor applies.
/// * `pool` - The agent pool of the task on a fleet (default: the pool `default`).
/// * `cpu` - The CPU request, a Kubernetes quantity such as "500m" or "4" (default: none).
/// * `memory` - The memory request, a Kubernetes quantity such as "512Mi" or "32Gi" (default: none).
/// * `inline` - If `true`, the task runs in the agent process (default: false).
/// * `priority` - The priority of the task, from 0 (the highest) to 10 (default: the priority of the workflow).
/// * `trigger_rules` - The rules that decide if the task runs.
/// * `on_success` - The callback after the task succeeds: `async fn(&str, &Context<Value>)`.
/// * `on_failure` - The callback after the task fails: `async fn(&str, &TaskError, &Context<Value>)`.
/// * `invokes` - The trigger-less computation graph that the task runs.
/// * `post_invocation` - The callback after the invoked graph completes.
#[derive(Default)]
pub struct TaskAttributes {
    pub id: String,
    pub dependencies: Vec<String>, // Will need to convert to TaskNamespace during code generation
    pub retry_attempts: Option<i32>,
    pub retry_backoff: Option<String>,
    pub retry_delay_ms: Option<i32>,
    pub retry_max_delay_ms: Option<i32>,
    pub retry_condition: Option<String>,
    /// The error patterns (CLOACINA-T-1221). The task retries when the error
    /// message holds one of them. A task does not set it with `retry_condition`.
    pub retry_patterns: Option<Vec<String>>,
    pub retry_jitter: Option<bool>,
    /// The time limit of the task, in seconds (CLOACINA-T-1014). With `None`,
    /// the limit of the executor applies.
    pub timeout_seconds: Option<u64>,
    /// The placement of the task on a fleet (CLOACINA-T-1027): `pool`, `cpu`,
    /// `memory`, `inline` and `priority`. The parser checks each value.
    pub placement: cloacina_api_types::TaskPlacement,
    pub trigger_rules: Option<Expr>,
    pub on_success: Option<Expr>,
    pub on_failure: Option<Expr>,
    /// The optional `invokes = computation_graph("name")` clause. A task sets
    /// it to run a trigger-less computation graph. The macro then generates a
    /// body that finds the graph by `name` at run time. It looks in
    /// `inventory::iter::<TriggerlessGraphEntry>`. Then the body writes the
    /// terminal outputs into the context of the task.
    ///
    /// The macro does not check
    /// a `<H as TriggerlessGraph>` trait bound (CLOACINA-T-0540 M3). The load checks the
    /// contract at run time instead (T-B).
    pub invokes_computation_graph: Option<String>,
    /// The optional `post_invocation = fn_name` callback. It is valid only
    /// with `invokes`. The named async function runs after the graph and after
    /// the body writes the terminal outputs into the context. It runs before
    /// `on_success`. The signature: `async fn(&mut Context<Value>) -> Result<(),
    /// E>`. The callback can read the merged context (the graph outputs and
    /// the earlier keys) before the task completes.
    pub post_invocation: Option<Expr>,
}

impl Parse for TaskAttributes {
    fn parse(input: ParseStream) -> SynResult<Self> {
        let mut id = None;
        let mut dependencies = Vec::new();
        let mut retry_attempts = None;
        let mut retry_backoff = None;
        let mut retry_delay_ms = None;
        let mut retry_max_delay_ms = None;
        let mut retry_condition = None;
        let mut retry_patterns: Option<Vec<String>> = None;
        let mut retry_jitter = None;
        let mut timeout_seconds = None;
        let mut placement = cloacina_api_types::TaskPlacement::default();
        let mut trigger_rules = None;
        let mut on_success = None;
        let mut on_failure = None;
        let mut invokes_computation_graph: Option<String> = None;
        let mut post_invocation: Option<Expr> = None;

        while !input.is_empty() {
            let name: Ident = input.parse()?;
            input.parse::<Token![=]>()?;

            match name.to_string().as_str() {
                "id" => {
                    let lit: LitStr = input.parse()?;
                    id = Some(lit.value());
                }
                "dependencies" => {
                    // Parse array of strings: ["dep1", "dep2"]
                    let content;
                    syn::bracketed!(content in input);

                    while !content.is_empty() {
                        let lit: LitStr = content.parse()?;
                        dependencies.push(lit.value());

                        if !content.is_empty() {
                            content.parse::<Token![,]>()?;
                        }
                    }
                }
                "retry_attempts" => {
                    let lit: syn::LitInt = input.parse()?;
                    retry_attempts = Some(lit.base10_parse()?);
                }
                // CLOACINA-T-1221: an unknown backoff is a compile error.
                "retry_backoff" => {
                    let lit: LitStr = input.parse()?;
                    let value = lit.value();
                    if !RETRY_BACKOFFS.contains(&value.as_str()) {
                        return Err(syn::Error::new(
                            lit.span(),
                            format!(
                                "unknown retry_backoff \"{value}\": use \"fixed\", \"linear\" \
                                 or \"exponential\""
                            ),
                        ));
                    }
                    retry_backoff = Some(value);
                }
                "retry_delay_ms" => {
                    let lit: syn::LitInt = input.parse()?;
                    retry_delay_ms = Some(lit.base10_parse()?);
                }
                "retry_max_delay_ms" => {
                    let lit: syn::LitInt = input.parse()?;
                    retry_max_delay_ms = Some(lit.base10_parse()?);
                }
                // CLOACINA-T-1221: `retry_condition` takes a keyword only;
                // error patterns go in `retry_patterns`. The two do not go
                // together.
                "retry_condition" => {
                    let lit: LitStr = input.parse()?;
                    let value = lit.value();
                    if !RETRY_CONDITIONS.contains(&value.as_str()) {
                        return Err(syn::Error::new(
                            lit.span(),
                            format!(
                                "unknown retry_condition \"{value}\": use \"never\", \"all\" or \
                                 \"transient\"; for error patterns use \
                                 retry_patterns = [\"pattern\", ...]"
                            ),
                        ));
                    }
                    if retry_patterns.is_some() {
                        return Err(syn::Error::new(
                            name.span(),
                            "retry_condition and retry_patterns do not go together: \
                             retry_patterns already gives the condition",
                        ));
                    }
                    retry_condition = Some(value);
                }
                "retry_patterns" => {
                    let message = "retry_patterns must be a list of one or more strings, \
                                   e.g. retry_patterns = [\"rate limit\", \"5xx\"]";
                    if retry_condition.is_some() {
                        return Err(syn::Error::new(
                            name.span(),
                            "retry_patterns and retry_condition do not go together: \
                             retry_condition already gives the condition",
                        ));
                    }
                    if !input.peek(syn::token::Bracket) {
                        return Err(syn::Error::new(input.span(), message));
                    }
                    let content;
                    syn::bracketed!(content in input);
                    let list = syn::punctuated::Punctuated::<LitStr, Token![,]>::parse_terminated(
                        &content,
                    )
                    .map_err(|e| syn::Error::new(e.span(), message))?;
                    if list.is_empty() {
                        return Err(syn::Error::new(name.span(), message));
                    }
                    retry_patterns = Some(list.iter().map(LitStr::value).collect());
                }
                "retry_jitter" => {
                    let lit: syn::LitBool = input.parse()?;
                    retry_jitter = Some(lit.value);
                }
                "timeout_seconds" => {
                    let lit: syn::LitInt = input.parse()?;
                    let seconds: u64 = lit.base10_parse()?;
                    if seconds == 0 {
                        return Err(syn::Error::new(
                            lit.span(),
                            "timeout_seconds must be greater than 0",
                        ));
                    }
                    timeout_seconds = Some(seconds);
                }
                // CLOACINA-T-1027: the pool and the requests are checked here,
                // so a bad value is a compile error at the attribute.
                "pool" => {
                    let lit: LitStr = input.parse()?;
                    cloacina_api_types::validate_pool_name(&lit.value())
                        .map_err(|e| syn::Error::new(lit.span(), format!("pool: {e}")))?;
                    placement.pool = Some(lit.value());
                }
                "cpu" => {
                    let lit: LitStr = input.parse().map_err(|e| {
                        syn::Error::new(
                            e.span(),
                            "cpu must be a string with a Kubernetes quantity, e.g. cpu = \"500m\" \
                             or cpu = \"4\"",
                        )
                    })?;
                    cloacina_api_types::parse_cpu_millis(&lit.value())
                        .map_err(|e| syn::Error::new(lit.span(), format!("cpu: {e}")))?;
                    placement.cpu = Some(lit.value());
                }
                "memory" => {
                    let lit: LitStr = input.parse().map_err(|e| {
                        syn::Error::new(
                            e.span(),
                            "memory must be a string with a Kubernetes quantity, e.g. \
                             memory = \"512Mi\" or memory = \"32Gi\"",
                        )
                    })?;
                    cloacina_api_types::parse_memory_bytes(&lit.value())
                        .map_err(|e| syn::Error::new(lit.span(), format!("memory: {e}")))?;
                    placement.memory = Some(lit.value());
                }
                "inline" => {
                    let lit: syn::LitBool = input.parse()?;
                    placement.inline = lit.value;
                }
                // CLOACINA-T-1045: 0 (the highest) to 10; a value outside
                // the scale is a compile error at the attribute.
                "priority" => {
                    let lit: syn::LitInt = input.parse().map_err(|e| {
                        syn::Error::new(
                            e.span(),
                            "priority must be an integer from 0 (the highest) to 10, \
                             e.g. priority = 2",
                        )
                    })?;
                    let value: i64 = lit.base10_parse()?;
                    let value = cloacina_api_types::validate_priority(value)
                        .map_err(|e| syn::Error::new(lit.span(), format!("priority: {e}")))?;
                    placement.priority = Some(value);
                }
                "trigger_rules" => {
                    let expr: Expr = input.parse()?;
                    trigger_rules = Some(expr);
                }
                "on_success" => {
                    let expr: Expr = input.parse()?;
                    on_success = Some(expr);
                }
                "on_failure" => {
                    let expr: Expr = input.parse()?;
                    on_failure = Some(expr);
                }
                "invokes" => {
                    if invokes_computation_graph.is_some() {
                        return Err(syn::Error::new(name.span(), "duplicate 'invokes' field"));
                    }
                    let kind: Ident = input.parse()?;
                    if kind != "computation_graph" {
                        return Err(syn::Error::new(
                            kind.span(),
                            format!(
                                "unknown invokes kind '{}', expected 'computation_graph' \
                                 (e.g. invokes = computation_graph(\"my_graph\"))",
                                kind
                            ),
                        ));
                    }
                    let paren;
                    syn::parenthesized!(paren in input);
                    let lit: LitStr = paren.parse().map_err(|_| {
                        syn::Error::new(
                            paren.span(),
                            "computation_graph(...) expects a string-literal name \
                             (e.g. computation_graph(\"my_graph\")). The type-path form \
                             was removed in CLOACI-I-0102 — graphs are referenced by \
                             name with runtime contract validation.",
                        )
                    })?;
                    if !paren.is_empty() {
                        return Err(syn::Error::new(
                            paren.span(),
                            "computation_graph(...) takes exactly one string-literal argument",
                        ));
                    }
                    invokes_computation_graph = Some(lit.value());
                }
                "post_invocation" => {
                    if post_invocation.is_some() {
                        return Err(syn::Error::new(
                            name.span(),
                            "duplicate 'post_invocation' field",
                        ));
                    }
                    let expr: Expr = input.parse()?;
                    post_invocation = Some(expr);
                }
                _ => {
                    return Err(syn::Error::new(
                        name.span(),
                        format!("Unknown attribute: {}", name),
                    ));
                }
            }

            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }

        // `id` is optional (CLOACINA-T-0732): when omitted it defaults to the
        // function name. The default is resolved at expansion time where the fn
        // ident is available (an empty string here is the "not provided" sentinel).
        let id = id.unwrap_or_default();

        Ok(TaskAttributes {
            id,
            dependencies,
            retry_attempts,
            retry_backoff,
            retry_delay_ms,
            retry_max_delay_ms,
            retry_condition,
            retry_patterns,
            retry_jitter,
            timeout_seconds,
            placement,
            trigger_rules,
            on_success,
            on_failure,
            invokes_computation_graph,
            post_invocation,
        })
    }
}

/// Calculate the code fingerprint of a task function.
///
/// The fingerprint is a hash of the signature and the body of the function.
/// It shows when the code of a task changes.
///
/// CLOACINA-T-1211: the hash is SHA-256, not `DefaultHasher`. The algorithm of
/// `DefaultHasher` can change between Rust releases. The input is text with
/// a fixed form: the line `cloacina-task-fingerprint-v1`, then each part as
/// `<tag> <byte length>\n<bytes>\n`. The parts come in this order: each
/// typed parameter (`param`), the return type (`return`), the body (`body`),
/// and the async mark (`async`, `true` or `false`). Each part is the token
/// text that `quote` gives.
///
/// # Arguments
///
/// * `func` - The function to fingerprint.
///
/// # Returns
///
/// The first 8 bytes of the SHA-256 digest, as 16 hexadecimal characters.
pub fn calculate_function_fingerprint(func: &ItemFn) -> String {
    use sha2::{Digest, Sha256};

    fn part(hasher: &mut Sha256, tag: &str, text: &str) {
        hasher.update(format!("{tag} {}\n", text.len()).as_bytes());
        hasher.update(text.as_bytes());
        hasher.update(b"\n");
    }

    let mut hasher = Sha256::new();
    hasher.update(b"cloacina-task-fingerprint-v1\n");

    // Signature, without the function name
    for input in &func.sig.inputs {
        if let syn::FnArg::Typed(pat_type) = input {
            part(&mut hasher, "param", &quote!(#pat_type).to_string());
        }
    }

    let output = &func.sig.output;
    part(&mut hasher, "return", &quote!(#output).to_string());

    let block = &func.block;
    part(&mut hasher, "body", &quote!(#block).to_string());

    let is_async = if func.sig.asyncness.is_some() {
        "true"
    } else {
        "false"
    };
    part(&mut hasher, "async", is_async);

    let digest = hasher.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Generate the code that makes the retry policy of a task.
///
/// # Arguments
///
/// * `attrs` - The task attributes, with the retry attributes.
///
/// # Returns
///
/// A `TokenStream2` with the code that makes the retry policy.
pub fn generate_retry_policy_code(attrs: &TaskAttributes) -> TokenStream2 {
    // CLOACINA-T-1234: the generated policy starts from
    // `RetryPolicy::default()` and sets only the attributes the task gives,
    // so the macro and the library have one set of defaults.
    let mut sets = Vec::new();
    if let Some(max_attempts) = attrs.retry_attempts {
        sets.push(quote! { policy.max_attempts = #max_attempts; });
    }
    if let Some(initial_delay_ms) = attrs.retry_delay_ms {
        sets.push(quote! {
            policy.initial_delay = std::time::Duration::from_millis(#initial_delay_ms as u64);
        });
    }
    if let Some(max_delay_ms) = attrs.retry_max_delay_ms {
        sets.push(quote! {
            policy.max_delay = std::time::Duration::from_millis(#max_delay_ms as u64);
        });
    }
    if let Some(with_jitter) = attrs.retry_jitter {
        sets.push(quote! { policy.jitter = #with_jitter; });
    }

    // Generate backoff strategy
    // Use absolute path ::cloacina_workflow to work with both direct dependencies
    // and indirect dependencies through cloacina's re-export
    let backoff_strategy = match attrs.retry_backoff.as_deref() {
        None => None,
        Some("fixed") => Some(quote! {
            ::cloacina_workflow::BackoffStrategy::Fixed
        }),
        Some("linear") => Some(quote! {
            ::cloacina_workflow::BackoffStrategy::Linear { multiplier: 1.0 }
        }),
        // "exponential": the parser refuses each other value (CLOACINA-T-1221)
        Some(_) => Some(quote! {
            ::cloacina_workflow::BackoffStrategy::Exponential { base: 2.0, multiplier: 1.0 }
        }),
    };
    if let Some(strategy) = backoff_strategy {
        sets.push(quote! { policy.backoff_strategy = #strategy; });
    }

    // Generate retry condition. The parser lets through only the three
    // keywords of `retry_condition`, and not both attributes (CLOACINA-T-1221).
    let retry_condition = match (attrs.retry_condition.as_deref(), &attrs.retry_patterns) {
        (Some("never"), _) => Some(quote! {
            vec![::cloacina_workflow::RetryCondition::Never]
        }),
        (Some("all"), _) => Some(quote! {
            vec![::cloacina_workflow::RetryCondition::AllErrors]
        }),
        (Some(_), _) => Some(quote! {
            vec![::cloacina_workflow::RetryCondition::TransientOnly]
        }),
        (None, Some(patterns)) => Some(quote! {
            vec![::cloacina_workflow::RetryCondition::ErrorPattern {
                patterns: vec![#(#patterns.to_string()),*]
            }]
        }),
        (None, None) => None,
    };
    if let Some(conditions) = retry_condition {
        sets.push(quote! { policy.retry_conditions = #conditions; });
    }

    quote! {
        {
            #[allow(unused_mut)]
            let mut policy = <::cloacina_workflow::RetryPolicy as ::core::default::Default>::default();
            #(#sets)*
            policy
        }
    }
}

/// Generate the code that gives the trigger rules of a task as JSON.
///
/// # Arguments
///
/// * `attrs` - The task attributes, with the trigger rules.
///
/// # Returns
///
/// A `TokenStream2` with the code for the trigger rules. With no rule, the
/// code gives `Always`.
pub fn generate_trigger_rules_code(attrs: &TaskAttributes) -> TokenStream2 {
    match &attrs.trigger_rules {
        Some(expr) => match parse_trigger_rules_expr(expr) {
            Ok(json_value) => {
                let json_string = json_value.to_string();
                quote! {
                    serde_json::from_str(#json_string).unwrap()
                }
            }
            Err(error) => {
                let error_msg = format!("Invalid trigger rule: {}", error);
                quote! {
                    compile_error!(#error_msg)
                }
            }
        },
        None => {
            // Default to Always
            quote! {
                serde_json::json!({"type": "Always"})
            }
        }
    }
}

/// Parse a trigger rule expression into JSON at compile time.
///
/// # Arguments
///
/// * `expr` - The trigger rule expression.
///
/// # Returns
///
/// The JSON value of the rule, or an error message.
///
/// # Supported rules
///
/// * Simple rules: `always`
/// * Composite rules: `all()`, `any()`, `none()`
/// * Task status rules: `task_success()`, `task_failed()`, `task_skipped()`
/// * Context rules: `context_value()`
pub fn parse_trigger_rules_expr(expr: &Expr) -> Result<serde_json::Value, String> {
    match expr {
        // Handle simple identifiers like 'always'
        Expr::Path(path) => {
            if let Some(ident) = path.path.get_ident() {
                match ident.to_string().as_str() {
                    "always" => Ok(serde_json::json!({"type": "Always"})),
                    _ => Err(format!("Unknown trigger rule: {}", ident)),
                }
            } else {
                Err("Invalid trigger rule path".to_string())
            }
        }
        // Handle function calls like all(), any(), none(), task_success(), etc.
        Expr::Call(call) => {
            if let Expr::Path(path) = &*call.func {
                if let Some(ident) = path.path.get_ident() {
                    match ident.to_string().as_str() {
                        "all" => {
                            let conditions = parse_condition_list(&call.args)?;
                            Ok(serde_json::json!({"type": "All", "conditions": conditions}))
                        }
                        "any" => {
                            let conditions = parse_condition_list(&call.args)?;
                            Ok(serde_json::json!({"type": "Any", "conditions": conditions}))
                        }
                        "none" => {
                            let conditions = parse_condition_list(&call.args)?;
                            Ok(serde_json::json!({"type": "None", "conditions": conditions}))
                        }
                        "task_success" => {
                            if call.args.len() != 1 {
                                return Err(
                                    "task_success requires exactly one argument".to_string()
                                );
                            }
                            let task_name = extract_string_literal(&call.args[0])?;
                            let condition =
                                serde_json::json!({"type": "TaskSuccess", "task_name": task_name});
                            Ok(serde_json::json!({"type": "All", "conditions": [condition]}))
                        }
                        "task_failed" => {
                            if call.args.len() != 1 {
                                return Err("task_failed requires exactly one argument".to_string());
                            }
                            let task_name = extract_string_literal(&call.args[0])?;
                            let condition =
                                serde_json::json!({"type": "TaskFailed", "task_name": task_name});
                            Ok(serde_json::json!({"type": "All", "conditions": [condition]}))
                        }
                        "task_skipped" => {
                            if call.args.len() != 1 {
                                return Err(
                                    "task_skipped requires exactly one argument".to_string()
                                );
                            }
                            let task_name = extract_string_literal(&call.args[0])?;
                            let condition =
                                serde_json::json!({"type": "TaskSkipped", "task_name": task_name});
                            Ok(serde_json::json!({"type": "All", "conditions": [condition]}))
                        }
                        "context_value" => {
                            if call.args.len() != 3 {
                                return Err("context_value requires exactly three arguments: key, operator, value".to_string());
                            }
                            let key = extract_string_literal(&call.args[0])?;
                            let operator = parse_value_operator(&call.args[1])?;
                            let value = parse_json_value(&call.args[2])?;
                            let condition = serde_json::json!({
                                "type": "ContextValue",
                                "key": key,
                                "operator": operator,
                                "value": value
                            });
                            Ok(serde_json::json!({"type": "All", "conditions": [condition]}))
                        }
                        _ => Err(format!("Unknown trigger rule function: {}", ident)),
                    }
                } else {
                    Err("Invalid trigger rule function".to_string())
                }
            } else {
                Err("Invalid trigger rule call".to_string())
            }
        }
        _ => Err("Unsupported trigger rule expression".to_string()),
    }
}

/// Parse the arguments of a rule call into a list of trigger conditions.
fn parse_condition_list(
    args: &syn::punctuated::Punctuated<Expr, syn::Token![,]>,
) -> Result<Vec<serde_json::Value>, String> {
    let mut conditions = Vec::new();
    for arg in args {
        conditions.push(parse_trigger_condition_expr(arg)?);
    }
    Ok(conditions)
}

/// Parse one trigger condition that is not in a rule.
fn parse_trigger_condition_expr(expr: &Expr) -> Result<serde_json::Value, String> {
    match expr {
        Expr::Call(call) => {
            if let Expr::Path(path) = &*call.func {
                if let Some(ident) = path.path.get_ident() {
                    match ident.to_string().as_str() {
                        "task_success" => {
                            if call.args.len() != 1 {
                                return Err(
                                    "task_success requires exactly one argument".to_string()
                                );
                            }
                            let task_name = extract_string_literal(&call.args[0])?;
                            Ok(serde_json::json!({"type": "TaskSuccess", "task_name": task_name}))
                        }
                        "task_failed" => {
                            if call.args.len() != 1 {
                                return Err("task_failed requires exactly one argument".to_string());
                            }
                            let task_name = extract_string_literal(&call.args[0])?;
                            Ok(serde_json::json!({"type": "TaskFailed", "task_name": task_name}))
                        }
                        "task_skipped" => {
                            if call.args.len() != 1 {
                                return Err(
                                    "task_skipped requires exactly one argument".to_string()
                                );
                            }
                            let task_name = extract_string_literal(&call.args[0])?;
                            Ok(serde_json::json!({"type": "TaskSkipped", "task_name": task_name}))
                        }
                        "context_value" => {
                            if call.args.len() != 3 {
                                return Err("context_value requires exactly three arguments: key, operator, value".to_string());
                            }
                            let key = extract_string_literal(&call.args[0])?;
                            let operator = parse_value_operator(&call.args[1])?;
                            let value = parse_json_value(&call.args[2])?;
                            Ok(serde_json::json!({
                                "type": "ContextValue",
                                "key": key,
                                "operator": operator,
                                "value": value
                            }))
                        }
                        _ => Err(format!("Unknown trigger condition function: {}", ident)),
                    }
                } else {
                    Err("Invalid trigger condition function".to_string())
                }
            } else {
                Err("Invalid trigger condition call".to_string())
            }
        }
        _ => Err("Unsupported trigger condition expression".to_string()),
    }
}

/// Get the string literal of an expression.
fn extract_string_literal(expr: &Expr) -> Result<String, String> {
    match expr {
        Expr::Lit(lit) => {
            if let syn::Lit::Str(lit_str) = &lit.lit {
                Ok(lit_str.value())
            } else {
                Err("Expected string literal".to_string())
            }
        }
        _ => Err("Expected string literal".to_string()),
    }
}

/// Parse a value operator, for example `equals` or `greater_than`.
fn parse_value_operator(expr: &Expr) -> Result<String, String> {
    match expr {
        Expr::Path(path) => {
            if let Some(ident) = path.path.get_ident() {
                match ident.to_string().as_str() {
                    "equals" => Ok("Equals".to_string()),
                    "not_equals" => Ok("NotEquals".to_string()),
                    "greater_than" => Ok("GreaterThan".to_string()),
                    "less_than" => Ok("LessThan".to_string()),
                    "contains" => Ok("Contains".to_string()),
                    "not_contains" => Ok("NotContains".to_string()),
                    "exists" => Ok("Exists".to_string()),
                    "not_exists" => Ok("NotExists".to_string()),
                    _ => Err(format!("Unknown operator: {}", ident)),
                }
            } else {
                Err("Invalid operator path".to_string())
            }
        }
        _ => Err("Expected operator identifier".to_string()),
    }
}

/// Parse an expression into a JSON value.
fn parse_json_value(expr: &Expr) -> Result<serde_json::Value, String> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            syn::Lit::Str(s) => Ok(serde_json::Value::String(s.value())),
            syn::Lit::Int(i) => {
                let value: i64 = i
                    .base10_parse()
                    .map_err(|e| format!("Invalid integer: {}", e))?;
                Ok(serde_json::Value::Number(serde_json::Number::from(value)))
            }
            syn::Lit::Float(f) => {
                let value: f64 = f
                    .base10_parse()
                    .map_err(|e| format!("Invalid float: {}", e))?;
                Ok(serde_json::Value::Number(
                    serde_json::Number::from_f64(value)
                        .ok_or_else(|| "Invalid float value".to_string())?,
                ))
            }
            syn::Lit::Bool(b) => Ok(serde_json::Value::Bool(b.value)),
            _ => Err("Unsupported literal type".to_string()),
        },
        _ => Err("Expected literal value".to_string()),
    }
}

/// Convert snake_case to PascalCase.
///
/// # Arguments
///
/// * `s` - The string to convert.
///
/// # Returns
///
/// The string in PascalCase.
pub fn to_pascal_case(s: &str) -> String {
    s.split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().chain(chars).collect(),
            }
        })
        .collect()
}

/// Normalize the return type of a task function (CLOACINA-T-0734).
///
/// An author can write a bare `-> Result<()>` or `-> Result<T>`. The error
/// type is then `TaskError`. This function rewrites a `Result<T>` with one
/// type argument to `Result<T, ::cloacina_workflow::TaskError>`. It gives any
/// other return type back unchanged: `Result<T, E>`, `-> ()`, or no return
/// type.
fn normalize_task_return_type(output: &ReturnType) -> TokenStream2 {
    if let ReturnType::Type(arrow, ty) = output
        && let Type::Path(type_path) = &**ty
        && let Some(seg) = type_path.path.segments.last()
        && seg.ident == "Result"
        && let PathArguments::AngleBracketed(args) = &seg.arguments
    {
        // Count only type arguments (ignore lifetimes etc.).
        let type_args: Vec<&GenericArgument> = args
            .args
            .iter()
            .filter(|a| matches!(a, GenericArgument::Type(_)))
            .collect();
        if type_args.len() == 1 {
            let ok_ty = type_args[0];
            return quote! {
                #arrow ::std::result::Result<#ok_ty, ::cloacina_workflow::TaskError>
            };
        }
    }
    quote! { #output }
}

/// Generate the task implementation.
///
/// The output has the task struct, its implementation and the registration
/// code, made from the attributes and the function.
///
/// # Arguments
///
/// * `attrs` - The task attributes.
/// * `input` - The function that becomes a task.
///
/// # Returns
///
/// A `TokenStream2` with the generated task implementation.
pub fn generate_task_impl(attrs: TaskAttributes, input: ItemFn) -> TokenStream2 {
    let fn_name = &input.sig.ident;
    let fn_vis = &input.vis;
    let fn_block = &input.block;
    let fn_inputs = &input.sig.inputs;
    let fn_output = &input.sig.output;
    // Bare `-> Result<()>` → `-> Result<(), TaskError>` (CLOACINA-T-0734).
    let normalized_output = normalize_task_return_type(fn_output);
    let fn_asyncness = &input.sig.asyncness;

    // Calculate code fingerprint
    let code_fingerprint = calculate_function_fingerprint(&input);

    // Extract context parameter
    let context_param = fn_inputs.iter().find_map(|arg| {
        if let FnArg::Typed(pat_type) = arg
            && let Pat::Ident(pat_ident) = &*pat_type.pat
        {
            let param_name = pat_ident.ident.to_string();
            if param_name == "context"
                || param_name == "_context"
                || param_name.starts_with("context")
            {
                return Some(&*pat_type.ty);
            }
        }
        None
    });

    // Validate function signature
    if context_param.is_none() {
        return quote! {
            compile_error!("Task function must have a 'context' parameter (can be named 'context' or '_context')");
        };
    }

    // Detect optional TaskHandle parameter (second parameter named "handle" or "task_handle")
    let has_handle_param = fn_inputs.iter().any(|arg| {
        if let FnArg::Typed(pat_type) = arg
            && let Pat::Ident(pat_ident) = &*pat_type.pat
        {
            let param_name = pat_ident.ident.to_string();
            return param_name == "handle" || param_name == "task_handle";
        }
        false
    });

    let task_struct_name = syn::Ident::new(
        &format!("{}Task", to_pascal_case(&fn_name.to_string())),
        fn_name.span(),
    );

    let task_id = &attrs.id;
    let dependencies = &attrs.dependencies;

    // Generate retry policy creation code
    let generate_retry_policy = generate_retry_policy_code(&attrs);
    // CLOACINA-T-1014: the task's own time limit, `None` when not set.
    let timeout_code = match attrs.timeout_seconds {
        Some(seconds) => quote! { Some(std::time::Duration::from_secs(#seconds)) },
        None => quote! { None },
    };
    // CLOACINA-T-1027: the pool, the requests and the inline mark.
    let placement_code = {
        let option = |value: &Option<String>| match value {
            Some(text) => quote! { Some(#text.to_string()) },
            None => quote! { None },
        };
        let pool = option(&attrs.placement.pool);
        let cpu = option(&attrs.placement.cpu);
        let memory = option(&attrs.placement.memory);
        let inline = attrs.placement.inline;
        // CLOACINA-T-1045: the task's own priority, `None` when not set.
        let priority = match attrs.placement.priority {
            Some(value) => quote! { Some(#value) },
            None => quote! { None },
        };
        quote! {
            ::cloacina_workflow::TaskPlacement {
                pool: #pool,
                cpu: #cpu,
                memory: #memory,
                inline: #inline,
                priority: #priority,
                workflow_priority: None,
            }
        }
    };

    // Generate trigger rules JSON code
    let generate_trigger_rules = generate_trigger_rules_code(&attrs);

    // CLOACINA-T-0897: the handle is dual-emitted, like the CG paths above. The
    // engine's `TaskHandle` reaches the executor's semaphore and DAL directly;
    // a PACKAGED cdylib does not link the engine at all, so it gets the
    // plugin-side handle that drives the same operations over the
    // `CloacinaHost` callback channel. Emitting `::cloacina::` unconditionally
    // — as this did — made any packaged task with a handle parameter fail to
    // compile with a bare `cannot find crate cloacina`.
    //
    // The packaged handle is fallible to obtain (the host must have supplied a
    // task-execution id), so its branch propagates with `?` rather than
    // panicking the way the embedded `take_task_handle` does.
    let execute_body = match (fn_asyncness.is_some(), has_handle_param) {
        (true, true) => quote! {
            {
                #[cfg(not(feature = "packaged"))]
                let result = {
                    let mut handle = ::cloacina::take_task_handle();
                    let result = #fn_name(&mut context, &mut handle).await;
                    ::cloacina::return_task_handle(handle);
                    result
                };
                #[cfg(feature = "packaged")]
                let result = {
                    let mut handle =
                        ::cloacina_workflow_plugin::TaskHandle::for_current_invocation()?;
                    #fn_name(&mut context, &mut handle).await
                };
                result
            }
        },
        (true, false) => quote! {
            #fn_name(&mut context).await
        },
        (false, true) => quote! {
            {
                #[cfg(not(feature = "packaged"))]
                let result = {
                    let mut handle = ::cloacina::take_task_handle();
                    let result = #fn_name(&mut context, &mut handle);
                    ::cloacina::return_task_handle(handle);
                    result
                };
                #[cfg(feature = "packaged")]
                let result = {
                    let mut handle =
                        ::cloacina_workflow_plugin::TaskHandle::for_current_invocation()?;
                    #fn_name(&mut context, &mut handle)
                };
                result
            }
        },
        (false, false) => quote! {
            #fn_name(&mut context)
        },
    };

    // Create a task constructor function name
    let task_constructor_name = syn::Ident::new(&format!("{}_task", fn_name), fn_name.span());

    // Generate callback invocation code
    // on_success signature: async fn(task_id: &str, context: &Context<Value>)
    let on_success_call = match &attrs.on_success {
        Some(callback_fn) => quote! {
            // Call on_success callback, isolating any errors
            if let Err(callback_err) = #callback_fn(#task_id, &context).await {
                eprintln!("[cloacina] on_success callback failed for task '{}': {:?}", #task_id, callback_err);
            }
        },
        None => quote! {},
    };

    // on_failure signature: async fn(task_id: &str, error: &TaskError, context: &Context<Value>)
    let on_failure_call = match &attrs.on_failure {
        Some(callback_fn) => quote! {
            // Call on_failure callback, isolating any errors
            if let Err(callback_err) = #callback_fn(#task_id, &task_error, &context).await {
                eprintln!("[cloacina] on_failure callback failed for task '{}': {:?}", #task_id, callback_err);
            }
        },
        None => quote! {},
    };

    // When `invokes = computation_graph(H)` is set, the macro emits an extra
    // step that runs after the user body (pre-work) and:
    //
    // 1. Pulls the compiled fn off the handle through `<H as
    //    ::cloacina::TriggerlessGraph>::compiled_fn()`. Reactor-triggered
    //    graphs do not implement `TriggerlessGraph`; binding to one fails to
    //    compile with "trait not implemented" — the compile-time gate the
    //    AC requires.
    // 2. Invokes the graph with a clone of the task's context.
    // 3. On Completed, zips terminal node names with the typed-erased
    //    outputs (which the trigger-less codegen pre-serialized to
    //    `serde_json::Value` at the terminal site) and routes each into the
    //    output context under its terminal name.
    // 4. On Error, surfaces the GraphError as a `TaskError::ExecutionFailed`.
    // Optional post-invocation hook. Runs after the graph fires and its
    // outputs have been routed into the context, before `on_success`. Only
    // meaningful when `invokes` is set; when `invokes` is unset and the
    // user supplies `post_invocation`, the macro errors at expansion.
    if attrs.post_invocation.is_some() && attrs.invokes_computation_graph.is_none() {
        return quote! {
            compile_error!("`post_invocation` requires `invokes = computation_graph(...)` to be set");
        };
    }
    let post_invocation_call = match &attrs.post_invocation {
        Some(callback_fn) => quote! {
            if let Err(post_err) = #callback_fn(&mut context).await {
                let task_error = ::cloacina_workflow::TaskError::ExecutionFailed {
                    message: format!("post_invocation callback failed: {:?}", post_err),
                    task_id: #task_id.to_string(),
                    timestamp: ::cloacina_workflow::__private::chrono::Utc::now(),
                };
                #on_failure_call
                return Err(task_error);
            }
        },
        None => quote! {},
    };

    let graph_invocation = match &attrs.invokes_computation_graph {
        Some(graph_name) => {
            let graph_name_lit = graph_name.clone();
            quote! {
                {
                    // COLLIERY-I-0101 / T-A: graphs are referenced by string name. Walk
                    // the runtime-collected `TriggerlessGraphEntry` inventory
                    // to resolve the named graph. Reactor-triggered graphs
                    // submit a `ComputationGraphEntry` instead, so a name
                    // collision would still surface as "no triggerless graph
                    // named X" — the runtime equivalent of CLOACINA-T-0540 M3's
                    // compile-time trait-bound check.
                    //
                    // Cfg-gated path resolution: library mode goes through
                    // `cloacina::cloacina_workflow_plugin::*`, packaged
                    // cdylibs through the direct dep.
                    #[cfg(not(feature = "packaged"))]
                    let __reg_opt = ::cloacina::cloacina_workflow_plugin::inventory::iter::<::cloacina::cloacina_workflow_plugin::TriggerlessGraphEntry>
                        .into_iter()
                        .find(|e| e.name == #graph_name_lit)
                        .map(|e| (e.constructor)());
                    #[cfg(feature = "packaged")]
                    let __reg_opt = ::cloacina_workflow_plugin::inventory::iter::<::cloacina_workflow_plugin::TriggerlessGraphEntry>
                        .into_iter()
                        .find(|e| e.name == #graph_name_lit)
                        .map(|e| (e.constructor)());
                    let __reg = match __reg_opt {
                        Some(r) => r,
                        None => {
                            let task_error = ::cloacina_workflow::TaskError::ExecutionFailed {
                                message: format!(
                                    "computation_graph '{}' is not registered as a \
                                     trigger-less graph in this runtime; ensure the \
                                     package declaring it is loaded and that the graph \
                                     is declared without `trigger = reactor(...)`",
                                    #graph_name_lit,
                                ),
                                task_id: #task_id.to_string(),
                                timestamp: ::cloacina_workflow::__private::chrono::Utc::now(),
                            };
                            #on_failure_call
                            return Err(task_error);
                        }
                    };
                    let __graph_fn = __reg.graph_fn.clone();
                    let __terminal_names: Vec<String> = __reg.terminal_node_names.clone();
                    let __ctx_for_graph = context.clone_data();
                    let __graph_result = __graph_fn(__ctx_for_graph).await;
                    // CLOACINA-T-0897: GraphResult's crate path differs per
                    // build mode (packaged cdylibs have the CG runtime crate
                    // direct; library users route through `cloacina`).
                    #[cfg(not(feature = "packaged"))]
                    use ::cloacina::computation_graph::GraphResult as __CgGraphResult;
                    #[cfg(feature = "packaged")]
                    use ::cloacina_computation_graph::GraphResult as __CgGraphResult;
                    match __graph_result {
                        __CgGraphResult::Completed { outputs, terminal_names, .. } => {
                            // CLOACINA-T-1263: each output goes under the name
                            // of the terminal that gave it. A routing graph
                            // runs the terminals of one branch only, so a
                            // terminal that did not run gets no key. A graph
                            // run that gives no names (a hand-made
                            // registration) is matched by position.
                            let __named: Vec<(&String, &Box<dyn ::std::any::Any + Send>)> =
                                if terminal_names.is_empty() {
                                    __terminal_names.iter().zip(outputs.iter()).collect()
                                } else {
                                    terminal_names.iter().zip(outputs.iter()).collect()
                                };
                            for (name, boxed) in __named {
                                if let Some(value) =
                                    boxed.downcast_ref::<::serde_json::Value>()
                                {
                                    if context.get(name.as_str()).is_some() {
                                        let _ = context.update(name.as_str(), value.clone());
                                    } else {
                                        let _ = context.insert(name.as_str(), value.clone());
                                    }
                                } else {
                                    // CLOACINA-T-1222: an output the task
                                    // cannot put in its context fails the
                                    // task, not dropped with no sign.
                                    let task_error = ::cloacina_workflow::TaskError::ExecutionFailed {
                                        message: format!(
                                            "computation_graph '{}': terminal node '{}' gave \
                                             an output that is not a JSON value, so the \
                                             task cannot put it in its context",
                                            #graph_name_lit,
                                            name,
                                        ),
                                        task_id: #task_id.to_string(),
                                        timestamp: ::cloacina_workflow::__private::chrono::Utc::now(),
                                    };
                                    #on_failure_call
                                    return Err(task_error);
                                }
                            }
                        }
                        __CgGraphResult::Error(graph_err) => {
                            let task_error = ::cloacina_workflow::TaskError::ExecutionFailed {
                                message: format!(
                                    "computation_graph '{}' invocation failed: {}",
                                    #graph_name_lit,
                                    graph_err,
                                ),
                                task_id: #task_id.to_string(),
                                timestamp: ::cloacina_workflow::__private::chrono::Utc::now(),
                            };
                            #on_failure_call
                            return Err(task_error);
                        }
                    }
                }
            }
        }
        None => quote! {},
    };

    quote! {
        // Keep the original function for testing
        #fn_vis #fn_asyncness fn #fn_name(#fn_inputs) #normalized_output #fn_block

        // Generate the task struct
        #[derive(Debug)]
        #fn_vis struct #task_struct_name {
            dependencies: Vec<::cloacina_workflow::TaskNamespace>,
        }

        impl #task_struct_name {
            pub fn new() -> Self {
                Self {
                    dependencies: Vec::new(), // Will be populated by workflow builder
                }
            }

            pub fn with_dependencies(mut self, dependencies: Vec<::cloacina_workflow::TaskNamespace>) -> Self {
                self.dependencies = dependencies;
                self
            }

            pub fn dependency_task_ids() -> &'static [&'static str] {
                &[#(#dependencies),*]
            }

            /// Get the code fingerprint for this task
            pub fn code_fingerprint() -> &'static str {
                #code_fingerprint
            }

            /// Create the retry policy based on macro attributes
            pub fn create_retry_policy(&self) -> ::cloacina_workflow::RetryPolicy {
                #generate_retry_policy
            }

            /// Get the trigger rules for this task
            pub fn trigger_rules(&self) -> serde_json::Value {
                #generate_trigger_rules
            }
        }


        #[::cloacina_workflow::__private::async_trait::async_trait]
        impl ::cloacina_workflow::Task for #task_struct_name {
            async fn execute(&self, mut context: ::cloacina_workflow::Context<serde_json::Value>)
                -> Result<::cloacina_workflow::Context<serde_json::Value>, ::cloacina_workflow::TaskError> {

                // Convert the result to our expected format
                match #execute_body {
                    Ok(()) => {
                        // Optional CG invocation (no-op when `invokes` is unset).
                        #graph_invocation
                        // Optional post-invocation hook (no-op when unset).
                        #post_invocation_call
                        #on_success_call
                        Ok(context)
                    },
                    Err(mut e) => {
                        // CLOACINA-T-1261: a `TaskError` of the body (a context
                        // error from `?`) gets this task's id in place of
                        // "unknown"; an error of another type is unchanged.
                        {
                            #[allow(unused_imports)]
                            use ::cloacina_workflow::__private::{FillNoTaskId as _, FillTaskId as _};
                            (&mut ::cloacina_workflow::__private::TaskIdFill(&mut e)).fill_task_id(#task_id);
                        }
                        let task_error = ::cloacina_workflow::TaskError::ExecutionFailed {
                            message: format!("{:?}", e),
                            task_id: #task_id.to_string(),
                            timestamp: ::cloacina_workflow::__private::chrono::Utc::now(),
                        };
                        #on_failure_call
                        Err(task_error)
                    },
                }
            }

            fn id(&self) -> &str {
                #task_id
            }

            fn dependencies(&self) -> &[::cloacina_workflow::TaskNamespace] {
                &self.dependencies
            }

            fn retry_policy(&self) -> ::cloacina_workflow::RetryPolicy {
                self.create_retry_policy()
            }

            fn trigger_rules(&self) -> serde_json::Value {
                self.trigger_rules()
            }

            fn code_fingerprint(&self) -> Option<String> {
                Some(Self::code_fingerprint().to_string())
            }

            fn requires_handle(&self) -> bool {
                #has_handle_param
            }

            fn timeout(&self) -> Option<std::time::Duration> {
                #timeout_code
            }

            fn placement(&self) -> ::cloacina_workflow::TaskPlacement {
                #placement_code
            }
        }

        // Provide a convenience function to create the task
        #fn_vis fn #task_constructor_name() -> #task_struct_name {
            #task_struct_name::new()
        }
    }
}

/// The entry point of the `#[task]` macro.
///
/// # Usage
///
/// ```ignore
/// #[task(
///     id = "my_task",
///     dependencies = ["other_task"],
///     retry_attempts = 3,
///     retry_backoff = "exponential"
/// )]
/// async fn my_task(context: &mut Context<Value>) -> Result<(), TaskError> {
///     // Task implementation
///     Ok(())
/// }
/// ```
///
/// # Attributes
///
/// `TaskAttributes` lists the attributes.
pub fn task(args: TokenStream, input: TokenStream) -> TokenStream {
    task2(args.into(), input.into()).into()
}

/// [`task`] on `proc_macro2` tokens, so unit tests can call it.
pub(crate) fn task2(args: TokenStream2, input: TokenStream2) -> TokenStream2 {
    let attrs = match syn::parse2::<TaskAttributes>(args) {
        Ok(attrs) => attrs,
        Err(e) => {
            return syn::Error::new(Span::call_site(), format!("Invalid task attributes: {}", e))
                .to_compile_error();
        }
    };

    let input_fn = match syn::parse2::<ItemFn>(input) {
        Ok(input_fn) => input_fn,
        Err(e) => {
            return syn::Error::new(
                Span::call_site(),
                format!("Task macro can only be applied to functions: {}", e),
            )
            .to_compile_error();
        }
    };

    // Default `id` to the function name when not explicitly provided
    // (CLOACINA-T-0732). Resolved here, where both the parsed attrs and the
    // function ident are available, so a bare `#[task]` is valid.
    let attrs = {
        let mut attrs = attrs;
        if attrs.id.is_empty() {
            attrs.id = input_fn.sig.ident.to_string();
        }
        attrs
    };

    // Record the task in the compile-time registry, where `#[workflow]` looks
    // for a dependency outside its own module. A task ID is unique per
    // workflow, and `#[workflow]` checks that in its module; there is no
    // check across the crate here (CLOACINA-T-1208).
    with_registry(|registry| {
        registry.register_task(TaskInfo {
            id: attrs.id.clone(),
            dependencies: attrs.dependencies.clone(),
        })
    });

    // Generate the task implementation
    generate_task_impl(attrs, input_fn)
}

#[cfg(test)]
mod tests {
    use super::*;

    // CLOACINA-T-1014: `timeout_seconds` is a valid `#[task]` attribute.
    #[test]
    fn timeout_seconds_is_parsed() {
        let attrs: TaskAttributes =
            syn::parse_str(r#"id = "long", timeout_seconds = 600"#).expect("attributes parse");
        assert_eq!(attrs.timeout_seconds, Some(600));
    }

    #[test]
    fn timeout_seconds_defaults_to_none() {
        let attrs: TaskAttributes = syn::parse_str(r#"id = "plain""#).expect("attributes parse");
        assert_eq!(attrs.timeout_seconds, None);
    }

    #[test]
    fn timeout_seconds_of_zero_is_refused() {
        let err = syn::parse_str::<TaskAttributes>("timeout_seconds = 0")
            .err()
            .expect("zero is refused");
        assert!(err.to_string().contains("greater than 0"));
    }

    #[test]
    fn the_generated_task_returns_its_time_limit() {
        let attrs: TaskAttributes =
            syn::parse_str(r#"id = "long", timeout_seconds = 600"#).expect("attributes parse");
        let func: ItemFn = syn::parse_str(
            "async fn long(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> { Ok(()) }",
        )
        .expect("fn parses");
        let code = generate_task_impl(attrs, func).to_string();
        let compact: String = code.split_whitespace().collect();
        assert!(
            compact.contains("fntimeout(&self)->Option<std::time::Duration>{Some(std::time::Duration::from_secs(600u64))}"),
            "generated code: {code}"
        );
    }

    // CLOACINA-T-1027: `pool`, `cpu`, `memory` and `inline` are valid `#[task]`
    // attributes, all optional, checked when the macro runs.
    #[test]
    fn pool_and_requests_are_parsed() {
        let attrs: TaskAttributes =
            syn::parse_str(r#"id = "big", pool = "large", cpu = "4", memory = "32Gi""#)
                .expect("attributes parse");
        assert_eq!(attrs.placement.pool.as_deref(), Some("large"));
        assert_eq!(attrs.placement.cpu.as_deref(), Some("4"));
        assert_eq!(attrs.placement.memory.as_deref(), Some("32Gi"));
        assert!(!attrs.placement.inline);
    }

    #[test]
    fn the_kubernetes_forms_of_a_quantity_are_taken() {
        for (cpu, memory) in [
            ("500m", "512Mi"),
            ("4", "32Gi"),
            ("0.5", "1G"),
            ("1e1", "2Ti"),
        ] {
            let text = format!(r#"cpu = "{cpu}", memory = "{memory}""#);
            let attrs: TaskAttributes = syn::parse_str(&text).expect("attributes parse");
            assert_eq!(attrs.placement.cpu.as_deref(), Some(cpu));
            assert_eq!(attrs.placement.memory.as_deref(), Some(memory));
        }
    }

    #[test]
    fn a_task_with_no_placement_attribute_declares_nothing() {
        let attrs: TaskAttributes = syn::parse_str(r#"id = "plain""#).expect("attributes parse");
        assert!(attrs.placement.is_default());
        assert_eq!(attrs.placement.pool_name(), "default");
    }

    #[test]
    fn inline_is_parsed() {
        let attrs: TaskAttributes =
            syn::parse_str(r#"id = "tiny", inline = true"#).expect("attributes parse");
        assert!(attrs.placement.inline);
        let attrs: TaskAttributes =
            syn::parse_str(r#"id = "tiny", inline = false"#).expect("attributes parse");
        assert!(!attrs.placement.inline);
    }

    #[test]
    fn a_bad_pool_or_quantity_is_refused_and_named() {
        for (text, needle) in [
            (r#"pool = "Large_Pool""#, "pool:"),
            (r#"pool = """#, "pool:"),
            (r#"cpu = "lots""#, "cpu:"),
            (r#"cpu = "0""#, "cpu:"),
            (r#"cpu = "-1""#, "cpu:"),
            (r#"memory = "32GB""#, "memory:"),
            (r#"memory = "0Gi""#, "memory:"),
            (r#"cpu = 4"#, "cpu must be a string"),
            (r#"memory = 32"#, "memory must be a string"),
        ] {
            let err = syn::parse_str::<TaskAttributes>(text)
                .err()
                .unwrap_or_else(|| panic!("`{text}` should be refused"));
            assert!(err.to_string().contains(needle), "`{text}`: {err}");
        }
    }

    // CLOACINA-T-1045: `priority = N`, 0 (the highest) to 10.
    #[test]
    fn a_task_priority_is_parsed_and_one_outside_the_scale_is_refused() {
        let attrs: TaskAttributes =
            syn::parse_str(r#"id = "urgent", priority = 0"#).expect("attributes parse");
        assert_eq!(attrs.placement.priority, Some(0));
        let attrs: TaskAttributes =
            syn::parse_str(r#"id = "lazy", priority = 10"#).expect("attributes parse");
        assert_eq!(attrs.placement.priority, Some(10));
        let attrs: TaskAttributes = syn::parse_str(r#"id = "plain""#).expect("attributes parse");
        assert_eq!(
            attrs.placement.priority, None,
            "no priority: the workflow's"
        );

        for (text, needle) in [
            (r#"id = "t", priority = 11"#, "priority:"),
            (
                r#"id = "t", priority = "high""#,
                "priority must be an integer",
            ),
        ] {
            let err = syn::parse_str::<TaskAttributes>(text)
                .err()
                .unwrap_or_else(|| panic!("`{text}` should be refused"));
            assert!(err.to_string().contains(needle), "`{text}`: {err}");
        }
    }

    #[test]
    fn the_generated_task_returns_its_placement() {
        let attrs: TaskAttributes = syn::parse_str(
            r#"id = "big", pool = "large", cpu = "4", memory = "32Gi", inline = true, priority = 2"#,
        )
        .expect("attributes parse");
        let func: ItemFn = syn::parse_str(
            "async fn big(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> { Ok(()) }",
        )
        .expect("fn parses");
        let code = generate_task_impl(attrs, func).to_string();
        let compact: String = code.split_whitespace().collect();
        assert!(
            compact.contains(
                "fnplacement(&self)->::cloacina_workflow::TaskPlacement{::cloacina_workflow::TaskPlacement{pool:Some(\"large\".to_string()),cpu:Some(\"4\".to_string()),memory:Some(\"32Gi\".to_string()),inline:true,priority:Some(2u8),workflow_priority:None,}}"
            ),
            "generated code: {code}"
        );
    }

    // CLOACINA-T-1211: the fingerprint is the first 8 bytes of SHA-256 of a
    // defined input, so a new toolchain gives the same value. The pinned value
    // is `shasum -a 256` of this input:
    //   "cloacina-task-fingerprint-v1\nparam 7\nx : i32\nreturn 6\n-> i32\n\
    //    body 9\n{ x + 1 }\nasync 4\ntrue\n"
    #[test]
    fn the_fingerprint_of_a_fixed_task_is_pinned() {
        let func: ItemFn =
            syn::parse_str("async fn add(x: i32) -> i32 { x + 1 }").expect("fn parses");
        assert_eq!(calculate_function_fingerprint(&func), "418ace07e60378c3");
    }

    #[test]
    fn the_fingerprint_ignores_the_function_name() {
        let a: ItemFn = syn::parse_str("fn a(x: i32) -> i32 { x + 1 }").expect("fn parses");
        let b: ItemFn = syn::parse_str("fn b(x: i32) -> i32 { x + 1 }").expect("fn parses");
        let c: ItemFn = syn::parse_str("fn c(x: i32) -> i32 { x + 2 }").expect("fn parses");
        assert_eq!(
            calculate_function_fingerprint(&a),
            calculate_function_fingerprint(&b)
        );
        assert_ne!(
            calculate_function_fingerprint(&a),
            calculate_function_fingerprint(&c)
        );
    }

    // CLOACINA-T-1221: an unknown `retry_backoff` or `retry_condition` is a
    // compile error that lists the valid values; error patterns go in
    // `retry_patterns`.
    #[test]
    fn an_unknown_retry_backoff_is_refused_with_the_valid_values() {
        let err = syn::parse_str::<TaskAttributes>(r#"retry_backoff = "expnential""#)
            .err()
            .expect("an unknown backoff is refused");
        let text = err.to_string();
        for value in ["fixed", "linear", "exponential"] {
            assert!(text.contains(value), "{text}");
        }
        for value in ["fixed", "linear", "exponential"] {
            let attrs: TaskAttributes = syn::parse_str(&format!(r#"retry_backoff = "{value}""#))
                .expect("a valid backoff parses");
            assert_eq!(attrs.retry_backoff.as_deref(), Some(value));
        }
    }

    #[test]
    fn an_unknown_retry_condition_is_refused_with_the_valid_values() {
        for text in [
            r#"retry_condition = "trnsient""#,
            r#"retry_condition = "rate limit,5xx""#,
        ] {
            let err = syn::parse_str::<TaskAttributes>(text)
                .err()
                .unwrap_or_else(|| panic!("`{text}` should be refused"));
            let message = err.to_string();
            for value in ["never", "all", "transient", "retry_patterns"] {
                assert!(message.contains(value), "`{text}`: {message}");
            }
        }
        for value in ["never", "all", "transient"] {
            let attrs: TaskAttributes = syn::parse_str(&format!(r#"retry_condition = "{value}""#))
                .expect("a valid condition parses");
            assert_eq!(attrs.retry_condition.as_deref(), Some(value));
        }
    }

    #[test]
    fn retry_patterns_give_an_error_pattern_condition() {
        let attrs: TaskAttributes =
            syn::parse_str(r#"retry_patterns = ["rate limit", "5xx, then more"]"#)
                .expect("attributes parse");
        let code: String = generate_retry_policy_code(&attrs)
            .to_string()
            .split_whitespace()
            .collect();
        assert!(
            code.contains(
                "RetryCondition::ErrorPattern{patterns:vec![\"ratelimit\".to_string(),\"5xx,thenmore\".to_string()]}"
            ),
            "generated code: {code}"
        );
    }

    #[test]
    fn retry_patterns_must_be_a_non_empty_list_and_not_beside_retry_condition() {
        for (text, needle) in [
            (r#"retry_patterns = []"#, "retry_patterns"),
            (r#"retry_patterns = "5xx""#, "retry_patterns"),
            (
                r#"retry_condition = "all", retry_patterns = ["5xx"]"#,
                "retry_condition",
            ),
            (
                r#"retry_patterns = ["5xx"], retry_condition = "never""#,
                "retry_patterns",
            ),
        ] {
            let err = syn::parse_str::<TaskAttributes>(text)
                .err()
                .unwrap_or_else(|| panic!("`{text}` should be refused"));
            assert!(err.to_string().contains(needle), "`{text}`: {err}");
        }
    }

    #[test]
    fn the_generated_task_with_no_placement_returns_the_default() {
        let attrs: TaskAttributes = syn::parse_str(r#"id = "plain""#).expect("attributes parse");
        let func: ItemFn = syn::parse_str(
            "async fn plain(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> { Ok(()) }",
        )
        .expect("fn parses");
        let code = generate_task_impl(attrs, func).to_string();
        let compact: String = code.split_whitespace().collect();
        assert!(
            compact.contains(
                "TaskPlacement{pool:None,cpu:None,memory:None,inline:false,priority:None,workflow_priority:None,}"
            ),
            "generated code: {code}"
        );
    }
}
