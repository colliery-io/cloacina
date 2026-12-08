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

//! The topology parser of `#[computation_graph]`.
//!
//! It parses the syntax of the macro attribute. The attribute has one of two
//! forms.
//!
//! The split form. The graph subscribes to a separate `#[reactor]`:
//! ```text
//! #[computation_graph(
//!     trigger = reactor("my_reactor"),
//!     graph = {
//!         decision_engine(alpha, beta, gamma) => {
//!             Signal -> risk_check,
//!             NoAction -> audit_logger,
//!         },
//!         risk_check(gamma) => {
//!             Approved -> output_handler,
//!             Blocked -> alert_handler,
//!         },
//!     }
//! )]
//! ```
//!
//! The trigger-less form. The runtime registers the graph by name, and a
//! task calls it directly:
//! ```text
//! #[computation_graph(graph = { entry(alpha) -> output })]
//! ```
//!
//! COLLIERY-I-0100 removed the bundled `react = when_any(...)` form. The parser
//! still knows the key `react`, so that it can emit a migration error. It
//! does not parse a value.

use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Ident, LitStr, Token, braced};

/// The full parsed topology of the macro attribute.
///
/// It has one of two forms:
/// - `trigger = reactor("name")` and `graph = { ... }`: the split form. At
///   run time, the graph binds to the declared reactor with that name. The
///   macro does not check the accumulators; the load checks the contract.
/// - `graph = { ... }` only: the trigger-less form. The runtime registers the
///   graph by name only. A caller runs it directly (T-02 workflow tasks,
///   T-03 Python).
pub struct ParsedTopology {
    pub trigger: TriggerSpec,
    pub edges: Vec<ParsedEdge>,
}

impl std::fmt::Debug for ParsedTopology {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedTopology")
            .field("trigger", &self.trigger)
            .field("edges", &self.edges)
            .finish()
    }
}

/// The form of trigger that the user declared.
#[derive(Debug)]
pub enum TriggerSpec {
    /// `trigger = reactor("name")`: the split form, which refers to a
    /// separate reactor declaration by name. The macro does not check that
    /// the accumulators are a subset, as the old type-path form did. The load
    /// checks the contract at run time instead (T-B).
    ByReactor(String),
    /// No `trigger`: the graph is trigger-less.
    None,
}

/// A parsed edge in the topology.
#[derive(Debug)]
pub enum ParsedEdge {
    /// `node_a(inputs) -> node_b`
    Linear {
        from: Ident,
        from_inputs: Vec<Ident>,
        to: Ident,
    },
    /// `node_a(inputs) => { Variant -> node_b, Variant2 -> node_c }`
    Routing {
        from: Ident,
        from_inputs: Vec<Ident>,
        variants: Vec<RoutingVariant>,
    },
}

/// One mapping from a variant to a downstream node in a routing edge.
#[derive(Debug)]
pub struct RoutingVariant {
    pub variant_name: Ident,
    pub target: Ident,
}

// `from_name` and `from_inputs` are accessor methods that return the
// `from` / `from_inputs` field of the parsed edge — they are not factory
// methods, so the `from_*` lint about taking `self` doesn't apply.
#[allow(clippy::wrong_self_convention)]
impl ParsedEdge {
    pub fn from_name(&self) -> &Ident {
        match self {
            ParsedEdge::Linear { from, .. } => from,
            ParsedEdge::Routing { from, .. } => from,
        }
    }

    pub fn from_inputs(&self) -> &[Ident] {
        match self {
            ParsedEdge::Linear { from_inputs, .. } => from_inputs,
            ParsedEdge::Routing { from_inputs, .. } => from_inputs,
        }
    }
}

// --- Parsing implementation ---

impl Parse for ParsedTopology {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut trigger_reactor: Option<String> = None;
        let mut edges: Option<Vec<ParsedEdge>> = None;

        while !input.is_empty() {
            let key: Ident = input.parse()?;

            match key.to_string().as_str() {
                "react" => {
                    return Err(syn::Error::new(
                        key.span(),
                        "the bundled `#[computation_graph(react = ...)]` form has been \
                         removed. Declare a standalone `#[reactor]` and reference it via \
                         `#[computation_graph(trigger = reactor(\"name\"), ...)]` — see \
                         initiative CLOACI-I-0101 for migration guidance.",
                    ));
                }
                "trigger" => {
                    input.parse::<Token![=]>()?;
                    if trigger_reactor.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate 'trigger' field"));
                    }
                    // Expect: reactor("name")
                    let kind: Ident = input.parse()?;
                    if kind != "reactor" {
                        return Err(syn::Error::new(
                            kind.span(),
                            format!(
                                "unknown trigger kind '{}', expected 'reactor' \
                                 (e.g. trigger = reactor(\"risk_signals\"))",
                                kind
                            ),
                        ));
                    }
                    let paren;
                    syn::parenthesized!(paren in input);
                    let name: LitStr = paren.parse().map_err(|_| {
                        syn::Error::new(
                            paren.span(),
                            "reactor(...) expects a string literal name \
                             (e.g. reactor(\"risk_signals\")). The type-path form was \
                             removed in CLOACI-I-0102 — cross-reference is now by name \
                             with runtime contract validation.",
                        )
                    })?;
                    if !paren.is_empty() {
                        return Err(syn::Error::new(
                            paren.span(),
                            "reactor(...) takes exactly one string-literal argument",
                        ));
                    }
                    trigger_reactor = Some(name.value());
                }
                "graph" => {
                    input.parse::<Token![=]>()?;
                    if edges.is_some() {
                        return Err(syn::Error::new(key.span(), "duplicate 'graph' field"));
                    }
                    edges = Some(parse_graph_block(input)?);
                }
                other => {
                    return Err(syn::Error::new(
                        key.span(),
                        format!("unknown field '{}', expected 'trigger' or 'graph'", other),
                    ));
                }
            }

            // Optional trailing comma between top-level fields
            let _ = input.parse::<Token![,]>();
        }

        let edges = edges.ok_or_else(|| {
            syn::Error::new(proc_macro2::Span::call_site(), "missing 'graph' field")
        })?;

        let trigger = match trigger_reactor {
            Some(name) => TriggerSpec::ByReactor(name),
            None => TriggerSpec::None,
        };

        Ok(ParsedTopology { trigger, edges })
    }
}

/// Parse the `graph = { ... }` block with the edge declarations.
fn parse_graph_block(input: ParseStream) -> syn::Result<Vec<ParsedEdge>> {
    let content;
    braced!(content in input);

    let mut edges = Vec::new();

    while !content.is_empty() {
        edges.push(parse_edge(&content)?);
        // Optional trailing comma between edges
        let _ = content.parse::<Token![,]>();
    }

    Ok(edges)
}

/// Parse one edge declaration.
///
/// The edge is one of these:
/// - `node_name(inputs) -> target` (linear)
/// - `node_name(inputs) => { Variant -> target, ... }` (routing)
/// - `node_name -> target` (linear, no inputs)
///
/// A `node_name` with no `->` or `=>` after it is an error. A terminal node
/// needs no line of its own: it is the target of an edge.
fn parse_edge(input: ParseStream) -> syn::Result<ParsedEdge> {
    let from: Ident = input.parse()?;

    // Parse optional parenthesized cache inputs
    let from_inputs = if input.peek(syn::token::Paren) {
        let content;
        syn::parenthesized!(content in input);
        let inputs: Punctuated<Ident, Token![,]> =
            content.parse_terminated(Ident::parse, Token![,])?;
        inputs.into_iter().collect()
    } else {
        Vec::new()
    };

    // Determine edge type by lookahead
    if input.peek(Token![=>]) {
        // Routing edge: node => { Variant -> target, ... }
        input.parse::<Token![=>]>()?;
        let variants_content;
        braced!(variants_content in input);

        let mut variants = Vec::new();
        while !variants_content.is_empty() {
            let variant_name: Ident = variants_content.parse()?;
            variants_content.parse::<Token![->]>()?;
            let target: Ident = variants_content.parse()?;
            variants.push(RoutingVariant {
                variant_name,
                target,
            });
            // Optional trailing comma
            let _ = variants_content.parse::<Token![,]>();
        }

        if variants.is_empty() {
            return Err(syn::Error::new(
                from.span(),
                "routing edge must have at least one variant",
            ));
        }

        Ok(ParsedEdge::Routing {
            from,
            from_inputs,
            variants,
        })
    } else if input.peek(Token![->]) {
        // Linear edge: node -> target
        input.parse::<Token![->]>()?;
        let to: Ident = input.parse()?;
        Ok(ParsedEdge::Linear {
            from,
            from_inputs,
            to,
        })
    } else {
        // Terminal node with no downstream — this is valid but we represent it
        // as a linear edge to nowhere. The graph IR will handle terminal detection.
        // For now, error — we require explicit edges.
        Err(syn::Error::new(
            from.span(),
            format!(
                "expected '->' or '=>' after node '{}'. Terminal nodes are detected automatically \
                 from the graph — they don't need explicit declaration.",
                from
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    fn parse_topology(tokens: proc_macro2::TokenStream) -> syn::Result<ParsedTopology> {
        syn::parse2::<ParsedTopology>(tokens)
    }

    #[test]
    fn test_error_react_form_removed() {
        let tokens = quote! {
            react = when_any(alpha),
            graph = {
                entry(alpha) -> output,
            }
        };
        let result = parse_topology(tokens);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("bundled") && err.contains("CLOACI-I-0101"),
            "expected migration diagnostic pointing at CLOACI-I-0101, got: {}",
            err
        );
    }

    #[test]
    fn test_parse_split_form_trigger_reactor() {
        let tokens = quote! {
            trigger = reactor("risk_signals"),
            graph = {
                entry(alpha) -> output,
            }
        };
        let topology = parse_topology(tokens).unwrap();
        match topology.trigger {
            TriggerSpec::ByReactor(name) => {
                assert_eq!(name, "risk_signals");
            }
            other => panic!("expected ByReactor, got {:?}", other),
        }
    }

    #[test]
    fn test_error_trigger_reactor_type_path_rejected() {
        // The type-path form was removed in COLLIERY-I-0101. A bare ident
        // inside reactor(...) should now produce a friendly migration error.
        let tokens = quote! {
            trigger = reactor(MyReactor),
            graph = { a -> b },
        };
        let result = parse_topology(tokens);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("string literal"),
            "expected migration diagnostic, got: {}",
            err
        );
    }

    #[test]
    fn test_parse_triggerless_form() {
        let tokens = quote! {
            graph = {
                entry(alpha) -> output,
            }
        };
        let topology = parse_topology(tokens).unwrap();
        assert!(matches!(topology.trigger, TriggerSpec::None));
    }

    #[test]
    fn test_error_trigger_unknown_kind() {
        let tokens = quote! {
            trigger = schedule("0 * * * *"),
            graph = { a -> b },
        };
        let result = parse_topology(tokens);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("unknown trigger kind"), "got: {}", err);
    }

    #[test]
    fn test_parse_linear_edge() {
        let tokens = quote! {
            trigger = reactor("r"),
            graph = {
                entry(alpha) -> middle,
                middle -> output,
            }
        };
        let topology = parse_topology(tokens).unwrap();
        assert_eq!(topology.edges.len(), 2);

        match &topology.edges[0] {
            ParsedEdge::Linear {
                from,
                from_inputs,
                to,
            } => {
                assert_eq!(from.to_string(), "entry");
                assert_eq!(from_inputs.len(), 1);
                assert_eq!(from_inputs[0].to_string(), "alpha");
                assert_eq!(to.to_string(), "middle");
            }
            _ => panic!("expected linear edge"),
        }

        match &topology.edges[1] {
            ParsedEdge::Linear {
                from,
                from_inputs,
                to,
            } => {
                assert_eq!(from.to_string(), "middle");
                assert!(from_inputs.is_empty());
                assert_eq!(to.to_string(), "output");
            }
            _ => panic!("expected linear edge"),
        }
    }

    #[test]
    fn test_parse_routing_edge() {
        let tokens = quote! {
            trigger = reactor("r"),
            graph = {
                decision(alpha) => {
                    Signal -> handler_a,
                    NoAction -> handler_b,
                },
            }
        };
        let topology = parse_topology(tokens).unwrap();
        assert_eq!(topology.edges.len(), 1);

        match &topology.edges[0] {
            ParsedEdge::Routing {
                from,
                from_inputs,
                variants,
            } => {
                assert_eq!(from.to_string(), "decision");
                assert_eq!(from_inputs.len(), 1);
                assert_eq!(variants.len(), 2);
                assert_eq!(variants[0].variant_name.to_string(), "Signal");
                assert_eq!(variants[0].target.to_string(), "handler_a");
                assert_eq!(variants[1].variant_name.to_string(), "NoAction");
                assert_eq!(variants[1].target.to_string(), "handler_b");
            }
            _ => panic!("expected routing edge"),
        }
    }

    #[test]
    fn test_parse_mixed_edges() {
        let tokens = quote! {
            trigger = reactor("r"),
            graph = {
                decision_engine(alpha, beta, gamma) => {
                    Signal -> risk_check,
                    NoAction -> audit_logger,
                },
                risk_check(gamma) => {
                    Approved -> output_handler,
                    Blocked -> alert_handler,
                },
            }
        };
        let topology = parse_topology(tokens).unwrap();
        assert_eq!(topology.edges.len(), 2);

        // First edge: routing with 3 cache inputs
        match &topology.edges[0] {
            ParsedEdge::Routing {
                from, from_inputs, ..
            } => {
                assert_eq!(from.to_string(), "decision_engine");
                assert_eq!(from_inputs.len(), 3);
            }
            _ => panic!("expected routing edge"),
        }

        // Second edge: routing with 1 cache input
        match &topology.edges[1] {
            ParsedEdge::Routing {
                from,
                from_inputs,
                variants,
            } => {
                assert_eq!(from.to_string(), "risk_check");
                assert_eq!(from_inputs.len(), 1);
                assert_eq!(from_inputs[0].to_string(), "gamma");
                assert_eq!(variants.len(), 2);
            }
            _ => panic!("expected routing edge"),
        }
    }

    #[test]
    fn test_parse_fan_in() {
        let tokens = quote! {
            trigger = reactor("r"),
            graph = {
                validate_a(a) -> merge,
                validate_b(b) -> merge,
            }
        };
        let topology = parse_topology(tokens).unwrap();
        assert_eq!(topology.edges.len(), 2);

        // Both edges point to "merge"
        match &topology.edges[0] {
            ParsedEdge::Linear { to, .. } => assert_eq!(to.to_string(), "merge"),
            _ => panic!("expected linear edge"),
        }
        match &topology.edges[1] {
            ParsedEdge::Linear { to, .. } => assert_eq!(to.to_string(), "merge"),
            _ => panic!("expected linear edge"),
        }
    }

    #[test]
    fn test_parse_fan_out() {
        let tokens = quote! {
            trigger = reactor("r"),
            graph = {
                compute(a) -> output_handler,
                compute(a) -> audit_logger,
            }
        };
        let topology = parse_topology(tokens).unwrap();
        assert_eq!(topology.edges.len(), 2);

        match &topology.edges[0] {
            ParsedEdge::Linear { from, to, .. } => {
                assert_eq!(from.to_string(), "compute");
                assert_eq!(to.to_string(), "output_handler");
            }
            _ => panic!("expected linear edge"),
        }
        match &topology.edges[1] {
            ParsedEdge::Linear { from, to, .. } => {
                assert_eq!(from.to_string(), "compute");
                assert_eq!(to.to_string(), "audit_logger");
            }
            _ => panic!("expected linear edge"),
        }
    }

    #[test]
    fn test_error_missing_graph() {
        let tokens = quote! {
            trigger = reactor("r")
        };
        let result = parse_topology(tokens);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("missing 'graph' field"), "got: {}", err);
    }

    #[test]
    fn test_error_unknown_field() {
        let tokens = quote! {
            trigger = reactor("r"),
            graph = { a -> b },
            bogus = something,
        };
        let result = parse_topology(tokens);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("unknown field 'bogus'"), "got: {}", err);
    }

    #[test]
    fn test_error_empty_routing() {
        let tokens = quote! {
            trigger = reactor("r"),
            graph = {
                a(a) => {},
            }
        };
        let result = parse_topology(tokens);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("at least one variant"), "got: {}", err);
    }

    #[test]
    fn test_error_duplicate_trigger() {
        let tokens = quote! {
            trigger = reactor("r1"),
            trigger = reactor("r2"),
            graph = { a -> b },
        };
        let result = parse_topology(tokens);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("duplicate 'trigger'"), "got: {}", err);
    }
}
