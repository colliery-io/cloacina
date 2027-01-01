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

//! The computation graphs in the source of a Python package, and which of
//! them the load drops (CLOACINA-T-1732).
//!
//! `cloacinactl` runs no Python, so it reads the text of the modules. It sees
//! each `ComputationGraphBuilder("name", ...)` whose name is a string. The
//! build imports the package and sees the others.

use std::path::{Path, PathBuf};

use cloacina_workflow_plugin::CloacinaMetadata;
use cloacina_workflow_plugin::manifest::dropped_graph_warning;

/// A graph that a module declares.
#[derive(Debug, PartialEq)]
struct Graph {
    name: String,
    has_reactor: bool,
}

/// The warning for each graph of the package that the load drops, with the
/// file that declares it.
pub(crate) fn dropped_graph_warnings(dir: &Path, meta: &CloacinaMetadata) -> Vec<String> {
    let mut files = Vec::new();
    python_files(&dir.join("workflow"), &mut files);
    files.sort();
    let mut graphs: Vec<(PathBuf, Graph)> = Vec::new();
    for file in files {
        let Ok(source) = std::fs::read_to_string(&file) else {
            continue;
        };
        let file = file.strip_prefix(dir).unwrap_or(&file).to_path_buf();
        graphs.extend(graphs_of(&source).into_iter().map(|g| (file.clone(), g)));
    }
    let loaded = meta.graph_name.as_deref();
    match loaded {
        Some(loaded) => {
            if let Some(runs) = graphs.iter().position(|(_, graph)| graph.name == loaded) {
                graphs.remove(runs);
            }
        }
        // A task runs a graph with no reactor.
        None => graphs.retain(|(_, graph)| graph.has_reactor),
    }
    graphs
        .iter()
        .map(|(file, graph)| {
            let warning = dropped_graph_warning(&graph.name, loaded);
            format!("{}: {warning}", file.display())
        })
        .collect()
}

/// The `.py` files in `dir` and in the folders below it.
pub(super) fn python_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            python_files(&path, files);
        } else if path.extension().is_some_and(|e| e == "py") {
            files.push(path);
        }
    }
}

/// A part of Python source: a word, the text of a string, or another character.
#[derive(Debug, PartialEq)]
pub(super) enum Token {
    Word(String),
    Text(String),
    Other(char),
}

/// Splits Python source. It leaves out the comments and the white space.
fn tokens(source: &str) -> Vec<Token> {
    tokens_at(source)
        .into_iter()
        .map(|(_, token)| token)
        .collect()
}

/// The parts of Python source, each one with its offset.
pub(super) fn tokens_at(source: &str) -> Vec<(usize, Token)> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(c) = rest.chars().next() {
        let at = source.len() - rest.len();
        if c == '#' {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
        } else if c == '"' || c == '\'' {
            let triple = c.to_string().repeat(3);
            let quote = if rest.starts_with(&triple) {
                triple
            } else {
                c.to_string()
            };
            let start = &rest[quote.len()..];
            let mut end = 0;
            while end < start.len() && !start[end..].starts_with(&quote) {
                let mut chars = start[end..].chars();
                let skipped = match chars.next() {
                    Some('\\') => 1 + chars.next().map_or(0, char::len_utf8),
                    other => other.map_or(1, char::len_utf8),
                };
                end += skipped;
            }
            out.push((at, Token::Text(start[..end].to_string())));
            rest = start.get(end + quote.len()..).unwrap_or("");
        } else if c.is_alphanumeric() || c == '_' {
            let end = rest
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            out.push((at, Token::Word(rest[..end].to_string())));
            rest = &rest[end..];
        } else {
            if !c.is_whitespace() {
                out.push((at, Token::Other(c)));
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// The graphs whose name is a string in the call.
fn graphs_of(source: &str) -> Vec<Graph> {
    let tokens = tokens(source);
    let mut graphs = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        if *token == Token::Word("ComputationGraphBuilder".to_string())
            && tokens.get(at + 1) == Some(&Token::Other('('))
        {
            graphs.extend(graph_of_call(&tokens[at + 2..]));
        }
    }
    graphs
}

/// Reads the arguments of a call, up to its closing parenthesis.
fn graph_of_call(tokens: &[Token]) -> Option<Graph> {
    let mut name = None;
    let mut has_reactor = false;
    let mut depth = 0;
    let mut start = 0;
    for (at, token) in tokens.iter().enumerate() {
        match token {
            Token::Other('(' | '[' | '{') => depth += 1,
            Token::Other(')' | ']' | '}') if depth > 0 => depth -= 1,
            Token::Other(',' | ')') if depth == 0 => {
                match &tokens[start..at] {
                    [Token::Text(text)] if start == 0 => name = Some(text.clone()),
                    [Token::Word(key), Token::Other('='), value @ ..] => match (&key[..], value) {
                        ("name", [Token::Text(text)]) => name = Some(text.clone()),
                        ("reactor", value) => {
                            has_reactor = *value != [Token::Word("None".to_string())];
                        }
                        _ => {}
                    },
                    _ => {}
                }
                if *token == Token::Other(')') {
                    return name.map(|name| Graph { name, has_reactor });
                }
                start = at + 1;
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(name: &str, has_reactor: bool) -> Graph {
        Graph {
            name: name.to_string(),
            has_reactor,
        }
    }

    #[test]
    fn the_graphs_of_a_module_are_read_from_its_text() {
        let source = r#"
"""The docs show ComputationGraphBuilder("in_docs", reactor=R)."""
# ComputationGraphBuilder("in_comment")
with cloaca.ComputationGraphBuilder(
    "prices",  # a comment, with a )
    graph={"a": {"inputs": ["x"], "next": ("b", 'it\'s )')}},
    reactor=Prices,
) as prices:
    pass
with ComputationGraphBuilder(graph={}, name='plain', reactor=None):
    pass
ComputationGraphBuilder(NAME, reactor=Prices)
ComputationGraphBuilder(f"{NAME}", reactor=Prices)
ComputationGraphBuilder("open
"#;
        assert_eq!(
            graphs_of(source),
            [graph("prices", true), graph("plain", false)]
        );
    }

    fn package(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().unwrap();
        for (path, text) in files {
            let path = dir.path().join("workflow").join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn meta(name: &str) -> CloacinaMetadata {
        toml::from_str(&format!("language = \"python\"\n{name}")).unwrap()
    }

    const TWO: &str = "ComputationGraphBuilder(\"first\", graph={}, reactor=R)\n\
                       ComputationGraphBuilder(\"second\", graph={})\n";

    #[test]
    fn a_graph_package_drops_each_graph_but_one() {
        let dir = package(&[("p/graph.py", TWO)]);
        let warnings = dropped_graph_warnings(dir.path(), &meta("graph_name = \"first\""));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        for text in ["workflow/p/graph.py", "'second'", "'first'", "graph_name"] {
            assert!(warnings[0].contains(text), "no {text}: {warnings:?}");
        }
        // The same name two times: one of the two is lost.
        let dir = package(&[("p/graph.py", TWO), ("p/more.py", TWO)]);
        let warnings = dropped_graph_warnings(dir.path(), &meta("graph_name = \"first\""));
        assert_eq!(warnings.len(), 3, "{warnings:?}");
    }

    #[test]
    fn a_workflow_package_drops_a_graph_with_a_reactor() {
        let dir = package(&[("p/tasks.py", "import cloaca\n"), ("p/graphs.py", TWO)]);
        let warnings = dropped_graph_warnings(dir.path(), &meta("workflow_name = \"p\""));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("'first'"), "{warnings:?}");
    }
}
