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

//! The S3 calls of the members. Each function takes a client, so a test can
//! give its own.
//!
//! The client comes from the SDK's default chain (COLLIERY-I-0697, A2): the
//! region, the credentials and the endpoint are found as the AWS SDK finds
//! them (environment, workload identity, profile, instance metadata). This
//! crate reads no credential variable itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use aws_sdk_s3::Client;
use aws_sdk_s3::presigning::PresigningConfig;
use aws_sdk_s3::primitives::ByteStream;
use aws_smithy_types::error::display::DisplayErrorContext;
use cloacina_constructor_contract::ConstructorError;
use tokio::io::AsyncWriteExt;

use crate::spec::{self, PutSource};

fn s3_error(what: &str, e: impl std::error::Error) -> ConstructorError {
    ConstructorError::msg(format!("s3 {what}: {}", DisplayErrorContext(e)))
}

fn io_error(what: &str, path: &Path, e: std::io::Error) -> ConstructorError {
    ConstructorError::msg(format!("{what} {}: {e}", path.display()))
}

/// A new client. `region` and `endpoint` empty: the default chain decides.
/// With an `endpoint`, the client uses path-style addressing, as most
/// S3-compatible stores need.
pub async fn new_client(region: &str, endpoint: &str) -> Client {
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
    if !region.is_empty() {
        loader = loader.region(aws_config::Region::new(region.to_string()));
    }
    if !endpoint.is_empty() {
        loader = loader.endpoint_url(endpoint);
    }
    let shared = loader.load().await;
    let mut conf = aws_sdk_s3::config::Builder::from(&shared);
    if !endpoint.is_empty() {
        conf = conf.force_path_style(true);
    }
    Client::from_conf(conf.build())
}

/// The client of a `region` and `endpoint`, made once for each tokio runtime
/// of the provider load. A client keeps connections that live on the runtime
/// that opened them. The host can stop that runtime, and the next call starts a
/// new one, so the runtime is a part of the key (CLOACINA-T-1407). The SDK caches and refreshes the credentials inside it, so a member does not
/// ask the chain (or STS, under workload identity) on each call.
pub async fn client(region: &str, endpoint: &str) -> Client {
    type Key = (tokio::runtime::Id, String, String);
    static CLIENTS: OnceLock<Mutex<HashMap<Key, Client>>> = OnceLock::new();
    let map = CLIENTS.get_or_init(Default::default);
    let runtime = tokio::runtime::Handle::current().id();
    let key = (runtime, region.to_string(), endpoint.to_string());
    if let Some(c) = map.lock().unwrap().get(&key) {
        return c.clone();
    }
    let c = new_client(region, endpoint).await;
    map.lock().unwrap().entry(key).or_insert(c).clone()
}

/// Where the body of a got object is.
#[derive(Debug)]
pub enum Body {
    Inline(Vec<u8>),
    File(PathBuf),
}

/// An object that `get_object` read.
#[derive(Debug)]
pub struct Got {
    pub size: u64,
    pub etag: Option<String>,
    pub content_type: Option<String>,
    pub body: Body,
}

/// Reads `key`. An object up to `INLINE_MAX_BYTES` comes back in memory; a
/// larger one is written, as it streams, to `relative_key` under
/// `output_dir`.
pub async fn get_object(
    client: &Client,
    bucket: &str,
    key: &str,
    relative_key: &str,
    output_dir: &str,
) -> Result<Got, ConstructorError> {
    let out = client
        .get_object()
        .bucket(bucket)
        .key(key)
        .send()
        .await
        .map_err(|e| s3_error(&format!("get_object {bucket}/{key}"), e))?;
    let size = out.content_length().unwrap_or(0).max(0) as u64;
    let etag = out.e_tag().map(str::to_string);
    let content_type = out.content_type().map(str::to_string);
    let mut stream = out.body;
    let body = if size <= spec::INLINE_MAX_BYTES {
        let bytes = stream
            .collect()
            .await
            .map_err(|e| s3_error(&format!("read {bucket}/{key}"), e))?;
        Body::Inline(bytes.into_bytes().to_vec())
    } else {
        let path = spec::file_for_key(output_dir, relative_key)?;
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|e| io_error("create", dir, e))?;
        }
        let mut file = tokio::fs::File::create(&path)
            .await
            .map_err(|e| io_error("create", &path, e))?;
        while let Some(chunk) = stream
            .try_next()
            .await
            .map_err(|e| s3_error(&format!("read {bucket}/{key}"), e))?
        {
            file.write_all(&chunk)
                .await
                .map_err(|e| io_error("write", &path, e))?;
        }
        file.flush()
            .await
            .map_err(|e| io_error("write", &path, e))?;
        Body::File(path)
    };
    Ok(Got {
        size,
        etag,
        content_type,
        body,
    })
}

/// Writes `source` to `key`. Gives the ETag and the size written.
pub async fn put_object(
    client: &Client,
    bucket: &str,
    key: &str,
    source: PutSource,
    content_type: &str,
) -> Result<(Option<String>, u64), ConstructorError> {
    let (body, size) = match source {
        PutSource::Body(bytes) => {
            let n = bytes.len() as u64;
            (ByteStream::from(bytes), n)
        }
        PutSource::File(path) => {
            let n = tokio::fs::metadata(&path)
                .await
                .map_err(|e| io_error("read", &path, e))?
                .len();
            let body = ByteStream::from_path(&path)
                .await
                .map_err(|e| ConstructorError::msg(format!("read {}: {e}", path.display())))?;
            (body, n)
        }
    };
    let mut req = client.put_object().bucket(bucket).key(key).body(body);
    if !content_type.is_empty() {
        req = req.content_type(content_type);
    }
    let out = req
        .send()
        .await
        .map_err(|e| s3_error(&format!("put_object {bucket}/{key}"), e))?;
    Ok((out.e_tag().map(str::to_string), size))
}

/// One listed object.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub key: String,
    pub size: u64,
}

/// Lists the keys under `prefix`, after `start_after` when given, in S3 key
/// order. Takes at most `max_keys`. With `fail_over_cap`, one more key fails
/// the call; else the call stops at `max_keys`.
pub async fn list(
    client: &Client,
    bucket: &str,
    prefix: &str,
    start_after: Option<&str>,
    max_keys: u64,
    fail_over_cap: bool,
) -> Result<Vec<Listed>, ConstructorError> {
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    loop {
        // Ask for one key more than the cap, to see that it is over.
        let want = (max_keys + 1 - out.len() as u64).min(spec::LIST_PAGE_MAX) as i32;
        let mut req = client
            .list_objects_v2()
            .bucket(bucket)
            .prefix(prefix)
            .max_keys(want);
        if let Some(t) = &token {
            req = req.continuation_token(t);
        } else if let Some(s) = start_after {
            req = req.start_after(s);
        }
        let page = req
            .send()
            .await
            .map_err(|e| s3_error(&format!("list_objects_v2 {bucket}/{prefix}"), e))?;
        for o in page.contents() {
            if out.len() as u64 == max_keys {
                if fail_over_cap {
                    return Err(spec::over_cap(max_keys));
                }
                return Ok(out);
            }
            out.push(Listed {
                key: o.key().unwrap_or_default().to_string(),
                size: o.size().unwrap_or(0).max(0) as u64,
            });
        }
        match page.next_continuation_token() {
            Some(t) if page.is_truncated() == Some(true) => token = Some(t.to_string()),
            _ => return Ok(out),
        }
    }
}

/// The last key under `prefix`, in S3 key order, or `None` when there is
/// none. S3 lists only forward, so this reads every page of the prefix.
pub async fn last_key(
    client: &Client,
    bucket: &str,
    prefix: &str,
) -> Result<Option<String>, ConstructorError> {
    let mut last = None;
    let mut token: Option<String> = None;
    loop {
        let mut req = client
            .list_objects_v2()
            .bucket(bucket)
            .prefix(prefix)
            .max_keys(spec::LIST_PAGE_MAX as i32);
        if let Some(t) = &token {
            req = req.continuation_token(t);
        }
        let page = req
            .send()
            .await
            .map_err(|e| s3_error(&format!("list_objects_v2 {bucket}/{prefix}"), e))?;
        if let Some(k) = page.contents().last().and_then(|o| o.key()) {
            last = Some(k.to_string());
        }
        match page.next_continuation_token() {
            Some(t) if page.is_truncated() == Some(true) => token = Some(t.to_string()),
            _ => return Ok(last),
        }
    }
}

/// What one poll of `new_objects` found.
#[derive(Debug, Clone, PartialEq)]
pub struct Polled {
    /// The keys to fire on, in key order. Empty: do not fire.
    pub keys: Vec<Listed>,
    /// The cursor to store, or `None` to keep the stored one.
    pub cursor: Option<serde_json::Value>,
}

/// One poll of `new_objects` from `start`. A baseline stores the newest key
/// under `prefix` (`""` when there is none) and fires on nothing; else the
/// poll takes at most `page` keys after the start.
pub async fn poll_new_objects(
    client: &Client,
    bucket: &str,
    prefix: &str,
    start: &spec::NewObjectsStart,
    page: u64,
) -> Result<Polled, ConstructorError> {
    match start {
        spec::NewObjectsStart::Baseline => {
            let last = last_key(client, bucket, prefix).await?;
            Ok(Polled {
                keys: Vec::new(),
                cursor: Some(spec::cursor_after(last.as_deref().unwrap_or(""))),
            })
        }
        spec::NewObjectsStart::After(after) => {
            let keys = list(client, bucket, prefix, after.as_deref(), page, false).await?;
            let cursor = keys.last().map(|l| spec::cursor_after(&l.key));
            Ok(Polled { keys, cursor })
        }
    }
}

/// Copies `source_bucket/source_key` to `dest_bucket/dest_key`. Gives the
/// ETag of the copy.
pub async fn copy(
    client: &Client,
    source_bucket: &str,
    source_key: &str,
    dest_bucket: &str,
    dest_key: &str,
) -> Result<Option<String>, ConstructorError> {
    let out = client
        .copy_object()
        .copy_source(spec::copy_source(source_bucket, source_key))
        .bucket(dest_bucket)
        .key(dest_key)
        .send()
        .await
        .map_err(|e| {
            s3_error(
                &format!("copy_object {source_bucket}/{source_key} to {dest_bucket}/{dest_key}"),
                e,
            )
        })?;
    Ok(out
        .copy_object_result()
        .and_then(|r| r.e_tag())
        .map(str::to_string))
}

/// Deletes each key, one call per key. S3 answers a delete of a missing key
/// with success.
pub async fn delete(
    client: &Client,
    bucket: &str,
    keys: &[String],
) -> Result<(), ConstructorError> {
    for key in keys {
        client
            .delete_object()
            .bucket(bucket)
            .key(key)
            .send()
            .await
            .map_err(|e| s3_error(&format!("delete_object {bucket}/{key}"), e))?;
    }
    Ok(())
}

/// A presigned request.
#[derive(Debug)]
pub struct Presigned {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub expires_at: SystemTime,
}

/// Makes a presigned GET (`put == false`) or PUT URL for `key`.
pub async fn presign(
    client: &Client,
    bucket: &str,
    key: &str,
    put: bool,
    expires_in: Duration,
) -> Result<Presigned, ConstructorError> {
    let config = PresigningConfig::expires_in(expires_in)
        .map_err(|e| ConstructorError::msg(format!("presign: {e}")))?;
    let start = config.start_time();
    let req = if put {
        client
            .put_object()
            .bucket(bucket)
            .key(key)
            .presigned(config)
            .await
            .map_err(|e| s3_error(&format!("presign put {bucket}/{key}"), e))?
    } else {
        client
            .get_object()
            .bucket(bucket)
            .key(key)
            .presigned(config)
            .await
            .map_err(|e| s3_error(&format!("presign get {bucket}/{key}"), e))?
    };
    Ok(Presigned {
        url: req.uri().to_string(),
        method: req.method().to_string(),
        headers: req
            .headers()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        expires_at: start + expires_in,
    })
}

/// A time as RFC 3339 text in UTC, for the context.
pub fn rfc3339(t: SystemTime) -> String {
    aws_smithy_types::DateTime::from(t)
        .fmt(aws_smithy_types::date_time::Format::DateTime)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1407: a client keeps connections that live on the runtime
    /// that opened them, so each runtime gets its own client.
    #[test]
    fn each_runtime_gets_its_own_client() {
        fn on_a_new_runtime() -> (Client, Client) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            // Makes clients only: no call goes to this endpoint.
            let make = || client("us-east-1", "https://192.0.2.10:1407");
            rt.block_on(async { (make().await, make().await) })
        }
        // The clones of one client share their config.
        let (a1, a2) = on_a_new_runtime();
        assert!(
            std::ptr::eq(a1.config(), a2.config()),
            "one client for one runtime"
        );
        let (b1, _) = on_a_new_runtime();
        assert!(
            !std::ptr::eq(a1.config(), b1.config()),
            "a new runtime gets a new client"
        );
    }
}
