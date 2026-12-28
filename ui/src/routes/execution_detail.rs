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
//! Links (CLOACINA-T-1538, CLOACINA-T-1568): the meta card links the
//! workflow, and says what started the execution: "manual", or the trigger that
//! the server names. An execution keeps the name of a trigger that is deleted
//! (CLOACINA-T-1640), so the page links a trigger only while it exists
//! (CLOACINA-T-1720).
//!
//! Task docs (CLOACINA-T-1546): a click on a task, in the task graph or on
//! its name in the task table, opens the doc panel of the workflow page with
//! the `what` and `why` of the task. The docs are those of the package version
//! that the execution ran, in service or not (CLOACINA-T-1576). An execution
//! that names no version, or a version the server no longer has, shows a line
//! that the docs are not available.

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
    ExecutionDetail as ExecutionDetailBody, ExecutionEvent, ExecutionPackage, TaskExecutionDetail,
    WorkflowDetail, WorkflowTaskNode,
};

use crate::auth::{client_for, use_auth};
use crate::components::{DocPanel, task_doc};
use crate::data::{once_resource, poll_resource};
use crate::nav::{trigger_href, trigger_label, workflow_href};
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

/// The ids of the task graph in order: a task comes after each task it
/// depends on, and of the tasks that can come next, the first by name comes
/// first. Dependencies outside the graph are not waited for.
fn graph_order(graph: &[WorkflowTaskNode]) -> Vec<&str> {
    use std::collections::{BTreeMap, BTreeSet};
    let mut waits: BTreeMap<&str, BTreeSet<&str>> = graph
        .iter()
        .map(|n| {
            let deps = n
                .dependencies
                .iter()
                .map(String::as_str)
                .filter(|d| graph.iter().any(|m| m.id == *d))
                .collect();
            (n.id.as_str(), deps)
        })
        .collect();
    let mut order = Vec::with_capacity(waits.len());
    // A cycle leaves tasks that never come free; they are left out.
    while let Some(next) = waits
        .iter()
        .find(|(_, deps)| deps.is_empty())
        .map(|(id, _)| *id)
    {
        waits.remove(next);
        for deps in waits.values_mut() {
            deps.remove(next);
        }
        order.push(next);
    }
    order
}

/// The task rows in the order of the task graph (CLOACINA-T-1579). Rows the
/// order does not name come last, in the order of the server (by task name).
fn in_graph_order(
    mut tasks: Vec<TaskExecutionDetail>,
    graph: &[WorkflowTaskNode],
) -> Vec<TaskExecutionDetail> {
    let order = graph_order(graph);
    tasks.sort_by_cached_key(|t| {
        let id = local_id(&t.task_name);
        order.iter().position(|o| *o == id).unwrap_or(order.len())
    });
    tasks
}

/// What the page says started an execution.
#[derive(Debug, Clone, PartialEq)]
enum StartedBy {
    /// The origin that the server recorded: "manual".
    Origin(String),
    /// The schedule that the server names. `href` is its trigger page. A
    /// schedule that is deleted, or that is not a cron schedule or a trigger,
    /// has no page.
    Trigger { label: String, href: Option<String> },
    /// The server names no origin and no schedule: an execution that code
    /// started, or a server from before the field.
    Unknown,
}

/// What started the execution. `deleted` is the id of a schedule that the
/// server no longer has.
fn started_by(detail: &ExecutionDetailBody, deleted: Option<&str>) -> StartedBy {
    let Some(trigger) = &detail.trigger else {
        return match &detail.trigger_origin {
            Some(origin) => StartedBy::Origin(origin.clone()),
            None => StartedBy::Unknown,
        };
    };
    if !matches!(trigger.schedule_type.as_str(), "cron" | "trigger") {
        return StartedBy::Trigger {
            label: trigger.schedule_type.clone(),
            href: None,
        };
    }
    // The trigger page has the schedule id in its URL, so two cron schedules
    // of one workflow open each its own page (CLOACINA-T-1570).
    StartedBy::Trigger {
        label: trigger_label(
            trigger.trigger_name.as_deref(),
            trigger.cron_expression.as_deref(),
            &trigger.workflow_name,
        ),
        href: (deleted != Some(trigger.id.as_str())).then(|| trigger_href(&trigger.id)),
    }
}

/// Why the page cannot show the task docs of the package version that the
/// execution ran, or `None` when it can (CLOACINA-T-1576). `ran` is that
/// version, as the execution detail names it; `None` for an execution that
/// names no version. `fetched` is the detail the server gives for that
/// package name and version; `None` when the server has no such version.
fn docs_unavailable(
    ran: Option<&ExecutionPackage>,
    fetched: Option<&WorkflowDetail>,
) -> Option<String> {
    let Some(ran) = ran else {
        return Some(
            "The server does not name the package version that this execution ran, \
             so its docs are not available."
                .to_string(),
        );
    };
    match fetched {
        Some(w) if w.id == ran.package_id => None,
        // A deleted version, uploaded again with the same number, is
        // another upload.
        Some(_) => Some(format!(
            "Version {} of {} was deleted and uploaded again after this execution ran, \
             so the docs of the version it ran are not available.",
            ran.version, ran.package_name
        )),
        None => Some(format!(
            "The server no longer has version {} of {}, so the docs of this execution \
             are not available.",
            ran.version, ran.package_name
        )),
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
    // The rows of the task table, in the order of the task graph.
    let table_tasks = Signal::derive(move || in_graph_order(task_list.get(), &task_graph.get()));

    // CLOACINA-T-1546: the doc of the task that was clicked, in the panel of
    // the workflow page. Memos, so a poll that brings the same data draws
    // nothing.
    let doc_task = RwSignal::new(None::<String>);
    let doc_open = RwSignal::new(false);
    // CLOACINA-T-1576: the docs are those of the version the execution ran,
    // in service or not. `ran` is `None` until the detail loads, and
    // `Some(None)` for an execution that names no version of the package.
    let ran = Memo::new(move |_| {
        let execution = detail.get()?.ok()?;
        let package = pkg_name.get();
        Some(
            execution
                .packages
                .into_iter()
                .find(|p| p.package_name == package),
        )
    });
    // The detail of that version, with the version it was read for: a
    // refetch keeps the old value until the new one comes.
    let ran_workflow = once_resource(move |c| {
        let ran = ran.get().flatten();
        async move {
            let Some(p) = ran else {
                return Ok(None);
            };
            match c
                .get_workflow_version(&p.package_name, &p.version, None)
                .await
            {
                Ok(w) => Ok(Some((p, Some(w)))),
                Err(cloacina_client::ClientError::NotFound(_)) => Ok(Some((p, None))),
                Err(e) => Err(e),
            }
        }
    });
    let docs_missing = Memo::new(move |_| {
        const LOADING: &str = "Loading the docs…";
        let Some(ran) = ran.get() else {
            return Some(LOADING.to_string());
        };
        let Some(ran) = ran else {
            return docs_unavailable(None, None);
        };
        match ran_workflow.get() {
            Some(Ok(Some((asked, fetched)))) if asked == ran => {
                docs_unavailable(Some(&ran), fetched.as_ref())
            }
            Some(Err(e)) => Some(format!("The docs of this execution could not be read: {e}")),
            _ => Some(LOADING.to_string()),
        }
    });
    // The panel shows these only when `docs_missing` is `None`.
    let task_docs = Memo::new(move |_| {
        let id = doc_task.get().unwrap_or_default();
        ran_workflow
            .get()
            .and_then(|r| r.ok())
            .flatten()
            .and_then(|(_, fetched)| fetched)
            .map(|w| task_doc(&w.task_graph, &id))
            .unwrap_or_default()
    });
    let open_task_doc = Callback::new(move |id: String| {
        doc_task.set(Some(id));
        doc_open.set(true);
    });

    // The package and the workflow, for the link to the workflow page. A
    // memo, so a poll that brings the same names draws nothing.
    let names = Memo::new(move |_| (pkg_name.get(), workflow_name.get()));
    // CLOACINA-T-1720: the detail names a deleted trigger too. The id of the
    // schedule, when the server no longer has it.
    let schedule_id = Memo::new(move |_| detail.get().and_then(|r| r.ok())?.trigger.map(|t| t.id));
    let deleted_schedule = once_resource(move |c| {
        let id = schedule_id.get();
        async move {
            let Some(id) = id else {
                return Ok(None);
            };
            match c.get_trigger(&id, None).await {
                Ok(_) => Ok(None),
                Err(cloacina_client::ClientError::NotFound(_)) => Ok(Some(id)),
                Err(e) => Err(e),
            }
        }
    });
    // What started the execution (CLOACINA-T-1568).
    let started = Memo::new(move |_| {
        let deleted = deleted_schedule.get().and_then(|r| r.ok()).flatten();
        detail
            .get()
            .and_then(|r| r.ok())
            .map(|d| started_by(&d, deleted.as_deref()))
            .unwrap_or(StartedBy::Unknown)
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

    let running_again = RwSignal::new(false);
    let run_again = move || {
        let wf = workflow_name.get_untracked();
        if wf.is_empty() {
            return;
        }
        let Some(conn) = auth.connection() else {
            return;
        };
        running_again.set(true);
        leptos::task::spawn_local(async move {
            let result = async {
                let client = client_for(&conn)?;
                client
                    .execute_workflow(&wf, serde_json::json!({}))
                    .await
                    .map_err(|e| e.to_string())
            }
            .await;
            running_again.set(false);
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

    let run_again_button = move || {
        view! {
            <Button
                variant="default"
                loading=running_again
                disabled=Signal::derive(move || workflow_name.get().is_empty())
                on_click=Callback::new(move |_| run_again())
            >
                "Run again"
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
                    {run_again_button}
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
                            actions=Box::new(move || view! { {run_again_button} }.into_any())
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
                                    StartedBy::Trigger { label, href: Some(href) } => view! {
                                        <a class="app-link" href=href>{label}</a>
                                    }
                                    .into_any(),
                                    StartedBy::Trigger { label, href: None } => {
                                        view! { {label} }.into_any()
                                    }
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
            // A click on a task opens its doc (CLOACINA-T-1546).
            <Show when=move || !task_graph.get().is_empty()>
                <div data-testid="execution-graph">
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
                        view! {
                            <Graph nodes=nodes edges=edges direction="LR" on_select=open_task_doc />
                        }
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
                                    each=move || table_tasks.get()
                                    key=|t| (
                                        t.id.clone(),
                                        t.status.clone(),
                                        t.attempt,
                                        t.wait_reason.clone().map(|w| w.message),
                                    )
                                    children=move |t| {
                                        let start = t.started_at.clone().unwrap_or_else(|| t.created_at.clone());
                                        let end = t.completed_at.clone();
                                        let task = local_id(&t.task_name);
                                        let open_doc = {
                                            let task = task.clone();
                                            move |_| open_task_doc.run(task.clone())
                                        };
                                        view! {
                                            <tr>
                                                // The name opens the doc of the
                                                // task (CLOACINA-T-1546). The
                                                // other cells keep their own
                                                // controls.
                                                <td>
                                                    <button
                                                        type="button"
                                                        class="app-textbtn"
                                                        title="Read the doc of this task"
                                                        on:click=open_doc
                                                    >
                                                        {task}
                                                    </button>
                                                </td>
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

            <DocPanel
                open=doc_open
                title=Signal::derive(move || doc_task.get().unwrap_or_default())
                docs=task_docs
                unavailable=docs_missing
            />
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cloacina_api_types::ExecutionTrigger;

    /// The detail of a server that sends `body` with the fields that every
    /// server sends.
    fn detail(body: serde_json::Value) -> ExecutionDetailBody {
        let mut all = serde_json::json!({
            "tenant_id": "public",
            "execution_id": "0a1b",
            "status": "Completed",
        });
        all.as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        serde_json::from_value(all).unwrap()
    }

    fn trigger(kind: &str, name: Option<&str>, cron: Option<&str>) -> serde_json::Value {
        serde_json::to_value(ExecutionTrigger {
            id: "s1".into(),
            schedule_type: kind.into(),
            workflow_name: "load".into(),
            cron_expression: cron.map(Into::into),
            trigger_name: name.map(Into::into),
        })
        .unwrap()
    }

    /// The version `version` of the package `load`, with the UUID `id`.
    fn ran(id: &str, version: &str) -> ExecutionPackage {
        ExecutionPackage {
            package_name: "load".into(),
            version: version.into(),
            package_id: id.into(),
            source: None,
        }
    }

    /// The detail the server gives for a version of `load`, with the fields
    /// that every server sends.
    fn fetched(id: &str, version: &str) -> WorkflowDetail {
        serde_json::from_value(serde_json::json!({
            "tenant_id": "public",
            "id": id,
            "package_name": "load",
            "workflow_name": "load_workflow",
            "version": version,
            "description": null,
            "tasks": [],
            "created_at": "2026-01-01T00:00:00Z",
            "build_status": "success",
            "build_error": null,
        }))
        .unwrap()
    }

    fn node(id: &str, deps: &[&str]) -> WorkflowTaskNode {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "dependencies": deps,
            "description": null,
        }))
        .unwrap()
    }

    fn row(name: &str) -> TaskExecutionDetail {
        serde_json::from_value(serde_json::json!({
            "id": name,
            "task_name": format!("public::load::load_workflow::{name}"),
            "status": "Completed",
            "started_at": null,
            "completed_at": null,
            "attempt": 1,
            "max_attempts": 1,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "sub_status": null,
            "last_error": null,
            "error_details": null,
            "log_url": null,
        }))
        .unwrap()
    }

    fn names(rows: &[TaskExecutionDetail]) -> Vec<String> {
        rows.iter().map(|t| local_id(&t.task_name)).collect()
    }

    #[test]
    fn the_task_rows_follow_the_task_graph_then_the_name() {
        // extract first; then audit and clean, free at the same step, by
        // name; then load, which waits for both.
        let graph = [
            node("load", &["clean", "audit"]),
            node("clean", &["extract"]),
            node("audit", &["extract"]),
            node("extract", &[]),
        ];
        let rows = ["audit", "clean", "extract", "load"].map(row).to_vec();
        assert_eq!(
            names(&in_graph_order(rows, &graph)),
            ["extract", "audit", "clean", "load"]
        );
    }

    #[test]
    fn rows_the_graph_does_not_name_come_last_in_the_server_order() {
        let graph = [node("b", &["a"]), node("a", &["outside"])];
        let rows = ["y", "b", "x", "a"].map(row).to_vec();
        assert_eq!(names(&in_graph_order(rows, &graph)), ["a", "b", "y", "x"]);
        // With no graph (not loaded yet, or an old package) the rows stay.
        let rows = ["b", "a"].map(row).to_vec();
        assert_eq!(names(&in_graph_order(rows, &[])), ["b", "a"]);
    }

    #[test]
    fn the_docs_show_for_the_version_that_ran_in_service_or_not() {
        // The server gives the detail of the version that ran, whichever
        // version is in service now.
        let ran = ran("p1", "1.0.0");
        assert_eq!(
            docs_unavailable(Some(&ran), Some(&fetched("p1", "1.0.0"))),
            None
        );
    }

    #[test]
    fn the_docs_are_not_available_when_the_version_is_not_known() {
        // An execution from before version pins names no version.
        let reason = docs_unavailable(None, None).unwrap();
        assert!(reason.contains("does not name"), "{reason}");
        // The version, or its package, was deleted.
        let reason = docs_unavailable(Some(&ran("p1", "1.0.0")), None).unwrap();
        assert!(
            reason.contains("no longer has version 1.0.0 of load"),
            "{reason}"
        );
        // A deleted version, uploaded again with the same number, is another
        // upload.
        let reason =
            docs_unavailable(Some(&ran("p1", "1.0.0")), Some(&fetched("p9", "1.0.0"))).unwrap();
        assert!(reason.contains("deleted and uploaded again"), "{reason}");
    }

    #[test]
    fn a_manual_execution_says_manual() {
        let d = detail(serde_json::json!({ "trigger_origin": "manual", "trigger": null }));
        assert_eq!(started_by(&d, None), StartedBy::Origin("manual".into()));
    }

    #[test]
    fn an_execution_links_the_trigger_that_the_server_names() {
        let named = detail(serde_json::json!({
            "trigger_origin": null,
            "trigger": trigger("trigger", Some("on file"), None),
        }));
        assert_eq!(
            started_by(&named, None),
            StartedBy::Trigger {
                label: "on file".into(),
                href: Some("/triggers/s1".into()),
            }
        );

        let cron = detail(serde_json::json!({
            "trigger": trigger("cron", None, Some("0 * * * *")),
        }));
        assert_eq!(
            started_by(&cron, None),
            StartedBy::Trigger {
                label: "cron 0 * * * *".into(),
                href: Some("/triggers/s1".into()),
            }
        );
    }

    #[test]
    fn a_deleted_trigger_keeps_its_name_and_has_no_link() {
        let named = detail(serde_json::json!({
            "trigger": trigger("trigger", Some("on file"), None),
        }));
        assert_eq!(
            started_by(&named, Some("s1")),
            StartedBy::Trigger {
                label: "on file".into(),
                href: None,
            }
        );
        // The answer for the schedule of another execution takes no link away.
        assert_eq!(
            started_by(&named, Some("s2")),
            StartedBy::Trigger {
                label: "on file".into(),
                href: Some("/triggers/s1".into()),
            }
        );
    }

    #[test]
    fn a_schedule_with_no_trigger_page_is_plain_text() {
        let d = detail(serde_json::json!({
            "trigger": trigger("backfill", None, Some("0 * * * *")),
        }));
        assert_eq!(
            started_by(&d, None),
            StartedBy::Trigger {
                label: "backfill".into(),
                href: None,
            }
        );
    }

    #[test]
    fn started_by_is_unknown_when_the_server_names_nothing() {
        // A server from before the field sends neither.
        assert_eq!(
            started_by(&detail(serde_json::json!({})), None),
            StartedBy::Unknown
        );
        // Code started the execution.
        let code = detail(serde_json::json!({ "trigger_origin": null, "trigger": null }));
        assert_eq!(started_by(&code, None), StartedBy::Unknown);
    }
}
