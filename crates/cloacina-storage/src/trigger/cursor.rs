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

//! The cursor of a trigger (CLOACINA-T-1307, COLLIERY-I-0700 D2-D5).
//!
//! A trigger returns an opaque JSON value from each poll and gets it back on
//! the next poll. Thus a poll such as "new rows since last time" can remember where
//! it stopped. The scheduler stores the value as JSON text in `schedules.trigger_cursor`:
//!
//! - a fire saves it in the transaction that creates the execution;
//! - a skip saves it;
//! - a failed poll, or a fire that fails, keeps the old value;
//! - a value larger than [`TRIGGER_CURSOR_MAX_BYTES`] fails the poll.

use super::TriggerError;
use crate::database::universal_types::UniversalUuid;

/// The largest cursor a trigger may keep: 64 KiB of JSON text.
pub const TRIGGER_CURSOR_MAX_BYTES: usize = 64 * 1024;

/// A cursor to write on one schedule row, already encoded and checked.
///
/// `cursor: None` clears the column: the trigger returned JSON `null`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)] // Not API. Stays `pub`: the public trait method `WorkflowExecutor::execute_async_saving_cursor` takes it.
pub struct CursorSave {
    /// The trigger's schedule row.
    pub schedule_id: UniversalUuid,
    /// The JSON text to store, or `None` for no cursor.
    pub cursor: Option<String>,
}

/// Encodes a cursor for the column. JSON `null` is no cursor (`None`). For a
/// value larger than [`TRIGGER_CURSOR_MAX_BYTES`], the function returns
/// [`TriggerError::CursorTooLarge`].
#[doc(hidden)] // Not API: the engine uses it.
pub fn encode_cursor(value: &serde_json::Value) -> Result<Option<String>, TriggerError> {
    if value.is_null() {
        return Ok(None);
    }
    let text = serde_json::to_string(value).map_err(|e| TriggerError::PollError {
        message: format!("the trigger cursor is not valid JSON: {e}"),
    })?;
    if text.len() > TRIGGER_CURSOR_MAX_BYTES {
        return Err(TriggerError::CursorTooLarge {
            size: text.len(),
            limit: TRIGGER_CURSOR_MAX_BYTES,
        });
    }
    Ok(Some(text))
}

/// Decodes the column. `None` (no cursor) reads as `None`.
pub(crate) fn decode_cursor(text: Option<&str>) -> Result<Option<serde_json::Value>, TriggerError> {
    match text {
        None => Ok(None),
        Some(text) => serde_json::from_str(text)
            .map(Some)
            .map_err(|e| TriggerError::PollError {
                message: format!("the stored trigger cursor is not valid JSON: {e}"),
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_is_no_cursor_and_a_value_round_trips() {
        assert_eq!(encode_cursor(&serde_json::Value::Null).unwrap(), None);
        let value = serde_json::json!({"last_id": 42});
        let text = encode_cursor(&value).unwrap().unwrap();
        assert_eq!(decode_cursor(Some(&text)).unwrap(), Some(value));
        assert_eq!(decode_cursor(None).unwrap(), None);
    }

    #[test]
    fn a_cursor_at_the_limit_is_kept_and_one_byte_more_is_refused() {
        // A JSON string of n characters is n + 2 bytes of text.
        let at_limit = serde_json::Value::String("a".repeat(TRIGGER_CURSOR_MAX_BYTES - 2));
        assert!(encode_cursor(&at_limit).is_ok());

        let over = serde_json::Value::String("a".repeat(TRIGGER_CURSOR_MAX_BYTES - 1));
        let err = encode_cursor(&over).unwrap_err();
        match &err {
            TriggerError::CursorTooLarge { size, limit } => {
                assert_eq!(*size, TRIGGER_CURSOR_MAX_BYTES + 1);
                assert_eq!(*limit, TRIGGER_CURSOR_MAX_BYTES);
            }
            other => panic!("expected CursorTooLarge, got {other:?}"),
        }
        let message = err.to_string();
        assert!(message.contains("65537"), "{message}");
        assert!(message.contains("65536"), "{message}");
    }
}
