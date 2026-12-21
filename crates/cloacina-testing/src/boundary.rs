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

//! Boundary emission utilities for testing continuous tasks.
//!
//! This module gives [`BoundaryEmitter`], which simulates detector output in
//! tests. It is always available.
//!
//! [`ComputationBoundary`] is a local placeholder type: `cloacina` has no
//! such type.

use chrono::{DateTime, Utc};
use cloacina_workflow::Context;
use serde_json::json;

/// A computation boundary representing a slice of data to process.
///
/// A placeholder type for tests.
#[derive(Debug, Clone)]
pub enum ComputationBoundary {
    /// A time-based boundary.
    TimeRange {
        /// The start of the range.
        start: DateTime<Utc>,
        /// The end of the range.
        end: DateTime<Utc>,
    },
    /// An offset-based boundary.
    OffsetRange {
        /// The first offset of the range.
        start: i64,
        /// The end offset of the range.
        end: i64,
    },
}

/// Simulates detector output for testing continuous tasks.
///
/// Chain the `emit_*` calls to emit boundaries. Then convert them to a context
/// in the format of the `drain()` of an accumulator.
///
/// # Example
///
/// ```rust,ignore
/// use cloacina_testing::BoundaryEmitter;
/// use chrono::Utc;
///
/// let ctx = BoundaryEmitter::new()
///     .emit_time_range(Utc::now() - chrono::Duration::hours(1), Utc::now())
///     .into_context();
/// ```
pub struct BoundaryEmitter {
    boundaries: Vec<ComputationBoundary>,
}

impl BoundaryEmitter {
    /// Create a new empty emitter.
    pub fn new() -> Self {
        Self {
            boundaries: Vec::new(),
        }
    }

    /// Emit a raw boundary.
    pub fn emit(mut self, boundary: ComputationBoundary) -> Self {
        self.boundaries.push(boundary);
        self
    }

    /// Emit a time-range boundary.
    pub fn emit_time_range(self, start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        self.emit(ComputationBoundary::TimeRange { start, end })
    }

    /// Emit an offset-range boundary.
    pub fn emit_offset_range(self, start: i64, end: i64) -> Self {
        self.emit(ComputationBoundary::OffsetRange { start, end })
    }

    /// Convert the emitted boundaries into a context, in the format of the drain output of an accumulator.
    ///
    /// The context has one key, `__boundaries`. Its value is a JSON array
    /// with one object for each boundary, in the order of the calls:
    ///
    /// - a time range is `{"type": "time_range", "start": "<RFC 3339>", "end": "<RFC 3339>"}`;
    /// - an offset range is `{"type": "offset_range", "start": <i64>, "end": <i64>}`.
    pub fn into_context(self) -> Context<serde_json::Value> {
        let mut ctx = Context::new();
        let boundaries: Vec<serde_json::Value> = self
            .boundaries
            .into_iter()
            .map(|b| match b {
                ComputationBoundary::TimeRange { start, end } => json!({
                    "type": "time_range",
                    "start": start.to_rfc3339(),
                    "end": end.to_rfc3339(),
                }),
                ComputationBoundary::OffsetRange { start, end } => json!({
                    "type": "offset_range",
                    "start": start,
                    "end": end,
                }),
            })
            .collect();
        let _ = ctx.insert("__boundaries", json!(boundaries));
        ctx
    }
}

impl Default for BoundaryEmitter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_empty_emitter() {
        let ctx = BoundaryEmitter::new().into_context();
        let boundaries = ctx.get("__boundaries").unwrap();
        assert_eq!(boundaries, &json!([]));
    }

    #[test]
    fn test_time_range_boundary() {
        let start = Utc::now() - chrono::Duration::hours(1);
        let end = Utc::now();
        let ctx = BoundaryEmitter::new()
            .emit_time_range(start, end)
            .into_context();

        let boundaries = ctx.get("__boundaries").unwrap();
        let arr = boundaries.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["type"], "time_range");
    }

    #[test]
    fn test_offset_range_boundary() {
        let ctx = BoundaryEmitter::new()
            .emit_offset_range(0, 100)
            .into_context();

        let boundaries = ctx.get("__boundaries").unwrap();
        let arr = boundaries.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["type"], "offset_range");
        assert_eq!(arr[0]["start"], 0);
        assert_eq!(arr[0]["end"], 100);
    }

    #[test]
    fn test_multiple_boundaries() {
        let start = Utc::now() - chrono::Duration::hours(1);
        let end = Utc::now();
        let ctx = BoundaryEmitter::new()
            .emit_time_range(start, end)
            .emit_offset_range(0, 50)
            .emit_offset_range(50, 100)
            .into_context();

        let boundaries = ctx.get("__boundaries").unwrap();
        let arr = boundaries.as_array().unwrap();
        assert_eq!(arr.len(), 3);
    }
}
