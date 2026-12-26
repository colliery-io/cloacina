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
//! executions that started in the last 24 hours, the executions with a task
//! that waits, the triggers whose last poll failed, the components and graphs
//! that are not healthy, and the paused workflows. Then the executions that
//! run now, the ones that finished, and the platform rows of the Health page.
//!
//! Where the data comes from, on the poll tick:
//!
//! * the lists of executions, workflows, triggers and graphs. The server
//!   filters the executions (failed since a time, running with a waiting
//!   task), counts each filter, and gives each row its failed task with the
//!   error and its waiting task with the reason (CLOACINA-T-1575). The page
//!   makes no request per execution;
//! * the component rows of the Health page ([`use_component_rows`]).

use std::collections::HashMap;

use aurora_leptos::components::{
    Card, Dot, FeedList, FeedRow, PageHeader, Pill, RelativeTime, SectionLabel, StatusBadge, Table,
};
use aurora_leptos::data::parse_timestamp;
use aurora_leptos::tokens::{status_color, token};
use leptos::prelude::*;

use cloacina_api_types::{
    ExecutionSummary, GraphStatus, ListExecutionsQuery, TenantListResponse, TriggerScheduleSummary,
    WorkflowSummary,
};

use crate::auth::use_auth;
use crate::data::poll_resource;
use crate::nav::{execution_href, graph_href, trigger_href, workflow_href};
use crate::routes::graphs::health_state;
use crate::routes::health::{ComponentRow, HEALTH_PATH, Tone, use_component_rows};
use crate::util::{format_duration, health_color, short_id};

/// A failed execution needs attention for this long after it starts.
const FAILED_WINDOW_HOURS: u32 = 24;
const FAILED_WINDOW_MS: f64 = FAILED_WINDOW_HOURS as f64 * 3_600_000.0;
/// The most failed executions the list shows. The rest are one link.
const FAILED_SHOWN: usize = 5;
/// The most executions with a waiting task the list shows. The rest are one
/// link.
const WAITING_SHOWN: usize = 5;
/// The most rows of "Running now" and of "Recently finished".
const ROWS_SHOWN: usize = 8;
/// The newest executions the page reads to find the ones that finished.
const RECENT_FETCH: i64 = 50;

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
    /// Executions with a waiting task that the list does not show.
    waiting_hidden: usize,
}

/// A page of the executions list and the count of its filter.
#[derive(Clone, Debug, Default)]
struct Counted {
    items: Vec<ExecutionSummary>,
    total: usize,
}

impl From<TenantListResponse<ExecutionSummary>> for Counted {
    fn from(r: TenantListResponse<ExecutionSummary>) -> Self {
        Self {
            items: r.items,
            total: r.total,
        }
    }
}

/// What the list is built from.
struct Sources<'a> {
    /// The failed executions of the window, newest first.
    failed: &'a Counted,
    /// The running executions with a waiting task, newest first.
    waiting: &'a Counted,
    triggers: &'a [TriggerScheduleSummary],
    components: &'a [ComponentRow],
    graphs: &'a [GraphStatus],
    workflows: &'a [WorkflowSummary],
}

/// The error of a failed execution: its failed task and that task's last
/// error.
fn failed_task_error(e: &ExecutionSummary) -> String {
    let Some(task) = &e.failed_task else {
        return "no failed task".to_string();
    };
    let name = local_task(&task.task_name);
    match task.last_error.as_deref().map(str::trim) {
        Some(error) if !error.is_empty() => format!("{name}: {error}"),
        _ => format!("{name} failed"),
    }
}

/// Why an execution waits: its waiting task and the reason, and how many
/// other tasks wait.
fn wait_reason(e: &ExecutionSummary) -> String {
    let Some(task) = &e.waiting_task else {
        return String::new();
    };
    let line = format!(
        "{}: {}",
        local_task(&task.task_name),
        task.wait_reason.message
    );
    match task.waiting_tasks.saturating_sub(1) {
        0 => line,
        1 => format!("{line} (and 1 more task)"),
        n => format!("{line} (and {n} more tasks)"),
    }
}

/// The start of the window of failed executions, `now_ms` being now: an RFC
/// 3339 time.
fn failed_since(now_ms: f64) -> String {
    String::from(
        js_sys::Date::new(&leptos::wasm_bindgen::JsValue::from_f64(
            now_ms - FAILED_WINDOW_MS,
        ))
        .to_iso_string(),
    )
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

/// Build the list.
fn attention(s: &Sources) -> Attention {
    let packages: HashMap<&str, &str> = s
        .workflows
        .iter()
        .map(|w| (w.workflow_name.as_str(), w.package_name.as_str()))
        .collect();
    let mut items = Vec::new();

    let failed: Vec<_> = s.failed.items.iter().take(FAILED_SHOWN).collect();
    for e in &failed {
        items.push(Item {
            kind: Kind::FailedExecution,
            tone: Tone::Bad,
            links: execution_links(&packages, &e.workflow_name, &e.id),
            detail: failed_task_error(e),
            at: Some(
                e.completed_at
                    .clone()
                    .unwrap_or_else(|| e.started_at.clone()),
            ),
        });
    }

    // A task can start between the server's read of the rows and its read of
    // the tasks: that row comes with no waiting task.
    let waiting: Vec<_> = s
        .waiting
        .items
        .iter()
        .filter(|e| e.waiting_task.is_some())
        .take(WAITING_SHOWN)
        .collect();
    for e in &waiting {
        items.push(Item {
            kind: Kind::WaitingTask,
            tone: Tone::Warn,
            links: execution_links(&packages, &e.workflow_name, &e.id),
            detail: wait_reason(e),
            at: Some(e.started_at.clone()),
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

    for row in s.components.iter().filter(|r| r.is_issue()) {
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
        failed_hidden: s.failed.total.saturating_sub(failed.len()),
        waiting_hidden: s.waiting.total.saturating_sub(waiting.len()),
    }
}

/// The line under the list when it does not show every failed execution.
fn more_failed_line(hidden: usize) -> String {
    format!(
        "{hidden} more failed execution{} started in the last {FAILED_WINDOW_HOURS} hours",
        if hidden == 1 { "" } else { "s" },
    )
}

/// The line under the list when it does not show every execution with a
/// waiting task.
fn more_waiting_line(hidden: usize) -> String {
    if hidden == 1 {
        "1 more running execution with a waiting task".to_string()
    } else {
        format!("{hidden} more running executions with a waiting task")
    }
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
    let components = use_component_rows();

    // A page of executions and the count of its filter, read on each poll
    // tick. `query` makes the filter at each read. `None` until the first
    // answer.
    let executions = |query: fn() -> ListExecutionsQuery| {
        let list = poll_resource(move |c| {
            let q = query();
            async move { c.list_executions(&q, None).await }
        });
        Signal::derive(move || list.get().map(|r| r.map(Counted::from).unwrap_or_default()))
    };
    let failed = executions(|| ListExecutionsQuery {
        status: Some("Failed".to_string()),
        since: Some(failed_since(js_sys::Date::now())),
        limit: Some(FAILED_SHOWN as i64),
        ..Default::default()
    });
    let waiting = executions(|| ListExecutionsQuery {
        status: Some("Running".to_string()),
        waiting: Some(true),
        limit: Some(WAITING_SHOWN as i64),
        ..Default::default()
    });
    let running = executions(|| ListExecutionsQuery {
        status: Some("Running".to_string()),
        limit: Some(ROWS_SHOWN as i64),
        ..Default::default()
    });
    let recent = executions(|| ListExecutionsQuery {
        limit: Some(RECENT_FETCH),
        ..Default::default()
    });

    let workflows = poll_resource(|c| async move { c.list_workflows(None).await });
    let triggers =
        poll_resource(|c| async move { c.list_triggers(Some(200), Some(0), None).await });
    let graphs = poll_resource(|c| async move { c.list_graphs().await });

    let running_now = Signal::derive(move || running.get().unwrap_or_default().items);
    let finished = Signal::derive(move || {
        recent
            .get()
            .unwrap_or_default()
            .items
            .into_iter()
            .filter(is_done)
            .take(ROWS_SHOWN)
            .collect::<Vec<_>>()
    });

    let list = Signal::derive(move || {
        attention(&Sources {
            failed: &failed.get().unwrap_or_default(),
            waiting: &waiting.get().unwrap_or_default(),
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
        })
    });
    // The page says "nothing" only when each source has answered.
    let loaded = Signal::derive(move || {
        failed.get().is_some()
            && waiting.get().is_some()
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
                            {format!("failed executions: started in the last {FAILED_WINDOW_HOURS} hours · ")}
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
                    let more_failed = (list.failed_hidden > 0).then(|| view! {
                        <li class="app-attention__row" data-testid="attention-more-failed">
                            <a href=FAILED_PATH class="app-link">
                                {more_failed_line(list.failed_hidden)}
                            </a>
                        </li>
                    });
                    let more_waiting = (list.waiting_hidden > 0).then(|| view! {
                        <li class="app-attention__row" data-testid="attention-more-waiting">
                            <a href=RUNNING_PATH class="app-link">
                                {more_waiting_line(list.waiting_hidden)}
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
                                {more_failed}
                                {more_waiting}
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
                        count=Signal::derive(move || running.get().map(|r| r.total))
                        link="All running executions"
                        to=RUNNING_PATH
                    />
                    <Show
                        when=move || !running_now.get().is_empty()
                        fallback=|| view! { <div class="app-empty">"No execution runs now."</div> }
                    >
                        <div class="app-col">
                            <For
                                each=move || running_now.get()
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
    use cloacina_api_types::{ExecutionFailedTask, ExecutionWaitingTask, TaskWaitReason};
    use serde_json::json;

    static NONE: Counted = Counted {
        items: Vec::new(),
        total: 0,
    };

    impl Default for Sources<'_> {
        fn default() -> Self {
            Self {
                failed: &NONE,
                waiting: &NONE,
                triggers: &[],
                components: &[],
                graphs: &[],
                workflows: &[],
            }
        }
    }

    fn execution(id: &str, workflow: &str, status: &str, at: &str) -> ExecutionSummary {
        ExecutionSummary {
            id: id.to_string(),
            workflow_name: workflow.to_string(),
            status: status.to_string(),
            started_at: at.to_string(),
            completed_at: Some(at.to_string()),
            trigger_origin: None,
            trigger: None,
            priority: None,
            failed_task: None,
            waiting_task: None,
        }
    }

    fn failed(id: &str, error: Option<&str>) -> ExecutionSummary {
        ExecutionSummary {
            failed_task: Some(ExecutionFailedTask {
                id: "t-1".to_string(),
                task_name: "public::pkg::wf::load".to_string(),
                last_error: error.map(str::to_string),
            }),
            ..execution(id, "demo_fail_workflow", "Failed", "99")
        }
    }

    fn waiting(id: &str, message: &str, waiting_tasks: u64) -> ExecutionSummary {
        ExecutionSummary {
            completed_at: None,
            waiting_task: Some(ExecutionWaitingTask {
                id: "t-2".to_string(),
                task_name: "public::pkg::wf::step_1".to_string(),
                wait_reason: TaskWaitReason::new(TaskWaitReason::NO_AGENT, message),
                waiting_tasks,
            }),
            ..execution(id, "demo_slow_workflow", "Running", "98")
        }
    }

    fn counted(items: Vec<ExecutionSummary>, total: usize) -> Counted {
        Counted { items, total }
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

    fn component(tone: Tone) -> ComponentRow {
        ComponentRow {
            key: "executor",
            name: "Executor",
            state: "no agents".to_string(),
            tone,
            detail: "No agents registered. Tasks wait for an agent.".to_string(),
        }
    }

    fn kinds(list: &Attention) -> Vec<Kind> {
        list.items.iter().map(|i| i.kind).collect()
    }

    #[test]
    fn nothing_to_show_gives_an_empty_list() {
        let list = attention(&Sources {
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
        let rows = counted(vec![failed("0a1b2c3d-4e5f", Some("boom: it broke"))], 1);
        let list = attention(&Sources {
            failed: &rows,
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
                detail: "load: boom: it broke".to_string(),
                at: Some("99".to_string()),
            }]
        );
        assert_eq!(list.failed_hidden, 0);
    }

    #[test]
    fn the_error_of_a_failed_execution_is_its_failed_task_and_the_last_error() {
        assert_eq!(
            failed_task_error(&failed("e", Some("  connection refused\n"))),
            "load: connection refused"
        );
        assert_eq!(failed_task_error(&failed("e", None)), "load failed");
        assert_eq!(
            failed_task_error(&execution("e", "wf", "Failed", "99")),
            "no failed task"
        );
        // The server lists no package of the workflow: its name is plain text.
        let rows = counted(vec![failed("e-1", None)], 1);
        let list = attention(&Sources {
            failed: &rows,
            ..Default::default()
        });
        assert_eq!(list.items[0].links[0].href, None);
    }

    #[test]
    fn the_list_shows_the_newest_failed_executions_and_counts_the_rest() {
        let page: Vec<_> = (0..FAILED_SHOWN)
            .map(|n| failed(&format!("e-{n}"), None))
            .collect();
        let rows = counted(page, 48);
        let list = attention(&Sources {
            failed: &rows,
            ..Default::default()
        });
        assert_eq!(list.items.len(), FAILED_SHOWN);
        assert_eq!(list.items[0].links[1].text, "e-0");
        assert_eq!(list.failed_hidden, 43);
        assert_eq!(
            more_failed_line(list.failed_hidden),
            "43 more failed executions started in the last 24 hours"
        );
        assert_eq!(
            more_failed_line(1),
            "1 more failed execution started in the last 24 hours"
        );
    }

    #[test]
    fn a_waiting_execution_has_the_reason_of_its_task() {
        let rows = counted(
            vec![waiting("run-1", "no live agent of tenant public", 1)],
            1,
        );
        let list = attention(&Sources {
            waiting: &rows,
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
        assert_eq!(list.waiting_hidden, 0);
    }

    #[test]
    fn the_wait_reason_names_the_waiting_task_and_counts_the_others() {
        assert_eq!(
            wait_reason(&waiting("r", "no agent", 1)),
            "step_1: no agent"
        );
        assert_eq!(
            wait_reason(&waiting("r", "no agent", 2)),
            "step_1: no agent (and 1 more task)"
        );
        assert_eq!(
            wait_reason(&waiting("r", "no agent", 4)),
            "step_1: no agent (and 3 more tasks)"
        );
    }

    #[test]
    fn the_list_shows_some_waiting_executions_and_counts_the_rest() {
        let page: Vec<_> = (0..WAITING_SHOWN)
            .map(|n| waiting(&format!("r-{n}"), "no agent", 1))
            .collect();
        let rows = counted(page, 12);
        let list = attention(&Sources {
            waiting: &rows,
            ..Default::default()
        });
        assert_eq!(list.items.len(), WAITING_SHOWN);
        assert_eq!(list.waiting_hidden, 7);
        assert_eq!(
            more_waiting_line(7),
            "7 more running executions with a waiting task"
        );
        assert_eq!(
            more_waiting_line(1),
            "1 more running execution with a waiting task"
        );
        // A row whose task started meanwhile comes with no waiting task.
        let started = counted(vec![execution("r", "wf", "Running", "98")], 1);
        let list = attention(&Sources {
            waiting: &started,
            ..Default::default()
        });
        assert!(list.items.is_empty());
    }

    #[test]
    fn a_trigger_whose_last_poll_failed_is_in_the_list() {
        let list = attention(&Sources {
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
        let list = attention(&Sources {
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
        let list = attention(&Sources {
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
        let list = attention(&Sources {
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
        let list = attention(&Sources {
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
        let failed_rows = counted(vec![failed("e-1", None)], 1);
        let waiting_rows = counted(vec![waiting("run-1", "no agent", 1)], 1);
        let list = attention(&Sources {
            failed: &failed_rows,
            waiting: &waiting_rows,
            triggers: &[trigger(Some("t"), "wf", Some("timeout"))],
            components: &[component(Tone::Bad)],
            graphs: &[graph("g", "stopped")],
            workflows: &[workflow("pkg", "wf", true)],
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
