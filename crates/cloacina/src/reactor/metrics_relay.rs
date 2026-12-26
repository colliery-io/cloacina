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

//! The metrics of a reactor that runs in a worker on an agent
//! (CLOACINA-T-1367, CLOACINA-A-0024).
//!
//! The worker has no metrics endpoint. Its recorder is a [`RelayRecorder`],
//! which keeps what the code of the reactor records. The worker takes it with
//! [`RelayRecorder::drain`] as a [`MetricsDelta`]. The delta covers the time
//! since the drain before. It holds the increase of each counter, the last
//! value of each gauge that the code set, and the observations of each
//! histogram. The agent sends
//! the delta to the server, and the server records it into its own recorder.
//!
//! The recorder keeps a limited amount between two drains: at most
//! [`MAX_SERIES`] series and [`MAX_OBSERVATIONS`] histogram observations. It
//! leaves out what does not fit, and counts it in `LEFT_OUT`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use metrics::{
    Counter, CounterFn, Gauge, GaugeFn, Histogram, HistogramFn, Key, KeyName, Metadata, Recorder,
    SharedString, Unit,
};
use serde::{Deserialize, Serialize};

/// The most series in one delta, the two of `LEFT_OUT` with them.
pub const MAX_SERIES: usize = 2048;

/// The most histogram observations in one delta, over all its series.
pub const MAX_OBSERVATIONS: usize = 4096;

/// The counter of what a delta left out, by `reactor` and `kind`. The kind is
/// `series` (a record to a series over [`MAX_SERIES`]) or `observation` (a
/// histogram observation over [`MAX_OBSERVATIONS`]).
pub(crate) const LEFT_OUT: &str = "cloacina_reactor_metrics_left_out_total";

/// What kind of metric a name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// A counter.
    Counter,
    /// A gauge.
    Gauge,
    /// A histogram.
    Histogram,
}

/// Every metric the code of a reactor's worker records: its name, its kind
/// and its labels. The server takes no other from an agent.
pub const RELAYED_METRICS: &[(&str, MetricKind, &[&str])] = &[
    (
        "cloacina_accumulator_buffer_depth",
        MetricKind::Gauge,
        &["graph", "accumulator"],
    ),
    (
        "cloacina_accumulator_checkpoint_writes_total",
        MetricKind::Counter,
        &["graph", "accumulator"],
    ),
    (
        "cloacina_accumulator_emit_duration_seconds",
        MetricKind::Histogram,
        &["graph", "accumulator"],
    ),
    (
        "cloacina_accumulator_events_dropped_total",
        MetricKind::Counter,
        &["accumulator", "kind"],
    ),
    (
        "cloacina_accumulator_events_total",
        MetricKind::Counter,
        &["graph", "accumulator", "kind"],
    ),
    (
        "cloacina_accumulator_persist_failures_total",
        MetricKind::Counter,
        &["graph", "accumulator", "kind"],
    ),
    (
        "cloacina_accumulator_values_over_limit_total",
        MetricKind::Counter,
        &["accumulator", "at"],
    ),
    (
        "cloacina_component_health",
        MetricKind::Gauge,
        &["graph", "component", "state"],
    ),
    (
        "cloacina_reactor_cache_age_seconds",
        MetricKind::Gauge,
        &["graph", "reactor", "source"],
    ),
    (
        "cloacina_reactor_checkpoint_size_warnings_total",
        MetricKind::Counter,
        &["reactor"],
    ),
    (
        "cloacina_reactor_checkpoints_over_max_total",
        MetricKind::Counter,
        &["reactor"],
    ),
    (
        "cloacina_reactor_fire_duration_seconds",
        MetricKind::Histogram,
        &["graph", "reactor"],
    ),
    (
        "cloacina_reactor_fires_total",
        MetricKind::Counter,
        &["graph", "reactor", "strategy"],
    ),
    (
        "cloacina_reactor_firings_total",
        MetricKind::Counter,
        &["graph", "reactor"],
    ),
    (LEFT_OUT, MetricKind::Counter, &["reactor", "kind"]),
    (
        "cloacina_reactor_persist_failures_total",
        MetricKind::Counter,
        &["graph", "reactor", "kind"],
    ),
    (
        "cloacina_supervisor_restarts_total",
        MetricKind::Counter,
        &["graph", "component", "reason"],
    ),
];

/// One series: a metric name and its labels, in the order of their keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Series {
    /// The name of the metric.
    pub name: String,
    /// The labels as `(key, value)` pairs, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<(String, String)>,
}

impl Series {
    /// Makes a series from a metric name and its labels. It sorts the labels.
    pub fn new(name: &str, labels: &[(&str, &str)]) -> Self {
        let mut labels: Vec<(String, String)> = labels
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        labels.sort();
        Series {
            name: name.to_string(),
            labels,
        }
    }

    fn of(key: &Key) -> Self {
        let mut labels: Vec<(String, String)> = key
            .labels()
            .map(|label| (label.key().to_string(), label.value().to_string()))
            .collect();
        labels.sort();
        Series {
            name: key.name().to_string(),
            labels,
        }
    }
}

/// What a worker recorded since its drain before.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricsDelta {
    /// The increase of each counter.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counters: Vec<(Series, u64)>,
    /// The last value of each gauge that the code set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gauges: Vec<(Series, f64)>,
    /// The observations of each histogram, in their order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub histograms: Vec<(Series, Vec<f64>)>,
}

impl MetricsDelta {
    /// Whether the delta has no counter, no gauge and no histogram.
    pub fn is_empty(&self) -> bool {
        self.counters.is_empty() && self.gauges.is_empty() && self.histograms.is_empty()
    }

    /// How many series the delta has.
    pub fn series(&self) -> usize {
        self.counters.len() + self.gauges.len() + self.histograms.len()
    }

    /// How many histogram observations the delta has.
    pub fn observations(&self) -> usize {
        self.histograms.iter().map(|(_, values)| values.len()).sum()
    }

    /// Adds a later delta of the same reactor to this one, within the limits
    /// of one delta. `LEFT_OUT` of `reactor` counts what does not fit.
    pub fn merge(&mut self, later: MetricsDelta, reactor: &str) {
        let mut tally = Tally::default();
        for delta in [std::mem::take(self), later] {
            for (series, by) in delta.counters {
                tally.count(series, by);
            }
            for (series, value) in delta.gauges {
                tally.set(series, value);
            }
            for (series, values) in delta.histograms {
                for value in values {
                    tally.observe(&series, value);
                }
            }
        }
        *self = tally.into_delta(reactor);
    }
}

/// What the recorder keeps between two drains.
#[derive(Default)]
struct Tally {
    counters: HashMap<Series, u64>,
    gauges: HashMap<Series, f64>,
    histograms: HashMap<Series, Vec<f64>>,
    observations: usize,
    left_out_series: u64,
    left_out_observations: u64,
}

impl Tally {
    /// Whether one more series fits. The tally keeps room for the two series
    /// of `LEFT_OUT`.
    fn has_room(&self) -> bool {
        self.counters.len() + self.gauges.len() + self.histograms.len() < MAX_SERIES - 2
    }

    fn count(&mut self, series: Series, by: u64) {
        if let Some(total) = self.counters.get_mut(&series) {
            *total = total.saturating_add(by);
        } else if series.name == LEFT_OUT || self.has_room() {
            self.counters.insert(series, by);
        } else {
            self.left_out_series += 1;
        }
    }

    fn set(&mut self, series: Series, value: f64) {
        if self.gauges.contains_key(&series) || self.has_room() {
            self.gauges.insert(series, value);
        } else {
            self.left_out_series += 1;
        }
    }

    fn observe(&mut self, series: &Series, value: f64) {
        if self.observations >= MAX_OBSERVATIONS {
            self.left_out_observations += 1;
            return;
        }
        if let Some(values) = self.histograms.get_mut(series) {
            values.push(value);
        } else if self.has_room() {
            self.histograms.insert(series.clone(), vec![value]);
        } else {
            self.left_out_series += 1;
            return;
        }
        self.observations += 1;
    }

    fn into_delta(mut self, reactor: &str) -> MetricsDelta {
        for (kind, left_out) in [
            ("series", self.left_out_series),
            ("observation", self.left_out_observations),
        ] {
            if left_out > 0 {
                self.count(
                    Series::new(LEFT_OUT, &[("reactor", reactor), ("kind", kind)]),
                    left_out,
                );
            }
        }
        MetricsDelta {
            counters: self.counters.into_iter().collect(),
            gauges: self.gauges.into_iter().collect(),
            histograms: self.histograms.into_iter().collect(),
        }
    }
}

struct Shared {
    reactor: String,
    tally: Mutex<Tally>,
}

impl Shared {
    fn tally(&self) -> MutexGuard<'_, Tally> {
        self.tally
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The recorder of a reactor's worker.
#[derive(Clone)]
pub struct RelayRecorder {
    shared: Arc<Shared>,
}

impl RelayRecorder {
    /// A recorder for the worker of `reactor`.
    pub(crate) fn new(reactor: &str) -> Self {
        RelayRecorder {
            shared: Arc::new(Shared {
                reactor: reactor.to_string(),
                tally: Mutex::new(Tally::default()),
            }),
        }
    }

    /// Makes a recorder and sets it as the recorder of this process.
    ///
    /// # Errors
    /// Returns an error text when this process has a metrics recorder already.
    pub fn install(reactor: &str) -> Result<Self, String> {
        let recorder = Self::new(reactor);
        metrics::set_global_recorder(recorder.clone())
            .map_err(|_| "this process has a metrics recorder already".to_string())?;
        Ok(recorder)
    }

    /// Takes what the code recorded since the drain before.
    pub fn drain(&self) -> MetricsDelta {
        let tally = std::mem::take(&mut *self.shared.tally());
        tally.into_delta(&self.shared.reactor)
    }

    fn handle(&self, key: &Key) -> Arc<Handle> {
        Arc::new(Handle {
            shared: self.shared.clone(),
            series: Series::of(key),
        })
    }
}

impl Recorder for RelayRecorder {
    fn describe_counter(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}

    fn describe_gauge(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}

    fn describe_histogram(&self, _: KeyName, _: Option<Unit>, _: SharedString) {}

    fn register_counter(&self, key: &Key, _: &Metadata<'_>) -> Counter {
        Counter::from_arc(self.handle(key))
    }

    fn register_gauge(&self, key: &Key, _: &Metadata<'_>) -> Gauge {
        Gauge::from_arc(self.handle(key))
    }

    fn register_histogram(&self, key: &Key, _: &Metadata<'_>) -> Histogram {
        Histogram::from_arc(self.handle(key))
    }
}

/// One series of a [`RelayRecorder`].
struct Handle {
    shared: Arc<Shared>,
    series: Series,
}

impl CounterFn for Handle {
    fn increment(&self, value: u64) {
        self.shared.tally().count(self.series.clone(), value);
    }

    /// A delta has increases only, and the code of a reactor sets no counter
    /// to a value. So the recorder keeps nothing.
    fn absolute(&self, _: u64) {}
}

/// A delta has the value that the code set on a gauge. The code of a reactor
/// sets its gauges, so the recorder keeps no increase or decrease of a gauge.
impl GaugeFn for Handle {
    fn increment(&self, _: f64) {}

    fn decrement(&self, _: f64) {}

    fn set(&self, value: f64) {
        // JSON has no number for a value that is not finite.
        if value.is_finite() {
            self.shared.tally().set(self.series.clone(), value);
        }
    }
}

impl HistogramFn for Handle {
    fn record(&self, value: f64) {
        if value.is_finite() {
            self.shared.tally().observe(&self.series, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter(delta: &MetricsDelta, name: &str) -> Vec<(Vec<(String, String)>, u64)> {
        let mut found: Vec<_> = delta
            .counters
            .iter()
            .filter(|(series, _)| series.name == name)
            .map(|(series, by)| (series.labels.clone(), *by))
            .collect();
        found.sort();
        found
    }

    fn labels(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        Series::new("", pairs).labels
    }

    #[test]
    fn a_drain_gives_the_increase_of_each_counter_since_the_drain_before() {
        let recorder = RelayRecorder::new("rx");
        metrics::with_local_recorder(&recorder, || {
            metrics::counter!("cloacina_reactor_fires_total", "reactor" => "rx", "graph" => "rx")
                .increment(1);
            metrics::counter!("cloacina_reactor_fires_total", "graph" => "rx", "reactor" => "rx")
                .increment(2);
            metrics::counter!("cloacina_reactor_fires_total", "graph" => "ry", "reactor" => "ry")
                .increment(5);
        });
        let first = recorder.drain();
        assert_eq!(
            counter(&first, "cloacina_reactor_fires_total"),
            vec![
                (labels(&[("graph", "rx"), ("reactor", "rx")]), 3),
                (labels(&[("graph", "ry"), ("reactor", "ry")]), 5),
            ]
        );
        assert!(first.gauges.is_empty() && first.histograms.is_empty());

        assert!(recorder.drain().is_empty(), "a drain leaves nothing");

        metrics::with_local_recorder(&recorder, || {
            metrics::counter!("cloacina_reactor_fires_total", "graph" => "rx", "reactor" => "rx")
                .increment(4);
        });
        assert_eq!(
            counter(&recorder.drain(), "cloacina_reactor_fires_total"),
            vec![(labels(&[("graph", "rx"), ("reactor", "rx")]), 4)]
        );
    }

    #[test]
    fn a_drain_gives_the_last_value_of_a_gauge_that_was_set() {
        let recorder = RelayRecorder::new("rx");
        metrics::with_local_recorder(&recorder, || {
            let depth = metrics::gauge!("cloacina_accumulator_buffer_depth", "accumulator" => "a");
            depth.set(3.0);
            depth.set(7.0);
            depth.set(f64::NAN);
        });
        let delta = recorder.drain();
        assert_eq!(
            delta.gauges,
            vec![(
                Series::new("cloacina_accumulator_buffer_depth", &[("accumulator", "a")]),
                7.0
            )]
        );
        assert!(recorder.drain().is_empty(), "a gauge not set is not sent");
    }

    #[test]
    fn a_drain_gives_the_observations_of_a_histogram_up_to_the_cap_and_counts_the_rest() {
        let recorder = RelayRecorder::new("rx");
        metrics::with_local_recorder(&recorder, || {
            let fire = metrics::histogram!("cloacina_reactor_fire_duration_seconds");
            for i in 0..MAX_OBSERVATIONS + 10 {
                fire.record(i as f64);
            }
        });
        let delta = recorder.drain();
        assert_eq!(delta.histograms.len(), 1);
        let values = &delta.histograms[0].1;
        assert_eq!(values.len(), MAX_OBSERVATIONS);
        assert_eq!(values[..3], [0.0, 1.0, 2.0]);
        assert_eq!(
            counter(&delta, LEFT_OUT),
            vec![(labels(&[("kind", "observation"), ("reactor", "rx")]), 10)]
        );

        // The cap is of one drain: the next one has room again.
        metrics::with_local_recorder(&recorder, || {
            metrics::histogram!("cloacina_reactor_fire_duration_seconds").record(0.5);
        });
        let delta = recorder.drain();
        assert_eq!(delta.histograms[0].1, vec![0.5]);
        assert!(counter(&delta, LEFT_OUT).is_empty());
    }

    #[test]
    fn what_a_recorder_keeps_is_bounded() {
        let recorder = RelayRecorder::new("rx");
        metrics::with_local_recorder(&recorder, || {
            for i in 0..MAX_SERIES {
                metrics::counter!("cloacina_accumulator_events_total", "accumulator" => i.to_string())
                    .increment(1);
                metrics::gauge!("cloacina_accumulator_buffer_depth", "accumulator" => i.to_string())
                    .set(1.0);
                metrics::histogram!(
                    "cloacina_accumulator_emit_duration_seconds",
                    "accumulator" => i.to_string()
                )
                .record(0.1);
            }
        });
        let delta = recorder.drain();
        assert_eq!(
            delta.series(),
            MAX_SERIES - 1,
            "and one series of {LEFT_OUT}"
        );
        assert!(delta.observations() <= MAX_OBSERVATIONS);
        let kept = (MAX_SERIES - 2) as u64;
        assert_eq!(
            counter(&delta, LEFT_OUT),
            vec![(
                labels(&[("kind", "series"), ("reactor", "rx")]),
                3 * MAX_SERIES as u64 - kept
            )]
        );
    }

    #[test]
    fn a_merge_adds_counters_keeps_the_later_gauge_and_stays_within_the_bounds() {
        let fires = Series::new("cloacina_reactor_fires_total", &[("reactor", "rx")]);
        let depth = Series::new("cloacina_accumulator_buffer_depth", &[]);
        let fire = Series::new("cloacina_reactor_fire_duration_seconds", &[]);
        let mut held = MetricsDelta {
            counters: vec![(fires.clone(), 2)],
            gauges: vec![(depth.clone(), 1.0)],
            histograms: vec![(fire.clone(), vec![0.1; MAX_OBSERVATIONS - 1])],
        };
        held.merge(
            MetricsDelta {
                counters: vec![(fires.clone(), 3)],
                gauges: vec![(depth.clone(), 9.0)],
                histograms: vec![(fire.clone(), vec![0.2; 3])],
            },
            "rx",
        );
        assert_eq!(counter(&held, "cloacina_reactor_fires_total")[0].1, 5);
        assert_eq!(held.gauges, vec![(depth, 9.0)]);
        assert_eq!(held.observations(), MAX_OBSERVATIONS);
        assert_eq!(held.histograms[0].1.last(), Some(&0.2));
        assert_eq!(
            counter(&held, LEFT_OUT),
            vec![(labels(&[("kind", "observation"), ("reactor", "rx")]), 2)]
        );

        // The count of what was left out is added too.
        held.merge(
            MetricsDelta {
                histograms: vec![(fire, vec![0.3])],
                ..Default::default()
            },
            "rx",
        );
        assert_eq!(counter(&held, LEFT_OUT)[0].1, 3);
    }

    #[test]
    fn a_delta_is_the_same_after_json() {
        let delta = MetricsDelta {
            counters: vec![(Series::new("c", &[("a", "b")]), 2)],
            gauges: vec![(Series::new("g", &[]), 1.5)],
            histograms: vec![(Series::new("h", &[]), vec![0.25, 4.0])],
        };
        let text = serde_json::to_string(&delta).unwrap();
        assert_eq!(serde_json::from_str::<MetricsDelta>(&text).unwrap(), delta);
    }

    /// Each metric a file of this module records: its macro, its name and
    /// its label keys, read from the source text.
    fn recorded(source: &str) -> Vec<(MetricKind, String, Vec<String>)> {
        let mut found = Vec::new();
        for (macro_name, kind) in [
            ("metrics::counter!(", MetricKind::Counter),
            ("metrics::gauge!(", MetricKind::Gauge),
            ("metrics::histogram!(", MetricKind::Histogram),
        ] {
            for (at, _) in source.match_indices(macro_name) {
                // The name is on the line after the macro, then one label on
                // each line, up to the line that closes the call.
                let mut lines = source[at + macro_name.len()..]
                    .lines()
                    .skip(1)
                    .map(str::trim)
                    .take_while(|line| !line.starts_with(')'));
                let name = lines.next().unwrap_or_default();
                let name = name.trim_end_matches(',').trim_matches('"');
                let keys = lines
                    .filter_map(|line| line.split_once("=>"))
                    .map(|(key, _)| key.trim().trim_matches('"').to_string())
                    .collect();
                found.push((kind, name.to_string(), keys));
            }
        }
        found
    }

    /// The list has each metric that the code records. The server refuses a
    /// metric that the code records and the list does not have.
    #[test]
    fn the_list_has_each_metric_the_graph_code_records() {
        let sources = [
            include_str!("../accumulator/mod.rs"),
            include_str!("limits.rs"),
            include_str!("runtime.rs"),
            include_str!("../computation_graph/scheduler.rs"),
        ];
        let mut names = std::collections::HashSet::new();
        for (kind, name, mut keys) in sources.iter().flat_map(|source| recorded(source)) {
            let listed = RELAYED_METRICS
                .iter()
                .find(|(listed, _, _)| *listed == name)
                .unwrap_or_else(|| panic!("{name} is not in the list"));
            assert_eq!(listed.1, kind, "{name}");
            let mut listed_keys: Vec<String> = listed.2.iter().map(|k| k.to_string()).collect();
            listed_keys.sort();
            keys.sort();
            assert_eq!(listed_keys, keys, "{name}");
            names.insert(name);
        }
        names.insert(LEFT_OUT.to_string());
        assert_eq!(names.len(), RELAYED_METRICS.len(), "{names:?}");
    }
}
