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

//! How pages link to each other (CLOACINA-T-1538): the URL of a workflow, an
//! execution, a trigger and a graph, the tab of a detail page in `?tab=`, and the
//! browser title of each page.

use std::collections::HashMap;

use aurora_leptos::components::TabItem;
use leptos::prelude::*;
use leptos_router::hooks::{use_location, use_query_map};

use crate::data::once_resource;
use crate::util::short_id;

/// The workflow page. Its URL has the package name, not the workflow name.
pub fn workflow_href(package: &str) -> String {
    format!("/workflows/{}", urlencoding::encode(package))
}

/// The execution page.
pub fn execution_href(id: &str) -> String {
    format!("/executions/{}", urlencoding::encode(id))
}

/// The trigger page of the schedule with this id (CLOACINA-T-1570). No other
/// cron schedule or trigger shares it. A URL with a trigger name or a workflow
/// name still opens the page.
pub fn trigger_href(id: &str) -> String {
    format!("/triggers/{}", urlencoding::encode(id))
}

/// True when `key`, the segment of a URL, is an id (a UUID in its hyphenated
/// form) and not a name: a schedule id of a trigger page, or a package id of a
/// workflow page.
pub fn is_uuid(key: &str) -> bool {
    key.len() == 36
        && key.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// What a page calls a schedule: its trigger name, else "cron" and its
/// expression, else its workflow name.
pub fn trigger_label(
    trigger_name: Option<&str>,
    cron_expression: Option<&str>,
    workflow_name: &str,
) -> String {
    match (trigger_name, cron_expression) {
        (Some(name), _) => name.to_string(),
        (None, Some(cron)) => format!("cron {cron}"),
        (None, None) => workflow_name.to_string(),
    }
}

/// The graph page.
pub fn graph_href(name: &str) -> String {
    format!("/graphs/{}", urlencoding::encode(name))
}

/// The package of each workflow, by workflow name. Empty until the list of
/// workflows loads.
pub fn use_workflow_packages() -> Signal<HashMap<String, String>> {
    let workflows = once_resource(|c| async move { c.list_workflows(None).await });
    Signal::derive(move || {
        workflows
            .get()
            .and_then(|r| r.ok())
            .map(|r| {
                r.items
                    .into_iter()
                    .map(|w| (w.workflow_name, w.package_name))
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// A workflow name that links to the workflow page. It is plain text when the
/// workflow is of no package in `packages`.
#[component]
pub fn WorkflowLink(
    #[prop(into)] workflow: String,
    packages: Signal<HashMap<String, String>>,
    #[prop(into)] class: String,
) -> impl IntoView {
    move || match packages.with(|p| p.get(&workflow).cloned()) {
        Some(package) => view! {
            <a class=class.clone() href=workflow_href(&package)>{workflow.clone()}</a>
        }
        .into_any(),
        None => view! { <span class=class.clone()>{workflow.clone()}</span> }.into_any(),
    }
}

/// The tabs of a page, each `(value, label)`. The first is the tab of a URL
/// with no `?tab=`.
pub type UrlTabs = &'static [(&'static str, &'static str)];

/// The tab that `?tab=` names: `tab` when it is one of `tabs`, or else the
/// first of `tabs`.
fn known_tab(tabs: UrlTabs, tab: Option<&str>) -> String {
    tab.filter(|t| tabs.iter().any(|(value, _)| value == t))
        .unwrap_or(tabs[0].0)
        .to_string()
}

/// The selected tab of a page, read from `?tab=`. It follows the URL, so
/// Reload, Back and a shared link give the same tab.
pub fn use_url_tab(tabs: UrlTabs) -> RwSignal<String> {
    let query = use_query_map();
    let from_url = move || known_tab(tabs, query.read().get("tab").as_deref());
    let tab = RwSignal::new(untrack(from_url));
    Effect::new(move |_| {
        let t = from_url();
        if tab.get_untracked() != t {
            tab.set(t);
        }
    });
    tab
}

/// The URL of the tab `value` of the page at `path`. The first tab is the
/// page with no `?tab=`.
pub fn url_tab_href(path: &str, tabs: UrlTabs, value: &str) -> String {
    if value == tabs[0].0 {
        path.to_string()
    } else {
        format!("{path}?tab={value}")
    }
}

/// The tabs of the page at `path`, each a link that puts its value in
/// `?tab=`. The first tab is the page with no `?tab=`.
pub fn url_tabs(path: &str, tabs: UrlTabs) -> Vec<TabItem> {
    tabs.iter()
        .map(|(value, label)| TabItem::new(*value, *label).href(url_tab_href(path, tabs, value)))
        .collect()
}

/// A workflow by its package and its name: "package / workflow", or the
/// package alone when the two names are the same or the workflow name is not
/// known.
pub fn workflow_label(package: &str, workflow: &str) -> String {
    match workflow_suffix(package, workflow) {
        Some(suffix) => format!("{package} {suffix}"),
        None => package.to_string(),
    }
}

/// The part of [`workflow_label`] after the package name: "/ workflow", or
/// `None` when the label is the package alone.
pub fn workflow_suffix(package: &str, workflow: &str) -> Option<String> {
    (!workflow.is_empty() && workflow != package).then(|| format!("/ {workflow}"))
}

/// The browser title of the page at `path`: the page or the item, then
/// "Cloacina".
pub fn page_title(path: &str) -> String {
    let mut segments = path.split('/').filter(|s| !s.is_empty()).map(|s| {
        urlencoding::decode(s)
            .map(|d| d.into_owned())
            .unwrap_or_else(|_| s.to_string())
    });
    let first = segments.next();
    let second = segments.next();
    let page = match (first.as_deref(), second) {
        (None, _) => "Overview".to_string(),
        (Some("workflows"), Some(name)) if name == "upload" => "Upload workflow".to_string(),
        (Some("executions"), Some(id)) => format!("Execution {}", short_id(&id)),
        (Some("triggers"), Some(id)) if is_uuid(&id) => {
            format!("Trigger {}", short_id(&id))
        }
        // The link of the upload page has the package id.
        (Some("workflows"), Some(id)) if is_uuid(&id) => format!("Workflow {}", short_id(&id)),
        (Some("workflows" | "triggers" | "graphs"), Some(name)) => name,
        // A page of the Platform group has the name of its own segment:
        // /platform/health is "Health".
        (Some("platform"), Some(page)) => capitalised(&page),
        // The other pages have the name of their path: /executions is
        // "Executions".
        (Some(page), _) => capitalised(page),
    };
    format!("{page} | Cloacina")
}

/// `word` with its first letter in upper case.
fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Keeps the browser title on the page of the current URL.
#[component]
pub fn PageTitle() -> impl IntoView {
    let location = use_location();
    Effect::new(move |_| document().set_title(&page_title(&location.pathname.get())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hrefs_encode_the_name() {
        assert_eq!(workflow_href("demo-slow-rust"), "/workflows/demo-slow-rust");
        assert_eq!(workflow_href("a b/c"), "/workflows/a%20b%2Fc");
        assert_eq!(execution_href("1f0e"), "/executions/1f0e");
        assert_eq!(
            trigger_href("0a1b2c3d-4e5f-6789-abcd-ef0123456789"),
            "/triggers/0a1b2c3d-4e5f-6789-abcd-ef0123456789"
        );
        assert_eq!(graph_href("market pipeline"), "/graphs/market%20pipeline");
    }

    #[test]
    fn a_schedule_id_is_a_uuid() {
        assert!(is_uuid("0a1b2c3d-4e5f-6789-abcd-ef0123456789"));
        assert!(is_uuid("0A1B2C3D-4E5F-6789-ABCD-EF0123456789"));
        assert!(!is_uuid("nightly load"));
        assert!(!is_uuid("0a1b2c3d4e5f6789abcdef0123456789"));
        assert!(!is_uuid("0a1b2c3d-4e5f-6789-abcd-ef012345678g"));
        assert!(!is_uuid("0a1b2c3d-4e5f-6789-abcd-ef01234567890"));
    }

    #[test]
    fn a_trigger_label_names_the_trigger_the_cron_or_the_workflow() {
        assert_eq!(trigger_label(Some("on_file"), None, "wf"), "on_file");
        assert_eq!(
            trigger_label(None, Some("0 2 * * *"), "wf"),
            "cron 0 2 * * *"
        );
        assert_eq!(trigger_label(None, None, "wf"), "wf");
    }

    const TABS: UrlTabs = &[("live", "Live"), ("history", "History"), ("docs", "Docs")];

    #[test]
    fn the_tab_is_the_named_one_or_the_first() {
        assert_eq!(known_tab(TABS, None), "live");
        assert_eq!(known_tab(TABS, Some("docs")), "docs");
        assert_eq!(known_tab(TABS, Some("nope")), "live");
        assert_eq!(known_tab(TABS, Some("")), "live");
    }

    #[test]
    fn tab_links_put_the_tab_in_the_query() {
        let tabs = url_tabs("/graphs/g", TABS);
        let hrefs: Vec<_> = tabs.iter().map(|t| t.href.clone().unwrap()).collect();
        assert_eq!(
            hrefs,
            ["/graphs/g", "/graphs/g?tab=history", "/graphs/g?tab=docs"]
        );
        assert_eq!(tabs[2].value, "docs");
        assert_eq!(tabs[2].label, "Docs");
        assert_eq!(url_tab_href("/graphs/g", TABS, "live"), "/graphs/g");
        assert_eq!(
            url_tab_href("/graphs/g", TABS, "docs"),
            "/graphs/g?tab=docs"
        );
    }

    #[test]
    fn a_workflow_label_names_the_package_and_the_workflow() {
        assert_eq!(
            workflow_label("demo-slow-rust", "demo_slow_workflow"),
            "demo-slow-rust / demo_slow_workflow"
        );
        assert_eq!(workflow_label("etl", "etl"), "etl");
        assert_eq!(workflow_label("etl", ""), "etl");
    }

    #[test]
    fn the_title_names_the_page_or_the_item() {
        assert_eq!(page_title("/"), "Overview | Cloacina");
        assert_eq!(page_title("/executions"), "Executions | Cloacina");
        assert_eq!(
            page_title("/executions/0a1b2c3d-4e5f-6789-abcd-ef0123456789"),
            "Execution 0a1b2c3d | Cloacina"
        );
        assert_eq!(page_title("/workflows"), "Workflows | Cloacina");
        assert_eq!(
            page_title("/workflows/upload"),
            "Upload workflow | Cloacina"
        );
        assert_eq!(
            page_title("/workflows/demo-slow-rust"),
            "demo-slow-rust | Cloacina"
        );
        assert_eq!(
            page_title("/workflows/0a1b2c3d-4e5f-6789-abcd-ef0123456789"),
            "Workflow 0a1b2c3d | Cloacina"
        );
        assert_eq!(
            page_title("/triggers/nightly%20load"),
            "nightly load | Cloacina"
        );
        assert_eq!(
            page_title("/triggers/0a1b2c3d-4e5f-6789-abcd-ef0123456789"),
            "Trigger 0a1b2c3d | Cloacina"
        );
        assert_eq!(page_title("/graphs/docs_graph"), "docs_graph | Cloacina");
        assert_eq!(page_title("/platform/health"), "Health | Cloacina");
        assert_eq!(page_title("/access"), "Access | Cloacina");
        assert_eq!(page_title("/connect"), "Connect | Cloacina");
    }
}
