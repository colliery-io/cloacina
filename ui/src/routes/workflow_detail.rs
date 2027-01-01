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

//! Workflow detail — operational view (CLOACI-T-0764), parity port of
//! `WorkflowDetail.tsx`: header with build badge + run/pause/delete,
//! build-error alert, task graph (pack graph.rs), named instances
//! (CLOACI-T-0927, read-only). The tabs are Current execution, Operational
//! history and Docs (the workflow doc); the selected one is in `?tab=`
//! (CLOACINA-T-1538). A click on a task of the graph opens
//! a panel with the task doc (CLOACINA-T-1533): the shared `DocPanel`, which
//! the execution page also opens (CLOACINA-T-1546). The reliability overlays and chart panels
//! (StatusStrip, RunHeatmap, TaskHealthTable, CombinedTimeline, ScheduleCard,
//! InputsCard, TaskCodeModal) are Wave-4 work (CLOACI-T-0935).

use aurora_leptos::components::{
    Alert, Button, ConfirmDialog, Empty, List, ListItem, Loading, PageHeader, Panel, Pill,
    RelativeTime, StatTile, TabPanel, Table, Tabs,
};
use aurora_leptos::graph::{Graph, GraphEdge, GraphNode};
use aurora_leptos::tokens::token;
use aurora_leptos::widgets::BuildStatusBadge;
use leptos::prelude::*;
use leptos_router::hooks::{use_location, use_navigate, use_params_map};

use cloacina_api_types::ExecutionTasksResponse;

use crate::auth::{client_for, use_auth};
use crate::components::{CountCell, DocPanel, NoDocs, RunWorkflowModal, doc_text, task_doc};
use crate::data::poll_resource;
use crate::markdown::Markdown;
use crate::nav::{UrlTabs, url_tabs, use_url_tab, workflow_label};
use crate::routes::execution_detail::ExecutionView;
use crate::routes::workflows::load_mark;
use crate::util::sentence_parts;

/// The tabs of the page. The current execution is the tab of the plain URL.
const TABS: UrlTabs = &[
    ("current", "Current execution"),
    ("history", "Operational history"),
    ("docs", "Docs"),
];

fn ts_ms(ts: &str) -> Option<f64> {
    let v = js_sys::Date::parse(ts);
    (!v.is_nan()).then_some(v)
}

/// Per-task aggregate over the analyzed runs (UAT round 3, T-0938): exit-type
/// counts, retry count, and mean start-offset/duration with sample stddev.
#[derive(Clone, PartialEq)]
struct TaskAgg {
    name: String,
    completed: u32,
    failed: u32,
    skipped: u32,
    other: u32,
    retried: u32,
    /// Mean start offset from execution start, seconds (completed samples).
    avg_start: f64,
    /// Mean duration in seconds (completed samples) and its sample stddev.
    avg_dur: f64,
    sd_dur: f64,
    samples: u32,
}

fn aggregate_tasks(resps: &[ExecutionTasksResponse]) -> Vec<TaskAgg> {
    #[derive(Default)]
    struct Acc {
        completed: u32,
        failed: u32,
        skipped: u32,
        other: u32,
        retried: u32,
        starts: Vec<f64>,
        durs: Vec<f64>,
    }
    // Aggregate under the short task name (last `::` segment) — the
    // fully-qualified form is noise at this level.
    let short = |n: &str| n.rsplit("::").next().unwrap_or(n).to_string();
    let mut by_task = std::collections::BTreeMap::<String, Acc>::new();
    for r in resps {
        let exec_start = r
            .tasks
            .iter()
            .filter_map(|t| ts_ms(t.started_at.as_deref().unwrap_or(&t.created_at)))
            .fold(f64::INFINITY, f64::min);
        for t in &r.tasks {
            let a = by_task.entry(short(&t.task_name)).or_default();
            let status = t.status.to_lowercase();
            match status.as_str() {
                "completed" | "success" => a.completed += 1,
                "failed" | "error" => a.failed += 1,
                "skipped" => a.skipped += 1,
                _ => a.other += 1,
            }
            if t.attempt > 1 {
                a.retried += 1;
            }
            if matches!(status.as_str(), "completed" | "success") {
                let start = ts_ms(t.started_at.as_deref().unwrap_or(&t.created_at));
                let end = ts_ms(t.completed_at.as_deref().unwrap_or(&t.updated_at));
                if let (Some(s), Some(e)) = (start, end)
                    && e >= s
                {
                    a.durs.push((e - s) / 1000.0);
                    if exec_start.is_finite() {
                        a.starts.push((s - exec_start) / 1000.0);
                    }
                }
            }
        }
    }
    let mean = |v: &[f64]| {
        if v.is_empty() {
            0.0
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    by_task
        .into_iter()
        .map(|(name, a)| {
            let avg_dur = mean(&a.durs);
            let sd_dur = if a.durs.len() > 1 {
                (a.durs.iter().map(|d| (d - avg_dur).powi(2)).sum::<f64>()
                    / (a.durs.len() - 1) as f64)
                    .sqrt()
            } else {
                0.0
            };
            TaskAgg {
                name,
                completed: a.completed,
                failed: a.failed,
                skipped: a.skipped,
                other: a.other,
                retried: a.retried,
                avg_start: mean(&a.starts),
                avg_dur,
                sd_dur,
                samples: a.durs.len() as u32,
            }
        })
        .collect()
}

#[component]
pub fn WorkflowDetail() -> impl IntoView {
    let auth = use_auth();
    let navigate = StoredValue::new(use_navigate());
    let params = use_params_map();
    // The path has a package name, or a package id: the link of the upload
    // page has the id. The page shows and sends the name of the answer
    // (CLOACINA-T-1659).
    let key = Signal::derive(move || params.read().get("name").unwrap_or_default());

    let detail = poll_resource(move |c| {
        let key = key.get();
        async move { c.get_workflow(&key, None).await }
    });
    let data = Signal::derive(move || detail.get().and_then(|r| r.ok()));
    let loading = Signal::derive(move || detail.get().is_none());
    let package = Signal::derive(move || data.get().map(|d| d.package_name).unwrap_or_default());
    // Only a built package can run.
    let built = Signal::derive(move || {
        data.with(|d| d.as_ref().is_some_and(|d| d.build_status == "success"))
    });
    let wf_name = Signal::derive(move || {
        data.get()
            .map(|d| {
                if d.workflow_name.is_empty() {
                    d.package_name
                } else {
                    d.workflow_name
                }
            })
            .unwrap_or_else(|| key.get())
    });

    // Recent runs for the heatmap (last 40 of this workflow).
    let recent_runs_res = poll_resource(move |c| {
        let wf = wf_name.get();
        async move {
            c.list_executions(
                &cloacina_api_types::ListExecutionsQuery {
                    status: None,
                    workflow: Some(wf).filter(|w| !w.is_empty()),
                    limit: Some(40),
                    offset: Some(0),
                    ..Default::default()
                },
                None,
            )
            .await
        }
    });
    let recent_runs = Signal::derive(move || {
        recent_runs_res
            .get()
            .and_then(|r| r.ok())
            .map(|r| r.items)
            .unwrap_or_default()
    });

    let instances = poll_resource(move |c| {
        let wf = wf_name.get();
        async move {
            if wf.is_empty() {
                return Ok(None);
            }
            c.list_instances(&wf, Some(100), Some(0), None)
                .await
                .map(Some)
        }
    });
    let instance_items = Signal::derive(move || {
        instances
            .get()
            .and_then(|r| r.ok())
            .flatten()
            .map(|r| r.items)
            .unwrap_or_default()
    });

    // ---- Operational-history aggregates (UAT round 3, T-0938): task rows
    // for the last 20 runs, refetched only when the run-ID set changes.
    let history_ids = Memo::new(move |_| {
        recent_runs
            .get()
            .iter()
            .take(20)
            .map(|e| e.id.clone())
            .collect::<Vec<_>>()
    });
    let task_rows = LocalResource::new(move || {
        let ids = history_ids.get();
        let conn = auth.connection();
        async move {
            let Some(conn) = conn else {
                return Vec::new();
            };
            let Ok(client) = client_for(&conn) else {
                return Vec::new();
            };
            let tenant = conn.tenant.clone();
            futures_util::future::join_all(ids.iter().map(|id| {
                let client = client.clone();
                let tenant = tenant.clone();
                let id = id.clone();
                async move { client.get_execution_tasks(&tenant, &id).await.ok() }
            }))
            .await
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
        }
    });
    let task_aggs = Signal::derive(move || aggregate_tasks(&task_rows.get().unwrap_or_default()));
    let runs_analyzed = Signal::derive(move || task_rows.get().unwrap_or_default().len());

    // Dual views (UAT round 1, T-0938): current/most-recent execution is the
    // DEFAULT view (UAT round 2); operational history sits behind the second
    // tab, same orientation as GraphDetail. Prefer a live run.
    // The tab is in `?tab=` (CLOACINA-T-1538).
    let view_mode = use_url_tab(TABS);
    let path = use_location().pathname;
    let current_exec_id = Signal::derive(move || {
        let runs = recent_runs.get();
        runs.iter()
            .find(|e| {
                matches!(
                    e.status.to_lowercase().as_str(),
                    "running" | "pending" | "queued"
                )
            })
            .or_else(|| runs.first())
            .map(|e| e.id.clone())
    });

    let exec_open = RwSignal::new(false);
    let exec_target = RwSignal::new(Option::<(String, String)>::None);
    let del_open = RwSignal::new(false);
    let del_error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);

    let toggle_pause = move || {
        let Some(d) = data.get_untracked() else {
            return;
        };
        let Some(conn) = auth.connection() else {
            return;
        };
        busy.set(true);
        leptos::task::spawn_local(async move {
            if let Ok(client) = client_for(&conn) {
                let _ = if d.paused {
                    client.resume_workflow(&d.package_name, None).await
                } else {
                    client.pause_workflow(&d.package_name, None).await
                };
            }
            busy.set(false);
        });
    };

    let do_delete = move || {
        let Some(d) = data.get_untracked() else {
            return;
        };
        let Some(conn) = auth.connection() else {
            return;
        };
        busy.set(true);
        del_error.set(String::new());
        leptos::task::spawn_local(async move {
            let result = async {
                let client = client_for(&conn)?;
                client
                    .delete_workflow(&d.package_name, &d.version, None)
                    .await
                    .map_err(|e| e.to_string())
            }
            .await;
            busy.set(false);
            match result {
                Ok(_) => navigate.with_value(|nav| nav("/workflows", Default::default())),
                Err(e) => del_error.set(e),
            }
        });
    };

    let paused = Signal::derive(move || data.get().map(|d| d.paused).unwrap_or(false));

    // CLOACINA-T-1533: the workflow doc, and the doc of the task whose node
    // was clicked. Memos, so a poll that brings the same doc draws nothing.
    let workflow_doc = Memo::new(move |_| doc_text(data.get().and_then(|d| d.workflow_doc)));
    let doc_task = RwSignal::new(None::<String>);
    let doc_open = RwSignal::new(false);
    let task_docs = Memo::new(move |_| {
        let id = doc_task.get().unwrap_or_default();
        data.with(|d| {
            d.as_ref()
                .map(|d| task_doc(&d.task_graph, &id))
                .unwrap_or_default()
        })
    });
    let open_task_doc = Callback::new(move |id: String| {
        doc_task.set(Some(id));
        doc_open.set(true);
    });

    let header = move || {
        view! {
            <PageHeader
                title=workflow_label(&package.get(), &wf_name.get())
                back_href="/workflows"
                back_label="Workflows"
                meta=Box::new(move || view! {
                    <Show when=move || paused.get()>
                        <Pill color=token::GOLD>"⏸ paused"</Pill>
                    </Show>
                    {move || data.get().map(|d| view! {
                        <BuildStatusBadge status=d.build_status.clone() />
                        // CLOACINA-T-1665: built, and not loaded.
                        {load_mark(d.load_status.as_deref()).map(|(text, color)| view! {
                            <Pill color=color>{text}</Pill>
                        })}
                        <span class="app-meta app-meta--md app-faint">
                            {format!("v{} · created ", d.version)}
                            <RelativeTime iso=d.created_at.clone() />
                            // CLOACINA-T-1123: what the code declares and
                            // what its executions get now.
                            {d.priority.map(|p| crate::util::priority_label(p.asked, p.given))}
                        </span>
                        {d.priority_notice.clone().map(|notice| view! {
                            <span class="app-meta app-meta--md" style=format!("color:{}", token::GOLD)>
                                {notice}
                            </span>
                        })}
                    })}
                }.into_any())
                actions=Box::new(move || view! {
                    <Show when=move || built.get() && auth.can_write()>
                        <Button on_click=Callback::new(move |_| {
                            exec_target.set(Some((package.get_untracked(), wf_name.get_untracked())));
                            exec_open.set(true);
                        })>
                            "Run"
                        </Button>
                        <Button variant="default" loading=busy on_click=Callback::new(move |_| toggle_pause())>
                            {move || if paused.get() { "▸ Resume" } else { "⏸ Pause" }}
                        </Button>
                    </Show>
                    <Button variant="subtle" bad=true on_click=Callback::new(move |_| del_open.set(true))>
                        "Delete"
                    </Button>
                }.into_any())
            />
        }
    };

    // Run-level summary strip (UAT round 3).
    let summary = move || {
        let runs = recent_runs.get();
        let done: Vec<_> = runs
            .iter()
            .filter(|r| !r.status.eq_ignore_ascii_case("running"))
            .collect();
        let ok = done
            .iter()
            .filter(|r| r.status.eq_ignore_ascii_case("completed"))
            .count();
        let rate = if done.is_empty() {
            "—".to_string()
        } else {
            format!("{:.0}%", 100.0 * ok as f64 / done.len() as f64)
        };
        let walls: Vec<f64> = runs
            .iter()
            .filter_map(|r| {
                let s = ts_ms(&r.started_at)?;
                let e = ts_ms(r.completed_at.as_deref()?)?;
                (e >= s).then_some((e - s) / 1000.0)
            })
            .collect();
        let avg_wall = if walls.is_empty() {
            "—".to_string()
        } else {
            format!("{:.1}s", walls.iter().sum::<f64>() / walls.len() as f64)
        };
        let failed = done.len().saturating_sub(ok);
        let rate_color = if rate.starts_with("100") {
            token::OK
        } else {
            token::GOLD
        };
        let failed_color = if failed > 0 {
            token::BAD
        } else {
            "var(--fainter)"
        };
        view! {
            <div class="app-grid-4">
                <StatTile label="Executions analyzed" value=runs_analyzed.get().to_string() />
                <StatTile label="Success rate" value=rate color=rate_color />
                <StatTile label="Avg wall-clock" value=avg_wall color=token::ICE />
                <StatTile label="Failed executions" value=failed.to_string() color=failed_color />
            </div>
        }
    };

    // Exit types per task (UAT round 3).
    let outcomes = move || {
        let aggs = task_aggs.get();
        if aggs.is_empty() {
            return view! { <Empty message="No executions to aggregate yet." /> }.into_any();
        }
        view! {
            <Table label="Task outcomes">
                <thead>
                    <tr>
                        <th>"Task"</th>
                        <th>"Completed"</th>
                        <th>"Failed"</th>
                        <th>"Skipped"</th>
                        <th>"Other"</th>
                        <th>"Retried"</th>
                        <th>"Avg duration"</th>
                    </tr>
                </thead>
                <tbody>
                    {aggs
                        .into_iter()
                        .map(|a| {
                            let dur = if a.samples == 0 {
                                "—".to_string()
                            } else if a.sd_dur > 0.05 {
                                format!("{:.1}s ± {:.1}s", a.avg_dur, a.sd_dur)
                            } else {
                                format!("{:.1}s", a.avg_dur)
                            };
                            view! {
                                <tr>
                                    <td class="app-mono app-small app-fg">{a.name.clone()}</td>
                                    <td><CountCell n=a.completed color=token::OK /></td>
                                    <td><CountCell n=a.failed color=token::BAD /></td>
                                    <td><CountCell n=a.skipped color=token::SKIP /></td>
                                    <td><CountCell n=a.other color=token::GOLD /></td>
                                    <td><CountCell n=a.retried color=token::GOLD /></td>
                                    <td class="app-count cl-tnum app-fg2">{dur}</td>
                                </tr>
                            }
                        })
                        .collect_view()}
                </tbody>
            </Table>
        }
        .into_any()
    };

    // Average timing gantt with variance (UAT round 3).
    let timing = move || {
        let mut aggs = task_aggs.get();
        aggs.retain(|a| a.samples > 0);
        if aggs.is_empty() {
            return view! { <Empty message="No completed executions to average yet." /> }
                .into_any();
        }
        aggs.sort_by(|x, y| {
            x.avg_start
                .partial_cmp(&y.avg_start)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let total = aggs
            .iter()
            .map(|a| a.avg_start + a.avg_dur + a.sd_dur)
            .fold(0.0f64, f64::max)
            .max(0.001);
        view! {
            <div class="app-avg">
                {aggs
                    .into_iter()
                    .map(|a| {
                        let left = 100.0 * a.avg_start / total;
                        let width = (100.0 * a.avg_dur / total).max(0.8);
                        let band_start = a.avg_start + (a.avg_dur - a.sd_dur).max(0.0);
                        let band_left = 100.0 * band_start / total;
                        let band_width =
                            (100.0 * ((a.avg_start + a.avg_dur + a.sd_dur) - band_start) / total).max(0.0);
                        let has_band = a.sd_dur > 0.02;
                        let label = format!("{:.1}s ± {:.1}s", a.avg_dur, a.sd_dur);
                        view! {
                            <div class="app-avg__row">
                                <span class="app-avg__name app-ellipsis" title=a.name.clone()>{a.name.clone()}</span>
                                <div class="app-avg__track">
                                    // Offsets and widths are computed from the task times.
                                    <Show when=move || has_band>
                                        <div
                                            class="app-avg__band"
                                            style:left=format!("{band_left:.2}%")
                                            style:width=format!("{band_width:.2}%")
                                        ></div>
                                    </Show>
                                    <div
                                        class="app-avg__bar"
                                        style:left=format!("{left:.2}%")
                                        style:width=format!("{width:.2}%")
                                    ></div>
                                </div>
                                <span class="app-avg__label cl-tnum">{label}</span>
                            </div>
                        }
                    })
                    .collect_view()}
            </div>
        }
        .into_any()
    };

    let task_graph = move || {
        let d = data.get();
        let graph = d.as_ref().map(|d| d.task_graph.clone()).unwrap_or_default();
        if !graph.is_empty() {
            let nodes = graph
                .iter()
                .map(|n| GraphNode::new(n.id.clone(), n.id.clone()).color(token::ICE))
                .collect::<Vec<_>>();
            let edges = graph
                .iter()
                .flat_map(|n| {
                    n.dependencies.iter().map(move |dep| GraphEdge {
                        from: dep.clone(),
                        to: n.id.clone(),
                        active: false,
                    })
                })
                .collect::<Vec<_>>();
            view! {
                <div data-testid="workflow-graph">
                    <Graph nodes=nodes edges=edges direction="LR" on_select=open_task_doc />
                </div>
            }
            .into_any()
        } else {
            let tasks = d.map(|d| d.tasks).unwrap_or_default();
            if tasks.is_empty() {
                view! { <span class="app-hint">"No tasks."</span> }.into_any()
            } else {
                view! {
                    <List>
                        {tasks.into_iter().map(|t| view! { <ListItem>{t}</ListItem> }).collect_view()}
                    </List>
                }
                .into_any()
            }
        }
    };

    let instances_view = move || {
        view! {
            <Show
                when=move || !instance_items.get().is_empty()
                fallback=|| view! {
                    <Empty message="No named instances. Create one with `cloacinactl instance create`." />
                }
            >
                <Table label="Named instances">
                    <thead>
                        <tr>
                            <th>"Instance"</th>
                            <th>"Schedule"</th>
                            <th>"Params"</th>
                            <th>"Priority"</th>
                            <th>"Next fire"</th>
                        </tr>
                    </thead>
                    <tbody>
                        <For
                            each=move || instance_items.get()
                            key=|i| i.id.clone()
                            children=|i| {
                                let cron_pill = i.cron_expression.clone();
                                let params = i
                                    .params
                                    .as_ref()
                                    .map(|p| p.to_string())
                                    .unwrap_or_else(|| "—".into());
                                // CLOACINA-T-1123: asked, and given now.
                                let priority = i
                                    .priority
                                    .map(|p| format!("asked {}, given {}", p.asked, p.given))
                                    .unwrap_or_else(|| "—".into());
                                let priority_notice = i.priority_notice.clone().unwrap_or_default();
                                view! {
                                    <tr>
                                        <td class="app-mono app-small app-fg">{i.instance_name.clone()}</td>
                                        <td>
                                            <span class="app-row app-row--tight">
                                                <Pill color=if cron_pill.is_some() { token::TEAL } else { token::MUTED }>
                                                    {cron_pill.unwrap_or_else(|| "unscheduled".into())}
                                                </Pill>
                                                <Show when=move || i.paused>
                                                    <Pill color=token::GOLD>"⏸ paused"</Pill>
                                                </Show>
                                            </span>
                                        </td>
                                        <td>
                                            <span class="app-meta app-meta--sm app-muted app-ellipsis app-clip" title=params.clone()>
                                                {params.clone()}
                                            </span>
                                        </td>
                                        <td class="app-meta" title=priority_notice>{priority}</td>
                                        <td class="app-meta">
                                            {i.next_run_at.as_ref().map(|t| format!("next {t}")).unwrap_or_default()}
                                        </td>
                                    </tr>
                                }
                            }
                        />
                    </tbody>
                </Table>
            </Show>
        }
    };

    let history = move || {
        view! {
            <div class="app-col app-col--loose">
                {summary}
                <Panel title="Task outcomes" caption="exit types over the analyzed executions">{outcomes}</Panel>
                <Panel
                    title="Average task timing"
                    caption="mean start → duration across the analyzed executions · gold band = ±1σ"
                >
                    {timing}
                </Panel>
                <Panel title="Task graph" caption="click a task to read its doc">{task_graph}</Panel>
                // Recent executions (RunHeatmap, T-0935)
                <Panel title="Recent executions" caption="last 40 · bar height = duration · hover for detail">
                    {move || view! { <crate::charts::RunHeatmap runs=recent_runs.get() /> }}
                </Panel>
                // Named instances (T-0927, read-only)
                <Panel title="Named instances" caption="persistent param bindings, optionally scheduled">
                    {instances_view}
                </Panel>
            </div>
        }
    };

    let docs = move || {
        view! {
            <div class="app-panel" data-testid="workflow-docs">
                {move || match workflow_doc.get() {
                    Some(doc) => view! { <Markdown source=doc /> }.into_any(),
                    // CLOACINA-T-1546: how to add a doc, and the author guide.
                    None => view! {
                        <NoDocs
                            message="This workflow has no doc."
                            hint="Write a doc comment on the #[workflow] module, or the docstring of \
                                  the entry module of a Python package. Then publish a new version."
                        />
                    }
                    .into_any(),
                }}
            </div>
        }
    };

    let current = move || {
        view! {
            <Show
                when=move || current_exec_id.get().is_some()
                fallback=move || view! {
                    <Empty
                        message="No executions of this workflow yet."
                        hint=if built.get() {
                            "Start one with Run, or with `cloacinactl workflow run <workflow>`."
                        } else {
                            "This package has no build, so it cannot run."
                        }
                    />
                }
            >
                {move || {
                    let id = Signal::derive(move || current_exec_id.get().unwrap_or_default());
                    view! { <ExecutionView id=id embedded=true /> }
                }}
            </Show>
        }
    };

    view! {
        <Show
            when=move || !loading.get()
            fallback=|| view! { <Loading label="Loading workflow…" /> }
        >
            <Show
                when=move || data.get().is_some()
                fallback=|| view! { <Empty message="Workflow not found." /> }
            >
                <div class="app-page app-page--loose">
                    {header}

                    // Build error
                    <Show when=move || data.get().and_then(|d| d.build_error).is_some()>
                        <Alert title="Build error" color=token::BAD>
                            <span class="app-prewrap">
                                {move || data.get().and_then(|d| d.build_error).unwrap_or_default()}
                            </span>
                        </Alert>
                    </Show>

                    // CLOACINA-T-1617: why a pending package has no build
                    // yet. A warning, not a fault: the package has not failed.
                    // CLOACINA-T-1636: the server writes the reason for a
                    // terminal; the page shows it as a sentence, with the
                    // command in the mono face.
                    <Show when=move || data.get().and_then(|d| d.pending_reason).is_some()>
                        <Alert title="Pending" color=token::GOLD>
                            <span class="app-prewrap">
                                {move || {
                                    let reason = data.get().and_then(|d| d.pending_reason).unwrap_or_default();
                                    sentence_parts(&reason)
                                        .into_iter()
                                        .map(|(code, text)| view! { <span class:app-mono=code>{text}</span> })
                                        .collect_view()
                                }}
                            </span>
                        </Alert>
                    </Show>

                    // CLOACINA-T-1074: the compiler could not write the
                    // metadata document of this built package.
                    <Show when=move || data.get().and_then(|d| d.describe_error).is_some()>
                        <Alert title="Describe error" color=token::BAD>
                            <span class="app-prewrap">
                                {move || data.get().and_then(|d| d.describe_error).unwrap_or_default()}
                            </span>
                        </Alert>
                    </Show>

                    // CLOACINA-T-1075, CLOACINA-T-1665: why the server has not
                    // loaded this built package.
                    <Show when=move || data.get().and_then(|d| d.not_loaded_reason).is_some()>
                        <Alert title="Not loaded" color=token::BAD>
                            <span class="app-prewrap">
                                {move || data.get().and_then(|d| d.not_loaded_reason).unwrap_or_default()}
                            </span>
                        </Alert>
                    </Show>

                    // Views (UAT round 1, T-0938): the current execution is
                    // the default; operational history is the second tab,
                    // and the workflow doc the third. Each tab is a link.
                    {move || view! {
                        <Tabs tabs=url_tabs(&path.get(), TABS) value=view_mode label="Workflow views">
                            <TabPanel value="current">{current}</TabPanel>
                            <TabPanel value="history">{history}</TabPanel>
                            <TabPanel value="docs">{docs}</TabPanel>
                        </Tabs>
                    }}

                    // Modals
                    <DocPanel
                        open=doc_open
                        title=Signal::derive(move || doc_task.get().unwrap_or_default())
                        docs=task_docs
                    />
                    <RunWorkflowModal open=exec_open target=exec_target />
                    <ConfirmDialog
                        open=del_open
                        title="Delete workflow?"
                        confirm_label="Delete"
                        busy=busy
                        on_confirm=Callback::new(move |_| do_delete())
                        on_cancel=Callback::new(move |_| del_error.set(String::new()))
                    >
                        <div class="app-col">
                            <span class="app-text app-fg2">
                                {move || format!(
                                    "Delete {} v{}? This removes the package from the tenant.",
                                    package.get(),
                                    data.get().map(|d| d.version).unwrap_or_default()
                                )}
                            </span>
                            <Show when=move || !del_error.get().is_empty()>
                                <span class="app-error" role="alert">{move || del_error.get()}</span>
                            </Show>
                        </div>
                    </ConfirmDialog>
                </div>
            </Show>
        </Show>
    }
}
