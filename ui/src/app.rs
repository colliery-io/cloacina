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

//! Route map (CLOACI-I-0117 IA) — identical paths to the React SPA so
//! bookmarks, the e2e suite, and the embedded-serving SPA fallback all keep
//! working across the swap.

use leptos::prelude::*;
use leptos_router::components::{ParentRoute, Redirect, Route, Router, Routes};
use leptos_router::path;

use crate::auth::{provide_auth, use_auth};
use crate::routes::access::{Access, redirect_to};
use crate::routes::connect::{Connect, connect_path};
use crate::routes::execution_detail::ExecutionDetail;
use crate::routes::executions::Executions;
use crate::routes::graph_detail::GraphDetail;
use crate::routes::graphs::Graphs;
use crate::routes::health::{FleetRedirect, Health, OperationsRedirect};
use crate::routes::overview::Overview;
use crate::routes::trigger_detail::TriggerDetail;
use crate::routes::triggers::Triggers;
use crate::routes::workflow_detail::WorkflowDetail;
use crate::routes::workflow_upload::WorkflowUpload;
use crate::routes::workflows::Workflows;
use crate::shell::Shell;
use crate::split::{Section, SplitSection};

// A path no route matches. With the `e2e-fixtures` feature, the test pages
// live there, outside the auth gate.
#[cfg(feature = "e2e-fixtures")]
use crate::routes::markdown_fixture::Unmatched;
#[cfg(not(feature = "e2e-fixtures"))]
use crate::routes::stubs::NotFound as Unmatched;

/// Gate: no active connection → the connect screen. A tab that was opened at
/// a link with no connection takes the link along, so the sign-in returns to
/// it (CLOACINA-T-1569).
#[component]
fn RequireAuth() -> impl IntoView {
    let auth = use_auth();
    // A move from the list pane of the split view: the breadcrumb of the
    // shell reads it, the pane sets it.
    crate::breadcrumb::provide_list_move();
    view! {
        <Show
            when=move || auth.connection().is_some()
            fallback=move || {
                view! { <Redirect path=connect_path(auth.take_return_to().as_deref()) /> }
            }
        >
            <Shell />
        </Show>
    }
}

#[component]
pub fn App() -> impl IntoView {
    let auth = provide_auth();
    // Light / dark / hyper / system: the health menu of the top bar and the
    // ThemeToggle of the connect gate read this; index.html runs
    // THEME_INIT_SCRIPT so the first paint already has the stored theme.
    aurora_leptos::theme::provide_theme();
    view! {
        // The full Aurora stylesheet and the opt-in hyper theme, injected at
        // mount. index.html carries a one-rule critical style (the system
        // canvas colour) so the pre-wasm blank page has the right theme.
        <aurora_leptos::AuroraStyles hyper=true />
        // No page until the tab knows its connection: a tab that starts
        // with none first asks the other tabs (a short, bounded wait).
        <Show when=move || auth.ready.get()>
            <Router>
                <crate::nav::PageTitle />
                <Routes fallback=Unmatched>
                    <Route path=path!("/connect") view=Connect />
                    <ParentRoute path=path!("") view=RequireAuth>
                        <Route path=path!("") view=Overview />
                        // Before the Workflows section, so `upload` is not a
                        // workflow.
                        <Route path=path!("workflows/upload") view=WorkflowUpload />
                        // The split view (CLOACINA-T-1543): each section is a
                        // parent route that keeps its list beside the item.
                        <ParentRoute
                            path=path!("workflows")
                            view=|| view! { <SplitSection section=Section::Workflows /> }
                        >
                            <Route path=path!("") view=Workflows />
                            <Route path=path!(":name") view=WorkflowDetail />
                        </ParentRoute>
                        <ParentRoute
                            path=path!("executions")
                            view=|| view! { <SplitSection section=Section::Executions /> }
                        >
                            <Route path=path!("") view=Executions />
                            <Route path=path!(":id") view=ExecutionDetail />
                        </ParentRoute>
                        <ParentRoute
                            path=path!("triggers")
                            view=|| view! { <SplitSection section=Section::Triggers /> }
                        >
                            <Route path=path!("") view=Triggers />
                            <Route path=path!(":name") view=TriggerDetail />
                        </ParentRoute>
                        <ParentRoute
                            path=path!("graphs")
                            view=|| view! { <SplitSection section=Section::Graphs /> }
                        >
                            <Route path=path!("") view=Graphs />
                            <Route path=path!(":name") view=GraphDetail />
                        </ParentRoute>
                        <Route path=path!("platform/health") view=Health />
                        <Route path=path!("operations") view=OperationsRedirect />
                        <Route path=path!("access") view=Access />
                        <Route path=path!("keys") view=|| redirect_to("keys") />
                        <Route path=path!("secrets") view=|| redirect_to("secrets") />
                        <Route path=path!("accounts") view=|| redirect_to("accounts") />
                        <Route path=path!("fleet") view=FleetRedirect />
                        // Settings is gone (CLOACINA-T-1542): the theme, the
                        // server and Disconnect are in the health menu.
                        <Route path=path!("settings") view=|| view! { <Redirect path="/" /> } />
                    </ParentRoute>
                </Routes>
            </Router>
        </Show>
    }
}
