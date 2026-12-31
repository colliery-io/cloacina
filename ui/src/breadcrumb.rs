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

//! The breadcrumb of the top bar (CLOACINA-T-1542): the trail of the current
//! page. Each crumb but the last is a link.
//!
//! An execution page follows how the operator arrived. The shell remembers
//! the page before each move inside the app: an execution opened from a
//! workflow page shows Workflows / package / execution, one opened from a
//! trigger page shows Triggers / trigger / execution. A move from one
//! execution to another ("Run again") keeps the trail. Each other way in (a
//! list, the list pane of the split view, Overview, a reload, a pasted link,
//! a new tab) shows the plain parent: Executions / execution.

use leptos::prelude::*;
use leptos_router::hooks::use_location;

use crate::data::once_resource;
use crate::nav::{is_uuid, trigger_href, trigger_label, workflow_href, workflow_label};
use crate::routes::health::HEALTH_PATH;
use crate::util::short_id;

/// The page an execution page was opened from, when it is a page that the
/// breadcrumb names.
#[derive(Clone, Debug, PartialEq)]
pub enum Arrival {
    /// The page of a workflow, by its package.
    Workflow(String),
    /// The page of a trigger, by the key of its URL (a schedule id, or a
    /// name in an older URL).
    Trigger(String),
}

/// One part of the trail. The current page has no link.
#[derive(Clone, Debug, PartialEq)]
pub struct Crumb {
    pub label: String,
    pub href: Option<String>,
}

impl Crumb {
    fn link(label: impl Into<String>, href: impl Into<String>) -> Self {
        Crumb {
            label: label.into(),
            href: Some(href.into()),
        }
    }

    fn here(label: impl Into<String>) -> Self {
        Crumb {
            label: label.into(),
            href: None,
        }
    }
}

/// The names that the trail shows and the path does not hold.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Names {
    /// The name of the package in the trail. The path can have the package id
    /// (CLOACINA-T-1659).
    pub package: Option<String>,
    /// The workflow name of the package in the trail.
    pub workflow: Option<String>,
    /// The label of the trigger in the trail.
    pub trigger: Option<String>,
}

/// What a path names.
#[derive(Clone, Debug, PartialEq)]
enum Page {
    Overview,
    /// A page with no parent: its label and its path.
    Section(&'static str, &'static str),
    WorkflowUpload,
    Workflow(String),
    Execution(String),
    Trigger(String),
    Graph(String),
    /// A path no page of the shell has.
    Unknown,
}

const EXECUTIONS: (&str, &str) = ("Executions", "/executions");
const WORKFLOWS: (&str, &str) = ("Workflows", "/workflows");
const TRIGGERS: (&str, &str) = ("Triggers", "/triggers");
const GRAPHS: (&str, &str) = ("Graphs", "/graphs");

fn page_of(path: &str) -> Page {
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            urlencoding::decode(s)
                .map(|d| d.into_owned())
                .unwrap_or_else(|_| s.to_string())
        })
        .collect();
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match parts.as_slice() {
        [] => Page::Overview,
        ["executions"] => Page::Section(EXECUTIONS.0, EXECUTIONS.1),
        ["executions", id] => Page::Execution(id.to_string()),
        ["workflows"] => Page::Section(WORKFLOWS.0, WORKFLOWS.1),
        ["workflows", "upload"] => Page::WorkflowUpload,
        ["workflows", package] => Page::Workflow(package.to_string()),
        ["triggers"] => Page::Section(TRIGGERS.0, TRIGGERS.1),
        ["triggers", key] => Page::Trigger(key.to_string()),
        ["graphs"] => Page::Section(GRAPHS.0, GRAPHS.1),
        ["graphs", name] => Page::Graph(name.to_string()),
        ["platform", "health"] => Page::Section("Health", HEALTH_PATH),
        ["access"] => Page::Section("Access", "/access"),
        _ => Page::Unknown,
    }
}

/// Set by the list pane of the split view (CLOACINA-T-1543) just before it
/// opens a row. The next move is then from the list.
#[derive(Clone, Copy)]
struct ListMove(StoredValue<bool>);

/// Installs the mark of a move from the list pane. Above the shell, so the
/// breadcrumb and the pages share it.
pub fn provide_list_move() {
    provide_context(ListMove(StoredValue::new(false)));
}

/// Marks the next move as one from the list pane.
pub fn mark_list_move() {
    if let Some(ListMove(m)) = use_context::<ListMove>() {
        m.set_value(true);
    }
}

/// How the operator arrived at `to`, after a move from `from` that had the
/// arrival `from_arrival`. `from_list` is a move from the list pane. Only an
/// execution page has an arrival.
pub fn arrival_after(
    from: &str,
    from_arrival: Option<&Arrival>,
    to: &str,
    from_list: bool,
) -> Option<Arrival> {
    if !matches!(page_of(to), Page::Execution(_)) || from_list {
        return None;
    }
    match page_of(from) {
        Page::Workflow(package) => Some(Arrival::Workflow(package)),
        Page::Trigger(key) => Some(Arrival::Trigger(key)),
        // "Run again" opens the new execution of the same workflow.
        Page::Execution(_) => from_arrival.cloned(),
        _ => None,
    }
}

/// The package and the trigger key whose names the trail of `path` shows.
fn subjects(path: &str, arrival: Option<&Arrival>) -> (Option<String>, Option<String>) {
    match (page_of(path), arrival) {
        (Page::Workflow(package), _) => (Some(package), None),
        (Page::Trigger(key), _) => (None, Some(key)),
        (Page::Execution(_), Some(Arrival::Workflow(package))) => (Some(package.clone()), None),
        (Page::Execution(_), Some(Arrival::Trigger(key))) => (None, Some(key.clone())),
        _ => (None, None),
    }
}

/// A workflow by the key of its URL, a package name or a package id:
/// "package / workflow" once the names are known, the key before.
fn package_label(key: &str, names: &Names) -> String {
    workflow_label(
        names.package.as_deref().unwrap_or(key),
        names.workflow.as_deref().unwrap_or_default(),
    )
}

/// A trigger by the key of its URL: its label once it is known; before, the
/// short id of a schedule id, or the name of an older URL.
fn trigger_crumb_label(key: &str, names: &Names) -> String {
    match &names.trigger {
        Some(label) => label.clone(),
        None if is_uuid(key) => format!("Trigger {}", short_id(key)),
        None => key.to_string(),
    }
}

/// The trail of the page at `path`.
pub fn trail(path: &str, arrival: Option<&Arrival>, names: &Names) -> Vec<Crumb> {
    let parent = |(label, href): (&str, &str)| Crumb::link(label, href);
    match page_of(path) {
        Page::Overview => vec![Crumb::here("Overview")],
        Page::Section(label, _) => vec![Crumb::here(label)],
        Page::WorkflowUpload => vec![parent(WORKFLOWS), Crumb::here("Upload workflow")],
        Page::Workflow(package) => {
            vec![
                parent(WORKFLOWS),
                Crumb::here(package_label(&package, names)),
            ]
        }
        Page::Trigger(key) => vec![
            parent(TRIGGERS),
            Crumb::here(trigger_crumb_label(&key, names)),
        ],
        Page::Graph(name) => vec![parent(GRAPHS), Crumb::here(name)],
        Page::Execution(id) => {
            let here = Crumb::here(short_id(&id));
            match arrival {
                Some(Arrival::Workflow(package)) => vec![
                    parent(WORKFLOWS),
                    Crumb::link(package_label(package, names), workflow_href(package)),
                    here,
                ],
                Some(Arrival::Trigger(key)) => vec![
                    parent(TRIGGERS),
                    Crumb::link(trigger_crumb_label(key, names), trigger_href(key)),
                    here,
                ],
                None => vec![parent(EXECUTIONS), here],
            }
        }
        Page::Unknown => Vec::new(),
    }
}

/// The breadcrumb of the current page.
#[component]
pub fn Breadcrumb() -> impl IntoView {
    let location = use_location();
    let list_move = use_context::<ListMove>();
    // The current path and how the operator arrived at it. A new path takes
    // its arrival from the path before; the same path keeps it.
    let place = Memo::new(move |before: Option<&(String, Option<Arrival>)>| {
        let path = location.pathname.get();
        let from_list =
            list_move.is_some_and(|ListMove(m)| m.try_update_value(std::mem::take) == Some(true));
        match before {
            Some((from, arrival)) if *from == path => (path, arrival.clone()),
            Some((from, arrival)) => {
                let arrival = arrival_after(from, arrival.as_ref(), &path, from_list);
                (path, arrival)
            }
            None => (path, None),
        }
    });
    let wanted = Memo::new(move |_| place.with(|(path, arrival)| subjects(path, arrival.as_ref())));
    let names = once_resource(move |c| {
        let (package, trigger) = wanted.get();
        async move {
            let (package, workflow) = match package {
                Some(p) => c.get_workflow(&p, None).await.ok(),
                None => None,
            }
            .map(|w| (w.package_name, w.workflow_name))
            .unzip();
            let trigger = match trigger {
                Some(key) if is_uuid(&key) => c.get_trigger(&key, None).await.ok().map(|d| {
                    trigger_label(
                        d.schedule.trigger_name.as_deref(),
                        d.schedule.cron_expression.as_deref(),
                        &d.schedule.workflow_name,
                    )
                }),
                _ => None,
            };
            Ok(Names {
                package,
                workflow,
                trigger,
            })
        }
    });
    let crumbs = Memo::new(move |_| {
        let names = names.get().and_then(|r| r.ok()).unwrap_or_default();
        place.with(|(path, arrival)| trail(path, arrival.as_ref(), &names))
    });

    view! {
        <nav class="app-crumbs" aria-label="Breadcrumb" data-testid="breadcrumb">
            <ol class="app-crumbs__list">
                {move || {
                    crumbs
                        .get()
                        .into_iter()
                        .map(|c| match c.href {
                            Some(href) => view! {
                                <li class="app-crumbs__item">
                                    <a class="app-crumbs__link" href=href>{c.label}</a>
                                </li>
                            }
                            .into_any(),
                            None => view! {
                                <li class="app-crumbs__item app-crumbs__item--current" aria-current="page">
                                    {c.label}
                                </li>
                            }
                            .into_any(),
                        })
                        .collect_view()
                }}
            </ol>
        </nav>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nav::execution_href;

    const ID: &str = "0a1b2c3d-4e5f-6789-abcd-ef0123456789";
    const SCHEDULE: &str = "11112222-3333-4444-5555-666677778888";

    fn labels(crumbs: &[Crumb]) -> Vec<(&str, Option<&str>)> {
        crumbs
            .iter()
            .map(|c| (c.label.as_str(), c.href.as_deref()))
            .collect()
    }

    fn execution() -> String {
        execution_href(ID)
    }

    #[test]
    fn an_execution_opened_from_a_workflow_page_shows_the_workflow() {
        let arrival = arrival_after("/workflows/demo-slow-rust", None, &execution(), false);
        assert_eq!(arrival, Some(Arrival::Workflow("demo-slow-rust".into())));
        let names = Names {
            package: Some("demo-slow-rust".into()),
            workflow: Some("demo_slow_workflow".into()),
            trigger: None,
        };
        assert_eq!(
            labels(&trail(&execution(), arrival.as_ref(), &names)),
            [
                ("Workflows", Some("/workflows")),
                (
                    "demo-slow-rust / demo_slow_workflow",
                    Some("/workflows/demo-slow-rust")
                ),
                ("0a1b2c3d", None),
            ]
        );
    }

    #[test]
    fn an_execution_opened_from_a_trigger_page_shows_the_trigger() {
        let from = trigger_href(SCHEDULE);
        let arrival = arrival_after(&from, None, &execution(), false);
        assert_eq!(arrival, Some(Arrival::Trigger(SCHEDULE.into())));
        let names = Names {
            package: None,
            workflow: None,
            trigger: Some("cron 0 2 * * *".into()),
        };
        assert_eq!(
            labels(&trail(&execution(), arrival.as_ref(), &names)),
            [
                ("Triggers", Some("/triggers")),
                ("cron 0 2 * * *", Some(from.as_str())),
                ("0a1b2c3d", None),
            ]
        );
    }

    #[test]
    fn an_execution_opened_from_any_other_page_shows_executions() {
        for from in ["/executions", "/", "/workflows", "/triggers", "/graphs/g"] {
            let arrival = arrival_after(from, None, &execution(), false);
            assert_eq!(arrival, None, "from {from}");
            assert_eq!(
                labels(&trail(&execution(), arrival.as_ref(), &Names::default())),
                [("Executions", Some("/executions")), ("0a1b2c3d", None)]
            );
        }
    }

    #[test]
    fn a_reload_or_a_pasted_link_shows_the_plain_parent() {
        // A page that opens with no page before it has no arrival.
        assert_eq!(
            labels(&trail(&execution(), None, &Names::default())),
            [("Executions", Some("/executions")), ("0a1b2c3d", None)]
        );
    }

    #[test]
    fn run_again_keeps_the_trail_and_other_moves_drop_it() {
        let arrival = Arrival::Workflow("etl".into());
        let next = execution_href("ffff0000-0000-0000-0000-000000000000");
        assert_eq!(
            arrival_after(&execution(), Some(&arrival), &next, false),
            Some(arrival.clone())
        );
        assert_eq!(arrival_after(&execution(), None, &next, false), None);
        // A page that is not an execution has no arrival.
        assert_eq!(
            arrival_after("/workflows/etl", None, "/workflows/etl/x", false),
            None
        );
        assert_eq!(
            arrival_after(&execution(), Some(&arrival), "/", false),
            None
        );
    }

    #[test]
    fn a_move_from_the_list_pane_shows_executions() {
        // CLOACINA-T-1543: the pane is the Executions list, so the trail of
        // the execution it opens is Executions / execution.
        let arrival = Arrival::Workflow("etl".into());
        let next = execution_href("ffff0000-0000-0000-0000-000000000000");
        assert_eq!(
            arrival_after(&execution(), Some(&arrival), &next, true),
            None
        );
        assert_eq!(
            arrival_after("/workflows/etl", None, &execution(), true),
            None
        );
    }

    #[test]
    fn names_that_are_not_loaded_yet_fall_back_to_the_url() {
        let workflow = Arrival::Workflow("etl".into());
        assert_eq!(
            trail(&execution(), Some(&workflow), &Names::default())[1].label,
            "etl"
        );
        let schedule = Arrival::Trigger(SCHEDULE.into());
        assert_eq!(
            trail(&execution(), Some(&schedule), &Names::default())[1].label,
            "Trigger 11112222"
        );
        let named = Arrival::Trigger("nightly load".into());
        let crumbs = trail(&execution(), Some(&named), &Names::default());
        assert_eq!(crumbs[1].label, "nightly load");
        assert_eq!(crumbs[1].href.as_deref(), Some("/triggers/nightly%20load"));
    }

    #[test]
    fn each_page_has_its_trail() {
        let none = Names::default();
        let cases: &[(&str, &[(&str, Option<&str>)])] = &[
            ("/", &[("Overview", None)]),
            ("/executions", &[("Executions", None)]),
            ("/workflows", &[("Workflows", None)]),
            (
                "/workflows/upload",
                &[("Workflows", Some("/workflows")), ("Upload workflow", None)],
            ),
            (
                "/workflows/etl",
                &[("Workflows", Some("/workflows")), ("etl", None)],
            ),
            ("/triggers", &[("Triggers", None)]),
            ("/graphs", &[("Graphs", None)]),
            (
                "/graphs/market%20pipeline",
                &[("Graphs", Some("/graphs")), ("market pipeline", None)],
            ),
            ("/platform/health", &[("Health", None)]),
            ("/access", &[("Access", None)]),
            ("/settings", &[]),
        ];
        for (path, want) in cases {
            assert_eq!(labels(&trail(path, None, &none)), *want, "{path}");
        }
        let names = Names {
            package: Some("etl".into()),
            workflow: Some("etl_flow".into()),
            trigger: Some("nightly".into()),
        };
        // The link of the upload page has the package id.
        assert_eq!(
            labels(&trail(&format!("/workflows/{ID}"), None, &names)),
            [("Workflows", Some("/workflows")), ("etl / etl_flow", None)]
        );
        assert_eq!(
            labels(&trail("/workflows/etl", None, &names)),
            [("Workflows", Some("/workflows")), ("etl / etl_flow", None)]
        );
        assert_eq!(
            labels(&trail(&trigger_href(SCHEDULE), None, &names)),
            [("Triggers", Some("/triggers")), ("nightly", None)]
        );
    }

    #[test]
    fn the_names_to_load_follow_the_trail() {
        assert_eq!(subjects("/workflows/etl", None), (Some("etl".into()), None));
        assert_eq!(
            subjects(&trigger_href(SCHEDULE), None),
            (None, Some(SCHEDULE.into()))
        );
        assert_eq!(
            subjects(&execution(), Some(&Arrival::Workflow("etl".into()))),
            (Some("etl".into()), None)
        );
        assert_eq!(subjects(&execution(), None), (None, None));
        assert_eq!(subjects("/executions", None), (None, None));
    }
}
