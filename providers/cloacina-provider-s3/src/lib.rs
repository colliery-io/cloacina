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

//! `cloacina-provider-s3`: S3 members for cloacina workflows
//! (COLLIERY-I-0697, CLOACINA-T-1339).
//!
//! - `get_object` reads an object: a small one into the context, a large one
//!   to a file.
//! - `put_object` writes a body or a file to a key.
//! - `list` gives the keys under a prefix, up to a cap.
//! - `copy` and `delete` act on named keys.
//! - `presign_get` and `presign_put` make presigned URLs for a key.
//! - `new_objects` is a trigger: it fires on keys after its cursor.
//!
//! Each member has `region`, `bucket`, `prefix` and `endpoint` in its config.
//! Keys in params and in the context are relative to `prefix`. Credentials
//! come only from the AWS SDK's default chain; the crate reads no credential
//! variable. The provider is native: grants are advisory.

// The macros emit wasm-guest glue that the host build does not use.
#![allow(dead_code)]
// fidius's `#[plugin_interface]` emits a check-cfg that the lint flags.
#![allow(unexpected_cfgs)]

pub mod ops;
pub mod spec;

use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};
use serde_json::{Value, json};

/// Reads an object. Up to 1 MiB, the body goes in the context: `body` (text)
/// or `body_base64`. A larger object goes to the file `<output_dir>/<key>`,
/// and the context gets `file_path`.
///
/// Context out: `object_key`, `size`, `etag`, `content_type`, and `body`,
/// `body_base64` or `file_path`.
#[constructor(
    kind = task,
    name = "get_object",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Reads an S3 object into the context, or into a file when it is over 1 MiB.",
    author = "cloacina"
)]
pub struct GetObject {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket.
    #[config]
    bucket: String,
    /// Put in front of each key, for example `incoming/`. Can be empty.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The key, under `prefix`. Empty: the context gives `object_key`.
    #[config]
    key: String,
    /// The directory for an object over 1 MiB. Empty: a larger object fails.
    #[config]
    output_dir: String,
    /// The key of this run, when `key` is empty.
    #[param(optional)]
    object_key: Option<String>,
}

impl GetObject {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let rel = spec::pick_key(self.object_key.as_deref(), &self.key, "object_key")?;
        let full = spec::full_key(&self.prefix, &rel)?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let got = ops::get_object(&client, &self.bucket, &full, &rel, &self.output_dir).await?;
        self.set("object_key", rel);
        self.set("size", got.size);
        self.set("etag", got.etag);
        self.set("content_type", got.content_type);
        match got.body {
            ops::Body::Inline(bytes) => {
                let (name, value) = spec::inline_body(&bytes);
                self.set(name, value);
            }
            ops::Body::File(path) => self.set("file_path", path.display().to_string()),
        }
        Ok(())
    }
}

/// Writes the context's `body` (text, or other JSON as JSON text) or the file
/// at `file_path` to a key.
///
/// Context out: `object_key`, `size`, `etag`.
#[constructor(
    kind = task,
    name = "put_object",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Writes a body or a file to an S3 key.",
    author = "cloacina"
)]
pub struct PutObject {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket.
    #[config]
    bucket: String,
    /// Put in front of each key. Can be empty.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The key, under `prefix`. Empty: the context gives `object_key`.
    #[config]
    key: String,
    /// The `Content-Type` of the object. Empty: none is sent.
    #[config]
    content_type: String,
    /// The key of this run, when `key` is empty.
    #[param(optional)]
    object_key: Option<String>,
    /// The body to write.
    #[param(optional)]
    body: Option<Value>,
    /// A file to write, in place of `body`.
    #[param(optional)]
    file_path: Option<String>,
}

impl PutObject {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let rel = spec::pick_key(self.object_key.as_deref(), &self.key, "object_key")?;
        let full = spec::full_key(&self.prefix, &rel)?;
        let source = spec::put_source(self.body.as_ref(), self.file_path.as_deref())?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let (etag, size) =
            ops::put_object(&client, &self.bucket, &full, source, &self.content_type).await?;
        self.set("object_key", rel);
        self.set("size", size);
        self.set("etag", etag);
        Ok(())
    }
}

/// Lists the keys under `prefix` (and `list_prefix` from the context, under
/// it). More than `max_keys` keys fails the task.
///
/// Context out: `keys` (relative to `prefix`), `key_count`.
#[constructor(
    kind = task,
    name = "list",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Lists the S3 keys under a prefix, up to a cap.",
    author = "cloacina"
)]
pub struct List {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket.
    #[config]
    bucket: String,
    /// The prefix to list. Can be empty: the whole bucket.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The most keys the task takes; one more fails the task.
    #[config]
    max_keys: u64,
    /// A longer prefix for this run, under `prefix`.
    #[param(optional)]
    list_prefix: Option<String>,
}

impl List {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let cap = spec::list_cap(self.max_keys)?;
        let prefix = format!(
            "{}{}",
            self.prefix,
            self.list_prefix.as_deref().unwrap_or_default()
        );
        let client = ops::client(&self.region, &self.endpoint).await;
        let listed = ops::list(&client, &self.bucket, &prefix, None, cap, true).await?;
        let keys: Vec<&str> = listed
            .iter()
            .map(|o| spec::relative_key(&self.prefix, &o.key))
            .collect();
        self.set("key_count", keys.len() as u64);
        self.set("keys", keys);
        Ok(())
    }
}

/// Copies one object to another key, in the same bucket or in `dest_bucket`.
///
/// Context out: `source_key`, `dest_key`, `dest_bucket`, `etag`.
#[constructor(
    kind = task,
    name = "copy",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Copies an S3 object to another key.",
    author = "cloacina"
)]
pub struct CopyObject {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket of the source.
    #[config]
    bucket: String,
    /// Put in front of the source key and the destination key. Can be empty.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The source key. Empty: the context gives `from_key`.
    #[config]
    source_key: String,
    /// The destination key. Empty: the context gives `to_key`.
    #[config]
    dest_key: String,
    /// The destination bucket. Empty: `bucket`.
    #[config]
    dest_bucket: String,
    /// The source key of this run, when `source_key` is empty.
    #[param(optional)]
    from_key: Option<String>,
    /// The destination key of this run, when `dest_key` is empty.
    #[param(optional)]
    to_key: Option<String>,
}

impl CopyObject {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let src = spec::pick_key(self.from_key.as_deref(), &self.source_key, "from_key")?;
        let dst = spec::pick_key(self.to_key.as_deref(), &self.dest_key, "to_key")?;
        let dest_bucket = if self.dest_bucket.is_empty() {
            self.bucket.as_str()
        } else {
            self.dest_bucket.as_str()
        };
        let client = ops::client(&self.region, &self.endpoint).await;
        let etag = ops::copy(
            &client,
            &self.bucket,
            &spec::full_key(&self.prefix, &src)?,
            dest_bucket,
            &spec::full_key(&self.prefix, &dst)?,
        )
        .await?;
        self.set("source_key", src);
        self.set("dest_key", dst);
        self.set("dest_bucket", dest_bucket);
        self.set("etag", etag);
        Ok(())
    }
}

/// Deletes the named keys: `key` from the config, else `object_keys` (an
/// array) or `object_key` from the context. A missing key is not an error (S3
/// answers it with success).
///
/// Context out: `deleted` (the keys), `deleted_count`.
#[constructor(
    kind = task,
    name = "delete",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Deletes S3 keys.",
    author = "cloacina"
)]
pub struct Delete {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket.
    #[config]
    bucket: String,
    /// Put in front of each key. Can be empty.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The key to delete. Empty: the context gives the keys.
    #[config]
    key: String,
    /// The keys of this run.
    #[param(optional)]
    object_keys: Option<Vec<String>>,
    /// The key of this run.
    #[param(optional)]
    object_key: Option<String>,
}

impl Delete {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let keys = match &self.object_keys {
            Some(keys) if self.key.is_empty() && !keys.is_empty() => keys.clone(),
            _ => vec![spec::pick_key(
                self.object_key.as_deref(),
                &self.key,
                "object_key",
            )?],
        };
        let full: Vec<String> = keys
            .iter()
            .map(|k| spec::full_key(&self.prefix, k))
            .collect::<Result<_, _>>()?;
        let client = ops::client(&self.region, &self.endpoint).await;
        ops::delete(&client, &self.bucket, &full).await?;
        self.set("deleted_count", keys.len() as u64);
        self.set("deleted", keys);
        Ok(())
    }
}

/// Where a presign member signs: its region, endpoint, bucket and prefix.
struct Place<'a> {
    region: &'a str,
    endpoint: &'a str,
    bucket: &'a str,
    prefix: &'a str,
}

async fn presign_member(
    place: Place<'_>,
    key: &str,
    param: Option<&str>,
    expires_secs: u64,
    put: bool,
) -> Result<(String, ops::Presigned), ConstructorError> {
    let expires = spec::presign_expiry(expires_secs)?;
    let rel = spec::pick_key(param, key, "object_key")?;
    let full = spec::full_key(place.prefix, &rel)?;
    let client = ops::client(place.region, place.endpoint).await;
    let p = ops::presign(&client, place.bucket, &full, put, expires).await?;
    Ok((rel, p))
}

fn set_presigned<T: PresignOut>(m: &T, rel: String, p: ops::Presigned) {
    let headers: serde_json::Map<String, Value> = p
        .headers
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    m.out("object_key", json!(rel));
    m.out("url", json!(p.url));
    m.out("method", json!(p.method));
    m.out("headers", Value::Object(headers));
    m.out("expires_at", json!(ops::rfc3339(p.expires_at)));
}

/// The `set` of the two presign members, for `set_presigned`.
trait PresignOut {
    fn out(&self, key: &str, value: Value);
}

/// Makes a presigned URL that reads a key with a plain HTTP GET.
///
/// Context out: `url`, `method`, `headers`, `expires_at`, `object_key`.
/// Under role credentials (workload identity), the URL stops working when
/// the role session ends, even before `expires_at`.
#[constructor(
    kind = task,
    name = "presign_get",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Makes a presigned GET URL for an S3 key.",
    author = "cloacina"
)]
pub struct PresignGet {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket.
    #[config]
    bucket: String,
    /// Put in front of each key. Can be empty.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The key. Empty: the context gives `object_key`.
    #[config]
    key: String,
    /// The life of the URL in seconds: from 1 to 604800 (7 days).
    #[config]
    expires_secs: u64,
    /// The key of this run, when `key` is empty.
    #[param(optional)]
    object_key: Option<String>,
}

impl PresignOut for PresignGet {
    fn out(&self, key: &str, value: Value) {
        self.set(key, value);
    }
}

impl PresignGet {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let (rel, p) = presign_member(
            Place {
                region: &self.region,
                endpoint: &self.endpoint,
                bucket: &self.bucket,
                prefix: &self.prefix,
            },
            &self.key,
            self.object_key.as_deref(),
            self.expires_secs,
            false,
        )
        .await?;
        set_presigned(self, rel, p);
        Ok(())
    }
}

/// Makes a presigned URL that writes a key with a plain HTTP PUT.
///
/// Context out: `url`, `method`, `headers`, `expires_at`, `object_key`.
/// Under role credentials (workload identity), the URL stops working when
/// the role session ends, even before `expires_at`.
#[constructor(
    kind = task,
    name = "presign_put",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Makes a presigned PUT URL for an S3 key.",
    author = "cloacina"
)]
pub struct PresignPut {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket.
    #[config]
    bucket: String,
    /// Put in front of each key. Can be empty.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// The key. Empty: the context gives `object_key`.
    #[config]
    key: String,
    /// The life of the URL in seconds: from 1 to 604800 (7 days).
    #[config]
    expires_secs: u64,
    /// The key of this run, when `key` is empty.
    #[param(optional)]
    object_key: Option<String>,
}

impl PresignOut for PresignPut {
    fn out(&self, key: &str, value: Value) {
        self.set(key, value);
    }
}

impl PresignPut {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let (rel, p) = presign_member(
            Place {
                region: &self.region,
                endpoint: &self.endpoint,
                bucket: &self.bucket,
                prefix: &self.prefix,
            },
            &self.key,
            self.object_key.as_deref(),
            self.expires_secs,
            true,
        )
        .await?;
        set_presigned(self, rel, p);
        Ok(())
    }
}

/// Fires on the keys under `prefix` that sort after its cursor. The cursor
/// keeps the last S3 key that fired: `{"last_key": "<prefix><key>"}`.
///
/// - No cursor and `start_after` empty (the first poll): the keys already
///   under `prefix` do not fire. The trigger stores the newest of them as
///   its cursor; only keys after it fire. With `fire_on_existing` on, the
///   keys already there fire instead.
/// - No cursor and `start_after` set: keys after `<prefix><start_after>`
///   fire, whatever `fire_on_existing` is.
/// - One fire takes at most `max_keys` keys (1 to 1000), in key order; the
///   rest fire on the next polls.
///
/// S3 lists keys in byte order, so the trigger sees a key only when it sorts
/// after the cursor. Name keys so that a new key sorts after the old ones,
/// for example with a UTC date and time first: `2026-12-03T10:15:00Z-a.csv`.
///
/// The fire context gets `keys` (relative to `prefix`), `key_count` and
/// `bucket`.
#[constructor(
    kind = trigger,
    name = "new_objects",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Fires on S3 keys that sort after the last key it saw.",
    author = "cloacina"
)]
pub struct NewObjects {
    /// The AWS region. Empty: the default chain gives it.
    #[config]
    region: String,
    /// The bucket.
    #[config]
    bucket: String,
    /// The prefix to watch. Can be empty: the whole bucket.
    #[config]
    prefix: String,
    /// An endpoint URL for an S3-compatible store. Empty: AWS (or `AWS_ENDPOINT_URL`).
    #[config]
    endpoint: String,
    /// With no cursor, start after this key (under `prefix`). Empty: from the start.
    #[config]
    start_after: String,
    /// With no cursor and `start_after` empty: `true` fires on the keys
    /// already under `prefix`; `false` skips them and fires only on new keys.
    #[config(default = false)]
    fire_on_existing: bool,
    /// The most keys one fire takes: 1 to 1000.
    #[config]
    max_keys: u64,
}

impl NewObjects {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        let page = spec::trigger_page(self.max_keys)?;
        let cursor = self.cursor();
        let start = spec::new_objects_start(
            cursor.as_ref(),
            &self.prefix,
            &self.start_after,
            self.fire_on_existing,
        )?;
        let client = ops::client(&self.region, &self.endpoint).await;
        let polled =
            ops::poll_new_objects(&client, &self.bucket, &self.prefix, &start, page as u64).await?;
        if let Some(c) = polled.cursor {
            self.set_cursor(c);
        }
        if polled.keys.is_empty() {
            return Ok(false);
        }
        let keys: Vec<&str> = polled
            .keys
            .iter()
            .map(|o| spec::relative_key(&self.prefix, &o.key))
            .collect();
        self.set("key_count", keys.len() as u64);
        self.set("keys", keys);
        self.set("bucket", self.bucket.as_str());
        Ok(true)
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [
        GetObject, PutObject, List, CopyObject, Delete, PresignGet, PresignPut
    ],
    trigger = [NewObjects],
);
