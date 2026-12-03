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

//! The rules of the members that need no S3: keys under the prefix, the file
//! of a large object, the presign expiry, the listing caps and the cursor of
//! `new_objects`.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use cloacina_constructor_contract::ConstructorError;
use serde_json::Value;

/// The largest object that `get_object` puts in the context. A larger object
/// goes to a file (the large-result rule, COLLIERY-I-0696 decision 6).
pub const INLINE_MAX_BYTES: u64 = 1 << 20;

/// The longest expiry of a presigned URL that S3 accepts: 7 days.
pub const PRESIGN_MAX_SECS: u64 = 7 * 24 * 60 * 60;

/// The most keys that one S3 list call gives.
pub const LIST_PAGE_MAX: u64 = 1000;

fn err(msg: impl Into<String>) -> ConstructorError {
    ConstructorError::msg(msg.into())
}

/// The key of a run: the config when it is set, else the param from the
/// context. A key set in the config is not changed by a key that an earlier
/// task put in the context.
pub fn pick_key(param: Option<&str>, config: &str, what: &str) -> Result<String, ConstructorError> {
    if !config.is_empty() {
        return Ok(config.to_string());
    }
    match param {
        Some(k) if !k.is_empty() => Ok(k.to_string()),
        _ => Err(err(format!(
            "no key: the config key is empty and the context has no `{what}`"
        ))),
    }
}

/// The S3 key of `key` under `prefix`. The prefix is put in front as it is:
/// `data/` and `a.txt` give `data/a.txt`.
pub fn full_key(prefix: &str, key: &str) -> Result<String, ConstructorError> {
    if key.is_empty() {
        return Err(err("the key is empty"));
    }
    Ok(format!("{prefix}{key}"))
}

/// The key relative to `prefix`, as the members give it in the context.
pub fn relative_key<'a>(prefix: &str, full: &'a str) -> &'a str {
    full.strip_prefix(prefix).unwrap_or(full)
}

/// The file that `get_object` writes a large object to: the relative key
/// under `output_dir`. A key with an empty, `.` or `..` part, or a key that
/// starts with `/`, is refused, so the file stays under `output_dir`.
pub fn file_for_key(output_dir: &str, key: &str) -> Result<PathBuf, ConstructorError> {
    if output_dir.is_empty() {
        return Err(err(format!(
            "the object is larger than {INLINE_MAX_BYTES} bytes and `output_dir` is empty; \
             set `output_dir` to write it to a file"
        )));
    }
    let bad = || {
        err(format!(
            "key `{key}` cannot be a file name under `output_dir`: \
             it has an empty, `.` or `..` part"
        ))
    };
    if key.is_empty() || key.starts_with('/') || key.split('/').any(|p| p.is_empty()) {
        return Err(bad());
    }
    let rel = Path::new(key);
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(bad());
    }
    Ok(Path::new(output_dir).join(rel))
}

/// The presign expiry: from 1 s to 7 days.
pub fn presign_expiry(expires_secs: u64) -> Result<Duration, ConstructorError> {
    if expires_secs == 0 || expires_secs > PRESIGN_MAX_SECS {
        return Err(err(format!(
            "expires_secs is {expires_secs}; it must be from 1 to {PRESIGN_MAX_SECS} (7 days)"
        )));
    }
    Ok(Duration::from_secs(expires_secs))
}

/// The cap of `list`: at least 1.
pub fn list_cap(max_keys: u64) -> Result<u64, ConstructorError> {
    if max_keys == 0 {
        return Err(err("max_keys must be 1 or more"));
    }
    Ok(max_keys)
}

/// The error of a listing with more keys than the cap.
pub fn over_cap(max_keys: u64) -> ConstructorError {
    err(format!(
        "the listing has more than max_keys ({max_keys}) keys; \
         use a longer prefix or raise max_keys"
    ))
}

/// The keys one `new_objects` fire takes: from 1 to 1000 (one S3 page).
pub fn trigger_page(max_keys: u64) -> Result<i32, ConstructorError> {
    if max_keys == 0 || max_keys > LIST_PAGE_MAX {
        return Err(err(format!(
            "max_keys is {max_keys}; it must be from 1 to {LIST_PAGE_MAX}"
        )));
    }
    Ok(max_keys as i32)
}

/// Where one poll of `new_objects` starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewObjectsStart {
    /// The first poll with `start_after` empty and `fire_on_existing` off:
    /// store the newest key under the prefix as the cursor and do not fire.
    Baseline,
    /// Fire on the keys after this S3 key. `None`: from the first key.
    After(Option<String>),
}

/// Where `new_objects` starts: after the `last_key` of the cursor, else after
/// `start_after` under the prefix. With neither, the first poll records the
/// newest key and does not fire, unless `fire_on_existing` is on: then it
/// fires on the keys already there. An empty `last_key` (the baseline of an
/// empty prefix) lists from the first key.
pub fn new_objects_start(
    cursor: Option<&Value>,
    prefix: &str,
    start_after: &str,
    fire_on_existing: bool,
) -> Result<NewObjectsStart, ConstructorError> {
    if let Some(c) = cursor {
        return match c.get("last_key") {
            Some(Value::String(k)) if k.is_empty() => Ok(NewObjectsStart::After(None)),
            Some(Value::String(k)) => Ok(NewObjectsStart::After(Some(k.clone()))),
            _ => Err(err(format!(
                "the cursor {c} has no string `last_key`; clear the cursor of this trigger"
            ))),
        };
    }
    if !start_after.is_empty() {
        Ok(NewObjectsStart::After(Some(format!(
            "{prefix}{start_after}"
        ))))
    } else if fire_on_existing {
        Ok(NewObjectsStart::After(None))
    } else {
        Ok(NewObjectsStart::Baseline)
    }
}

/// The cursor after a fire on keys whose last S3 key is `last_key`.
pub fn cursor_after(last_key: &str) -> Value {
    serde_json::json!({ "last_key": last_key })
}

/// The `copy_source` of a copy: `bucket/key`, with the key percent-encoded
/// as S3 needs. `/` stays, as a separator.
pub fn copy_source(bucket: &str, key: &str) -> String {
    let mut out = String::with_capacity(bucket.len() + key.len() + 1);
    out.push_str(bucket);
    out.push('/');
    for b in key.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The body of a small object in the context: `body` with the text when it
/// is UTF-8, else `body_base64`.
pub fn inline_body(bytes: &[u8]) -> (&'static str, Value) {
    match std::str::from_utf8(bytes) {
        Ok(text) => ("body", Value::String(text.to_string())),
        Err(_) => (
            "body_base64",
            Value::String(aws_smithy_types::base64::encode(bytes)),
        ),
    }
}

/// What `put_object` writes: a body or a file.
#[derive(Debug, PartialEq)]
pub enum PutSource {
    Body(Vec<u8>),
    File(PathBuf),
}

/// Picks the source of `put_object`: `body` or `file_path` from the context.
/// Both, or neither, is an error.
pub fn put_source(
    body: Option<&Value>,
    file_path: Option<&str>,
) -> Result<PutSource, ConstructorError> {
    match (body, file_path) {
        (Some(_), Some(_)) => Err(err(
            "the context has both `body` and `file_path`; give one of them",
        )),
        (Some(Value::String(s)), None) => Ok(PutSource::Body(s.as_bytes().to_vec())),
        (Some(other), None) => Ok(PutSource::Body(
            serde_json::to_vec(other).map_err(|e| err(e.to_string()))?,
        )),
        (None, Some(p)) if !p.is_empty() => Ok(PutSource::File(PathBuf::from(p))),
        _ => Err(err(
            "the context has no `body` and no `file_path`; give one of them",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_config_key_wins_and_the_context_fills_an_empty_one() {
        assert_eq!(pick_key(Some("p.txt"), "c.txt", "key").unwrap(), "c.txt");
        assert_eq!(pick_key(Some("p.txt"), "", "key").unwrap(), "p.txt");
        assert_eq!(pick_key(None, "c.txt", "key").unwrap(), "c.txt");
        let e = pick_key(Some(""), "", "object_key")
            .unwrap_err()
            .to_string();
        assert!(e.contains("no `object_key`"), "{e}");
    }

    #[test]
    fn keys_go_under_the_prefix_and_come_back_relative() {
        assert_eq!(full_key("data/", "a.txt").unwrap(), "data/a.txt");
        assert_eq!(full_key("", "a.txt").unwrap(), "a.txt");
        assert!(full_key("data/", "").is_err());
        assert_eq!(relative_key("data/", "data/a.txt"), "a.txt");
        assert_eq!(relative_key("", "data/a.txt"), "data/a.txt");
        assert_eq!(relative_key("other/", "data/a.txt"), "data/a.txt");
    }

    #[test]
    fn a_large_object_goes_to_a_file_under_output_dir() {
        assert_eq!(
            file_for_key("/tmp/out", "2026/12/a.csv").unwrap(),
            PathBuf::from("/tmp/out/2026/12/a.csv")
        );
        let e = file_for_key("", "a.csv").unwrap_err().to_string();
        assert!(e.contains("output_dir"), "{e}");
        for bad in ["../a", "a/../../b", "/etc/passwd", "a//b", "./a", "a/"] {
            assert!(
                file_for_key("/tmp/out", bad).is_err(),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn the_presign_expiry_is_from_one_second_to_seven_days() {
        assert_eq!(presign_expiry(1).unwrap(), Duration::from_secs(1));
        assert_eq!(
            presign_expiry(604_800).unwrap(),
            Duration::from_secs(604_800)
        );
        assert!(presign_expiry(0).is_err());
        let e = presign_expiry(604_801).unwrap_err().to_string();
        assert!(e.contains("7 days"), "{e}");
    }

    #[test]
    fn the_caps_are_checked() {
        assert!(list_cap(0).is_err());
        assert_eq!(list_cap(5000).unwrap(), 5000);
        assert!(over_cap(3).to_string().contains("max_keys (3)"));
        assert_eq!(trigger_page(1000).unwrap(), 1000);
        assert!(trigger_page(0).is_err());
        assert!(trigger_page(1001).is_err());
    }

    #[test]
    fn the_cursor_wins_over_start_after() {
        let c = json!({ "last_key": "in/2026-12-02/b" });
        for fire_on_existing in [false, true] {
            assert_eq!(
                new_objects_start(Some(&c), "in/", "2026-12-01/", fire_on_existing).unwrap(),
                NewObjectsStart::After(Some("in/2026-12-02/b".to_string()))
            );
            assert_eq!(
                new_objects_start(None, "in/", "2026-12-01/", fire_on_existing).unwrap(),
                NewObjectsStart::After(Some("in/2026-12-01/".to_string()))
            );
        }
        assert!(new_objects_start(Some(&json!({ "last": 3 })), "in/", "", false).is_err());
        assert_eq!(cursor_after("in/x"), json!({ "last_key": "in/x" }));
    }

    #[test]
    fn the_first_poll_skips_the_keys_already_there_by_default() {
        assert_eq!(
            new_objects_start(None, "in/", "", false).unwrap(),
            NewObjectsStart::Baseline
        );
    }

    #[test]
    fn the_first_poll_fires_on_the_keys_already_there_with_fire_on_existing() {
        assert_eq!(
            new_objects_start(None, "in/", "", true).unwrap(),
            NewObjectsStart::After(None)
        );
    }

    #[test]
    fn an_empty_last_key_lists_from_the_first_key() {
        // The baseline of an empty prefix stores `""`: the next key fires.
        let c = cursor_after("");
        for fire_on_existing in [false, true] {
            assert_eq!(
                new_objects_start(Some(&c), "in/", "", fire_on_existing).unwrap(),
                NewObjectsStart::After(None)
            );
        }
    }

    #[test]
    fn copy_source_encodes_the_key() {
        assert_eq!(copy_source("b", "dir/a b+c.txt"), "b/dir/a%20b%2Bc.txt");
        assert_eq!(copy_source("b", "é"), "b/%C3%A9");
    }

    #[test]
    fn a_small_body_is_text_or_base64() {
        assert_eq!(inline_body(b"hi"), ("body", json!("hi")));
        assert_eq!(inline_body(&[0xff, 0x00]), ("body_base64", json!("/wA=")));
    }

    #[test]
    fn put_takes_one_source() {
        assert_eq!(
            put_source(Some(&json!("x")), None).unwrap(),
            PutSource::Body(b"x".to_vec())
        );
        assert_eq!(
            put_source(Some(&json!({"a": 1})), None).unwrap(),
            PutSource::Body(br#"{"a":1}"#.to_vec())
        );
        assert_eq!(
            put_source(None, Some("/tmp/f")).unwrap(),
            PutSource::File(PathBuf::from("/tmp/f"))
        );
        assert!(put_source(None, None).is_err());
        assert!(put_source(Some(&json!("x")), Some("/tmp/f")).is_err());
    }
}
