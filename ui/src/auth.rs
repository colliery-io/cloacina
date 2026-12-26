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

//! Connection identity + session (CLOACI-I-0117 REQ-001 / T-0779 / T-0800 /
//! T-0803), semantics 1:1 with the React `AuthContext`:
//!
//! * the credential is a bearer key in `sessionStorage` (NFR-005) — cleared
//!   on tab close; storage keys `cloacina.connections` / `cloacina.active`
//!   are UNCHANGED so a session survives the React→Leptos swap;
//! * a tab that starts with no connection asks the other tabs of the origin
//!   for theirs on a `BroadcastChannel` (CLOACINA-T-1569), and keeps the
//!   answer in its own `sessionStorage`. The key is never in `localStorage`
//!   or a cookie, so it is gone when the last tab closes;
//! * the app holds a LIST of labeled connections (one per tenant) with an
//!   active one (T-0779) — the tenant switcher flips between them;
//! * minted (local/OIDC) keys are silently re-minted every 10 minutes
//!   (T-0800). A local key goes through `/auth/refresh`; a non-refreshable
//!   pasted key just stops the loop. The keys of an OIDC sign-in go through
//!   `/auth/memberships` together (CLOACINA-T-1599, CLOACINA-A-0027): one
//!   call keeps each tenant of the sign-in alive, adds a tenant that the
//!   sign-in gained and drops one that it lost;
//! * Disconnect logs out each minted connection at the server. A pasted key
//!   is only forgotten: a logout would revoke it for each of its users;
//! * `can_write` / `can_admin` derive from the whoami-resolved role and fail
//!   CLOSED while the role is unknown (T-0803).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use base64::Engine;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use cloacina_client::{Client, ClientBuilder};

const STORE_KEY: &str = "cloacina.connections";
const ACTIVE_KEY: &str = "cloacina.active";
const LEGACY_KEY: &str = "cloacina.connection";
/// Set while the tab has no connection because its user removed it. Such a
/// tab does not ask the other tabs: Disconnect holds across a reload.
const DISCONNECTED_KEY: &str = "cloacina.disconnected";
/// The tenants of an OIDC sign-in that the user removed from the switcher,
/// as `<server url> <tenant>`. A refresh of the sign-in does not add them
/// again.
const HIDDEN_KEY: &str = "cloacina.hidden";

/// `Connection::minted_by` of a key that an OIDC sign-in minted.
pub const MINTED_BY_OIDC: &str = "oidc";
/// `Connection::minted_by` of a key that a local login minted.
pub const MINTED_BY_LOCAL: &str = "local";

/// The time between two refreshes of the minted keys. A minted key lives 15
/// minutes.
const REFRESH_EVERY_MS: u32 = 10 * 60 * 1000;
/// The time to the next try after a refresh that got no answer.
const REFRESH_RETRY_MS: u32 = 60 * 1000;
/// How long a tab whose key was refused waits for the new keys of another
/// tab before it ends the sign-in.
const OTHER_TAB_WAIT_MS: u32 = 3000;

/// The `BroadcastChannel` on which the tabs of one origin pass the
/// connection (CLOACINA-T-1569).
const CHANNEL: &str = "cloacina.connection";
/// The longest that a tab with no connection waits for the other tabs.
const ANSWER_WAIT_MS: u32 = 200;
/// After the first answer, the wait for the answers of the other tabs.
const MORE_ANSWERS_WAIT_MS: u32 = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    #[serde(default)]
    pub label: String,
    #[serde(rename = "serverUrl")]
    pub server_url: String,
    #[serde(rename = "apiKey")]
    pub api_key: String,
    pub tenant: String,
    /// `read` | `write` | `admin`, resolved via `/auth/whoami`. `None` for a
    /// session restored before the role was known — resolved on next load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// God-mode (cross-tenant platform admin).
    #[serde(rename = "isAdmin", default, skip_serializing_if = "Option::is_none")]
    pub is_admin: Option<bool>,
    /// The login that minted the key: [`MINTED_BY_OIDC`] or
    /// [`MINTED_BY_LOCAL`]. `None`: a pasted key, which no login minted.
    #[serde(rename = "mintedBy", default, skip_serializing_if = "Option::is_none")]
    pub minted_by: Option<String>,
}

impl Connection {
    fn is_oidc(&self) -> bool {
        self.minted_by.as_deref() == Some(MINTED_BY_OIDC)
    }
}

/// A minted tenant membership from an OIDC login (T-0800).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Membership {
    pub key: String,
    pub tenant: String,
    #[serde(default)]
    pub role: String,
}

/// What a connected tab gives to a tab that asks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Handoff {
    connections: Vec<Connection>,
    /// The label of the active connection of the answering tab.
    active: String,
    /// When the user last pressed a key or a pointer button in the answering
    /// tab, in milliseconds since the epoch. 0: never.
    last_input: f64,
}

impl Handoff {
    fn is_valid(&self) -> bool {
        self.connections.iter().any(|c| c.label == self.active)
    }
}

/// A message on `CHANNEL`, as JSON text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum TabMessage {
    /// A tab with no connection asks for one.
    Request { id: String },
    /// A connected tab answers the request `to`.
    Answer {
        to: String,
        #[serde(flatten)]
        handoff: Handoff,
    },
    /// A tab refreshed a minted key. The server revoked the old key, so each
    /// tab that holds it takes the new one.
    KeyChanged { old_key: String, new_key: String },
    /// A tab got the memberships of an OIDC sign-in again
    /// (CLOACINA-T-1599). The server revoked `old_keys`, so each tab that
    /// holds one of them takes the new memberships.
    LoginChanged {
        server_url: String,
        old_keys: Vec<String>,
        memberships: Vec<Membership>,
    },
    /// A tab logged out the logins of `keys` at the server
    /// (CLOACINA-T-1599). The keys no longer work, so each tab forgets the
    /// connections that hold them.
    LoggedOut { keys: Vec<String> },
}

/// The entry of `HIDDEN_KEY` for a tenant of a server.
fn hidden_entry(server_url: &str, tenant: &str) -> String {
    format!("{server_url} {tenant}")
}

/// The connections of a tab after the server gave the memberships of the
/// OIDC sign-in on `server_url` again (CLOACINA-T-1599).
///
/// - A connection of the sign-in takes the new key and the role of its
///   tenant. It keeps its place and its label.
/// - A connection of the sign-in whose tenant is not in `memberships` goes.
/// - A tenant that is new to the sign-in gets a connection at the end,
///   unless the user removed it (`hidden`) or another connection has its
///   label.
/// - A connection of another server, of a local login or of a pasted key
///   does not change.
fn apply_memberships(
    connections: &[Connection],
    server_url: &str,
    memberships: &[Membership],
    hidden: &[String],
) -> Vec<Connection> {
    let of_login = |c: &Connection| c.is_oidc() && c.server_url == server_url;
    let mut out: Vec<Connection> = Vec::with_capacity(connections.len());
    for c in connections {
        if !of_login(c) {
            out.push(c.clone());
            continue;
        }
        if let Some(m) = memberships.iter().find(|m| m.tenant == c.tenant) {
            let mut c = c.clone();
            c.api_key = m.key.clone();
            if !m.role.is_empty() {
                c.role = Some(m.role.clone());
            }
            out.push(c);
        }
    }
    for m in memberships {
        let held = out.iter().any(|c| of_login(c) && c.tenant == m.tenant);
        let label_taken = out.iter().any(|c| c.label == m.tenant);
        if held || label_taken || hidden.contains(&hidden_entry(server_url, &m.tenant)) {
            continue;
        }
        out.push(Connection {
            label: m.tenant.clone(),
            server_url: server_url.to_string(),
            api_key: m.key.clone(),
            tenant: m.tenant.clone(),
            role: (!m.role.is_empty()).then(|| m.role.clone()),
            is_admin: None,
            minted_by: Some(MINTED_BY_OIDC.to_string()),
        });
    }
    out
}

/// The connections that one pass of the refresh timer asks the server
/// about: the active connection, then one connection of each other OIDC
/// sign-in (one for each server). One call refreshes all the tenants of a
/// sign-in, so its other connections need no call of their own. A local
/// login or a pasted key that is not active is not refreshed, as before.
fn refresh_targets(connections: &[Connection], active: Option<&str>) -> Vec<Connection> {
    let mut targets: Vec<Connection> = connections
        .iter()
        .filter(|c| Some(c.label.as_str()) == active)
        .cloned()
        .collect();
    for c in connections.iter().filter(|c| c.is_oidc()) {
        let covered = targets
            .iter()
            .any(|t| t.is_oidc() && t.server_url == c.server_url);
        if !covered {
            targets.push(c.clone());
        }
    }
    targets
}

/// The active label after the list changed: the old one if it is still in
/// the list, else the first connection.
fn active_after(connections: &[Connection], active: Option<&str>) -> Option<String> {
    active
        .filter(|a| connections.iter().any(|c| c.label == *a))
        .map(str::to_string)
        .or_else(|| connections.first().map(|c| c.label.clone()))
}

fn load_hidden() -> Vec<String> {
    session_storage()
        .and_then(|s| s.get_item(HIDDEN_KEY).ok().flatten())
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn store_hidden(hidden: &[String]) {
    let Some(store) = session_storage() else {
        return;
    };
    if hidden.is_empty() {
        let _ = store.remove_item(HIDDEN_KEY);
    } else if let Ok(raw) = serde_json::to_string(hidden) {
        let _ = store.set_item(HIDDEN_KEY, &raw);
    }
}

/// The answer that a new tab takes: the one of the tab that its user used
/// last. A Cmd-click is a pointer press, so that is the tab the link was
/// opened from. Of two equal answers, the first.
fn pick_answer(answers: Vec<Handoff>) -> Option<Handoff> {
    answers.into_iter().reduce(|best, next| {
        if next.last_input > best.last_input {
            next
        } else {
            best
        }
    })
}

fn post(channel: &web_sys::BroadcastChannel, message: &TabMessage) {
    if let Ok(raw) = serde_json::to_string(message) {
        let _ = channel.post_message(&wasm_bindgen::JsValue::from_str(&raw));
    }
}

/// The link the tab was opened at: path, query and fragment. `None` for the
/// Overview and for the connect screen.
fn opened_link() -> Option<String> {
    let location = web_sys::window()?.location();
    let path = location.pathname().ok()?;
    if path == "/" || path == "/connect" {
        return None;
    }
    Some(format!(
        "{path}{}{}",
        location.search().unwrap_or_default(),
        location.hash().unwrap_or_default()
    ))
}

fn session_storage() -> Option<web_sys::Storage> {
    web_sys::window()?.session_storage().ok().flatten()
}

/// True when the user of this tab removed its connection.
fn was_disconnected() -> bool {
    session_storage()
        .and_then(|s| s.get_item(DISCONNECTED_KEY).ok().flatten())
        .is_some()
}

fn load_state() -> (Vec<Connection>, Option<String>) {
    let Some(store) = session_storage() else {
        return (Vec::new(), None);
    };
    let mut connections: Vec<Connection> = store
        .get_item(STORE_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    // Migrate a pre-T-0779 single connection.
    if connections.is_empty()
        && let Some(raw) = store.get_item(LEGACY_KEY).ok().flatten()
        && let Ok(mut c) = serde_json::from_str::<Connection>(&raw)
    {
        if c.label.is_empty() {
            c.label = c.tenant.clone();
        }
        connections = vec![c];
        let _ = store.remove_item(LEGACY_KEY);
    }
    let mut active = store.get_item(ACTIVE_KEY).ok().flatten();
    if active
        .as_ref()
        .map(|a| !connections.iter().any(|c| &c.label == a))
        .unwrap_or(true)
    {
        active = connections.first().map(|c| c.label.clone());
    }
    if connections.is_empty() {
        active = None;
    }
    (connections, active)
}

fn persist(connections: &[Connection], active: Option<&str>) {
    let Some(store) = session_storage() else {
        return;
    };
    if let Ok(raw) = serde_json::to_string(connections) {
        let _ = store.set_item(STORE_KEY, &raw);
    }
    if connections.is_empty() {
        let _ = store.set_item(DISCONNECTED_KEY, "1");
    } else {
        let _ = store.remove_item(DISCONNECTED_KEY);
    }
    match active {
        Some(a) => {
            let _ = store.set_item(ACTIVE_KEY, a);
        }
        None => {
            let _ = store.remove_item(ACTIVE_KEY);
        }
    }
}

/// Build a client for a connection. Cheap; call per use.
pub fn client_for(conn: &Connection) -> Result<Client, String> {
    ClientBuilder::new(&conn.server_url)
        .api_key(&conn.api_key)
        .tenant(&conn.tenant)
        .build()
        .map_err(|e| e.to_string())
}

#[derive(Clone, Copy)]
pub struct Auth {
    pub connections: RwSignal<Vec<Connection>>,
    pub active: RwSignal<Option<String>>,
    /// False while a tab that started with no connection waits for the other
    /// tabs. The app shows no page until it is true.
    pub ready: RwSignal<bool>,
    /// The link the tab was opened at with no connection. Cleared when
    /// another tab gives the connection.
    return_to: StoredValue<Option<String>>,
}

impl Auth {
    pub fn connection(&self) -> Option<Connection> {
        let active = self.active.get()?;
        self.connections
            .get()
            .into_iter()
            .find(|c| c.label == active)
    }

    /// The authenticated client for the active connection. Only call under
    /// the auth guard. (Consumed by the Wave-2+ data layer, T-0933.)
    #[allow(dead_code)]
    pub fn client(&self) -> Option<Client> {
        self.connection().and_then(|c| client_for(&c).ok())
    }

    /// T-0803 role gates — unknown role fails closed. (Consumed by the
    /// role-gated views from Wave 2 on.)
    #[allow(dead_code)]
    pub fn can_write(&self) -> bool {
        self.connection()
            .map(|c| {
                c.is_admin.unwrap_or(false)
                    || matches!(c.role.as_deref(), Some("admin") | Some("write"))
            })
            .unwrap_or(false)
    }

    #[allow(dead_code)]
    pub fn can_admin(&self) -> bool {
        self.connection()
            .map(|c| c.is_admin.unwrap_or(false) || c.role.as_deref() == Some("admin"))
            .unwrap_or(false)
    }

    /// The link the tab was opened at, for the sign-in to return to. Given
    /// once: a later Disconnect goes to the plain connect screen.
    pub fn take_return_to(&self) -> Option<String> {
        let link = self.return_to.get_value();
        self.return_to.set_value(None);
        link
    }

    /// What this tab gives to a tab that asks. `None`: not connected.
    fn handoff(&self, last_input: f64) -> Option<Handoff> {
        let handoff = Handoff {
            connections: self.connections.get_untracked(),
            active: self.active.get_untracked()?,
            last_input,
        };
        handoff.is_valid().then_some(handoff)
    }

    /// Take the connections of another tab.
    fn adopt(&self, handoff: Handoff) {
        self.return_to.set_value(None);
        persist(&handoff.connections, Some(&handoff.active));
        self.connections.set(handoff.connections);
        self.active.set(Some(handoff.active));
    }

    /// Another tab refreshed `old_key`: take the key that replaced it.
    fn replace_key(&self, old_key: &str, new_key: &str) {
        if !self
            .connections
            .get_untracked()
            .iter()
            .any(|c| c.api_key == old_key)
        {
            return;
        }
        self.connections.update(|list| {
            for c in list.iter_mut().filter(|c| c.api_key == old_key) {
                c.api_key = new_key.to_string();
            }
        });
        persist(
            &self.connections.get_untracked(),
            self.active.get_untracked().as_deref(),
        );
    }

    /// Take the memberships that the server gave again for the OIDC sign-in
    /// on `server_url` (CLOACINA-T-1599). See [`apply_memberships`].
    fn take_memberships(&self, server_url: &str, memberships: &[Membership]) {
        let list = apply_memberships(
            &self.connections.get_untracked(),
            server_url,
            memberships,
            &load_hidden(),
        );
        self.set_connections(list);
    }

    /// The OIDC sign-in on `server_url` is over: forget its connections.
    /// With no connection left, the app shows the connect screen.
    fn end_sign_in(&self, server_url: &str) {
        let list: Vec<Connection> = self
            .connections
            .get_untracked()
            .into_iter()
            .filter(|c| !(c.is_oidc() && c.server_url == server_url))
            .collect();
        self.set_connections(list);
    }

    /// Another tab logged out the logins of `keys`: forget the connections
    /// that hold them.
    fn forget_keys(&self, keys: &[String]) {
        let list = self.connections.get_untracked();
        if !list.iter().any(|c| keys.contains(&c.api_key)) {
            return;
        }
        self.set_connections(
            list.into_iter()
                .filter(|c| !keys.contains(&c.api_key))
                .collect(),
        );
    }

    /// Replace the list. The active connection stays if it is still in the
    /// list.
    fn set_connections(&self, list: Vec<Connection>) {
        let active = active_after(&list, self.active.get_untracked().as_deref());
        persist(&list, active.as_deref());
        self.connections.set(list);
        self.active.set(active);
    }

    /// The keys of the OIDC sign-in on `server_url` that this tab holds.
    fn sign_in_keys(&self, server_url: &str) -> Vec<String> {
        self.connections
            .get_untracked()
            .into_iter()
            .filter(|c| c.is_oidc() && c.server_url == server_url)
            .map(|c| c.api_key)
            .collect()
    }

    fn upsert(&self, conn: Connection, make_active: bool) {
        self.connections.update(|list| {
            list.retain(|c| c.label != conn.label);
            list.push(conn.clone());
        });
        if make_active {
            self.active.set(Some(conn.label.clone()));
        }
        persist(
            &self.connections.get_untracked(),
            self.active.get_untracked().as_deref(),
        );
    }

    /// Validate a connection against the server, then save it and make it
    /// active. Validation = health (server up) + listWorkflows (key works for
    /// this tenant, surfaces 401/403) + whoami (role for gating; soft-fails).
    pub async fn connect(&self, mut conn: Connection) -> Result<(), String> {
        let probe = client_for(&conn)?;
        probe.health().await.map_err(|e| e.to_string())?;
        probe
            .list_workflows(None)
            .await
            .map_err(|e| e.to_string())?;
        if let Ok(me) = probe.whoami().await {
            conn.role = me.get("role").and_then(|v| v.as_str()).map(String::from);
            conn.is_admin = me.get("is_admin").and_then(|v| v.as_bool());
        }
        self.upsert(conn, true);
        Ok(())
    }

    /// Save several freshly-minted connections at once (an OIDC login
    /// granting multiple tenants) and enter one. Only the entered one is
    /// validated.
    pub async fn enter_memberships(
        &self,
        conns: Vec<Connection>,
        active_label: &str,
    ) -> Result<(), String> {
        // A new sign-in shows each of its tenants again.
        store_hidden(&[]);
        let chosen = conns
            .iter()
            .find(|c| c.label == active_label)
            .or(conns.first())
            .cloned()
            .ok_or_else(|| "no memberships to enter".to_string())?;
        for c in &conns {
            if c.label != chosen.label {
                self.upsert(c.clone(), false);
            }
        }
        self.connect(chosen).await
    }

    /// Switch to a previously-saved connection (no re-validation, T-0779).
    pub fn switch_to(&self, label: &str) {
        if self
            .connections
            .get_untracked()
            .iter()
            .any(|c| c.label == label)
        {
            self.active.set(Some(label.to_string()));
            persist(&self.connections.get_untracked(), Some(label));
        }
    }

    /// Remove a saved connection; if it was active, fall back to another.
    /// A tenant of an OIDC sign-in stays removed: the next refresh of the
    /// sign-in does not add it again.
    pub fn remove_connection(&self, label: &str) {
        if let Some(c) = self
            .connections
            .get_untracked()
            .iter()
            .find(|c| c.label == label && c.is_oidc())
        {
            let mut hidden = load_hidden();
            let entry = hidden_entry(&c.server_url, &c.tenant);
            if !hidden.contains(&entry) {
                hidden.push(entry);
                store_hidden(&hidden);
            }
        }
        self.connections
            .update(|list| list.retain(|c| c.label != label));
        if self.active.get_untracked().as_deref() == Some(label) {
            let next = self
                .connections
                .get_untracked()
                .first()
                .map(|c| c.label.clone());
            self.active.set(next);
        }
        persist(
            &self.connections.get_untracked(),
            self.active.get_untracked().as_deref(),
        );
    }

    /// Clear ALL connections and return to the connect gate. Each key that a
    /// login minted is logged out at the server (CLOACINA-T-1599): a logout
    /// with one key of an OIDC sign-in ends the keys of all its tenants. A
    /// pasted key is only forgotten, because a logout revokes the key.
    ///
    /// The other tabs hold the same minted keys. They get a message, and
    /// forget the connections of those keys. A pasted key stays in the
    /// other tabs.
    pub fn disconnect(&self) {
        let minted: Vec<Connection> = self
            .connections
            .get_untracked()
            .into_iter()
            .filter(|c| c.minted_by.is_some())
            .collect();
        if !minted.is_empty()
            && let Ok(channel) = web_sys::BroadcastChannel::new(CHANNEL)
        {
            post(
                &channel,
                &TabMessage::LoggedOut {
                    keys: minted.iter().map(|c| c.api_key.clone()).collect(),
                },
            );
            channel.close();
        }
        leptos::task::spawn_local(async move {
            for conn in minted {
                // A key of a sign-in that an earlier logout of this loop
                // ended gets 401: nothing is left to do for it.
                if let Ok(client) = client_for(&conn) {
                    let _ = client.logout().await;
                }
            }
        });
        store_hidden(&[]);
        self.connections.set(Vec::new());
        self.active.set(None);
        if let Some(store) = session_storage() {
            let _ = store.remove_item(STORE_KEY);
            let _ = store.remove_item(ACTIVE_KEY);
            let _ = store.remove_item(LEGACY_KEY);
            let _ = store.set_item(DISCONNECTED_KEY, "1");
        }
    }

    fn patch(&self, label: &str, f: impl Fn(&mut Connection)) {
        self.connections.update(|list| {
            if let Some(c) = list.iter_mut().find(|c| c.label == label) {
                f(c);
            }
        });
        persist(
            &self.connections.get_untracked(),
            self.active.get_untracked().as_deref(),
        );
    }
}

/// Decode the `#memberships=<b64url json>` fragment payload (T-0800).
pub fn decode_memberships(raw: &str) -> Option<Vec<Membership>> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(raw))
        .or_else(|_| base64::engine::general_purpose::STANDARD.decode(raw))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Join the channel of the tabs of this origin (CLOACINA-T-1569). A connected
/// tab answers each request for the connection; a tab that is not connected
/// never answers. With `ask`, the tab asks for the connection, takes the
/// answer of the tab its user used last, and sets `auth.ready` after at most
/// `ANSWER_WAIT_MS`.
fn join_tabs(auth: Auth, ask: bool) -> Option<web_sys::BroadcastChannel> {
    let channel = web_sys::BroadcastChannel::new(CHANNEL).ok();

    let last_input = Rc::new(Cell::new(0.0));
    for event in ["pointerdown", "keydown"] {
        let last_input = last_input.clone();
        let _ = window_event_listener_untyped(event, move |_| {
            last_input.set(js_sys::Date::now());
        });
    }

    let answers: Rc<RefCell<Vec<Handoff>>> = Rc::default();
    // End the wait, with the best answer if there is one.
    let finish = {
        let answers = answers.clone();
        move || {
            if auth.ready.get_untracked() {
                return;
            }
            if let Some(handoff) = pick_answer(answers.take()) {
                auth.adopt(handoff);
            }
            auth.ready.set(true);
        }
    };
    let Some(channel) = channel else {
        finish();
        return None;
    };

    let request_id = ask.then(|| format!("{:x}", (js_sys::Math::random() * 1e15) as u64));
    let on_message = {
        let channel = channel.clone();
        let request_id = request_id.clone();
        let finish = finish.clone();
        Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            let Some(message) = event
                .data()
                .as_string()
                .and_then(|raw| serde_json::from_str::<TabMessage>(&raw).ok())
            else {
                return;
            };
            match message {
                TabMessage::Request { id } => {
                    if let Some(handoff) = auth.handoff(last_input.get()) {
                        post(&channel, &TabMessage::Answer { to: id, handoff });
                    }
                }
                TabMessage::Answer { to, handoff } => {
                    if auth.ready.get_untracked()
                        || request_id.as_deref() != Some(to.as_str())
                        || !handoff.is_valid()
                    {
                        return;
                    }
                    let first = answers.borrow().is_empty();
                    answers.borrow_mut().push(handoff);
                    if first {
                        let finish = finish.clone();
                        leptos::task::spawn_local(async move {
                            gloo_timers::future::TimeoutFuture::new(MORE_ANSWERS_WAIT_MS).await;
                            finish();
                        });
                    }
                }
                TabMessage::KeyChanged { old_key, new_key } => {
                    auth.replace_key(&old_key, &new_key);
                }
                TabMessage::LoggedOut { keys } => auth.forget_keys(&keys),
                TabMessage::LoginChanged {
                    server_url,
                    old_keys,
                    memberships,
                } => {
                    let held = auth.sign_in_keys(&server_url);
                    if held.iter().any(|k| old_keys.contains(k)) {
                        auth.take_memberships(&server_url, &memberships);
                    }
                }
            }
        })
    };
    channel.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    // The listener lives as long as the tab.
    on_message.forget();

    if let Some(id) = request_id {
        post(&channel, &TabMessage::Request { id });
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(ANSWER_WAIT_MS).await;
            finish();
        });
    }
    Some(channel)
}

/// Install the auth context, the channel between tabs and the two background
/// loops (silent refresh, restored-session role resolution). Call once at
/// app root.
pub fn provide_auth() -> Auth {
    let (connections, active) = load_state();
    // A tab with no connection asks the other tabs, unless its user
    // disconnected it.
    let ask = connections.is_empty() && !was_disconnected();
    let return_to = if connections.is_empty() {
        opened_link()
    } else {
        None
    };
    let auth = Auth {
        connections: RwSignal::new(connections),
        active: RwSignal::new(active),
        ready: RwSignal::new(!ask),
        return_to: StoredValue::new(return_to),
    };
    provide_context(auth);
    let channel = join_tabs(auth, ask);

    // T-0800: silent refresh — every 10 min re-mint the minted keys (TTL
    // ~15m). The other tabs that hold an old key get the new one
    // (CLOACINA-T-1569): the server revoked theirs.
    leptos::task::spawn_local(async move {
        let mut non_refreshable: Vec<String> = Vec::new();
        let mut wait = REFRESH_EVERY_MS;
        loop {
            gloo_timers::future::TimeoutFuture::new(wait).await;
            wait = REFRESH_EVERY_MS;
            let targets = refresh_targets(
                &auth.connections.get_untracked(),
                auth.active.get_untracked().as_deref(),
            );
            for conn in targets {
                if non_refreshable.contains(&conn.api_key) {
                    continue;
                }
                let Ok(client) = client_for(&conn) else {
                    continue;
                };
                // CLOACINA-T-1599: an OIDC sign-in refreshes the keys of all
                // its tenants in one call, so a switch works to the end of
                // the sign-in. A sign-in from before the route gets
                // `not_refreshable`, and refreshes this key only.
                if conn.is_oidc() {
                    match refresh_sign_in(auth, &conn, &client, channel.as_ref()).await {
                        SignInRefresh::Done => continue,
                        SignInRefresh::NoAnswer => {
                            wait = REFRESH_RETRY_MS;
                            continue;
                        }
                        SignInRefresh::OneKeyOnly => {}
                    }
                }
                match client.refresh().await {
                    Ok(res) => {
                        if let Some(key) = res.get("key").and_then(|v| v.as_str()) {
                            auth.replace_key(&conn.api_key, key);
                            if let Some(channel) = &channel {
                                post(
                                    channel,
                                    &TabMessage::KeyChanged {
                                        old_key: conn.api_key.clone(),
                                        new_key: key.to_string(),
                                    },
                                );
                            }
                        }
                    }
                    Err(_) => non_refreshable.push(conn.api_key.clone()),
                }
            }
        }
    });

    // T-0803: a restored session may lack a role — resolve via whoami so
    // gating reflects the real role instead of staying failed-closed.
    Effect::new(move |_| {
        let Some(conn) = auth.connection() else {
            return;
        };
        if conn.role.is_some() {
            return;
        }
        leptos::task::spawn_local(async move {
            let Ok(client) = client_for(&conn) else {
                return;
            };
            if let Ok(me) = client.whoami().await {
                let role = me.get("role").and_then(|v| v.as_str()).map(String::from);
                let is_admin = me.get("is_admin").and_then(|v| v.as_bool());
                auth.patch(&conn.label, move |c| {
                    c.role = role.clone();
                    c.is_admin = is_admin;
                });
            }
        });
    });

    auth
}

/// How a refresh of an OIDC sign-in ended.
enum SignInRefresh {
    /// The tab has the new keys, or the sign-in is over, or another tab did
    /// the refresh.
    Done,
    /// No answer from the server: try again soon.
    NoAnswer,
    /// The server has no memberships for this key: refresh the key alone.
    OneKeyOnly,
}

/// Get the memberships of the OIDC sign-in of `conn` again, and give them to
/// this tab and to the other tabs (CLOACINA-T-1599).
async fn refresh_sign_in(
    auth: Auth,
    conn: &Connection,
    client: &Client,
    channel: Option<&web_sys::BroadcastChannel>,
) -> SignInRefresh {
    use cloacina_client::ClientError;

    let old_keys = auth.sign_in_keys(&conn.server_url);
    match client.memberships().await {
        Ok(body) => {
            let Ok(memberships) = serde_json::from_value::<Vec<Membership>>(body) else {
                return SignInRefresh::NoAnswer;
            };
            auth.take_memberships(&conn.server_url, &memberships);
            if let Some(channel) = channel {
                post(
                    channel,
                    &TabMessage::LoginChanged {
                        server_url: conn.server_url.clone(),
                        old_keys,
                        memberships,
                    },
                );
            }
            SignInRefresh::Done
        }
        Err(ClientError::InvalidRequest(_)) => SignInRefresh::OneKeyOnly,
        // 409 `login_changed`: another tab does the refresh now, and sends
        // the new keys.
        Err(ClientError::Server { status: 409, .. }) => SignInRefresh::Done,
        Err(ClientError::Auth(_)) => {
            // The key is refused. Another tab can have replaced it a moment
            // ago: wait for its message. If the key is still the same, the
            // sign-in is over.
            gloo_timers::future::TimeoutFuture::new(OTHER_TAB_WAIT_MS).await;
            if auth.sign_in_keys(&conn.server_url).contains(&conn.api_key) {
                auth.end_sign_in(&conn.server_url);
            }
            SignInRefresh::Done
        }
        Err(_) => SignInRefresh::NoAnswer,
    }
}

pub fn use_auth() -> Auth {
    use_context::<Auth>().expect("Auth context installed at app root")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(label: &str, key: &str) -> Connection {
        Connection {
            label: label.to_string(),
            server_url: "http://192.0.2.1:8080".to_string(),
            api_key: key.to_string(),
            tenant: label.to_string(),
            role: Some("admin".to_string()),
            is_admin: None,
            minted_by: None,
        }
    }

    const SERVER: &str = "http://192.0.2.1:8080";

    fn sso(label: &str, key: &str) -> Connection {
        Connection {
            minted_by: Some(MINTED_BY_OIDC.to_string()),
            ..conn(label, key)
        }
    }

    fn member(tenant: &str, key: &str, role: &str) -> Membership {
        Membership {
            key: key.to_string(),
            tenant: tenant.to_string(),
            role: role.to_string(),
        }
    }

    fn keys(list: &[Connection]) -> Vec<(&str, &str)> {
        list.iter()
            .map(|c| (c.label.as_str(), c.api_key.as_str()))
            .collect()
    }

    #[test]
    fn each_tenant_of_the_sign_in_takes_its_new_key_and_role() {
        let list = vec![sso("public", "clk_a"), sso("svc-billing", "clk_b")];
        let answer = vec![
            member("svc-billing", "clk_b2", "read"),
            member("public", "clk_a2", "write"),
        ];
        let out = apply_memberships(&list, SERVER, &answer, &[]);
        assert_eq!(
            keys(&out),
            vec![("public", "clk_a2"), ("svc-billing", "clk_b2")],
            "each connection keeps its place"
        );
        assert_eq!(out[0].role.as_deref(), Some("write"));
        assert_eq!(out[1].role.as_deref(), Some("read"));
    }

    #[test]
    fn a_new_tenant_is_added_and_a_removed_tenant_goes() {
        let list = vec![sso("public", "clk_a"), sso("old-team", "clk_b")];
        let answer = vec![
            member("public", "clk_a2", "write"),
            member("svc-billing", "clk_c", "read"),
        ];
        let out = apply_memberships(&list, SERVER, &answer, &[]);
        assert_eq!(
            keys(&out),
            vec![("public", "clk_a2"), ("svc-billing", "clk_c")]
        );
        assert!(out[1].is_oidc());
        assert_eq!(out[1].server_url, SERVER);
        assert_eq!(out[1].role.as_deref(), Some("read"));
        // The active connection went: the first one is active.
        assert_eq!(
            active_after(&out, Some("old-team")).as_deref(),
            Some("public")
        );
        assert_eq!(
            active_after(&out, Some("svc-billing")).as_deref(),
            Some("svc-billing")
        );
        assert_eq!(active_after(&[], Some("public")), None);
    }

    #[test]
    fn a_pasted_key_a_local_login_and_another_server_do_not_change() {
        let mut other_server = sso("public", "clk_o");
        other_server.label = "other".to_string();
        other_server.server_url = "http://192.0.2.2:8080".to_string();
        let mut local = conn("acme", "clk_l");
        local.minted_by = Some(MINTED_BY_LOCAL.to_string());
        let list = vec![
            conn("pasted", "clk_p"),
            local.clone(),
            other_server.clone(),
            sso("public", "clk_a"),
        ];
        // `acme` is a tenant of the sign-in too, but a local login has the
        // label: the sign-in adds no second connection with it.
        let answer = vec![
            member("public", "clk_a2", "write"),
            member("acme", "clk_x", "read"),
        ];
        let out = apply_memberships(&list, SERVER, &answer, &[]);
        assert_eq!(
            keys(&out),
            vec![
                ("pasted", "clk_p"),
                ("acme", "clk_l"),
                ("other", "clk_o"),
                ("public", "clk_a2"),
            ]
        );
        assert_eq!(out[1], local);
        assert_eq!(out[2], other_server);
    }

    #[test]
    fn a_tenant_that_the_user_removed_is_not_added_again() {
        let list = vec![sso("public", "clk_a")];
        let answer = vec![
            member("public", "clk_a2", "write"),
            member("svc-billing", "clk_c", "read"),
        ];
        let hidden = vec![hidden_entry(SERVER, "svc-billing")];
        let out = apply_memberships(&list, SERVER, &answer, &hidden);
        assert_eq!(keys(&out), vec![("public", "clk_a2")]);
        // The same tenant name on another server is not hidden.
        let hidden = vec![hidden_entry("http://192.0.2.2:8080", "svc-billing")];
        let out = apply_memberships(&list, SERVER, &answer, &hidden);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn one_pass_of_the_timer_asks_once_for_each_sign_in() {
        let mut other_server = sso("public", "clk_o");
        other_server.label = "other".to_string();
        other_server.server_url = "http://192.0.2.2:8080".to_string();
        let list = vec![
            conn("pasted", "clk_p"),
            sso("public", "clk_a"),
            sso("svc-billing", "clk_b"),
            other_server,
        ];
        // The active connection of a sign-in stands for the sign-in.
        assert_eq!(
            keys(&refresh_targets(&list, Some("svc-billing"))),
            vec![("svc-billing", "clk_b"), ("other", "clk_o")]
        );
        // A pasted key is active: each sign-in still gets its call.
        assert_eq!(
            keys(&refresh_targets(&list, Some("pasted"))),
            vec![("pasted", "clk_p"), ("public", "clk_a"), ("other", "clk_o")]
        );
        assert!(refresh_targets(&[], None).is_empty());
    }

    #[test]
    fn a_stored_connection_from_before_this_field_reads_as_a_pasted_key() {
        let raw = r#"{"label":"public","serverUrl":"http://192.0.2.1:8080","apiKey":"clk_a","tenant":"public"}"#;
        let c: Connection = serde_json::from_str(raw).unwrap();
        assert_eq!(c.minted_by, None);
        let raw = serde_json::to_string(&sso("public", "clk_a")).unwrap();
        assert!(raw.contains(r#""mintedBy":"oidc""#), "{raw}");
    }

    #[test]
    fn the_login_changed_message_is_tagged_json() {
        let message = TabMessage::LoginChanged {
            server_url: SERVER.to_string(),
            old_keys: vec!["clk_a".to_string()],
            memberships: vec![member("public", "clk_a2", "write")],
        };
        let raw = serde_json::to_string(&message).unwrap();
        assert!(raw.contains(r#""type":"login_changed""#), "{raw}");
        assert_eq!(serde_json::from_str::<TabMessage>(&raw).unwrap(), message);
    }

    fn handoff(active: &str, last_input: f64) -> Handoff {
        Handoff {
            connections: vec![conn("public", "clk_a"), conn("acme", "clk_b")],
            active: active.to_string(),
            last_input,
        }
    }

    #[test]
    fn a_new_tab_takes_the_answer_of_the_tab_used_last() {
        assert_eq!(pick_answer(vec![]), None);
        let picked = pick_answer(vec![
            handoff("public", 10.0),
            handoff("acme", 30.0),
            handoff("public", 20.0),
        ]);
        assert_eq!(picked.map(|h| h.active).as_deref(), Some("acme"));
        // Equal: the first answer.
        let picked = pick_answer(vec![handoff("public", 0.0), handoff("acme", 0.0)]);
        assert_eq!(picked.map(|h| h.active).as_deref(), Some("public"));
    }

    #[test]
    fn an_answer_is_valid_only_with_its_active_connection() {
        assert!(handoff("acme", 0.0).is_valid());
        assert!(!handoff("other", 0.0).is_valid());
        let empty = Handoff {
            connections: vec![],
            active: "public".to_string(),
            last_input: 0.0,
        };
        assert!(!empty.is_valid());
    }

    #[test]
    fn the_messages_between_tabs_are_tagged_json() {
        let request = TabMessage::Request { id: "r1".into() };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({"type": "request", "id": "r1"})
        );

        let answer = TabMessage::Answer {
            to: "r1".into(),
            handoff: Handoff {
                connections: vec![conn("public", "clk_a")],
                active: "public".into(),
                last_input: 5.0,
            },
        };
        let json = serde_json::to_value(&answer).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "type": "answer",
                "to": "r1",
                "connections": [{
                    "label": "public",
                    "serverUrl": "http://192.0.2.1:8080",
                    "apiKey": "clk_a",
                    "tenant": "public",
                    "role": "admin",
                }],
                "active": "public",
                "last_input": 5.0,
            })
        );
        assert_eq!(serde_json::from_value::<TabMessage>(json).unwrap(), answer);

        let changed = TabMessage::KeyChanged {
            old_key: "clk_a".into(),
            new_key: "clk_c".into(),
        };
        assert_eq!(
            serde_json::to_value(&changed).unwrap(),
            serde_json::json!({"type": "key_changed", "old_key": "clk_a", "new_key": "clk_c"})
        );
    }

    #[test]
    fn text_that_is_not_a_message_is_not_read() {
        assert!(serde_json::from_str::<TabMessage>("{\"type\":\"other\"}").is_err());
        assert!(serde_json::from_str::<TabMessage>("{\"type\":\"answer\",\"to\":\"r1\"}").is_err());
        assert!(serde_json::from_str::<TabMessage>("hello").is_err());
    }
}
