---
title: "Embedded Web UI"
description: "Serve the web UI from the cloacina-server binary: one origin, no extra container."
sidebar:
  order: 45
---

`cloacina-server` can serve the web UI (the `cloacina-ui` Leptos app). One
binary then gives the engine, the REST API and the web UI from one origin.
You do not need an Nginx container. The bundled UI does not need
Cross-Origin Resource Sharing (CORS) settings.

## Turn on the UI

The released `cloacina-server` container image has the `embedded-ui` feature.
To build from source, turn on the feature:

```bash
cargo build -p cloacina-server --features embedded-ui
```

A build with the feature needs the WebAssembly toolchain. The `build.rs`
script runs `trunk build --release` in `ui/` and embeds `ui/dist` in the
binary. Install [trunk](https://trunkrs.dev) and the `wasm32-unknown-unknown`
target:

```bash
rustup target add wasm32-unknown-unknown
cargo install --locked trunk
```

Each build with the feature builds the UI again when the UI sources change.
Thus the binary cannot contain an old UI. The default `cargo build` does not
run trunk and serves no UI. The server build does not use Node.

A container build can build `ui/dist` in a separate trunk stage. In this case,
set `CLOACINA_EMBEDDED_UI_SKIP_NPM=1`. Then `build.rs` uses the existing
`ui/dist` and does not run trunk. The variable name comes from an earlier npm
build.

## Behavior

- A path that matches a file in `ui/dist` (for example, the hashed files
  under `/assets/`) gets the file with
  `Cache-Control: public, max-age=31536000, immutable`.
- `GET /` and all other client-routed paths (for example `/executions/abc`)
  get the single-page application (SPA) file `index.html` with `Cache-Control: no-store`.
- The API paths have priority. The UI fallback does not change paths that
  start with `/v1`, `/health`, `/ready`, `/metrics` or `/openapi.json`. An
  unknown `/v1/…` path gets the JSON 404 response, not the SPA.
- The UI uses the serving origin as its default server URL. The connect
  screen asks for a sign-in (a username and password, an API key, or single sign-on (SSO)) and
  a tenant. You can edit the server URL on the connect screen.

## Remote servers

The embedded UI can operate a different `cloacina-server`:

1. On that server, set `CLOACINA_CORS_ALLOWED_ORIGINS` to the origin of the UI.
2. On the connect screen, change the server URL to the address of that server.
