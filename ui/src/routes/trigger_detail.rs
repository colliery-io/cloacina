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

//! Trigger detail (T-0654 / WS-6), parity port of `TriggerDetail.tsx`:
//! schedule fields + recent executions + Run. The workflow it fires is a
//! link to the workflow page (CLOACINA-T-1538). Enable/disable stays
//! read-only (no server toggle endpoint — an I-0124 non-goal), and recent
//! executions stay unlinked (rows carry a schedule-execution id, not a
//! workflow-execution id — the SDK/server gap noted in the task).
//!
//! The URL names the schedule by its id (CLOACINA-T-1570). An older URL names
//! it by trigger name or workflow name: the page opens the id URL of the one
//! schedule with that name, or lists the schedules when more than one has it,
//! since two cron schedules of one workflow share the workflow name.

use aurora_leptos::components::{
    Button, DetailList, Dot, Empty, KeyValue, Loading, PageHeader, Panel, Pill, Table,
};
use aurora_leptos::tokens::token;
use cloacina_api_types::{TriggerDetailResponse, TriggerScheduleSummary};
use leptos::prelude::*;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_navigate, use_params_map};

use crate::auth::{client_for, use_auth};
use crate::data::poll_resource;
use crate::nav::{
    WorkflowLink, is_schedule_id, trigger_href, trigger_label, use_workflow_packages,
};

/// The most schedules the list API gives in one page.
const LIST_LIMIT: i64 = 1000;

/// What the segment of the URL finds.
#[derive(Clone)]
enum Lookup {
    /// The schedule with the id in the URL.
    Schedule(Box<TriggerDetailResponse>),
    /// The schedules whose trigger name or workflow name is the name in the
    /// URL.
    Named(Vec<TriggerScheduleSummary>),
}

/// The schedules that a trigger name or a workflow name names, as the server
/// route by name matches them.
fn schedules_named(items: Vec<TriggerScheduleSummary>, name: &str) -> Vec<TriggerScheduleSummary> {
    items
        .into_iter()
        .filter(|s| s.trigger_name.as_deref() == Some(name) || s.workflow_name == name)
        .collect()
}

#[component]
pub fn TriggerDetail() -> impl IntoView {
    let auth = use_auth();
    let navigate = StoredValue::new(use_navigate());
    let params = use_params_map();
    let key = Signal::derive(move || params.read().get("name").unwrap_or_default());

    let lookup = poll_resource(move |c| {
        let key = key.get();
        async move {
            if is_schedule_id(&key) {
                c.get_trigger(&key, None)
                    .await
                    .map(|d| Lookup::Schedule(Box::new(d)))
            } else {
                c.list_triggers(Some(LIST_LIMIT), Some(0), None)
                    .await
                    .map(|r| Lookup::Named(schedules_named(r.items, &key)))
            }
        }
    });
    let data = Signal::derive(move || match lookup.get() {
        Some(Ok(Lookup::Schedule(d))) => Some(*d),
        _ => None,
    });
    let named = Signal::derive(move || match lookup.get() {
        Some(Ok(Lookup::Named(items))) => items,
        _ => Vec::new(),
    });
    let loading = Signal::derive(move || lookup.get().is_none());
    let packages = use_workflow_packages();

    // A name that names one schedule opens its id URL, in place of the old one.
    Effect::new(move |_| {
        if let [only] = named.get().as_slice() {
            let href = trigger_href(&only.id);
            navigate.with_value(|n| {
                n(
                    &href,
                    NavigateOptions {
                        replace: true,
                        ..Default::default()
                    },
                )
            });
        }
    });
    let title = Signal::derive(move || match data.get() {
        Some(d) => d.schedule.trigger_name.unwrap_or(d.schedule.workflow_name),
        None if is_schedule_id(&key.get()) => String::new(),
        None => key.get(),
    });

    let running = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let run_now = move || {
        let Some(workflow) = data.get_untracked().map(|d| d.schedule.workflow_name) else {
            return;
        };
        let Some(conn) = auth.connection() else {
            return;
        };
        running.set(true);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            let result = async {
                let client = client_for(&conn)?;
                client
                    .execute_workflow(&workflow, serde_json::json!({}))
                    .await
                    .map_err(|e| e.to_string())
            }
            .await;
            running.set(false);
            match result {
                Ok(res) => navigate.with_value(|n| {
                    n(
                        &format!("/executions/{}", res.execution_id),
                        Default::default(),
                    )
                }),
                Err(e) => error.set(e),
            }
        });
    };

    view! {
        <div class="app-page">
            {move || view! {
                <PageHeader
                    title=title.get()
                    back_href="/triggers"
                    back_label="Triggers"
                    actions=Box::new(move || view! {
                        <Show when=move || auth.can_write() && data.get().is_some()>
                            <Button loading=running on_click=Callback::new(move |_| run_now())>
                                "Run"
                            </Button>
                        </Show>
                    }.into_any())
                />
            }}

            <Show when=move || !error.get().is_empty()>
                <span class="app-error" role="alert">{move || error.get()}</span>
            </Show>

            <Show
                when=move || !loading.get()
                fallback=|| view! { <Loading label="Loading trigger…" /> }
            >
                <Show
                    when=move || data.get().is_some()
                    fallback=move || move || named_schedules(&key.get(), named.get())
                >
                    {move || data.get().map(|d| {
                        let is_cron = d.schedule.cron_expression.is_some();
                        let enabled = d.schedule.enabled;
                        view! {
                            <div class="app-panel app-col">
                                <div class="app-row">
                                    <Pill color=if is_cron { token::VIOLET } else { token::TEAL }>
                                        {if is_cron { "cron schedule" } else { "polling trigger" }}
                                    </Pill>
                                    <span class="app-row app-row--tight">
                                        <Dot color=if enabled { token::OK } else { token::FAINT } size=7 />
                                        <span class="app-small" class:app-fg2=enabled class:app-faint=!enabled>
                                            {if enabled { "enabled" } else { "disabled" }}
                                        </span>
                                    </span>
                                </div>
                                <DetailList mono=true>
                                    <KeyValue label="Fires workflow">
                                        <WorkflowLink
                                            workflow=d.schedule.workflow_name.clone()
                                            packages=packages
                                            class="app-link"
                                        />
                                    </KeyValue>
                                    {d.schedule.cron_expression.clone().map(|c| view! {
                                        <KeyValue label="Cron">{c}</KeyValue>
                                    })}
                                    {d.schedule.poll_interval_ms.map(|ms| view! {
                                        <KeyValue label="Polls">{format!("every {}ms", ms)}</KeyValue>
                                    })}
                                    {d.schedule.trigger_name.clone().map(|t| view! {
                                        <KeyValue label="Trigger">{t}</KeyValue>
                                    })}
                                </DetailList>
                            </div>

                            <Panel title="Recent executions">
                                {if d.recent_executions.is_empty() {
                                    view! { <span class="app-hint">"No recent executions."</span> }.into_any()
                                } else {
                                    view! {
                                        <Table mono=true label="Recent executions">
                                            <thead>
                                                <tr>
                                                    <th>"Scheduled"</th>
                                                    <th>"Started"</th>
                                                    <th>"Completed"</th>
                                                </tr>
                                            </thead>
                                            <tbody>
                                                {d.recent_executions
                                                    .iter()
                                                    .map(|e| view! {
                                                        <tr>
                                                            <td>{e.scheduled_time.clone().unwrap_or_else(|| "—".into())}</td>
                                                            <td>{e.started_at.clone()}</td>
                                                            <td>{e.completed_at.clone().unwrap_or_else(|| "—".into())}</td>
                                                        </tr>
                                                    })
                                                    .collect_view()}
                                            </tbody>
                                        </Table>
                                    }
                                    .into_any()
                                }}
                            </Panel>
                        }
                    })}
                </Show>
            </Show>
        </div>
    }
}

/// The page of a URL by name: not found, the move to the one schedule with
/// the name, or the schedules that share it, each a link to its own page.
fn named_schedules(name: &str, schedules: Vec<TriggerScheduleSummary>) -> AnyView {
    match schedules.len() {
        0 => view! { <Empty message="Trigger not found." /> }.into_any(),
        1 => view! { <Loading label="Opening trigger…" /> }.into_any(),
        n => view! {
            <Panel title=format!("{n} triggers have the name {name}")>
                <span class="app-hint">"Choose one."</span>
                <Table mono=true label="Triggers with this name">
                    <thead>
                        <tr>
                            <th>"Trigger"</th>
                            <th>"Workflow"</th>
                        </tr>
                    </thead>
                    <tbody>
                        {schedules
                            .into_iter()
                            .map(|s| {
                                let label = trigger_label(
                                    s.trigger_name.as_deref(),
                                    s.cron_expression.as_deref(),
                                    &s.workflow_name,
                                );
                                view! {
                                    <tr>
                                        <td><a class="app-link" href=trigger_href(&s.id)>{label}</a></td>
                                        <td>{s.workflow_name}</td>
                                    </tr>
                                }
                            })
                            .collect_view()}
                    </tbody>
                </Table>
            </Panel>
        }
        .into_any(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(id: &str, workflow: &str, trigger: Option<&str>) -> TriggerScheduleSummary {
        TriggerScheduleSummary {
            id: id.into(),
            schedule_type: if trigger.is_some() { "trigger" } else { "cron" }.into(),
            workflow_name: workflow.into(),
            enabled: true,
            cron_expression: trigger.is_none().then(|| "0 2 * * *".into()),
            trigger_name: trigger.map(Into::into),
            poll_interval_ms: None,
            next_run_at: None,
            last_run_at: None,
            created_at: "2026-12-17T00:00:00Z".into(),
            paused: false,
            paused_at: None,
            last_poll_at: None,
            last_poll_error: None,
        }
    }

    #[test]
    fn a_name_matches_the_trigger_name_or_the_workflow_name() {
        let items = vec![
            schedule("a", "etl", None),
            schedule("b", "etl", None),
            schedule("c", "load", Some("etl")),
            schedule("d", "load", Some("on_file")),
        ];
        let ids = |name| {
            schedules_named(items.clone(), name)
                .into_iter()
                .map(|s| s.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("etl"), ["a", "b", "c"]);
        assert_eq!(ids("on_file"), ["d"]);
        assert_eq!(ids("load"), ["c", "d"]);
        assert!(ids("nope").is_empty());
    }
}
