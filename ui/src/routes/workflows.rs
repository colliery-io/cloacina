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

//! Workflows list (Aurora Dark spec 06; reshaped by UAT round 1,
//! CLOACI-T-0938): a headed table — package, version, tasks, updated,
//! recent-run dots — with the same left-justified, labeled action columns
//! as /triggers ("Pause", "Run") so every clickable is self-explanatory. Each
//! row is a link to its workflow (CLOACINA-T-1538). A package with no version
//! in service has a row too, with its build state and no actions
//! (CLOACINA-T-1636).

use aurora_leptos::components::{
    Button, Empty, IconPause, IconPlay, Loading, PageHeader, Pill, RelativeTime, Table,
};
use aurora_leptos::tokens::token;
use aurora_leptos::widgets::BuildStatusBadge;
use leptos::prelude::*;

use cloacina_api_types::{ExecutionSummary, ListExecutionsQuery, WorkflowSummary};

use crate::auth::{client_for, use_auth};
use crate::components::{RunCircles, RunWorkflowModal};
use crate::data::poll_resource;
use crate::nav::{workflow_href, workflow_suffix};

/// The build state of a row with no version in service: `pending`, `building`
/// or `failed`. `None` for a package in service.
pub(crate) fn unbuilt_status(w: &WorkflowSummary) -> Option<String> {
    w.build_status.clone().filter(|s| s != "success")
}

/// The mark of a built package that no server has loaded: `not loaded` when
/// its last load failed, `loading` before its first load. `None` for a loaded
/// package (CLOACINA-T-1665).
pub(crate) fn load_mark(load_status: Option<&str>) -> Option<(&'static str, &'static str)> {
    match load_status {
        Some("failed") => Some(("not loaded", token::BAD)),
        Some("waiting") => Some(("loading", token::GOLD)),
        _ => None,
    }
}

/// The mark of a row whose package has no build and no task list. Only the
/// build tells if it is a workflow or a graph (CLOACINA-T-1659).
pub(crate) const KIND_NOT_KNOWN: &str = "kind not known yet";

/// True for a row with the mark [`KIND_NOT_KNOWN`].
pub(crate) fn kind_not_known(w: &WorkflowSummary) -> bool {
    w.tasks.is_empty() && unbuilt_status(w).is_some()
}

/// True for a row of the Workflows list. A package in service with no task
/// is a graph package, and is not in the list. A package with no build, or
/// whose load failed, can have no task list yet, and is in the list.
pub(crate) fn is_listed(w: &WorkflowSummary) -> bool {
    !w.tasks.is_empty() || unbuilt_status(w).is_some() || load_failed(w)
}

/// True for a built package whose last load failed.
pub(crate) fn load_failed(w: &WorkflowSummary) -> bool {
    w.load_status.as_deref() == Some("failed")
}

#[component]
pub fn Workflows() -> impl IntoView {
    let auth = use_auth();

    let workflows = poll_resource(|c| async move { c.list_workflows_with_unbuilt(None).await });
    let recent = poll_resource(|c| async move {
        c.list_executions(
            &ListExecutionsQuery {
                status: None,
                workflow: None,
                limit: Some(200),
                offset: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
    });

    let items = Signal::derive(move || {
        workflows
            .get()
            .and_then(|r| r.ok())
            .map(|r| r.items.into_iter().filter(is_listed).collect::<Vec<_>>())
            .unwrap_or_default()
    });
    let loading = Signal::derive(move || workflows.get().is_none());
    let runs_by_workflow = Signal::derive(move || {
        let mut m = std::collections::HashMap::<String, Vec<ExecutionSummary>>::new();
        for e in recent
            .get()
            .and_then(|r| r.ok())
            .map(|r| r.items)
            .unwrap_or_default()
        {
            m.entry(e.workflow_name.clone()).or_default().push(e);
        }
        m
    });

    let run_open = RwSignal::new(false);
    let run_target = RwSignal::new(Option::<(String, String)>::None);
    let pausing = RwSignal::new(false);

    let toggle_pause = move |name: String, to_paused: bool| {
        let Some(conn) = auth.connection() else {
            return;
        };
        pausing.set(true);
        leptos::task::spawn_local(async move {
            if let Ok(client) = client_for(&conn) {
                let _ = if to_paused {
                    client.pause_workflow(&name, None).await
                } else {
                    client.resume_workflow(&name, None).await
                };
            }
            pausing.set(false);
        });
    };

    view! {
        <div class="app-page">
            <PageHeader
                title="Workflows"
                sub="Registered packages and their recent executions."
                actions=Box::new(move || view! {
                    <Show when=move || auth.can_write()>
                        <Button href="/workflows/upload">"↑ Upload package"</Button>
                    </Show>
                }.into_any())
            />

            <Show
                when=move || !loading.get()
                fallback=|| view! { <Loading label="Loading workflows…" /> }
            >
                <Show
                    when=move || !items.get().is_empty()
                    fallback=|| view! {
                        <Empty
                            message="No workflows yet."
                            hint="Upload a package, or run `cloacinactl package upload <file>.cloacina`."
                            href="/workflows/upload"
                            link="Upload package"
                        />
                    }
                >
                    <div class="app-panel app-panel--flush">
                        <Table label="Workflows">
                            <thead>
                                <tr>
                                    <th>"Package / workflow"</th>
                                    <th>"Version"</th>
                                    <th>"Tasks"</th>
                                    <th>"Updated"</th>
                                    <th>"Recent executions"</th>
                                    <th class="app-w-action">"Pause"</th>
                                    <th class="app-w-action">"Run"</th>
                                </tr>
                            </thead>
                            <tbody>
                                <For
                                    each=move || items.get()
                                    key=|w| (w.id.clone(), w.paused, w.version.clone(), w.build_status.clone(), w.load_status.clone())
                                    children=move |w| {
                                        let unbuilt = unbuilt_status(&w);
                                        let in_service = unbuilt.is_none();
                                        let kind_not_known = kind_not_known(&w);
                                        let pkg_for_pause = w.package_name.clone();
                                        let pkg_for_run = w.package_name.clone();
                                        let wf_for_run = w.workflow_name.clone();
                                        let paused = w.paused;
                                        // Reactive: the executions request can land after
                                        // the workflows one, and the row is keyed without it.
                                        let wf_for_runs = w.workflow_name.clone();
                                        let runs = move || {
                                            let runs = runs_by_workflow
                                                .get()
                                                .get(&wf_for_runs)
                                                .cloned()
                                                .unwrap_or_default();
                                            view! { <RunCircles runs=runs /> }
                                        };
                                        view! {
                                            <tr class="cl-table__row--click app-linkrow">
                                                <td>
                                                    <span class="app-row app-row--tight">
                                                        <span class="app-square app-square--lg app-square--ice"></span>
                                                        <a class="app-name app-rowlink" href=workflow_href(&w.package_name)>
                                                            {w.package_name.clone()}
                                                        </a>
                                                        {workflow_suffix(&w.package_name, &w.workflow_name).map(|s| view! {
                                                            <span class="app-meta app-muted">{s}</span>
                                                        })}
                                                        <Show when=move || paused>
                                                            <Pill color=token::GOLD>"paused"</Pill>
                                                        </Show>
                                                        {unbuilt.map(|status| view! { <BuildStatusBadge status=status /> })}
                                                        {kind_not_known.then(|| view! {
                                                            <span title="The build tells if this package is a workflow or a graph.">
                                                                <Pill color=token::MUTED>{KIND_NOT_KNOWN}</Pill>
                                                            </span>
                                                        })}
                                                        {load_mark(w.load_status.as_deref()).map(|(text, color)| view! {
                                                            <span title=w.load_error.clone().unwrap_or_default()>
                                                                <Pill color=color>{text}</Pill>
                                                            </span>
                                                        })}
                                                    </span>
                                                    {w.description.clone().map(|d| view! {
                                                        <div class="app-desc app-ellipsis" title=d.clone()>{d.clone()}</div>
                                                    })}
                                                </td>
                                                <td>
                                                    <Pill color=token::VIOLET>{format!("v{}", w.version)}</Pill>
                                                </td>
                                                <td class="app-meta app-meta--md">
                                                    {if in_service { w.tasks.len().to_string() } else { "—".to_string() }}
                                                </td>
                                                <td class="app-meta app-meta--sm">
                                                    <RelativeTime iso=w.created_at.clone() />
                                                </td>
                                                <td>{runs}</td>
                                                // Pause column — headed, left-justified.
                                                <td>
                                                    <Show when=move || in_service && auth.can_write()>
                                                        {
                                                            let pkg = pkg_for_pause.clone();
                                                            view! {
                                                                <Button
                                                                    variant="subtle"
                                                                    size="xs"
                                                                    aria_label=if paused { "Resume workflow" } else { "Pause workflow" }
                                                                    title=if paused {
                                                                        "Resume — allow new executions"
                                                                    } else {
                                                                        "Pause — refuse new executions"
                                                                    }
                                                                    disabled=pausing
                                                                    on_click=Callback::new(move |_| toggle_pause(pkg.clone(), !paused))
                                                                >
                                                                    {if paused {
                                                                        view! { <span class="app-hue app-ok"><IconPlay size=16 /></span> }.into_any()
                                                                    } else {
                                                                        view! { <span class="app-hue app-gold"><IconPause size=16 /></span> }.into_any()
                                                                    }}
                                                                </Button>
                                                            }
                                                        }
                                                    </Show>
                                                </td>
                                                // Run column — headed, left-justified, larger icon.
                                                <td>
                                                    <Show when=move || in_service && auth.can_write()>
                                                        {
                                                            let pkg = pkg_for_run.clone();
                                                            let wf = wf_for_run.clone();
                                                            view! {
                                                                <Button
                                                                    variant="subtle"
                                                                    size="xs"
                                                                    aria_label="Run workflow"
                                                                    title="Run this workflow now (opens the typed-input form)"
                                                                    on_click=Callback::new(move |_| {
                                                                        run_target.set(Some((pkg.clone(), wf.clone())));
                                                                        run_open.set(true);
                                                                    })
                                                                >
                                                                    <span class="app-hue app-ice"><IconPlay size=18 /></span>
                                                                </Button>
                                                            }
                                                        }
                                                    </Show>
                                                </td>
                                            </tr>
                                        }
                                    }
                                />
                            </tbody>
                        </Table>
                    </div>
                </Show>
            </Show>

            <RunWorkflowModal open=run_open target=run_target />
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn built(tasks: &[&str], load_status: Option<&str>) -> WorkflowSummary {
        serde_json::from_value(serde_json::json!({
            "id": "p1", "package_name": "first", "workflow_name": "first",
            "version": "0.1.0", "description": null, "tasks": tasks,
            "created_at": "", "build_status": "success", "load_status": load_status,
        }))
        .unwrap()
    }

    #[test]
    fn a_package_whose_load_failed_is_listed_with_its_mark() {
        // The first version of a Python package has no tasks before its load.
        let failed = built(&[], Some("failed"));
        assert!(is_listed(&failed));
        assert_eq!(
            load_mark(failed.load_status.as_deref()),
            Some(("not loaded", token::BAD))
        );
        assert_eq!(load_mark(Some("waiting")), Some(("loading", token::GOLD)));
    }

    #[test]
    fn a_package_with_no_build_and_no_task_has_a_kind_that_is_not_known() {
        let row = |tasks: &[&str], build_status: &str| WorkflowSummary {
            build_status: Some(build_status.into()),
            ..built(tasks, None)
        };
        for build_status in ["pending", "building", "failed"] {
            assert!(kind_not_known(&row(&[], build_status)), "{build_status}");
            assert!(is_listed(&row(&[], build_status)), "{build_status}");
        }
        // The task list of a Python package is there before its build.
        assert!(!kind_not_known(&row(&["a"], "pending")));
        assert!(!kind_not_known(&built(&[], Some("failed"))));
        assert!(!kind_not_known(&built(&["a"], None)));
    }

    #[test]
    fn a_loaded_package_and_one_of_an_older_server_have_no_mark() {
        assert_eq!(load_mark(Some("loaded")), None);
        assert_eq!(load_mark(None), None);
        // A graph package has no task: it is on the graphs page.
        assert!(!is_listed(&built(&[], Some("loaded"))));
        assert!(!is_listed(&built(&[], None)));
        assert!(is_listed(&built(&["a"], None)));
    }
}
