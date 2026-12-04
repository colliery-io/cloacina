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

//! The certify harness and Rust consumer fixture of `cloacina-provider-s3`
//! (CLOACINA-T-1339).
//!
//! 1. Package the provider as a native provider and stage it.
//! 2. Make the bucket `certify-s3` on the AWS Emulator.
//! 3. `objects`: `put_object` writes a body, `get_object` reads it back,
//!    `copy` copies it, `list` lists both keys, `delete` deletes the copy.
//! 4. `big`: `put_object` writes a 2 MiB file; `get_object` writes it to a
//!    file under `output_dir` and puts the path in the context.
//! 5. `presign`: `presign_put` makes a URL that takes an upload with plain
//!    HTTP; `presign_get` makes a URL that gives it back.
//! 6. `NewFiles` (`new_objects`) fires `on_new_files` on each new key under
//!    `inbox/`. A key there before the first poll does not fire
//!    (`fire_on_existing` left out, so false: CLOACINA-T-1364). The runner stops and a new runner starts
//!    on the same database; the next fire has only the key added after the
//!    restart.
//!
//! Needs the AWS Emulator and its variables:
//! `angreal aws-emulator up` and `eval "$(angreal aws-emulator env)"`.
//! The credentials come from the SDK's default chain (here the variables of
//! the emulator). Exit 0 earns the compat claim.

// `#[workflow]` emits `cfg(feature = "packaged")` arms; this crate has none.
#![allow(unexpected_cfgs)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cloacina::models::schedule::NewSchedule;
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, WorkflowExecutor, WorkflowStatus, task, trigger, workflow};
use serde_json::{Value, json};

const PROVIDER: &str = "cloacina-provider-s3";
const BUCKET: &str = "certify-s3";
/// The `output_dir` of the `big` workflow (a literal in its config).
const DATA_DIR: &str = "/tmp/cloacina-certify-s3";
const BIG: u64 = 2 << 20;

/// Each `on_new_files` run's keys, in order.
static NEW_FILE_FIRES: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("CERTIFY FAILED: {msg}");
    std::process::exit(1);
}

/// Sends one request with curl and the emulator's CA. Gives the body.
fn curl(args: &[&str]) -> Result<String, String> {
    let ca = std::env::var("SSL_CERT_FILE").unwrap_or_default();
    let out = std::process::Command::new("curl")
        .args(["-sS", "--fail", "--cacert", &ca])
        .args(args)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[workflow(name = "objects", description = "put, get, copy, list and delete")]
pub mod objects {
    use super::*;

    #[task(id = "seed", dependencies = [])]
    pub async fn seed(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert("body", json!("hello from certify"))?;
        Ok(())
    }

    constructor!(
        id = "put_hello",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "put_object",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            key = "hello.txt", content_type = "text/plain"
        },
        dependencies = ["seed"],
    );

    /// Clear the body that `put_hello` took, so the next check sees what
    /// `get_object` puts.
    #[task(id = "clear_body", dependencies = ["put_hello"])]
    pub async fn clear_body(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("body", Value::Null)?;
        context.insert("put_etag", context.get("etag").cloned().unwrap_or_default())?;
        Ok(())
    }

    constructor!(
        id = "get_hello",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "get_object",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            key = "hello.txt", output_dir = ""
        },
        dependencies = ["clear_body"],
    );

    constructor!(
        id = "copy_hello",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "copy",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            source_key = "hello.txt", dest_key = "copies/hello.txt", dest_bucket = ""
        },
        dependencies = ["get_hello"],
    );

    constructor!(
        id = "list_both",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "list",
        runtime = "native",
        config = { region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "", max_keys = 10 },
        dependencies = ["copy_hello"],
    );

    #[task(id = "keep_listing", dependencies = ["list_both"])]
    pub async fn keep_listing(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert(
            "listed_before_delete",
            context.get("keys").cloned().unwrap_or_default(),
        )?;
        Ok(())
    }

    constructor!(
        id = "delete_copy",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "delete",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            key = "copies/hello.txt"
        },
        dependencies = ["keep_listing"],
    );

    constructor!(
        id = "list_after",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "list",
        runtime = "native",
        config = { region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "", max_keys = 10 },
        dependencies = ["delete_copy"],
    );
}

#[workflow(name = "big", description = "A 2 MiB object goes to a file")]
pub mod big {
    constructor!(
        id = "put_big",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "put_object",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            key = "big/blob.bin", content_type = ""
        },
    );

    constructor!(
        id = "get_big",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "get_object",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            key = "big/blob.bin", output_dir = "/tmp/cloacina-certify-s3"
        },
        dependencies = ["put_big"],
    );
}

#[workflow(name = "presign", description = "Presigned PUT and GET URLs")]
pub mod presign {
    use super::*;

    constructor!(
        id = "presign_upload",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "presign_put",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            key = "shared/report.txt", expires_secs = 300
        },
    );

    /// A client with no AWS credentials uploads through the URL.
    #[task(id = "upload", dependencies = ["presign_upload"])]
    pub async fn upload(context: &mut Context<Value>) -> Result<(), TaskError> {
        let url = context
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        curl(&[
            "-X",
            "PUT",
            "--data-binary",
            "uploaded with a presigned URL",
            url,
        ])
        .map_err(|e| TaskError::ValidationFailed {
            message: format!("upload: {e}"),
        })?;
        context.insert(
            "put_expires_at",
            context.get("expires_at").cloned().unwrap_or_default(),
        )?;
        Ok(())
    }

    constructor!(
        id = "presign_download",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "presign_get",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "certify/", endpoint = "",
            key = "shared/report.txt", expires_secs = 60
        },
        dependencies = ["upload"],
    );

    #[task(id = "download", dependencies = ["presign_download"])]
    pub async fn download(context: &mut Context<Value>) -> Result<(), TaskError> {
        let url = context
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let body = curl(&[url]).map_err(|e| TaskError::ValidationFailed {
            message: format!("download: {e}"),
        })?;
        context.insert("downloaded", json!(body))?;
        Ok(())
    }
}

#[workflow(
    name = "drop_file",
    description = "Write one key under inbox/ from the context"
)]
pub mod drop_file {
    constructor!(
        id = "put_inbox",
        from = "cloacina-provider-s3@0.1.0",
        constructor = "put_object",
        runtime = "native",
        config = {
            region = "", bucket = "certify-s3", prefix = "inbox/", endpoint = "",
            key = "", content_type = "text/plain"
        },
    );
}

#[workflow(name = "on_new_files", description = "Fired by new_objects")]
pub mod on_new_files {
    use super::*;

    #[task(id = "record_files", dependencies = [])]
    pub async fn record_files(context: &mut Context<Value>) -> Result<(), TaskError> {
        let keys: Vec<String> = context
            .get("keys")
            .and_then(|k| k.as_array())
            .map(|ks| {
                ks.iter()
                    .filter_map(|k| k.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        NEW_FILE_FIRES.lock().unwrap().push(keys);
        Ok(())
    }
}

// `endpoint` is set here (the `angreal aws-emulator` port), so the harness
// also runs the config endpoint and its path-style addressing.
#[trigger(
    on = "on_new_files",
    poll_interval = "200ms",
    from = "cloacina-provider-s3@0.1.0",
    constructor = "new_objects",
    runtime = "native",
    config = {
        region = "us-east-1", bucket = "certify-s3", prefix = "inbox/",
        endpoint = "https://127.0.0.1:9297", start_after = "",
        max_keys = 100
    },
)]
pub struct NewFiles;

/// Package the provider as a native provider and unpack it into `providers`.
fn stage_provider(work: &Path, providers: &PathBuf) {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let archive = work.join(format!("{PROVIDER}.cloacina"));
    let mut opts = ProviderPackageOptions::new_native(crate_dir);
    opts.output = Some(archive.clone());
    opts.release = true;
    println!("==> Packaging {PROVIDER} as a native provider (release build)...");
    package_constructor_provider(&opts).unwrap_or_else(|e| fail(format!("package: {e}")));
    unpack_provider_archive(&archive, providers, &[])
        .unwrap_or_else(|e| fail(format!("unpack: {e}")));
    set_provider_search_path(providers);
}

/// Make the bucket, and empty the prefixes of an earlier run.
fn make_bucket() {
    let endpoint = std::env::var("AWS_ENDPOINT_URL")
        .unwrap_or_else(|_| fail("AWS_ENDPOINT_URL is not set: run `angreal aws-emulator up` and `eval \"$(angreal aws-emulator env)\"`"));
    let user = format!(
        "{}:{}",
        std::env::var("AWS_ACCESS_KEY_ID").unwrap_or_default(),
        std::env::var("AWS_SECRET_ACCESS_KEY").unwrap_or_default()
    );
    let sign = "aws:amz:us-east-1:s3";
    let bucket_url = format!("{endpoint}/{BUCKET}");
    // A second PUT of the bucket answers 409 on an earlier run; ignore it.
    let _ = curl(&[
        "--aws-sigv4",
        sign,
        "--user",
        &user,
        "-X",
        "PUT",
        &bucket_url,
    ]);
    let listing = curl(&["--aws-sigv4", sign, "--user", &user, &bucket_url])
        .unwrap_or_else(|e| fail(format!("list the bucket {BUCKET}: {e}")));
    for part in listing.split("<Key>").skip(1) {
        let key = part.split("</Key>").next().unwrap_or_default();
        let url = format!("{bucket_url}/{key}");
        curl(&["--aws-sigv4", sign, "--user", &user, "-X", "DELETE", &url])
            .unwrap_or_else(|e| fail(format!("delete {key} of an earlier run: {e}")));
    }
}

async fn start_runner(url: &str) -> DefaultRunner {
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_trigger_scheduling(true)
        .trigger_base_poll_interval(Duration::from_millis(100))
        .enable_registry_reconciler(false)
        .build()
        .unwrap_or_else(|e| fail(format!("runner config: {e}")));
    DefaultRunner::builder()
        .database_url(url)
        .with_config(config)
        .runtime_arc(Arc::new(cloacina::Runtime::new()))
        .build()
        .await
        .unwrap_or_else(|e| fail(format!("runner: {e}")))
}

/// Schedules `NewFiles` (an upsert keeps a stored cursor). Gives the id of
/// its schedule row.
async fn schedule_trigger(runner: &DefaultRunner) -> cloacina::database::UniversalUuid {
    runner
        .dal()
        .schedule()
        .upsert_trigger(NewSchedule::trigger(
            "NewFiles",
            "on_new_files",
            Duration::from_millis(200),
        ))
        .await
        .unwrap_or_else(|e| fail(format!("schedule NewFiles: {e}")))
        .id
}

/// The cursor stored on the schedule row.
async fn stored_cursor(
    runner: &DefaultRunner,
    id: cloacina::database::UniversalUuid,
) -> Option<Value> {
    let row = runner
        .dal()
        .schedule()
        .get_by_id(id)
        .await
        .unwrap_or_else(|e| fail(format!("schedule row: {e}")));
    row.trigger_cursor_value()
        .unwrap_or_else(|e| fail(format!("cursor: {e}")))
}

async fn run(runner: &DefaultRunner, name: &str, ctx: Context<Value>) -> Context<Value> {
    match runner.execute(name, ctx).await {
        Ok(r) if r.status == WorkflowStatus::Completed => r.final_context,
        Ok(r) => fail(format!("{name}: {:?} {:?}", r.status, r.error_message)),
        Err(e) => fail(format!("{name}: {e}")),
    }
}

async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        if Instant::now() > deadline {
            fail(format!("timed out waiting for {what}"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_for_cursor(
    runner: &DefaultRunner,
    id: cloacina::database::UniversalUuid,
    want: Value,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let got = stored_cursor(runner, id).await;
        if got.as_ref() == Some(&want) {
            return;
        }
        if Instant::now() > deadline {
            fail(format!("new_objects stored {got:?}, want {want}"));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn drop_file(runner: &DefaultRunner, key: &str) {
    let mut ctx = Context::new();
    ctx.insert("object_key", json!(key)).unwrap();
    ctx.insert("body", json!(format!("contents of {key}")))
        .unwrap();
    run(runner, "drop_file", ctx).await;
}

async fn certify() {
    let work = tempfile::TempDir::new().unwrap();
    let providers = work.path().join("providers");
    stage_provider(work.path(), &providers);
    make_bucket();
    let url = format!("sqlite://{}", work.path().join("runner.db").display());

    // ---- First runner ----
    let runner = start_runner(&url).await;

    let out = run(&runner, "objects", Context::new()).await;
    if out.get("body") != Some(&json!("hello from certify"))
        || out.get("size") != Some(&json!(18))
        || out.get("content_type") != Some(&json!("text/plain"))
    {
        fail(format!(
            "get_object: body {:?} size {:?} content_type {:?}",
            out.get("body"),
            out.get("size"),
            out.get("content_type")
        ));
    }
    if out.get("put_etag").is_none_or(Value::is_null) {
        fail("put_object: no etag");
    }
    if out.get("dest_key") != Some(&json!("copies/hello.txt"))
        || out.get("dest_bucket") != Some(&json!(BUCKET))
    {
        fail(format!("copy: dest_key {:?}", out.get("dest_key")));
    }
    if out.get("listed_before_delete") != Some(&json!(["copies/hello.txt", "hello.txt"])) {
        fail(format!("list: {:?}", out.get("listed_before_delete")));
    }
    if out.get("deleted") != Some(&json!(["copies/hello.txt"]))
        || out.get("keys") != Some(&json!(["hello.txt"]))
        || out.get("key_count") != Some(&json!(1))
    {
        fail(format!(
            "delete: deleted {:?}, then keys {:?}",
            out.get("deleted"),
            out.get("keys")
        ));
    }
    println!("ok   objects: put_object, get_object, copy, list, delete");

    let src = work.path().join("blob.bin");
    std::fs::write(&src, vec![7u8; BIG as usize]).unwrap();
    let mut ctx = Context::new();
    ctx.insert("file_path", json!(src.display().to_string()))
        .unwrap();
    let out = run(&runner, "big", ctx).await;
    let want = Path::new(DATA_DIR).join("big/blob.bin");
    if out.get("file_path") != Some(&json!(want.display().to_string()))
        || out.get("size") != Some(&json!(BIG))
        || out.get("body").is_some()
        || std::fs::metadata(&want).map(|m| m.len()).ok() != Some(BIG)
    {
        fail(format!(
            "big: file_path {:?} size {:?}",
            out.get("file_path"),
            out.get("size")
        ));
    }
    let _ = std::fs::remove_file(&want);
    println!(
        "ok   big: put_object from a file, get_object wrote {} ({BIG} bytes)",
        want.display()
    );

    let out = run(&runner, "presign", Context::new()).await;
    if out.get("downloaded") != Some(&json!("uploaded with a presigned URL"))
        || out.get("method") != Some(&json!("GET"))
        || out.get("expires_at").is_none_or(Value::is_null)
    {
        fail(format!(
            "presign: downloaded {:?} method {:?}",
            out.get("downloaded"),
            out.get("method")
        ));
    }
    println!(
        "ok   presign: a presigned PUT took an upload (expires_at {}), a presigned GET gave it back",
        out.get("put_expires_at").cloned().unwrap_or_default()
    );

    // ---- new_objects ----
    // a.txt is there before the trigger starts: with `fire_on_existing`
    // false, the first poll stores it as the cursor and does not fire.
    drop_file(&runner, "2026-12-03T10-00-a.txt").await;
    let id = schedule_trigger(&runner).await;
    wait_for_cursor(
        &runner,
        id,
        json!({ "last_key": "inbox/2026-12-03T10-00-a.txt" }),
    )
    .await;
    if !NEW_FILE_FIRES.lock().unwrap().is_empty() {
        fail("new_objects fired on a key that was there before it started");
    }
    println!("ok   new_objects skipped a.txt, there before the first poll");
    drop_file(&runner, "2026-12-03T10-05-b.txt").await;
    wait_for("new_objects to fire on b.txt", || {
        !NEW_FILE_FIRES.lock().unwrap().is_empty()
    })
    .await;
    wait_for_cursor(
        &runner,
        id,
        json!({ "last_key": "inbox/2026-12-03T10-05-b.txt" }),
    )
    .await;
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    println!("ok   new_objects fired on b.txt; the runner stopped");

    // ---- Second runner, same database ----
    let runner = start_runner(&url).await;
    let id = schedule_trigger(&runner).await;
    let cursor = stored_cursor(&runner, id).await;
    if cursor != Some(json!({ "last_key": "inbox/2026-12-03T10-05-b.txt" })) {
        fail(format!("the stored cursor after the restart is {cursor:?}"));
    }
    drop_file(&runner, "2026-12-03T10-10-c.txt").await;
    wait_for("new_objects to fire on c.txt", || {
        NEW_FILE_FIRES.lock().unwrap().len() >= 2
    })
    .await;
    // A few more polls: nothing fires again.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    runner
        .shutdown()
        .await
        .unwrap_or_else(|e| fail(format!("shutdown: {e}")));
    let fires = NEW_FILE_FIRES.lock().unwrap().clone();
    let want = vec![
        vec!["2026-12-03T10-05-b.txt".to_string()],
        vec!["2026-12-03T10-10-c.txt".to_string()],
    ];
    if fires != want {
        fail(format!("new_objects fires {fires:?}, want {want:?}"));
    }
    println!("ok   after the restart new_objects fired on c.txt only: {fires:?}");
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "cloacina=warn".into()))
        .init();
    std::fs::create_dir_all(DATA_DIR).unwrap_or_else(|e| fail(format!("{DATA_DIR}: {e}")));
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(certify());
    println!("CERTIFIED: {PROVIDER}");
}
