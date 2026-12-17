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

//! Overview (CLOACINA-T-1545). It opens with "Needs attention": the failed
//! executions of the last 24 hours, the executions with a task that waits,
//! the triggers whose last poll failed, the components and graphs that are
//! not healthy, and the paused workflows. Then the executions that run now,
//! the ones that finished, and the platform rows of the Health page.
//!
//! Where the data comes from:
//!
//! * the lists of executions, workflows, triggers and graphs, on the poll
//!   tick;
//! * the component rows of the Health page ([`use_component_rows`]);
//! * the tasks of an execution, for the error of a failed execution and for
//!   the wait reason. The list of executions has neither, so each needs one
//!   request per execution. A failed execution does not change: the page asks
//!   once for each one it shows. For the wait reason the page asks for the
//!   [`WAIT_CHECK`] oldest running executions, once in [`WAIT_CHECK_TICKS`]
//!   poll ticks.

use std::collections::{BTreeMap, HashMap, HashSet};

use aurora_leptos::components::{
    Card, Dot, FeedList, FeedRow, PageHeader, Pill, RelativeTime, SectionLabel, StatusBadge, Table,
};
use aurora_leptos::data::parse_timestamp;
use aurora_leptos::tokens::{status_color, token};
use leptos::prelude::*;

use cloacina_api_types::{
    ExecutionSummary, GraphStatus, ListExecutionsQuery, TaskExecutionDetail,
    TriggerScheduleSummary, WorkflowSummary,
};

use crate::auth::{client_for, use_auth};
use crate::data::{fetch_with_retry, once_resource, poll_resource, poll_tick};
use crate::nav::{execution_href, graph_href, trigger_href, workflow_href};
use crate::routes::graphs::health_state;
use crate::routes::health::{ComponentRow, HEALTH_PATH, Tone, use_component_rows};
use crate::util::{format_duration, health_color, short_id};

/// A failed execution needs attention for this long after it ends.
const FAILED_WINDOW_HOURS: u32 = 24;
const FAILED_WINDOW_MS: f64 = FAILED_WINDOW_HOURS as f64 * 3_600_000.0;
/// The most failed executions the list shows. The rest are one link.
const FAILED_SHOWN: usize = 5;
/// The most failed executions the page asks the server for.
const FAILED_FETCH: usize = 50;
/// The most running executions the page asks the server for.
const RUNNING_FETCH: i64 = 200;
/// The most rows of "Running now" and of "Recently finished".
const ROWS_SHOWN: usize = 8;
/// The newest executions the page reads to find the ones that finished.
const RECENT_FETCH: i64 = 50;
/// The most running executions the page reads the tasks of, to find a task
/// that waits: the oldest ones.
const WAIT_CHECK: usize = 10;
/// The page looks for waiting tasks once in this many poll ticks.
const WAIT_CHECK_TICKS: u64 = 6;

const FAILED_PATH: &str = "/executions?status=Failed";
const RUNNING_PATH: &str = "/executions?status=Running";
const COMPLETED_PATH: &str = "/executions?status=Completed";

fn is_status(e: &ExecutionSummary, status: &str) -> bool {
    e.status.eq_ignore_ascii_case(status)
}

fn is_done(e: &ExecutionSummary) -> bool {
    ["completed", "failed", "cancelled", "canceled"]
        .iter()
        .any(|s| is_status(e, s))
}

/// The name of a task without its tenant, package and workflow.
fn local_task(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// What an item of the list is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    FailedExecution,
    WaitingTask,
    Trigger,
    Component,
    Graph,
    PausedWorkflow,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::FailedExecution => "Failed execution",
            Kind::WaitingTask => "Waiting task",
            Kind::Trigger => "Trigger",
            Kind::Component => "Component",
            Kind::Graph => "Graph",
            Kind::PausedWorkflow => "Paused workflow",
        }
    }

    /// The value of the row's `data-kind` attribute.
    fn key(self) -> &'static str {
        match self {
            Kind::FailedExecution => "failed-execution",
            Kind::WaitingTask => "waiting-task",
            Kind::Trigger => "trigger",
            Kind::Component => "component",
            Kind::Graph => "graph",
            Kind::PausedWorkflow => "paused-workflow",
        }
    }
}

/// A name in an item. It is plain text when the page has no URL for it: a
/// workflow of no package the server lists.
#[derive(Clone, Debug, PartialEq)]
struct Link {
    text: String,
    href: Option<String>,
}

impl Link {
    fn to(text: impl Into<String>, href: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            href: Some(href.into()),
        }
    }
}

/// One thing that needs attention.
#[derive(Clone, Debug, PartialEq)]
struct Item {
    kind: Kind,
    tone: Tone,
    links: Vec<Link>,
    detail: String,
    /// RFC 3339 time of the item, when it has one.
    at: Option<String>,
}

/// The "Needs attention" list.
#[derive(Clone, Debug, Default, PartialEq)]
struct Attention {
    items: Vec<Item>,
    /// Failed executions of the window that the list does not show.
    failed_hidden: usize,
    /// The window can hold more failed executions than the page read.
    failed_more: bool,
}

/// A running execution with a task that waits.
#[derive(Clone, Debug, PartialEq)]
struct WaitingExecution {
    id: String,
    workflow_name: String,
    started_at: String,
    reason: String,
}

/// What the list is built from.
struct Sources<'a> {
    /// The failed executions, newest first.
    failed: &'a [ExecutionSummary],
    /// The error of a failed execution, by execution id.
    errors: &'a BTreeMap<String, String>,
    waiting: &'a [WaitingExecution],
    triggers: &'a [TriggerScheduleSummary],
    components: &'a [ComponentRow],
    graphs: &'a [GraphStatus],
    workflows: &'a [WorkflowSummary],
}

/// The failed executions that ended in the window before `now_ms`. An
/// execution with a time the browser cannot read stays in.
fn failed_in_window<'a>(
    failed: &'a [ExecutionSummary],
    now_ms: f64,
    parse: &impl Fn(&str) -> Option<f64>,
) -> Vec<&'a ExecutionSummary> {
    failed
        .iter()
        .filter(|e| {
            let ended = e.completed_at.as_deref().unwrap_or(&e.started_at);
            parse(ended).is_none_or(|at| now_ms - at <= FAILED_WINDOW_MS)
        })
        .collect()
}

/// The error of a failed execution, from its tasks: the failed task and its
/// last error.
fn failed_task_error(tasks: &[TaskExecutionDetail]) -> String {
    let Some(task) = tasks
        .iter()
        .find(|t| t.status.eq_ignore_ascii_case("failed"))
    else {
        return "no failed task".to_string();
    };
    let name = local_task(&task.task_name);
    match task.last_error.as_deref().map(str::trim) {
        Some(error) if !error.is_empty() => format!("{name}: {error}"),
        _ => format!("{name} failed"),
    }
}

/// Why an execution waits, from its tasks: the first task that waits and its
/// reason. `None` when no task waits.
fn wait_reason(tasks: &[TaskExecutionDetail]) -> Option<String> {
    let mut waiting = tasks
        .iter()
        .filter_map(|t| t.wait_reason.as_ref().map(|w| (t, w)));
    let (task, reason) = waiting.next()?;
    let line = format!("{}: {}", local_task(&task.task_name), reason.message);
    Some(match waiting.count() {
        0 => line,
        1 => format!("{line} (and 1 more task)"),
        n => format!("{line} (and {n} more tasks)"),
    })
}

/// The running executions the page reads the tasks of: the oldest
/// [`WAIT_CHECK`].
fn wait_candidates(running: &[ExecutionSummary]) -> Vec<ExecutionSummary> {
    let mut oldest: Vec<_> = running.to_vec();
    oldest.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    oldest.truncate(WAIT_CHECK);
    oldest
}

/// The names of an execution: its workflow, then its id.
fn execution_links(packages: &HashMap<&str, &str>, workflow: &str, id: &str) -> Vec<Link> {
    vec![
        Link {
            text: workflow.to_string(),
            href: packages.get(workflow).map(|p| workflow_href(p)),
        },
        Link::to(short_id(id), execution_href(id)),
    ]
}

/// Build the list. `parse` gives the ms since the epoch of an RFC 3339 time.
fn attention(s: &Sources, now_ms: f64, parse: impl Fn(&str) -> Option<f64>) -> Attention {
    let packages: HashMap<&str, &str> = s
        .workflows
        .iter()
        .map(|w| (w.workflow_name.as_str(), w.package_name.as_str()))
        .collect();
    let mut items = Vec::new();

    let failed = failed_in_window(s.failed, now_ms, &parse);
    for e in failed.iter().take(FAILED_SHOWN) {
        items.push(Item {
            kind: Kind::FailedExecution,
            tone: Tone::Bad,
            links: execution_links(&packages, &e.workflow_name, &e.id),
            detail: s.errors.get(&e.id).cloned().unwrap_or_default(),
            at: Some(
                e.completed_at
                    .clone()
                    .unwrap_or_else(|| e.started_at.clone()),
            ),
        });
    }

    for w in s.waiting {
        items.push(Item {
            kind: Kind::WaitingTask,
            tone: Tone::Warn,
            links: execution_links(&packages, &w.workflow_name, &w.id),
            detail: w.reason.clone(),
            at: Some(w.started_at.clone()),
        });
    }

    // A trigger that an operator paused or disabled is not polled: its last
    // error is old.
    for t in s.triggers.iter().filter(|t| t.enabled && !t.paused) {
        let Some(error) = &t.last_poll_error else {
            continue;
        };
        let name = t.trigger_name.as_deref().unwrap_or(&t.workflow_name);
        let mut links = vec![Link::to(name, trigger_href(&t.id))];
        if t.trigger_name.is_some() {
            links.push(Link {
                text: t.workflow_name.clone(),
                href: packages
                    .get(t.workflow_name.as_str())
                    .map(|p| workflow_href(p)),
            });
        }
        items.push(Item {
            kind: Kind::Trigger,
            tone: Tone::Bad,
            links,
            detail: format!("last poll: {error}"),
            at: t.last_poll_at.clone(),
        });
    }

    for row in s
        .components
        .iter()
        .filter(|r| matches!(r.tone, Tone::Bad | Tone::Warn))
    {
        items.push(Item {
            kind: Kind::Component,
            tone: row.tone,
            links: vec![Link::to(row.name, HEALTH_PATH)],
            detail: format!("{} · {}", row.state, row.detail),
            at: None,
        });
    }

    for g in s.graphs {
        let state = health_state(&g.health);
        if health_color(&state) != token::BAD {
            continue;
        }
        items.push(Item {
            kind: Kind::Graph,
            tone: Tone::Bad,
            links: vec![Link::to(g.name.as_str(), graph_href(&g.name))],
            detail: state,
            at: None,
        });
    }

    for w in s.workflows.iter().filter(|w| w.paused) {
        items.push(Item {
            kind: Kind::PausedWorkflow,
            tone: Tone::Warn,
            links: vec![Link::to(
                w.workflow_name.as_str(),
                workflow_href(&w.package_name),
            )],
            detail: "refuses new executions until an operator resumes it".to_string(),
            at: None,
        });
    }

    Attention {
        items,
        failed_hidden: failed.len().saturating_sub(FAILED_SHOWN),
        failed_more: s.failed.len() >= FAILED_FETCH && failed.len() == s.failed.len(),
    }
}

/// The line under the failed executions when the list does not show them all.
fn more_failed_line(hidden: usize, more: bool) -> String {
    format!(
        "{hidden}{} more failed execution{} in the last {FAILED_WINDOW_HOURS} hours",
        if more { " or" } else { "" },
        if hidden == 1 && !more { "" } else { "s" },
    )
}

/// A section title with a link on the right.
#[component]
fn SectionHeader(
    #[prop(into)] title: String,
    #[prop(optional, into)] count: MaybeProp<usize>,
    #[prop(into)] link: String,
    #[prop(into)] to: String,
) -> impl IntoView {
    view! {
        <SectionLabel
            label=title
            divider=true
            count=count
            action=Box::new(move || {
                view! { <a href=to class="app-link">{link}</a> }.into_any()
            })
        />
    }
}

/// One row of the "Needs attention" list.
#[component]
fn AttentionRow(item: Item) -> impl IntoView {
    let links = item
        .links
        .into_iter()
        .enumerate()
        .map(|(i, link)| {
            // The first name reads as the name of the row, the others as ids.
            let class = if i == 0 {
                "app-name app-quietlink app-ellipsis"
            } else {
                "app-meta app-meta--md app-quietlink cl-tnum"
            };
            match link.href {
                Some(href) => view! { <a class=class href=href>{link.text}</a> }.into_any(),
                None => view! { <span class=class>{link.text}</span> }.into_any(),
            }
        })
        .collect_view();
    let title = item.detail.clone();
    let detail = item.detail;
    view! {
        <li
            class="app-attention__row"
            data-testid="attention-item"
            data-kind=item.kind.key()
            data-tone=item.tone.name()
        >
            <span class="app-none"><Dot color=item.tone.color() size=8 /></span>
            <span class="app-attention__kind">{item.kind.label()}</span>
            <span class="app-attention__names">{links}</span>
            <span class="app-attention__detail app-ellipsis" title=title>
                {detail}
            </span>
            {item.at.map(|iso| view! {
                <span class="app-meta app-none cl-tnum"><RelativeTime iso=iso /></span>
            })}
        </li>
    }
}

/// One execution that runs now.
#[component]
fn RunningCard(e: ExecutionSummary) -> impl IntoView {
    view! {
        <Card href=execution_href(&e.id)>
            <div class="app-runcard">
                <span class="cl-pulse app-none"><Dot color=status_color(&e.status) size=9 /></span>
                <div class="app-grow">
                    <div class="app-runcard__name app-ellipsis">{e.workflow_name.clone()}</div>
                    <div class="app-meta cl-tnum">{short_id(&e.id)}</div>
                </div>
                <div class="app-col app-col--tight app-right">
                    <StatusBadge status=e.status.to_lowercase() />
                    <span class="app-meta app-meta--xs cl-tnum"><RelativeTime iso=e.started_at.clone() /></span>
                </div>
            </div>
        </Card>
    }
}

#[component]
pub fn Overview() -> impl IntoView {
    let auth = use_auth();
    let tick = poll_tick();
    let components = use_component_rows();

    let executions = |status: Option<&'static str>, limit: i64| {
        let list = poll_resource(move |c| async move {
            c.list_executions(
                &ListExecutionsQuery {
                    status: status.map(str::to_string),
                    workflow: None,
                    limit: Some(limit),
                    offset: Some(0),
                },
                None,
            )
            .await
        });
        // `None` until the first answer.
        Signal::derive(move || list.get().map(|r| r.map(|r| r.items).unwrap_or_default()))
    };
    let failed = executions(Some("Failed"), FAILED_FETCH as i64);
    let running = executions(Some("Running"), RUNNING_FETCH);
    let recent = executions(None, RECENT_FETCH);

    let workflows = poll_resource(|c| async move { c.list_workflows(None).await });
    let triggers =
        poll_resource(|c| async move { c.list_triggers(Some(200), Some(0), None).await });
    let graphs = poll_resource(|c| async move { c.list_graphs().await });

    let running_now = Signal::derive(move || {
        running
            .get()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| is_status(e, "running"))
            .collect::<Vec<_>>()
    });
    let finished = Signal::derive(move || {
        recent
            .get()
            .unwrap_or_default()
            .into_iter()
            .filter(is_done)
            .take(ROWS_SHOWN)
            .collect::<Vec<_>>()
    });

    // The error of each failed execution the list shows. A failed execution
    // does not change, so the page asks once for each.
    let errors = RwSignal::new(BTreeMap::<String, String>::new());
    let asked = StoredValue::new(HashSet::<String>::new());
    let shown_failed = Memo::new(move |_| {
        failed_in_window(
            &failed.get().unwrap_or_default(),
            js_sys::Date::now(),
            &parse_timestamp,
        )
        .into_iter()
        .take(FAILED_SHOWN)
        .map(|e| e.id.clone())
        .collect::<Vec<_>>()
    });
    Effect::new(move |_| {
        let ids = shown_failed.get();
        let Some(conn) = auth.connection() else {
            return;
        };
        for id in ids {
            if asked.with_value(|a| a.contains(&id)) {
                continue;
            }
            asked.update_value(|a| {
                a.insert(id.clone());
            });
            let conn = conn.clone();
            leptos::task::spawn_local(async move {
                let tasks = async {
                    let client = client_for(&conn)?;
                    fetch_with_retry(|| client.get_execution_tasks(&conn.tenant, &id)).await
                }
                .await;
                let detail = match tasks {
                    Ok(r) => failed_task_error(&r.tasks),
                    Err(_) => "error not loaded".to_string(),
                };
                errors.try_update(|m| {
                    m.insert(id, detail);
                });
            });
        }
    });

    // The executions with a task that waits. The page reads the tasks of the
    // oldest running executions when the list of running executions first
    // loads, and then once in WAIT_CHECK_TICKS poll ticks.
    let slow_tick = Memo::new(move |_| tick.get() / WAIT_CHECK_TICKS);
    let running_loaded = Memo::new(move |_| running.get().is_some());
    let waiting = once_resource(move |c| {
        slow_tick.get();
        running_loaded.get();
        let candidates = wait_candidates(&running_now.get_untracked());
        let tenant = untrack(|| auth.connection())
            .map(|c| c.tenant)
            .unwrap_or_default();
        async move {
            let checks = candidates.into_iter().map(|e| {
                let c = c.clone();
                let tenant = tenant.clone();
                async move {
                    let tasks = c.get_execution_tasks(&tenant, &e.id).await.ok()?.tasks;
                    wait_reason(&tasks).map(|reason| WaitingExecution {
                        id: e.id,
                        workflow_name: e.workflow_name,
                        started_at: e.started_at,
                        reason,
                    })
                }
            });
            let waiting: Vec<_> = futures_util::future::join_all(checks)
                .await
                .into_iter()
                .flatten()
                .collect();
            Ok::<_, cloacina_client::ClientError>(waiting)
        }
    });
    // An execution that ended after the last look does not wait.
    let still_waiting = Signal::derive(move || {
        let running: HashSet<String> = running_now.get().into_iter().map(|e| e.id).collect();
        waiting
            .get()
            .and_then(|r| r.ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|w| running.contains(&w.id))
            .collect::<Vec<_>>()
    });

    let list = Signal::derive(move || {
        attention(
            &Sources {
                failed: &failed.get().unwrap_or_default(),
                errors: &errors.get(),
                waiting: &still_waiting.get(),
                triggers: &triggers
                    .get()
                    .and_then(|r| r.ok())
                    .map(|r| r.items)
                    .unwrap_or_default(),
                components: &components.get().unwrap_or_default(),
                graphs: &graphs
                    .get()
                    .and_then(|r| r.ok())
                    .map(|r| r.items)
                    .unwrap_or_default(),
                workflows: &workflows
                    .get()
                    .and_then(|r| r.ok())
                    .map(|r| r.items)
                    .unwrap_or_default(),
            },
            js_sys::Date::now(),
            parse_timestamp,
        )
    });
    // The page says "nothing" only when each source has answered.
    let loaded = Signal::derive(move || {
        failed.get().is_some()
            && running.get().is_some()
            && workflows.get().is_some()
            && triggers.get().is_some()
            && graphs.get().is_some()
            && components.get().is_some()
    });

    let tenant_line = move || {
        format!(
            "tenant {}",
            auth.connection()
                .map(|c| c.tenant)
                .unwrap_or_else(|| "—".into())
        )
    };

    view! {
        <div class="app-page app-page--loose">
            <PageHeader
                title="Overview"
                meta=Box::new(move || view! { <span class="app-meta app-meta--sm">{tenant_line}</span> }.into_any())
            />

            <section data-testid="attention">
                <SectionLabel
                    label="Needs attention"
                    divider=true
                    count=Signal::derive(move || loaded.get().then(|| list.get().items.len()))
                    action=Box::new(|| view! {
                        <span class="app-meta app-meta--md app-faint">
                            {format!("failed executions: last {FAILED_WINDOW_HOURS} hours · ")}
                        </span>
                        <a href=FAILED_PATH class="app-link">"All failed executions"</a>
                    }.into_any())
                />
                {move || {
                    let list = list.get();
                    if list.items.is_empty() {
                        return if loaded.get() {
                            view! {
                                <div class="app-empty" data-testid="attention-empty">
                                    "Nothing needs attention."
                                </div>
                            }
                            .into_any()
                        } else {
                            view! { <span class="app-hint">"Loading…"</span> }.into_any()
                        };
                    }
                    let more = (list.failed_hidden > 0).then(|| view! {
                        <li class="app-attention__row" data-testid="attention-more-failed">
                            <a href=FAILED_PATH class="app-link">
                                {more_failed_line(list.failed_hidden, list.failed_more)}
                            </a>
                        </li>
                    });
                    view! {
                        <div class="app-panel app-panel--flush">
                            <ul class="app-attention" aria-label="Needs attention">
                                {list
                                    .items
                                    .into_iter()
                                    .map(|item| view! { <AttentionRow item=item /> })
                                    .collect_view()}
                                {more}
                            </ul>
                        </div>
                    }
                    .into_any()
                }}
            </section>

            <div class="app-split">
                <section data-testid="running-now">
                    <SectionHeader
                        title="Running now"
                        count=Signal::derive(move || running.get().map(|_| running_now.get().len()))
                        link="All running executions"
                        to=RUNNING_PATH
                    />
                    <Show
                        when=move || !running_now.get().is_empty()
                        fallback=|| view! { <div class="app-empty">"No execution runs now."</div> }
                    >
                        <div class="app-col">
                            <For
                                each={move || running_now.get().into_iter().take(ROWS_SHOWN).collect::<Vec<_>>()}
                                key=|e| e.id.clone()
                                children=|e| view! { <RunningCard e=e /> }
                            />
                        </div>
                    </Show>
                </section>

                <section data-testid="recently-finished">
                    <SectionHeader
                        title="Recently finished"
                        link="Completed executions"
                        to=COMPLETED_PATH
                    />
                    <div class="app-panel app-panel--feed">
                        <Show
                            when=move || !finished.get().is_empty()
                            fallback=|| view! { <div class="app-hint app-pad">"No execution has finished yet."</div> }
                        >
                            <FeedList label="Recently finished executions">
                                <For
                                    each=move || finished.get()
                                    key=|e| e.id.clone()
                                    children=|e| {
                                        let failed = is_status(&e, "failed");
                                        let ended = e.completed_at.as_deref().unwrap_or(&e.started_at);
                                        view! {
                                            <FeedRow
                                                at=parse_timestamp(ended).unwrap_or_default()
                                                dot=status_color(&e.status)
                                                subject=e.workflow_name.clone()
                                                actor=short_id(&e.id)
                                                href=execution_href(&e.id)
                                            >
                                                <span class="app-mono cl-tnum" class:app-bad=failed>
                                                    {format_duration(Some(e.started_at.as_str()), e.completed_at.as_deref())}
                                                </span>
                                            </FeedRow>
                                        }
                                    }
                                />
                            </FeedList>
                        </Show>
                    </div>
                </section>
            </div>

            <section data-testid="platform">
                <SectionHeader
                    title="Platform"
                    link="Health"
                    to=HEALTH_PATH
                />
                <Show
                    when=move || components.get().is_some()
                    fallback=|| view! { <span class="app-hint">"Subscribing to operational metrics…"</span> }
                >
                    <div class="app-panel app-panel--flush">
                        <Table label="Platform components">
                            <tbody>
                                {move || components
                                    .get()
                                    .unwrap_or_default()
                                    .into_iter()
                                    .map(|row| view! {
                                        <tr
                                            class="cl-table__row--click app-linkrow"
                                            data-testid=format!("platform-row-{}", row.key)
                                            data-tone=row.tone.name()
                                        >
                                            <td>
                                                <a class="app-rowlink app-name" href=HEALTH_PATH>{row.name}</a>
                                            </td>
                                            <td><Pill color=row.tone.color()>{row.state}</Pill></td>
                                            <td class="app-meta app-meta--md">{row.detail}</td>
                                        </tr>
                                    })
                                    .collect_view()}
                            </tbody>
                        </Table>
                    </div>
                </Show>
            </section>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_api_types::TaskWaitReason;
    use serde_json::json;

    static NO_ERRORS: BTreeMap<String, String> = BTreeMap::new();

    impl Default for Sources<'_> {
        fn default() -> Self {
            Self {
                failed: &[],
                errors: &NO_ERRORS,
                waiting: &[],
                triggers: &[],
                components: &[],
                graphs: &[],
                workflows: &[],
            }
        }
    }

    const HOUR: f64 = 3_600_000.0;
    /// "Now" of the tests: 100 hours after the epoch.
    const NOW: f64 = 100.0 * HOUR;

    /// The tests write a time as the hours since the epoch.
    fn hours(ts: &str) -> Option<f64> {
        ts.parse::<f64>().ok().map(|h| h * HOUR)
    }

    fn execution(id: &str, workflow: &str, status: &str, ended_hour: f64) -> ExecutionSummary {
        ExecutionSummary {
            id: id.to_string(),
            workflow_name: workflow.to_string(),
            status: status.to_string(),
            started_at: ended_hour.to_string(),
            completed_at: Some(ended_hour.to_string()),
            trigger_origin: None,
            priority: None,
        }
    }

    fn failed(id: &str, ended_hour: f64) -> ExecutionSummary {
        execution(id, "demo_fail_workflow", "Failed", ended_hour)
    }

    fn workflow(package: &str, name: &str, paused: bool) -> WorkflowSummary {
        serde_json::from_value(json!({
            "id": "p-1",
            "package_name": package,
            "workflow_name": name,
            "version": "1.0.0",
            "description": null,
            "tasks": ["a"],
            "created_at": "0",
            "paused": paused,
        }))
        .expect("a workflow row")
    }

    fn trigger(name: Option<&str>, workflow: &str, error: Option<&str>) -> TriggerScheduleSummary {
        serde_json::from_value(json!({
            "id": format!("id-{}", name.unwrap_or(workflow)),
            "schedule_type": "trigger",
            "workflow_name": workflow,
            "enabled": true,
            "cron_expression": null,
            "trigger_name": name,
            "poll_interval_ms": 5000,
            "next_run_at": null,
            "last_run_at": null,
            "created_at": "0",
            "last_poll_at": "99",
            "last_poll_error": error,
        }))
        .expect("a trigger row")
    }

    fn graph(name: &str, state: &str) -> GraphStatus {
        serde_json::from_value(json!({
            "name": name,
            "health": { "state": state },
            "accumulators": [],
            "paused": false,
        }))
        .expect("a graph row")
    }

    fn task(
        name: &str,
        status: &str,
        error: Option<&str>,
        waits: Option<&str>,
    ) -> TaskExecutionDetail {
        TaskExecutionDetail {
            id: name.to_string(),
            task_name: format!("public::pkg::wf::{name}"),
            status: status.to_string(),
            started_at: None,
            completed_at: None,
            attempt: 1,
            max_attempts: 1,
            created_at: "0".to_string(),
            updated_at: "0".to_string(),
            sub_status: None,
            last_error: error.map(str::to_string),
            error_details: None,
            context_size_bytes: None,
            log_url: None,
            attempt_errors: Vec::new(),
            wait_reason: waits.map(|m| TaskWaitReason::new(TaskWaitReason::NO_AGENT, m)),
        }
    }

    fn component(tone: Tone) -> ComponentRow {
        ComponentRow {
            key: "executor",
            name: "Executor",
            state: "no agents".to_string(),
            tone,
            detail: "No agents registered. Tasks wait for an agent.".to_string(),
        }
    }

    fn build(s: &Sources) -> Attention {
        attention(s, NOW, hours)
    }

    fn kinds(list: &Attention) -> Vec<Kind> {
        list.items.iter().map(|i| i.kind).collect()
    }

    #[test]
    fn nothing_to_show_gives_an_empty_list() {
        let list = build(&Sources {
            components: &[component(Tone::Ok)],
            triggers: &[trigger(Some("poller"), "wf", None)],
            graphs: &[graph("g", "running")],
            workflows: &[workflow("pkg", "wf", false)],
            ..Default::default()
        });
        assert_eq!(list, Attention::default());
    }

    #[test]
    fn a_failed_execution_has_its_error_and_links_its_workflow_and_itself() {
        let errors = BTreeMap::from([("0a1b2c3d-4e5f".to_string(), "boom: it broke".to_string())]);
        let list = build(&Sources {
            failed: &[failed("0a1b2c3d-4e5f", 99.0)],
            errors: &errors,
            workflows: &[workflow("demo-fail-rust", "demo_fail_workflow", false)],
            ..Default::default()
        });
        assert_eq!(
            list.items,
            [Item {
                kind: Kind::FailedExecution,
                tone: Tone::Bad,
                links: vec![
                    Link::to("demo_fail_workflow", "/workflows/demo-fail-rust"),
                    Link::to("0a1b2c3d", "/executions/0a1b2c3d-4e5f"),
                ],
                detail: "boom: it broke".to_string(),
                at: Some("99".to_string()),
            }]
        );
        assert_eq!(list.failed_hidden, 0);
    }

    #[test]
    fn a_failed_execution_has_no_detail_until_its_error_loads() {
        let list = build(&Sources {
            failed: &[failed("e-1", 99.0)],
            ..Default::default()
        });
        assert_eq!(list.items[0].detail, "");
        // The server lists no package of the workflow: its name is plain text.
        assert_eq!(list.items[0].links[0].href, None);
    }

    #[test]
    fn a_failed_execution_from_before_the_window_is_left_out() {
        let list = build(&Sources {
            // 23 hours ago, 25 hours ago, and a time that cannot be read.
            failed: &[
                failed("new", 77.0),
                failed("old", 75.0),
                ExecutionSummary {
                    completed_at: Some("not a time".to_string()),
                    ..failed("odd", 0.0)
                },
            ],
            ..Default::default()
        });
        let ids: Vec<_> = list
            .items
            .iter()
            .map(|i| i.links[1].text.as_str())
            .collect();
        assert_eq!(ids, ["new", "odd"]);
    }

    #[test]
    fn the_list_shows_the_newest_failed_executions_and_counts_the_rest() {
        let many: Vec<_> = (0..FAILED_SHOWN + 3)
            .map(|n| failed(&format!("e-{n}"), 99.0))
            .collect();
        let list = build(&Sources {
            failed: &many,
            ..Default::default()
        });
        assert_eq!(list.items.len(), FAILED_SHOWN);
        assert_eq!(list.items[0].links[1].text, "e-0");
        assert_eq!(list.failed_hidden, 3);
        assert!(!list.failed_more);
        assert_eq!(
            more_failed_line(list.failed_hidden, list.failed_more),
            "3 more failed executions in the last 24 hours"
        );
        assert_eq!(
            more_failed_line(1, false),
            "1 more failed execution in the last 24 hours"
        );
    }

    #[test]
    fn a_full_page_of_failed_executions_in_the_window_says_or_more() {
        let full: Vec<_> = (0..FAILED_FETCH)
            .map(|n| failed(&format!("e-{n}"), 99.0))
            .collect();
        let list = build(&Sources {
            failed: &full,
            ..Default::default()
        });
        assert_eq!(list.failed_hidden, FAILED_FETCH - FAILED_SHOWN);
        assert!(list.failed_more);
        assert_eq!(
            more_failed_line(list.failed_hidden, list.failed_more),
            "45 or more failed executions in the last 24 hours"
        );

        // The oldest one is from before the window: the page read them all.
        let mut some_old = full;
        some_old[FAILED_FETCH - 1] = failed("old", 1.0);
        let list = build(&Sources {
            failed: &some_old,
            ..Default::default()
        });
        assert!(!list.failed_more);
    }

    #[test]
    fn the_error_of_a_failed_execution_is_its_failed_task_and_the_last_error() {
        let tasks = [
            task("extract", "Completed", None, None),
            task("load", "Failed", Some("  connection refused\n"), None),
            task("report", "Skipped", None, None),
        ];
        assert_eq!(failed_task_error(&tasks), "load: connection refused");
        assert_eq!(
            failed_task_error(&[task("load", "Failed", None, None)]),
            "load failed"
        );
        assert_eq!(
            failed_task_error(&[task("load", "Completed", None, None)]),
            "no failed task"
        );
    }

    #[test]
    fn a_waiting_execution_has_the_reason_of_its_task() {
        let waiting = [WaitingExecution {
            id: "run-1".to_string(),
            workflow_name: "demo_slow_workflow".to_string(),
            started_at: "98".to_string(),
            reason: "step_1: no live agent of tenant public".to_string(),
        }];
        let list = build(&Sources {
            waiting: &waiting,
            workflows: &[workflow("demo-slow-rust", "demo_slow_workflow", false)],
            ..Default::default()
        });
        assert_eq!(
            list.items,
            [Item {
                kind: Kind::WaitingTask,
                tone: Tone::Warn,
                links: vec![
                    Link::to("demo_slow_workflow", "/workflows/demo-slow-rust"),
                    Link::to("run-1", "/executions/run-1"),
                ],
                detail: "step_1: no live agent of tenant public".to_string(),
                at: Some("98".to_string()),
            }]
        );
    }

    #[test]
    fn the_wait_reason_names_the_first_waiting_task_and_counts_the_others() {
        let running = task("a", "Running", None, None);
        assert_eq!(wait_reason(std::slice::from_ref(&running)), None);
        let one = [running.clone(), task("b", "Ready", None, Some("no agent"))];
        assert_eq!(wait_reason(&one).as_deref(), Some("b: no agent"));
        let two = [
            task("b", "Ready", None, Some("no agent")),
            task("c", "Ready", None, Some("no capacity")),
        ];
        assert_eq!(
            wait_reason(&two).as_deref(),
            Some("b: no agent (and 1 more task)")
        );
    }

    #[test]
    fn the_page_reads_the_tasks_of_the_oldest_running_executions() {
        let running: Vec<_> = (0..WAIT_CHECK + 5)
            .rev()
            .map(|n| ExecutionSummary {
                started_at: format!("2026-01-01T{n:02}:00:00+00:00"),
                completed_at: None,
                ..execution(&format!("e-{n:02}"), "wf", "Running", 0.0)
            })
            .collect();
        let candidates = wait_candidates(&running);
        assert_eq!(candidates.len(), WAIT_CHECK);
        assert_eq!(candidates[0].id, "e-00");
        assert_eq!(
            candidates[WAIT_CHECK - 1].id,
            format!("e-{:02}", WAIT_CHECK - 1)
        );
    }

    #[test]
    fn a_trigger_whose_last_poll_failed_is_in_the_list() {
        let list = build(&Sources {
            triggers: &[
                trigger(Some("nightly load"), "wf", Some("no agent took the poll")),
                trigger(None, "cron_wf", Some("timeout")),
                trigger(Some("fine"), "wf", None),
            ],
            workflows: &[workflow("pkg", "wf", false)],
            ..Default::default()
        });
        assert_eq!(kinds(&list), [Kind::Trigger, Kind::Trigger]);
        let named = &list.items[0];
        assert_eq!(named.tone, Tone::Bad);
        assert_eq!(
            named.links,
            [
                Link::to("nightly load", "/triggers/id-nightly%20load"),
                Link::to("wf", "/workflows/pkg"),
            ]
        );
        assert_eq!(named.detail, "last poll: no agent took the poll");
        // A schedule with no trigger name has the name of its workflow. Each
        // link opens the schedule by its id.
        assert_eq!(
            list.items[1].links,
            [Link::to("cron_wf", "/triggers/id-cron_wf")]
        );
    }

    #[test]
    fn a_trigger_that_is_paused_or_disabled_is_left_out() {
        let mut paused = trigger(Some("a"), "wf", Some("old error"));
        paused.paused = true;
        let mut disabled = trigger(Some("b"), "wf", Some("old error"));
        disabled.enabled = false;
        let list = build(&Sources {
            triggers: &[paused, disabled],
            ..Default::default()
        });
        assert!(list.items.is_empty());
    }

    #[test]
    fn a_component_that_is_not_healthy_is_in_the_list_and_links_health() {
        let rows = [
            component(Tone::Bad),
            component(Tone::Warn),
            component(Tone::Ok),
            component(Tone::Busy),
            component(Tone::Neutral),
        ];
        let list = build(&Sources {
            components: &rows,
            ..Default::default()
        });
        assert_eq!(kinds(&list), [Kind::Component, Kind::Component]);
        assert_eq!(list.items[0].tone, Tone::Bad);
        assert_eq!(list.items[1].tone, Tone::Warn);
        assert_eq!(list.items[0].links, [Link::to("Executor", HEALTH_PATH)]);
        assert_eq!(
            list.items[0].detail,
            "no agents · No agents registered. Tasks wait for an agent."
        );
    }

    #[test]
    fn a_stopped_or_failed_graph_is_in_the_list() {
        let list = build(&Sources {
            graphs: &[
                graph("market pipeline", "stopped"),
                graph("risk", "failed"),
                graph("live", "running"),
                graph("slow", "degraded"),
            ],
            ..Default::default()
        });
        assert_eq!(kinds(&list), [Kind::Graph, Kind::Graph]);
        assert_eq!(
            list.items[0].links,
            [Link::to("market pipeline", "/graphs/market%20pipeline")]
        );
        assert_eq!(list.items[0].detail, "stopped");
        assert_eq!(list.items[1].detail, "failed");
    }

    #[test]
    fn a_paused_workflow_is_in_the_list() {
        let list = build(&Sources {
            workflows: &[
                workflow("demo-slow-rust", "demo_slow_workflow", true),
                workflow("demo-fail-rust", "demo_fail_workflow", false),
            ],
            ..Default::default()
        });
        assert_eq!(kinds(&list), [Kind::PausedWorkflow]);
        assert_eq!(list.items[0].tone, Tone::Warn);
        assert_eq!(
            list.items[0].links,
            [Link::to("demo_slow_workflow", "/workflows/demo-slow-rust")]
        );
    }

    #[test]
    fn the_list_has_its_kinds_in_one_order() {
        let waiting = [WaitingExecution {
            id: "run-1".to_string(),
            workflow_name: "wf".to_string(),
            started_at: "98".to_string(),
            reason: "a: no agent".to_string(),
        }];
        let list = build(&Sources {
            failed: &[failed("e-1", 99.0)],
            waiting: &waiting,
            triggers: &[trigger(Some("t"), "wf", Some("timeout"))],
            components: &[component(Tone::Bad)],
            graphs: &[graph("g", "stopped")],
            workflows: &[workflow("pkg", "wf", true)],
            ..Default::default()
        });
        assert_eq!(
            kinds(&list),
            [
                Kind::FailedExecution,
                Kind::WaitingTask,
                Kind::Trigger,
                Kind::Component,
                Kind::Graph,
                Kind::PausedWorkflow,
            ]
        );
    }
}
