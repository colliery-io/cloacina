---
title: "Rust SDK (`cloacina-client`)"
description: "cloacina-client — typed Rust client for cloacina-server"
sidebar:
  order: 10
  label: "Rust SDK"
---

`cloacinactl` uses this client. The project publishes it as a crate. The data transfer objects (DTOs) come from `cloacina-api-types`. The handlers of the server use the same crate for their responses, thus the request and response shapes always agree. Pin the crate to the version of your server: the project supports SDK `X.Y.Z` only on `cloacina-server X.Y.Z`.

## Tutorial: execute a workflow and follow its events

```toml
[dependencies]
cloacina-client = "0.12"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
futures-util = "0.3"
serde_json = "1"
```

```rust
use cloacina_client::ClientBuilder;
use futures_util::StreamExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = ClientBuilder::new("http://localhost:8080")
        .api_key(std::env::var("CLOACINA_API_KEY")?)
        .tenant("public")
        .build()?;

    let accepted = client
        .execute_workflow("my_workflow", serde_json::json!({"input": 42}))
        .await?;
    println!("scheduled {}", accepted.execution_id);

    let mut events = std::pin::pin!(client.follow_execution_events(&accepted.execution_id));
    while let Some(event) = events.next().await {
        println!("{}", event?);
    }
    Ok(())
}
```

## How-to

**Authenticate from a `cloacinactl` profile.** `ClientBuilder` reads `~/.cloacina/config.toml`. It resolves the `env:` and `file:` key schemes in the same way as the CLI.

```rust
let client = cloacina_client::ClientBuilder::from_cloacinactl_profile(None, Some("prod"))?
    .build()?;
```

**List executions.** The Rust SDK has no iterator for all pages. Set `limit` and `offset` in the query.

```rust
use cloacina_client::types::ListExecutionsQuery;

let page = client
    .list_executions(
        &ListExecutionsQuery { status: Some("Failed".into()), limit: Some(100), ..Default::default() },
        None,
    )
    .await?;
```

**Read the audit record.** Use `list_tenant_audit` with a tenant admin key to read one tenant. Use `list_audit` with a platform admin key to read all tenants.

```rust
use cloacina_client::types::ListAuditQuery;

let page = client
    .list_tenant_audit(
        &ListAuditQuery { action: Some("package.upload".into()), limit: Some(50), ..Default::default() },
        None,
    )
    .await?;
// page.next_cursor is the `cursor` of the next (older) page.
let every_tenant = client
    .list_audit(&ListAuditQuery { tenant: Some("acme".into()), ..Default::default() })
    .await?;
```

The filters are `action`, `actor`, `since`, `until`, `limit` and `cursor`. Refer to [Read the Audit Record](../../../how-to/service/security/audit-record/).

**Handle errors by kind.** `ClientError` maps the HTTP status and the `{error, code}` envelope to a variant:

```rust
use cloacina_client::ClientError;

match client.get_workflow("missing", None).await {
    Err(ClientError::NotFound(msg)) => eprintln!("not found: {msg}"),
    Err(ClientError::Auth(detail)) => eprintln!("check the API key: {detail}"),
    other => { other?; }
}
```

`ClientError::Auth` (401, 403) and `ClientError::InvalidRequest` (400, 422) hold an `ApiErrorDetail`. It holds the `message` and the `code` of the server. `ClientError::code()` gives the code of these two variants and of `ClientError::Server`. Use the code to identify a refusal, because the message text can change:

```rust
match client.upload_workflow_signed(package, &signature, None).await {
    Err(e) if e.code() == Some("untrusted_signer") => { /* add the key */ }
    other => { other?; }
}
```

**Subscribe to raw delivery pushes.** This method accepts any recipient, not only execution events:

```rust
use cloacina_client::SubscribeOptions;
let stream = client.subscribe_delivery("exec_events:<id>", SubscribeOptions::default());
```

The stream reconnects, removes duplicates by row id, and sends the acks. If the server closes the connection with code `4426` (protocol version mismatch), the stream ends with `ClientError::ProtocolVersion`.

## Reference

- API docs: `cargo doc -p cloacina-client` or [docs.rs](https://docs.rs/cloacina-client)
- Wire contract: [OpenAPI document](../../../openapi.json), [WebSocket protocol](../../websocket-protocol/)
- Error and exit rules that the CLI also uses: [API error envelope](../../api-error-envelope/)
