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

//! The split view of Executions, Workflows, Triggers and Graphs
//! (CLOACINA-T-1543).
//!
//! `SplitSection` is the parent route of a section. At the index
//! (`/executions`) it shows the full-width list, the child route. With an item
//! open (`/executions/{id}`) it shows the list as a compact pane on the left
//! and the item on the right. The pane stays mounted while the operator moves
//! from item to item, so it keeps its scroll position.
//!
//! - Filter: the section remembers the query of its list (`?status=Failed`)
//!   while the operator stays in the section. The pane lists with it. A
//!   section opened at an item (a pasted link, a reload, a link from another
//!   page) has no list before it, so its pane has no filter.
//! - The open row is marked (`aria-current="page"`). On a direct link the
//!   pane scrolls the row into view.
//! - Up and Down in the pane move to the row before or after, and open it.
//! - A control hides the pane to a narrow rail; the choice is kept for the
//!   session (`sessionStorage`).
//! - Below 768 px the pane hides (`style/app.css`); the breadcrumb is the way
//!   back.

use aurora_leptos::components::{Dot, Pill, RelativeTime};
use aurora_leptos::tokens::{status_color, token};
use leptos::prelude::*;
use leptos::wasm_bindgen::JsCast;
use leptos_router::components::Outlet;
use leptos_router::hooks::{use_location, use_navigate};

use cloacina_api_types::ListExecutionsQuery;

use crate::breadcrumb::mark_list_move;
use crate::data::poll_resource;
use crate::nav::{
    execution_href, graph_href, trigger_href, trigger_label, workflow_href, workflow_suffix,
};
use crate::routes::graphs::health_state;
use crate::util::{health_color, short_id};

/// The rows the pane of Executions lists: the first page of the list.
const PANE_EXECUTIONS: i64 = 50;
/// The rows the pane of Triggers lists, as the Triggers page.
const PANE_TRIGGERS: i64 = 200;

/// The `sessionStorage` key of the hidden pane.
const COLLAPSED_KEY: &str = "cloacina.listPane";
const COLLAPSED: &str = "collapsed";

/// A section with a list and an item page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Section {
    Executions,
    Workflows,
    Triggers,
    Graphs,
}

impl Section {
    /// The path of the list.
    fn path(self) -> &'static str {
        match self {
            Section::Executions => "/executions",
            Section::Workflows => "/workflows",
            Section::Triggers => "/triggers",
            Section::Graphs => "/graphs",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Section::Executions => "Executions",
            Section::Workflows => "Workflows",
            Section::Triggers => "Triggers",
            Section::Graphs => "Graphs",
        }
    }
}

/// The key of the item open at `path` in the section at `base`: the decoded
/// segment after the list path, or `None` at the list itself.
fn item_key(base: &str, path: &str) -> Option<String> {
    let rest = path.strip_prefix(base)?.strip_prefix('/')?;
    let segment = rest.trim_end_matches('/');
    if segment.is_empty() || segment.contains('/') {
        return None;
    }
    Some(
        urlencoding::decode(segment)
            .map(|d| d.into_owned())
            .unwrap_or_else(|_| segment.to_string()),
    )
}

/// The query of the list that the pane uses, after a move to a page of the
/// section: at the list, the query of the URL; at an item, `None` (the pane
/// keeps the one it has).
fn list_query(at_item: bool, search: &str) -> Option<String> {
    (!at_item).then(|| search.trim_start_matches('?').to_string())
}

/// The value of `key` in the query `qs`, decoded; `None` when it is absent or
/// empty.
fn query_value(qs: &str, key: &str) -> Option<String> {
    qs.split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| *k == key)
        .map(|(_, v)| {
            let v = v.replace('+', " ");
            urlencoding::decode(&v).map(|d| d.into_owned()).unwrap_or(v)
        })
        .filter(|v| !v.is_empty())
}

/// The request of the Executions pane for the list query `qs`: the filters
/// of the list (`status`, `workflow`) and its page (`offset`).
fn executions_query(qs: &str) -> ListExecutionsQuery {
    ListExecutionsQuery {
        status: query_value(qs, "status"),
        workflow: query_value(qs, "workflow"),
        limit: Some(PANE_EXECUTIONS),
        offset: query_value(qs, "offset")
            .and_then(|o| o.parse::<i64>().ok())
            .filter(|o| *o > 0),
        ..Default::default()
    }
}

/// The filter of the list query `qs` in words, or `None` with no filter:
/// "Failed · demo_fail_workflow".
fn filter_words(qs: &str) -> Option<String> {
    let parts: Vec<String> = ["status", "workflow"]
        .iter()
        .filter_map(|k| query_value(qs, k))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// The list at `base` with the query `qs`.
fn list_href(base: &str, qs: &str) -> String {
    if qs.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{qs}")
    }
}

/// One row of the pane.
#[derive(Clone, Debug, PartialEq)]
struct PaneRow {
    /// The key of the item in its URL.
    key: String,
    href: String,
    name: String,
    /// A second line: an id, a workflow, a schedule.
    meta: Option<String>,
    /// The colour of the dot: a status or a health.
    color: &'static str,
    /// The start time of an execution.
    started_at: Option<String>,
    paused: bool,
}

/// The rows of `section`, polled, for the list query `qs`.
fn pane_rows(
    section: Section,
    qs: ReadSignal<String>,
) -> LocalResource<Result<Vec<PaneRow>, String>> {
    poll_resource(move |c| {
        let q = executions_query(&qs.get());
        async move {
            match section {
                Section::Executions => c.list_executions(&q, None).await.map(|r| {
                    r.items
                        .into_iter()
                        .map(|e| PaneRow {
                            href: execution_href(&e.id),
                            name: e.workflow_name,
                            meta: Some(short_id(&e.id)),
                            color: status_color(&e.status),
                            started_at: Some(e.started_at),
                            paused: false,
                            key: e.id,
                        })
                        .collect()
                }),
                // The Workflows page lists only workflows with tasks.
                Section::Workflows => c.list_workflows(None).await.map(|r| {
                    r.items
                        .into_iter()
                        .filter(|w| !w.tasks.is_empty())
                        .map(|w| PaneRow {
                            href: workflow_href(&w.package_name),
                            meta: workflow_suffix(&w.package_name, &w.workflow_name),
                            color: token::ICE,
                            started_at: None,
                            paused: w.paused,
                            name: w.package_name.clone(),
                            key: w.package_name,
                        })
                        .collect()
                }),
                Section::Triggers => c
                    .list_triggers(Some(PANE_TRIGGERS), Some(0), None)
                    .await
                    .map(|r| {
                        r.items
                            .into_iter()
                            .map(|t| {
                                let name = trigger_label(
                                    t.trigger_name.as_deref(),
                                    t.cron_expression.as_deref(),
                                    &t.workflow_name,
                                );
                                PaneRow {
                                    href: trigger_href(&t.id),
                                    meta: (name != t.workflow_name).then_some(t.workflow_name),
                                    name,
                                    color: if t.enabled { token::OK } else { token::FAINT },
                                    started_at: None,
                                    paused: t.paused,
                                    key: t.id,
                                }
                            })
                            .collect()
                    }),
                Section::Graphs => c.list_graphs().await.map(|r| {
                    r.items
                        .into_iter()
                        .map(|g| PaneRow {
                            href: graph_href(&g.name),
                            meta: None,
                            color: health_color(&health_state(&g.health)),
                            started_at: None,
                            paused: g.paused,
                            name: g.name.clone(),
                            key: g.name,
                        })
                        .collect()
                }),
            }
        }
    })
}

/// Whether the pane is hidden, as kept for the session.
fn stored_collapsed() -> bool {
    session_storage()
        .and_then(|s| s.get_item(COLLAPSED_KEY).ok().flatten())
        .is_some_and(|v| v == COLLAPSED)
}

fn store_collapsed(collapsed: bool) {
    if let Some(s) = session_storage() {
        let _ = if collapsed {
            s.set_item(COLLAPSED_KEY, COLLAPSED)
        } else {
            s.remove_item(COLLAPSED_KEY)
        };
    }
}

fn session_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok().flatten()
}

/// Scroll the list so that `row` shows: to the middle of the list when
/// `center`, else by the least distance. Only the list scrolls, not the page.
fn reveal(list: &web_sys::Element, row: &web_sys::Element, center: bool) {
    // Where the row is in the visible part of the list.
    let rect = row.get_bounding_client_rect();
    let top = (rect.top() - list.get_bounding_client_rect().top()).round() as i32;
    let height = rect.height().round() as i32;
    let view = list.client_height();
    if top >= 0 && top + height <= view {
        return;
    }
    let by = if center {
        top - (view - height) / 2
    } else if top < 0 {
        top
    } else {
        top + height - view
    };
    list.set_scroll_top((list.scroll_top() + by).max(0));
}

/// The row link next to `from` (a row link of the pane): the one after it, or
/// before it when `up`.
fn sibling_row(from: &web_sys::Element, up: bool) -> Option<web_sys::HtmlElement> {
    let item = from.parent_element()?;
    let next = if up {
        item.previous_element_sibling()?
    } else {
        item.next_element_sibling()?
    };
    next.first_element_child()?.dyn_into().ok()
}

/// The parent route of a section: the list at its index, the split with an
/// item open.
#[component]
pub fn SplitSection(section: Section) -> impl IntoView {
    let location = use_location();
    let item = Memo::new(move |_| item_key(section.path(), &location.pathname.get()));
    // The query of the list, kept while the section shows an item. An
    // effect, not a memo: it must follow the list while no pane reads it.
    // A section that opens at an item starts with none.
    let query = RwSignal::new(String::new());
    Effect::new(move |_| {
        let at_item = item.with(Option::is_some);
        if let Some(q) = list_query(at_item, &location.search.get())
            && q != query.get_untracked()
        {
            query.set(q);
        }
    });
    let collapsed = RwSignal::new(stored_collapsed());

    view! {
        <div
            class="app-splitview"
            class:app-splitview--open=move || item.with(Option::is_some)
            class:app-splitview--collapsed=move || collapsed.get()
        >
            <Show when=move || item.with(Option::is_some)>
                <ListPane section=section item=item query=query.read_only() collapsed=collapsed />
            </Show>
            <div class="app-splitview__item">
                <Outlet />
            </div>
        </div>
    }
}

/// The compact list beside an open item.
#[component]
fn ListPane(
    section: Section,
    item: Memo<Option<String>>,
    query: ReadSignal<String>,
    collapsed: RwSignal<bool>,
) -> impl IntoView {
    let navigate = StoredValue::new(use_navigate());
    let list = NodeRef::<leptos::html::Ul>::new();
    let resource = pane_rows(section, query);
    let rows = Memo::new(move |_| resource.get().and_then(|r| r.ok()).unwrap_or_default());
    let loading = Signal::derive(move || resource.get().is_none());
    let full_list = Signal::derive(move || list_href(section.path(), &query.get()));
    let filter = Signal::derive(move || filter_words(&query.get()));

    let toggle = move |_| {
        let next = !collapsed.get_untracked();
        collapsed.set(next);
        store_collapsed(next);
    };

    // Show the open row: on a direct link it can be far down. Until the
    // operator moves in the list (a wheel, a pointer, a key), the pane keeps
    // the open row in view while the list changes or ends its layout. After
    // that the list stays where the operator left it, so a click in the pane
    // keeps its scroll position.
    let touched = StoredValue::new(false);
    let placed = StoredValue::new(None::<String>);
    // It runs from a timer too, so it reads nothing once the pane is gone.
    let place = move || {
        if touched.try_get_value() != Some(false) {
            return;
        }
        let Some(list) = list.try_get_untracked().flatten() else {
            return;
        };
        if let Ok(Some(row)) = list.query_selector(".app-pane__row--current") {
            reveal(&list, &row, true);
        }
    };
    Effect::new(move |_| {
        let open = item.get();
        rows.track();
        if collapsed.get() || open.is_none() {
            return;
        }
        // After the list has drawn the rows.
        request_animation_frame(place);
        // A newly open item: again once the layout of the page has ended.
        if placed.with_value(|p| *p != open) {
            placed.set_value(open);
            for ms in [300, 1000, 2500] {
                set_timeout(place, std::time::Duration::from_millis(ms));
            }
        }
    });

    // A move from the pane: the breadcrumb shows the list as the parent.
    let on_row_click = move |ev: leptos::ev::MouseEvent, key: String| {
        let new_tab = ev.meta_key() || ev.ctrl_key() || ev.shift_key() || ev.alt_key();
        if ev.button() == 0 && !new_tab && item.get_untracked().as_ref() != Some(&key) {
            mark_list_move();
        }
    };

    let on_keydown = move |ev: leptos::ev::KeyboardEvent| {
        let up = match ev.key().as_str() {
            "ArrowUp" => true,
            "ArrowDown" => false,
            _ => return,
        };
        let Some(from) = ev
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .filter(|t| t.matches(".app-pane__row").unwrap_or(false))
        else {
            return;
        };
        ev.prevent_default();
        touched.set_value(true);
        let Some(to) = sibling_row(&from, up) else {
            return;
        };
        let _ = to.focus();
        if let Some(list) = list.get_untracked() {
            reveal(&list, &to, false);
        }
        if let Some(href) = to.get_attribute("href") {
            mark_list_move();
            navigate.with_value(|n| n(&href, Default::default()));
        }
    };

    view! {
        <aside
            class="app-pane"
            aria-label=format!("{} list", section.label())
            data-testid="list-pane"
        >
            <div class="app-pane__head">
                <Show when=move || !collapsed.get()>
                    <div class="app-pane__title">
                        <a class="app-pane__all" href=move || full_list.get() data-testid="list-pane-all">
                            {section.label()}
                        </a>
                        {move || filter.get().map(|f| view! {
                            <span class="app-meta app-ellipsis" data-testid="list-pane-filter">{f}</span>
                        })}
                    </div>
                </Show>
                <button
                    type="button"
                    class="app-pane__toggle"
                    data-testid="list-pane-toggle"
                    aria-expanded=move || if collapsed.get() { "false" } else { "true" }
                    aria-label=move || if collapsed.get() { "Show list" } else { "Hide list" }
                    title=move || if collapsed.get() { "Show list" } else { "Hide list" }
                    on:click=toggle
                >
                    {move || if collapsed.get() { "»" } else { "«" }}
                </button>
            </div>
            <Show when=move || !collapsed.get()>
                <Show
                    when=move || !loading.get()
                    fallback=|| view! { <p class="app-pane__note">"Loading…"</p> }
                >
                    <Show
                        when=move || rows.with(|r| !r.is_empty())
                        fallback=move || view! {
                            <p class="app-pane__note">
                                {if filter.get_untracked().is_some() { "Nothing matches." } else { "Nothing yet." }}
                            </p>
                        }
                    >
                        <ul
                            class="app-pane__list"
                            node_ref=list
                            on:keydown=on_keydown
                            on:wheel=move |_| touched.set_value(true)
                            on:pointerdown=move |_| touched.set_value(true)
                        >
                            <For
                                each=move || rows.get()
                                // A row that keeps its key, colour and pause keeps
                                // its element, so the focus stays on it.
                                key=|r| (r.key.clone(), r.color, r.paused)
                                children=move |r| {
                                    let key = r.key.clone();
                                    let key_for_current = r.key.clone();
                                    let current = Memo::new(move |_| {
                                        item.with(|i| i.as_deref() == Some(key_for_current.as_str()))
                                    });
                                    view! {
                                        <li>
                                            <a
                                                class="app-pane__row"
                                                class:app-pane__row--current=move || current.get()
                                                href=r.href.clone()
                                                aria-current=move || current.get().then_some("page")
                                                on:click=move |ev| on_row_click(ev, key.clone())
                                            >
                                                <Dot color=r.color size=7 />
                                                <span class="app-pane__text">
                                                    <span class="app-pane__name app-ellipsis">{r.name.clone()}</span>
                                                    {r.meta.clone().map(|m| view! {
                                                        <span class="app-meta app-ellipsis">{m}</span>
                                                    })}
                                                </span>
                                                {r.paused.then(|| view! { <Pill color=token::GOLD>"paused"</Pill> })}
                                                {r.started_at.clone().map(|t| view! {
                                                    <span class="app-meta app-pane__time"><RelativeTime iso=t /></span>
                                                })}
                                            </a>
                                        </li>
                                    }
                                }
                            />
                        </ul>
                    </Show>
                </Show>
            </Show>
        </aside>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_item_is_the_segment_after_the_list() {
        assert_eq!(item_key("/executions", "/executions"), None);
        assert_eq!(item_key("/executions", "/executions/"), None);
        assert_eq!(
            item_key("/executions", "/executions/0a1b2c3d"),
            Some("0a1b2c3d".into())
        );
        assert_eq!(
            item_key("/graphs", "/graphs/market%20pipeline"),
            Some("market pipeline".into())
        );
        assert_eq!(item_key("/workflows", "/workflows/a/b"), None);
        assert_eq!(item_key("/workflows", "/workflowsx/a"), None);
        assert_eq!(item_key("/triggers", "/executions/a"), None);
    }

    #[test]
    fn the_pane_keeps_the_query_of_the_list() {
        // At the list: the query of the URL.
        assert_eq!(
            list_query(false, "?status=Failed").as_deref(),
            Some("status=Failed")
        );
        assert_eq!(list_query(false, "").as_deref(), Some(""));
        // At an item: not the item's own query; the pane keeps the list's.
        assert_eq!(list_query(true, "?tab=docs"), None);
    }

    #[test]
    fn the_executions_pane_asks_with_the_filter_of_the_list() {
        let q = executions_query("status=Failed&workflow=demo%20flow&offset=50");
        assert_eq!(q.status.as_deref(), Some("Failed"));
        assert_eq!(q.workflow.as_deref(), Some("demo flow"));
        assert_eq!(q.offset, Some(50));
        assert_eq!(q.limit, Some(PANE_EXECUTIONS));
        let q = executions_query("");
        assert_eq!((q.status, q.workflow, q.offset), (None, None, None));
        assert_eq!(executions_query("offset=x").offset, None);
    }

    #[test]
    fn the_filter_shows_in_words_and_the_link_keeps_it() {
        assert_eq!(
            filter_words("status=Failed&workflow=demo_fail_workflow").as_deref(),
            Some("Failed · demo_fail_workflow")
        );
        assert_eq!(filter_words("offset=50"), None);
        assert_eq!(filter_words(""), None);
        assert_eq!(
            list_href("/executions", "status=Failed"),
            "/executions?status=Failed"
        );
        assert_eq!(list_href("/graphs", ""), "/graphs");
    }
}
