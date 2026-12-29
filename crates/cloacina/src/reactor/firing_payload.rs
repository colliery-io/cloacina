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
//! is in the map as plain JSON. Each other source is there as the bytes of its
//! boundary.
//!
//! Server 0.15.0 and older, and their agents, write the map with no mark. They
//! keep each JSON source in its boundary frame, `bincode(Vec<u8>)`. Such a
//! server reads the payload of this one too: bincode ignores the mark after
//! the map, and plain JSON is what it looks for.

use std::collections::{HashMap, HashSet};

use cloacina_computation_graph::{InputCache, SourceName};

/// The end of a payload whose writer took each JSON source out of its frame.
/// The reader then never looks for a frame.
const EXACT_MARK: &[u8] = b"cloacina-firing-2";

/// The payload of a fire that ran on `snapshot`. `json_sources` are the
/// sources whose boundaries are JSON in a frame.
///
/// # Errors
/// Returns the bincode error when the map does not serialize.
pub(crate) fn encode(
    snapshot: &InputCache,
    json_sources: &HashSet<SourceName>,
) -> Result<Vec<u8>, bincode::Error> {
    let entries: HashMap<&str, &[u8]> = snapshot
        .entries_raw()
        .iter()
        .map(|(name, boundary)| {
            let bytes = if json_sources.contains(name) {
                framed(boundary).unwrap_or(boundary)
            } else {
                boundary
            };
            (name.as_str(), bytes)
        })
        .collect();
    let mut payload = bincode::serialize(&entries)?;
    payload.extend_from_slice(EXACT_MARK);
    Ok(payload)
}

/// The value of each source of a payload: its JSON value, or a hex string when
/// its bytes are not JSON.
///
/// # Errors
/// Returns the bincode error when `payload` does not start with a map of
/// sources.
pub(crate) fn decode(payload: &[u8]) -> Result<HashMap<String, serde_json::Value>, bincode::Error> {
    let entries: HashMap<String, Vec<u8>> = bincode::deserialize(payload)?;
    let end = bincode::serialized_size(&entries)? as usize;
    let exact = payload.get(end..) == Some(EXACT_MARK);
    Ok(entries
        .into_iter()
        .map(|(name, bytes)| {
            let value = serde_json::from_slice(&bytes)
                .ok()
                .or_else(|| {
                    // An older writer does not say which sources are framed.
                    let json = framed(&bytes).filter(|_| !exact)?;
                    serde_json::from_slice(json).ok()
                })
                .unwrap_or_else(|| serde_json::Value::String(hex::encode(&bytes)));
            (name, value)
        })
        .collect())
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
    use serde_json::json;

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
        let payload = encode(
            &cache(&[("quote", frame(&quote))]),
            &HashSet::from([SourceName::new("quote")]),
        )
        .unwrap();
        assert_eq!(decode(&payload).unwrap()["quote"], quote);
    }

    /// A typed boundary can have the bytes of a framed JSON text: a `String`
    /// has the same frame. The writer knows that it is not a JSON source, so
    /// it stays the hex of the boundary.
    #[test]
    fn a_source_of_another_kind_that_looks_like_framed_json_stays_hex() {
        let boundary = bincode::serialize("100").unwrap();
        let payload = encode(&cache(&[("label", boundary.clone())]), &HashSet::new()).unwrap();
        assert_eq!(
            decode(&payload).unwrap()["label"],
            json!(hex::encode(boundary))
        );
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
        .unwrap();
        assert_eq!(read["framed"], quote);
        assert_eq!(read["plain"], quote);
        assert_eq!(read["typed"], json!(hex::encode(typed)));
    }

    /// Server 0.15.0 decodes the map with `bincode::deserialize` and each
    /// source with `serde_json::from_slice`.
    #[test]
    fn server_0_15_reads_a_new_row_as_json() {
        let quote = json!({"price": 150});
        let payload = encode(
            &cache(&[("quote", frame(&quote))]),
            &HashSet::from([SourceName::new("quote")]),
        )
        .unwrap();
        let entries: HashMap<String, Vec<u8>> = bincode::deserialize(&payload).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&entries["quote"]).unwrap();
        assert_eq!(value, quote);
    }

    #[test]
    fn a_payload_that_is_no_map_is_an_error() {
        assert!(decode(&[0xff]).is_err());
    }
}
