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

//! The Access page (CLOACINA-T-1541): who and what can reach the tenant. One
//! page with the tabs "API keys", "Secrets" and "Accounts". Each tab is the
//! view of [`keys`](super::keys), [`secrets`](super::secrets) or
//! [`accounts`](super::accounts). The tab is the `tab` query parameter:
//! `/access` (API keys), `/access?tab=secrets`, `/access?tab=accounts`.

use aurora_leptos::components::{Button, PageHeader, TabPanel, Tabs};
use leptos::prelude::*;
use leptos_router::NavigateOptions;
use leptos_router::components::Redirect;

use crate::auth::use_auth;
use crate::nav::{UrlTabs, url_tab_href, url_tabs, use_url_tab};
use crate::routes::accounts::Accounts;
use crate::routes::keys::Keys;
use crate::routes::secrets::Secrets;

const PATH: &str = "/access";
const KEYS: &str = "keys";
const SECRETS: &str = "secrets";
const ACCOUNTS: &str = "accounts";

/// The tabs of the page, in `?tab=`.
const TABS: UrlTabs = &[
    (KEYS, "API keys"),
    (SECRETS, "Secrets"),
    (ACCOUNTS, "Accounts"),
];

/// The view of an old path (`/keys`, `/secrets`, `/accounts`): it replaces
/// the path with the URL of the tab.
pub fn redirect_to(tab: &'static str) -> impl IntoView {
    let options = NavigateOptions {
        replace: true,
        ..Default::default()
    };
    view! { <Redirect path=url_tab_href(PATH, TABS, tab) options=options /> }
}

#[component]
pub fn Access() -> impl IntoView {
    let auth = use_auth();
    // The tab is in `?tab=`.
    let tab = use_url_tab(TABS);

    // The create dialog of the API keys tab. Its button is in the header.
    let create_key_open = RwSignal::new(false);

    view! {
        <div class="app-page">
            <PageHeader
                title="Access"
                sub="The API keys, secrets and local accounts of the tenant."
                actions=Box::new(move || view! {
                    <Show when=move || tab.get() == KEYS && auth.can_admin()>
                        <Button on_click=Callback::new(move |_| create_key_open.set(true))>"+ Create key"</Button>
                    </Show>
                }.into_any())
            />
            <Tabs tabs=url_tabs(PATH, TABS) value=tab label="Access">
                <TabPanel value=KEYS><Keys create_open=create_key_open /></TabPanel>
                <TabPanel value=SECRETS><Secrets /></TabPanel>
                <TabPanel value=ACCOUNTS><Accounts /></TabPanel>
            </Tabs>
        </div>
    }
}
