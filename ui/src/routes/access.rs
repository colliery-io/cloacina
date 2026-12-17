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

use aurora_leptos::components::{Button, PageHeader, TabItem, TabPanel, Tabs};
use leptos::prelude::*;
use leptos_router::NavigateOptions;
use leptos_router::components::Redirect;
use leptos_router::hooks::{use_navigate, use_query_map};

use crate::auth::use_auth;
use crate::routes::accounts::Accounts;
use crate::routes::keys::Keys;
use crate::routes::secrets::Secrets;

const KEYS: &str = "keys";
const SECRETS: &str = "secrets";
const ACCOUNTS: &str = "accounts";

/// The tab that a `tab` query value names. No value, or a value that names
/// no tab, is the first tab.
fn tab_of(query: Option<&str>) -> &'static str {
    match query {
        Some(SECRETS) => SECRETS,
        Some(ACCOUNTS) => ACCOUNTS,
        _ => KEYS,
    }
}

/// The URL of a tab. The first tab has no query.
fn href_of(tab: &str) -> String {
    match tab_of(Some(tab)) {
        KEYS => "/access".to_string(),
        other => format!("/access?tab={other}"),
    }
}

/// The view of an old path (`/keys`, `/secrets`, `/accounts`): it replaces
/// the path with the URL of the tab.
pub fn redirect_to(tab: &'static str) -> impl IntoView {
    let options = NavigateOptions {
        replace: true,
        ..Default::default()
    };
    view! { <Redirect path=href_of(tab) options=options /> }
}

#[component]
pub fn Access() -> impl IntoView {
    let auth = use_auth();
    let navigate = use_navigate();
    let query = use_query_map();

    let url_tab = Memo::new(move |_| tab_of(query.read().get("tab").as_deref()));
    let tab = RwSignal::new(url_tab.get_untracked().to_string());
    // The URL sets the tab: a link, a reload, Back and Forward.
    Effect::new(move |_| {
        let from_url = url_tab.get();
        if tab.get_untracked() != from_url {
            tab.set(from_url.to_string());
        }
    });
    // The tab list sets the URL: a click or an arrow key.
    Effect::new(move |_| {
        let selected = tab.get();
        if selected != url_tab.get_untracked() {
            navigate(&href_of(&selected), Default::default());
        }
    });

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
            <Tabs
                tabs=vec![
                    TabItem::new(KEYS, "API keys"),
                    TabItem::new(SECRETS, "Secrets"),
                    TabItem::new(ACCOUNTS, "Accounts"),
                ]
                value=tab
                label="Access"
            >
                <TabPanel value=KEYS><Keys create_open=create_key_open /></TabPanel>
                <TabPanel value=SECRETS><Secrets /></TabPanel>
                <TabPanel value=ACCOUNTS><Accounts /></TabPanel>
            </Tabs>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_value_names_its_tab_and_any_other_value_is_the_first_tab() {
        assert_eq!(tab_of(None), KEYS);
        assert_eq!(tab_of(Some("keys")), KEYS);
        assert_eq!(tab_of(Some("secrets")), SECRETS);
        assert_eq!(tab_of(Some("accounts")), ACCOUNTS);
        assert_eq!(tab_of(Some("fleet")), KEYS);
    }

    #[test]
    fn each_tab_has_its_url_and_the_first_tab_has_no_query() {
        assert_eq!(href_of(KEYS), "/access");
        assert_eq!(href_of(SECRETS), "/access?tab=secrets");
        assert_eq!(href_of(ACCOUNTS), "/access?tab=accounts");
    }
}
