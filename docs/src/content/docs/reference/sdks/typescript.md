---
title: "TypeScript SDK (`@cloacina/client`)"
description: "@cloacina/client — typed TypeScript client for cloacina-server (Node + browser)"
sidebar:
  order: 30
  label: "TypeScript SDK"
---

A pinned `openapi-typescript` generates the types. The small `openapi-fetch` runtime sends the requests, and a hand-written shim wraps them. The SDK runs on Node 20 or later and in modern browsers. It ships as ESM and as CJS.

:::note[Not on the npm registry]
The project does **not publish** `@cloacina/client` to npm. It is in the repository at
[`clients/typescript`](https://github.com/colliery-io/cloacina/tree/main/clients/typescript).
A CI drift check keeps it in lockstep with the server. Install it from the
repository:

```bash
git clone https://github.com/colliery-io/cloacina && cd cloacina/clients/typescript
npm ci && npm run build && npm pack   # yields cloacina-client-<version>.tgz
npm install /path/to/cloacina-client-<version>.tgz   # in your project
```
:::

## Tutorial: execute a workflow and follow its events

```ts
import { CloacinaClient, followExecutionEvents } from "@cloacina/client";

const client = new CloacinaClient({
  baseUrl: "http://localhost:8080",
  apiKey: process.env.CLOACINA_API_KEY!,
  tenant: "public",
});

const { execution_id } = await client.executeWorkflow("my_workflow", {
  context: { input: 42 },
});

for await (const event of followExecutionEvents(client, execution_id)) {
  console.log(event);
}
```

## How-to

**Use the SDK in a browser.** Do these two steps:

1. Turn on Cross-Origin Resource Sharing (CORS) on the server: `--cors-allowed-origins https://your-ui.example.com` (or `CLOACINA_CORS_ALLOWED_ORIGINS`). CORS is off by default.
2. Know the risk of an API key in a browser. Use it only for first-party admin UIs. The key is visible in the browser developer tools, so never give one to untrusted users. A WebSocket upgrade never sends the key. For each connection, the SDK gets a single-use ticket that is valid for 60 seconds.

**Read all pages of executions:**

```ts
for await (const execution of client.iterateExecutions({ status: "Failed" })) {
  console.log(execution.id, execution.workflow_name);
}
```

**Read the audit record.** Use `listTenantAudit` with a tenant admin key to read one tenant. Use `listAudit` with a platform admin key to read all tenants.

```ts
let page = await client.listTenantAudit({ action: "package.upload", limit: 50 });
while (page.next_cursor != null) {
  page = await client.listTenantAudit({ action: "package.upload", limit: 50, cursor: page.next_cursor });
}
const everyTenant = await client.listAudit({ tenant: "acme", since: "2026-11-01T00:00:00Z" });
```

The filters are `action`, `actor`, `since`, `until`, `limit` and `cursor`. Refer to [Read the Audit Record](../../../how-to/service/security/audit-record/).

**Handle errors.** `CloacinaApiError` holds the HTTP status and the error envelope:

```ts
import { CloacinaApiError } from "@cloacina/client";

try {
  await client.getWorkflow("missing");
} catch (e) {
  if (e instanceof CloacinaApiError) console.log(e.status, e.code, e.message);
}
```

**Node 20:** the WebSocket wrapper uses the platform `WebSocket`. Node 21 and later and browsers have it. On Node 20, give an implementation:

```ts
import { WebSocket } from "ws";
followExecutionEvents(client, id, { webSocket: WebSocket as never });
```

**Stream operational metrics.** Only the TypeScript SDK has this helper. `followOpsMetrics(client, options)` gives snapshots of the server, compiler, fleet and reconciler metrics from the `ops_metrics:global` recipient.

The key must have the `ops.read` permission. A tenant key gets the metrics of its tenant. A platform admin key gets the metrics of all tenants. Show the most recent snapshot.

```ts
import { followOpsMetrics } from "@cloacina/client";

for await (const snapshot of followOpsMetrics(client)) {
  render(snapshot); // latest wins
}
```

**Use the typed client.** If the shim has no helper for an endpoint, use `client.api`. It is the typed `openapi-fetch` client.

```ts
const { data } = await client.api.GET("/v1/health/graphs");
```

## Reference

- Wire contract: [OpenAPI document](../../../openapi.json), [WebSocket protocol](../../websocket-protocol/)
- Generated types: `generated/types.ts` in the package (`paths` and `components` exports)
- Regeneration with the pinned generator: refer to `clients/typescript/README.md` in the repository
