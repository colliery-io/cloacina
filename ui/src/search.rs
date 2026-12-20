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

//! The search palette (CLOACINA-T-1544): a field in the top bar, `/` and
//! Cmd-K (Ctrl-K), and a dialog that finds pages, workflows, executions,
//! triggers and graphs, and runs a workflow.
//!
//! What it searches, and where each kind comes from:
//!
//! - Pages: the destinations of the sidebar, with words for their tabs.
//! - Workflows: the list of workflows (workflow and package name, the
//!   one-line description, the task ids), and the page of each workflow (the
//!   workflow doc, and the description and doc of each task). The page is
//!   read once for each package version.
//! - Executions: asked of the server as the person types
//!   (CLOACINA-T-1575), when the typing stops for [`LOOKUP_DELAY`]. A word of
//!   [`MIN_ID_PREFIX`] or more hex digits asks for the executions whose id
//!   starts with it, any execution of the tenant. Else a query that names a
//!   workflow asks for the newest executions of the workflow that matches
//!   best. "All executions of X" opens Executions with the workflow filter,
//!   which the server applies.
//! - Triggers: the list of triggers, by name, workflow or cron expression.
//! - Graphs: the list of graphs (name, reactor, accumulators), and the page
//!   of each graph (the graph doc and the docs of its nodes). The page is
//!   read again when the graph changes: its nodes, or the package that holds
//!   its source.
//!
//! The palette reads the lists each time it opens.

use std::collections::HashMap;
use std::time::Duration;

use aurora_leptos::components::{IconSearch, Modal};
use cloacina_api_types::{
    ExecutionSummary, GraphStatus, ListExecutionsQuery, TriggerScheduleSummary, WorkflowDetail,
    WorkflowSummary,
};
use futures_util::StreamExt;
use leptos::prelude::*;
use leptos::wasm_bindgen::JsCast;
use leptos_router::hooks::use_navigate;

use crate::auth::{Auth, client_for, use_auth};
use crate::components::RunWorkflowModal;
use crate::nav::{
    execution_href, graph_href, trigger_href, trigger_label, workflow_href, workflow_label,
};
use crate::routes::health::HEALTH_PATH;
use crate::util::short_id;

/// The fewest hex digits that the palette asks the server for as an id
/// prefix.
pub const MIN_ID_PREFIX: usize = 3;
/// How long the typing stops before the palette asks for executions.
const LOOKUP_DELAY: Duration = Duration::from_millis(250);
/// The most results of one kind.
const GROUP_LIMIT: usize = 8;
/// The most run actions: "run" alone lists the workflows.
const RUN_LIMIT: usize = 50;
/// The most "All executions of X" results.
const WORKFLOW_EXECUTIONS_LIMIT: usize = 2;
/// The pages of workflows and graphs read at one time.
const DETAIL_REQUESTS: usize = 4;
/// The characters on each side of a match in a doc.
const SNIPPET_CONTEXT: usize = 32;

/// What the palette says when nothing matches.
pub const NO_MATCH_HINT: &str = "Try a workflow name, or the first characters of an execution id.";

// ---------------------------------------------------------------------------
// Matching and grouping
// ---------------------------------------------------------------------------

/// The kind of a result. The palette shows the groups in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Run,
    Page,
    Workflow,
    Execution,
    Trigger,
    Graph,
}

impl Kind {
    pub fn heading(self) -> &'static str {
        match self {
            Kind::Run => "Run",
            Kind::Page => "Pages",
            Kind::Workflow => "Workflows",
            Kind::Execution => "Executions",
            Kind::Trigger => "Triggers",
            Kind::Graph => "Graphs",
        }
    }
}

/// One result: a line with a title and a detail, and the page it opens. A
/// run result opens the run dialog of `(package, workflow)` instead; its
/// `href` is the workflow page, for a new tab.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub title: String,
    pub detail: String,
    pub href: String,
    pub run: Option<(String, String)>,
}

/// The results of one kind.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub kind: Kind,
    pub hits: Vec<Hit>,
}

/// A workflow, with the texts that the palette matches.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkflowRecord {
    pub package: String,
    pub workflow: String,
    pub description: Option<String>,
    pub tasks: Vec<String>,
    /// The workflow doc and the description and doc of each task. Empty
    /// until the workflow page is read.
    pub docs: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExecutionRecord {
    pub id: String,
    pub workflow: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TriggerRecord {
    pub id: String,
    /// What the pages call the trigger (`nav::trigger_label`).
    pub label: String,
    pub workflow: String,
    pub cron: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraphRecord {
    pub name: String,
    /// The reactor and the accumulators.
    pub nodes: Vec<String>,
    /// The graph doc and the doc of each node. Empty until the graph page is
    /// read.
    pub docs: Vec<String>,
}

/// What the palette searches.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sources {
    pub workflows: Vec<WorkflowRecord>,
    pub executions: Vec<ExecutionRecord>,
    pub triggers: Vec<TriggerRecord>,
    pub graphs: Vec<GraphRecord>,
}

/// A destination of the sidebar, with words for what it holds.
struct PageRecord {
    label: &'static str,
    href: &'static str,
    words: &'static str,
}

const PAGES: [PageRecord; 7] = [
    PageRecord {
        label: "Overview",
        href: "/",
        words: "home needs attention",
    },
    PageRecord {
        label: "Executions",
        href: "/executions",
        words: "history",
    },
    PageRecord {
        label: "Workflows",
        href: "/workflows",
        words: "packages upload",
    },
    PageRecord {
        label: "Triggers",
        href: "/triggers",
        words: "cron schedules",
    },
    PageRecord {
        label: "Graphs",
        href: "/graphs",
        words: "reactors accumulators",
    },
    PageRecord {
        label: "Health",
        href: HEALTH_PATH,
        words: "agents components status",
    },
    PageRecord {
        label: "Access",
        href: "/access",
        words: "api keys secrets accounts",
    },
];

/// `s` in lower case, one char for each char of `s`, so that an index in
/// the result is an index in `s`.
fn fold(s: &str) -> Vec<char> {
    s.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

fn find(hay: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// A text of a record that a word can match.
struct Field<'a> {
    text: &'a str,
    /// A match in a heavier field ranks first.
    weight: u32,
    /// Only the start of the text matches (an execution id).
    prefix: bool,
    /// A doc: a match shows the words around it.
    doc: bool,
}

impl<'a> Field<'a> {
    fn name(text: &'a str) -> Self {
        Self {
            text,
            weight: 4,
            prefix: false,
            doc: false,
        }
    }
    fn id(text: &'a str) -> Self {
        Self {
            prefix: true,
            ..Self::name(text)
        }
    }
    fn key(text: &'a str) -> Self {
        Self {
            weight: 2,
            ..Self::name(text)
        }
    }
    fn doc(text: &'a str) -> Self {
        Self {
            weight: 1,
            doc: true,
            ..Self::name(text)
        }
    }
}

/// A record that matched: its rank, and the words of a doc around the first
/// word that only a doc matched.
struct Match {
    score: u32,
    snippet: Option<String>,
}

/// The record matches when each word matches one of its fields. `whole` is
/// the query: the first field (the name) ranks higher when it is the query
/// or starts with it.
fn match_fields(fields: &[Field], words: &[Vec<char>], whole: &[char]) -> Option<Match> {
    let folded: Vec<Vec<char>> = fields.iter().map(|f| fold(f.text)).collect();
    let mut score = 0;
    let mut snippet = None;
    for word in words {
        let mut best: Option<usize> = None;
        for (i, field) in fields.iter().enumerate() {
            let hit = if field.prefix {
                folded[i].starts_with(word)
            } else {
                find(&folded[i], word).is_some()
            };
            if hit && best.is_none_or(|b| fields[b].weight < field.weight) {
                best = Some(i);
            }
        }
        let i = best?;
        score += fields[i].weight;
        if fields[i].doc && snippet.is_none() {
            snippet = Some(snippet_around(fields[i].text, &folded[i], word));
        }
    }
    if let Some(name) = folded.first() {
        if name.as_slice() == whole {
            score += 20;
        } else if name.starts_with(whole) {
            score += 10;
        }
    }
    Some(Match { score, snippet })
}

/// The words of `text` around `word`, on one line, with no markdown marks
/// (`#`, `*`, a backtick).
fn snippet_around(text: &str, folded: &[char], word: &[char]) -> String {
    let chars: Vec<char> = text.chars().collect();
    let at = find(folded, word).unwrap_or(0);
    // Whole words only.
    let mut start = at.saturating_sub(SNIPPET_CONTEXT);
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let mut end = (at + word.len() + SNIPPET_CONTEXT).min(chars.len());
    while end < chars.len() && !chars[end].is_whitespace() {
        end += 1;
    }
    let body: String = chars[start..end]
        .iter()
        .filter(|c| !matches!(c, '#' | '*' | '`'))
        .collect();
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "{}{body}{}",
        if start > 0 { "…" } else { "" },
        if end < chars.len() { "…" } else { "" }
    )
}

/// A record the palette can find.
trait Searchable {
    fn fields(&self) -> Vec<Field<'_>>;
    fn hit(&self, snippet: Option<String>) -> Hit;
}

impl Searchable for PageRecord {
    fn fields(&self) -> Vec<Field<'_>> {
        vec![Field::name(self.label), Field::key(self.words)]
    }
    fn hit(&self, _: Option<String>) -> Hit {
        Hit {
            title: self.label.to_string(),
            detail: self.href.to_string(),
            href: self.href.to_string(),
            run: None,
        }
    }
}

impl WorkflowRecord {
    fn search_fields(&self) -> Vec<Field<'_>> {
        let mut fields = vec![Field::name(&self.workflow), Field::name(&self.package)];
        fields.extend(self.description.as_deref().map(Field::key));
        fields.extend(self.tasks.iter().map(|t| Field::key(t)));
        fields.extend(self.docs.iter().map(|d| Field::doc(d)));
        fields
    }
}

impl Searchable for WorkflowRecord {
    fn fields(&self) -> Vec<Field<'_>> {
        self.search_fields()
    }
    fn hit(&self, snippet: Option<String>) -> Hit {
        Hit {
            title: workflow_label(&self.package, &self.workflow),
            detail: snippet.unwrap_or_else(|| self.description.clone().unwrap_or_default()),
            href: workflow_href(&self.package),
            run: None,
        }
    }
}

/// A workflow as a run action.
struct RunRecord<'a>(&'a WorkflowRecord);

impl Searchable for RunRecord<'_> {
    fn fields(&self) -> Vec<Field<'_>> {
        self.0.search_fields()
    }
    fn hit(&self, _: Option<String>) -> Hit {
        let w = self.0;
        Hit {
            title: format!("Run {}", w.workflow),
            detail: w.package.clone(),
            href: workflow_href(&w.package),
            run: Some((w.package.clone(), w.workflow.clone())),
        }
    }
}

/// The executions of a workflow, on the Executions page.
struct ExecutionsOf<'a>(&'a WorkflowRecord);

impl Searchable for ExecutionsOf<'_> {
    fn fields(&self) -> Vec<Field<'_>> {
        vec![Field::name(&self.0.workflow), Field::key(&self.0.package)]
    }
    fn hit(&self, _: Option<String>) -> Hit {
        Hit {
            title: format!("All executions of {}", self.0.workflow),
            detail: "Executions".to_string(),
            href: format!(
                "/executions?workflow={}",
                urlencoding::encode(&self.0.workflow)
            ),
            run: None,
        }
    }
}

impl Searchable for ExecutionRecord {
    fn fields(&self) -> Vec<Field<'_>> {
        vec![Field::id(&self.id), Field::key(&self.workflow)]
    }
    fn hit(&self, _: Option<String>) -> Hit {
        Hit {
            title: format!("{} · {}", short_id(&self.id), self.workflow),
            detail: self.status.to_lowercase(),
            href: execution_href(&self.id),
            run: None,
        }
    }
}

impl Searchable for TriggerRecord {
    fn fields(&self) -> Vec<Field<'_>> {
        let mut fields = vec![Field::name(&self.label), Field::key(&self.workflow)];
        fields.extend(self.cron.as_deref().map(Field::key));
        fields
    }
    fn hit(&self, _: Option<String>) -> Hit {
        let detail = match &self.cron {
            Some(cron) if !self.label.starts_with("cron ") => {
                format!("cron {cron} · {}", self.workflow)
            }
            _ => self.workflow.clone(),
        };
        Hit {
            title: self.label.clone(),
            detail,
            href: trigger_href(&self.id),
            run: None,
        }
    }
}

impl Searchable for GraphRecord {
    fn fields(&self) -> Vec<Field<'_>> {
        let mut fields = vec![Field::name(&self.name)];
        fields.extend(self.nodes.iter().map(|n| Field::key(n)));
        fields.extend(self.docs.iter().map(|d| Field::doc(d)));
        fields
    }
    fn hit(&self, snippet: Option<String>) -> Hit {
        Hit {
            title: self.name.clone(),
            detail: snippet.unwrap_or_else(|| self.nodes.join(", ")),
            href: graph_href(&self.name),
            run: None,
        }
    }
}

/// The records that match, best first; of two equal, the first in `items`.
fn ranked<T: Searchable>(
    items: &[T],
    words: &[Vec<char>],
    whole: &[char],
    limit: usize,
) -> Vec<Hit> {
    let mut found: Vec<(u32, usize, Hit)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let m = match_fields(&item.fields(), words, whole)?;
            Some((m.score, i, item.hit(m.snippet)))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found
        .into_iter()
        .take(limit)
        .map(|(_, _, hit)| hit)
        .collect()
}

/// The text after "run" when the query asks to run a workflow: "run" alone
/// or "run" and a space. `None` for any other query.
pub fn run_query(query: &str) -> Option<&str> {
    let q = query.trim_start();
    let head = q.get(..3)?;
    if !head.eq_ignore_ascii_case("run") {
        return None;
    }
    let rest = &q[3..];
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest.trim())
}

/// The words of a query, in lower case, and the query as one string.
fn words_of(query: &str) -> (Vec<Vec<char>>, Vec<char>) {
    let words: Vec<&str> = query.split_whitespace().collect();
    (
        words.iter().map(|w| fold(w)).collect(),
        fold(&words.join(" ")),
    )
}

/// The results of `query`, grouped by kind. An empty query gives the pages.
/// A query that starts with "run" also lists the workflows as run actions,
/// first.
pub fn search(sources: &Sources, query: &str) -> Vec<Group> {
    let (words, whole) = words_of(query);
    let mut groups = Vec::new();
    if let Some(rest) = run_query(query) {
        let (run_words, run_whole) = words_of(rest);
        let runs: Vec<RunRecord> = sources.workflows.iter().map(RunRecord).collect();
        groups.push(Group {
            kind: Kind::Run,
            hits: ranked(&runs, &run_words, &run_whole, RUN_LIMIT),
        });
    }
    if words.is_empty() {
        groups.push(Group {
            kind: Kind::Page,
            hits: PAGES.iter().map(|p| p.hit(None)).collect(),
        });
        return groups;
    }
    groups.push(Group {
        kind: Kind::Page,
        hits: ranked(&PAGES, &words, &whole, GROUP_LIMIT),
    });
    groups.push(Group {
        kind: Kind::Workflow,
        hits: ranked(&sources.workflows, &words, &whole, GROUP_LIMIT),
    });
    let of: Vec<ExecutionsOf> = sources.workflows.iter().map(ExecutionsOf).collect();
    let mut executions = ranked(&of, &words, &whole, WORKFLOW_EXECUTIONS_LIMIT);
    executions.extend(ranked(&sources.executions, &words, &whole, GROUP_LIMIT));
    groups.push(Group {
        kind: Kind::Execution,
        hits: executions,
    });
    groups.push(Group {
        kind: Kind::Trigger,
        hits: ranked(&sources.triggers, &words, &whole, GROUP_LIMIT),
    });
    groups.push(Group {
        kind: Kind::Graph,
        hits: ranked(&sources.graphs, &words, &whole, GROUP_LIMIT),
    });
    groups.retain(|g| !g.hits.is_empty());
    groups
}

/// What the palette asks the server for executions, for a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// The executions whose id starts with these characters, in lower case.
    IdPrefix(String),
    /// The newest executions of this workflow.
    Workflow(String),
}

impl Lookup {
    fn query(&self) -> ListExecutionsQuery {
        let (id_prefix, workflow) = match self {
            Lookup::IdPrefix(p) => (Some(p.clone()), None),
            Lookup::Workflow(w) => (None, Some(w.clone())),
        };
        ListExecutionsQuery {
            id_prefix,
            workflow,
            limit: Some(GROUP_LIMIT as i64),
            ..Default::default()
        }
    }
}

/// The lookup of executions for `query`: one word of [`MIN_ID_PREFIX`] or
/// more hex digits (dashes allowed) is an id prefix; else the workflow that
/// matches the query best, by name or package. `None` for a run query and for
/// a query that is neither.
pub fn lookup(sources: &Sources, query: &str) -> Option<Lookup> {
    if run_query(query).is_some() {
        return None;
    }
    let (words, whole) = words_of(query);
    if let [word] = words.as_slice() {
        let digits = word.iter().filter(|c| **c != '-').count();
        if digits >= MIN_ID_PREFIX && word.iter().all(|c| c.is_ascii_hexdigit() || *c == '-') {
            return Some(Lookup::IdPrefix(word.iter().collect()));
        }
    }
    if words.is_empty() {
        return None;
    }
    sources
        .workflows
        .iter()
        .filter_map(|w| {
            let m = match_fields(&ExecutionsOf(w).fields(), &words, &whole)?;
            Some((m.score, w))
        })
        // The first of two equal ones: `max_by_key` keeps the last.
        .rev()
        .max_by_key(|(score, _)| *score)
        .map(|(_, w)| Lookup::Workflow(w.workflow.clone()))
}

// ---------------------------------------------------------------------------
// Data
// ---------------------------------------------------------------------------

/// The docs read from the workflow and graph pages, for one connection.
#[derive(Default)]
struct DocCache {
    connection: String,
    /// By package: the key of the summary they were read for
    /// ([`version_key`]), and the docs.
    workflows: HashMap<String, (String, Vec<String>)>,
    /// By graph name.
    graphs: HashMap<String, GraphDocs>,
}

/// The docs of one graph, as read from its page.
struct GraphDocs {
    /// The package that holds the source of the graph, from its page.
    package: Option<String>,
    /// The key the docs were read for ([`graph_key`]).
    key: String,
    docs: Vec<String>,
}

/// The nodes of a graph, and the id and version of the package that holds its
/// source (`package` names it; `workflows` is the list of packages). The
/// graph list has no version of its own, so the docs are read again when one
/// of these changes. The fires, the health and the pause are not in the key:
/// they change while the graph stays the same.
fn graph_key(g: &GraphStatus, package: Option<&str>, workflows: &[WorkflowSummary]) -> String {
    let topology = g
        .topology
        .as_ref()
        .and_then(|t| serde_json::to_string(t).ok())
        .unwrap_or_default();
    let version = package
        .and_then(|p| workflows.iter().find(|w| w.package_name == p))
        .map(|w| format!("{}@{}", w.id, w.version))
        .unwrap_or_default();
    format!(
        "{}|{}|{}|{}|{}|{}",
        g.reactor.as_deref().unwrap_or_default(),
        g.accumulators.join(","),
        g.reaction_mode.as_deref().unwrap_or_default(),
        g.input_strategy.as_deref().unwrap_or_default(),
        topology,
        version,
    )
}

/// Whether the cache holds the docs of `g` for the graph as the lists give it.
fn graph_current(cache: &DocCache, g: &GraphStatus, workflows: &[WorkflowSummary]) -> bool {
    cache
        .graphs
        .get(&g.name)
        .is_some_and(|c| c.key == graph_key(g, c.package.as_deref(), workflows))
}

/// The package id, the version and the tasks of a workflow. The docs are read
/// again when one of them changes. The tasks are in the key because a Python
/// package has no tasks, and so no task docs, until the reconciler loads it:
/// a page read before that has the workflow doc only.
fn version_key(w: &WorkflowSummary) -> String {
    format!("{}@{}@{}", w.id, w.version, w.tasks.join(","))
}

/// The workflow doc, and the description and doc of each task.
fn workflow_docs(d: &WorkflowDetail) -> Vec<String> {
    let mut docs: Vec<String> = d.workflow_doc.iter().cloned().collect();
    for task in &d.task_graph {
        docs.extend(
            [&task.description, &task.doc_what, &task.doc_why]
                .into_iter()
                .flatten()
                .cloned(),
        );
    }
    docs
}

/// The graph doc, and the doc of each reactor and accumulator.
fn graph_docs(g: &GraphStatus) -> Vec<String> {
    let mut docs: Vec<String> = g.graph_doc.iter().cloned().collect();
    for node in &g.node_docs {
        docs.extend(
            [&node.doc_what, &node.doc_why]
                .into_iter()
                .flatten()
                .cloned(),
        );
    }
    docs
}

/// The lists, as read, and the docs of the cache.
#[derive(Default)]
struct Lists {
    workflows: Vec<WorkflowSummary>,
    triggers: Vec<TriggerScheduleSummary>,
    graphs: Vec<GraphStatus>,
}

fn sources_of(lists: &Lists, cache: &DocCache) -> Sources {
    Sources {
        workflows: lists
            .workflows
            .iter()
            .map(|w| WorkflowRecord {
                package: w.package_name.clone(),
                workflow: w.workflow_name.clone(),
                description: w.description.clone(),
                tasks: w.tasks.clone(),
                docs: cache
                    .workflows
                    .get(&w.package_name)
                    .filter(|(key, _)| *key == version_key(w))
                    .map(|(_, docs)| docs.clone())
                    .unwrap_or_default(),
            })
            .collect(),
        // The executions come from the lookup, not from the lists.
        executions: Vec::new(),
        triggers: lists
            .triggers
            .iter()
            .map(|t| TriggerRecord {
                id: t.id.clone(),
                label: trigger_label(
                    t.trigger_name.as_deref(),
                    t.cron_expression.as_deref(),
                    &t.workflow_name,
                ),
                workflow: t.workflow_name.clone(),
                cron: t.cron_expression.clone(),
            })
            .collect(),
        graphs: lists
            .graphs
            .iter()
            .map(|g| GraphRecord {
                name: g.name.clone(),
                nodes: g.reactor.iter().chain(&g.accumulators).cloned().collect(),
                docs: cache
                    .graphs
                    .get(&g.name)
                    .filter(|_| graph_current(cache, g, &lists.workflows))
                    .map(|c| c.docs.clone())
                    .unwrap_or_default(),
            })
            .collect(),
    }
}

/// Puts the lists in `data`, and keeps the executions of the lookup.
fn set_lists(data: RwSignal<Sources>, lists: Sources) {
    data.update(|d| {
        let executions = std::mem::take(&mut d.executions);
        *d = Sources {
            executions,
            ..lists
        };
    });
}

/// The executions of a lookup, as the palette searches them.
fn execution_records(rows: Vec<ExecutionSummary>) -> Vec<ExecutionRecord> {
    rows.into_iter()
        .map(|e| ExecutionRecord {
            id: e.id,
            workflow: e.workflow_name,
            status: e.status,
        })
        .collect()
}

/// Reads the lists, then the pages of the workflows and graphs whose docs
/// the cache does not hold, and puts the result in `data`.
fn load(
    auth: Auth,
    data: RwSignal<Sources>,
    loading: RwSignal<bool>,
    cache: StoredValue<DocCache>,
) {
    let Some(conn) = auth.connection() else {
        return;
    };
    let Ok(client) = client_for(&conn) else {
        return;
    };
    let connection = format!("{}|{}|{}", conn.server_url, conn.tenant, conn.label);
    loading.set(true);
    leptos::task::spawn_local(async move {
        let (workflows, triggers, graphs) = futures_util::join!(
            client.list_workflows(None),
            client.list_triggers(Some(200), Some(0), None),
            client.list_graphs(),
        );
        let lists = Lists {
            workflows: workflows.map(|r| r.items).unwrap_or_default(),
            triggers: triggers.map(|r| r.items).unwrap_or_default(),
            graphs: graphs.map(|r| r.items).unwrap_or_default(),
        };
        cache.update_value(|c| {
            if c.connection != connection {
                *c = DocCache {
                    connection: connection.clone(),
                    ..Default::default()
                };
            }
        });
        set_lists(data, cache.with_value(|c| sources_of(&lists, c)));

        // The docs: one request for each package version and each graph
        // that the cache does not hold.
        let missing_workflows: Vec<(String, String)> = cache.with_value(|c| {
            lists
                .workflows
                .iter()
                .filter(|w| {
                    c.workflows
                        .get(&w.package_name)
                        .is_none_or(|(key, _)| *key != version_key(w))
                })
                .map(|w| (w.package_name.clone(), version_key(w)))
                .collect()
        });
        let missing_graphs: Vec<String> = cache.with_value(|c| {
            lists
                .graphs
                .iter()
                .filter(|g| !graph_current(c, g, &lists.workflows))
                .map(|g| g.name.clone())
                .collect()
        });
        if !missing_workflows.is_empty() || !missing_graphs.is_empty() {
            let workflow_pages: Vec<_> = futures_util::stream::iter(missing_workflows)
                .map(|(package, key)| {
                    let client = client.clone();
                    async move {
                        let docs = client.get_workflow(&package, None).await.ok();
                        (package, key, docs.map(|d| workflow_docs(&d)))
                    }
                })
                .buffer_unordered(DETAIL_REQUESTS)
                .collect()
                .await;
            let graph_pages: Vec<_> = futures_util::stream::iter(missing_graphs)
                .map(|name| {
                    let client = client.clone();
                    async move {
                        let page = client.get_graph(&name).await.ok();
                        (name, page)
                    }
                })
                .buffer_unordered(DETAIL_REQUESTS)
                .collect()
                .await;
            cache.update_value(|c| {
                if c.connection != connection {
                    return;
                }
                for (package, key, docs) in workflow_pages {
                    if let Some(docs) = docs {
                        c.workflows.insert(package, (key, docs));
                    }
                }
                for (name, page) in graph_pages {
                    // The key of the graph as the list gives it.
                    let (Some(page), Some(listed)) =
                        (page, lists.graphs.iter().find(|g| g.name == name))
                    else {
                        continue;
                    };
                    let package = page.source_package.clone();
                    let key = graph_key(listed, package.as_deref(), &lists.workflows);
                    c.graphs.insert(
                        name,
                        GraphDocs {
                            package,
                            key,
                            docs: graph_docs(&page),
                        },
                    );
                }
            });
            set_lists(data, cache.with_value(|c| sources_of(&lists, c)));
        }
        loading.set(false);
    });
}

// ---------------------------------------------------------------------------
// The control and the palette
// ---------------------------------------------------------------------------

/// True on a Mac: the shortcut is Cmd-K there, Ctrl-K elsewhere.
fn is_mac() -> bool {
    window()
        .navigator()
        .platform()
        .map(|p| p.starts_with("Mac"))
        .unwrap_or(false)
}

/// True when the key goes to a field: `/` is then a character, not the
/// shortcut.
fn typing_in_field(ev: &web_sys::KeyboardEvent) -> bool {
    let Some(el) = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlElement>().ok())
    else {
        return false;
    };
    matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT") || el.is_content_editable()
}

/// True while another dialog is open: the shortcuts do not open the palette
/// over it.
fn dialog_open() -> bool {
    document()
        .query_selector("[aria-modal=\"true\"]")
        .ok()
        .flatten()
        .is_some()
}

/// The search control of the top bar: a field that opens the palette, and
/// the shortcuts `/` and Cmd-K (Ctrl-K) on any page.
#[component]
pub fn SearchControl() -> impl IntoView {
    let auth = use_auth();
    let open = RwSignal::new(false);
    let run_open = RwSignal::new(false);
    let run_target = RwSignal::new(None::<(String, String)>);
    let data = RwSignal::new(Sources::default());
    let loading = RwSignal::new(false);
    let cache = StoredValue::new(DocCache::default());
    let shortcut = if is_mac() { "⌘K" } else { "Ctrl K" };

    let keys = window_event_listener(leptos::ev::keydown, move |ev| {
        if ev.default_prevented() || ev.alt_key() {
            return;
        }
        let command = ev.meta_key() || ev.ctrl_key();
        let key = ev.key();
        let wants = if command {
            key.eq_ignore_ascii_case("k")
        } else {
            key == "/" && !typing_in_field(&ev)
        };
        if !wants {
            return;
        }
        if open.get_untracked() {
            // Cmd-K in the palette: no browser shortcut.
            if command {
                ev.prevent_default();
            }
            return;
        }
        if dialog_open() {
            return;
        }
        ev.prevent_default();
        open.set(true);
    });
    on_cleanup(move || keys.remove());

    // Each opening reads the lists again.
    Effect::new(move |was_open: Option<bool>| {
        let is_open = open.get();
        if is_open && was_open != Some(true) {
            untrack(|| load(auth, data, loading, cache));
        }
        is_open
    });

    let on_run = Callback::new(move |target: (String, String)| {
        run_target.set(Some(target));
        // After the palette has closed and given focus back, so the run
        // dialog gives it back to the same place.
        set_timeout(move || run_open.set(true), Duration::ZERO);
    });

    view! {
        <button
            type="button"
            class="app-search"
            data-testid="search-control"
            aria-label="Search or run a workflow"
            aria-keyshortcuts="/ Meta+K Control+K"
            title=format!("Search or run a workflow (/ or {shortcut})")
            on:click=move |_| open.set(true)
        >
            <IconSearch size=14 />
            <span class="app-search__label">"Search or run a workflow"</span>
            <span class="app-search__keys" aria-hidden="true">
                <kbd class="app-kbd">"/"</kbd>
                <kbd class="app-kbd">{shortcut}</kbd>
            </span>
        </button>
        <Modal open=open title="Search" size="lg">
            <Palette open=open data=data loading=loading on_run=on_run />
        </Modal>
        <RunWorkflowModal open=run_open target=run_target />
    }
}

/// The id of the result at `index`, for `aria-activedescendant`.
fn option_id(index: usize) -> String {
    format!("app-palette-option-{index}")
}

/// The field and the grouped results. A fresh one mounts on each opening,
/// so the query starts empty.
#[component]
fn Palette(
    open: RwSignal<bool>,
    data: RwSignal<Sources>,
    loading: RwSignal<bool>,
    on_run: Callback<(String, String)>,
) -> impl IntoView {
    let auth = use_auth();
    let navigate = StoredValue::new(use_navigate());
    let query = RwSignal::new(String::new());
    let active = RwSignal::new(0usize);
    let groups = Memo::new(move |_| data.with(|d| search(d, &query.get())));

    // The executions of the query, asked of the server when the typing
    // stops. Only the answer to the last lookup is kept.
    let wanted = Memo::new(move |_| data.with(|d| lookup(d, &query.get())));
    let looking = RwSignal::new(false);
    let asked = StoredValue::new(0u64);
    Effect::new(move |_| {
        let wanted = wanted.get();
        let n = asked.get_value() + 1;
        asked.set_value(n);
        let Some(wanted) = wanted else {
            looking.set(false);
            data.update(|d| d.executions.clear());
            return;
        };
        looking.set(true);
        set_timeout(
            move || {
                if asked.try_get_value() != Some(n) {
                    return;
                }
                let Some(client) = auth.connection().and_then(|c| client_for(&c).ok()) else {
                    looking.set(false);
                    return;
                };
                leptos::task::spawn_local(async move {
                    let found = client.list_executions(&wanted.query(), None).await;
                    if asked.try_get_value() != Some(n) {
                        return;
                    }
                    let rows = found.map(|r| r.items).unwrap_or_default();
                    data.update(|d| d.executions = execution_records(rows));
                    looking.set(false);
                });
            },
            LOOKUP_DELAY,
        );
    });
    let hits = Memo::new(move |_| {
        groups.with(|gs| {
            gs.iter()
                .flat_map(|g| g.hits.iter().cloned())
                .collect::<Vec<_>>()
        })
    });

    // `new_tab`: Cmd-Enter. A run opens its dialog either way.
    let choose = move |hit: Hit, new_tab: bool| {
        if let Some(target) = hit.run {
            open.set(false);
            on_run.run(target);
        } else if new_tab {
            let _ = window().open_with_url_and_target(&hit.href, "_blank");
        } else {
            open.set(false);
            navigate.with_value(|n| n(&hit.href, Default::default()));
        }
    };

    // Keep the active result in view.
    Effect::new(move |_| {
        let id = option_id(active.get());
        if let Some(el) = document().get_element_by_id(&id) {
            let options = web_sys::ScrollIntoViewOptions::new();
            options.set_block(web_sys::ScrollLogicalPosition::Nearest);
            el.scroll_into_view_with_scroll_into_view_options(&options);
        }
    });

    let on_keydown = move |ev: web_sys::KeyboardEvent| {
        let count = hits.with_untracked(|h| h.len());
        match ev.key().as_str() {
            "ArrowDown" | "ArrowUp" if count > 0 => {
                ev.prevent_default();
                let a = active.get_untracked().min(count - 1);
                active.set(if ev.key() == "ArrowDown" {
                    (a + 1) % count
                } else {
                    (a + count - 1) % count
                });
            }
            "Enter" => {
                ev.prevent_default();
                if let Some(hit) = hits.with_untracked(|h| h.get(active.get_untracked()).cloned()) {
                    choose(hit, ev.meta_key() || ev.ctrl_key());
                }
            }
            _ => {}
        }
    };

    let results = move || {
        let mut index = 0;
        groups
            .get()
            .into_iter()
            .map(|group| {
                let heading_id = format!("app-palette-group-{:?}", group.kind);
                let labelled_by = heading_id.clone();
                let options = group
                    .hits
                    .into_iter()
                    .map(|hit| {
                        let i = index;
                        index += 1;
                        let href = hit.href.clone();
                        let title = hit.title.clone();
                        let detail = hit.detail.clone();
                        view! {
                            <a
                                id=option_id(i)
                                class="app-palette__option"
                                class:app-palette__option--active=move || active.get() == i
                                role="option"
                                aria-selected=move || if active.get() == i { "true" } else { "false" }
                                href=href
                                on:mousemove=move |_| {
                                    if active.get_untracked() != i {
                                        active.set(i);
                                    }
                                }
                                on:click=move |ev: web_sys::MouseEvent| {
                                    // A Cmd-click, Ctrl-click or Shift-click of
                                    // a link is the browser's: a new tab or
                                    // window.
                                    if ev.meta_key() || ev.ctrl_key() || ev.shift_key() {
                                        return;
                                    }
                                    ev.prevent_default();
                                    choose(hit.clone(), false);
                                }
                            >
                                <span class="app-palette__title">{title}</span>
                                <span class="app-palette__detail">{detail}</span>
                            </a>
                        }
                    })
                    .collect_view();
                view! {
                    <div class="app-palette__group" role="group" aria-labelledby=labelled_by>
                        <div class="app-palette__heading" id=heading_id role="presentation">
                            {group.kind.heading()}
                        </div>
                        {options}
                    </div>
                }
            })
            .collect_view()
    };

    let status = move || {
        let q = query.get();
        if q.trim().is_empty() || !hits.with(|h| h.is_empty()) {
            return None;
        }
        Some(if loading.get() || looking.get() {
            view! { <div class="app-palette__status">"Searching…"</div> }.into_any()
        } else {
            view! {
                <div class="app-palette__status" data-testid="search-no-match">
                    <div>{format!("No matches for “{}”.", q.trim())}</div>
                    <div class="app-palette__hint">{NO_MATCH_HINT}</div>
                </div>
            }
            .into_any()
        })
    };

    view! {
        <div class="app-palette">
            <input
                class="cl-input app-palette__input"
                type="text"
                role="combobox"
                aria-label="Search"
                aria-expanded="true"
                aria-controls="app-palette-list"
                aria-autocomplete="list"
                aria-activedescendant=move || {
                    (!hits.with(|h| h.is_empty())).then(|| option_id(active.get()))
                }
                autocomplete="off"
                spellcheck="false"
                placeholder="Search or run a workflow"
                data-autofocus=""
                prop:value=move || query.get()
                on:input=move |ev| {
                    query.set(event_target_value(&ev));
                    active.set(0);
                }
                on:keydown=on_keydown
            />
            <div class="app-palette__list" id="app-palette-list" role="listbox" aria-label="Results">
                {results}
            </div>
            {status}
            <div class="app-palette__keys" aria-hidden="true">
                "↑ ↓ to move · Enter to open · Cmd-Enter in a new tab · “run” to run a workflow"
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_docs_are_read_again_when_the_tasks_of_a_workflow_change() {
        // A Python package has no tasks until the reconciler loads it; the
        // page read before that has no task docs.
        let summary = |tasks: &[&str]| -> WorkflowSummary {
            serde_json::from_value(serde_json::json!({
                "id": "p1", "package_name": "demo-py-workflow",
                "workflow_name": "demo_py_workflow", "version": "0.1.0",
                "description": null, "tasks": tasks, "created_at": "",
            }))
            .unwrap()
        };
        assert_ne!(
            version_key(&summary(&[])),
            version_key(&summary(&["prepare"]))
        );
        assert_eq!(
            version_key(&summary(&["prepare"])),
            version_key(&summary(&["prepare"]))
        );
    }

    #[test]
    fn the_docs_of_a_graph_are_read_again_when_the_graph_changes() {
        let graph = |accumulators: &[&str], fires: u64, health: &str| -> GraphStatus {
            serde_json::from_value(serde_json::json!({
                "name": "docs_graph", "health": {"state": health},
                "accumulators": accumulators, "paused": false,
                "reactor": "docs_reactor", "reaction_mode": "when_any",
                "input_strategy": "latest", "fires": fires,
            }))
            .unwrap()
        };
        let package = |id: &str, version: &str| -> WorkflowSummary {
            serde_json::from_value(serde_json::json!({
                "id": id, "package_name": "docs-graph-pkg",
                "workflow_name": "docs-graph-pkg", "version": version,
                "description": null, "tasks": [], "created_at": "",
            }))
            .unwrap()
        };
        let pkg = Some("docs-graph-pkg");
        let v1 = [package("p1", "0.1.0")];
        let key = graph_key(&graph(&["prices"], 0, "running"), pkg, &v1);

        // Fires, health and pause change while the graph stays the same.
        assert_eq!(graph_key(&graph(&["prices"], 42, "stopped"), pkg, &v1), key);
        // A new version of its package, or a new upload of the same version.
        assert_ne!(
            graph_key(
                &graph(&["prices"], 0, "running"),
                pkg,
                &[package("p2", "0.2.0")]
            ),
            key
        );
        assert_ne!(
            graph_key(
                &graph(&["prices"], 0, "running"),
                pkg,
                &[package("p3", "0.1.0")]
            ),
            key
        );
        // Another node.
        assert_ne!(
            graph_key(&graph(&["prices", "orders"], 0, "running"), pkg, &v1),
            key
        );
        // With no package known, the nodes are the key.
        assert_eq!(
            graph_key(&graph(&["prices"], 0, "running"), None, &v1),
            graph_key(&graph(&["prices"], 0, "running"), None, &[])
        );

        // The cache holds the docs only for the key they were read for.
        let mut cache = DocCache::default();
        cache.graphs.insert(
            "docs_graph".into(),
            GraphDocs {
                package: pkg.map(String::from),
                key,
                docs: vec!["history".into()],
            },
        );
        assert!(graph_current(
            &cache,
            &graph(&["prices"], 7, "running"),
            &v1
        ));
        assert!(!graph_current(
            &cache,
            &graph(&["prices"], 7, "running"),
            &[package("p2", "0.2.0")]
        ));
    }

    fn sources() -> Sources {
        Sources {
            workflows: vec![
                WorkflowRecord {
                    package: "demo-slow-rust".into(),
                    workflow: "demo_slow_workflow".into(),
                    description: Some("Six slow steps".into()),
                    tasks: vec!["step_one".into()],
                    docs: vec![],
                },
                WorkflowRecord {
                    package: "docs-rust".into(),
                    workflow: "docs_workflow".into(),
                    description: None,
                    tasks: vec!["extract".into(), "load".into()],
                    docs: vec![
                        "# Docs workflow\n\nExtracts a batch, then loads it.".into(),
                        "Loads the staged batch into the warehouse.".into(),
                    ],
                },
            ],
            executions: vec![
                ExecutionRecord {
                    id: "0a1b2c3d-4e5f-6789-abcd-ef0123456789".into(),
                    workflow: "demo_slow_workflow".into(),
                    status: "Completed".into(),
                },
                ExecutionRecord {
                    id: "9f8e7d6c-4e5f-6789-abcd-ef0123456789".into(),
                    workflow: "docs_workflow".into(),
                    status: "Failed".into(),
                },
            ],
            triggers: vec![TriggerRecord {
                id: "11111111-2222-3333-4444-555555555555".into(),
                label: "cron 0 2 * * *".into(),
                workflow: "demo_slow_workflow".into(),
                cron: Some("0 2 * * *".into()),
            }],
            graphs: vec![GraphRecord {
                name: "docs_graph".into(),
                nodes: vec!["docs_reactor".into(), "history".into()],
                docs: vec!["# Doubler\n\nDoubles each reading of alpha.".into()],
            }],
        }
    }

    fn kinds(groups: &[Group]) -> Vec<Kind> {
        groups.iter().map(|g| g.kind).collect()
    }

    fn titles(groups: &[Group], kind: Kind) -> Vec<String> {
        groups
            .iter()
            .find(|g| g.kind == kind)
            .map(|g| g.hits.iter().map(|h| h.title.clone()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn an_empty_query_gives_the_pages() {
        let groups = search(&sources(), "  ");
        assert_eq!(kinds(&groups), [Kind::Page]);
        assert_eq!(
            titles(&groups, Kind::Page),
            [
                "Overview",
                "Executions",
                "Workflows",
                "Triggers",
                "Graphs",
                "Health",
                "Access"
            ]
        );
        assert_eq!(groups[0].hits[5].href, "/platform/health");
    }

    #[test]
    fn a_page_is_found_by_its_name_or_by_what_it_holds() {
        let groups = search(&sources(), "secrets");
        assert_eq!(titles(&groups, Kind::Page), ["Access"]);
        let groups = search(&sources(), "TRIG");
        assert_eq!(titles(&groups, Kind::Page), ["Triggers"]);
    }

    #[test]
    fn a_workflow_is_found_by_its_name_or_package_and_links_its_page() {
        let groups = search(&sources(), "slow");
        let workflows = &groups
            .iter()
            .find(|g| g.kind == Kind::Workflow)
            .unwrap()
            .hits;
        assert_eq!(workflows.len(), 1);
        assert_eq!(workflows[0].title, "demo-slow-rust / demo_slow_workflow");
        assert_eq!(workflows[0].detail, "Six slow steps");
        assert_eq!(workflows[0].href, "/workflows/demo-slow-rust");
        assert_eq!(workflows[0].run, None);
    }

    #[test]
    fn a_word_of_a_doc_finds_the_workflow_and_shows_the_words_around_it() {
        let groups = search(&sources(), "warehouse");
        assert_eq!(kinds(&groups), [Kind::Workflow]);
        let hit = &groups[0].hits[0];
        assert_eq!(hit.title, "docs-rust / docs_workflow");
        assert_eq!(hit.detail, "Loads the staged batch into the warehouse.");
        // A long doc is cut around the word, on one line.
        let groups = search(&sources(), "extracts");
        assert_eq!(
            groups[0].hits[0].detail,
            "Docs workflow Extracts a batch, then loads it."
        );
    }

    #[test]
    fn a_snippet_is_cut_around_the_match_at_whole_words() {
        let text = format!("{}needle{}", "alpha ".repeat(10), " omega".repeat(10));
        let s = snippet_around(&text, &fold(&text), &fold("needle"));
        assert!(s.starts_with("…alpha") && s.ends_with("omega…"), "{s}");
        assert!(s.contains("needle"));
        assert!(s.chars().count() < text.chars().count());
    }

    #[test]
    fn each_word_must_match() {
        let groups = search(&sources(), "slow warehouse");
        assert!(groups.is_empty());
        let groups = search(&sources(), "docs batch");
        assert_eq!(
            titles(&groups, Kind::Workflow),
            ["docs-rust / docs_workflow"]
        );
    }

    #[test]
    fn a_name_match_ranks_before_a_doc_match() {
        let mut s = sources();
        s.workflows[0].docs = vec!["Not the docs workflow.".into()];
        let groups = search(&s, "docs");
        assert_eq!(
            titles(&groups, Kind::Workflow),
            [
                "docs-rust / docs_workflow",
                "demo-slow-rust / demo_slow_workflow"
            ]
        );
    }

    #[test]
    fn an_execution_is_found_by_the_start_of_its_id_only() {
        let groups = search(&sources(), "0A1B2");
        assert_eq!(kinds(&groups), [Kind::Execution]);
        let hit = &groups[0].hits[0];
        assert_eq!(hit.title, "0a1b2c3d · demo_slow_workflow");
        assert_eq!(hit.detail, "completed");
        assert_eq!(hit.href, "/executions/0a1b2c3d-4e5f-6789-abcd-ef0123456789");
        // The middle of an id is not a match.
        assert!(search(&sources(), "4e5f").is_empty());
    }

    #[test]
    fn hex_digits_ask_the_server_for_an_id_prefix() {
        let s = sources();
        assert_eq!(
            lookup(&s, " 0A1B "),
            Some(Lookup::IdPrefix("0a1b".to_string()))
        );
        assert_eq!(
            lookup(&s, "0a1b2c3d-4e"),
            Some(Lookup::IdPrefix("0a1b2c3d-4e".to_string()))
        );
        let q = Lookup::IdPrefix("0a1b".to_string()).query();
        assert_eq!(q.id_prefix.as_deref(), Some("0a1b"));
        assert_eq!(q.workflow, None);
        assert_eq!(q.limit, Some(GROUP_LIMIT as i64));
        // Too short, or two words, or not hex: no id prefix.
        assert_eq!(lookup(&s, "0a"), None);
        assert_eq!(lookup(&s, "0a-"), None);
        assert_eq!(lookup(&s, "0a1b 2c3d"), None);
        assert_eq!(lookup(&s, ""), None);
    }

    #[test]
    fn a_workflow_name_asks_the_server_for_its_newest_executions() {
        let s = sources();
        assert_eq!(
            lookup(&s, "slow"),
            Some(Lookup::Workflow("demo_slow_workflow".to_string()))
        );
        assert_eq!(
            lookup(&s, "docs-rust"),
            Some(Lookup::Workflow("docs_workflow".to_string()))
        );
        // Both match "workflow": the first of the list.
        assert_eq!(
            lookup(&s, "workflow"),
            Some(Lookup::Workflow("demo_slow_workflow".to_string()))
        );
        let q = Lookup::Workflow("docs_workflow".to_string()).query();
        assert_eq!(q.workflow.as_deref(), Some("docs_workflow"));
        assert_eq!(q.id_prefix, None);
        // No workflow matches, and a run query asks for nothing.
        assert_eq!(lookup(&s, "warehouse"), None);
        assert_eq!(lookup(&s, "run docs"), None);
    }

    #[test]
    fn an_execution_is_found_by_its_workflow_with_all_executions_of_it_first() {
        let groups = search(&sources(), "docs_workflow");
        let hits = &groups
            .iter()
            .find(|g| g.kind == Kind::Execution)
            .unwrap()
            .hits;
        assert_eq!(hits[0].title, "All executions of docs_workflow");
        assert_eq!(hits[0].href, "/executions?workflow=docs_workflow");
        assert_eq!(hits[1].title, "9f8e7d6c · docs_workflow");
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn a_trigger_is_found_by_name_workflow_or_cron_and_opens_by_id() {
        for query in ["cron", "0 2 *", "demo_slow"] {
            let groups = search(&sources(), query);
            assert_eq!(
                titles(&groups, Kind::Trigger),
                ["cron 0 2 * * *"],
                "{query}"
            );
        }
        let groups = search(&sources(), "0 2 *");
        let hit = &groups
            .iter()
            .find(|g| g.kind == Kind::Trigger)
            .unwrap()
            .hits[0];
        assert_eq!(hit.href, "/triggers/11111111-2222-3333-4444-555555555555");
        assert_eq!(hit.detail, "demo_slow_workflow");
    }

    #[test]
    fn a_named_trigger_shows_its_cron() {
        let t = TriggerRecord {
            id: "x".into(),
            label: "nightly".into(),
            workflow: "wf".into(),
            cron: Some("0 2 * * *".into()),
        };
        assert_eq!(t.hit(None).detail, "cron 0 2 * * * · wf");
    }

    #[test]
    fn a_graph_is_found_by_name_node_or_doc() {
        for query in ["docs_graph", "history", "doubles"] {
            let groups = search(&sources(), query);
            assert_eq!(titles(&groups, Kind::Graph), ["docs_graph"], "{query}");
        }
        let groups = search(&sources(), "doubles");
        let hit = &groups.iter().find(|g| g.kind == Kind::Graph).unwrap().hits[0];
        assert_eq!(hit.href, "/graphs/docs_graph");
        assert_eq!(hit.detail, "Doubler Doubles each reading of alpha.");
        let groups = search(&sources(), "docs_graph");
        assert_eq!(
            groups.iter().find(|g| g.kind == Kind::Graph).unwrap().hits[0].detail,
            "docs_reactor, history"
        );
    }

    #[test]
    fn run_lists_the_workflows_as_run_actions_first() {
        let groups = search(&sources(), "run");
        assert_eq!(groups[0].kind, Kind::Run);
        assert_eq!(
            titles(&groups, Kind::Run),
            ["Run demo_slow_workflow", "Run docs_workflow"]
        );
        let hit = &groups[0].hits[1];
        assert_eq!(
            hit.run,
            Some(("docs-rust".to_string(), "docs_workflow".to_string()))
        );
        assert_eq!(hit.href, "/workflows/docs-rust");

        let groups = search(&sources(), "Run docs");
        assert_eq!(titles(&groups, Kind::Run), ["Run docs_workflow"]);
    }

    #[test]
    fn only_run_as_a_word_asks_to_run() {
        assert_eq!(run_query("run"), Some(""));
        assert_eq!(run_query("  RUN  demo "), Some("demo"));
        assert_eq!(run_query("runner"), None);
        assert_eq!(run_query("ru"), None);
        assert_eq!(run_query("é"), None);
        assert_eq!(kinds(&search(&sources(), "runner")), Vec::<Kind>::new());
    }

    #[test]
    fn the_groups_come_in_a_fixed_order() {
        // "demo" matches a workflow, its executions and its trigger.
        let groups = search(&sources(), "demo");
        assert_eq!(
            kinds(&groups),
            [Kind::Workflow, Kind::Execution, Kind::Trigger]
        );
        // "docs" matches a workflow, an execution and a graph, and no page.
        let groups = search(&sources(), "docs");
        assert_eq!(
            kinds(&groups),
            [Kind::Workflow, Kind::Execution, Kind::Graph]
        );
    }

    #[test]
    fn a_group_holds_at_most_its_limit() {
        let mut s = sources();
        s.executions = (0..20)
            .map(|i| ExecutionRecord {
                id: format!("aa{i:02}"),
                workflow: "w".into(),
                status: "Running".into(),
            })
            .collect();
        let groups = search(&s, "aa");
        assert_eq!(groups[0].hits.len(), GROUP_LIMIT);
        // The newest first: the order of the list.
        assert_eq!(groups[0].hits[0].title, "aa00 · w");
    }
}
