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

//! Graph operational view (CLOACI-T-0767), parity port of `GraphDetail.tsx`:
//! header + augmented topology (accumulators → reactor → compute nodes, the
//! WS-4 view) on the pack's SVG graph, per-accumulator freshness, reactor
//! force-fire and accumulator inject. UAT round 1 (CLOACI-T-0938) split the
//! page into a Live view (topology + accumulators) and an Operational-history
//! view (fire activity sparkline + recent fires table).
//!
//! Package docs (CLOACINA-T-1534): the Docs tab renders the graph doc, and a
//! click on a reactor or accumulator node opens a side panel with its doc.
//! The selected tab is in `?tab=` (CLOACINA-T-1538).

use aurora_leptos::components::{
    Button, Dot, Empty, Loading, PageHeader, Panel, Pill, RelativeTime, Sparkline, TabPanel, Table,
    Tabs,
};
use aurora_leptos::data::use_now;
use aurora_leptos::frame::Drawer;
use aurora_leptos::graph::{Graph, GraphEdge, GraphNode};
use aurora_leptos::tokens::token;
use leptos::prelude::*;
use leptos_router::hooks::{use_location, use_params_map};

use cloacina_api_types::{FireReactorRequest, GraphNodeDoc, GraphNodeKind};

use crate::auth::{client_for, use_auth};
use crate::components::GraphInjectModal;
use crate::data::poll_resource;
use crate::markdown::Markdown;
use crate::nav::{UrlTabs, url_tabs, use_url_tab};
use crate::routes::graphs::health_state;
use crate::util::{ago, health_color, node_kind_color};

/// The tabs of the page. Live is the tab of the plain URL.
const TABS: UrlTabs = &[
    ("live", "Live"),
    ("history", "Operational history"),
    ("docs", "Docs"),
];

/// Last-event age label (UAT round 4): activity info only — the dot's color
/// comes from the accumulator's availability STATE (live/socket_only/…),
/// because liveness is "is this up", not "has it emitted recently".
fn last_event_label(last_event_at: Option<&str>) -> String {
    match last_event_at {
        Some(ts) => {
            let s = ago(Some(ts));
            if s.is_empty() {
                "—".into()
            } else {
                format!("last {s}")
            }
        }
        None => "no events yet".into(),
    }
}

/// The reactor or accumulator that a topology node id names: the page draws
/// them as `reactor:{name}` and `acc:{name}`. A compute node gives `None`.
fn doc_node(id: &str) -> Option<(GraphNodeKind, String)> {
    if let Some(name) = id.strip_prefix("reactor:") {
        Some((GraphNodeKind::Reactor, name.to_string()))
    } else {
        id.strip_prefix("acc:")
            .map(|name| (GraphNodeKind::Accumulator, name.to_string()))
    }
}

/// A doc text, or `None` when it is missing or blank.
fn present(text: Option<String>) -> Option<String> {
    text.filter(|t| !t.trim().is_empty())
}

/// One part of a node doc: a label over the rendered markdown. The same
/// markup as the task doc panel of the workflow page.
#[component]
fn DocPart(label: &'static str, source: String) -> impl IntoView {
    view! {
        <section class="app-col" data-testid=format!("node-doc-{}", label.to_lowercase())>
            <span class="app-doc-label">{label}</span>
            <Markdown source=source />
        </section>
    }
}

/// The side panel of a reactor or accumulator: its `what` and `why`.
#[component]
fn NodeDocPanel(
    open: RwSignal<bool>,
    node: RwSignal<Option<(GraphNodeKind, String)>>,
    doc: Memo<Option<GraphNodeDoc>>,
) -> impl IntoView {
    let title = Signal::derive(move || node.get().map(|(_, name)| name).unwrap_or_default());
    let parts = Memo::new(move |_| {
        let d = doc.get();
        (
            present(d.as_ref().and_then(|d| d.doc_what.clone())),
            present(d.and_then(|d| d.doc_why)),
        )
    });
    let body = move || {
        let (what, why) = parts.get();
        if what.is_none() && why.is_none() {
            return view! { <Empty message="No docs" /> }.into_any();
        }
        view! {
            <div class="app-col app-col--loose" data-testid="node-doc">
                {what.map(|s| view! { <DocPart label="What" source=s /> })}
                {why.map(|s| view! { <DocPart label="Why" source=s /> })}
            </div>
        }
        .into_any()
    };
    view! {
        <Drawer open=open title=title>
            {body}
        </Drawer>
    }
}

#[component]
pub fn GraphDetail() -> impl IntoView {
    let auth = use_auth();
    let now = use_now();
    let params = use_params_map();
    let name = Signal::derive(move || params.read().get("name").unwrap_or_default());

    let graph = poll_resource(move |c| {
        let name = name.get();
        async move { c.get_graph(&name).await }
    });
    let accs = poll_resource(|c| async move { c.list_accumulators().await });

    let data = Signal::derive(move || graph.get().and_then(|r| r.ok()));
    let loading = Signal::derive(move || graph.get().is_none());
    let acc_rows = Signal::derive(move || {
        let mine = data.get().map(|d| d.accumulators).unwrap_or_default();
        accs.get()
            .and_then(|r| r.ok())
            .map(|r| r.items)
            .unwrap_or_default()
            .into_iter()
            .filter(|a| mine.contains(&a.name))
            .collect::<Vec<_>>()
    });

    // Views (UAT round 1, T-0938). The tab is in `?tab=` (CLOACINA-T-1538).
    let view_mode = use_url_tab(TABS);
    let path = use_location().pathname;
    let reactor_name = Signal::derive(move || data.get().and_then(|d| d.reactor));
    let fires = poll_resource(move |c| {
        let reactor = reactor_name.get();
        async move {
            match reactor {
                Some(r) => c.list_reactor_fires(&r).await.map(Some),
                None => Ok(None),
            }
        }
    });
    let fire_rows = Signal::derive(move || {
        fires
            .get()
            .and_then(|r| r.ok())
            .flatten()
            .map(|r| r.items)
            .unwrap_or_default()
    });
    let timeseries = poll_resource(move |c| {
        let reactor = reactor_name.get();
        async move {
            match reactor {
                Some(r) => c.reactor_fire_timeseries(&r).await.map(Some),
                None => Ok(None),
            }
        }
    });
    let buckets = Signal::derive(move || {
        timeseries
            .get()
            .and_then(|r| r.ok())
            .flatten()
            .map(|t| t.buckets)
            .unwrap_or_default()
    });

    // Package docs (CLOACINA-T-1534). Memos, so a poll that brings the same
    // doc does not draw it again.
    let graph_doc = Memo::new(move |_| present(data.get().and_then(|d| d.graph_doc)));
    let doc_open = RwSignal::new(false);
    let doc_target = RwSignal::new(Option::<(GraphNodeKind, String)>::None);
    let node_doc = Memo::new(move |_| {
        let (kind, name) = doc_target.get()?;
        data.with(|d| {
            d.as_ref()?
                .node_docs
                .iter()
                .find(|n| n.kind == kind && n.name == name)
                .cloned()
        })
    });
    let open_node_doc = Callback::new(move |id: String| {
        if let Some(node) = doc_node(&id) {
            doc_target.set(Some(node));
            doc_open.set(true);
        }
    });

    let inject_open = RwSignal::new(false);
    let inject_target = RwSignal::new(Option::<String>::None);
    let firing = RwSignal::new(false);

    let force_fire = move || {
        let Some(reactor) = data.get_untracked().and_then(|d| d.reactor) else {
            return;
        };
        let Some(conn) = auth.connection() else {
            return;
        };
        firing.set(true);
        leptos::task::spawn_local(async move {
            if let Ok(client) = client_for(&conn) {
                let _ = client
                    .fire_reactor(&reactor, &FireReactorRequest::default())
                    .await;
            }
            firing.set(false);
        });
    };

    let header = move || {
        let meta = move || {
            data.get().map(|d| {
                let hs = health_state(&d.health);
                let hcolor = health_color(&hs);
                view! {
                    <Pill color=hcolor>{hs}</Pill>
                    <Show when=move || d.paused>
                        <Pill color=token::GOLD>"paused"</Pill>
                    </Show>
                    <span class="app-meta app-meta--sm">
                        {format!(
                            "reactor {} · {} · {} · {} fires",
                            d.reactor.clone().unwrap_or_else(|| "—".into()),
                            d.reaction_mode.clone().unwrap_or_else(|| "—".into()),
                            d.input_strategy.clone().unwrap_or_else(|| "—".into()),
                            d.fires
                        )}
                    </span>
                }
            })
        };
        view! {
            <PageHeader
                title=name.get()
                back_href="/graphs"
                back_label="Graphs"
                meta=Box::new(move || view! { {meta} }.into_any())
                actions=Box::new(move || view! {
                    <Show when=move || auth.can_write() && data.get().and_then(|d| d.reactor).is_some()>
                        <Button variant="default" loading=firing on_click=Callback::new(move |_| force_fire())>
                            "⚡ Force-fire"
                        </Button>
                    </Show>
                }.into_any())
            />
        }
    };

    let history = move || {
        view! {
            <div class="app-col app-col--loose">
                <Panel title="Fire activity" caption="fires per minute · last 60 minutes">
                    {move || {
                        let b = buckets.get();
                        if b.is_empty() {
                            return view! { <Empty message="No fire activity recorded." /> }.into_any();
                        }
                        let values: Vec<f64> = b.iter().map(|&c| c as f64).collect();
                        view! {
                            <div class="app-fires">
                                <Sparkline
                                    values=values
                                    bars=true
                                    fluid=true
                                    height=56.0
                                    color=token::ICE
                                    label="Fires per minute, last 60 minutes"
                                />
                            </div>
                        }
                        .into_any()
                    }}
                </Panel>

                <Panel title="Recent fires" caption="outcome · duration · inputs">
                    <Show
                        when=move || !fire_rows.get().is_empty()
                        fallback=|| view! { <Empty message="No fires yet for this graph." /> }
                    >
                        <Table label="Recent fires">
                            <thead>
                                <tr>
                                    <th>"Fired"</th>
                                    <th>"Outcome"</th>
                                    <th>"Duration"</th>
                                    <th>"Inputs"</th>
                                    <th>"Detail"</th>
                                </tr>
                            </thead>
                            <tbody>
                                <For
                                    each=move || fire_rows.get()
                                    key=|f| f.fired_at.clone()
                                    children=move |f| {
                                        let ok = f.ok;
                                        let inputs = f
                                            .inputs
                                            .keys()
                                            .cloned()
                                            .collect::<Vec<_>>()
                                            .join(", ");
                                        let detail = f
                                            .error
                                            .clone()
                                            .unwrap_or_else(|| format!("{} output(s)", f.outputs.len()));
                                        view! {
                                            <tr>
                                                <td class="app-meta app-meta--sm">
                                                    <RelativeTime iso=f.fired_at.clone() />
                                                </td>
                                                <td>
                                                    {if ok {
                                                        view! { <Pill color=token::OK>"ok"</Pill> }.into_any()
                                                    } else {
                                                        view! { <Pill color=token::BAD>"failed"</Pill> }.into_any()
                                                    }}
                                                </td>
                                                <td class="app-meta app-meta--md cl-tnum">
                                                    {format!("{}ms", f.duration_ms)}
                                                </td>
                                                <td class="app-meta app-meta--sm app-muted">
                                                    {if inputs.is_empty() { "—".to_string() } else { inputs }}
                                                </td>
                                                <td>
                                                    <span
                                                        class="app-meta app-meta--sm app-ellipsis app-clip"
                                                        class:app-bad=!ok
                                                        title=detail.clone()
                                                    >
                                                        {detail.clone()}
                                                    </span>
                                                </td>
                                            </tr>
                                        }
                                    }
                                />
                            </tbody>
                        </Table>
                    </Show>
                </Panel>
            </div>
        }
    };

    let topology = move || {
        let Some(d) = data.get() else {
            return view! { <Empty message="Graph not found." /> }.into_any();
        };
        let Some(topo) = d.topology.clone().filter(|t| !t.nodes.is_empty()) else {
            return view! { <Empty message="No topology emitted for this graph." /> }.into_any();
        };
        let mut nodes: Vec<GraphNode> = topo
            .nodes
            .iter()
            .map(|n| GraphNode::new(n.id.clone(), n.id.clone()).color(node_kind_color("compute")))
            .collect();
        let mut edges: Vec<GraphEdge> = topo
            .edges
            .iter()
            .map(|e| GraphEdge {
                from: e.from.clone(),
                to: e.to.clone(),
                active: false,
            })
            .collect();
        let has_incoming: std::collections::HashSet<&String> =
            topo.edges.iter().map(|e| &e.to).collect();
        let roots: Vec<String> = topo
            .nodes
            .iter()
            .filter(|n| !has_incoming.contains(&n.id))
            .map(|n| n.id.clone())
            .collect();
        let acc_ids: Vec<String> = d.accumulators.iter().map(|a| format!("acc:{a}")).collect();
        for a in &d.accumulators {
            nodes.push(
                GraphNode::new(format!("acc:{a}"), a.clone())
                    .color(node_kind_color("accumulator"))
                    .sublabel("accumulator"),
            );
        }
        if let Some(reactor) = d.reactor.clone() {
            let rid = format!("reactor:{reactor}");
            nodes.push(
                GraphNode::new(rid.clone(), reactor)
                    .color(node_kind_color("reactor"))
                    .sublabel("reactor"),
            );
            for a in &acc_ids {
                edges.push(GraphEdge {
                    from: a.clone(),
                    to: rid.clone(),
                    active: false,
                });
            }
            for r in &roots {
                edges.push(GraphEdge {
                    from: rid.clone(),
                    to: r.clone(),
                    active: false,
                });
            }
        } else {
            for a in &acc_ids {
                for r in &roots {
                    edges.push(GraphEdge {
                        from: a.clone(),
                        to: r.clone(),
                        active: false,
                    });
                }
            }
        }
        view! {
            <div data-testid="graph-dag">
                <Graph nodes=nodes edges=edges direction="LR" on_select=open_node_doc />
            </div>
        }
        .into_any()
    };

    let live = move || {
        view! {
            <div class="app-col app-col--loose">
                // Topology: sources → reactor → compute nodes (WS-4).
                <Panel title="Topology" caption="click a reactor or accumulator to read its doc">{topology}</Panel>

                // Accumulator freshness + inject
                <Panel title="Accumulators" caption="state · events · last event">
                    <Show
                        when=move || !acc_rows.get().is_empty()
                        fallback=|| view! { <Empty message="No accumulators feed this graph." /> }
                    >
                        <Table label="Accumulators">
                            <thead>
                                <tr>
                                    <th>"Accumulator"</th>
                                    <th>"State"</th>
                                    <th>"Events"</th>
                                    <th>"Last event"</th>
                                    <th class="app-w-action"><span class="cl-sr-only">"Inject"</span></th>
                                </tr>
                            </thead>
                            <tbody>
                                <For
                                    each=move || acc_rows.get()
                                    // Volatile fields in the key so the row
                                    // re-renders when state/activity move.
                                    key=|a| (a.name.clone(), a.state.clone(), a.last_event_at.clone())
                                    children=move |a| {
                                        let state = a
                                            .state
                                            .clone()
                                            .unwrap_or_else(|| health_state(&a.status));
                                        // Dot = availability (state); the event age
                                        // is info text ticking on the 1s clock.
                                        let dot = health_color(&state);
                                        let last_ev = StoredValue::new(a.last_event_at.clone());
                                        let last_label = move || {
                                            now.track();
                                            last_ev.with_value(|ts| last_event_label(ts.as_deref()))
                                        };
                                        let events = a
                                            .events_total
                                            .map(|n| n.to_string())
                                            .unwrap_or_else(|| "—".into());
                                        let inj = a.name.clone();
                                        view! {
                                            <tr>
                                                <td>
                                                    <span class="app-row app-row--tight">
                                                        <Dot color=dot size=9 />
                                                        <span class="app-mono app-small app-fg">{a.name.clone()}</span>
                                                    </span>
                                                </td>
                                                <td><Pill color=dot>{state.clone()}</Pill></td>
                                                <td class="app-meta app-meta--md">{format!("{events} events")}</td>
                                                <td class="app-meta app-meta--sm">{last_label}</td>
                                                <td>
                                                    <Show when=move || auth.can_write()>
                                                        {
                                                            let name = inj.clone();
                                                            view! {
                                                                <Button
                                                                    variant="subtle"
                                                                    size="xs"
                                                                    on_click=Callback::new(move |_| {
                                                                        inject_target.set(Some(name.clone()));
                                                                        inject_open.set(true);
                                                                    })
                                                                >
                                                                    "＋ inject"
                                                                </Button>
                                                            }
                                                        }
                                                    </Show>
                                                </td>
                                            </tr>
                                        }
                                    }
                                />
                            </tbody>
                        </Table>
                    </Show>
                </Panel>
            </div>
        }
    };

    view! {
        <div class="app-page">
            {header}

            // Dual views (UAT round 1, T-0938): live vs operational history.
            <Show
                when=move || !loading.get()
                fallback=|| view! { <Loading label="Loading graph…" /> }
            >
                // Each tab is a link (CLOACINA-T-1538).
                {move || view! {
                    <Tabs tabs=url_tabs(&path.get(), TABS) value=view_mode label="Graph views">
                        <TabPanel value="live">{live}</TabPanel>
                        <TabPanel value="history">{history}</TabPanel>
                        <TabPanel value="docs">
                            <div class="app-panel" data-testid="graph-docs">
                                <Show
                                    when=move || graph_doc.with(Option::is_some)
                                    fallback=|| view! { <Empty message="No docs" /> }
                                >
                                    <Markdown source=Signal::derive(move || graph_doc.get().unwrap_or_default()) />
                                </Show>
                            </div>
                        </TabPanel>
                    </Tabs>
                }}
            </Show>

            <GraphInjectModal open=inject_open accumulator=inject_target />
            <NodeDocPanel open=doc_open node=doc_target doc=node_doc />
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reactor_or_accumulator_node_names_its_doc() {
        assert_eq!(
            doc_node("reactor:docs_reactor"),
            Some((GraphNodeKind::Reactor, "docs_reactor".to_string()))
        );
        assert_eq!(
            doc_node("acc:history"),
            Some((GraphNodeKind::Accumulator, "history".to_string()))
        );
        assert_eq!(doc_node("compute"), None);
    }

    #[test]
    fn a_blank_doc_is_no_doc() {
        assert_eq!(present(Some("  \n".into())), None);
        assert_eq!(present(None), None);
        assert_eq!(present(Some("x".into())), Some("x".to_string()));
    }
}
