# First-Party Providers

Constructor providers: crates a workflow author imports as ordinary Cargo
dependencies and instantiates with bound config via
`constructor!(from = "<name>@<version>", ...)`. The **workflow package** is what
gets compiled; the compiler resolves provider crates from crates.io in
production and bundles native cdylibs during workflow compilation.

Providers version **independently** of cloacina core (ADR CLOACINA-A-0010) and are
deliberately outside the core version lockstep. They release in **waves**
(batched ceremony, independent versions — see CLOACINA-T-0872): each wave
re-certifies every provider against released core and publishes the changed
ones. This table is the tested-set record until the wave workflow regenerates
it mechanically.

## Roster

| Provider | Version | Kind | Members | Core | Status |
|---|---|---|---|---|---|
| `cloacina-provider-kafka` | 0.2.0 | native stream accumulator | `kafka_source` | core range `0.16` | 0.1.1 published (wave 2026.12.1); 0.2.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-fs` | 0.1.2 | WASM task suite | `read_file`, `write_file` | core range `>=0.14, <0.17` | 0.1.1 published (wave 2026.12.1); 0.1.2 waits for the wave after core 0.16.0 (CLOACINA-T-1763) |
| `cloacina-provider-postgres` | 0.2.0 | native task and trigger suite | `query`, `execute`, `query_to_file`, `rows_present`, `new_rows` | core range `0.16` | 0.1.0 published (wave 2026.12.1); 0.2.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-mysql` | 0.2.0 | native task and trigger suite | `query`, `execute`, `query_to_file`, `rows_present`, `new_rows` | core range `0.16` | 0.1.0 published (wave 2026.12.1); 0.2.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-duckdb` | 0.2.0 | native task and trigger suite | `query`, `execute`, `query_to_file`, `rows_present`, `new_rows` | core range `0.16` | 0.1.0 published (wave 2026.12.1); 0.2.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-http` | 0.1.1 | WASM (wasm32-wasip3) task and trigger suite | `request`, `url_matches` | core range `>=0.15, <0.17` | 0.1.0 published (wave 2026.12.1); 0.1.1 waits for the wave after core 0.16.0 (CLOACINA-T-1763) |
| `cloacina-provider-slack` | 0.1.1 | WASM (wasm32-wasip3) task suite | `post_message` | core range `>=0.15, <0.17` | 0.1.0 published (wave 2026.12.1); 0.1.1 waits for the wave after core 0.16.0 (CLOACINA-T-1763) |
| `cloacina-provider-pagerduty` | 0.1.1 | WASM (wasm32-wasip3) task suite | `trigger_incident`, `resolve_incident` | core range `>=0.15, <0.17` | 0.1.0 published (wave 2026.12.1); 0.1.1 waits for the wave after core 0.16.0 (CLOACINA-T-1763) |
| `cloacina-provider-s3` | 0.2.0 | native task and trigger suite | `get_object`, `put_object`, `list`, `copy`, `delete`, `presign_get`, `presign_put`, `new_objects` (trigger) | core range `0.16` | 0.1.0 published (wave 2026.12.1); 0.2.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-athena` | 0.2.0 | native task and trigger suite | `run_query`, `query_returns_rows` (trigger) | core range `0.16` | 0.1.0 published (wave 2026.12.1); 0.2.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-glue` | 0.2.0 | native task and trigger suite | `create_database`, `create_table`, `update_table_schema`, `get_table_schema`, `add_partitions`, `list_partitions`, `schema_changed` (trigger) | core range `0.16` | 0.1.0 published (wave 2026.12.1); 0.2.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-iceberg` | 0.3.0 | native task and trigger suite | `list_snapshots`, `append_rows`, `new_snapshot` (trigger) | core range `0.16` | 0.2.0 published (wave 2026.12.1); 0.3.0 waits for the wave after core 0.16.0 (CLOACINA-T-1734) |
| `cloacina-provider-sql-common` | 0.1.0 | support crate (not a provider) | none | none: no core dependency | 0.1.0 published on 2026-12-24, before the SQL providers |

## Seed providers (in `examples/constructor-contract/`, not yet promoted)

`cloacina-provider-extract` (accumulator: field projection),
`cloacina-provider-quorum` (reactor: N-of-M firing), and
`cloacina-provider-sensor` (trigger: file presence) are the CLOACINA-T-0825 seed set —
each the canonical generic for its kind, but stateless-only and minimally
configured. They graduate to `providers/` when there is real demand for them at
version-dep quality: promotion means ship-form deps (published
`cloacina-constructor-contract` + `cloacina-macros` version pins), a CHANGELOG,
a consumer fixture, and joining the wave roster (CLOACINA-T-0871 records the
audit that drew this line).

They already bind the **promoted** `crates/cloacina-constructor-contract` (by
path, since they are not yet published); the CLOACINA-T-0822 spike copy that used to live
at `examples/constructor-contract/constructor-contract` was deleted in
CLOACINA-T-0920 so a second, silently-divergent contract crate cannot exist. That
matters because `#[config]` binding is positional, width-sensitive bincode
reconstructed from `ConfigField` declaration order + Rust type names — a forked
contract breaks consumers invisibly.

## Conventions (the wave contract, CLOACINA-T-0872)

- Standalone crate, own `[workspace]`, own semver, excluded from the core
  workspace (`providers/*` in the root `exclude`).
- Core deps pinned to a released minor (`cloacina-constructor-contract = "0.10"`,
  `cloacina-macros = "0.10"`) — never path deps in ship form. The committed
  manifest is what the wave builds (see "The build boundary" below).
- Any PR touching `providers/<name>/src` must bump the provider version and add
  a CHANGELOG entry (config-schema changes are breaking even when no Rust
  signature moves). Enforced by the **Provider Guard** workflow
  (`scripts/provider_wave.py pr-check`).
- **Changing a provider's `runtime` is a MAJOR / breaking change** (CLOACINA-T-0920).
  `runtime` is an emission target — the same crate can build to a sandboxed
  `wasm32-wasip2` component or a native host cdylib (`[package.metadata.cloacina]
  runtime = "native"`) — but it is **part of the provider's public contract**,
  because capability `grants` are **ENFORCED** on wasm (fidius `WasiCtx` +
  `EgressPolicy`) and only **ADVISORY** on native (a native provider runs
  unsandboxed in-process with full host trust). A `wasm → native` flip therefore
  silently converts every consumer's `grants = { .. }` from a security control
  into decoration. So: flip the runtime only in a MAJOR version, say so at the top
  of the CHANGELOG entry, and expect consumers to re-pin.
  Enforced on **both** sides:
  - **Producer** — `runtime` is recorded per row in `providers/COMPAT.toml`, and
    `scripts/provider_wave.py pr-check` fails a runtime flip that is not
    accompanied by a MAJOR bump.
  - **Consumer** — `constructor!(.., runtime = "wasm" | "native")` and
    `#[reactor(.., runtime = "..")]` pin the expected tier; the load fails if the
    resolved provider disagrees. Independently, declaring `grants` against a
    provider that resolves NATIVE is a hard load error unless the author
    acknowledges it with `runtime = "native"` — so unenforced grants can never be
    reached silently.
- **A stream source commits only what the host stored** (CLOACINA-T-1323). A
  stream member that reads from a broker is marked `acked = true` and writes
  `source_acked`, which returns the items and a function. The host calls the
  function with how many items it has stored, and the source commits its
  position there and nowhere else (no auto-commit). A message the host did not
  store is read again after a restart: at least once. The stream accumulator
  interface is version 2; a provider built for version 1 does not load.
- **A stream source that can also commit by itself names the mode in the
  config field `commit`** (CLOACINA-T-1381): `after_stored`, the default
  (`#[config(default = "after_stored")]`), or `auto`. With `auto` the source
  commits with no word from the host, and its function does nothing. The host
  reads the declared `commit` of a stream accumulator. A graph runner on an
  agent stores at a checkpoint, so it refuses `auto` when the reactor loads,
  with the reason. The provider does not know where it runs.
  `cloacina-provider-kafka` has the two modes.
- Per-provider `CHANGELOG.md`; the **`certify/` harness** is the certification
  instrument: a bin crate whose cloacina deps resolve from CRATES.IO (never
  path deps, never patched) and which runs the provider E2E. Exit 0 EARNS the
  compat claim. `certify/` is `exclude`d from the published crate.
  The steps that the harnesses share (stage the provider, start a runner,
  run a workflow, schedule a trigger, read its cursor, the `main` wrapper)
  are in `providers/certify-shared/runner.rs`. A harness includes the file
  with `#[path]`. It is not a crate and the wave does not publish it.

## The wave machinery

- **`providers/COMPAT.toml`** — the tested set, machine-generated
  (`scripts/provider_wave.py compat`). One row per provider and core minor
  (`certified_core`). A row means that provider version passed its certify
  harness against that core minor from crates.io in the named wave, **at the
  recorded `runtime`**. Never hand-edit rows.
- **`angreal providers check`** — classify vs crates.io + run candidate guards.
- **`angreal providers wave`** — pre-flight a wave and print the tag commands
  (tag push stays a human step, same convention as core's release).
- **`.github/workflows/provider_release.yml`** — the wave workflow. It is
  separate from the core release workflow (`unified_release.yml`, tag `v*`).

## How a wave is cut and published

A wave publishes providers to crates.io. It does this as the core release
does: in the GitHub environment `production`, with the repository secret
`CARGO_REGISTRY_TOKEN`, with `cargo publish` for each crate. "Already
exists" is a success.

### The providers in a wave

Each `providers/cloacina-provider-*` folder with a `Cargo.toml` is in the
wave, except a support crate. You do not edit the workflow to add a provider. The manifest tells the
workflow how to certify the provider:

```toml
[package.metadata.cloacina]
runtime = "native"                # or no `runtime`: a WASM provider
wasm-target = "wasm32-wasip3"     # WASM only; the default is wasm32-wasip2
certify-services = ["postgres"]   # the default is no services
```

The values of `certify-services` are:

| Value | What the workflow starts | Variables for the harness |
|---|---|---|
| `postgres` | Postgres 16 on port 15432, user, password and database `cloacina` | `PG_TEST_HOST`, `PG_TEST_PORT` |
| `mysql` | MySQL 8.4 on port 13306, user, password and database `cloacina` | `MYSQL_TEST_HOST`, `MYSQL_TEST_PORT` |
| `kafka` | A Kafka broker in the container `cloacina-kafka` on port 9092 | `CLOACINA_KAFKA_BROKER`, `CLOACINA_KAFKA_CONTAINER` |
| `aws-emulator` | The AWS Emulator, with `angreal aws-emulator up` | the output of `angreal aws-emulator env` |

`python3 scripts/provider_wave.py matrix` shows the wave: one row for each
provider and core minor of its window (see "The release gate"), with its
runtime, target, services and candidate state.

### Support crates

A support crate holds code that more than one provider uses. It has no
members and no certify harness. Its manifest says so, and the wave does not
certify it:

```toml
[package.metadata.cloacina]
provider = false
```

`cloacina-provider-sql-common` is the support crate of the SQL providers
(duckdb, mysql and postgres): the `new_rows` poll, the connection settings
from the environment, the TLS test harness (feature `test-support`), and
`certify/harness.rs`, the steps that the certify harnesses of these providers
share. It has its own version. Before a release, a provider names it by
path and version (`{ path = "../cloacina-provider-sql-common", version = "0.1" }`).
The guard refuses a path dependency, so the wave prep changes it to the
version only, as it does for the core crates.

The wave publishes support crates itself (CLOACINA-T-1593):

- A support crate is a candidate when its local version is not on
  crates.io (`python3 scripts/provider_wave.py support`).
- A tag run publishes each candidate first, in the job `support-publish`:
  `cargo publish` in its folder, in the environment `production`, with the
  repository secret `CARGO_REGISTRY_TOKEN`. "Already exists" is a success.
  The job then waits until the crates.io index serves the new version
  (`support-wait`, at most 15 minutes).
- No certify leg starts before that job ends. The legs resolve the support
  crate from crates.io, as they do core. A leg whose provider needs a
  support crate version that crates.io does not have fails at the step
  "support crates" (`support-check`). The other providers go on.
- A dry run publishes nothing. The job `support-dry-run` runs
  `cargo publish --dry-run` for each candidate. A leg whose provider needs a
  support crate that is not on crates.io certifies against its local folder:
  `support-patch` writes a `[patch.crates-io]` for that support crate alone
  to the cargo config of the runner (`$CARGO_HOME/config.toml`), not to a
  file of the checkout, and never for core. The verdict, the notes and the
  job summary say that the leg used the local support crate.

`boundary` is not changed by this: a committed `[patch]` table, also one for
a support crate, and a path dep on core still fail it.

#### A new version of a support crate

`cargo publish` refuses a provider when a committed lock file takes a support
crate from its folder: the entry has no `source`. A lock file that you write
with the support patch has such an entry. `boundary` fails that provider in
each dry run and each tag run (CLOACINA-T-1595). The verdict names the
provider, the lock file and the support crate.

A pull request that raises the version of a support crate cannot have the
correct lock files, because crates.io does not have the version. Do these
steps:

1. Merge the pull request of the support crate.
2. Cut a wave. The tag run publishes the support crate. The wave leaves out
   each provider that has a lock file with the crate from its folder.
3. Run `cargo update --workspace` in the folder of each such lock file: the
   provider folder and its `certify/` folder.
4. Commit the lock files in a provider pull request. Each lock file then has
   the published version of the support crate.
5. Do a dry run, and cut the wave of the providers.

### The build boundary

A release builds the tagged commit as it is committed. It changes no file.

- The manifest of a provider names the published core range that it
  supports, for example `cloacina-constructor-contract = ">=0.13, <0.16"`.
  Its `certify/` manifest names the same range for `cloacina`. The lowest
  minor of the range is the provider's floor.
- To move a provider to a new core minor, change the range and the version
  of the provider in a commit, with a CHANGELOG entry. A person reviews it.
- A manifest has no path dep on `crates/*` and no `[patch]` table.
- A lock file has no support crate from its folder.

To build a provider against the core crates in `crates/` (for example
before a core release), turn on the dev patch:

```sh
python3 scripts/provider_wave.py dev-patch on    # writes providers/.cargo/config.toml
python3 scripts/provider_wave.py dev-patch off   # removes it
```

The dev patch is a `[patch.crates-io]` table to each core crate in
`crates/`. Git ignores the file. Cargo reads it when it runs in a folder
under `providers/`, so run cargo in the provider folder, not with
`--manifest-path` from the root. The patch applies only when the version
of the crate in `crates/` is in the range of the provider. Cargo shows a
warning for each patch that a provider does not use.

The release workflow never turns on the dev patch.
`python3 scripts/provider_wave.py boundary <provider-dir>` fails when the
dev patch is on, or when a manifest has a path dep on core or a `[patch]`
table. It also fails when a lock file takes a support crate from its folder.
Each wave leg runs it first, and `angreal providers wave` runs it for each
provider.

### The release gate

A provider is published only when it certifies against each core minor of
its window (CLOACINA-T-1365, decision 3 of COLLIERY-I-0699):

- The window is the provider's floor, then the next published core minors,
  at most three. Only published releases count. With 0.13 published only,
  a provider with floor 0.13 has the window [0.13]. With 0.13, 0.14, 0.15
  and 0.16 published, it has [0.13, 0.14, 0.15].
- Each minor of the window is one matrix leg. The leg resolves the lock
  files of the provider and its `certify/` harness to the newest published
  release of that minor (`provider_wave.py pin-core <provider-dir> <minor>`,
  `cargo update --precise`). It does not change a manifest, and it never
  uses the dev patch.
- The committed range must admit each minor of the window. A range that
  does not (for example `"0.13"` when 0.14 is published) fails that leg.
- One failed leg refuses the publish of the provider. The verdict names
  the core minor, for example "certify against core 0.14 failed".
- A leg that wrote no verdict is a failed leg, for example a leg that got no
  runner. The provider is not published until that leg runs and certifies.
- A provider with no floor (a path dep on core), or with no published
  minor at or above its floor, has one leg, which fails.

### The steps of one provider and core minor

1. Core window: the leg has a core minor.
2. Build boundary.
3. Support crates: in a tag run, each support crate the provider uses is on
   crates.io; in a dry run, one that is not is taken from its folder (see
   "Support crates").
4. Classify: if the local version is not on crates.io, the provider is a
   candidate.
5. Guards (candidates only): a CHANGELOG entry, no path deps, no
   `publish = false`, a range of `cloacina-constructor-contract` with a floor.
6. Resolve the core minor from crates.io (`pin-core`).
7. Certify: `cargo run --release` in `certify/`, with the services of the
   manifest.
8. Publish (candidates certified against each minor of the window): a
   separate job in the environment `production`. A required reviewer on the
   environment approves it.

A provider that fails a step is not published. The other providers
continue. A provider that is not certified when the wave is cut goes in the
next wave.

### Record

After all legs, the `record` job:

- Regenerates `COMPAT.toml` and opens a PR. It writes one row for each
  leg that passed, per provider and core minor, also when another leg of
  that provider failed (that leg still refuses its publish). A provider
  with no passing leg keeps its old rows.
- Creates the GitHub release of the wave tag. The notes give each provider
  one state: published, certified (no new version), certified (publish
  failed or not run), or left out with the step that failed.

### Cut a wave

1. Release core first, if the wave certifies against a new core minor.
2. Run `angreal providers wave`.
3. Run a dry run (see below) and read its summary.
4. Push the tag `providers-vYYYY.MM[.N]`. This is a human step. The tag run
   publishes the candidate support crates first, then certifies and
   publishes the providers. Do not publish a support crate by hand.

The tag run makes the GitHub release of the wave with `--latest=false`. The
mark "Latest" of the repository stays on a core release (`vX.Y.Z`), because
`releases/latest` is where a user finds the `cloacinactl` archives. The tag
run and the nightly run check this (`angreal release latest`). If a wave
release has the mark, put it back on the newest core release:

```sh
gh release edit vX.Y.Z -R colliery-io/cloacina --latest
```

### Dry run

A workflow dispatch with `publish` off (the default) is a dry run. It
certifies each provider against each minor of its window. For each
certified candidate, it runs
`cargo publish --dry-run`. It writes the COMPAT diff and the notes to the
job summary. It does not run the publish job, opens no PR and creates no
release. The dry run of `cargo publish` runs in the floor leg only, with the
committed lock files.

Each candidate support crate gets `cargo publish --dry-run` too. A provider
that needs a support crate that is not on crates.io yet certifies against
the local support crate (see "Support crates"). Its state in the notes ends
with "certified against the local <crate> <version>, not on crates.io". The
tag run certifies it again against the published support crate.

```sh
gh workflow run provider_release.yml --ref <branch>
```
