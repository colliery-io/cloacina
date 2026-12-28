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

//! The failure text of a task: a message, then details such as a Python
//! traceback, with [`ERROR_DETAILS_MARKER`] between them.

/// The line that parts the message of a failure from its details.
pub const ERROR_DETAILS_MARKER: &str = "\n\n--- error details ---\n";

/// The most bytes of details one failure carries. Longer details keep their
/// end, which for a traceback is the call that raised and the exception.
pub const MAX_ERROR_DETAILS_BYTES: usize = 16 * 1024;

/// `message` followed by the marker and `details`, with the details cut to
/// [`MAX_ERROR_DETAILS_BYTES`]. Empty details give the message alone.
pub fn with_error_details(message: &str, details: &str) -> String {
    let details = details.trim_end();
    if details.is_empty() {
        return message.to_string();
    }
    format!(
        "{message}{ERROR_DETAILS_MARKER}{}",
        bound_error_details(details)
    )
}

/// The message of a failure text, and its details when it has any.
pub fn split_error_details(text: &str) -> (&str, Option<&str>) {
    match text.split_once(ERROR_DETAILS_MARKER) {
        Some((message, details)) => (message, Some(details)),
        None => (text, None),
    }
}

/// The message of a failure text: the text with no details.
pub fn error_message(text: &str) -> &str {
    split_error_details(text).0
}

/// `details` cut to [`MAX_ERROR_DETAILS_BYTES`]. A cut keeps the end and
/// starts with a line that says how many bytes it removed.
pub fn bound_error_details(details: &str) -> String {
    if details.len() <= MAX_ERROR_DETAILS_BYTES {
        return details.to_string();
    }
    let mut start = details.len() - MAX_ERROR_DETAILS_BYTES;
    while !details.is_char_boundary(start) {
        start += 1;
    }
    format!("[first {start} bytes cut]\n{}", &details[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn details_round_trip_through_the_marker() {
        let text = with_error_details(
            "ValueError: boom",
            "Traceback\n  File x\nValueError: boom\n",
        );
        let (message, details) = split_error_details(&text);
        assert_eq!(message, "ValueError: boom");
        assert_eq!(details, Some("Traceback\n  File x\nValueError: boom"));
        assert_eq!(error_message(&text), "ValueError: boom");
    }

    #[test]
    fn a_text_with_no_details_is_all_message() {
        assert_eq!(split_error_details("plain"), ("plain", None));
        assert_eq!(with_error_details("plain", "  \n"), "plain");
    }

    #[test]
    fn long_details_keep_their_end_and_stay_under_the_cap() {
        let long = format!("{}END", "é".repeat(MAX_ERROR_DETAILS_BYTES));
        let bound = bound_error_details(&long);
        assert!(bound.starts_with("[first "));
        assert!(bound.ends_with("END"));
        let kept = bound.split_once('\n').unwrap().1;
        assert!(kept.len() <= MAX_ERROR_DETAILS_BYTES);
        // A wrapper around the failure keeps the split working.
        let wrapped = format!("Task execution failed: {}", with_error_details("m", &long));
        let (message, details) = split_error_details(&wrapped);
        assert_eq!(message, "Task execution failed: m");
        assert!(details.unwrap().ends_with("END"));
    }
}
