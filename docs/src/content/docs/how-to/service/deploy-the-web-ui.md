---
title: "Deploy the Web UI"
description: "Deploy the Cloacina web UI: it is embedded in cloacina-server. Run it in the demo stack, or point it at a server on a different origin."
sidebar:
  order: 65
---

The `cloacina-server` binary contains the Cloacina web UI. One binary gives
the engine, the REST API and the web UI from one origin. You do not need a
separate Nginx container. The bundled UI does not need Cross-Origin Resource
Sharing (CORS) settings. There is no separate UI image and no UI Helm chart.

For how the embedded UI works (the `embedded-ui` feature, routes, caching),
see [Embedded Web UI](../embedded-ui/). This guide shows the demo stack and
how to use the UI with a server on a different origin.

## The demo stack

`docker/docker-compose.demo.yml` is a self-contained demo profile. It starts
these services:

- PostgreSQL, Kafka and a Dex OpenID Connect (OIDC) test issuer.
- The server. The server also serves the UI.
- Two compilers and a one-shot `fixtures` service that packs the demo packages.
- Two one-shot seed harnesses (`harness`, `harness-acme`). Each loads packages
  into a tenant and fires some executions.
- A `driver` harness in loop mode. It fires an execution every 60 seconds.
- A `producer` harness. It sends a continuous event stream to the accumulators
  of the demo graphs.
- Agents for the `public` and `acme` tenants.

Start the stack:

```bash
docker compose -f docker/docker-compose.demo.yml up --build
```

Open the UI at <http://localhost:8080>. The dashboard and the live execution
view always show activity. The first build is slow, because it compiles all the
Rust crates once.

## Serve the UI from a different origin

You can use the UI of one server to operate a different server (the target
server).

1. On the target server, set `CLOACINA_CORS_ALLOWED_ORIGINS` (flag
   `--cors-allowed-origins`) to the origin that users load the UI from.
2. Open the UI. On the connect screen, change the server URL to the public
   address of the target server.
3. Sign in to the target server as usual, with a tenant.

## Version lockstep

The server binary contains the compiled UI. Thus the UI always has the same
version as the server. CI also runs `scripts/check_sdk_versions.py`. This
script checks that `ui/package.json` has the version of the root `Cargo.toml`.
