---
title: "Python SDK (`cloacina-client`)"
description: "cloacina-client — typed Python client for cloacina-server"
sidebar:
  order: 20
  label: "Python SDK"
---

> This page is about the **service client** (`pip install cloacina-client`, `import cloacina_client`). The embedded workflow runtime is the separate [`cloaca`](https://pypi.org/project/cloaca/) package.

A pinned `openapi-python-client` generates the client from the OpenAPI contract of the server. A hand-written shim wraps the generated code.

**Python version:** `cloacina-client` needs **Python 3.10 or later** (`clients/python/pyproject.toml`). The embedded runtime has a lower limit: the `cloaca` wheel is abi3 and supports **Python 3.9 or later**. Thus a Python 3.9 interpreter can write and run workflows, but it cannot use this service SDK.

## Tutorial: execute a workflow and follow its events

```bash
pip install cloacina-client
```

```python
import asyncio
import os

from cloacina_client import AsyncClient, Client

client = Client("http://localhost:8080", api_key=os.environ["CLOACINA_API_KEY"], tenant="public")
accepted = client.execute_workflow("my_workflow", {"input": 42})
print("scheduled", accepted.execution_id)

async def follow() -> None:
    aclient = AsyncClient("http://localhost:8080", api_key=os.environ["CLOACINA_API_KEY"])
    async for event in aclient.follow_execution_events(accepted.execution_id):
        print(event)

asyncio.run(follow())
```

## How-to

**Read all pages of executions.** `iterate_executions` is a sync generator. `AsyncClient.iterate_executions` is the async version.

```python
for execution in client.iterate_executions(status="Failed", page_size=100):
    print(execution.id, execution.workflow_name)
```

**Read the audit record.** Use `list_tenant_audit` with a tenant admin key to read one tenant. Use `list_audit` with a platform admin key to read all tenants. `AsyncClient` has both methods too.

```python
page = client.list_tenant_audit(action="package.upload", limit=50)
while page.next_cursor is not None:
    page = client.list_tenant_audit(action="package.upload", limit=50, cursor=page.next_cursor)
every_tenant = client.list_audit(tenant="acme", since="2026-11-01T00:00:00Z")
```

The filters are `action`, `actor`, `since`, `until`, `limit` and `cursor`. Refer to [Read the Audit Record](../../../how-to/service/security/audit-record/).

**Handle errors.** `CloacinaApiError` holds the HTTP status and the error envelope:

```python
from cloacina_client import CloacinaApiError

try:
    client.get_workflow("missing")
except CloacinaApiError as e:
    print(e.status, e.code, e.message)  # 404 workflow_not_found ...
```

**Subscribe to raw delivery pushes.** Only `AsyncClient` has the WebSocket methods.

```python
async for push in aclient.subscribe_delivery("exec_events:<id>"):
    print(push.kind, push.payload_json())
```

The iterator reconnects, removes duplicates by row id, and sends the acks. If the server closes the connection with code `4426`, the iterator raises `ProtocolVersionError`. Upgrade the SDK to fix this.

The Python WebSocket methods are `subscribe_delivery` and `follow_execution_events` only. Only the TypeScript SDK has a helper for the operational metrics stream (`followOpsMetrics`). In Python, call `subscribe_delivery` with the recipient `ops_metrics:global`. The key must have the `ops.read` permission. A tenant key gets the metrics of its tenant. A platform admin key gets the metrics of all tenants.

**Use the generated client.** If the shim has no helper for an endpoint, use `client.generated`. It is the generated `openapi-python-client` client.

## Reference

- Wire contract: [OpenAPI document](../../../openapi.json), [WebSocket protocol](../../websocket-protocol/)
- Generated models: `cloacina_client.models`
- Regeneration with the pinned generator: refer to `clients/python/README.md` in the repository
