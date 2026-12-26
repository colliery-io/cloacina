# cloacina-ui

The Cloacina web UI: a tenant-scoped control plane (CLOACI-I-0117), written in
[Leptos](https://leptos.dev) as a client-side app and compiled to wasm with
[trunk](https://trunkrs.dev) (CLOACI-I-0141).

There is no separate UI service. `cloacina-server`, built with the
`embedded-ui` feature, embeds `ui/dist` and serves the UI at the root of its
own origin, next to the REST API. Paths under `/v1`, `/health`, `/ready`,
`/metrics` and `/openapi.json` stay API; every other path serves the app.

This crate is not a member of the root cargo workspace, so wasm dependencies
never enter the server build.

## Develop

Install `trunk` and the wasm target:

```bash
cargo install trunk
rustup target add wasm32-unknown-unknown
```

Run the demo stack (server on `http://localhost:8080`), then serve the UI with
live reload:

```bash
docker compose -f docker/docker-compose.demo.yml up --build
cd ui && trunk serve   # http://localhost:5173
```

A debug build prefills and connects to the demo server
(`http://localhost:8080`, the demo bootstrap key, tenant `public`); see
`src/config.rs`. A release build uses its own origin.

## Build

```bash
trunk build --release                                         # ui/dist
cargo build -p cloacina-server --features embedded-ui         # runs trunk itself
```

The `Dockerfile` builds `ui/dist` in a trunk stage and sets
`CLOACINA_EMBEDDED_UI_SKIP_NPM=1` so the server stage embeds it without
running trunk again.

## Test

Node is used only for the Playwright tests (`e2e/`) and the seed harness
(`harness/`).

```bash
angreal test ui-e2e               # full lane: builds, starts a server, runs Playwright
angreal test ui-e2e --smoke       # @smoke subset
```

The lane starts the Postgres of `.angreal/docker-compose.yaml` and uses its
own database there, `cloacina_ui_e2e`. It drops and creates that database on
each run, and it drops the role `acme`. It does not touch the database
`cloacina`. If a different database of that Postgres uses the role `acme`,
the lane stops before it starts the server.

To run the lane on a different database, give its address. The lane then
starts no Postgres and drops nothing, so the database must be empty and its
Postgres must have no role `acme`:

```bash
angreal test ui-e2e --database-url postgres://cloacina:cloacina@localhost:25432/scratch
CLOACINA_UI_E2E_DATABASE_URL=postgres://... angreal test ui-e2e
```

The full lane also starts Dex from `.angreal/docker-compose.yaml` and gives
its server the OIDC settings. `e2e/oidc-sign-in.spec.ts` signs in through
Dex as `alice@acme.com`, whom the allowlist of the lane maps to the tenants
`public` and `acme`. The visual run has no OIDC, so the shot of the connect
screen has no SSO tab.

Component tests (`e2e-component/`) need no server. Playwright starts
`trunk serve` with the `e2e-fixtures` feature, which adds test pages (such as
`/e2e/markdown`) to a build in `dist-e2e/`. A shipped build has no test pages.

```bash
angreal test ui-component         # installs chromium, then runs them
npm run e2e:component             # or: npx playwright test -c playwright.component.config.ts
```

The UI Checks job of CI runs `angreal test ui-component`.

### Visual suite

`e2e/visual.spec.ts` takes a 1440x900 shot of each main page, and a 390x844
shot of Overview (the shell on a phone), in the light, dark and hyper themes
and compares it with a committed baseline in
`e2e/visual.spec.ts-snapshots/`. The baselines are per platform: the
`-darwin` images are made on a Mac, the `-linux` images by the
`UI Visual Regression` workflow.

```bash
angreal test ui-e2e --visual                      # compare with the baselines
angreal test ui-e2e --visual --update-baselines   # write the baselines again
```

The lane seeds three executions and waits until each has ended before it
takes the shots, so each run shows the same pages. The spec masks only the
text that changes between two runs: relative times, execution ids, durations
(the task table of the workflow page included) and the build times on
Overview. `e2e/visual.css` gives each masked
inline text a fixed width, so a mask has the same size on each run. A shot
fails when one pixel differs.

Refresh the baselines after a change that you want to show on a page: a new
layout, a colour, a word, a version number. Do not refresh them to make a
failing shot pass that you did not mean to change. To refresh:

1. Delete the darwin images: `rm ui/e2e/visual.spec.ts-snapshots/*-darwin.png`.
2. Run `angreal test ui-e2e --visual --update-baselines` on a Mac.
3. Open the new images and check that each shows the page you expect.
4. Run `angreal test ui-e2e --visual` and check that it passes.
5. Commit the images. On the branch, run the `UI Visual Regression` workflow
   with `update_baselines = true`. It commits the linux images to the branch.

A failed shot writes the expected, actual and diff images to
`ui/test-results/`.

## Package docs: markdown and Mermaid

`markdown.rs` has the `Markdown` component (`<Markdown source=... />`; a
`String` or a signal). It renders markdown with `pulldown-cmark`: raw HTML
shows as text, and a link or image keeps its URL only for `http`, `https`,
`mailto` or a relative URL. A code block of language `mermaid` is drawn as a
diagram by Mermaid in strict security mode, in the colours of the active theme
(light, dark or hyper). A diagram that is not valid shows its source and an
error line.

The workflow page shows the workflow doc in its Docs tab. A click on a
task in the task graph (Operational history) opens a panel with the task's
`what` and `why`.

The execution page opens the same panel: a click on a task in its task
graph, or on the task name in its task table. The panel shows the docs of
the version the execution ran: the page reads
`GET .../workflows/{name}/versions/{version}` for the entry of `packages` of
the execution. When the execution names no version, the server has no such
version (404), or the version has another `id` than the `package_id` of the
execution (deleted and uploaded again), the panel says that the docs are not
available.

The graph page shows the graph doc in its Docs tab. A click on a reactor
or accumulator node in the topology (Live) opens the panel with the node's
`what` and `why`.

The panel is `DocPanel` in `components.rs`. For a task or a node with no doc,
it shows one line with a link to the author guide. A workflow or a graph with
no doc shows `NoDocs` in its Docs tab: where to write the doc, and the same
link. The link is `AUTHOR_GUIDE_URL` in `components.rs`: the address of the
page `how-to/service/document-a-package` on the published docs site. The
server does not serve the docs, so the link is absolute and opens in a new
tab.

Mermaid 12.4.1 (MIT, `vendor/mermaid-12.4.1/LICENSE` and
`THIRD_PARTY_NOTICES`) is the ESM build of the npm package `mermaid`
(`dist/mermaid.esm.min.mjs` and `dist/chunks/mermaid.esm.min/*.mjs`, no source
maps), committed as is. `index.html` copies it to `dist/mermaid-12.4.1/`;
`markdown.js` imports it from there the first time a doc has a diagram, so it
works offline and other pages do not load it. To update it, replace the
directory, and change the version in `index.html` and `markdown.js` (a unit
test checks that they agree).

## Links, URL state and titles

`nav.rs` has what the pages share to link to each other.

- A row of the Executions, Workflows and Triggers tables is a `<tr>` with the
  classes `cl-table__row--click app-linkrow`, and one `<a class="app-rowlink">`
  in it. The link covers the row (`style/app.css`), so a click on the row
  opens it and the browser can open it in a new tab. The other links and the
  buttons of the row stay above it.
- A workflow page is at its package name. `use_workflow_packages` gives the
  package of each workflow, and `WorkflowLink` is a workflow name that links
  to the page.
- A page with tabs keeps the selected one in `?tab=`: `use_url_tab` reads it
  and `url_tabs` makes each tab a link. The first tab is the URL with no
  `?tab=`. The workflow and graph pages use it.
- Executions keeps its filters in `?status=`, `?workflow=` and `?offset=`.
- `PageTitle` sets the browser title from the path, with `page_title`:
  the page or the item, then "Cloacina".

## The shell

`shell.rs` puts each page in Aurora's `AppShell`. The top bar has the brand,
the tenant switcher, the breadcrumb (`breadcrumb.rs`) and the health control.
The sidebar has the destinations only.

- The breadcrumb is the trail of the path. An execution page follows how the
  operator arrived: the shell keeps the path before each move inside the app,
  and an execution opened from a workflow page or a trigger page shows that
  page as its parent. A move from one execution to another keeps the trail,
  except a move from the list pane of the split view. Any other way in, a
  reload or a new tab shows Executions as the parent.
- The health control reads `health::use_component_rows`, the rows of the
  Health page: "Healthy", or the count of the rows that are a fault or a
  warning (`health::PlatformHealth`). `ops.rs` marks the server as not
  answering when its ops socket closed and no frame came for 10 seconds
  (`ops::LOST_AFTER_MS`); the control then shows a fault.

## Split view

`split.rs` has `SplitSection`, the parent route of Executions, Workflows,
Triggers and Graphs (`app.rs`). At the list path (`/executions`) it shows the
full-width list. With an item open (`/executions/{id}`) it shows the list as a
pane on the left (264 px) and the item on the right. The pane stays mounted
while the item changes, so it keeps its scroll position.

- The section keeps the query of its list while the operator stays in the
  section, and the pane lists with it. A section opened at an item (a link,
  a reload, another page) has a pane with no filter.
- The open row has `aria-current="page"`. When the pane first draws the row
  of a newly open item and the row is out of view, the pane scrolls it to the
  middle, once. The rows have fixed line heights (`style/app.css`), so the
  swap of the web fonts after the first paint does not move the row.
- Up and Down on a row open the row before or after it
  (`breadcrumb::mark_list_move` first, so the breadcrumb of an execution
  opened from the pane is Executions / execution).
- The toggle hides the pane to a 36 px rail. `sessionStorage`
  (`cloacina.listPane`) keeps the choice for the tab.
- At 768 px and below the pane is hidden (`style/app.css`).
- The doc panel (`DocPanel`) is a drawer over the page, so it opens over the
  item.

## Search

`search.rs` has the search control of the top bar and the palette it opens
(Aurora's `Modal`), on a click, `/` (not while the focus is in a field) or
Cmd-K / Ctrl-K. `search` matches a query against the records and gives the
results in groups: pages, workflows, executions, triggers, graphs, and the run
actions when the query is `run` or starts with `run `. Each word of the query
must match a field; a match in a name ranks before a match in a doc.

The palette reads its data each time it opens: the lists of workflows,
triggers and graphs, and the newest 200 executions. The API has no filter by
id prefix, so an execution is found by its id only when it is one of those.
The docs come from the workflow page and the graph page (`get_workflow`,
`get_graph`), at most four requests at a time, until a reload or a change of
tenant. The docs of a workflow are kept for its package id, version and tasks.
The graph list has no version, so the docs of a graph are kept for its nodes
and for the id and version of the package that holds its source (the
`source_package` of the graph page). A change of either reads the page again.
Typing sends no request.

A result is a link, so a Cmd-click opens it in a new tab; Cmd-Enter does the
same from the field. A run action opens `RunWorkflowModal`.

## Layout

```
src/
  main.rs, app.rs   entry point and route map
  config.rs         runtime config (server URL, demo prefill)
  auth.rs           connection state, API key and tenant, hand-off to a new tab
  shell.rs          authenticated shell (top bar, sidebar, tenant, health)
  breadcrumb.rs     the breadcrumb of the top bar
  split.rs          the split view: a list beside the open item
  search.rs         the search control and palette
  nav.rs            links between pages, tabs in the URL, browser title
  components.rs     shared components
  markdown.rs, .js  the Markdown component (package docs, Mermaid)
  data.rs, ops.rs   API calls through cloacina-client
  routes/           one module per view
style/              app.css
design/             Aurora design reference
vendor/             Mermaid, bundled (MIT)
e2e/                Playwright specs
e2e-component/      Playwright component tests (no server)
harness/            seed / demo workload driver
```
