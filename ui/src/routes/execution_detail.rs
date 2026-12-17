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

//! Execution detail (T-0653 + T-0656), parity port of `ExecutionDetail.tsx`.
//!
//! OQ-6 merge, unchanged: the REST event log is the backfill; the live
//! delivery-WS tail (`follow_execution_events`, wasm transport) layers on
//! top, deduped on `sequence_num`. Status polls until terminal, then the
//! stream tears down and the REST log refetches for the authoritative final
//! history. Each live event also triggers a task-row refetch so the DAG and
//! table recolour immediately (CLOACI-T-0719).
//!
//! Wave-4 follow-ups (CLOACI-T-0935): the TaskGantt timeline and the
//! task-source modal (TaskCodeModal).
//!
//! Links (CLOACINA-T-1538): the meta card links the workflow, and says what
//! started the execution: "manual", or the triggers of the workflow as links.

use aurora_leptos::components::{
    Button, DetailList, KeyValue, LiveIndicator, LiveState, Loading, LogLine, LogView, PageHeader,
    RelativeTime, SectionLabel, StatusBadge, Table,
};
use aurora_leptos::graph::{Graph, GraphEdge, GraphNode};
use aurora_leptos::tokens::{status_color, token};
use futures_util::StreamExt;
use leptos::prelude::*;
use leptos_router::hooks::{use_navigate, use_params_map};

use cloacina_api_types::{
    ExecutionEvent, ExecutionSummary, ListExecutionsQuery, TriggerScheduleSummary,
};

use crate::auth::{client_for, use_auth};
use crate::data::{once_resource, poll_resource};
use crate::nav::{trigger_href, workflow_href};
use crate::util::{clock_time, format_duration};

fn is_terminal(status: &str) -> bool {
    matches!(
        status.to_lowercase().as_str(),
        "completed" | "failed" | "cancelled" | "canceled"
    )
}

fn local_id(name: &str) -> String {
    name.rsplit("::").next().unwrap_or(name).to_string()
}

/// How many executions of the workflow, newest first, the page reads to find
/// the origin of this one.
const ORIGIN_LOOKUP_LIMIT: i64 = 200;

/// What the page says started an execution.
#[derive(Debug, Clone, PartialEq)]
enum StartedBy {
    /// The origin that the server recorded: "manual".
    Origin(String),
    /// The triggers that start the workflow, each `(label, name in its URL)`.
    /// The server records no trigger on an execution, so with more than one
    /// the page lists them all.
    Triggers(Vec<(String, String)>),
    /// The execution is not in the rows read, or nothing starts the workflow.
    Unknown,
}

/// What started the execution of the list row `row`, from the triggers of
/// the tenant.
fn started_by(row: Option<&ExecutionSummary>, triggers: &[TriggerScheduleSummary]) -> StartedBy {
    let Some(row) = row else {
        return StartedBy::Unknown;
    };
    if let Some(origin) = &row.trigger_origin {
        return StartedBy::Origin(origin.clone());
    }
    let found: Vec<(String, String)> = triggers
        .iter()
        .filter(|t| t.workflow_name == row.workflow_name)
        .map(|t| match (&t.trigger_name, &t.cron_expression) {
            (Some(name), _) => (name.clone(), name.clone()),
            (None, Some(cron)) => (format!("cron {cron}"), t.workflow_name.clone()),
            (None, None) => (t.workflow_name.clone(), t.workflow_name.clone()),
        })
        .collect();
    if found.is_empty() {
        StartedBy::Unknown
    } else {
        StartedBy::Triggers(found)
    }
}

/// The errors of the attempts before the task's current one, each with its
/// attempt number (CLOACINA-T-1100). The current attempt's error is
/// `last_error`. Nothing when no earlier attempt failed.
fn earlier_attempt_errors(t: &cloacina_api_types::TaskExecutionDetail) -> impl IntoView + use<> {
    let earlier: Vec<cloacina_api_types::TaskAttemptErrorDetail> = t
        .attempt_errors
        .iter()
        .filter(|e| e.attempt < t.attempt)
        .cloned()
        .collect();
    (!earlier.is_empty()).then(|| {
        let count = earlier.len();
        view! {
            <details class="app-errdetails">
                <summary>{format!("Earlier attempts ({count})")}</summary>
                {earlier
                    .into_iter()
                    .map(|e| view! {
                        <div>
                            <div>{format!("Attempt {}: {}", e.attempt, e.message)}</div>
                            {e.details.map(|details| view! {
                                <pre class="app-errdetails__text">{details}</pre>
                            })}
                        </div>
                    })
                    .collect_view()}
            </details>
        }
    })
}

/// The end of what each attempt of a task wrote on stdout and stderr
/// (CLOACINA-T-1091), loaded the first time it is opened. Kept for tasks that
/// ran in an agent's worker process; an attempt's output shows when the
/// attempt has ended.
#[component]
fn TaskOutput(exec_id: String, task_id: String) -> impl IntoView {
    let auth = use_auth();
    let loaded =
        RwSignal::new(None::<Result<Vec<cloacina_api_types::TaskAttemptOutputDetail>, String>>);
    let asked = StoredValue::new(false);
    let load = move |_| {
        if asked.get_value() {
            return;
        }
        asked.set_value(true);
        let Some(conn) = auth.connection() else {
            loaded.set(Some(Err("not connected".to_string())));
            return;
        };
        let (exec_id, task_id) = (exec_id.clone(), task_id.clone());
        leptos::task::spawn_local(async move {
            let result = async {
                let client = client_for(&conn)?;
                client
                    .get_task_output(&exec_id, &task_id, None, None)
                    .await
                    .map(|r| r.attempts)
                    .map_err(|e| e.to_string())
            }
            .await;
            loaded.set(Some(result));
        });
    };
    view! {
        <details class="app-errdetails" on:toggle=load>
            <summary>"Output"</summary>
            {move || match loaded.get() {
                None => view! { <span class="app-meta--md">"Loading…"</span> }.into_any(),
                Some(Err(e)) => view! { <span class="app-bad">{e}</span> }.into_any(),
                Some(Ok(attempts)) if attempts.is_empty() => view! {
                    <span class="app-meta--md">"No output is stored for this task."</span>
                }
                .into_any(),
                Some(Ok(attempts)) => attempts
                    .into_iter()
                    .map(|o| {
                        let header = if o.cut {
                            format!(
                                "Attempt {} (the last {} of {} bytes)",
                                o.attempt,
                                o.output.len(),
                                o.total_bytes
                            )
                        } else {
                            format!("Attempt {} ({} bytes)", o.attempt, o.total_bytes)
                        };
                        view! {
                            <div>
                                <div>{header}</div>
                                <pre class="app-errdetails__text">{o.output}</pre>
                            </div>
                        }
                    })
                    .collect_view()
                    .into_any(),
            }}
        </details>
    }
}

/// A section title; while the run is live it carries a live marker.
#[component]
fn SectionHeader(#[prop(into)] title: String, live: Signal<bool>) -> impl IntoView {
    view! {
        <SectionLabel
            label=title
            divider=true
            action=Box::new(move || view! {
                <Show when=move || live.get()>
                    <LiveIndicator state=LiveState::Live live_label="live" />
                </Show>
            }.into_any())
        />
    }
}

/// Route wrapper: reads the execution id from the URL and renders the
/// reusable [`ExecutionView`].
#[component]
pub fn ExecutionDetail() -> impl IntoView {
    let params = use_params_map();
    let id = Signal::derive(move || params.read().get("id").unwrap_or_default());
    view! { <ExecutionView id=id /> }
}

/// The full live execution view (status, DAG, tasks, timeline, event log).
/// Reused by the /executions/:id route AND WorkflowDetail's
/// current-execution tab (UAT round 1, T-0938).
#[component]
pub fn ExecutionView(
    id: Signal<String>,
    /// True when embedded in another page (WorkflowDetail's current-execution
    /// tab): swaps the page header for a compact link to the full view.
    #[prop(default = false)]
    embedded: bool,
) -> impl IntoView {
    let auth = use_auth();
    let navigate = StoredValue::new(use_navigate());

    // Status: polled until terminal (parity with livePoll).
    let detail = poll_resource(move |c| {
        let id = id.get();
        async move { c.get_execution(&id, None).await }
    });
    let status = Signal::derive(move || {
        detail
            .get()
            .and_then(|r| r.ok())
            .map(|d| d.status)
            .unwrap_or_default()
    });
    let terminal = Signal::derive(move || status.get().is_empty() || is_terminal(&status.get()));
    // CLOACINA-T-1123: the workflow priority asked and given.
    let priority = Signal::derive(move || {
        detail
            .get()
            .and_then(|r| r.ok())
            .and_then(|d| d.priority)
            .map(|p| {
                if p.asked == p.given {
                    p.given.to_string()
                } else {
                    format!("asked {}, given {}", p.asked, p.given)
                }
            })
            .unwrap_or_else(|| "—".to_string())
    });

    // Task rows: polled while live (they also drive start/duration + DAG colors).
    let tasks = poll_resource(move |c| {
        let id = id.get();
        let conn_tenant = use_auth()
            .connection()
            .map(|c| c.tenant)
            .unwrap_or_else(|| "public".into());
        async move { c.get_execution_tasks(&conn_tenant, &id).await }
    });
    let task_list = Signal::derive(move || {
        tasks
            .get()
            .and_then(|r| r.ok())
            .map(|r| r.tasks)
            .unwrap_or_default()
    });

    // REST event backfill.
    let events = poll_resource(move |c| {
        let id = id.get();
        async move { c.get_execution_events(&id, None).await }
    });

    // Live WS tail while in progress (wasm delivery stream).
    let live_events = RwSignal::new(Vec::<ExecutionEvent>::new());
    let generation = StoredValue::new(0u64);
    Effect::new(move |_| {
        let exec_id = id.get();
        let done = terminal.get();
        let my_gen = generation.with_value(|g| g + 1);
        generation.set_value(my_gen);
        live_events.set(Vec::new());
        if done || exec_id.is_empty() {
            return;
        }
        let Some(conn) = auth.connection() else {
            return;
        };
        // CLOACINA-T-0952: the T-0941 pattern of ops.rs. The client-internal
        // reconnect is off and this loop reconnects itself, and the loop is
        // aborted when the effect re-runs (the execution ended, or another
        // execution) or the page leaves: a stream that gets no more frames
        // never reaches the generation check, and dropping it closes the
        // socket.
        crate::live::spawn_until_cleanup(async move {
            let Ok(client) = client_for(&conn) else {
                return;
            };
            loop {
                let opts = cloacina_client::SubscribeOptions {
                    reconnect: false,
                    ..Default::default()
                };
                let stream = client.follow_execution_events_with(&exec_id, opts);
                let mut stream = std::pin::pin!(stream);
                while let Some(ev) = stream.next().await {
                    if generation.with_value(|g| *g) != my_gen {
                        return;
                    }
                    let Ok(ev) = ev else { continue };
                    if let Ok(parsed) = serde_json::from_value::<ExecutionEvent>(ev) {
                        live_events.update(|v| v.push(parsed));
                    }
                }
                if generation.with_value(|g| *g) != my_gen {
                    return;
                }
                gloo_timers::future::TimeoutFuture::new(2_000).await;
                if generation.with_value(|g| *g) != my_gen {
                    return;
                }
            }
        });
    });

    // Merge REST + live on sequence_num (OQ-6).
    let merged = Signal::derive(move || {
        let mut by_seq = std::collections::BTreeMap::<i64, ExecutionEvent>::new();
        for e in events
            .get()
            .and_then(|r| r.ok())
            .map(|r| r.events)
            .unwrap_or_default()
        {
            by_seq.insert(e.sequence_num, e);
        }
        for e in live_events.get() {
            by_seq.insert(e.sequence_num, e);
        }
        by_seq.into_values().collect::<Vec<_>>()
    });

    // Workflow DAG: package name = 2nd namespace segment of any task id;
    // workflow name = 3rd (WS-12).
    let pkg_name = Signal::derive(move || {
        task_list
            .get()
            .first()
            .and_then(|t| t.task_name.split("::").nth(1).map(String::from))
            .unwrap_or_default()
    });
    let workflow_name = Signal::derive(move || {
        task_list
            .get()
            .first()
            .and_then(|t| t.task_name.split("::").nth(2).map(String::from))
            .unwrap_or_default()
    });
    let workflow = once_resource(move |c| {
        let pkg = pkg_name.get();
        async move {
            if pkg.is_empty() {
                Ok(None)
            } else {
                c.get_workflow(&pkg, None).await.map(Some)
            }
        }
    });
    let task_graph = Signal::derive(move || {
        workflow
            .get()
            .and_then(|r| r.ok())
            .flatten()
            .map(|w| w.task_graph)
            .unwrap_or_default()
    });

    // The package and the workflow, for the link to the workflow page. A
    // memo, so a poll that brings the same names draws nothing.
    let names = Memo::new(move |_| (pkg_name.get(), workflow_name.get()));
    // What started the execution (CLOACINA-T-1538). The detail endpoint does
    // not say: the row of the execution in the list has its origin, and the
    // trigger list has the triggers that start the workflow.
    let list_row = once_resource(move |c| {
        let (_, workflow) = names.get();
        let id = id.get();
        async move {
            if workflow.is_empty() {
                return Ok(None);
            }
            let query = ListExecutionsQuery {
                status: None,
                workflow: Some(workflow),
                limit: Some(ORIGIN_LOOKUP_LIMIT),
                offset: Some(0),
            };
            c.list_executions(&query, None)
                .await
                .map(|r| r.items.into_iter().find(|e| e.id == id))
        }
    });
    let triggers =
        once_resource(|c| async move { c.list_triggers(Some(200), Some(0), None).await });
    let started = Memo::new(move |_| {
        let row = list_row.get().and_then(|r| r.ok()).flatten();
        let triggers = triggers
            .get()
            .and_then(|r| r.ok())
            .map(|r| r.items)
            .unwrap_or_default();
        started_by(row.as_ref(), &triggers)
    });

    // Start/end derived from task rows (detail endpoint exposes only status).
    let started_at = Signal::derive(move || {
        task_list
            .get()
            .iter()
            .map(|t| t.started_at.clone().unwrap_or_else(|| t.created_at.clone()))
            .min()
    });
    let ended_at = Signal::derive(move || {
        if !terminal.get() {
            return None;
        }
        task_list
            .get()
            .iter()
            .map(|t| {
                t.completed_at
                    .clone()
                    .unwrap_or_else(|| t.updated_at.clone())
            })
            .max()
    });

    let completed_of = Signal::derive(move || {
        let list = task_list.get();
        format!(
            "{}/{}",
            list.iter()
                .filter(|t| t.status.eq_ignore_ascii_case("completed"))
                .count(),
            if list.is_empty() {
                "—".to_string()
            } else {
                list.len().to_string()
            }
        )
    });

    let rerunning = RwSignal::new(false);
    let rerun = move || {
        let wf = workflow_name.get_untracked();
        if wf.is_empty() {
            return;
        }
        let Some(conn) = auth.connection() else {
            return;
        };
        rerunning.set(true);
        leptos::task::spawn_local(async move {
            let result = async {
                let client = client_for(&conn)?;
                client
                    .execute_workflow(&wf, serde_json::json!({}))
                    .await
                    .map_err(|e| e.to_string())
            }
            .await;
            rerunning.set(false);
            if let Ok(res) = result {
                navigate.with_value(|n| {
                    n(
                        &format!("/executions/{}", res.execution_id),
                        Default::default(),
                    )
                });
            }
        });
    };

    let live = Signal::derive(move || !terminal.get());

    let rerun_button = move || {
        view! {
            <Button
                variant="default"
                loading=rerunning
                disabled=Signal::derive(move || workflow_name.get().is_empty())
                on_click=Callback::new(move |_| rerun())
            >
                "↻ Re-run"
            </Button>
        }
    };

    let header = move || {
        if embedded {
            view! {
                <div class="app-row app-row--between">
                    <a href=move || format!("/executions/{}", id.get()) class="app-meta app-meta--md app-muted app-plainlink">
                        {move || format!("{} — open full view →", id.get())}
                    </a>
                    {rerun_button}
                </div>
            }
            .into_any()
        } else {
            view! {
                {move || {
                    let w = workflow_name.get();
                    let title = if w.is_empty() { "Execution".to_string() } else { w };
                    view! {
                        <PageHeader
                            title=title
                            sub=id.get()
                            back_href="/executions"
                            back_label="Executions"
                            actions=Box::new(move || view! { {rerun_button} }.into_any())
                        />
                    }
                }}
            }
            .into_any()
        }
    };

    let log_lines = Signal::derive(move || {
        merged
            .get()
            .into_iter()
            .map(|e| {
                LogLine::new(e.task_name.clone().unwrap_or_default())
                    .time(clock_time(&e.created_at))
                    .level_color(e.event_type.clone(), status_color(&e.event_type))
            })
            .collect::<Vec<_>>()
    });

    view! {
        <div class="app-page">
            {header}

            // Meta card
            <Show
                when=move || detail.get().is_some()
                fallback=|| view! { <Loading label="Loading execution…" /> }
            >
                <div class="app-panel app-meta-card">
                    <div class="app-row">
                        <span data-testid="execution-status">
                            {move || view! { <StatusBadge status=status.get() /> }}
                        </span>
                        <Show when=move || live.get()>
                            <LiveIndicator state=LiveState::Live live_label="live" />
                        </Show>
                    </div>
                    <DetailList stacked=true dividers=false>
                        // The workflow page already names its workflow.
                        {(!embedded).then(|| view! {
                            <KeyValue label="Workflow">
                                {move || {
                                    let (package, workflow) = names.get();
                                    if package.is_empty() {
                                        return view! { "—" }.into_any();
                                    }
                                    view! {
                                        <a class="app-link" href=workflow_href(&package)>{workflow}</a>
                                    }
                                    .into_any()
                                }}
                            </KeyValue>
                        })}
                        <KeyValue label="Started by">
                            <span data-testid="execution-started-by">
                                {move || match started.get() {
                                    StartedBy::Origin(origin) => view! { {origin} }.into_any(),
                                    StartedBy::Triggers(found) => found
                                        .into_iter()
                                        .enumerate()
                                        .map(|(i, (label, name))| view! {
                                            {(i > 0).then_some(", ")}
                                            <a class="app-link" href=trigger_href(&name)>{label}</a>
                                        })
                                        .collect_view()
                                        .into_any(),
                                    StartedBy::Unknown => view! { "—" }.into_any(),
                                }}
                            </span>
                        </KeyValue>
                        <KeyValue label="Started">
                            {move || match started_at.get() {
                                Some(ts) => view! { <RelativeTime iso=ts /> }.into_any(),
                                None => view! { "—" }.into_any(),
                            }}
                        </KeyValue>
                        <KeyValue label="Duration">
                            {move || format_duration(started_at.get().as_deref(), ended_at.get().as_deref())}
                        </KeyValue>
                        <KeyValue label="Tasks">{move || completed_of.get()}</KeyValue>
                        <KeyValue label="Priority">{move || priority.get()}</KeyValue>
                    </DetailList>
                </div>
            </Show>

            // Task graph (pack graph.rs; nodes colored by live task status)
            <Show when=move || !task_graph.get().is_empty()>
                <div>
                    <SectionHeader title="Task graph" live=live />
                    {move || {
                        let by_task: std::collections::HashMap<String, String> = task_list
                            .get()
                            .iter()
                            .map(|t| (local_id(&t.task_name), t.status.clone()))
                            .collect();
                        let nodes = task_graph
                            .get()
                            .iter()
                            .map(|n| {
                                let color = by_task
                                    .get(&n.id)
                                    .map(|s| status_color(s).to_string())
                                    .unwrap_or_else(|| token::MUTED.to_string());
                                GraphNode::new(n.id.clone(), n.id.clone()).color(color)
                            })
                            .collect::<Vec<_>>();
                        let edges = task_graph
                            .get()
                            .iter()
                            .flat_map(|n| {
                                let running = by_task
                                    .get(&n.id)
                                    .map(|s| s.eq_ignore_ascii_case("running"))
                                    .unwrap_or(false);
                                n.dependencies.iter().map(move |d| GraphEdge {
                                    from: d.clone(),
                                    to: n.id.clone(),
                                    active: running,
                                })
                            })
                            .collect::<Vec<_>>();
                        view! { <Graph nodes=nodes edges=edges direction="LR" /> }
                    }}
                </div>
            </Show>

            // Tasks table
            <div>
                <SectionHeader title="Tasks" live=live />
                <Show
                    when=move || tasks.get().is_some()
                    fallback=|| view! { <Loading label="Loading tasks…" /> }
                >
                    <div class="app-panel app-panel--flush">
                        <Table mono=true label="Tasks">
                            <thead>
                                <tr>
                                    <th>"Task"</th>
                                    <th>"Status"</th>
                                    <th>"Attempt"</th>
                                    <th>"Duration"</th>
                                    <th>"Error"</th>
                                    <th>"Output"</th>
                                    // The log link column is there only when
                                    // the server has a log URL template.
                                    <Show when=move || task_list.get().iter().any(|t| t.log_url.is_some())>
                                        <th>"Logs"</th>
                                    </Show>
                                </tr>
                            </thead>
                            <tbody>
                                <For
                                    each=move || task_list.get()
                                    key=|t| (
                                        t.id.clone(),
                                        t.status.clone(),
                                        t.attempt,
                                        t.wait_reason.clone().map(|w| w.message),
                                    )
                                    children=move |t| {
                                        let start = t.started_at.clone().unwrap_or_else(|| t.created_at.clone());
                                        let end = t.completed_at.clone();
                                        view! {
                                            <tr>
                                                <td>{local_id(&t.task_name)}</td>
                                                <td>
                                                    <StatusBadge status=t.status.clone() />
                                                    // Why a waiting task waits
                                                    // (CLOACINA-T-1148).
                                                    {t.wait_reason.clone().map(|w| view! {
                                                        <div class="app-meta app-meta--md" title=w.code>
                                                            {format!("Waits: {}", w.message)}
                                                        </div>
                                                    })}
                                                </td>
                                                <td>{format!("{}/{}", t.attempt, t.max_attempts)}</td>
                                                <td class="cl-tnum">
                                                    {format_duration(Some(start.as_str()), end.as_deref())}
                                                </td>
                                                <td class="app-bad app-meta--md">
                                                    {t.last_error.clone().unwrap_or_default()}
                                                    // The traceback of a failed Python task,
                                                    // or the reason of a skipped task.
                                                    {t.error_details.clone().map(|details| view! {
                                                        <details class="app-errdetails">
                                                            <summary>"Details"</summary>
                                                            <pre class="app-errdetails__text">{details}</pre>
                                                        </details>
                                                    })}
                                                    // The errors of the attempts before
                                                    // this one (CLOACINA-T-1100).
                                                    {earlier_attempt_errors(&t)}
                                                </td>
                                                <td class="app-meta--md">
                                                    <TaskOutput
                                                        exec_id=id.get_untracked()
                                                        task_id=t.id.clone()
                                                    />
                                                </td>
                                                {t.log_url.clone().map(|url| view! {
                                                    <td>
                                                        <a
                                                            href=url
                                                            class="app-link"
                                                            target="_blank"
                                                            rel="noopener noreferrer"
                                                        >
                                                            "Logs ↗"
                                                        </a>
                                                    </td>
                                                })}
                                            </tr>
                                        }
                                    }
                                />
                            </tbody>
                        </Table>
                    </div>
                </Show>
            </div>

            // Timeline (TaskGantt, T-0935)
            <div>
                <SectionHeader title="Timeline" live=live />
                <Show
                    when=move || tasks.get().is_some()
                    fallback=|| view! { <Loading label="Loading timeline…" /> }
                >
                    {move || view! { <crate::charts::TaskGantt tasks=task_list.get() /> }}
                </Show>
            </div>

            // Event log (REST backfill + WS live tail, merged on sequence_num)
            <div>
                <SectionHeader title="Event log" live=live />
                <Show
                    when=move || events.get().is_some()
                    fallback=|| view! { <Loading label="Loading events…" /> }
                >
                    <LogView lines=log_lines max_height="380px" empty="No events yet." label="Event log" />
                </Show>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(workflow: &str, origin: Option<&str>) -> ExecutionSummary {
        ExecutionSummary {
            id: "0a1b".into(),
            workflow_name: workflow.into(),
            status: "Completed".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            completed_at: None,
            trigger_origin: origin.map(Into::into),
            priority: None,
        }
    }

    fn trigger(workflow: &str, name: Option<&str>, cron: Option<&str>) -> TriggerScheduleSummary {
        TriggerScheduleSummary {
            id: "s1".into(),
            schedule_type: if cron.is_some() { "cron" } else { "trigger" }.into(),
            workflow_name: workflow.into(),
            enabled: true,
            cron_expression: cron.map(Into::into),
            trigger_name: name.map(Into::into),
            poll_interval_ms: None,
            next_run_at: None,
            last_run_at: None,
            created_at: "2026-01-01T00:00:00Z".into(),
            paused: false,
            paused_at: None,
            last_poll_at: None,
            last_poll_error: None,
        }
    }

    #[test]
    fn a_manual_execution_says_manual() {
        let triggers = [trigger("load", Some("on_file"), None)];
        assert_eq!(
            started_by(Some(&row("load", Some("manual"))), &triggers),
            StartedBy::Origin("manual".into())
        );
    }

    #[test]
    fn an_execution_with_no_origin_names_the_triggers_of_its_workflow() {
        let triggers = [
            trigger("load", Some("on_file"), None),
            trigger("load", None, Some("0 * * * *")),
            trigger("other", Some("on_other"), None),
        ];
        assert_eq!(
            started_by(Some(&row("load", None)), &triggers),
            StartedBy::Triggers(vec![
                ("on_file".into(), "on_file".into()),
                ("cron 0 * * * *".into(), "load".into()),
            ])
        );
    }

    #[test]
    fn started_by_is_unknown_with_no_row_or_no_trigger() {
        let triggers = [trigger("other", Some("on_other"), None)];
        assert_eq!(started_by(None, &triggers), StartedBy::Unknown);
        assert_eq!(
            started_by(Some(&row("load", None)), &triggers),
            StartedBy::Unknown
        );
    }
}
