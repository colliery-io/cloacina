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

//! The payload of a `reactor_firings` row (CLOACINA-T-1727): what a reactor
//! writes on a fire, and what a subscribed workflow reads.
//!
//! The payload is a bincode map from source name to bytes, then
//! [`EXACT_MARK`]. A source whose boundaries are JSON
//! ([`boundary_is_json`](crate::computation_graph::scheduler::AccumulatorFactory::boundary_is_json))
//! is in the map as plain JSON. So is a source whose factory gives the JSON of
//! its typed boundary
//! ([`boundary_to_json`](crate::computation_graph::scheduler::AccumulatorFactory::boundary_to_json)).
//! Each other source is there as the bytes of its boundary.
//!
//! Server 0.15.0 and older, and their agents, write the map with no mark. They
//! keep each JSON source in its boundary frame, `bincode(Vec<u8>)`. Such a
//! server reads the payload of this one too: bincode ignores the mark after
//! the map, and plain JSON is what it looks for.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use cloacina_computation_graph::{InputCache, SourceName};

use crate::computation_graph::scheduler::AccumulatorFactory;

/// The factory of each source of a reactor. It gives the JSON of a boundary.
pub(crate) type SourceFactories = HashMap<SourceName, Arc<dyn AccumulatorFactory>>;

/// The end of a payload whose writer took each JSON source out of its frame.
/// The reader then never looks for a frame.
const EXACT_MARK: &[u8] = b"cloacina-firing-2";

/// The payload of a fire that ran on `snapshot`. The factory of a source tells
/// how its boundary becomes JSON. A source that has none keeps its bytes.
///
/// # Errors
/// Returns the bincode error when the map does not serialize.
pub(crate) fn encode(
    snapshot: &InputCache,
    factories: &SourceFactories,
) -> Result<Vec<u8>, bincode::Error> {
    let entries: HashMap<&str, Cow<'_, [u8]>> = snapshot
        .entries_raw()
        .iter()
        .map(|(name, boundary)| {
            let bytes = match factories.get(name) {
                Some(f) if f.boundary_is_json() => {
                    Cow::Borrowed(framed(boundary).unwrap_or(boundary))
                }
                Some(f) => f
                    .boundary_to_json(boundary)
                    .and_then(|value| serde_json::to_vec(&value).ok())
                    .map_or(Cow::Borrowed(boundary.as_slice()), Cow::Owned),
                None => Cow::Borrowed(boundary.as_slice()),
            };
            (name.as_str(), bytes)
        })
        .collect();
    let mut payload = bincode::serialize(&entries)?;
    payload.extend_from_slice(EXACT_MARK);
    Ok(payload)
}

/// The sources of a payload, as a subscribed workflow reads them.
#[derive(Debug)]
pub(crate) struct Decoded {
    /// The value of each source: its JSON value, or a hex string when its bytes
    /// are not JSON.
    pub values: HashMap<String, serde_json::Value>,
    /// The sources whose value is a hex string of their bytes.
    pub hex_sources: Vec<String>,
}

/// Reads the sources of a payload.
///
/// # Errors
/// Returns the bincode error when `payload` does not start with a map of
/// sources.
pub(crate) fn decode(payload: &[u8]) -> Result<Decoded, bincode::Error> {
    let entries: HashMap<String, Vec<u8>> = bincode::deserialize(payload)?;
    let end = bincode::serialized_size(&entries)? as usize;
    let exact = payload.get(end..) == Some(EXACT_MARK);
    let mut hex_sources = Vec::new();
    let values = entries
        .into_iter()
        .map(|(name, bytes)| {
            let value = serde_json::from_slice(&bytes)
                .ok()
                .or_else(|| {
                    // An older writer does not say which sources are framed.
                    let json = framed(&bytes).filter(|_| !exact)?;
                    serde_json::from_slice(json).ok()
                })
                .unwrap_or_else(|| {
                    hex_sources.push(name.clone());
                    serde_json::Value::String(hex::encode(&bytes))
                });
            (name, value)
        })
        .collect();
    Ok(Decoded {
        values,
        hex_sources,
    })
}

/// The bytes in the frame `bincode(Vec<u8>)`: a length of 8 bytes, then
/// exactly that many bytes. `None` when `boundary` is not such a frame.
fn framed(boundary: &[u8]) -> Option<&[u8]> {
    let (length, bytes) = boundary.split_first_chunk::<8>()?;
    (u64::from_le_bytes(*length) == bytes.len() as u64).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computation_graph::packaging_bridge::PassthroughAccumulatorFactory;
    use crate::computation_graph::scheduler::AccumulatorSpawnConfig;
    use serde_json::json;
    use tokio::sync::{mpsc, watch};

    /// A factory whose boundary is a typed pair.
    struct PairFactory;
    impl AccumulatorFactory for PairFactory {
        fn spawn(
            &self,
            _name: String,
            _boundary_tx: mpsc::Sender<(SourceName, Vec<u8>)>,
            _shutdown_rx: watch::Receiver<bool>,
            _config: AccumulatorSpawnConfig,
        ) -> (mpsc::Sender<Vec<u8>>, tokio::task::JoinHandle<()>) {
            unreachable!("no test starts it")
        }

        fn boundary_to_json(&self, boundary: &[u8]) -> Option<serde_json::Value> {
            let (price, lots): (f64, u32) =
                crate::computation_graph::types::deserialize(boundary).ok()?;
            Some(json!({"price": price, "lots": lots}))
        }
    }

    /// The source `quote` gives JSON.
    fn quote_is_json() -> SourceFactories {
        HashMap::from([(
            SourceName::new("quote"),
            Arc::new(PassthroughAccumulatorFactory) as Arc<dyn AccumulatorFactory>,
        )])
    }

    fn cache(entries: &[(&str, Vec<u8>)]) -> InputCache {
        let mut cache = InputCache::new();
        for (name, bytes) in entries {
            cache.update(SourceName::new(*name), bytes.clone());
        }
        cache
    }

    fn frame(value: &serde_json::Value) -> Vec<u8> {
        bincode::serialize(&serde_json::to_vec(value).unwrap()).unwrap()
    }

    /// What server 0.15.0 writes: the map of the cache as it is.
    fn payload_of_0_15(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let map: HashMap<String, Vec<u8>> = entries
            .iter()
            .map(|(name, bytes)| (name.to_string(), bytes.clone()))
            .collect();
        bincode::serialize(&map).unwrap()
    }

    #[test]
    fn a_json_source_is_json() {
        let quote = json!({"price": 150, "region": "us-east"});
        let payload = encode(&cache(&[("quote", frame(&quote))]), &quote_is_json()).unwrap();
        let read = decode(&payload).unwrap();
        assert_eq!(read.values["quote"], quote);
        assert!(read.hex_sources.is_empty());
    }

    /// CLOACINA-T-1737: the factory of a typed boundary gives its JSON. Bytes
    /// that it cannot read stay hex.
    #[test]
    fn a_typed_source_is_json_when_its_factory_gives_it() {
        let typed = crate::computation_graph::types::serialize(&(1.5f64, 2u32)).unwrap();
        let factory: Arc<dyn AccumulatorFactory> = Arc::new(PairFactory);
        let factories = HashMap::from([
            (SourceName::new("pair"), factory.clone()),
            (SourceName::new("broken"), factory),
        ]);
        let payload = encode(
            &cache(&[("pair", typed), ("broken", vec![0xff])]),
            &factories,
        )
        .unwrap();
        let read = decode(&payload).unwrap();
        assert_eq!(read.values["pair"], json!({"price": 1.5, "lots": 2}));
        assert_eq!(read.values["broken"], json!("ff"));
        assert_eq!(read.hex_sources, ["broken"]);
    }

    /// A typed boundary can have the bytes of a framed JSON text: a `String`
    /// has the same frame. The writer knows that it is not a JSON source, so
    /// it stays the hex of the boundary.
    #[test]
    fn a_source_of_another_kind_that_looks_like_framed_json_stays_hex() {
        let boundary = bincode::serialize("100").unwrap();
        let payload = encode(
            &cache(&[("label", boundary.clone())]),
            &SourceFactories::new(),
        )
        .unwrap();
        let read = decode(&payload).unwrap();
        assert_eq!(read.values["label"], json!(hex::encode(boundary)));
        assert_eq!(read.hex_sources, ["label"]);
    }

    #[test]
    fn a_row_of_0_15_is_read() {
        let quote = json!({"price": 150});
        let typed = bincode::serialize(&(1.5f64, 2u32)).unwrap();
        let read = decode(&payload_of_0_15(&[
            ("framed", frame(&quote)),
            ("plain", serde_json::to_vec(&quote).unwrap()),
            ("typed", typed.clone()),
        ]))
        .unwrap()
        .values;
        assert_eq!(read["framed"], quote);
        assert_eq!(read["plain"], quote);
        assert_eq!(read["typed"], json!(hex::encode(typed)));
    }

    /// Server 0.15.0 decodes the map with `bincode::deserialize` and each
    /// source with `serde_json::from_slice`.
    #[test]
    fn server_0_15_reads_a_new_row_as_json() {
        let quote = json!({"price": 150});
        let payload = encode(&cache(&[("quote", frame(&quote))]), &quote_is_json()).unwrap();
        let entries: HashMap<String, Vec<u8>> = bincode::deserialize(&payload).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&entries["quote"]).unwrap();
        assert_eq!(value, quote);
    }

    #[test]
    fn a_payload_that_is_no_map_is_an_error() {
        assert!(decode(&[0xff]).is_err());
    }
}
