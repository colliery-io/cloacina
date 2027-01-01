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

//! The Health page (CLOACINA-T-1540). It replaces the Operations page and
//! the Agent fleet page. Tab "Components": one row per component, from the
//! warm ops snapshot (`crate::ops`). Tab "Agents": the agent roster from the
//! same snapshot, the tenant's agent limit, and provision / deprovision.
//! For a platform admin, "Components" also has the build queue of each tenant
//! with a package that waits or builds, from `GET /v1/compiler/status`
//! (CLOACINA-T-1634).
//!
//! The page is at `/platform/health`, not `/health`: the server keeps
//! `/health` for its liveness route, so a reload of `/health` would get JSON.
//! The tab is in the query (`?tab=agents`).
//!
//! The fleet and limits endpoints have no typed SDK methods: the page uses
//! the client's `get_json` / `post_json`.

use aurora_leptos::components::{
    Alert, Button, Dot, LiveIndicator, LiveState, Loading, PageHeader, Pill, SectionLabel,
    StatTile, TabPanel, Table, Tabs,
};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos_router::components::Redirect;
use serde_json::Value;

use cloacina_api_types::CompilerStatus;

use crate::auth::{client_for, use_auth};
use crate::components::CountCell;
use crate::data::{once_resource, poll_resource};
use crate::nav::{UrlTabs, url_tab_href, url_tabs, use_url_tab};
use crate::ops::use_ops_metrics;

/// The path of the page. Links to the Health page use this.
pub const HEALTH_PATH: &str = "/platform/health";

const TAB_COMPONENTS: &str = "components";
const TAB_AGENTS: &str = "agents";

/// The tabs of the page, in `?tab=`.
const TABS: UrlTabs = &[(TAB_COMPONENTS, "Components"), (TAB_AGENTS, "Agents")];

/// What no agents means for the tasks of the tenant (CLOACINA-T-1566). It
/// depends on where the server runs tasks: `server.tasks_run_in_process` of
/// the ops snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
enum NoAgents {
    /// The server runs tasks in its process: a supported setup, not a fault.
    InProcess,
    /// The server runs no task in its process: each task waits for an agent.
    TasksWait,
    /// The snapshot does not say where tasks run: an older server.
    NotReported,
}

impl NoAgents {
    fn of(m: &Value) -> Self {
        match m["server"]["tasks_run_in_process"].as_bool() {
            Some(true) => NoAgents::InProcess,
            Some(false) => NoAgents::TasksWait,
            None => NoAgents::NotReported,
        }
    }

    fn tone(self) -> Tone {
        match self {
            NoAgents::TasksWait => Tone::Bad,
            NoAgents::InProcess | NoAgents::NotReported => Tone::Neutral,
        }
    }

    /// The state of the executor row.
    fn state(self) -> &'static str {
        match self {
            NoAgents::InProcess => "in-process",
            NoAgents::TasksWait => "no agents",
            NoAgents::NotReported => "not reported",
        }
    }

    /// The full line: the detail of the executor row, and the Agents tab.
    fn text(self) -> &'static str {
        match self {
            NoAgents::InProcess => "No agents registered. Work runs on the in-process executor.",
            NoAgents::TasksWait => "No agents registered. Tasks wait for an agent.",
            NoAgents::NotReported => {
                "No agents registered. The server does not report where tasks run."
            }
        }
    }
}

/// How a component row reads: the colour of its state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Tone {
    Ok,
    Busy,
    Warn,
    Bad,
    Neutral,
}

impl Tone {
    pub(crate) fn color(self) -> &'static str {
        match self {
            Tone::Ok => token::OK,
            Tone::Busy => token::ICE,
            Tone::Warn => token::GOLD,
            Tone::Bad => token::BAD,
            Tone::Neutral => token::MUTED,
        }
    }

    /// The value of the row's `data-tone` attribute.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Tone::Ok => "ok",
            Tone::Busy => "busy",
            Tone::Warn => "warn",
            Tone::Bad => "bad",
            Tone::Neutral => "neutral",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ComponentRow {
    pub(crate) key: &'static str,
    pub(crate) name: &'static str,
    pub(crate) state: String,
    pub(crate) tone: Tone,
    pub(crate) detail: String,
}

impl ComponentRow {
    /// A row that needs the operator: a fault or a warning.
    pub(crate) fn is_issue(&self) -> bool {
        matches!(self.tone, Tone::Bad | Tone::Warn)
    }
}

/// The health of the platform in one state, for the health control of the
/// top bar (CLOACINA-T-1542). It reads the same rows as this page.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PlatformHealth {
    /// No ops snapshot yet.
    Connecting,
    /// The server does not answer: its ops socket closed and stayed closed.
    NoAnswer,
    /// No row is a fault or a warning.
    Healthy,
    /// The rows that are a fault or a warning, in the order of the page.
    Issues(Vec<ComponentRow>),
}

impl PlatformHealth {
    /// `rows` of the last snapshot, and `lost` when the server stopped
    /// answering. A lost server is a fault whatever its last rows said.
    pub(crate) fn of(rows: Option<&[ComponentRow]>, lost: bool) -> Self {
        if lost {
            return PlatformHealth::NoAnswer;
        }
        let Some(rows) = rows else {
            return PlatformHealth::Connecting;
        };
        let issues: Vec<ComponentRow> = rows.iter().filter(|r| r.is_issue()).cloned().collect();
        if issues.is_empty() {
            PlatformHealth::Healthy
        } else {
            PlatformHealth::Issues(issues)
        }
    }

    /// The text of the control.
    pub(crate) fn label(&self) -> String {
        match self {
            PlatformHealth::Connecting => "Connecting…".into(),
            PlatformHealth::NoAnswer => "Not answering".into(),
            PlatformHealth::Healthy => "Healthy".into(),
            PlatformHealth::Issues(rows) if rows.len() == 1 => "1 issue".into(),
            PlatformHealth::Issues(rows) => format!("{} issues", rows.len()),
        }
    }

    /// The colour of the dot: a fault when a row is a fault or the server
    /// does not answer, a warning when the issues are only warnings.
    pub(crate) fn tone(&self) -> Tone {
        match self {
            PlatformHealth::Connecting => Tone::Neutral,
            PlatformHealth::NoAnswer => Tone::Bad,
            PlatformHealth::Healthy => Tone::Ok,
            PlatformHealth::Issues(rows) if rows.iter().any(|r| r.tone == Tone::Bad) => Tone::Bad,
            PlatformHealth::Issues(_) => Tone::Warn,
        }
    }

    /// The value of the control's `data-state` attribute.
    pub(crate) fn key(&self) -> &'static str {
        match self {
            PlatformHealth::Connecting => "connecting",
            PlatformHealth::NoAnswer => "fault",
            PlatformHealth::Healthy => "ok",
            PlatformHealth::Issues(_) => "issues",
        }
    }
}

fn fmt_time(ts: Option<&str>) -> String {
    ts.map_or_else(|| "never".to_string(), str::to_string)
}

fn ago_secs(seconds: Option<i64>) -> String {
    match seconds {
        None => "—".into(),
        Some(s) if s < 60 => format!("{s}s ago"),
        Some(s) if s < 3600 => format!("{}m ago", s / 60),
        Some(s) => format!("{}h ago", s / 3600),
    }
}

/// The component rows of one ops snapshot.
///
/// The snapshot has one readiness flag (`server.ready`): the database answers
/// and no computation graph of this view has crashed. It has no signal for
/// the database alone and none for a scheduler, so one row shows that flag.
/// The snapshot has no version: `server_version` comes from `GET /health`.
fn component_rows(m: &Value, server_version: Option<&str>) -> Vec<ComponentRow> {
    let alive = m["server"]["alive"].as_bool().unwrap_or(false);
    let ready = m["server"]["ready"].as_bool().unwrap_or(false);
    let server_detail = match server_version {
        Some(v) => format!("version {v}"),
        None => "version not reported".to_string(),
    };

    let compiler_status = m["compiler"]["status"].as_str().unwrap_or("idle");
    let compiler_tone = match compiler_status {
        "building" => Tone::Busy,
        "backlogged" => Tone::Warn,
        _ => Tone::Neutral,
    };

    let failed = m["reconciler"]["failed"].as_u64().unwrap_or(0);
    let reconciler_ok = m["reconciler"]["status"].as_str() == Some("ok");

    let fleet = m["fleet"].as_array().map(Vec::as_slice).unwrap_or_default();
    let busy: i64 = fleet
        .iter()
        .map(|a| a["in_flight"].as_i64().unwrap_or(0))
        .sum();
    let capacity: i64 = fleet
        .iter()
        .map(|a| a["max_concurrency"].as_i64().unwrap_or(0))
        .sum();
    let executor = if fleet.is_empty() {
        let no_agents = NoAgents::of(m);
        ComponentRow {
            key: "executor",
            name: "Executor",
            state: no_agents.state().into(),
            tone: no_agents.tone(),
            detail: no_agents.text().into(),
        }
    } else {
        ComponentRow {
            key: "executor",
            name: "Executor",
            state: format!(
                "{} agent{}",
                fleet.len(),
                if fleet.len() == 1 { "" } else { "s" }
            ),
            tone: Tone::Ok,
            detail: format!("{busy} in flight · {capacity} capacity"),
        }
    };

    vec![
        ComponentRow {
            key: "server",
            name: "Server",
            state: if alive { "alive" } else { "down" }.into(),
            tone: if alive { Tone::Ok } else { Tone::Bad },
            detail: server_detail,
        },
        ComponentRow {
            key: "readiness",
            name: "Database and graphs",
            state: if ready { "ready" } else { "not ready" }.into(),
            tone: if ready { Tone::Ok } else { Tone::Bad },
            detail: if ready {
                "database reachable · no crashed graphs".into()
            } else {
                m["server"]["reason"]
                    .as_str()
                    .unwrap_or("no reason given")
                    .to_string()
            },
        },
        ComponentRow {
            key: "compiler",
            name: "Compiler",
            state: compiler_status.to_string(),
            tone: compiler_tone,
            detail: format!(
                "{} pending · {} building · last success {}",
                m["compiler"]["pending"].as_u64().unwrap_or(0),
                m["compiler"]["building"].as_u64().unwrap_or(0),
                fmt_time(m["compiler"]["last_success_at"].as_str())
            ),
        },
        ComponentRow {
            key: "reconciler",
            name: "Reconciler",
            state: if reconciler_ok { "healthy" } else { "degraded" }.into(),
            tone: if reconciler_ok { Tone::Ok } else { Tone::Bad },
            detail: format!(
                "{} available · {failed} failed builds · last built {}",
                m["reconciler"]["built"].as_u64().unwrap_or(0),
                fmt_time(m["reconciler"]["last_built_at"].as_str())
            ),
        },
        executor,
    ]
}

/// The build queue of one tenant: a row of "Builds by tenant".
#[derive(Clone, Debug, PartialEq)]
struct TenantBuilds {
    tenant: String,
    /// `building` while a build of the tenant runs, else `backlogged`: the
    /// words of the compiler row.
    state: &'static str,
    tone: Tone,
    pending: u64,
    building: u64,
}

/// The rows of "Builds by tenant": each tenant of the compiler status. The
/// status has a tenant only while one of its packages waits or builds. A
/// tenant with packages that wait and no build has the warning tone: no
/// compiler builds them now.
fn tenant_builds(status: &CompilerStatus) -> Vec<TenantBuilds> {
    status
        .tenants
        .iter()
        .map(|t| {
            let (state, tone) = if t.building > 0 {
                ("building", Tone::Busy)
            } else {
                ("backlogged", Tone::Warn)
            };
            TenantBuilds {
                tenant: t.tenant.clone(),
                state,
                tone,
                pending: t.pending,
                building: t.building,
            }
        })
        .collect()
}

/// "Builds by tenant" (CLOACINA-T-1634): the build queue of each tenant with
/// a package that waits or builds. The compiler row above has the counts of
/// the tenant of this connection only. `GET /v1/compiler/status` is for a
/// platform admin, so only a platform admin asks for it. The section shows
/// only while a tenant has a row.
#[component]
fn TenantBuildQueues() -> impl IntoView {
    let auth = use_auth();
    let status = poll_resource(move |c| {
        let platform_admin = auth.connection().and_then(|c| c.is_admin) == Some(true);
        async move {
            if !platform_admin {
                return Ok(None);
            }
            c.compiler_status().await.map(Some)
        }
    });
    let rows = Memo::new(move |_| {
        status
            .get()
            .and_then(|r| r.ok())
            .flatten()
            .map(|s| tenant_builds(&s))
            .unwrap_or_default()
    });

    view! {
        <Show when=move || !rows.get().is_empty()>
            <div class="app-col" data-testid="health-tenant-builds">
                <SectionLabel
                    label="Builds by tenant"
                    divider=true
                    count=Signal::derive(move || Some(rows.get().len()))
                />
                <div class="app-panel app-panel--flush">
                    <Table label="Builds by tenant">
                        <thead>
                            <tr>
                                <th>"Tenant"</th>
                                <th>"State"</th>
                                <th>"Pending"</th>
                                <th>"Building"</th>
                            </tr>
                        </thead>
                        <tbody>
                            {move || {
                                rows.get()
                                    .into_iter()
                                    .map(|row| view! {
                                        <tr data-testid=format!("tenant-builds-{}", row.tenant) data-tone=row.tone.name()>
                                            <td><span class="app-name">{row.tenant.clone()}</span></td>
                                            <td><Pill color=row.tone.color()>{row.state}</Pill></td>
                                            <td><CountCell n=row.pending color=token::GOLD /></td>
                                            <td><CountCell n=row.building color=token::ICE /></td>
                                        </tr>
                                    })
                                    .collect_view()
                            }}
                        </tbody>
                    </Table>
                </div>
                <div class="app-small app-muted">
                    "A compiler builds the packages of one tenant. \
                     A tenant whose packages stay pending has no compiler."
                </div>
            </div>
        </Show>
    }
}

/// `/operations`: the old path of the component health.
#[component]
pub fn OperationsRedirect() -> impl IntoView {
    view! { <Redirect path=HEALTH_PATH /> }
}

/// `/fleet`: the old path of the agent fleet.
#[component]
pub fn FleetRedirect() -> impl IntoView {
    view! { <Redirect path=url_tab_href(HEALTH_PATH, TABS, TAB_AGENTS) /> }
}

#[derive(Clone, Copy)]
struct ServerVersion(Signal<Option<String>>);

/// Fetch the server's release once per connection, from its liveness route
/// (the ops snapshot has none). Call once under the auth guard (shell mount).
pub(crate) fn provide_server_version() {
    let health = once_resource(|c| async move { c.get_json::<Value>("/health").await });
    let version = Signal::derive(move || {
        health
            .get()
            .and_then(|r| r.ok())
            .and_then(|h| h["version"].as_str().map(str::to_string))
    });
    provide_context(ServerVersion(version));
}

/// The server's release, or `None` until it loads or when the server does
/// not report it.
pub(crate) fn use_server_version() -> Signal<Option<String>> {
    use_context::<ServerVersion>()
        .expect("ServerVersion installed under the shell")
        .0
}

/// The component rows of the connected server: the one source of component
/// health, for this page, for Overview and for the health control of the top
/// bar. `None` until the first ops snapshot arrives.
pub(crate) fn use_component_rows() -> Signal<Option<Vec<ComponentRow>>> {
    let ops = use_ops_metrics();
    let version = use_server_version();
    Signal::derive(move || {
        ops.get()
            .map(|m| component_rows(&m, version.get().as_deref()))
    })
}

/// Tab "Components": one row per component, then the builds by tenant.
#[component]
fn ComponentsTab() -> impl IntoView {
    let rows = use_component_rows();

    view! {
        <div class="app-col app-col--loose">
        <Show
            when=move || rows.get().is_some()
            fallback=|| view! { <span class="app-hint">"Subscribing to operational metrics…"</span> }
        >
            <div class="app-panel app-panel--flush">
                <Table label="Components">
                    <thead>
                        <tr>
                            <th>"Component"</th>
                            <th>"State"</th>
                            <th>"Detail"</th>
                        </tr>
                    </thead>
                    <tbody>
                        {move || {
                            rows.get()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|row| view! {
                                    <tr data-testid=format!("health-row-{}", row.key) data-tone=row.tone.name()>
                                        <td><span class="app-name">{row.name}</span></td>
                                        <td><Pill color=row.tone.color()>{row.state}</Pill></td>
                                        <td class="app-meta app-meta--md">{row.detail}</td>
                                    </tr>
                                })
                                .collect_view()
                        }}
                    </tbody>
                </Table>
            </div>
            <TenantBuildQueues />
        </Show>
        </div>
    }
}

/// The agent roster of the ops snapshot. When it is empty: one line that says
/// what no agents means on this server, as an alert when tasks wait.
#[component]
fn AgentRoster() -> impl IntoView {
    let ops = use_ops_metrics();
    let agents = Signal::derive(move || {
        ops.get()
            .and_then(|m| m["fleet"].as_array().cloned())
            .unwrap_or_default()
    });
    let no_agents = Signal::derive(move || NoAgents::of(&ops.get().unwrap_or_default()));

    view! {
        <div>
            <SectionLabel
                label="Agents"
                divider=true
                count=Signal::derive(move || ops.get().map(|_| agents.get().len()))
            />
            <Show
                when=move || ops.get().is_some()
                fallback=|| view! { <span class="app-hint">"Subscribing to operational metrics…"</span> }
            >
                <Show
                    when=move || !agents.get().is_empty()
                    fallback=move || {
                        let no_agents = no_agents.get();
                        let line = if no_agents.tone() == Tone::Bad {
                            view! { <Alert color=token::BAD>{no_agents.text()}</Alert> }.into_any()
                        } else {
                            view! { <div class="app-empty">{no_agents.text()}</div> }.into_any()
                        };
                        view! {
                            <div data-testid="health-no-agents" data-tone=no_agents.tone().name()>
                                {line}
                            </div>
                        }
                    }
                >
                    <div class="app-panel app-panel--flush">
                        <Table label="Agents">
                            <thead>
                                <tr>
                                    <th>"Agent"</th>
                                    <th>"Target"</th>
                                    <th>"Capacity"</th>
                                    <th>"Heartbeat"</th>
                                    <th>"Tenant"</th>
                                </tr>
                            </thead>
                            <tbody>
                                {move || agents
                                    .get()
                                    .iter()
                                    .map(|a| {
                                        let hb = a["seconds_since_heartbeat"].as_i64();
                                        let stale = hb.is_some_and(|s| s > 60);
                                        view! {
                                            <tr>
                                                <td>
                                                    <span class="app-row app-row--tight">
                                                        <Dot color=if stale { token::GOLD } else { token::OK } size=7 />
                                                        <span class="app-text app-strong">
                                                            {a["agent_id"].as_str().unwrap_or("—").to_string()}
                                                        </span>
                                                    </span>
                                                </td>
                                                <td class="app-meta app-meta--md app-faint">
                                                    {a["target_triple"].as_str().unwrap_or("—").to_string()}
                                                </td>
                                                <td class="app-meta app-meta--md">
                                                    {format!(
                                                        "{}/{} in flight",
                                                        a["in_flight"].as_i64().unwrap_or(0),
                                                        a["max_concurrency"].as_i64().unwrap_or(0)
                                                    )}
                                                </td>
                                                <td class="app-meta app-meta--md app-faint" class:app-gold=stale>
                                                    {ago_secs(hb)}
                                                </td>
                                                <td class="app-meta app-meta--md app-faint">
                                                    {a["tenant_id"].as_str().unwrap_or("—").to_string()}
                                                </td>
                                            </tr>
                                        }
                                    })
                                    .collect_view()}
                            </tbody>
                        </Table>
                    </div>
                </Show>
            </Show>
        </div>
    }
}

/// Tab "Agents": the roster, the tenant's agent limit, and the admin-gated
/// Provision +1 / Deprovision −1.
#[component]
fn AgentsTab() -> impl IntoView {
    let auth = use_auth();
    let refresh = RwSignal::new(0u32);
    let tenant = move || auth.connection().map(|c| c.tenant).unwrap_or_default();

    let fleet = poll_resource(move |c| {
        refresh.get();
        let t = tenant();
        async move { c.get_json::<Value>(&format!("/v1/tenants/{t}/fleet")).await }
    });
    let limits = poll_resource(move |c| {
        let t = tenant();
        async move {
            c.get_json::<Value>(&format!("/v1/tenants/{t}/limits"))
                .await
        }
    });

    let state = Signal::derive(move || fleet.get().and_then(|r| r.ok()));
    let field = move |name: &'static str| {
        Signal::derive(move || state.get().and_then(|s| s[name].as_i64()).unwrap_or(0))
    };
    let desired = field("desired_count");
    let actual = field("actual_count");
    let limit = field("effective_limit");
    let at_capacity = Signal::derive(move || state.get().is_some() && desired.get() >= limit.get());

    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());

    let scale = move |direction: &'static str| {
        let Some(conn) = auth.connection() else {
            return;
        };
        let t = conn.tenant.clone();
        busy.set(true);
        error.set(String::new());
        leptos::task::spawn_local(async move {
            let result = async {
                let client = client_for(&conn)?;
                client
                    .post_json::<Value, Value>(
                        &format!("/v1/tenants/{t}/fleet/{direction}"),
                        &Value::Null,
                    )
                    .await
                    .map_err(|e| e.to_string())
            }
            .await;
            busy.set(false);
            refresh.update(|n| *n += 1);
            if let Err(e) = result {
                error.set(e);
            }
        });
    };

    let n = |v: Signal<i64>| Signal::derive(move || v.get().to_string());

    view! {
        <div class="app-col app-col--loose">
            <AgentRoster />

            <div class="app-col">
                <SectionLabel label=format!("Agent limit for tenant {}", tenant()) divider=true />
                <Show
                    when=move || state.get().is_some()
                    fallback=|| view! { <Loading label="Loading agent limit…" /> }
                >
                    <div class="app-grid-3">
                        <StatTile label="Provisioned" value=n(desired) />
                        <StatTile label="Running" value=n(actual) color=token::ICE />
                        <StatTile label="Effective limit" value=n(limit) />
                    </div>
                </Show>

                {move || limits.get().and_then(|r| r.ok()).map(|l| {
                    let effective = l["effective_limit"].as_i64().unwrap_or(0);
                    let line = match l["tenant_override"].as_i64() {
                        Some(o) => format!("Effective limit {effective} = tenant override {o}."),
                        None => format!(
                            "Effective limit {effective} = platform default {} (no tenant override).",
                            l["default_max_agents"].as_i64().unwrap_or(0)
                        ),
                    };
                    view! { <div class="app-small app-muted">{line}</div> }
                })}
            </div>

            <Show
                when=move || auth.can_admin()
                fallback=|| view! {
                    <Alert color=token::GOLD>
                        "You need admin access to provision or deprovision agents."
                    </Alert>
                }
            >
                <div class="app-panel app-col">
                    <div class="app-name">"Provision agents"</div>
                    <div class="app-row">
                        <Button
                            disabled=Signal::derive(move || busy.get() || at_capacity.get())
                            on_click=Callback::new(move |_| scale("provision"))
                        >
                            "Provision +1"
                        </Button>
                        <Button
                            variant="default"
                            disabled=Signal::derive(move || busy.get() || desired.get() <= 0)
                            on_click=Callback::new(move |_| scale("deprovision"))
                        >
                            "Deprovision −1"
                        </Button>
                        <Show when=move || at_capacity.get()>
                            <span class="app-small app-muted">
                                {move || format!("At capacity ({}).", limit.get())}
                            </span>
                        </Show>
                    </div>
                    <Show when=move || !error.get().is_empty()>
                        <Alert color=token::BAD>{move || error.get()}</Alert>
                    </Show>
                </div>
            </Show>
        </div>
    }
}

#[component]
pub fn Health() -> impl IntoView {
    let ops = use_ops_metrics();
    let live_state = Signal::derive(move || {
        if ops.get().is_some() {
            LiveState::Live
        } else {
            LiveState::Connecting
        }
    });

    // The tab is in `?tab=`.
    let tab = use_url_tab(TABS);

    view! {
        <div class="app-page">
            <PageHeader
                title="Health"
                sub="The components of the connected server and the agents of this tenant."
                meta=Box::new(move || view! {
                    <LiveIndicator state=live_state live_label="live" connecting_label="connecting…" />
                }.into_any())
            />

            <Tabs tabs=url_tabs(HEALTH_PATH, TABS) value=tab label="Health views">
                <TabPanel value=TAB_COMPONENTS><ComponentsTab /></TabPanel>
                <TabPanel value=TAB_AGENTS><AgentsTab /></TabPanel>
            </Tabs>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// CLOACINA-T-1634: a tenant whose packages wait with no build has the
    /// warning tone; a tenant with a build that runs has the busy tone.
    #[test]
    fn a_tenant_with_packages_that_wait_and_no_build_is_backlogged() {
        let status: CompilerStatus = serde_json::from_value(json!({
            "status": "building", "pending": 3, "building": 1,
            "seconds_since_heartbeat": 2,
            "last_success_at": null, "last_failure_at": null,
            "tenants": [
                { "tenant": "public", "pending": 1, "building": 1 },
                { "tenant": "acme", "pending": 2, "building": 0 }
            ]
        }))
        .unwrap();
        let rows = tenant_builds(&status);
        assert_eq!(
            rows,
            vec![
                TenantBuilds {
                    tenant: "public".into(),
                    state: "building",
                    tone: Tone::Busy,
                    pending: 1,
                    building: 1,
                },
                TenantBuilds {
                    tenant: "acme".into(),
                    state: "backlogged",
                    tone: Tone::Warn,
                    pending: 2,
                    building: 0,
                },
            ]
        );
    }

    /// An older server gives no `tenants`: the section has no row.
    #[test]
    fn a_status_with_no_tenants_has_no_row() {
        let status: CompilerStatus = serde_json::from_value(json!({
            "status": "idle", "pending": 0, "building": 0,
            "seconds_since_heartbeat": null,
            "last_success_at": null, "last_failure_at": null
        }))
        .unwrap();
        assert!(tenant_builds(&status).is_empty());
    }

    fn snapshot(fleet: Value) -> Value {
        json!({
            "server": { "alive": true, "ready": true, "reason": null },
            "compiler": {
                "status": "idle", "pending": 0, "building": 0,
                "seconds_since_heartbeat": null,
                "last_success_at": null, "last_failure_at": null
            },
            "fleet": fleet,
            "reconciler": { "status": "ok", "built": 2, "failed": 0, "last_built_at": null },
            "ts": "2026-01-01T00:00:00Z"
        })
    }

    fn row(rows: &[ComponentRow], key: &str) -> ComponentRow {
        rows.iter()
            .find(|r| r.key == key)
            .unwrap_or_else(|| panic!("no row {key}"))
            .clone()
    }

    #[test]
    fn one_row_per_component() {
        let rows = component_rows(&snapshot(json!([])), Some("1.2.3"));
        let keys: Vec<_> = rows.iter().map(|r| r.key).collect();
        assert_eq!(
            keys,
            ["server", "readiness", "compiler", "reconciler", "executor"]
        );
    }

    /// A snapshot with no agents, from a server that reports where its tasks
    /// run.
    fn no_agents_snapshot(tasks_run_in_process: bool) -> Value {
        let mut m = snapshot(json!([]));
        m["server"]["tasks_run_in_process"] = json!(tasks_run_in_process);
        m
    }

    #[test]
    fn no_agents_on_a_server_that_runs_tasks_in_process_is_neutral() {
        let executor = row(&component_rows(&no_agents_snapshot(true), None), "executor");
        assert_eq!(executor.tone, Tone::Neutral);
        assert_eq!(executor.state, "in-process");
        assert!(executor.detail.contains("in-process executor"));
    }

    #[test]
    fn no_agents_on_a_server_that_runs_no_tasks_in_process_is_a_fault() {
        let executor = row(
            &component_rows(&no_agents_snapshot(false), None),
            "executor",
        );
        assert_eq!(executor.tone, Tone::Bad);
        assert_eq!(executor.state, "no agents");
        assert!(executor.detail.contains("Tasks wait for an agent"));
        assert!(!executor.detail.contains("in-process"));
    }

    #[test]
    fn no_agents_on_a_server_that_does_not_report_where_tasks_run_claims_neither() {
        let executor = row(&component_rows(&snapshot(json!([])), None), "executor");
        assert_eq!(executor.tone, Tone::Neutral);
        assert_eq!(executor.state, "not reported");
        assert!(!executor.detail.contains("in-process"));
        assert!(!executor.detail.contains("wait"));
    }

    #[test]
    fn agents_show_their_count_and_capacity() {
        let fleet = json!([
            { "agent_id": "a", "in_flight": 1, "max_concurrency": 4 },
            { "agent_id": "b", "in_flight": 0, "max_concurrency": 4 }
        ]);
        let executor = row(&component_rows(&snapshot(fleet), None), "executor");
        assert_eq!(executor.tone, Tone::Ok);
        assert_eq!(executor.state, "2 agents");
        assert_eq!(executor.detail, "1 in flight · 8 capacity");
    }

    #[test]
    fn the_server_row_shows_the_version_the_server_gave() {
        let m = snapshot(json!([]));
        assert_eq!(
            row(&component_rows(&m, Some("1.2.3")), "server").detail,
            "version 1.2.3"
        );
        assert_eq!(
            row(&component_rows(&m, None), "server").detail,
            "version not reported"
        );
    }

    #[test]
    fn not_ready_shows_the_reason_of_the_server() {
        let mut m = snapshot(json!([]));
        m["server"]["ready"] = json!(false);
        m["server"]["reason"] = json!("database unreachable");
        let readiness = row(&component_rows(&m, None), "readiness");
        assert_eq!(readiness.tone, Tone::Bad);
        assert_eq!(readiness.state, "not ready");
        assert_eq!(readiness.detail, "database unreachable");
        // The process still answers: the server row stays alive.
        assert_eq!(row(&component_rows(&m, None), "server").tone, Tone::Ok);
    }

    #[test]
    fn failed_builds_degrade_the_reconciler() {
        let mut m = snapshot(json!([]));
        m["reconciler"]["status"] = json!("errors");
        m["reconciler"]["failed"] = json!(3);
        let reconciler = row(&component_rows(&m, None), "reconciler");
        assert_eq!(reconciler.tone, Tone::Bad);
        assert!(reconciler.detail.contains("3 failed builds"));
    }

    #[test]
    fn the_platform_is_healthy_when_no_row_is_a_fault_or_a_warning() {
        let rows = component_rows(&no_agents_snapshot(true), Some("1.2.3"));
        let health = PlatformHealth::of(Some(&rows), false);
        assert_eq!(health, PlatformHealth::Healthy);
        assert_eq!(health.label(), "Healthy");
        assert_eq!(health.tone(), Tone::Ok);
        assert_eq!(health.key(), "ok");
    }

    #[test]
    fn the_platform_lists_the_rows_that_are_a_fault_or_a_warning() {
        let mut m = no_agents_snapshot(false);
        m["compiler"]["status"] = json!("backlogged");
        let rows = component_rows(&m, None);
        let health = PlatformHealth::of(Some(&rows), false);
        let PlatformHealth::Issues(issues) = &health else {
            panic!("not issues: {health:?}");
        };
        let keys: Vec<_> = issues.iter().map(|r| r.key).collect();
        assert_eq!(keys, ["compiler", "executor"]);
        assert_eq!(health.label(), "2 issues");
        assert_eq!(health.tone(), Tone::Bad);
        assert_eq!(health.key(), "issues");
    }

    #[test]
    fn one_warning_is_one_issue_in_the_warning_colour() {
        let mut m = no_agents_snapshot(true);
        m["compiler"]["status"] = json!("backlogged");
        let health = PlatformHealth::of(Some(&component_rows(&m, None)), false);
        assert_eq!(health.label(), "1 issue");
        assert_eq!(health.tone(), Tone::Warn);
    }

    #[test]
    fn the_platform_is_connecting_before_the_first_snapshot() {
        let health = PlatformHealth::of(None, false);
        assert_eq!(health, PlatformHealth::Connecting);
        assert_eq!(health.tone(), Tone::Neutral);
    }

    #[test]
    fn a_server_that_stopped_answering_is_a_fault_whatever_its_last_rows() {
        let rows = component_rows(&no_agents_snapshot(true), None);
        for rows in [Some(rows.as_slice()), None] {
            let health = PlatformHealth::of(rows, true);
            assert_eq!(health, PlatformHealth::NoAnswer);
            assert_eq!(health.label(), "Not answering");
            assert_eq!(health.tone(), Tone::Bad);
            assert_eq!(health.key(), "fault");
        }
    }

    #[test]
    fn a_backlog_warns_on_the_compiler() {
        let mut m = snapshot(json!([]));
        m["compiler"]["status"] = json!("backlogged");
        m["compiler"]["pending"] = json!(4);
        let compiler = row(&component_rows(&m, None), "compiler");
        assert_eq!(compiler.tone, Tone::Warn);
        assert!(compiler.detail.starts_with("4 pending"));
    }
}
