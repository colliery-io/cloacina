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

//! CLOACINA-T-1339: the S3 calls of the members against the AWS Emulator.
//!
//! Start the emulator and set its variables first:
//!
//! ```sh
//! angreal aws-emulator up
//! eval "$(angreal aws-emulator env)"
//! cargo test --test emulator
//! ```
//!
//! With no emulator, each test prints SKIP and passes; with
//! `CLOACINA_AWS_EMULATOR_REQUIRED` set, it fails.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use aws_sdk_s3::Client;
use cloacina_provider_s3::ops::{self, Body};
use cloacina_provider_s3::spec::{self, PutSource};

/// Why the tests cannot run, or `None` when the emulator answers.
fn skip_reason() -> Option<String> {
    let Ok(endpoint) = std::env::var("AWS_ENDPOINT_URL") else {
        return Some("AWS_ENDPOINT_URL is not set; run `angreal aws-emulator up`".into());
    };
    let authority = endpoint
        .split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or_default()
        .to_string();
    let Some(addr) = authority.to_socket_addrs().ok().and_then(|mut a| a.next()) else {
        return Some(format!("cannot read host and port of {endpoint}"));
    };
    if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_err() {
        return Some(format!("no emulator answers at {endpoint}"));
    }
    match std::env::var("SSL_CERT_FILE") {
        Ok(p) if std::path::Path::new(&p).exists() => None,
        _ => Some("SSL_CERT_FILE does not name the emulator's ca.pem".into()),
    }
}

/// A client for a new bucket, or `None` (after a SKIP line) with no emulator.
async fn setup(bucket: &str) -> Option<Client> {
    if let Some(why) = skip_reason() {
        if std::env::var_os("CLOACINA_AWS_EMULATOR_REQUIRED").is_some() {
            panic!("the AWS Emulator is required: {why}");
        }
        eprintln!("SKIP s3 emulator test: {why}");
        return None;
    }
    // The endpoint comes from AWS_ENDPOINT_URL through the default chain.
    let client = ops::new_client("", "").await;
    let _ = client.create_bucket().bucket(bucket).send().await;
    Some(client)
}

async fn put_text(client: &Client, bucket: &str, key: &str, text: &str) {
    ops::put_object(
        client,
        bucket,
        key,
        PutSource::Body(text.as_bytes().to_vec()),
        "text/plain",
    )
    .await
    .unwrap();
}

fn curl(args: &[&str]) -> (bool, String) {
    let ca = std::env::var("SSL_CERT_FILE").unwrap();
    let out = std::process::Command::new("curl")
        .args(["-sS", "--fail", "--cacert", &ca])
        .args(args)
        .output()
        .expect("run curl");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[tokio::test]
async fn get_object_puts_a_small_object_inline_and_a_large_one_in_a_file() {
    let bucket = "t1339-get";
    let Some(client) = setup(bucket).await else {
        return;
    };
    put_text(&client, bucket, "in/small.txt", "hello").await;
    let got = ops::get_object(&client, bucket, "in/small.txt", "small.txt", "")
        .await
        .unwrap();
    assert_eq!(got.size, 5);
    assert_eq!(got.content_type.as_deref(), Some("text/plain"));
    assert!(matches!(&got.body, Body::Inline(b) if b == b"hello"));

    let big = vec![b'x'; (spec::INLINE_MAX_BYTES + 10) as usize];
    ops::put_object(&client, bucket, "in/big/b.bin", PutSource::Body(big), "")
        .await
        .unwrap();
    let e = ops::get_object(&client, bucket, "in/big/b.bin", "big/b.bin", "")
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("output_dir"), "{e}");
    let dir = tempfile::TempDir::new().unwrap();
    let got = ops::get_object(
        &client,
        bucket,
        "in/big/b.bin",
        "big/b.bin",
        dir.path().to_str().unwrap(),
    )
    .await
    .unwrap();
    let Body::File(path) = got.body else {
        panic!("a large object must go to a file");
    };
    assert_eq!(path, dir.path().join("big/b.bin"));
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        spec::INLINE_MAX_BYTES + 10
    );
}

#[tokio::test]
async fn put_object_writes_a_file() {
    let bucket = "t1339-put";
    let Some(client) = setup(bucket).await else {
        return;
    };
    let dir = tempfile::TempDir::new().unwrap();
    let f = dir.path().join("f.csv");
    std::fs::write(&f, "a,b\n1,2\n").unwrap();
    let (etag, size) = ops::put_object(&client, bucket, "f.csv", PutSource::File(f), "text/csv")
        .await
        .unwrap();
    assert!(etag.is_some());
    assert_eq!(size, 8);
    let got = ops::get_object(&client, bucket, "f.csv", "f.csv", "")
        .await
        .unwrap();
    assert!(matches!(&got.body, Body::Inline(b) if b == b"a,b\n1,2\n"));
}

#[tokio::test]
async fn list_has_a_cap_and_fails_over_it() {
    let bucket = "t1339-list";
    let Some(client) = setup(bucket).await else {
        return;
    };
    for k in ["p/a", "p/b", "p/c", "q/z"] {
        put_text(&client, bucket, k, "x").await;
    }
    let all = ops::list(&client, bucket, "p/", None, 3, true)
        .await
        .unwrap();
    let keys: Vec<_> = all.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["p/a", "p/b", "p/c"]);
    let e = ops::list(&client, bucket, "p/", None, 2, true)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("max_keys (2)"), "{e}");
    // Without the fail flag (the trigger), the call stops at the cap.
    let two = ops::list(&client, bucket, "p/", None, 2, false)
        .await
        .unwrap();
    assert_eq!(two.len(), 2);
    // Pages: a cap of 1 still works page by page.
    let after = ops::list(&client, bucket, "p/", Some("p/a"), 10, true)
        .await
        .unwrap();
    let keys: Vec<_> = after.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["p/b", "p/c"]);
}

#[tokio::test]
async fn copy_and_delete_act_on_the_named_keys() {
    let bucket = "t1339-copy";
    let Some(client) = setup(bucket).await else {
        return;
    };
    put_text(&client, bucket, "src/a b.txt", "copied").await;
    ops::copy(&client, bucket, "src/a b.txt", bucket, "dst/a b.txt")
        .await
        .unwrap();
    let got = ops::get_object(&client, bucket, "dst/a b.txt", "a b.txt", "")
        .await
        .unwrap();
    assert!(matches!(&got.body, Body::Inline(b) if b == b"copied"));
    ops::delete(
        &client,
        bucket,
        &["src/a b.txt".into(), "dst/a b.txt".into(), "missing".into()],
    )
    .await
    .unwrap();
    let left = ops::list(&client, bucket, "", None, 10, true)
        .await
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn a_presigned_put_url_takes_an_upload_and_a_presigned_get_url_returns_it() {
    let bucket = "t1339-presign";
    let Some(client) = setup(bucket).await else {
        return;
    };
    let put = ops::presign(&client, bucket, "up/p.txt", true, Duration::from_secs(300))
        .await
        .unwrap();
    assert_eq!(put.method, "PUT");
    assert!(put.url.contains("X-Amz-Expires=300"), "{}", put.url);
    let (ok, _) = curl(&["-X", "PUT", "--data-binary", "presigned body", &put.url]);
    assert!(ok, "the presigned PUT failed");
    let get = ops::presign(&client, bucket, "up/p.txt", false, Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(get.method, "GET");
    let (ok, body) = curl(&[&get.url]);
    assert!(ok, "the presigned GET failed");
    assert_eq!(body, "presigned body");
}
