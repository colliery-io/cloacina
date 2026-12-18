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

//! Authenticated shell (CLOACINA-T-1542): Aurora's `AppShell` (sticky top
//! bar, a sidebar that is a drawer below 768 px, one `<main>`).
//!
//! The top bar holds, left to right: the brand, the tenant switcher, the
//! breadcrumb of the page, the search control (`search.rs`) and the health
//! control. The health control shows
//! the health of the platform from the rows of the Health page, and its menu
//! holds the issues, the theme, the server and Disconnect. The sidebar holds
//! the destinations only, in three groups.

use std::sync::Arc;

use aurora_leptos::components::{
    AppShell, Dot, Menu, MenuDivider, MenuItem, MenuLabel, SideNav, SideNavGroup, SideNavLink,
};
use aurora_leptos::theme::{toggle_choices, use_theme};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos_router::components::Outlet;
use leptos_router::hooks::{use_location, use_navigate};

use crate::auth::use_auth;
use crate::brand::Brand;
use crate::breadcrumb::Breadcrumb;
use crate::ops::use_ops_lost;
use crate::routes::health::{
    HEALTH_PATH, PlatformHealth, provide_server_version, use_component_rows, use_server_version,
};
use crate::search::SearchControl;

/// A sidebar link, active on its path (and, unless `end`, on sub-paths).
#[component]
fn NavItem(
    #[prop(into)] to: String,
    #[prop(into)] label: String,
    #[prop(optional)] end: bool,
    /// A coloured square marker (the orchestration trio): a hue token.
    #[prop(optional, into)]
    marker: String,
) -> impl IntoView {
    let location = use_location();
    let to_for_match = to.clone();
    let active = Signal::derive(move || {
        let path = location.pathname.get();
        if end {
            path == to_for_match
        } else {
            path == to_for_match || path.starts_with(&format!("{to_for_match}/"))
        }
    });
    view! {
        <SideNavLink href=to active=active marker=marker>
            {label}
        </SideNavLink>
    }
}

/// The top bar after the brand: tenant, breadcrumb, search, health.
#[component]
fn TopBar() -> impl IntoView {
    view! {
        <div class="app-topbar">
            <TenantSwitcher />
            <Breadcrumb />
            <span class="app-topbar__spacer"></span>
            <SearchControl />
            <HealthControl />
        </div>
    }
}

/// The sidebar: destinations only.
#[component]
fn Sidebar() -> impl IntoView {
    view! {
        <SideNav label="Main">
            <SideNavGroup>
                <NavItem to="/" label="Overview" end=true />
                <NavItem to="/executions" label="Executions" />
            </SideNavGroup>
            <SideNavGroup label="Orchestration">
                <NavItem to="/workflows" label="Workflows" marker=token::ICE />
                <NavItem to="/triggers" label="Triggers" marker=token::VIOLET />
                <NavItem to="/graphs" label="Graphs" marker=token::TEAL />
            </SideNavGroup>
            <SideNavGroup label="Platform">
                <NavItem to=HEALTH_PATH label="Health" />
                <NavItem to="/access" label="Access" />
            </SideNavGroup>
        </SideNav>
    }
}

/// Sidebar + main-content scaffold around the routed outlet.
#[component]
pub fn Shell() -> impl IntoView {
    // App-level data plumbing (T-0933): the shared poll tick and the warm
    // ops-metrics WS both live for the whole authenticated session.
    crate::data::provide_poll_tick();
    crate::ops::provide_ops_metrics();
    provide_server_version();

    view! {
        <AppShell
            brand=Arc::new(|| view! { <Brand /> }.into_any())
            header=Box::new(|| view! { <TopBar /> }.into_any())
            navbar=Box::new(|| view! { <Sidebar /> }.into_any())
        >
            <Outlet />
        </AppShell>
    }
}

/// The health control: a dot and "Healthy", the count of issues, or a fault
/// when the server does not answer. It reads the rows of the Health page, so
/// the two never disagree. Its menu lists each issue, links to Health, and
/// holds the theme, the server and Disconnect.
#[component]
fn HealthControl() -> impl IntoView {
    let auth = use_auth();
    let navigate = StoredValue::new(use_navigate());
    let rows = use_component_rows();
    let lost = use_ops_lost();
    let version = use_server_version();
    let theme = use_theme();
    let health = Memo::new(move |_| rows.with(|r| PlatformHealth::of(r.as_deref(), lost.get())));

    let server_url = move || auth.connection().map(|c| c.server_url).unwrap_or_default();
    let version_line = move || match version.get() {
        Some(v) => format!("Version {v}"),
        None => "Version not reported".to_string(),
    };

    let trigger = Box::new(move || {
        view! {
            {move || view! { <Dot color=health.get().tone().color() size=8 /> }}
            <span class="app-health__label">{move || health.get().label()}</span>
            <span class="app-health__caret" aria-hidden="true">"▾"</span>
        }
        .into_any()
    });

    view! {
        <div
            class="app-health"
            data-testid="health-control"
            data-state=move || health.get().key()
        >
            <Menu trigger=trigger trigger_class="app-health__trigger" align="end">
                {move || match health.get() {
                    PlatformHealth::Issues(issues) => view! {
                        <MenuLabel>"Issues"</MenuLabel>
                        {issues
                            .into_iter()
                            .map(|row| view! {
                                <MenuItem href=HEALTH_PATH>
                                    <Dot color=row.tone.color() size=7 />
                                    <span data-testid="health-issue">
                                        {format!("{}: {}", row.name, row.state)}
                                    </span>
                                </MenuItem>
                            })
                            .collect_view()}
                        <MenuDivider />
                    }
                    .into_any(),
                    PlatformHealth::NoAnswer => view! {
                        <div class="app-health__note" role="none" data-testid="health-no-answer">
                            "The server does not answer. The page shows its last data."
                        </div>
                        <MenuDivider />
                    }
                    .into_any(),
                    PlatformHealth::Connecting | PlatformHealth::Healthy => ().into_any(),
                }}
                <MenuItem href=HEALTH_PATH>"Open Health"</MenuItem>
                <MenuDivider />
                <MenuLabel>"Theme"</MenuLabel>
                {toggle_choices(true)
                    .into_iter()
                    .map(|t| view! {
                        <MenuItem on_click=Callback::new(move |_| theme.set(t))>
                            <span class="app-health__check" aria-hidden="true">
                                {move || if theme.choice.get() == t { "✓" } else { "" }}
                            </span>
                            {t.label()}
                        </MenuItem>
                    })
                    .collect_view()}
                <MenuDivider />
                <MenuLabel>"Server"</MenuLabel>
                <div class="app-health__fact" role="none" data-testid="health-server-url">
                    {server_url}
                </div>
                <div class="app-health__fact" role="none" data-testid="health-server-version">
                    {version_line}
                </div>
                <MenuDivider />
                <MenuItem
                    danger=true
                    on_click=Callback::new(move |_| {
                        auth.disconnect();
                        navigate.with_value(|n| n("/connect", Default::default()));
                    })
                >
                    "Disconnect"
                </MenuItem>
            </Menu>
        </div>
    }
}

/// The tenant switcher (T-0779): the active connection plus a drop-down list
/// of the saved tenants, an "Add tenant" entry, and per-row remove. A click
/// outside or Escape closes the list. (Aurora's `Menu` has no row with a
/// second action, so this stays local.)
#[component]
pub fn TenantSwitcher() -> impl IntoView {
    use leptos::wasm_bindgen::JsCast;

    let auth = use_auth();
    let open = RwSignal::new(false);
    let navigate = use_navigate();
    let root = NodeRef::<leptos::html::Div>::new();

    let active_label = move || {
        auth.connection()
            .map(|c| c.label)
            .unwrap_or_else(|| "—".to_string())
    };

    let outside = window_event_listener(leptos::ev::mousedown, move |ev| {
        if !open.get_untracked() {
            return;
        }
        let inside = root.get_untracked().is_some_and(|r| {
            ev.target()
                .and_then(|t| t.dyn_into::<web_sys::Node>().ok())
                .is_some_and(|n| r.contains(Some(&n)))
        });
        if !inside {
            open.set(false);
        }
    });
    on_cleanup(move || outside.remove());

    view! {
        <div
            class="app-tenant"
            node_ref=root
            on:keydown=move |ev: web_sys::KeyboardEvent| {
                if ev.key() == "Escape" && open.get_untracked() {
                    open.set(false);
                }
            }
        >
            <button
                type="button"
                class="app-tenant__trigger"
                title="Tenant"
                aria-expanded=move || if open.get() { "true" } else { "false" }
                on:click=move |_| open.update(|v| *v = !*v)
            >
                <span class="app-tenant__current">{active_label}</span>
                <span class="app-tenant__caret" aria-hidden="true">"▾"</span>
            </button>
            <Show when=move || open.get()>
                <div class="app-tenant__list">
                    <For
                        each=move || auth.connections.get()
                        key=|c| c.label.clone()
                        children=move |c| {
                            let label = c.label.clone();
                            let switch_label = label.clone();
                            let remove_label = label.clone();
                            view! {
                                <div class="app-tenant__row">
                                    <button
                                        type="button"
                                        class="app-tenant__item"
                                        on:click=move |_| {
                                            auth.switch_to(&switch_label);
                                            open.set(false);
                                        }
                                    >
                                        {label.clone()}
                                    </button>
                                    <button
                                        type="button"
                                        class="app-tenant__remove"
                                        title="Remove"
                                        aria-label=format!("Remove {label}")
                                        on:click=move |_| auth.remove_connection(&remove_label)
                                    >
                                        "×"
                                    </button>
                                </div>
                            }
                        }
                    />
                    <button
                        type="button"
                        class="app-tenant__add"
                        on:click={
                            let navigate = navigate.clone();
                            move |_| {
                                open.set(false);
                                navigate("/connect?add=1", Default::default());
                            }
                        }
                    >
                        "+ Add tenant"
                    </button>
                </div>
            </Show>
        </div>
    }
}
