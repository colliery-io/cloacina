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

//! CLOACINA-T-0752, CLOACINA-T-1531: read the author's docs at build time.
//!
//! The compiler already unpacks the full package source to build it. So it
//! parses the docs in the language of the author here. It does not send the
//! docs through the FFI metadata wire format, which can still change.
//!
//! What it reads:
//! - Task docs: the Rust doc comment (`///`) on a `#[task]` function, and the
//!   Python docstring of a function with a `@task` decorator.
//! - The workflow doc: the doc comment on the `#[workflow]` module (Rust),
//!   and the module docstring of the `entry_module` of a Python workflow
//!   package.
//! - The graph doc: the doc comment on a `#[computation_graph]` module
//!   (Rust), and the module docstring of the `entry_module` of a Python graph
//!   package.
//! - Node docs: the doc comment on a `#[reactor]` struct or an accumulator
//!   function (Rust). In Python, the docstring of a `@cloaca.reactor` class
//!   or an accumulator function.
//!
//! A Python package has no workflow or graph decorator. Its workflow or
//! graph is the package. Thus the module docstring of its entry module is
//! the doc.
//!
//! The parse splits task and node docs into what and why (a firm rule, with
//! a fallback):
//! - A `what:` line starts the summary. A `why:` line starts the reason.
//! - With no markers, the whole doc becomes `what`, and `why` is empty.
//!
//! Each doc keeps its lines, so that it reads as markdown. The parse removes
//! the indent that all lines share.
//!
//! The parse is best-effort. A file that does not parse gives no docs, and
//! the build does not fail. The key of a task doc is the local task id.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use cloacina::registry::loader::package_loader::TaskDocs;
use cloacina::registry::package_description::PackageDocs;
use cloacina_api_types::{GraphNodeDoc, GraphNodeKind};

/// The size limit for one file. Source files are small, so the parser skips
/// a file that is larger.
const MAX_DOC_SOURCE_BYTES: u64 = 1024 * 1024;

/// The attribute names of the Rust accumulator macros.
const RUST_ACCUMULATOR_ATTRS: [&str; 5] = [
    "passthrough_accumulator",
    "stream_accumulator",
    "batch_accumulator",
    "polling_accumulator",
    "state_accumulator",
];

/// What the manifest tells the parse.
pub struct DocSource<'a> {
    /// The language of the manifest. `"python"` selects the Python scan, and
    /// each other value selects Rust.
    pub language: &'a str,
    /// Python: the module that the package imports. Its module docstring is
    /// the doc of the workflow, or of the graph.
    pub entry_module: Option<&'a str>,
    /// Python: the graph name of a graph package. With it, the module
    /// docstring is the graph doc; without it, the workflow doc.
    pub graph_name: Option<&'a str>,
}

/// The docs of a package source.
#[derive(Debug, Default)]
pub struct SourceDocs {
    /// The docs of each task, by local task id.
    pub tasks: HashMap<String, TaskDocs>,
    /// The docs of the workflow, the graphs, and the nodes.
    pub package: PackageDocs,
}

/// What the walk collects, before it becomes [`SourceDocs`].
#[derive(Default)]
struct Found {
    tasks: HashMap<String, TaskDocs>,
    workflow_doc: Option<String>,
    graph_docs: BTreeMap<String, String>,
    nodes: BTreeMap<(GraphNodeKind, String), TaskDocs>,
}

/// Parse the docs of the unpacked package `source_dir`. It never returns an
/// error: it returns all that it could parse.
pub fn parse_docs(source_dir: &Path, source: &DocSource<'_>) -> SourceDocs {
    let python = source.language.eq_ignore_ascii_case("python");
    let entry_path = source
        .entry_module
        .filter(|m| python && !m.is_empty())
        .map(|m| m.split('.').collect::<PathBuf>());
    let mut found = Found::default();
    let mut entry_doc = None;
    collect_and_parse(
        source_dir,
        python,
        entry_path.as_deref(),
        &mut found,
        &mut entry_doc,
    );
    if let Some(doc) = entry_doc {
        match source.graph_name.filter(|g| !g.is_empty()) {
            Some(graph) => {
                found.graph_docs.insert(graph.to_string(), doc);
            }
            None => found.workflow_doc = Some(doc),
        }
    }
    SourceDocs {
        tasks: found.tasks,
        package: PackageDocs {
            workflow_doc: found.workflow_doc,
            graph_docs: found.graph_docs,
            node_docs: found
                .nodes
                .into_iter()
                .map(|((kind, name), docs)| GraphNodeDoc {
                    kind,
                    name,
                    doc_what: docs.what,
                    doc_why: docs.why,
                })
                .collect(),
        },
    }
}

/// Walk `dir` and its subfolders, and parse each file of the language.
/// `entry_path` is the module path of the Python entry module: a relative
/// path with no extension. The module docstring of its file goes to
/// `entry_doc`.
fn collect_and_parse(
    dir: &Path,
    python: bool,
    entry_path: Option<&Path>,
    found: &mut Found,
    entry_doc: &mut Option<String>,
) {
    let ext = if python { "py" } else { "rs" };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            // Skip build output to keep the walk cheap.
            if path.file_name().map(|n| n == "target").unwrap_or(false) {
                continue;
            }
            collect_and_parse(&path, python, entry_path, found, entry_doc);
        } else if file_type.is_file() && path.extension().and_then(|e| e.to_str()) == Some(ext) {
            if entry
                .metadata()
                .map(|m| m.len() > MAX_DOC_SOURCE_BYTES)
                .unwrap_or(false)
            {
                continue;
            }
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            if python {
                if entry_path.is_some_and(|entry| is_module_file(&path, entry)) {
                    *entry_doc = python_module_docstring(&contents);
                }
                parse_python_file(&contents, found);
            } else {
                parse_rust_file(&contents, found);
            }
        }
    }
}

/// Whether `path` is the file of the module `module` (`a/b` for `a.b`):
/// `a/b.py` or `a/b/__init__.py`.
fn is_module_file(path: &Path, module: &Path) -> bool {
    path.with_extension("").ends_with(module)
        || (path.file_name().is_some_and(|n| n == "__init__.py")
            && path.parent().is_some_and(|p| p.ends_with(module)))
}

/// Read the docs of a Rust source file.
fn parse_rust_file(contents: &str, found: &mut Found) {
    let Ok(file) = syn::parse_file(contents) else {
        return;
    };
    parse_rust_items(&file.items, found);
}

/// Read the docs of Rust items, and of the items of each inline module.
fn parse_rust_items(items: &[syn::Item], found: &mut Found) {
    for item in items {
        match item {
            syn::Item::Fn(func) => {
                if let Some(task_attr) = find_attr(&func.attrs, &["task"]) {
                    let id = extract_attr_str(task_attr, "id")
                        .unwrap_or_else(|| func.sig.ident.to_string());
                    if let Some(docs) = split_what_why(&rust_doc_lines(&func.attrs)) {
                        found.tasks.insert(id, docs);
                    }
                } else if find_attr(&func.attrs, &RUST_ACCUMULATOR_ATTRS).is_some()
                    && let Some(docs) = split_what_why(&rust_doc_lines(&func.attrs))
                {
                    found.nodes.insert(
                        (GraphNodeKind::Accumulator, func.sig.ident.to_string()),
                        docs,
                    );
                }
            }
            syn::Item::Struct(item) => {
                if let Some(attr) = find_attr(&item.attrs, &["reactor"])
                    && let Some(docs) = split_what_why(&rust_doc_lines(&item.attrs))
                {
                    let name =
                        extract_attr_str(attr, "name").unwrap_or_else(|| item.ident.to_string());
                    found.nodes.insert((GraphNodeKind::Reactor, name), docs);
                }
            }
            syn::Item::Mod(module) => {
                let doc = markdown(&rust_doc_lines(&module.attrs));
                if find_attr(&module.attrs, &["workflow"]).is_some() {
                    if found.workflow_doc.is_none() {
                        found.workflow_doc = doc;
                    }
                } else if find_attr(&module.attrs, &["computation_graph"]).is_some()
                    && let Some(doc) = doc
                {
                    found.graph_docs.insert(module.ident.to_string(), doc);
                }
                if let Some((_, inner)) = &module.content {
                    parse_rust_items(inner, found);
                }
            }
            _ => {}
        }
    }
}

/// The first attribute whose path ends with one of `names`, so that
/// `#[task]` and `#[cloacina_macros::task]` both match.
fn find_attr<'a>(attrs: &'a [syn::Attribute], names: &[&str]) -> Option<&'a syn::Attribute> {
    attrs.iter().find(|a| {
        a.path()
            .segments
            .last()
            .is_some_and(|s| names.iter().any(|n| s.ident == n))
    })
}

/// Get `key = "..."` from the tokens of an attribute such as
/// `#[task(id = "...")]`. The scan works on tokens, so other attribute
/// arguments (lists, ints, paths) do not stop it.
fn extract_attr_str(attr: &syn::Attribute, key: &str) -> Option<String> {
    let syn::Meta::List(list) = &attr.meta else {
        return None;
    };
    let tokens: Vec<proc_macro2::TokenTree> = list.tokens.clone().into_iter().collect();
    let mut i = 0;
    while i + 2 < tokens.len() {
        if let proc_macro2::TokenTree::Ident(ident) = &tokens[i]
            && *ident == key
            && let proc_macro2::TokenTree::Punct(p) = &tokens[i + 1]
            && p.as_char() == '='
            && let proc_macro2::TokenTree::Literal(lit) = &tokens[i + 2]
        {
            return Some(unquote(&lit.to_string()));
        }
        i += 1;
    }
    None
}

/// Remove the outer double quotes from the text of a string-literal token.
fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

/// The lines of the `#[doc = "..."]` attributes of an item (the `///` and
/// `//!` comments), with the indent that all lines share removed.
fn rust_doc_lines(attrs: &[syn::Attribute]) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("doc")
            && let syn::Meta::NameValue(nv) = &attr.meta
            && let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(s),
                ..
            }) = &nv.value
        {
            let value = s.value();
            lines.extend(
                value
                    .split('\n')
                    .map(|l| l.trim_end_matches('\r').to_string()),
            );
        }
    }
    dedent(lines)
}

/// Remove the indent that all non-blank lines share.
fn dedent(lines: Vec<String>) -> Vec<String> {
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                l[indent..].trim_end().to_string()
            }
        })
        .collect()
}

/// Join doc lines into one markdown text, without the blank lines at the
/// start and the end. `None` when the lines have no text.
fn markdown(lines: &[String]) -> Option<String> {
    let start = lines.iter().position(|l| !l.trim().is_empty())?;
    let end = lines.iter().rposition(|l| !l.trim().is_empty())?;
    Some(lines[start..=end].join("\n"))
}

/// Split doc lines into what and why, by the rule of this module. A `what:`
/// or `why:` marker starts a line (upper or lower case). It sends the text
/// after it, and the lines after it, to that field. With no markers, the
/// whole doc becomes `what`. `None` when the doc is empty.
fn split_what_why(lines: &[String]) -> Option<TaskDocs> {
    let mut what: Vec<String> = Vec::new();
    let mut why: Vec<String> = Vec::new();
    let mut to_why = false;

    for line in lines {
        let start = line.trim_start();
        let lower = start.to_ascii_lowercase();
        let rest = if lower.starts_with("what:") {
            to_why = false;
            Some(start["what:".len()..].trim())
        } else if lower.starts_with("why:") {
            to_why = true;
            Some(start["why:".len()..].trim())
        } else {
            None
        };
        let target = if to_why { &mut why } else { &mut what };
        match rest {
            Some(rest) if !rest.is_empty() => target.push(rest.to_string()),
            Some(_) => {}
            None => target.push(line.clone()),
        }
    }

    let docs = TaskDocs {
        what: markdown(&what),
        why: markdown(&why),
    };
    if docs.what.is_none() && docs.why.is_none() {
        None
    } else {
        Some(docs)
    }
}

/// Whether a trimmed Python line is one of the decorators `names`, bare or
/// with the `cloaca.` or `cloacina.` prefix.
fn is_python_decorator(trimmed: &str, names: &[&str]) -> bool {
    let Some(rest) = trimmed.strip_prefix('@') else {
        return false;
    };
    let rest = rest
        .strip_prefix("cloaca.")
        .or_else(|| rest.strip_prefix("cloacina."))
        .unwrap_or(rest);
    names.iter().any(|name| {
        rest.strip_prefix(name).is_some_and(|after| {
            after.is_empty() || after.starts_with('(') || after.starts_with(' ')
        })
    })
}

/// The Python item that the decorator on line `i` decorates: the first line
/// after it that starts with one of `keywords`, within ten lines. It returns
/// the line of the item, the item name, and the text of the decorator lines.
fn decorated_item(lines: &[&str], i: usize, keywords: &[&str]) -> Option<(usize, String, String)> {
    let mut j = i + 1;
    while j < lines.len() && j - i <= 10 {
        let trimmed = lines[j].trim_start();
        if let Some(rest) = keywords.iter().find_map(|k| trimmed.strip_prefix(k)) {
            let name = rest
                .split(['(', ':'])
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            if name.is_empty() {
                return None;
            }
            return Some((j, name, lines[i..j].join("\n")));
        }
        j += 1;
    }
    None
}

/// The docstring of the Python `def` or `class` on line `item`. The body
/// starts after the line that ends the signature.
fn item_docstring(lines: &[&str], item: usize) -> Option<Vec<String>> {
    let mut k = item;
    while k < lines.len() && k - item < 20 && !lines[k].trim_end().ends_with(':') {
        k += 1;
    }
    extract_python_docstring(lines, k + 1)
}

/// Read the docs of the tasks, reactors and accumulators of a Python source
/// file. It is a best-effort line scanner by design, not a full Python parse
/// (a known limit, CLOACINA-T-0752). It covers the usual layout of one item
/// for each `def` or `class`.
fn parse_python_file(contents: &str, found: &mut Found) {
    const ACCUMULATORS: [&str; 5] = [
        "passthrough_accumulator",
        "stream_accumulator",
        "batch_accumulator",
        "polling_accumulator",
        "state_accumulator",
    ];
    const DEF: [&str; 2] = ["def ", "async def "];

    let lines: Vec<&str> = contents.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim_start();
        let item = if trimmed.starts_with("@task")
            || trimmed.starts_with("@cloaca.task")
            || trimmed.starts_with("@cloacina.task")
        {
            decorated_item(&lines, i, &DEF).map(|(j, name, decorator)| {
                let id = python_kwarg(&decorator, "id").unwrap_or(name);
                (j, None, id)
            })
        } else if is_python_decorator(trimmed, &ACCUMULATORS) {
            decorated_item(&lines, i, &DEF)
                .map(|(j, name, _)| (j, Some(GraphNodeKind::Accumulator), name))
        } else if is_python_decorator(trimmed, &["reactor"]) {
            decorated_item(&lines, i, &["class "]).and_then(|(j, _, decorator)| {
                python_kwarg(&decorator, "name").map(|name| (j, Some(GraphNodeKind::Reactor), name))
            })
        } else {
            None
        };
        let Some((j, kind, name)) = item else {
            i += 1;
            continue;
        };
        if let Some(docs) = item_docstring(&lines, j).and_then(|doc| split_what_why(&doc)) {
            match kind {
                None => {
                    found.tasks.insert(name, docs);
                }
                Some(kind) => {
                    found.nodes.insert((kind, name), docs);
                }
            }
        }
        i = j + 1;
    }
}

/// Get `key="..."` or `key='...'` from the text of a Python decorator. The
/// key must be a whole word, so `id` does not match inside `valid`.
fn python_kwarg(decorator: &str, key: &str) -> Option<String> {
    let mut from = 0;
    while let Some(pos) = decorator[from..].find(key).map(|p| p + from) {
        from = pos + key.len();
        let before = decorator[..pos].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let Some(after) = decorator[from..].trim_start().strip_prefix('=') else {
            continue;
        };
        let after = after.trim_start();
        let Some(quote) = after.chars().next().filter(|q| *q == '"' || *q == '\'') else {
            continue;
        };
        let rest = &after[1..];
        let end = rest.find(quote)?;
        return Some(rest[..end].to_string());
    }
    None
}

/// The module doc of a Python file: the first statement, after comments
/// and blank lines, when it is a docstring.
fn python_module_docstring(contents: &str) -> Option<String> {
    let lines: Vec<&str> = contents.lines().collect();
    let first = lines.iter().position(|l| {
        let t = l.trim();
        !t.is_empty() && !t.starts_with('#')
    })?;
    markdown(&extract_python_docstring(&lines, first)?)
}

/// Read a triple-quoted docstring that starts at or after `start`, after
/// blank lines. It returns the lines without the quote delimiters, with the
/// indent of the lines after the first removed, as PEP 257 does.
fn extract_python_docstring(lines: &[&str], start: usize) -> Option<Vec<String>> {
    let mut k = start;
    while k < lines.len() && lines[k].trim().is_empty() {
        k += 1;
    }
    if k >= lines.len() {
        return None;
    }
    let first = lines[k].trim_start();
    let first = first
        .strip_prefix('r')
        .or_else(|| first.strip_prefix('R'))
        .unwrap_or(first);
    let delim = if first.starts_with("\"\"\"") {
        "\"\"\""
    } else if first.starts_with("'''") {
        "'''"
    } else {
        return None;
    };

    let after_open = &first[delim.len()..];
    // Single-line docstring: """text"""
    if let Some(end) = after_open.find(delim) {
        return Some(vec![after_open[..end].trim().to_string()]);
    }
    let head = after_open.trim().to_string();
    let mut body: Vec<String> = Vec::new();
    k += 1;
    while k < lines.len() {
        let line = lines[k];
        if let Some(end) = line.find(delim) {
            body.push(line[..end].to_string());
            break;
        }
        body.push(line.to_string());
        k += 1;
    }
    // An unterminated docstring gives what it has.
    let mut out = vec![head];
    out.extend(dedent(body));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rust(src: &str) -> Found {
        let mut found = Found::default();
        parse_rust_file(src, &mut found);
        found
    }

    fn python(src: &str) -> Found {
        let mut found = Found::default();
        parse_python_file(src, &mut found);
        found
    }

    #[test]
    fn rust_what_why_markers() {
        let out = rust(
            r#"
            #[task(id = "validate")]
            /// what: validates the incoming order
            /// why: downstream pricing assumes a clean order
            async fn validate(ctx: Context) -> Result<()> { Ok(()) }
        "#,
        )
        .tasks;
        let d = out.get("validate").expect("validate documented");
        assert_eq!(d.what.as_deref(), Some("validates the incoming order"));
        assert_eq!(
            d.why.as_deref(),
            Some("downstream pricing assumes a clean order")
        );
    }

    #[test]
    fn rust_plain_doc_becomes_what() {
        let out = rust(
            r#"
            #[task]
            /// Cleans the staging table before load.
            fn cleanup(ctx: Context) -> Result<()> { Ok(()) }
        "#,
        )
        .tasks;
        // No explicit id → falls back to fn name.
        let d = out.get("cleanup").expect("cleanup documented");
        assert_eq!(
            d.what.as_deref(),
            Some("Cleans the staging table before load.")
        );
        assert!(d.why.is_none());
    }

    #[test]
    fn rust_undocumented_task_absent() {
        let out = rust(
            r#"
            #[task(id = "bare")]
            fn bare(ctx: Context) -> Result<()> { Ok(()) }
        "#,
        )
        .tasks;
        assert!(
            !out.contains_key("bare"),
            "undocumented task contributes nothing"
        );
    }

    #[test]
    fn non_task_fn_ignored() {
        let found = rust(
            r#"
            /// just a helper
            fn helper() {}
        "#,
        );
        assert!(found.tasks.is_empty());
        assert!(found.nodes.is_empty());
    }

    /// CLOACINA-T-1531: the doc of the `#[workflow]` module is the workflow
    /// doc, as markdown, and the tasks inside the module have their docs.
    #[test]
    fn rust_workflow_doc_and_tasks_in_the_module() {
        let found = rust(
            r#"
            /// # Orders
            ///
            /// Loads the orders.
            ///
            /// ```mermaid
            /// graph LR
            ///   extract --> load
            /// ```
            #[workflow(name = "orders", description = "one line")]
            pub mod orders {
                use super::*;

                /// what: pulls the orders
                ///
                /// - from the shop
                /// - from the store
                /// why: the load needs them
                #[task]
                pub async fn extract(ctx: &mut Context<Value>) -> Result<(), TaskError> { Ok(()) }
            }
        "#,
        );
        assert_eq!(
            found.workflow_doc.as_deref(),
            Some("# Orders\n\nLoads the orders.\n\n```mermaid\ngraph LR\n  extract --> load\n```")
        );
        let extract = found.tasks.get("extract").expect("the task in the module");
        assert_eq!(
            extract.what.as_deref(),
            Some("pulls the orders\n\n- from the shop\n- from the store")
        );
        assert_eq!(extract.why.as_deref(), Some("the load needs them"));
    }

    /// CLOACINA-T-1531: the docs of a Rust graph module, a reactor and its
    /// accumulators.
    #[test]
    fn rust_graph_reactor_and_accumulator_docs() {
        let found = rust(
            r#"
            /// what: the order book
            /// why: the decision reads the spread
            #[passthrough_accumulator]
            fn orderbook(event: Book) -> Book { event }

            #[cloacina_macros::state_accumulator(capacity = 8)]
            fn history() -> VecDeque<u64> { VecDeque::new() }

            /// Fires on each book.
            #[cloacina_macros::reactor(name = "maker_rx", accumulators = [orderbook])]
            pub struct MakerReactor;

            /// Decides to trade.
            #[cloacina_macros::computation_graph(trigger = reactor("maker_rx"), graph = { decision(orderbook) })]
            pub mod market_maker {
                pub async fn decision(o: Option<&Book>) -> u8 { 0 }
            }
        "#,
        );
        assert_eq!(
            found.graph_docs.get("market_maker").map(String::as_str),
            Some("Decides to trade.")
        );
        let book = &found.nodes[&(GraphNodeKind::Accumulator, "orderbook".to_string())];
        assert_eq!(book.what.as_deref(), Some("the order book"));
        assert_eq!(book.why.as_deref(), Some("the decision reads the spread"));
        let reactor = &found.nodes[&(GraphNodeKind::Reactor, "maker_rx".to_string())];
        assert_eq!(reactor.what.as_deref(), Some("Fires on each book."));
        assert!(
            !found
                .nodes
                .contains_key(&(GraphNodeKind::Accumulator, "history".to_string())),
            "an accumulator with no doc has no entry"
        );
    }

    #[test]
    fn python_docstring_markers() {
        let src = "\
@cloaca.task(id=\"extract\")\n\
def extract(ctx):\n\
    \"\"\"\n\
    what: pulls rows from the source\n\
    why: the rest of the graph needs them staged\n\
    \"\"\"\n\
    return ctx\n";
        let out = python(src).tasks;
        let d = out.get("extract").expect("extract documented");
        assert_eq!(d.what.as_deref(), Some("pulls rows from the source"));
        assert_eq!(
            d.why.as_deref(),
            Some("the rest of the graph needs them staged")
        );
    }

    #[test]
    fn python_single_line_docstring_to_what() {
        let src = "\
@task\n\
def t(ctx):\n\
    \"\"\"summarize the batch\"\"\"\n\
    return ctx\n";
        let out = python(src).tasks;
        let d = out.get("t").expect("documented");
        assert_eq!(d.what.as_deref(), Some("summarize the batch"));
    }

    /// The `id` key is a whole word: `valid` in a dependency list is not it.
    #[test]
    fn python_task_id_is_a_whole_word() {
        let src = "\
@cloaca.task(dependencies=[\"valid\"], id=\"load\")\n\
def load_rows(ctx):\n\
    \"\"\"loads\"\"\"\n\
    return ctx\n";
        assert!(python(src).tasks.contains_key("load"));
    }

    /// CLOACINA-T-1531: the docstrings of a Python reactor class and of
    /// accumulators under stacked decorators, with the markdown kept.
    #[test]
    fn python_reactor_and_accumulator_docs() {
        let src = r#"
@cloaca.boundary_schema(bid=float, ask=float)
@cloaca.passthrough_accumulator
def py_alpha(event):
    """what: the quotes

    ```mermaid
    graph LR
      feed --> py_alpha
    ```

    why: the decision reads them
    """
    return event


@cloaca.state_accumulator(capacity=5)
def window(event):
    return event


@cloaca.reactor(
    name="alpha_rx",
    accumulators=["py_alpha"],
    mode="when_any",
)
class _Reactor:
    """Fires on each quote."""
"#;
        let found = python(src);
        let alpha = &found.nodes[&(GraphNodeKind::Accumulator, "py_alpha".to_string())];
        assert_eq!(
            alpha.what.as_deref(),
            Some("the quotes\n\n```mermaid\ngraph LR\n  feed --> py_alpha\n```")
        );
        assert_eq!(alpha.why.as_deref(), Some("the decision reads them"));
        let reactor = &found.nodes[&(GraphNodeKind::Reactor, "alpha_rx".to_string())];
        assert_eq!(reactor.what.as_deref(), Some("Fires on each quote."));
        assert_eq!(
            found.nodes.len(),
            2,
            "an accumulator with no doc has no entry"
        );
    }

    #[test]
    fn python_module_docstring_after_comments() {
        let src = "# a comment\n\n\"\"\"Orders.\n\n    Loads the orders.\n\"\"\"\nimport cloaca\n";
        assert_eq!(
            python_module_docstring(src).as_deref(),
            Some("Orders.\n\nLoads the orders.")
        );
        assert!(python_module_docstring("import cloaca\n").is_none());
    }

    /// The module docstring of the entry module is the workflow doc, or the
    /// graph doc of a graph package.
    #[test]
    fn python_entry_module_doc_goes_to_the_workflow_or_the_graph() {
        let dir = tempfile::TempDir::new().unwrap();
        let module = dir.path().join("workflow").join("pkg");
        std::fs::create_dir_all(&module).unwrap();
        std::fs::write(module.join("__init__.py"), "\"\"\"Not the entry.\"\"\"\n").unwrap();
        std::fs::write(module.join("tasks.py"), "\"\"\"The workflow.\"\"\"\n").unwrap();

        let workflow = parse_docs(
            dir.path(),
            &DocSource {
                language: "python",
                entry_module: Some("pkg.tasks"),
                graph_name: None,
            },
        );
        assert_eq!(
            workflow.package.workflow_doc.as_deref(),
            Some("The workflow.")
        );
        assert!(workflow.package.graph_docs.is_empty());

        let graph = parse_docs(
            dir.path(),
            &DocSource {
                language: "python",
                entry_module: Some("pkg"),
                graph_name: Some("g"),
            },
        );
        assert!(graph.package.workflow_doc.is_none());
        assert_eq!(
            graph.package.graph_docs.get("g").map(String::as_str),
            Some("Not the entry.")
        );
    }
}
