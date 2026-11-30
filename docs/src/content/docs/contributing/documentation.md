---
title: "Documentation"
description: "How to write and maintain Cloacina documentation"
sidebar:
  order: 61
reviewer: "dstorey"
review_date: "2026-05-18"
---

This page tells you how to write and maintain the Cloacina documentation.

## Documentation structure

The docs are an [Astro Starlight](https://starlight.astro.build/) site in `docs/`, with the theme [starlight-aurora](https://github.com/colliery-io/starlight-aurora). The site follows the [Diátaxis framework](https://diataxis.fr/). The pages are in `docs/src/content/docs/`:

- `tutorials/`, `how-to/`, `explanation/`: each has one folder for each reader path. `embed/` is for the embedded library, and `service/` is for `cloacina-server`. The how-to guides for the engine primitives are in `how-to/workflows/`, `how-to/computation-graphs/` and `how-to/constructors/`. `explanation/primitives/` describes the primitives, and `explanation/engine/` describes the engine internals.
- `start/`, `embed/`, `service/`, `engine/`: the orientation pages of each path ("Start Here" in the sidebar).
- `reference/`: the hand-written reference. It has the CLI, the HTTP API, the WebSocket protocol, the configuration, the environment variables, the macros, the errors, the metrics, the glossary and troubleshooting. It also has the `python-api/` and `sdks/` folders.
- `reference/api/`: the generated API reference of the Rust crates and of the `cloaca` Python bindings. Do not edit these pages. See [Generated documentation](#generated-documentation).
- `contributing/`: this section.

Before you add a page, find its quadrant, then its reader path. A tutorial teaches one path. A how-to guide does one task. A reference page gives facts to look up. An explanation page tells why. If a page is about more than one path, put it in the most applicable path, and link to it from the other paths.

The sidebar (`docs/src/sidebar.mjs`) shows each folder as a group. The label of the group is the title of the folder's `index.md`, and `sidebar.order` sets the order. Link between pages with relative links to the route, for example `../workflows/task/`. These links work under the base path of the published site. The old Hugo addresses go to the new pages through `docs/src/redirects.json`.

## Style: Simplified Technical English

### Scope

| Pages | Style |
|-------|-------|
| `tutorials/`, `how-to/`, `reference/`, the orientation pages (`start/`, `embed/`, `service/`, `engine/`) and `contributing/` | Simplified Technical English (ASD-STE100), with the rules and terms below |
| `explanation/` | Plain, short language. An explanation page does not repeat the facts of other pages: it links to them. |
| `reference/api/` | Generated. Change the doc comments in the source, not the pages. |

### Rules

Code, commands, flags and identifiers in backticks are not words for these rules.

| ID | Rule |
|----|------|
| STE-S1 | Write one instruction in each sentence. |
| STE-S2 | Write a procedural sentence with a maximum of 20 words. |
| STE-S3 | Write a descriptive sentence with a maximum of 25 words. |
| STE-S4 | Write a maximum of 6 sentences in each paragraph. |
| STE-G1 | Use the active voice. Name who or what does the action. |
| STE-G2 | Use the present tense. |
| STE-G3 | Use the imperative for an instruction ("Set the variable."). |
| STE-G4 | Do not chain gerunds. |
| STE-G5 | Keep the articles (`a`, `an`, `the`). |
| STE-G6 | Do not write a noun cluster of more than 3 words. |
| STE-V1 | Use simple, common words, with one meaning for each word. |
| STE-V2 | Use one term for one concept. |
| STE-V3 | Use the terms in the table below. |
| STE-V4 | Write an abbreviation in full the first time that it is on a page. |
| STE-P1 | Put the condition before the instruction ("If X, do Y."). |
| STE-P2 | Put a warning before the step that it is about. |
| STE-P3 | Use numbered steps when the order is important. |

### Terms

Use the word in the first column. Do not write the words in the last column. An identifier in code keeps its real name: a `pipeline_id` column stays `pipeline_id`.

| Use | Meaning | Do not write |
|-----|---------|--------------|
| workflow | A set of tasks with dependencies | pipeline |
| execution | One run of a workflow | pipeline execution, workflow run |
| task | One unit of work in a workflow | job |
| computation graph, short "graph" | A graph of nodes that a reactor runs | reactive graph, reactive computation graph |
| traversal | One run of a computation graph | |
| node | One step of a computation graph | |
| trigger | A thing that starts an execution | |
| reactor | The part that fires a computation graph from its accumulators. Not the name of the whole subsystem. | reactive scheduler, reactive subsystem |
| accumulator | A thing that collects events for a reactor | |
| package | A unit that you build and upload. Write "archive" only for the file format. | bundle |
| tenant | An isolated part of one server | organization, org, workspace ("verification org" only for `--verification-org-id`) |
| server | `cloacina-server` | control plane |
| compiler | `cloacina-compiler` | builder |
| agent | `cloacina-agent` | execution agent, worker node |
| worker process | A process that an agent starts to run tasks | |
| runner | `DefaultRunner` | |
| API key | The key that a client sends to the server | token, PAT ("token" only for an OIDC token or a WebSocket ticket) |
| context | The data that tasks share in an execution | |

Use these verbs: fire, claim, dispatch, reconcile, compile, sign, verify, provision, revoke.

### Run the check

The script `.angreal/ste_check.py` finds the rule breaks that a program can find. It finds long sentences, long paragraphs, the passive voice, chained gerunds and the terms that you must not write. Some findings are false hits.

- Check all pages: `angreal docs ste`, or `python3 .angreal/ste_check.py` without angreal.
- List the findings of one page: `angreal docs ste --report <page>`. The path of the page starts under `docs/src/content/docs/`, for example `how-to/service/manage-secrets.md`.

The docs workflow (`.github/workflows/docs.yml`) runs the check on each pull request that changes the docs. The check fails when a page has more findings than its count in `docs/ste-baseline.json`. A page that is not in the baseline has a count of zero. The counts only go down. When you remove findings, lower the counts with `angreal docs ste --update`, and commit the baseline. Do not raise a count.

## Generated documentation

Two parts of the docs come from the source. Before you edit, know which part you change.

### 1. plissken writes `docs/src/content/docs/reference/api/`

The [plissken](https://github.com/colliery-io/plissken) tool writes all of `reference/api/`, with its overview page (`reference/api/index.md`):

- **Configuration**: `plissken.toml` at the root of the repository, with `template = "starlight"`. It lists the Rust crates (`crates/cloacina`, `crates/cloacina-computation-graph`, `crates/cloacina-workflow`, `crates/cloacina-python`). It also lists the Python package `cloaca`, which plissken reads from the PyO3 binding source in `crates/cloacina-python/src`.
- **Command**: `angreal docs api` runs `plissken render` from the root of the project. plissken writes `index.md`, one page for each module, and `_sidebar.mjs` (the sidebar group) into `docs/src/content/docs/reference/api/`. Git ignores this folder: do not commit it. plissken does not write private items. The Python API is one page, `cloaca`, in the order of the `#[pymodule]` of the bindings.
- **Install**: get plissken 0.2.1 from its [release](https://github.com/colliery-io/plissken/releases/tag/v0.2.1), or run `cargo install plissken --version 0.2.1 --locked`. The docs tasks fail when plissken is missing or has a different version.
- **Removed pages**: when a module goes away, plissken deletes its page. Add the old address to `docs/src/redirects.json`, with the nearest page as the target.
- **CI**: the docs workflow renders the pages before each build, on pull requests and on the Pages deploy. Locally, `angreal docs build` and `angreal docs serve` render them first.
- **Doc links**: write a rustdoc link to another crate in the intra-doc form, `` [`cloacina_workflow::Context::secret`] ``. Do not write `[text](cloacina_workflow::Context::secret)`: plissken copies that link without a change, and the link breaks on the page.

### 2. utoipa writes `docs/public/openapi.json`

The server's utoipa annotations give the REST API specification:

```bash
cargo run -p cloacina-server --bin cloacina-server -- emit-openapi > docs/public/openapi.json
```

The committed specification is the public API contract. The CI workflow (`.github/workflows/ci.yml`) runs `angreal docs spec-check`. This task emits the specification again and compares it with `docs/public/openapi.json`. If you change a server route or a type of `cloacina-api-types`, emit the specification again and commit it. Otherwise the check fails. The check sees only the routes that have utoipa annotations, so annotate each new route.

### 3. The authorization tables

The route and role tables of `reference/authorization.md` come from the authorization table of the server (`crates/cloacina-server/src/routes/authz.rs`). CI runs `angreal docs authz-table-check`, which fails when the page and the table are different. To write the tables again, run:

```bash
CLOACINA_UPDATE_AUTHZ_DOC=1 cargo test -p cloacina-server --lib the_authorization_reference_page
```

## Links to the API reference

To name an API item, link to the page of its module in `reference/api/` with a relative link. Each item has a fixed anchor:

| Item | Anchor |
|------|--------|
| Rust struct | `#struct.Name` |
| Rust enum | `#enum.Name` |
| Function | `#fn.name` |
| Method | `#Type.method` |
| Python class | `#class.Name` |

For example, from a page in `explanation/engine/`:

```markdown
[`cloacina::models`](../../../reference/api/rust/cloacina/models/)
[`Context`](../../../reference/api/rust/cloacina-workflow/context/#struct.Context)
```

## Pages: Markdown and MDX

Write a page in Markdown (`.md`). If a page uses a Starlight component, such as `<Tabs>`, write it in MDX (`.mdx`). In MDX text, write `{`, `}` and `<` as `\{`, `\}` and `&lt;`. Use the Starlight asides (`:::note`, `:::tip`, `:::caution`, `:::danger`) for hints. Use a `mermaid` code block for a diagram.

Write facts only. If you did not verify a detail, do not put it on the page. Put it in the pull request.

## Review

Before you open a pull request, do these checks:

1. Compare each fact with the code: names, routes, flags, environment variables, defaults and examples.
2. Make sure that the links work.
3. Run `angreal docs ste` and remove the findings that you can.
4. Run `angreal docs build`. The task builds the site into `docs/dist`.
5. If you changed a server route or an API type, run `angreal docs spec-check`.

One more contributor reviews each change to the docs.

## Docs tasks

| Task | What it does |
|------|--------------|
| `angreal docs serve` | Renders the API reference, then starts the Astro dev server with live reload (`http://localhost:4321` by default). |
| `angreal docs build` | Renders the API reference, then builds the site into `docs/dist`. |
| `angreal docs api` | Renders the API reference only. |
| `angreal docs clean` | Deletes `docs/dist` and the Astro cache (`docs/.astro`). |
| `angreal docs ste` | Runs the STE check against the baseline. Takes `--report <page>` and `--update`. |
| `angreal docs coverage` | Checks that each environment variable, audit action and API error code in the code has a row in its reference page. CI runs it in the docs workflow. |
| `angreal docs spec-check` | Compares `docs/public/openapi.json` with a new `emit-openapi` output. |
| `angreal docs authz-table-check` | Compares the tables of the authorization reference page with the authorization table. |

`serve` and `build` need Node 22 or later. If `docs/node_modules` does not exist, they run `npm ci` first.
