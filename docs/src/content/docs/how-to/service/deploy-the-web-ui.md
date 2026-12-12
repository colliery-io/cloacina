---
title: "Deploy the Web UI"
description: "Deploy the Cloacina web UI: it is embedded in cloacina-server. Run it in the demo stack, or point it at a server on a different origin."
sidebar:
  order: 65
---

The `cloacina-server` binary serves the web UI, the engine and the REST API
from one origin. There is no separate UI image, no Nginx container and no UI
Helm chart. The bundled UI does not need Cross-Origin Resource Sharing (CORS)
settings.

## Build the UI into the server

The released container image has the `embedded-ui` feature. To build from
source, install [trunk](https://trunkrs.dev) and the `wasm32-unknown-unknown`
target, then turn on the feature:

```bash
cargo build -p cloacina-server --features embedded-ui
```

The default `cargo build` serves no UI.

## Routes

- A file in `ui/dist` (for example the hashed files under `/assets/`) gets
  `Cache-Control: public, max-age=31536000, immutable`.
- All other client-routed paths get `index.html` with `Cache-Control: no-store`.
- The API paths have priority: `/v1`, `/health`, `/ready`, `/metrics` and
  `/openapi.json`. An unknown `/v1/…` path gets the JSON 404 response.

## Choose the sign-in tabs

The connect page has a tab for each sign-in method: **Username & password**
(`password`), **Key** (`key`) and **SSO** (`sso`). To choose the tabs and their
order, set `CLOACINA_UI_LOGIN_METHODS` (flag `--ui-login-methods`) to a list of
methods, separated by commas. The page opens on the first tab. For example,
SSO first and no key tab:

```bash
CLOACINA_UI_LOGIN_METHODS=sso,password
```

In the Helm chart, set `server.uiLoginMethods`, for example `[sso, password]`.

- Not set: the tabs **Username & password**, **Key** and **SSO**, and the page
  opens on **Key**.
- The page does not show **SSO** when the server has no OIDC sign-in, also
  when the list names `sso`. The server logs a warning at start in that case.
- An unknown method, an empty entry or a method listed twice stops the start
  with an error that names the setting.

The page reads the list from `GET /v1/auth/methods`. This route needs no key.
The page reads it again when you change the server URL. A server from before
this setting has no such route: the page then shows the three tabs.

This setting chooses only what the UI shows. It does not turn off a sign-in
route. An API key still works against the API, and `POST /v1/auth/local/login`
still accepts a password, also when the page shows no tab for them.

## The demo stack

`docker/docker-compose.demo.yml` starts PostgreSQL, Kafka, a Dex OpenID
Connect (OIDC) test issuer, the server and two compilers. It also starts
agents for the `public` and `acme` tenants, and harnesses that load packages
and fire executions without end.

```bash
docker compose -f docker/docker-compose.demo.yml up --build
```

Open the UI at <http://localhost:8080>. The first build is slow, because it
compiles all the Rust crates once.

## Serve the UI from a different origin

You can use the UI of one server to operate a different server (the target
server).

1. On the target server, set `CLOACINA_CORS_ALLOWED_ORIGINS` (flag
   `--cors-allowed-origins`) to the origin that users load the UI from.
2. Open the UI. On the connect screen, change the server URL to the public
   address of the target server.
3. Sign in to the target server with a tenant.
