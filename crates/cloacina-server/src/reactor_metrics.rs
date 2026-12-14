/*
 *  Copyright 2025-2026 Colliery Software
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

//! The metrics of the reactors that run on agents (CLOACINA-T-1367,
//! CLOACINA-A-0024).
//!
//! The worker process of a reactor has no metrics endpoint. Its agent sends
//! what the worker recorded on the delivery socket. [`record`] records it into
//! the recorder of this server, so `/metrics` shows it. A frame is tenant
//! input. Thus the server takes only the metrics in the list of the graph
//! code, each with the labels that the code gives it. A frame also has a
//! maximum size.
//!
//! Each series gets the label `tenant`: the tenant of the socket of the
//! agent. The graph code gives its metrics no tenant, and two tenants can
//! have a reactor with the same name.

use cloacina::computation_graph::metrics_relay::{
    MAX_OBSERVATIONS, MAX_SERIES, MetricKind, MetricsDelta, RELAYED_METRICS, Series,
};
use metrics::Label;

/// The counter of what the server did not take, by `reason`:
///
/// - `not_owner`: a frame of an agent that is not the owner of the reactor at
///   that epoch.
/// - `owner_not_read`: a frame that came when the server could not read the
///   owner.
/// - `invalid`: a frame that does not parse.
/// - `too_large`: a frame with too many series or observations.
/// - `unknown_series`: one series whose name is not in the list, or whose kind
///   or labels are not those of the name.
pub(crate) const REFUSED_COUNTER: &str = "cloacina_reactor_metrics_refused_total";

/// The maximum number of bytes in the value of one label.
const MAX_LABEL_BYTES: usize = 256;

pub(crate) fn refused(reason: &'static str) {
    metrics::counter!(REFUSED_COUNTER, "reason" => reason).increment(1);
}

/// Records the metrics of one frame (the JSON of a [`MetricsDelta`]) of an
/// agent of `tenant`.
pub(crate) fn record(tenant: &str, metrics: &str) {
    let Ok(delta) = serde_json::from_str::<MetricsDelta>(metrics) else {
        refused("invalid");
        return;
    };
    if delta.series() > MAX_SERIES || delta.observations() > MAX_OBSERVATIONS {
        refused("too_large");
        return;
    }
    for (series, by) in &delta.counters {
        match accepted(series, MetricKind::Counter, tenant) {
            Some(key) => {
                metrics::with_recorder(|r| r.register_counter(&key, &METADATA)).increment(*by)
            }
            None => refused("unknown_series"),
        }
    }
    for (series, value) in &delta.gauges {
        match accepted(series, MetricKind::Gauge, tenant) {
            Some(key) => metrics::with_recorder(|r| r.register_gauge(&key, &METADATA)).set(*value),
            None => refused("unknown_series"),
        }
    }
    for (series, values) in &delta.histograms {
        match accepted(series, MetricKind::Histogram, tenant) {
            Some(key) => {
                let histogram = metrics::with_recorder(|r| r.register_histogram(&key, &METADATA));
                for value in values {
                    histogram.record(*value);
                }
            }
            None => refused("unknown_series"),
        }
    }
}

/// The source of the relayed metrics, in the form that the recorder asks for.
/// The names come from the list. Thus the code records them through the
/// recorder, and not with the macros, which take a name from the code.
static METADATA: metrics::Metadata<'static> =
    metrics::Metadata::new(module_path!(), metrics::Level::INFO, Some(module_path!()));

/// The name and the labels of a series to record: its own labels and the
/// tenant. `None`: the graph code does not record this series.
fn accepted(series: &Series, kind: MetricKind, tenant: &str) -> Option<metrics::Key> {
    let (name, _, keys) = RELAYED_METRICS
        .iter()
        .find(|(name, listed, _)| *name == series.name && *listed == kind)?;
    // Each label of the list one time, and no other.
    let complete = series.labels.len() == keys.len()
        && keys.iter().all(|key| {
            series
                .labels
                .iter()
                .any(|(k, value)| k == key && value.len() <= MAX_LABEL_BYTES)
        });
    if !complete {
        return None;
    }
    let mut labels: Vec<Label> = series
        .labels
        .iter()
        .map(|(key, value)| Label::new(key.clone(), value.clone()))
        .collect();
    labels.push(Label::new("tenant", tenant.to_string()));
    Some(metrics::Key::from_parts(*name, labels))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fires(reactor: &str) -> Series {
        Series::new(
            "cloacina_reactor_fires_total",
            &[
                ("graph", reactor),
                ("reactor", reactor),
                ("strategy", "when_any"),
            ],
        )
    }

    /// What `/metrics` shows after `record` of each frame, in order.
    fn rendered(frames: &[(&str, MetricsDelta)]) -> String {
        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            for (tenant, delta) in frames {
                record(tenant, &serde_json::to_string(delta).unwrap());
            }
        });
        handle.render()
    }

    /// The value of the line of `name` that has each of `labels`.
    fn value(text: &str, name: &str, labels: &[&str]) -> Option<f64> {
        text.lines()
            .find(|line| {
                line.split(['{', ' ']).next() == Some(name)
                    && labels.iter().all(|label| line.contains(label))
            })
            .and_then(|line| line.rsplit(' ').next()?.parse().ok())
    }

    #[test]
    fn a_frame_is_recorded_as_the_servers_own_metrics() {
        let depth = Series::new(
            "cloacina_accumulator_buffer_depth",
            &[("graph", "rx"), ("accumulator", "alpha")],
        );
        let duration = Series::new(
            "cloacina_reactor_fire_duration_seconds",
            &[("graph", "rx"), ("reactor", "rx")],
        );
        let first = MetricsDelta {
            counters: vec![(fires("rx"), 2)],
            gauges: vec![(depth.clone(), 4.0)],
            histograms: vec![(duration.clone(), vec![0.5, 1.5])],
        };
        // A later frame, as of the worker that follows or of the next owner.
        let second = MetricsDelta {
            counters: vec![(fires("rx"), 3)],
            gauges: vec![(depth, 1.0)],
            histograms: vec![(duration, vec![2.0])],
        };
        let text = rendered(&[("tenant-a", first), ("tenant-a", second)]);
        assert_eq!(
            value(
                &text,
                "cloacina_reactor_fires_total",
                &[
                    r#"graph="rx""#,
                    r#"reactor="rx""#,
                    r#"strategy="when_any""#,
                    r#"tenant="tenant-a""#
                ]
            ),
            Some(5.0),
            "the counter is the sum of the increases: {text}"
        );
        assert_eq!(
            value(
                &text,
                "cloacina_accumulator_buffer_depth",
                &[r#"accumulator="alpha""#, r#"tenant="tenant-a""#]
            ),
            Some(1.0),
            "the gauge is the last value: {text}"
        );
        assert_eq!(
            value(
                &text,
                "cloacina_reactor_fire_duration_seconds_count",
                &[r#"reactor="rx""#, r#"tenant="tenant-a""#]
            ),
            Some(3.0),
            "{text}"
        );
        assert_eq!(
            value(
                &text,
                "cloacina_reactor_fire_duration_seconds_sum",
                &[r#"reactor="rx""#, r#"tenant="tenant-a""#]
            ),
            Some(4.0),
            "{text}"
        );
        assert!(!text.contains(REFUSED_COUNTER), "{text}");
    }

    #[test]
    fn a_reactor_of_the_same_name_in_two_tenants_is_two_series() {
        let frame = |by: u64| MetricsDelta {
            counters: vec![(fires("rx"), by)],
            ..Default::default()
        };
        let text = rendered(&[("tenant-a", frame(2)), ("tenant-b", frame(7))]);
        let of = |tenant: &str| {
            value(
                &text,
                "cloacina_reactor_fires_total",
                &[r#"reactor="rx""#, &format!(r#"tenant="{tenant}""#)],
            )
        };
        assert_eq!((of("tenant-a"), of("tenant-b")), (Some(2.0), Some(7.0)));
    }

    #[test]
    fn a_series_the_graph_code_does_not_record_is_refused_and_counted() {
        let refused_series = vec![
            // Not in the list: a metric of the server itself.
            (Series::new("cloacina_tasks_total", &[("status", "ok")]), 1),
            (Series::new("other_metric", &[]), 1),
            // In the list, with a label less, a label more, another label,
            // and a tenant of its own.
            (
                Series::new("cloacina_reactor_firings_total", &[("graph", "rx")]),
                1,
            ),
            (
                Series::new(
                    "cloacina_reactor_firings_total",
                    &[("graph", "rx"), ("reactor", "rx"), ("more", "x")],
                ),
                1,
            ),
            (
                Series::new(
                    "cloacina_reactor_firings_total",
                    &[("graph", "rx"), ("other", "rx")],
                ),
                1,
            ),
            (
                Series::new(
                    "cloacina_reactor_checkpoints_over_max_total",
                    &[("tenant", "tenant-b")],
                ),
                1,
            ),
            // A label value over the most.
            (
                Series::new(
                    "cloacina_reactor_checkpoints_over_max_total",
                    &[("reactor", &"x".repeat(MAX_LABEL_BYTES + 1))],
                ),
                1,
            ),
            // A gauge of the list sent as a counter.
            (
                Series::new(
                    "cloacina_accumulator_buffer_depth",
                    &[("graph", "rx"), ("accumulator", "alpha")],
                ),
                1,
            ),
        ];
        let count = refused_series.len();
        let mut counters = refused_series;
        counters.push((fires("rx"), 1));
        let text = rendered(&[(
            "tenant-a",
            MetricsDelta {
                counters,
                ..Default::default()
            },
        )]);
        assert_eq!(
            value(&text, REFUSED_COUNTER, &[r#"reason="unknown_series""#]),
            Some(count as f64),
            "{text}"
        );
        for absent in [
            "cloacina_tasks_total",
            "other_metric",
            "cloacina_reactor_firings_total",
            "cloacina_reactor_checkpoints_over_max_total",
            "cloacina_accumulator_buffer_depth",
        ] {
            assert!(value(&text, absent, &[]).is_none(), "{absent}: {text}");
        }
        // The rest of the frame is taken.
        assert_eq!(value(&text, "cloacina_reactor_fires_total", &[]), Some(1.0));
    }

    #[test]
    fn a_frame_that_is_too_large_or_does_not_parse_is_refused_whole() {
        let many = MetricsDelta {
            counters: (0..=MAX_SERIES)
                .map(|i| (fires(&format!("rx{i}")), 1))
                .collect(),
            ..Default::default()
        };
        let observations = MetricsDelta {
            counters: vec![(fires("rx"), 1)],
            histograms: vec![(
                Series::new(
                    "cloacina_reactor_fire_duration_seconds",
                    &[("graph", "rx"), ("reactor", "rx")],
                ),
                vec![0.1; MAX_OBSERVATIONS + 1],
            )],
            ..Default::default()
        };
        let text = rendered(&[("tenant-a", many), ("tenant-a", observations)]);
        assert_eq!(
            value(&text, REFUSED_COUNTER, &[r#"reason="too_large""#]),
            Some(2.0),
            "{text}"
        );
        assert!(
            value(&text, "cloacina_reactor_fires_total", &[]).is_none(),
            "{text}"
        );

        let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || record("tenant-a", "not json"));
        assert_eq!(
            value(&handle.render(), REFUSED_COUNTER, &[r#"reason="invalid""#]),
            Some(1.0)
        );
    }

    /// The server can record each metric of the list with its labels.
    #[test]
    fn each_metric_of_the_list_is_taken() {
        let series = |name: &str, keys: &[&str]| {
            Series::new(
                name,
                &keys.iter().map(|key| (*key, "x")).collect::<Vec<_>>(),
            )
        };
        let mut delta = MetricsDelta::default();
        for (name, kind, keys) in RELAYED_METRICS {
            match kind {
                MetricKind::Counter => delta.counters.push((series(name, keys), 1)),
                MetricKind::Gauge => delta.gauges.push((series(name, keys), 1.0)),
                MetricKind::Histogram => delta.histograms.push((series(name, keys), vec![1.0])),
            }
        }
        let text = rendered(&[("tenant-a", delta)]);
        assert!(!text.contains(REFUSED_COUNTER), "{text}");
        for (name, kind, _) in RELAYED_METRICS {
            let shown = match kind {
                MetricKind::Histogram => format!("{name}_count"),
                _ => name.to_string(),
            };
            assert_eq!(
                value(&text, &shown, &[r#"tenant="tenant-a""#]),
                Some(1.0),
                "{name}: {text}"
            );
        }
    }
}
