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

//! The rules of the members that need no catalog: the order of snapshots,
//! the cap of `list_snapshots`, and the cursor of `new_snapshot`.

use std::collections::BTreeMap;

use cloacina_constructor_contract::ConstructorError;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The most snapshots `list_snapshots` puts in the context.
pub const MAX_SNAPSHOTS_LIMIT: u64 = 100_000;

pub fn err(msg: impl Into<String>) -> ConstructorError {
    ConstructorError::msg(msg.into())
}

/// One snapshot of a table, as the members put it in the context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    pub snapshot_id: i64,
    pub parent_snapshot_id: Option<i64>,
    /// 0 in a format version 1 table.
    pub sequence_number: i64,
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: i64,
    /// The same time in RFC 3339, UTC.
    pub timestamp: String,
    /// `append`, `replace`, `overwrite` or `delete`.
    pub operation: String,
    /// The summary of the snapshot (`added-records`, `total-records`, ...).
    pub summary: BTreeMap<String, String>,
}

impl SnapshotInfo {
    /// The order of snapshots: sequence number, then time, then id. In a
    /// format version 1 table each sequence number is 0, so time decides.
    pub fn order_key(&self) -> (i64, i64, i64) {
        (self.sequence_number, self.timestamp_ms, self.snapshot_id)
    }
}

/// Sorts snapshots oldest first.
pub fn sort(snapshots: &mut [SnapshotInfo]) {
    snapshots.sort_by_key(SnapshotInfo::order_key);
}

/// Checks the config `max_snapshots`: 1 to [`MAX_SNAPSHOTS_LIMIT`].
pub fn max_snapshots(n: u64) -> Result<usize, ConstructorError> {
    if n == 0 || n > MAX_SNAPSHOTS_LIMIT {
        return Err(err(format!(
            "the config `max_snapshots` is {n}; it must be 1 to {MAX_SNAPSHOTS_LIMIT}"
        )));
    }
    Ok(n as usize)
}

/// The cap rule of `list_snapshots`: more snapshots than the cap fail the
/// task; the list is not cut.
pub fn check_cap(count: usize, max: usize, table: &str) -> Result<(), ConstructorError> {
    if count > max {
        return Err(err(format!(
            "table `{table}` has {count} snapshots, more than `max_snapshots` ({max}); \
             raise the cap or expire old snapshots"
        )));
    }
    Ok(())
}

/// The rows of an `append_rows` run: the `rows` of the context, a list.
pub fn pick_rows(param: Option<&Value>) -> Result<&[Value], ConstructorError> {
    match param {
        Some(Value::Array(rows)) => Ok(rows),
        None | Some(Value::Null) => Err(err(
            "no rows: put `rows`, a list of objects, in the context",
        )),
        Some(other) => Err(err(format!(
            "`rows` must be a list of objects, not {}",
            match other {
                Value::Object(_) => "one object",
                Value::String(_) => "a string",
                _ => "a number or a boolean",
            }
        ))),
    }
}

/// The `append_key` of a run: none for an empty or absent value.
pub fn pick_append_key(param: Option<&str>) -> Option<&str> {
    param.map(str::trim).filter(|k| !k.is_empty())
}

/// What `new_snapshot` keeps between polls: the snapshot it last saw.
/// `snapshot_id` is `None` when the table had no snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub snapshot_id: Option<i64>,
    pub sequence_number: i64,
    pub timestamp_ms: i64,
}

impl Cursor {
    pub fn of(s: Option<&SnapshotInfo>) -> Cursor {
        match s {
            Some(s) => Cursor {
                snapshot_id: Some(s.snapshot_id),
                sequence_number: s.sequence_number,
                timestamp_ms: s.timestamp_ms,
            },
            None => Cursor {
                snapshot_id: None,
                sequence_number: -1,
                timestamp_ms: -1,
            },
        }
    }

    pub fn to_value(&self) -> Value {
        json!(self)
    }

    fn key(&self) -> (i64, i64) {
        (self.sequence_number, self.timestamp_ms)
    }
}

/// What one poll of `new_snapshot` does.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub fire: bool,
    /// The cursor to store, or `None` to keep the stored one.
    pub cursor: Option<Value>,
    /// The snapshot the cursor held before this poll.
    pub previous_snapshot_id: Option<i64>,
    /// The snapshots after the cursor, oldest first (the current one last).
    pub new_snapshots: Vec<SnapshotInfo>,
}

/// The rule of `new_snapshot`. `snapshots` are all snapshots of the table;
/// `current` is the table's current snapshot.
///
/// - No cursor (the first poll): store the current snapshot and do not fire.
///   The snapshots a table has when the trigger starts are not new.
/// - The current snapshot is the stored one: nothing to do.
/// - The current snapshot comes after the stored one (a higher sequence
///   number, or in a format version 1 table a later time): store it and
///   fire.
/// - The current snapshot comes before the stored one (a rollback): store it
///   and do not fire. A later commit gets a higher sequence number and fires.
pub fn decide(
    stored: Option<&Value>,
    snapshots: &[SnapshotInfo],
    current: Option<&SnapshotInfo>,
) -> Result<Decision, ConstructorError> {
    let now = Cursor::of(current);
    let Some(c) = stored else {
        return Ok(Decision {
            fire: false,
            cursor: Some(now.to_value()),
            previous_snapshot_id: None,
            new_snapshots: vec![],
        });
    };
    let seen: Cursor = serde_json::from_value(c.clone()).map_err(|e| {
        err(format!(
            "the cursor {c} is not a `new_snapshot` cursor ({e}); clear the cursor of this trigger"
        ))
    })?;
    if seen.snapshot_id == now.snapshot_id {
        return Ok(Decision {
            fire: false,
            cursor: None,
            previous_snapshot_id: seen.snapshot_id,
            new_snapshots: vec![],
        });
    }
    let fire = current.is_some() && now.key() > seen.key();
    let new_snapshots = if fire {
        let mut after: Vec<SnapshotInfo> = snapshots
            .iter()
            .filter(|s| {
                (s.sequence_number, s.timestamp_ms) > seen.key()
                    && s.order_key() <= current.map(SnapshotInfo::order_key).unwrap_or_default()
            })
            .cloned()
            .collect();
        sort(&mut after);
        after
    } else {
        vec![]
    };
    Ok(Decision {
        fire,
        cursor: Some(now.to_value()),
        previous_snapshot_id: seen.snapshot_id,
        new_snapshots,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_come_from_the_context_as_a_list() {
        let rows = json!([{"id": 1}]);
        assert_eq!(pick_rows(Some(&rows)).unwrap().len(), 1);
        assert!(pick_rows(Some(&json!([]))).unwrap().is_empty());
        let e = pick_rows(None).unwrap_err().to_string();
        assert!(e.contains("no rows"), "{e}");
        let e = pick_rows(Some(&json!({"id": 1}))).unwrap_err().to_string();
        assert!(e.contains("not one object"), "{e}");
        let e = pick_rows(Some(&json!("[]"))).unwrap_err().to_string();
        assert!(e.contains("not a string"), "{e}");
    }

    #[test]
    fn an_empty_append_key_is_no_key() {
        assert_eq!(pick_append_key(None), None);
        assert_eq!(pick_append_key(Some("  ")), None);
        assert_eq!(pick_append_key(Some(" run-7 ")), Some("run-7"));
    }

    fn snap(id: i64, seq: i64, ts: i64) -> SnapshotInfo {
        SnapshotInfo {
            snapshot_id: id,
            parent_snapshot_id: None,
            sequence_number: seq,
            timestamp_ms: ts,
            timestamp: String::new(),
            operation: "append".into(),
            summary: BTreeMap::new(),
        }
    }

    #[test]
    fn snapshots_are_ordered_by_sequence_number_not_id() {
        // Snapshot ids are random: the newer one can have the lower id.
        let mut list = vec![snap(900, 2, 20), snap(5, 3, 30), snap(77, 1, 10)];
        sort(&mut list);
        let ids: Vec<i64> = list.iter().map(|s| s.snapshot_id).collect();
        assert_eq!(ids, vec![77, 900, 5]);
        // Format version 1: each sequence number is 0, time decides.
        let mut v1 = vec![snap(3, 0, 30), snap(9, 0, 10)];
        sort(&mut v1);
        assert_eq!(v1[0].snapshot_id, 9);
    }

    #[test]
    fn the_first_poll_stores_the_current_snapshot_and_does_not_fire() {
        let all = vec![snap(10, 1, 100), snap(20, 2, 200)];
        let d = decide(None, &all, Some(&all[1])).unwrap();
        assert!(!d.fire);
        assert_eq!(
            d.cursor,
            Some(json!({"snapshot_id": 20, "sequence_number": 2, "timestamp_ms": 200}))
        );
        // A table with no snapshot yet: the first snapshot later fires.
        let d = decide(None, &[], None).unwrap();
        assert!(!d.fire);
        let empty = d.cursor.unwrap();
        assert_eq!(empty["snapshot_id"], Value::Null);
        let one = vec![snap(10, 1, 100)];
        let d = decide(Some(&empty), &one, Some(&one[0])).unwrap();
        assert!(d.fire);
        assert_eq!(d.new_snapshots, one);
        assert_eq!(d.previous_snapshot_id, None);
    }

    #[test]
    fn a_newer_snapshot_fires_once_and_moves_the_cursor() {
        let all = vec![snap(10, 1, 100), snap(5, 2, 200), snap(7, 3, 300)];
        let stored = Cursor::of(Some(&all[0])).to_value();
        let d = decide(Some(&stored), &all, Some(&all[2])).unwrap();
        assert!(d.fire);
        assert_eq!(d.previous_snapshot_id, Some(10));
        let ids: Vec<i64> = d.new_snapshots.iter().map(|s| s.snapshot_id).collect();
        assert_eq!(
            ids,
            vec![5, 7],
            "both snapshots after the cursor, oldest first"
        );
        let moved = d.cursor.unwrap();
        assert_eq!(moved["snapshot_id"], 7);
        // The next poll with the moved cursor: no fire, no write.
        let again = decide(Some(&moved), &all, Some(&all[2])).unwrap();
        assert!(!again.fire);
        assert_eq!(again.cursor, None);
    }

    #[test]
    fn a_rollback_moves_the_cursor_without_a_fire() {
        let all = vec![snap(10, 1, 100), snap(5, 2, 200)];
        let stored = Cursor::of(Some(&all[1])).to_value();
        let d = decide(Some(&stored), &all, Some(&all[0])).unwrap();
        assert!(!d.fire);
        assert_eq!(d.cursor.unwrap()["snapshot_id"], 10);
    }

    #[test]
    fn a_bad_cursor_is_an_error_that_says_what_to_do() {
        let e = decide(Some(&json!({"version_id": "1"})), &[], None)
            .unwrap_err()
            .to_string();
        assert!(e.contains("clear the cursor"), "{e}");
    }

    #[test]
    fn the_cap_is_checked_and_over_it_the_task_fails() {
        assert!(max_snapshots(0).is_err());
        assert!(max_snapshots(MAX_SNAPSHOTS_LIMIT + 1).is_err());
        assert_eq!(max_snapshots(5).unwrap(), 5);
        assert!(check_cap(5, 5, "db.t").is_ok());
        let e = check_cap(6, 5, "db.t").unwrap_err().to_string();
        assert!(e.contains("`db.t` has 6 snapshots"), "{e}");
    }
}
