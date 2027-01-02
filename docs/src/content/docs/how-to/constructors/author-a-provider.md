---
title: "Author a Constructor Provider"
description: "How to write a provider crate that ships one or more constructor members in one WASM component, and use a member by name with capability grants."
sidebar:
  order: 10
---

A **provider** is a set of constructor members in one crate. For the WASM
tier, the crate compiles to one WebAssembly (WASM) component, with one
`provider.json` index. This guide shows how to write a provider, and how a
workflow uses one of its members by name.

- Write each member with `#[constructor]`. Then declare the provider with one
  `constructor_provider!(...)`.
- In the workflow, `from = "<provider crate>"` finds the provider package, and
  `constructor = "<name>"` selects the member.
- The provider name is the Cargo package name of the provider crate. The
  compiler and the loader use this name. Name the crate
  `cloacina-provider-<name>`; the code does not enforce it.
- All members of one kind share one fidius interface. The `configure` payload
  carries the name of the selected member.

## 1. Make the crate

You need Rust 1.100 or later and the build target of the sandbox:

```bash
rustup target add wasm32-wasip2
```

A provider for WASI 0.3 also needs `wasm32-wasip3` (see
[Members that wait](#members-that-wait-build-for-wasm32-wasip3)).

The crate has these files:

```
cloacina-provider-files/
├── Cargo.toml
├── src/
│   ├── lib.rs                  # The members and the provider.
│   └── bin/emit_manifest.rs    # Prints the index of the members.
└── sandbox-test/               # A crate of its own: runs the members.
    ├── Cargo.toml
    └── tests/
        ├── members.rs
        └── sandbox.rs
```

Copy this manifest. Then change the name, the version and the description:

```toml title="Cargo.toml"
[package]
name = "cloacina-provider-files"
version = "0.1.0"
description = "Read and write files"
edition = "2024"
rust-version = "1.100"

[lib]
# cdylib: the WASM component. rlib: `emit_manifest` and the tests link it.
crate-type = ["cdylib", "rlib"]

[dependencies]
cloacina-constructor-contract = "0.15"
cloacina-macros = "0.15"
serde = { version = "1", features = ["derive"] }
serde_json = "1"

# The macros use these crates in the WASM build only.
[target.'cfg(target_arch = "wasm32")'.dependencies]
fidius-guest = "0.7.0"
fidius-macro = "0.7.0"
wit-bindgen = "0.44"

# The macros check these features. The crate does not have them.
[lints.rust]
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(feature, values("host", "native"))'] }
```

The packaging step runs the binary `emit_manifest` on your machine, and writes
its output to `provider.json`. The name in the first line of `main` is the
crate name, with `_` for each `-`:

```rust title="src/bin/emit_manifest.rs"
fn main() {
    let manifest = cloacina_provider_files::__provider_manifest();
    print!("{}", manifest.to_json().expect("serialize the manifest"));
}
```

## 2. Write the members

Each member is a struct and one body method for its kind. Each field has one of
these attributes:

- `#[config]`: the workflow binds the value one time, when the loader loads the
  instance.
- `#[param(required)]` or `#[param(optional)]`: the member reads the value from
  the runtime context. Only `kind = task` members can have `#[param]` fields.

```rust title="src/lib.rs"
use cloacina_constructor_contract::ConstructorError;
use cloacina_macros::{constructor, constructor_provider};

/// The number of lines that are not blank. A plain function: a unit test calls it.
fn count_lines(text: &str) -> i64 {
    text.lines().filter(|line| !line.trim().is_empty()).count() as i64
}

#[constructor(kind = task, name = "read_file", version = "0.1.0")]
pub struct ReadFile {
    #[config]
    path: String,
}
impl ReadFile {
    fn execute(&self) -> Result<(), ConstructorError> {
        let contents = std::fs::read_to_string(&self.path)
            .map_err(|e| ConstructorError::msg(format!("read {}: {e}", self.path)))?;
        self.set("lines", count_lines(&contents));
        self.set("contents", contents);
        Ok(())
    }
}

#[constructor(kind = task, name = "write_file", version = "0.1.0")]
pub struct WriteFile {
    #[config]
    path: String,
    #[param(required)]
    contents: String,
}
impl WriteFile {
    fn execute(&self) -> Result<(), ConstructorError> {
        std::fs::write(&self.path, &self.contents)
            .map_err(|e| ConstructorError::msg(format!("write {}: {e}", self.path)))?;
        self.set("written_bytes", self.contents.len() as i64);
        Ok(())
    }
}
```

`#[constructor]` accepts these arguments: `kind`, `mode`, `name`, `version`,
`contract`, `fidius_crate`, `interface`, `interface_version`, `description` and
`author`.

## 3. Declare the provider

Use one `constructor_provider!` in each crate. It puts the members in the
component, grouped by kind, and makes the `provider.json` index. Add it to
`src/lib.rs`, after the members:

```rust title="src/lib.rs"
constructor_provider!(
    task = [ReadFile, WriteFile],
    // Other kinds: trigger = [...], accumulator = [...], reactor = [...],
    // stream_accumulator = [...].
);
```

The macro accepts these arguments: `name`, `version`, `component`, `contract`,
`fidius_crate`, `task`, `trigger`, `accumulator`, `reactor` and
`stream_accumulator`. If you do not set `name`, it is the Cargo package name of
the crate (here `cloacina-provider-files`). If you do not set `version`, it is
the Cargo package version. A workflow's `from` refers to the name and the
version.

## 4. Test the provider

Test the provider at three levels: the plain functions, a member in your test
process, and a member in the sandbox.

### Plain functions

Put the logic of a member in plain functions, and test them as in any crate.
These tests do not cover the config, the context or the grants.

```rust title="src/lib.rs"
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_lines_do_not_count() {
        assert_eq!(count_lines("a\n\n  \nb\n"), 2);
    }
}
```

Run them with `cargo test` in the folder of the provider.

### The crate of the member tests

The tests of the next two sections are in a crate of their own. Do not add
`cloacina` or `cloacina-testing` to the `[dev-dependencies]` of the provider: a
compiler that builds offline then cannot build the provider.

```toml title="sandbox-test/Cargo.toml"
[package]
name = "sandbox-test"
version = "0.1.0"
edition = "2024"
publish = false

[dev-dependencies]
cloacina-provider-files = { path = ".." }
cloacina = { version = "0.15", default-features = false, features = ["macros", "sqlite", "constructors-wasm"] }
cloacina-testing = "0.15"
cloacina-workflow = "0.15"
serde_json = "1"
tempfile = "3"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }

# The macros check this feature. The crate does not have it.
[lints.rust]
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(feature, values("packaged"))'] }
```

### A member in your test process

`TaskMemberRunner` makes a member from its config and runs it with a context.
Do not write `ReadFile { path: .. }`: the macro adds private fields to the
struct.

```rust title="sandbox-test/tests/members.rs"
use cloacina_provider_files::WriteFile;
use cloacina_testing::TaskMemberRunner;
use serde_json::json;

#[tokio::test]
async fn write_file_writes_the_contents_of_the_context() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("out.txt");
    let member = TaskMemberRunner::new::<WriteFile>(json!({ "path": path }));

    let context = member.run(json!({ "contents": "one" })).await.unwrap();
    assert_eq!(context["written_bytes"], 3);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one");

    // With no `contents` in the context, the member fails.
    let error = member.run(json!({})).await.unwrap_err();
    assert!(error.message.contains("contents"), "{error}");
}
```

No sandbox and no grant limits this member. `TriggerMemberRunner` polls a
trigger member. See the
[reference of the crate](../../../reference/testing-crate/#members-of-a-constructor-provider).

### A member in the sandbox

This test packages the provider, and runs one member in two workflows: with
its grant and without it. It uses an embedded runner, so it needs no server and
no agent.

```rust title="sandbox-test/tests/sandbox.rs"
use cloacina::packaging::constructor_provider::{
    ProviderPackageOptions, package_constructor_provider,
};
use cloacina::registry::loader::{set_provider_search_path, unpack_provider_archive};
use cloacina::runner::DefaultRunner;
use cloacina::{Context, WorkflowExecutor, WorkflowStatus, workflow};

// `config` and `grants` take string literals, so the folder has a fixed path.
const DATA: &str = "/tmp/cloacina-provider-files-test";

#[workflow(name = "granted")]
pub mod granted {
    constructor!(
        id = "reader",
        from = "cloacina-provider-files",
        constructor = "read_file",
        config = { path = "/tmp/cloacina-provider-files-test/in.txt" },
        grants = { fs = ["ro:/tmp/cloacina-provider-files-test"] },
    );
}

#[workflow(name = "denied")]
pub mod denied {
    constructor!(
        id = "reader",
        from = "cloacina-provider-files",
        constructor = "read_file",
        config = { path = "/tmp/cloacina-provider-files-test/in.txt" },
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn read_file_needs_its_grant() {
    std::fs::create_dir_all(DATA).unwrap();
    std::fs::write(format!("{DATA}/in.txt"), "one\n\ntwo\n").unwrap();

    // Package the provider and put it on the search path of the loader.
    let work = tempfile::tempdir().unwrap();
    let mut options = ProviderPackageOptions::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."));
    options.output = Some(work.path().join("provider.cloacina"));
    options.release = false;
    let package = package_constructor_provider(&options).expect("package the provider");
    let providers = work.path().join("providers");
    unpack_provider_archive(&package.archive, &providers, &[]).expect("unpack the provider");
    set_provider_search_path(&providers);

    let runner = DefaultRunner::new(":memory:").await.unwrap();

    // With the grant, the member reads the file.
    let run = runner.execute("granted", Context::new()).await.unwrap();
    assert_eq!(run.status, WorkflowStatus::Completed, "{:?}", run.error_message);
    assert_eq!(run.final_context.get("lines"), Some(&serde_json::json!(2)));

    // Without the grant, the sandbox denies the read and the run fails.
    let run = runner.execute("denied", Context::new()).await.unwrap();
    assert_eq!(run.status, WorkflowStatus::Failed);

    runner.shutdown().await.unwrap();
}
```

Run it with `cargo test` in the folder `sandbox-test`.

- To give a `#[param]` field a value, insert its key in the `Context` of
  `execute`.
- The build links `libpq`, also for SQLite. Install it first: see
  [Prerequisites](../../install/#prerequisites).
- The first `cargo test` takes some minutes, because it compiles the WASM
  runtime.
- For a run of a trigger member in the sandbox, see the harness of the HTTP
  provider,
  `providers/cloacina-provider-http/certify`.

## 5. Distribute the provider

**Usually, you do not package the provider yourself.** Publish the provider as
a normal Cargo crate, on crates.io or in git, or put it in the folder of the
workflow package. A packaged workflow lists the provider crate as a
dependency. The **compiler** builds the crate to `wasm32-wasip2` (or
`wasm32-wasip3`, see
[Members that wait](#members-that-wait-build-for-wasm32-wasip3)) and puts the
result in the workflow package. See
[Consume a Constructor Provider](../consume-a-provider/).

To check that the crate builds to a component, package it in the debug
profile. The command prints the tier and the members:

```bash
cloacinactl constructor package ./cloacina-provider-files --debug
```

For the **embedded** path, with no server and no compiler, package the provider
yourself, in the release profile:

```bash
cloacinactl constructor package ./cloacina-provider-files --sign-key key.secret
```

The command builds the crate to `wasm32-wasip2` (or to the `wasm-target` of the crate) and writes `provider.json`. It makes a `runtime = "wasm"` package, signs it if you give `--sign-key`, and prints the path of the archive. The other flags are in the [CLI reference](../../../reference/cli/).

Put the archive on a provider search path. The loader reads the search path from
`set_provider_search_path`, then from `CLOACINA_PROVIDER_PATH`. The default is
the `providers` folder of the current directory.

## 6. Use a member with grants

In a `#[workflow]`, each `constructor!(...)` node makes an instance of ONE
member. The workflow gives the `config` values by name and the `grants`.
With no grants, the sandbox reaches nothing. The constructor code is the same for each
workflow that uses it. Only the grants control what the sandbox can reach.

```rust
#[workflow(name = "granted")]
pub mod granted {
    use super::*;

    constructor!(
        id = "reader",
        from = "cloacina-provider-files@0.1.0",
        constructor = "read_file",
        config = { path = "/data/secret.txt" },
        grants = { fs = ["ro:/data"] },   // Without grants, the sandbox denies the read.
    );
}
```

To select the other member, set `constructor = "write_file"` and the grant `fs = ["rw:/data"]`. An upstream task gives its `contents` param. The two members come from the **same** provider package, and the loader gets the package one time. The `@<version>` suffix is a version pin (see
[Consume a Constructor Provider](../consume-a-provider/)).

## Credentials: read them from the environment

A member reads its credentials (a password, a token, a key) from environment
variables of the agent. On Kubernetes, the deployment team puts them in the
`cloacina-tenant-env` Secret of the tenant (see [Give the agents of a tenant
their provider
credentials](../../service/deploy-an-execution-agent-fleet/#give-the-agents-of-a-tenant-their-provider-credentials)).

- Give the names of the variables that each member reads, and their pattern,
  in the README of the provider. For example: `POSTGRES_<CONNECTION>_HOST`,
  `POSTGRES_<CONNECTION>_USER` and `POSTGRES_<CONNECTION>_PASSWORD`, with
  `<CONNECTION>` from a `#[config]` field.
- Keep a password in its own variable, not in a URL, so that the deployment
  team can rotate it alone.
- A WASM member reads only the variables that the `env` grant of the consumer
  names. List the names, so that the consumer can grant them.
- `cloacina_constructor_contract::credentials` reads a variable by the
  pattern `<PROVIDER>_<CONNECTION>_<KEY>`, in upper case.
  `credentials::read("slack", "alerts", "token")` reads `SLACK_ALERTS_TOKEN`.
  If the agent has no such variable, or the `env` grant does not name it,
  the call fails, and the message names the variable. The message never holds the value.

## Config fields with a default

A `#[config]` field can have a default. A consumer that leaves the field out
of `config = { ... }` gets the default. A consumer must give each field that
has no default.

```rust
#[constructor(kind = trigger, name = "new_rows", version = "0.1.0")]
pub struct NewRows {
    #[config]
    table: String,                 // Required.
    #[config(default = "")]
    filter: String,                // Can be left out.
    #[config(default = 1000)]
    max_rows: u64,
}
```

The default is a literal of the type of the field. Give a string for
`String`, `true` or `false` for `bool`, an integer for an integer type, and a
number for `f32` and `f64`. Another literal is a compile error.

A host from before this feature does not know defaults. On such a host, a
consumer must give each field.

## Read a context key that a config field names

A `#[param]` field reads a fixed context key. To read a key that the consumer
chooses, take the key in a config field, and read it with `self.input(key)`
in a task member. `self.input` gives the value of the incoming task context,
or `None`.

```rust
#[constructor(kind = task, name = "query", version = "0.1.0")]
pub struct Query {
    #[config(default = "sql_params")]
    params_key: String,
}
impl Query {
    fn execute(&self) -> Result<(), ConstructorError> {
        let params = self.input(&self.params_key).cloned();
        // ...
        Ok(())
    }
}
```

## Trigger members: the cursor

A trigger member has one `poll` method. It returns `Ok(true)` to fire and
`Ok(false)` to skip. The values that the member sets with `self.set(..)` go
into the context of the fire.

A trigger member has a **cursor**: a JSON value that the next poll gets
back. Use it to remember where the last poll stopped, for example the last
ID that the member saw.

- `self.cursor()` gives the cursor of the last poll, or `None`.
- `self.set_cursor(value)` sets the cursor for the next poll. JSON `null`
  clears it.
- A poll that does not call `set_cursor` keeps its cursor.
- A poll that returns an error keeps the old cursor.

A trigger member that sets no cursor fires at each poll while its condition is
true. For example, a member that returns `Ok(true)` while a file exists starts
a run at each poll until the file goes away. With `allow_concurrent = false`, a
poll starts no run while a run with the same context is active. To fire one time for each change,
keep what the member saw in the cursor, as here:

```rust
#[constructor(kind = trigger, name = "new_rows", version = "0.1.0")]
pub struct NewRows {
    #[config]
    table: String,
}
impl NewRows {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        let last_id = self.cursor().and_then(|c| c["last_id"].as_i64()).unwrap_or(0);
        let newest = newest_id(&self.table).await?;   // Your own code.
        if newest <= last_id {
            return Ok(false);                         // Skip. The cursor stays.
        }
        self.set("from_id", last_id + 1);
        self.set("to_id", newest);
        self.set_cursor(serde_json::json!({ "last_id": newest }));
        Ok(true)                                      // Fire. The cursor is saved with the run.
    }
}
```

The engine stores the cursor, so it stays after a restart. For the rules
(when the engine saves it, the 64 KiB limit), see
[Keep a trigger cursor](../../workflows/keep-a-trigger-cursor/).

A poll has a time limit of 60 s. The workflow sets another limit with
`poll_timeout`, for example `#[trigger(from = .., constructor = ..,
poll_timeout = "90s")]`. At the limit, the host stops the call and the poll
fails.

## Task members: the retry hint

A task member can say how the engine retries the task after its error. Put a
retry hint on the `ConstructorError`:

```rust
// No retry, whatever the retry policy of the task says.
return Err(ConstructorError::msg("quota exhausted for today").never_retry());

// A retry waits at least 30 seconds. The retry policy still decides
// whether to retry, and how many times.
return Err(ConstructorError::msg("rate limited").retry_after(30));
```

| Hint | The engine |
|---|---|
| none (`ConstructorError::msg`) | The retry policy of the task decides, as for any task. |
| `never_retry()` | Does not retry the task. |
| `retry_after(secs)` | Retries the task if the policy allows it. The retry waits the longer of the delay of the policy and `secs`. |

The hint crosses the contract on the failed `TaskOutcome`, in the field
`retry_hint`, and an agent sends it to the server with its report. An
engine from before the hint does not read it: there the policy alone
decides. A trigger member has no hint: the engine does not retry a failed
poll.

## Members that wait: build for wasm32-wasip3

A task or trigger member can be `fn` or `async fn`. By default, the compiler
builds a WASM provider for `wasm32-wasip2` (WASI 0.2). That build has no async
runtime: a member that waits on a timer or on I/O fails with an error that
names `wasm32-wasip3`.

To let members wait, build the provider for `wasm32-wasip3` (WASI 0.3). The
task and trigger members then are async exports. The host does not hold a
thread while a member waits. Add these lines to the `Cargo.toml` of the
provider:

```toml
[package.metadata.cloacina]
wasm-target = "wasm32-wasip3"   # The compiler and `cloacinactl` build for WASI 0.3.

[target.'cfg(target_arch = "wasm32")'.dependencies]
fidius-guest = { version = "=0.7.0", features = ["wasi-p3"] }
fidius-macro = { version = "=0.7.0", features = ["wasi-p3"] }
wit-bindgen = "0.62"
wasip3 = "=0.9.0"               # WASI 0.3 clocks, filesystem and sockets.
```

```rust
#[constructor(kind = task, name = "nap", version = "0.1.0")]
pub struct Nap {
    #[param(required)]
    ms: u64,
}
impl Nap {
    async fn execute(&self) -> Result<(), ConstructorError> {
        wasip3::clocks::monotonic_clock::wait_for(self.ms * 1_000_000).await;
        self.set("slept_ms", self.ms);
        Ok(())
    }
}
```

- With no `wasm-target`, the target is `wasm32-wasip2`. Any value other than
  `wasm32-wasip2` or `wasm32-wasip3` stops the build with an error.
- For HTTP, use the shared HTTP base (see the next section).
- The grants apply to the WASI 0.3 interfaces as to WASI 0.2. For example,
  with `fs = ["ro:/data"]`, a member cannot open a file outside `/data`.
- A member of a `wasm32-wasip3` provider that a time limit stops loses its
  in-memory state.
- WASI 0.3 support in wasmtime is not semver-stable. Cloacina pins the exact
  versions of fidius (0.7.0) and wasmtime (51.0.0), and a later release can
  change the WASI 0.3 interfaces that a provider uses.

## HTTP members: the shared HTTP base

A provider that calls an HTTP API uses the shared HTTP base: the module
`http` of `cloacina-constructor-contract`, with the feature `http`. The
provider builds for `wasm32-wasip3` (see the previous section). The request
goes through WASI 0.3 `wasi:http`, so the host checks each request against
the `http` grant of the member.

```toml
[dependencies]
cloacina-constructor-contract = { version = "0.15", features = ["http"] }
```

```rust
use cloacina_constructor_contract::credentials;
use cloacina_constructor_contract::http::{self, Body, Request};

impl Notify {
    async fn execute(&self) -> Result<(), ConstructorError> {
        let token = credentials::read("example", &self.connection, "token")?;
        let request = Request::new("POST", &self.url)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(self.message.clone())
            .timeout(std::time::Duration::from_secs(30))
            .large_body_dir(&self.output_dir);
        let response = http::send(request).await?;
        response.error_for_status()?;                  // A 4xx or 5xx fails the task.
        match &response.body {
            Body::Inline(bytes) => self.set("body", String::from_utf8_lossy(bytes).into_owned()),
            Body::File { path, .. } => self.set("body_path", path.display().to_string()),
        }
        Ok(())
    }
}
```

The rules:

- A response body of 1 MiB or less is `Body::Inline`. A larger body goes
  to a file in `large_body_dir`, and the response holds its path. The member
  needs a read-write grant on the directory: `fs = ["rw:<dir>"]`. With no
  directory, a larger body fails the call. Nothing deletes the file.
- `error_for_status` fails for a status from 400 to 599. A 429 fails with the
  `Retry-After` wait. Another status fails with the status and the first
  256 bytes of the body.
- The provider does not retry. The retry policy of the task decides. For a
  429, `?` on the error gives the hint `never_retry`.
  `err.into_constructor_error(retry_on_429)` gives `never_retry` for
  `false`, and `retry_after` the `Retry-After` wait for `true`. The
  first-party HTTP providers take this from the config field `retry_on_429`.
- A refused connection, a timeout, a TLS error and a host that the `http`
  grant does not name each fail with a clear message.
- An error message names the method and the host, not the path or the query,
  because a URL can hold a secret.
- The base does not follow a redirect: a 3xx status is a response.
- The host trusts the public certificate authorities, and the authorities in
  the file of `--extra-ca-bundle`. Another certificate fails with a TLS error.
  See [A private CA for WASM providers](../../service/transport-security/#a-private-ca-for-wasm-providers---extra-ca-bundle).
- Each member of the provider needs an `http` grant, also a member that sends
  no request. The component imports `wasi:http`, and the host links it only
  with the grant.

To test a provider without a real service, use the local test server of
`cloacina-testing`: `cloacina_testing::http_server::TestServer`. It runs in the
test process, on `127.0.0.1`, over plain HTTP. It gives scripted status codes,
headers, JSON bodies, large bodies, delays and 429s, and it records each
request with the time it came. `on_sequence` gives a list of answers in
order, for example a 429 and then a 200. `TestServer::start()` uses a free port. `TestServer::start_on(port)`
uses a set port, for a harness whose URLs and grants are literals in
`constructor!` or `#[trigger]`.

## Native providers: the trusted tier

Some providers cannot be WASM. For example, a provider that uses a native C
library (librdkafka, a database driver, a GPU runtime) has no `wasm32-wasip2`
target. Such a provider can be **native**: a host cdylib that the engine loads
in its own process.

The two tiers differ in trust only:

| | **wasm** (default) | **native** |
|---|---|---|
| Runs as | a sandboxed component | an in-process cdylib (`dlopen`) |
| Capability grants | **enforced** (closed by default) | **advisory only** |
| Trust required | none: the sandbox contains it | the same as for a packaged Rust workflow cdylib |
| Can use C dependencies | no | yes |

`cloacinactl constructor package` prints the tier. At load, the loader logs
`loaded NATIVE constructor provider (trusted, unsandboxed in-process; grants advisory)`.
Deploy a native provider only from a source that you trust with host code.

A native provider needs three declarations that the WASM form does not need:

```toml
# Cargo.toml
[package.metadata.cloacina]
runtime = "native"        # The compiler builds a host cdylib.

[features]
default = ["native"]      # Turns on the native code that the macros make.
native = []

[dependencies]
# The fidius HOST SDK (not the guest SDK, which is for wasm32 only).
# Task and trigger members need the `async` feature.
fidius-core = { version = "0.7", features = ["async"] }
fidius-macro = "0.7"
rdkafka = "0.39"          # The C dependency goes in the provider.
```

A Rust package that names a member of the provider with `from = ...` must
have the provider crate in its `[dependencies]`, as for a WASM provider. The
package sets `default-features = false` there: the `native` feature is for
the build that the compiler makes. See
[Consume a Constructor Provider](../consume-a-provider/).

A task or trigger member of a native provider can be `fn` or `async fn`. The
member runs on the async runtime of the provider, and the host holds no thread
while it waits. Obey these rules:

- The future of an `async fn` member must be `Send`. Do not hold an `Rc` or
  another value that is not `Send` across an `.await`. If you do, the
  provider does not build.
- At the time limit, the host drops the call. The member stops at its next
  `.await`. Code that does not await runs on.

To package it yourself, add `--native`:

```bash
cloacinactl constructor package ./cloacina-provider-kafka --native --sign-key key.secret
```

### Log lines of a native provider

A native provider logs with the `tracing` macros or the `log` crate, and sets no subscriber or logger. The process that loads the provider writes each line in the span of the call. Thus a line of a task member carries the IDs of the task.

A line from the `source` iterator of a stream accumulator has no IDs, because the iterator runs on its own thread. A provider built against a `cloacina-constructor-contract` with no `host_log` module writes no lines: build it again. A provider built for version 1 of the `CloacinaLog` host interface also writes no lines. Build it again with this release: the host binds version 2 only. The engine does not write the log lines of a wasm provider.

## Stream accumulators: sources that own the loop

A per-event accumulator (`kind = accumulator`) changes one event for each
`ingest` call. An event **source**, for example a Kafka consumer or a socket
listener, owns its loop. Declare it with `mode = stream`. Write one `source`
method that returns an iterator of boundary JSON strings:

```rust
#[constructor(kind = accumulator, mode = stream, name = "kafka_source", version = "0.1.0")]
pub struct KafkaSource {
    #[config] broker: String,
    #[config] topic: String,
    #[config] group: String,
}

impl KafkaSource {
    fn source(&self) -> impl Iterator<Item = String> {
        // The iterator owns the consumer: it cannot borrow `&self`.
        let consumer = connect(&self.broker, &self.topic, &self.group);
        std::iter::from_fn(move || match consumer.poll(POLL_TIMEOUT) {
            Some(Ok(msg)) => Some(payload_string(msg)), // One boundary event.
            Some(Err(e))  => { log(e); Some(String::new()) } // Keepalive.
            None          => Some(String::new()),            // Keepalive.
        })
    }
}

constructor_provider!(
    stream_accumulator = [KafkaSource],
);
```

`connect`, `payload_string`, `log` and `POLL_TIMEOUT` are your own code.
A stream accumulator member cannot have `#[param]` fields.

Obey these two rules:

- **The source can block.** The engine reads a native stream on a separate OS
  thread. A `poll()` that blocks does not stop the async runtime.
- **Return `""` when a poll times out.** The engine skips an empty string. It is
  a *keepalive tick*: it lets an idle stream see a shutdown within one poll
  interval. Without it, the thread can wait forever.

Stream accumulators work only in native providers. For a complete
implementation, see `providers/cloacina-provider-kafka`.

### Commit only what the host stored

A source that reads from a broker must not commit its position by itself. A
restart then loses a message that the host read and did not store. Mark
the member `acked = true` and write `source_acked` in place of `source`. It
returns the iterator and a function:

```rust
#[constructor(kind = accumulator, mode = stream, acked = true, name = "kafka_source", version = "0.1.0")]
pub struct KafkaSource { /* #[config] fields */ }

impl KafkaSource {
    fn source_acked(&self) -> (impl Iterator<Item = String>, impl Fn(u64) + Send + Sync) {
        // A consumer with no auto-commit. The iterator owns it.
        let consumer = std::sync::Arc::new(connect(&self.broker, &self.topic, &self.group));
        let committer = std::sync::Arc::downgrade(&consumer);
        let items = std::iter::from_fn(move || next_item(&consumer)); // As in `source`.
        let durable = move |count: u64| {
            if let Some(consumer) = committer.upgrade() {
                commit_through(&consumer, count);
            }
        };
        (items, durable)
    }
}
```

`next_item` and `commit_through` are your own code. `commit_through` commits
the position after the item of that count. The function holds the consumer
weakly, so a dropped stream still drops the consumer.

The host calls the function with a count. It has stored the first `count`
items of the iterator and does not need them again after a restart. The count
does not include keepalive items (the empty string), and it never goes down. Commit the
position there and nowhere else.

When the host calls it depends on where the reactor runs:

- With a state store in the database (a server with `--single-trust`, or an
  embedded runner), when the stored state of the reactor has the event.
- In a worker on an agent, when the server has stored the checkpoint that
  covers the event.
- With no state store, when the reactor takes the event.

The count can come late: a reactor at its queue cap takes no event, and a failed
state write gives no count. The next successful write covers those events.

After a restart the source reads again a message that the host did not store,
so delivery is at least once. `acked = true` is valid only with `mode = stream`.

The stream accumulator interface is version 2. A host of this release does
not load a stream provider built for interface version 1. Build the provider
again with the `cloacina-macros` and `cloacina-constructor-contract` of this
release. A member with no `acked` needs no source change.

## Worked examples

- `providers/cloacina-provider-fs`, used by `examples/constructor-contract/fs-grant-demo` (`cargo run` in the demo crate).
- `providers/cloacina-provider-kafka` (native, stream accumulator), used by `examples/features/computation-graphs/cg-feature-tour` (`angreal demos features cg-feature-tour`).
- One reference provider for each other kind, in `examples/constructor-contract/`: `cloacina-provider-sensor` (trigger), `cloacina-provider-extract` (accumulator) and `cloacina-provider-quorum` (reactor).
