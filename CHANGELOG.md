# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

A change that is not in a release yet is under `## [Unreleased]` or in an
entry file of [`changelog.d/`](changelog.d/README.md).

## [Unreleased]

### Changed (breaking)

### Upgrade notes

## [0.16.0] - 2026-12-30

### Added

- **Type stubs for the `cloaca` wheel** (CLOACINA-T-1584). The wheel has
  `cloaca/__init__.pyi` and `cloaca/py.typed`, so type checkers and editors
  see the types of its public names. The Python test suite compares the
  stubs with the built module (mypy `stubtest`) and checks an example with
  `mypy --strict`.
- **The memberships of a sign-in** (CLOACINA-T-1598).
  `POST /v1/auth/memberships` takes one live key of an OIDC sign-in and gives
  a new key for each tenant that the allowlist maps the identity to now. Each
  key that the sign-in had before stops. A tenant added after the sign-in gets
  a key, and a removed tenant gets none. The time limit of the session does
  not change. The audit record gets an `auth.login` row for each tenant that
  the sign-in enters in the call. Two requests at the same time can get
  `409 login_changed`. The Rust, TypeScript and Python clients have
  `memberships`.
- **The tenant switcher works for the whole sign-in** (CLOACINA-T-1599). The
  web UI refreshes the keys of all the tenants of an OIDC sign-in together,
  so a switch to another tenant works until the sign-in session ends. A
  tenant that the sign-in gains shows in the switcher with no new sign-in,
  and a tenant that it loses goes. A tenant that you remove from the
  switcher stays removed until the next sign-in. Disconnect logs out each
  key that a sign-in made; an API key that you pasted is only forgotten.
- **A package version has a load status** (CLOACINA-T-1665). The workflow
  list, the workflow detail and the versions list have `load_status`
  (`waiting`, `loaded` or `failed`) and `load_error`. `cloacinactl package
  versions` shows the version in service as `loading` or `not loaded` with the
  reason, `package list` has a `LOAD` column, and the web UI marks the
  package.
- `register_polling_accumulator_builder_in` in `cloacina::computation_graph::packaging_bridge`
  sets a function that finds a poll function from the tenant, the package and
  the name of the accumulator (CLOACINA-T-1741).
  `register_polling_accumulator_builder` stays as it was.
- **`cloacinactl reactor list`** shows the reactors with their health, their
  fires and their owner agent (CLOACINA-T-1736).
- `AccumulatorFactory::boundary_is_json`, for an accumulator factory of your own
  in embedded use. With `true`, a subscribed workflow gets the value of the
  source as JSON.
- `cloacina::database::WriteTransaction`, for a query of your own that writes in
  a transaction. It opens a plain transaction on PostgreSQL and an immediate one
  on SQLite.

### Changed

- **The data access of the server tables is in a new crate,
  `cloacina-service-dal`** (CLOACINA-T-1587). The 20 DAL modules that only
  `cloacina-server` uses (API keys, local accounts, sign-in sessions, the
  agent fleet, pools and limits, tenant settings and declarations, retention
  and others) move out of `cloacina`. The `server-internal` feature of
  `cloacina` no longer has them. That feature is internal to the server and
  has no API promise. The database schema does not change.
- **The rotation of an agent key does not stop running tasks**
  (CLOACINA-T-1488). An agent that the Kubernetes actuator runs renews its key
  when the key is due, and does not restart. Before, a rotation rolled the
  pods of each pool, and a task that ran longer than the drain time started
  again from the beginning. The new route is `POST /v1/agent/key`. The pods of
  a pool with an agent of an older release still roll at the rotation.
- **A revoke of an agent key also revokes the keys renewed from it**
  (CLOACINA-T-1488).
- The default of `--build-rlimit-mem` (`CLOACINA_COMPILER_BUILD_RLIMIT_MEM`) is
  now `8G`, the value that the Helm chart and the server give to a tenant
  compiler (CLOACINA-T-1625). It was `4G`, too small to build the providers for
  AWS Glue and Iceberg. Each process of a build can now use up to 8 GiB of
  address space. To keep the old limit, set `--build-rlimit-mem 4G`.
- **A cancel of an execution that has ended is an error in the library**
  (CLOACINA-T-1704). `WorkflowExecution::cancel` and
  `DefaultRunner::cancel_execution` returned `Ok` when the execution had ended
  or did not exist. They now return an error that names its status. The HTTP
  route does not change: it answers `cancelled: false` with the status.
- A package can no longer import a module that is next to the package folder of
  another package (CLOACINA-T-1746). The import fails with
  `ModuleNotFoundError`. Put the module into each package that uses it.
- A package can no longer import the package folder of another package
  (CLOACINA-T-1753). Such an import worked only when the other package loaded
  first. Put the shared code into each package, or into a library that each
  package vendors.
- **`cloacinactl package pack` always archives the same files**
  (CLOACINA-T-1662). It leaves out `node_modules`, `__pycache__` and
  `.cloacina` files for each package. Before, a package with a complete
  `package.toml` outside a git checkout kept them.
- **The released `cloacinactl` binaries and `cloaca` wheels have their own
  libpq and OpenSSL** (CLOACINA-T-1602). This libpq has no Kerberos (GSSAPI)
  login and no LDAP lookup of connection parameters: build from source to use
  one of them. For `sslrootcert=system`, it reads the certificates of the
  system from `/etc/ssl`. The container images and a build from source do not
  change. The cargo feature `bundled-libpq` of `cloacinactl` and
  `cloacina-python` gives the same result in your own build.
- **The agent fleet of the server is in a new crate, `cloacina-server-fleet`**
  (CLOACINA-T-1706). `cloacina-server` depends on it, and its HTTP API, flags
  and database do not change. Do not depend on the new crate yourself: it has
  no API promise. The log lines of this code have the target
  `cloacina_server_fleet::…` in place of `cloacina_server::…`, for example
  `cloacina_server_fleet::actuator::builds`. A `RUST_LOG` directive for the old
  target keeps its effect in the server. A tool that reads the target of a log
  line must know the new one.
- **The storage layer is in a new crate, `cloacina-storage`**
  (CLOACINA-T-1680). The database connections, the migrations, the data
  access layer, the database models and the error types move out of the crate
  `cloacina`. `cloacina` depends on the new crate and has the modules at their
  old paths: `cloacina::dal`, `cloacina::database`, `cloacina::models`,
  `cloacina::error` and `cloacina::context`. Its features do not change. Do
  not depend on `cloacina-storage` yourself: it has no API promise. The
  database schema does not change.

- **The log lines of the storage layer have a new target**
  (CLOACINA-T-1680): `cloacina_storage::…` in place of `cloacina::…`, for
  example `cloacina_storage::dal::unified::context`. In the programs of
  Cloacina, in `cloacina::init_logging` and in the Python runner, a `RUST_LOG`
  directive or `daemon.log_level` for `cloacina::dal`, `cloacina::database` or
  a different moved module keeps its effect. A tool that reads the target of a
  log line must know the new one.

### Changed (breaking)

- **The server no longer rewrites stored secrets of the old form**
  (CLOACINA-T-1139). Releases 0.13.0 to 0.15.x rewrote them once at start,
  bound to their tenant and name (CLOACINA-T-1071). The server now reads the
  bound form only: a data key or a secret row in the old form is refused,
  like any row that does not decrypt. At start, the server checks the data
  key of `public` and of each tenant schema, changes no row, and logs a
  warning that names each tenant whose data key does not unwrap in the bound
  form. `SecretStore::bind_stored_rows` and `BindOutcome` are removed from
  the `cloacina` crate. `SecretStore::check_data_key(org_id, kek)` returns a
  `DataKeyState` (`NoDataKey`, `Bound` or `Unreadable`) and changes nothing.
- **Logout ends the whole sign-in** (CLOACINA-T-1598). `POST /v1/auth/logout`
  with a key of an OIDC sign-in revokes the key of each tenant of that
  sign-in, not only the caller's key. The audit record gets one `auth.logout`
  row for each tenant. A key of a local account, and a key that no sign-in
  made, are as before.
- **Two traits give methods of the DAL that need the package registry**
  (CLOACINA-T-1680). For `DAL::workflow_registry` and
  `DAL::try_workflow_registry`, add `use cloacina::registry::RegistryDal;`.
  For `WorkflowPackagesDAL::task_settings_in_version`, add
  `use cloacina::registry::PackageTaskSettings;`. The calls do not change.
  `VersionTaskSettings` is now `cloacina::registry::VersionTaskSettings`; it
  was in `cloacina::dal::unified::workflow_packages`.

### Fixed

- **A compiler with an old default `rustc` says so** (CLOACINA-T-1643). A
  compiler that runs as a local process (`cloacinactl compiler start`) uses
  the `cargo` and the `rustc` of its `PATH`. With a default toolchain older
  than the Cloacina crates need (1.100), each Rust build failed with only
  the cargo error.
  - At start the compiler runs `rustc --version` and logs a warning with
    the version it found and the version it needs. It still starts: Python
    packages build.
  - The build error of such a Rust build now starts with `the Rust toolchain
    of the compiler is too old`, and says how to set the toolchain
    (`RUSTUP_TOOLCHAIN` in the environment of the compiler).
  - The compiler how-to has a part "The Rust toolchain of the builds".
- **A compiler whose tenant schema does not exist waits for it, and no
  longer builds the packages of `public`** (CLOACINA-T-1626). A compiler
  started with `--tenant-schema <name>` before the tenant existed, or with a
  wrong name, logged `schema check passed`, answered `"status": "ok"`, and
  claimed and built the packages of the tenant `public`.
  - The compiler now logs `waiting for the tenant schema` at WARN with the
    name, every 30 seconds, and builds nothing until the schema exists. Then
    it goes on with no restart. A one-shot compiler exits with code `1`.
  - **Changed behavior:** `GET /v1/status` of the compiler answers before
    the compiler builds, with `"status": "starting"` or
    `"status": "waiting_for_schema"` and no counts. `cloacinactl compiler
    status` prints the `status` and the `error` of a compiler that is not
    `ok`.
  - A compiler with a tenant schema checks at each database checkout that
    the schema is still there. When its tenant is removed while it runs, it
    does not build for `public`: it waits for the schema again, with the same
    log line and `"status": "waiting_for_schema"` (CLOACINA-T-1686).
- **`cloacina-server` refuses a database URL that is not PostgreSQL at
  once** (CLOACINA-T-1629). A server that got a SQLite URL tried the
  database for the whole `--database-wait-timeout-s` (60 s by default) and
  then told the operator to check that Postgres is up. It now exits at start
  with `cloacina-server needs a PostgreSQL database: the database URL must
  start with postgres:// or postgresql://`. The comment in `Dockerfile` that
  said the server build has SQLite and Kafka features is corrected.
- **`cloacinactl package`: path dependencies, a second upload of a failed
  version, and the docs of the scaffold** (CLOACINA-T-1611).
  - `package validate`, `pack` and `publish` refuse a Rust package with a
    relative path dependency that leaves the package folder, for example
    `path = "../provider"`. Such a package passed, and its build failed on
    the server in `cargo fetch`. An absolute path gets a warning. `pack`
    follows a symbolic link in the package folder, as before; the docs now
    say so.
  - A second upload of a version whose build failed is refused with
    `Package already exists ... Raise the version`, also for the same
    archive. Before, the same archive gave the id of the failed package with
    exit 0 and no message. **Changed behavior:** `POST
    /v1/tenants/{tenant}/workflows` answers 400 `upload_failed` there, where
    it answered 201. The same archive while its build waits or runs still
    gives the same id.
  - The help of `package pack --out` and four docs pages gave the default
    output as `<dir>/<name>.cloacina`. It is `<name>-<version>.cloacina` in
    the current directory.
  - The Python packaging page called `language` and `entry_module` required.
    Both have defaults, and `package new` writes neither for a workflow.
  - The `Cargo.toml` of a new Rust package had a work code of this project
    in a comment.
  - The tutorials and the first-package page explain the warning
    `the runs of this package are held to priority 5 or lower` of
    `package upload`.
- **`angreal test ui-e2e` does not drop the database `cloacina`**
  (CLOACINA-T-1637). The lane dropped and created the database `cloacina`
  of the dev Postgres (host port 15432) on each run, so it destroyed the
  data of other work on the same machine. Each run now makes a database of
  its own in the dev Postgres and drops only that one. The flag
  `--database-url` names a database of the caller; the lane uses it as it is
  and drops nothing.
- **No package manifest names an author email** (CLOACINA-T-1649). The
  workspace manifest and the manifest of the Python client
  (`cloacina-client`) named a personal address, and the OpenAPI
  specification gave it as the contact. They now name the author only. The
  change applies from the next release. A check now fails when a manifest
  names an author email.
- **The source distribution of `cloaca` builds with no readme warning**
  (CLOACINA-T-1649). The crate `cloacina-python` named the readme of the
  workspace and the Python manifest named the readme of the package folder.
  The two now name the readme of the package folder.
- **The release gate runs on a pull request into a `colliery-i-*` branch**
  (CLOACINA-T-1648). The CI plan knew only `burn-down-*` as an integration
  branch, so a pull request into the branch of an initiative ran no release
  gate without the label `full-ci`.
- **The `cloaca` package states the license Apache-2.0** (CLOACINA-T-1646).
  Its manifest said `MIT OR Apache-2.0` with an MIT classifier. The
  workspace and the `LICENSE` file say Apache-2.0, and that is the license
  of the project. The manifest, its classifier and the description for PyPI
  now say Apache-2.0. The change applies from the next release: each release
  of `cloaca` that is already published keeps the license text it was
  published with. A check now fails when a manifest states a license that is
  not the license of the workspace.
- **The Python tutorials give the install line `pip install cloaca`**
  (CLOACINA-T-1647). Five tutorial files said `pip install cloaca[sqlite]`
  or `pip install cloaca[postgres]`. The package has no extras: one wheel
  holds the two backends, and the database URL chooses one. A check now
  fails when a file names an extra that the manifest of the package does not
  declare.
- **The `cloaca` package has a description on PyPI** (CLOACINA-T-1628). The
  page of the package was empty: the manifest named no readme. The
  description is now `crates/cloacina-python/README.md`, and the wheel and
  the source distribution carry it. The release workflow stops when a built
  file has no description. PyPI shows the text from the next release of the
  package.
- **A new version of a Python package keeps its cron schedule**
  (CLOACINA-T-1631). On a server with `--single-trust`, and on a daemon
  that runs Python packages, a new version of a Python package with a cron
  trigger removed the schedule and made no new one, with no error. The workflow did
  not run on its schedule again until the process restarted. The cause: the
  unload of the old version left the cron trigger in the runtime, so the
  load of the new version did not see the trigger as new. The unload now
  removes each trigger of a Python package. A Python version whose load
  fails after its import also leaves no trigger behind, so the version
  after it gets its schedules. Rust packages, poll triggers, and a server
  that runs tasks on agents did not have the fault.
- **A Python package whose load fails leaves nothing in the runtime**
  (CLOACINA-T-1642). On a server with `--single-trust`, and on a daemon
  that runs Python packages, a version whose load failed left its tasks and
  its workflow in the runtime. A run of the workflow started and ran the code
  of the version that did not load, and the next good version got each task
  that only the failed version declared. A failed load now removes each
  task, workflow, trigger and reactor that the import registered. A trigger
  of an import that raised, or of a computation graph module, also no longer
  becomes a trigger of the Python package that loads next.
- **A new version of a package that fails to load no longer takes the
  workflow out of service** (CLOACINA-T-1664). The registry retires the
  version in service when the build of a new one succeeds. When the load of
  the new one then failed, no version of the package was loaded, and the
  workflow did not run until a person ran `cloacinactl package activate`.
  - **Changed behavior:** the server now goes back by itself. The pass that
    fails the load makes the earlier version active again in the registry
    and loads it: its tasks, its workflow, its triggers and its schedules.
  - The version that failed is `superseded`, keeps its build status, and has
    the reason in `load_error` (`version <NEW> did not load: <error>; the
    server went back to version <EARLIER>`). `cloacinactl package versions`
    shows it. The reconciler does not try that version again;
    `package activate` tries it again, and clears the reason.
  - A first version whose load fails has nothing to go back to: it stays
    active and not loaded.
  - For registry implementations: `WorkflowRegistry` has a new method
    `return_to_earlier_version`. It has a default, so an implementation from
    before still compiles.
- **A poll trigger no longer loses a fire while its package loads**
  (CLOACINA-T-1641). The load of a Rust package registers a poll trigger
  about a second before its workflow, and after a restart the schedule of a
  trigger is there before its package. A trigger that fired in that time
  failed with `Workflow not found in registry`, and the fire was lost: the
  next poll came one poll interval later. The scheduler now polls a trigger
  only when its workflow is loaded, as it does for a cron schedule. A
  trigger whose workflow is still not loaded after `trigger_poll_timeout`
  gets the reason in `last_poll_error`.
- **A build is of the source of its own archive** (CLOACINA-T-1633). A
  compiler with a shared cargo target folder (`--cargo-target-dir`, the
  compiler image) could store the library of an earlier build for a package
  of the same name and version with other source, when the files of the new
  source were older than that build. Cargo read the new source as built
  already. The compiler now gives the unpacked source the time of the
  unpack.
- **Two Python packages that load at the same time keep their own
  triggers** (CLOACINA-T-1633). On a server with more than one tenant and
  `--single-trust`, two imports at the same time could give a
  `@cloaca.trigger` or a reactor subscription of one package to the other,
  or drop it. One import now runs at a time.
- **The label `full-ci` starts the full CI plan, for each base branch**
  (CLOACINA-T-1627). The label started no run when it was added to an open
  pull request, and a pull request into a branch that is not `main` ran no
  Quick Checks and no Rust job, with the label or without it. Now the label
  runs the CI run of the head commit again, and that run has the plan of a
  pull request into `main`. The tenants file page showed an agent image at
  0.13.2; the version check now reads the tags of the agent and compiler
  images in the docs, as it reads the server tags.
- **A provider wave no longer takes the "Latest" mark of the repository**
  (CLOACINA-T-1615). The provider wave workflow made its GitHub release
  with no `--latest=false`, so `releases/latest` went to a wave, which has no
  `cloacinactl` archive. A wave release is now not the latest, and the
  nightly run fails when the latest release is not a `vX.Y.Z` release.
- **The install command of `cloacinactl` works** (CLOACINA-T-1601). The
  install page, the README and `scripts/install.sh` gave the address
  `https://get.cloacina.dev/install.sh`, which does not resolve. The address is
  now
  `https://raw.githubusercontent.com/colliery-io/cloacina/main/scripts/install.sh`.
  With no `--version`, the script took the release that GitHub marks as the
  latest, which can be a provider wave with no `cloacinactl` archive. It now
  takes the highest `vX.Y.Z` release. The install page and embed tutorial 01
  name the prerequisites (Rust 1.100, libpq), and service tutorial 01 says
  where `cloacina-server` and `cloacina-compiler` come from.
- **The links of the Helm charts and of the Python package open a page**
  (CLOACINA-T-1616). The chart READMEs, `Chart.yaml` (`home`), the chart
  notes after an install, and the `Documentation` link of the `cloaca`
  package went to `cloacina.dev`, which does not resolve. They now go to the
  docs site, `https://colliery-io.github.io/cloacina/`. The package no longer
  names an author email at that domain. PyPI shows the new link from the
  next release of the package.
- **The SQLite compose file is removed** (CLOACINA-T-1624).
  `deploy/docker-compose/cloacina-sqlite.yml` could not start: the release
  images of the server and of the compiler run on PostgreSQL only. Use
  `deploy/docker-compose/cloacina.yml`. The CLI reference no longer says that
  the server runs on SQLite.
- **The docs say which Rust crates need `cloacina-build` and a `build.rs`**
  (CLOACINA-T-1621). The new reference page "`cloacina-build` and `build.rs`"
  says what `cloacina_build::configure()` does, shows the `build.rs`, and
  gives the error of a binary without it. Only a binary that links
  `cloacina-python` needs the build script. The crate documentation of
  `cloacina-build` said that each binary that links `cloacina` needs it; a
  crate that depends only on `cloacina`, and a package, do not.
- **A pending package says that no compiler builds it** (CLOACINA-T-1604).
  A package of a tenant with no compiler stayed `pending` with no message.
  The workflow detail (`GET /v1/tenants/{tenant_id}/workflows/{name}`) now
  has `pending_reason` for a package that is `pending` for more than one
  minute: how long it has waited, and the compiler to start
  (`--tenant-schema <tenant>`). `cloacinactl package inspect` prints it on a
  `Pending` line. A server that starts the builds itself gives no reason.
  The first service tutorial now starts the compiler for the tenant it
  creates; before, its package never built.
- **The web UI says why a package is still pending** (CLOACINA-T-1617). The
  workflow page did not show `pending_reason`. It now shows it as a "Pending"
  notice under the header.
- **The web UI shows a package whose first version has no build**
  (CLOACINA-T-1636). Such a package was not in the Workflows list, and its
  page said "Workflow not found". The list now shows it with its build state
  (`pending`, `building` or `failed`), and the row opens its page. The
  "Pending" notice shows the reason as a sentence, with the command in the
  code face. For this, `GET /v1/tenants/{tenant_id}/workflows` takes
  `include_unbuilt=true`, which adds the packages with no version in service,
  and each row has `build_status`. Without the parameter the list is as
  before. `GET /v1/tenants/{tenant_id}/workflows/{name}` and its `/source`
  route now find such a package by its name; before, they answered 404.
- **The web UI shows the builds of each tenant** (CLOACINA-T-1634). The
  Health page showed the build counts of one tenant only. For a platform
  admin, its Components tab now has "Builds by tenant": each tenant of
  `tenants` in `GET /v1/compiler/status`, with its packages that wait and
  that build. A tenant whose packages wait while no build runs shows
  `backlogged` in the warning colour. The pages also show the name of a
  packaged cron trigger where they showed `cron` and the expression.
- **The Rust code of the embed tutorials compiles** (CLOACINA-T-1603).
  Tutorials 01, 02, 04 and 07 named the task parameter `ctx`, which the
  `#[task]` macro refused. Tutorial 07 also imported `TriggerError` from
  `cloacina`, which is not the type that `#[trigger]` returns. The pages now
  use `context` and `cloacina_workflow::TriggerError`. The `#[task]` macro now
  takes its first parameter as the context under any name. Tutorial 04 shows
  the program that prints the retry log lines: a Rust program prints no log
  until it calls `cloacina::init_logging`. `angreal demos tutorials rust all`,
  the command of the `Rust Tutorial Tests` job, now also builds the Rust code
  of each embed tutorial page; `angreal demos tutorials rust pages` runs only
  that part.
- **One meaning of `retry_attempts` in the docs** (CLOACINA-T-1603). It is the
  maximum number of attempts, the first attempt included: `3` gives two
  retries. The Python Task Decorator reference and the doc comment of
  `RetryPolicy::max_attempts` said the number of retries after the first
  attempt. The Task Decorator reference now gives the default of each retry
  parameter. Tutorial 05 and the Trigger Decorator reference say when to use
  `register_cron_workflow` and when a cron trigger.
- **The CLI shows a run and the compiler in full** (CLOACINA-T-1612).
  - The table of `cloacinactl execution events` has the event type and the
    task name in full, the attempt number of a retry, and the other data of
    the event. Each table of `cloacinactl` now sizes a column to its longest
    value; before, it cut each value to the width of its header. On a
    terminal a value over 48 characters is cut; in a pipe nothing is cut.
  - `cloacinactl execution list` has the column `ORIGIN`: `manual`, or the
    schedule that started the run. A row of
    `GET /v1/tenants/{tenant_id}/executions` has the new field `trigger`, the
    schedule that started the execution, as the execution detail has it.
  - The schedule of a packaged cron trigger has the name of the trigger
    (`trigger_name` in the trigger list and in `trigger` of an execution).
    Before, it was `null`. A schedule from before gets its name at the next
    load of its package. A name that another schedule has is not written.
  - A poll trigger that fires writes `last_run_at`; before, only a cron
    schedule had it.
  - `cloacinactl compiler status` and `compiler health` take
    `--addr <ADDR>`. They read `[compiler].local_addr` of `config.toml`, not
    the profile; a compiler that does not answer now gets a hint that says so.
  - `GET /v1/compiler/status` counts the packages of all tenants; before, it
    counted `public` only and said `pending: 0` while a package of another
    tenant waited. The new field `tenants` names each tenant with a package
    that waits or builds. The `/v1/status` of a compiler and
    `cloacinactl compiler status` name the tenant of their counts.
  - `--cargo-flags-replace` and `--cargo-flag` of `cloacina-compiler` and of
    `cloacinactl compiler start` take a value that starts with `--` as a
    separate argument (`--cargo-flags-replace build --cargo-flags-replace
    --lib`). Before, only the `=` form worked.
  - Service tutorial 01 shows how to read a retry in the event table, the
    context that each task wrote (`execution context`) and the origin of a
    run. The environment variables page has `CLOACINA_HOME`.
- **The compose file runs a package, and the docs show it**
  (CLOACINA-T-1605). `deploy/docker-compose/cloacina.yml` started a server
  with no `--single-trust` and no agent, so a run stayed `Pending`, and a
  compiler with the flags `--frozen --offline` and no vendor folder, so each
  Rust build failed. The file now pins the images to the release, starts the
  server with `--single-trust`, lets a build get crates from crates.io, sets
  `--build-rlimit-mem 8G`, keeps the bootstrap key on a volume, and publishes
  only the server and the compiler status port, on `127.0.0.1`
  (`CLOACINA_PORT`, `CLOACINA_COMPILER_PORT`). It does not publish
  PostgreSQL. The new file `cloacina-agent.yml` adds an agent. The new page
  "Run Cloacina with Docker Compose" shows the two files, a workflow with a
  provider member on the agent, and the compiler of a named tenant. The
  version lockstep check covers the image tags of the files.
- **A Python package with a WASM provider builds on a compiler with its
  default settings** (CLOACINA-T-1625). The describe step failed with
  `mmap failed to reserve 0x104000000 bytes`: the WASM engine reserves more
  than 4 GiB of address space for each guest, and the default limit was 4G.
  With a limit of 8G, a package with two provider triggers still failed.
  - **Changed behavior:** in the describe step, `--build-rlimit-mem` limits the
    writable memory of the process (`RLIMIT_DATA`) and not its address space.
    The limit does not count shared memory: set a memory limit on the
    container of the compiler.
  - When a process of a build gets no more memory, the build error names the
    limit and the flag.
- **A Python package builds on a compiler with a low hard limit**
  (CLOACINA-T-1733). The describe step asked for more processes, open files or
  memory than the hard limit of the compiler allowed, and did not start. It now
  gets the hard limit, as the other steps of a build. The log names each limit
  that is lower, one time.
- **The crates.io page of `cloacina-computation-graph` has its links**
  (CLOACINA-T-1690). The crate stated no author, repository, documentation
  or readme. `cloacina-constructor-contract` and `cloacina-tabular` now have
  the readme of the project on their page too.
- **A database error does not lose the fire of a poll trigger**
  (CLOACINA-T-1747). Before, one failed read of the subscribing workflows lost
  the fire for each of them, and one failed start lost it for that workflow,
  with only a warning in the log. A trigger with no cursor lost the fire for
  its own workflow too. The server now keeps the fire and tries again, for 10
  minutes for a refused start. Each workflow gets one execution for each fire.
- A start that cannot work now writes an error that names the trigger and the
  workflow. Before, it was a warning.
- **A graph of a Python package that never runs gives a warning**
  (CLOACINA-T-1732). A package runs one computation graph. A second graph, or a
  graph with a reactor in a workflow package, was dropped with no message.
  `cloacinactl package pack`, `package publish` and `package validate` now warn
  and name the graph. The warning of the build is in the versions list of the
  API (`warnings`) and in `cloacinactl package versions`. The load writes it to
  the log. The package still builds and loads. A version that was built before
  the upgrade shows no warning in the versions list.
- **An agent always gives the reason of a reactor that failed**
  (CLOACINA-T-1752). At times it gave only
  `the worker exited with exit status: 1`, when the worker sent the reason and
  exited at the same moment.
- **A call with no answer no longer stops the fleet control loop**
  (CLOACINA-T-1701). Each step of the loop now has a limit of 5 minutes, and
  the server waits at most 60 s for an answer of the Kubernetes API. The log
  names the step, the loop goes on with the next tenant, and the fleet lock is
  free after the tick. Before, a call to the Kubernetes API or to the database
  that got no answer stopped the builds, the agents and the scaling on all
  replicas until a restart, with no log line.
- **The fleet lock is free after a failed unlock** (CLOACINA-T-1701). The
  server closes the database connection that still holds the lock. A replica
  that does not get the lock for 10 minutes logs the database session that
  holds it.
- **A new database connection has a limit of 30 s** (CLOACINA-T-1701), as the
  wait for a free connection of the pool has.
- **An import inside a Python task function gets the package version of the
  task** (CLOACINA-T-1724). On a server that runs tasks itself
  (`--single-trust`), in an embedded runner and in an inline task of an agent, a
  task of an old version that ran `from <own package> import x` inside the
  function got `x` of the version in service, with no error. Two packages whose
  modules have the same top-level name got the modules of the package that
  loaded last. `importlib.import_module` and `pickle` still read the modules of
  the version in service.
- **A late pause, resume or cancel does not undo the end of an execution**
  (CLOACINA-T-1704). An execution that ended at the moment of a pause could
  show `Paused` over `Completed`, and a resume could put `Running` over
  `Cancelled`. Each write now goes over the statuses it is valid for only, and
  a late one is refused with the status it found. On PostgreSQL the answer to
  a cancel at the end of a run gave the status from before the end. On SQLite
  such a cancel could fail with "database is locked".
- **The recovery of a stale claim does not start a task that has ended**
  (CLOACINA-T-1704). A task that ended while the sweeper recovered it could go
  back to `Ready` or to `Failed`.
- **A runner that lost its claim does not send the task back to the queue**
  (CLOACINA-T-1710). A task that failed on a runner whose claim had passed to
  another runner was set back to `Ready` with one attempt more, while the other
  runner ran it. The late failure now changes nothing.
- **The stale claim sweeper recovers a task in one step** (CLOACINA-T-1710). It
  released the claim first and reset the task after. A runner that claimed the
  task in between lost its start, or its task was marked `Failed`. A stop of the
  server in between left a `Running` task that nothing took up again. A
  heartbeat that comes during the sweep now keeps the claim.
- **A `:memory:` SQLite database leaves no files behind** (CLOACINA-T-1369). The
  runner uses a temporary file for it. When the runner ended, the `-wal` file of
  about 3 MB and the `-shm` file stayed in the temporary folder. They now go away
  with the database.
- **A new version of a package keeps the schedules of its triggers**
  (CLOACINA-T-1697, CLOACINA-T-1640). The load of a new version deleted the
  schedule rows of the old one and made new ones. A cron fire that came due
  between the unload and the load was lost, with both catch-up policies.
  Older scheduled runs lost their origin in `cloacinactl execution list`, and
  the schedule lost the time of its last run.
  - **Changed behavior:** a trigger that both versions declare keeps its
    schedule row. A cron fire that comes due while no version is loaded runs
    after the load, by the catch-up policy of the trigger. This also holds
    when the new version does not load and the server goes back to the old
    one. A cron trigger is the same one when its workflow, its expression and
    its timezone are the same; a poll trigger when its name is the same.
  - A fire that the scheduler took just before the unload of its package goes
    back to its schedule when its run cannot start, and runs after the load.
    The scheduler closed such a fire with no run before. The same holds for
    the intervals of a backfill.
  - **Changed behavior:** a trigger that an operator paused stays paused in
    the new version, and a poll trigger keeps its cursor. Before, the new
    version started with no pause and no cursor.
  - The catch-up policy and the limit on active runs are those that the new
    version declares, or the defaults.
  - A poll trigger whose code is not loaded yet is not polled, and stays due.
    The poll failed before, and the next one came one poll interval later.
  - For registrar implementations: `CronWorkflowRegistrar` has the new
    methods `release_trigger_names` and `replace_cron_options`. Each has a
    default, so an implementation from before still compiles.
- **A version that built and did not load no longer looks like one in
  service** (CLOACINA-T-1665). A first version whose load failed was `active`
  with no reason, and only the server log had the error. A run start now gives
  the reason too.
  - **Changed behavior:** the server tries a failed load again after 5, 10, 20
    seconds and so on, up to 5 minutes, not on each pass. It tries at once after
    another package loads, and after `cloacinactl package activate` of the
    version. The log has the error one time for each reason, not on each pass.
  - When a server restarts between the build of a new version and its first
    load, and that load fails, the server goes back to the version that was in
    service before. When the load passes, the schedules of the triggers that the
    new version does not declare go away.
  - For implementations of the library traits: `WorkflowRegistry` has the new
    methods `record_load`, `versions_with_load_error` and
    `version_in_service_before`, and `CronWorkflowRegistrar` has
    `schedule_ids_of_triggers`. Each has a default, so an implementation from
    before still compiles.
- **`cloacinactl package` finds more packages that cannot build on the
  server** (CLOACINA-T-1662). Each one failed after the upload before.
  - `validate`, `pack`, `build` and `publish` refuse a relative `path` in
    `[metadata.providers]`, and a `Cargo.toml` key with `workspace = true`
    whose workspace is above the package folder. The path check of
    `Cargo.toml` also reads the crates in the package folder, workspace
    members, `package.build` and `lib.path`.
  - `package build` runs the path check of `validate`.
  - `validate` and `pack` check the unpacked size of each package, not only
    of one with `vendor/`, and count the files that a symbolic link names.
  - A symbolic link that leaves the package folder gets a warning: the archive
    holds a copy of its files. A link to a folder above it is refused.
- **A new version of a paused workflow is paused** (CLOACINA-T-1698). An
  upload during a pause started the workflow again: the new version came into
  service with no pause. It now takes the pause of the version it replaces. A
  resume during the upload counts, also at the moment of the change.
- **A paused workflow gets no scheduled run** (CLOACINA-T-1698). The pause of
  a workflow stopped the executions by hand only: its cron schedules, poll
  triggers, reactor subscriptions and backfills went on. They now wait for
  the resume, as a paused schedule does. A cron schedule then follows its
  catch-up policy.
- **An upload does not lose the fire of a poll trigger** (CLOACINA-T-1713).
  When a trigger fired between the unload of the old version and the load of
  the new one, the run could not start, and the fire of a trigger with no
  cursor was lost. The fire now waits for the load, then starts one run. A
  trigger with a cursor still sees the same rows at its next poll.
- **A task that waits for an agent keeps its reason and its delay on SQLite**
  (CLOACINA-T-1369). When another connection wrote to the database at the same
  moment, the put-off of the task failed at once with "database is locked". The
  task then showed no reason for its wait, and its next dispatch came with no
  delay. The put-off now waits for the other writer. PostgreSQL does not change.
- **Two tenants can each have a Python computation graph of the same name on a
  server with `--single-trust`** (CLOACINA-T-1738). The package that loaded
  second failed with `registered no computation graph`.
- **A Python function can be the first to import a module of its package**
  (CLOACINA-T-1740). On a server that runs tasks itself (`--single-trust`), a
  daemon and an embedded runner, such an import failed with `cannot import
  name`, because the files of the package were removed after the load. The files
  now stay while the version is in service or a run that started with it is
  open. So a function can also read a data file of its package, and import a
  vendored library that nothing imported before. The files are in a folder
  `cloacina-packages-<random>` of the temporary folder. The process removes
  them, and after a kill the next start does.
- **Two tenants of one process can each have a Python polling accumulator of
  the same name** (CLOACINA-T-1741). The poll function was found by the name
  alone. So the package that loaded second was refused with `polling accumulator
  '...' has no poll function`. The load now finds the function of its own
  tenant and package. The type and the settings of an accumulator with that
  name in another tenant change nothing.
- **`cloacinactl package` accepts a Python workflow that subscribes to a
  reactor** (CLOACINA-T-1666). `validate`, `pack` and `publish` read
  `cloaca.reactor` in the entry module as a computation graph and asked for a
  `graph_name`. They now ask for it only when the module uses
  `ComputationGraphBuilder`. A Python package that only declares reactors is
  accepted too.
- **A Python package with a reactor and no graph runs on an agent**
  (CLOACINA-T-1736). On a server without `--single-trust` such a reactor never
  ran, and a workflow that subscribed to it never started. The same was true
  for a graph that binds to the reactor of such a package.
- **A reactor that its agent cannot run shows the reason** (CLOACINA-T-1736).
  The API, `cloacinactl reactor list` and the web UI show the reactor as
  `failed` with the error, the number of failures in a row and the time of the
  next try. Before, it showed as `starting` or `stale`, and only the log of the
  agent had the reason.
  - **Changed behavior:** after a load that failed, the agent waits up to 5
    minutes before the next try, not 30 seconds. The time of the load no longer
    counts as time that the reactor ran, so an import that hits its time limit
    is not tried again after 1 second each time.
- **A workflow that subscribes to a packaged reactor gets the payload as JSON**
  (CLOACINA-T-1727). A `when` on a field of the payload, for example
  `payload.quote.price > 100`, never matched: each firing failed with
  `No such key` and went to the dead letters. A workflow with no `when` got each
  source as a hex string. This was so for Python and Rust packages, on a server
  and on an agent. A workflow that decodes the hex string itself must now read
  the JSON value.
- **`cloacinactl` and `cloaca` start on a machine with no libpq**
  (CLOACINA-T-1602). On macOS the released binary and the wheel stopped with
  `Library not loaded: /opt/homebrew/opt/libpq/lib/libpq.5.dylib`. On Linux
  the released binary stopped with `libpq.so.5: cannot open shared object
  file`. The release now fails before it publishes when a file needs such a
  library.
- **The released Linux files start on Debian 12, Ubuntu 22.04 and RHEL 9**
  (CLOACINA-T-1749). `cloacinactl` needed glibc 2.39 and the `cloaca` wheel
  glibc 2.38. The binary stopped with ``version `GLIBC_2.39' not found``, and
  `pip` built `cloaca` from source. The two now need glibc 2.28 or later.
- **A run that is open when a new version of its package loads ends on the
  version that it started with** (CLOACINA-T-1639). On a server that runs tasks
  itself (`--single-trust`) and in an embedded runner, the next task of the run
  failed with `is pinned to version ... but version ... is loaded`. The agent
  fleet had the correct rule for the code of a task.
  - The process keeps the tasks of the old version until no open run uses them,
    at most 16 old versions for each tenant. When a run needs a version that is
    not loaded, for example after a restart, the server loads its tasks from the
    registry.
  - A run that is ready to go on when a server starts waits for the load of its
    package. The task failed with `Task not found` before when it came first.
  - A trigger rule on a context value reads the context of the dependencies in
    the version of the run, also on an agent fleet. It read those of the newest
    version.
  - A Python task with `invokes=` runs the graph of its own version.
  - An unload removes the constructor nodes of a Rust package. They stayed, and
    could join the workflow of the next version.
  - For implementations of the library traits: `WorkflowRegistry` has the new
    methods `get_workflow_version` and `versions_with_open_runs`, and
    `PythonRuntime` has `load_earlier_workflow_package`. Each has a default, so
    an implementation from before still compiles.
- **A run keeps the schedule that started it** (CLOACINA-T-1640). A delete
  of a schedule took the origin of each run that it had started:
  `cloacinactl execution list` showed `-`, and `trigger` was `null` in the
  API. This happened when a new version of a package did not declare a
  trigger or changed its cron expression, and after the delete of a workflow
  instance.
  - The run now stores its schedule at the fire: the id, the type, the
    workflow, the trigger name, the cron expression and the fire time.
    Migration 118 adds the columns to `workflow_executions` on both
    backends.
  - A run from before the upgrade shows its schedule as long as the schedule
    exists. The delete of the schedule then stores it on the run.
  - **Changed behavior:** `trigger` of an execution has the values from the
    time of the fire. A later change of the name of the schedule does not
    show on an older run.
  - The execution page of the web UI shows the name of a deleted trigger
    with no link (CLOACINA-T-1720).
- **The cron recovery starts no run of a paused schedule** (CLOACINA-T-1712).
  A fire whose start was lost, for example at a restart, started again while its
  schedule was paused with `cloacinactl trigger pause`. It now waits for the
  resume.
- **A resumed schedule that is due starts at once** (CLOACINA-T-1712). After
  `cloacinactl trigger resume` the first run could come up to 30 s late. The
  help of `trigger pause` and the API reference now say that the catch-up policy
  decides about the fires missed during the pause.
- **A write on SQLite waits for another writer, and does not fail at once with
  "database is locked"** (CLOACINA-T-1705). A transaction that read a row and
  then wrote it failed when another connection wrote at the same moment,
  although SQLite is set to wait up to 30 seconds. Each transaction that writes
  now takes the write lock at its start. Two of these failures had an effect on
  security: a failed login did not count for the lockout, and the runs of a
  package went on after an operator revoked its signing key. PostgreSQL does not
  change.
- **The delete of a schedule with many runs lets other writers in on SQLite**
  (CLOACINA-T-1705). It deletes the links to the runs 1000 at a time. Before, one
  statement deleted all of them and held the only writer of the database for its
  full time. PostgreSQL does not change.
- **A fire of a poll trigger waits for a subscribing workflow of another
  package that is unloaded at that moment** (CLOACINA-T-1729). Before, that
  workflow lost the fire. The server now starts its execution after the load,
  one for each fire, in order. The other workflows of the trigger do not wait.
- A fire of a poll trigger no longer starts a subscribing workflow that is
  paused. The fire waits for the resume (CLOACINA-T-1729).
- **The start of a task does not undo a pause or a cancel**
  (CLOACINA-T-1633). When the scheduler had chosen a task and the execution
  was paused or cancelled before the executor started the task, the executor
  wrote `Running` over the new status. The pause was lost, and a resume
  failed with "Cannot resume workflow with status 'Running'". The executor
  now writes `Running` only over `Pending`.
- **A build claim on SQLite waits for another writer** (CLOACINA-T-1633). A
  claim could fail with "database is locked" when another connection wrote
  between its read and its update. The claim now takes the write lock first.
- **`cloacina-server` names the port it listens on** (CLOACINA-T-1633). With
  `--bind` on port 0 the start line gave port 0; it now gives the port that
  the system chose.
- **A tenant whose roles are left from a dropped database is refused with the
  cause and the fix** (CLOACINA-T-1663). PostgreSQL roles belong to the server,
  so `DROP DATABASE` leaves the roles of each tenant. On a new database, the
  create of such a tenant answered `tenant 'acme' already exists`, and no such
  tenant was there. The message now says that the database user exists, whether
  a database of the server uses it, and how to remove it: delete the tenant,
  then create it again.
  - **Changed behavior:** in this case `POST /v1/tenants` answers 400
    `tenant_creation_failed`, not 409 `tenant_exists`, and
    `DatabaseAdmin::create_tenant` returns `AdminError::InvalidConfig`, not
    `AdminError::TenantExists`. A tenant that exists gets the same answer as
    before.
- **A pool of a tenant schema that does not exist gives no connection, in
  each process** (CLOACINA-T-1686). PostgreSQL accepts
  `SET search_path TO <schema>, public` for a schema that does not exist, or
  that the role cannot use, and then finds each table in `public`. Only the
  server checked for this. An embedded runner (`DefaultRunner::with_schema`,
  Rust and Python) whose schema was removed while it ran took a new
  execution and wrote it to `public`, when its database user could reach
  `public`. With a database user of one tenant, each call failed with
  `permission denied for table ...`.
  - **Changed behavior:** the check of the search path
    (`set_strict_search_path`) is on by default in the `cloacina` crate. Each
    checkout of a pool with a tenant schema reads `current_schema()`: one
    more round trip. When the schema is not first in the path, the checkout
    is an error: `search_path setup failed for tenant '<schema>': the schema
    '<schema>' does not exist, or this role cannot use it`. The runner stays
    up and does no work in the database until the schema is back.
    `set_strict_search_path(false)` turns the check off.
  - `cloacinactl admin cleanup-events --tenant <name>` ends with that error
    for a tenant whose schema is gone and whose server role is still there.
    PostgreSQL refused its statement on the table of `public` before.
  - `Database::setup_schema`, which the start of such a runner calls, returns
    an error when the database user cannot use the schema. It ran its
    migration step on the tables of `public` before.
  - A schema name with capital letters passes the check, and
    `Database::tenant_schema_exists` finds it: PostgreSQL holds the name in
    lower case.
- **An embedded runner starts with the database user of its tenant**
  (CLOACINA-T-1702). `DefaultRunner::with_schema` (Rust and Python) with the
  credentials of `DatabaseAdmin::create_tenant` failed with
  `Failed to create schema: permission denied for database <name>`, because
  `Database::setup_schema` ran `CREATE SCHEMA IF NOT EXISTS` for a schema that
  exists. It now makes the schema only when the schema does not exist, so the
  tenant user needs no right on the database.
- **A trigger fired by hand names each workflow that did not start**
  (CLOACINA-T-1721). When the server could not load a workflow of the
  trigger, or its start failed, `cloacinactl trigger fire`, the web UI and
  the fire route left it out with no word. The new field `not_started` names
  it, with the code and the reason.
  - **Changed behavior:** a fire that starts no workflow is an error, not
    `200` with `fired: 0`. The code is `workflow_not_loaded` (404) or
    `execution_failed` (400), as for `workflow run`.
- **A trigger fired by hand starts no paused workflow** (CLOACINA-T-1711).
  `cloacinactl trigger fire`, the web UI and the fire route started a run of a
  paused workflow. A fire now skips it, starts the other workflows of the
  trigger and names the skipped ones in the new field `skipped_paused`. When
  every workflow of the trigger is paused, the server refuses the fire with
  `409 workflow_paused`, as it does for `workflow run`.
- **`@cloaca.trigger` in the module of a Python computation graph package
  works** (CLOACINA-T-1645). The load ignored the trigger and said nothing.
  Now the trigger gets its schedule, as in a workflow package, in an embedded
  application and in a Rust package.
  - **Changed behavior:** a graph package that has such a trigger starts to
    fire it. A server with `--single-trust` does so at its next start. A
    server without it does so after you publish a new version of the package.
  - **Changed behavior:** a graph module that calls
    `cloaca.workflow(triggers=[...])` does not load, and the message names the
    reactor. The load ignored the call before: a graph package has no workflow
    to subscribe.
- **A new version of a Python computation graph package runs its new code on a
  server with `--single-trust`** (CLOACINA-T-1645). The server used the module
  of the version before until its next start. It also loaded a new version
  whose module does not import.
- **A `WorkflowBuilder` in the module of a Python package no longer replaces
  code of another tenant or package** (CLOACINA-T-1731). On a server with
  `--single-trust`, and on a daemon, each such workflow was registered as
  `public::embedded::<name>`. When two tenants used the same name, a trigger of
  one tenant ran the code of the other. With the arguments `tenant=` and
  `package=`, a package could replace the tasks of any other package, also
  after its delete. Now the workflow belongs to the package that loads and to
  its tenant, the arguments have no effect, and the delete of the package takes
  the workflow away.

  A package that is in service continues to load. A new version whose module
  uses `cloaca.WorkflowBuilder` is refused: the build fails and says to use
  `@cloaca.task` functions, with `workflow_name` in `package.toml`. Embedded use
  of `WorkflowBuilder` does not change.

### Security

- **A package cannot name a file on the disk of the compiler, if the operator
  did not allow the folder** (CLOACINA-T-1728). A package could name a
  `Cargo.toml` by its absolute path, in `Cargo.toml`, in
  `[metadata.providers]` or in `.cargo/config.toml`. The build error then showed
  text of that file. The compiler now refuses the package before cargo runs, in
  the fetch and in the build. The new setting `--allow-local-path`
  (`CLOACINA_COMPILER_ALLOW_LOCAL_PATH`) has the allowed folders. It is empty by
  default. A symbolic link does not lead out of an allowed folder. A `file:` URL
  is an absolute path too.
- **A Python package runs its own module next to its package folder**
  (CLOACINA-T-1746). A process that loads packages itself (a server with
  `--single-trust`, a daemon, an embedded runner, an agent for its inline tasks)
  had one copy of a module such as `workflow/helpers.py`. So a new version of
  the package ran the module of the old one. Another package with a module of
  that name ran the module of the package that loaded first, also when it was of
  another tenant. There was no error. Now each version of each package has its
  own copy.
- **A Python package no longer gets the package folder of another package**
  (CLOACINA-T-1753). In a process that loads packages itself (a server with
  `--single-trust`, a daemon, an embedded runner, an agent for its inline
  tasks), a package that imported a name that it did not have got the code of
  the package with that package folder. This was also true when the other
  package was of another tenant. Now the import fails with
  `ModuleNotFoundError`. A vendored or installed library with that name is
  found as before.
- **A package cannot name a file outside its folder** (CLOACINA-T-1662). The
  compiler read a relative path that left the package folder, in `Cargo.toml`
  or in `[metadata.providers]` of `package.toml`. The build error then showed
  text of a `Cargo.toml` on the machine of the compiler to the tenant. The
  compiler now refuses the package before cargo runs. For an absolute path, see
  CLOACINA-T-1728.
- **After a revoke of a signing key, the server cancels each run of the
  packages that the key signed** (CLOACINA-T-1745). Before, the runs went on
  without a limit in four cases: the database refused the cancel one time, the
  database refused the record of the refusal, the server stopped between the
  revoke and the cancel, or the run used a version that a later one had
  replaced on a server that sends its tasks to agents. The server now tries
  again on each pass until each step is on record, and it checks the stored
  versions at its start. A run of a later version, which a trusted key signed,
  goes on.
- The audit row `package.signer_revoked` no longer has `cancelled_runs: 0` when
  the cancel failed. It has `null`. The new audit action
  `package.revoked_runs_cancelled` records the runs that the server cancels
  later.
- A package whose key was revoked while the server was down now gets the build
  status `failed` at the next start, as it does on a running server. Before, the
  server tried its load again and again.
- **After a revoke of a signing key, the agents stop the tasks of the packages
  that the key signed** (CLOACINA-T-1748). Before, the server changed the runs
  to `Cancelled`, but a task that an agent already ran went on to its end or
  its time limit. The revoke now has the same effect as a cancel by a person:
  each open task ends `Cancelled`, the server tells the agent to stop the work,
  and the event log of the run has one `workflow_cancelled` event with the
  reason. A run on an earlier version of the package stops too. A task marked
  `inline` still runs to its end, and its result is not used.

### Upgrade notes

Upgrade from 0.15 in the
[upgrade order](https://colliery-io.github.io/cloacina/reference/compatibility-promise/#upgrade-order).
`plugin_interface` does not change, so no Rust package needs a new publish.

**Operator, before you start the new version**

- **From 0.12 or older, upgrade to a release from 0.13.0 to 0.15.x first**
  (CLOACINA-T-1139). Only those releases rewrite stored secrets of the old
  form. Start that release once with `CLOACINA_SECRET_KEK` set. A tenant that
  was not rewritten shows at the start of 0.16.0 as a warning, `secrets cannot
  be read: the tenant's data key does not unwrap in the bound form`, with the
  tenant name. Its secrets are refused: restore the backup from before the
  upgrade and upgrade through 0.15.x, or create the secrets again.
- **Allow the folders that packages name by an absolute path**
  (CLOACINA-T-1728). A package that uses a provider or a crate by an absolute
  path does not build after the upgrade, until you allow its folder. The
  default is no folder. Set it before you start the new version: a compiler
  that must build a stored Rust package again tries that build one time.
  - `cloacina-compiler` and `cloacinactl compiler start`: `--allow-local-path
    <folder>`, or `CLOACINA_COMPILER_ALLOW_LOCAL_PATH`.
  - Builds that the server starts: `CLOACINA_TENANT_COMPILER_ALLOW_LOCAL_PATH`
    on the server. In the chart, it is `fleet.compiler.allowLocalPaths`.
  - The compiler of the chart: `compiler.allowLocalPaths`.

  A compiler with `--dev-workspace` allows that folder with no setting. A
  package with no absolute path needs nothing. A package that is loaded
  continues to run.
- **End long transactions, such as a `pg_dump`, before the migrations run.**
  There are two, on both backends. They only add nullable columns, and a
  server of 0.15 keeps working on the new schema.
  - `118_cloacina_t_1640_execution_schedule_origin` adds six columns to
    `workflow_executions` (CLOACINA-T-1640, CLOACINA-T-1722).
  - `119_cloacina_t_1665_package_load_state` adds `loaded_at` and `load_error`
    to `workflow_packages` (CLOACINA-T-1665). A version in service shows the
    load status `waiting` until a server of this release loads it.

  They fill nothing in, so their time does not grow with the number of runs:
  with 5 million runs, the two together took less than 1 second. On PostgreSQL
  they need an exclusive lock on the two tables. They wait for each open
  transaction that uses these tables, and new reads and writes of the tables
  wait behind them.
- **Let the runs of a packaged `WorkflowBuilder` end** (CLOACINA-T-1731). This
  is for a server with `--single-trust` and for a daemon. An open run of a
  workflow that a `WorkflowBuilder` in a Python package makes does not go on
  after the upgrade: its tasks have a new namespace. The run stays `Running`
  until you cancel it with `cloacinactl execution cancel`. New runs are not
  affected, and runs of the workflow in `package.toml` are not affected.
- **Look for Kerberos and LDAP in your PostgreSQL URLs** (CLOACINA-T-1602).
  The released `cloacinactl` binaries and `cloaca` wheels have no Kerberos
  (GSSAPI) login and no LDAP lookup of connection parameters. If you use one
  of them, build from source. The container images do not change.

**Operator, after the upgrade**

- Upgrade the agents with the server (CLOACINA-T-1736). An agent of 0.15.0
  cannot run a Python reactor with no graph, and it does not report why a
  reactor failed. The server still gives it such a reactor, which then shows
  as `starting`.
- A pause now holds. A fire of a poll trigger starts no paused workflow: the
  fire waits for the resume (CLOACINA-T-1729). A paused workflow also gets no
  run from a cron schedule, a reactor or a backfill, and a new version of it
  stays paused (CLOACINA-T-1698). Look for a workflow that somebody paused and
  that ran on its schedule anyway: it stops at the upgrade.
- On a server that requires signatures, a package whose signing key was
  revoked while the server was down gets the build status `failed` at the next
  start, and the server cancels its open runs (CLOACINA-T-1745).
- A tool that reads the audit log must accept `null` in `cancelled_runs` of
  `package.signer_revoked`: the cancel failed and the server tries it again.
  The new action `package.revoked_runs_cancelled` has the number of runs that
  the server cancels later (CLOACINA-T-1745).
- On a server with `--single-trust`, a `@cloaca.trigger` in a Python
  computation graph package starts to fire at the next start
  (CLOACINA-T-1645). The load ignored it before.
- The delete of a schedule takes longer when it started many runs before the
  upgrade: 30 seconds to 3 minutes for 1 million runs (CLOACINA-T-1722). This
  is also so when a new version of a package removes a trigger. The server
  copies the schedule to these runs in pages of 1000, and other work goes on.
- A tool that reads the target of a log line must know the new targets
  `cloacina_storage::…` (CLOACINA-T-1680) and `cloacina_server_fleet::…`
  (CLOACINA-T-1706). Your `RUST_LOG` directives keep their effect.

**Author of a package**

- A Python package cannot import a module that only another package has: not a
  module next to the package folder of the other package (CLOACINA-T-1746),
  and not its package folder (CLOACINA-T-1753). The import fails with
  `ModuleNotFoundError`. Such an import worked in a process that loads
  packages itself, for example a server with `--single-trust`. Put the module
  into each package that uses it, or vendor a library.
- A new version of a Python package that uses `cloaca.WorkflowBuilder` does
  not build on a server (CLOACINA-T-1731). Use `@cloaca.task` functions, with
  `workflow_name` in `package.toml`. The version in service continues to load.
- A package cannot name a file outside its folder by a relative path
  (CLOACINA-T-1662). For an absolute path, ask the operator to allow the folder
  (CLOACINA-T-1728).
- A workflow that subscribes to a packaged reactor gets the payload as JSON,
  not as a hex string (CLOACINA-T-1727). Remove your own decode step.

**User of the crates or of `cloaca`**

- Add `use cloacina::registry::RegistryDal;` for `DAL::workflow_registry` and
  `DAL::try_workflow_registry`, and
  `use cloacina::registry::PackageTaskSettings;` for
  `WorkflowPackagesDAL::task_settings_in_version` (CLOACINA-T-1680).
- **A program that makes its own `EnvFilter`** (CLOACINA-T-1680): a directive
  for a module such as `cloacina::dal=debug` no longer matches the lines of
  the storage layer. Make the filter with `cloacina::logging::env_filter(text)`
  or `cloacina::logging::env_filter_from_env()`, or add the same directive for
  `cloacina_storage::dal`. A directive for `cloacina` with no module still
  matches those lines.
- `SecretStore::bind_stored_rows` is gone (CLOACINA-T-1139). A program that
  stores secrets and did not call it on 0.13.0 to 0.15.x must call it on one
  of those releases first.
- `WorkflowExecution::cancel` and `DefaultRunner::cancel_execution` return an
  error when the execution has ended or does not exist (CLOACINA-T-1704).
- A pool with a tenant schema gives an error, not a connection, when the schema
  does not exist (CLOACINA-T-1686). `set_strict_search_path(false)` turns the
  check off.
- An embedded runner and `cloacinactl daemon` run migrations 118 and 119 at
  their start.
- Do not depend on the new crates `cloacina-storage`, `cloacina-service-dal`
  and `cloacina-server-fleet`: they have no API promise.

## [0.15.0] - 2026-12-23

### Added

- **Read one version of a package** (CLOACINA-T-1576).
  `GET /v1/tenants/{tenant_id}/workflows/{name}/versions/{version}` gives the
  workflow detail of that version, in service or not: its tasks, their docs
  and the workflow doc. It has no `priority`. A missing or deleted version is
  `404 workflow_version_not_found`. The Rust, TypeScript and Python clients
  have `get_workflow_version` (`getWorkflowVersion`). The execution page of
  the web UI shows the task docs of the version the execution ran, also after
  a newer version replaced it. An execution that names no version, or a
  version the server no longer has, shows a line that the docs are not
  available.
- **Split view in the web UI** (CLOACINA-T-1543). The page of an execution,
  a workflow, a trigger or a graph shows the list of its section in a pane
  on the left, with the open item marked. A click on another row opens that
  item and keeps the scroll position of the pane. The pane keeps the filter
  of the list the item was opened from. The Up and Down arrow keys open the
  row before or after. The pane hides to a rail, and the tab keeps that
  choice. Below 768 px the pane is hidden. The full-width lists stay at
  `/executions`, `/workflows`, `/triggers` and `/graphs`.
- **Search in the web UI** (CLOACINA-T-1544). The top bar has a search
  control, and `/` or Cmd-K (Ctrl-K) opens it on any page; `/` does nothing
  while you type in a field. It finds pages, workflows (by name, description,
  or a word of the workflow doc or a task doc), executions (by the first
  characters of the id, or by workflow name), triggers (by name, workflow or
  cron expression) and graphs (by name, node, or a word of a doc). Type
  `run` to list the workflows: Enter opens the run dialog of the one you
  pick. It asks the server for executions when the typing stops, so it
  finds any execution of the tenant by the first characters of its id.
- **The executions list filters by id prefix, start time and a waiting
  task, and counts the filter** (CLOACINA-T-1575).
  `GET /v1/tenants/{tenant_id}/executions` takes `id_prefix` (the first hex
  digits of the id), `since` and `until` (the start time, RFC 3339) and
  `waiting=true` (only executions with a task that waits). `total` is now the
  count of every execution of the filter; it was the size of the page. Each
  row has `failed_task` (the task that failed first, with `last_error`) and
  `waiting_task` (the task that has waited longest, with `wait_reason` and
  the count of the tasks that wait); each is `null` when no task failed or
  waits. The server reads them in the list query: three queries for any page
  size. The additions are optional: an older client needs no change.
  `ListExecutionsQuery` and `ExecutionSummary` of `cloacina-api-types` have
  the new fields; the Rust, Python and TypeScript clients send the new
  parameters. The web UI's search and Overview use them and make no request
  per execution.
- **Each trigger has its own URL** (CLOACINA-T-1570). The read, pause and
  resume routes of a trigger (`GET /v1/tenants/{tenant_id}/triggers/{name}`,
  `POST .../pause`, `POST .../resume`) also take the schedule `id` of a row
  of the trigger list. A name still works, and names the newest schedule
  that has it. Two cron schedules of one workflow (the schedule of the
  package and a named instance) share the workflow name, so a link by name
  could open the wrong one. The web UI opens a trigger at
  `/triggers/{id}`, from the trigger list, Overview and Started by on an
  execution. An older `/triggers/{name}` URL opens the one trigger with that
  name, or lists the triggers that share it.
- **An execution names the trigger that started it** (CLOACINA-T-1568).
  `GET /v1/tenants/{tenant_id}/executions/{exec_id}` has two new fields.
  `trigger` is the schedule that started the execution (`id`,
  `schedule_type`, `workflow_name`, `cron_expression`, `trigger_name`), or
  `null` for a manual execution, for an execution that no schedule started,
  and after a delete of the schedule. `trigger_origin` is `"manual"` or
  `null`, as in a row of the executions list. The Started by field of the
  execution page in the web UI links that one trigger. It no longer lists
  each trigger of the workflow.
- **Hyper theme in the web UI** (CLOACINA-T-1536). The theme menu of the top
  bar and the theme toggle of the connect screen offer Aurora's hyper theme
  (neon on dark), next to light, dark and system.
- **The ops metrics snapshot says where tasks run** (CLOACINA-T-1566). The
  `server` object of an `ops_metrics:global` snapshot has a new field,
  `tasks_run_in_process`. It is `true` when the server runs each task in its
  own process (`--single-trust` with the in-process executor), and `false`
  when each task goes to the agent fleet. The field is an addition: a client
  that ignores unknown fields needs no change. `ServerHealthLite` of
  `cloacina-api-types` has the field as `Option<bool>`. The web UI reads it:
  with no agents, the Health page and Overview show a fault when the tasks
  wait for an agent.

### Changed

- **The tasks of an execution come back in one fixed order**
  (CLOACINA-T-1579). `GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks`
  gives the rows in the byte order of the full task name, the same on
  Postgres and SQLite; before, the order was that of the database and could
  change between reads. The task table of the web UI lists the tasks in the
  order of the task graph (a task after the tasks it depends on, then by
  name).
- **A new shell for the web UI** (CLOACINA-T-1542). The top bar has the
  tenant switcher, a breadcrumb of the page and a health control. An
  execution opened from a workflow page or a trigger page shows that path in
  the breadcrumb; other ways in show Executions. The health control shows
  "Healthy" or the number of issues, from the same rows as the Health page,
  and "Not answering" when the live connection to the server closes and does
  not come back in 10 seconds. Its menu lists the issues and has the theme,
  the server URL and version, and Disconnect. The sidebar has three groups:
  Overview and Executions; Orchestration (Workflows, Triggers, Graphs); and
  Platform (Health, Access). The Settings page, the "Run workflow" button of
  the sidebar, the connection footer of the sidebar and the "server" badge
  of the top bar are removed. `/settings` redirects to Overview. Below
  768 px the breadcrumb has a row of its own.
- **A new tab of the web UI opens connected** (CLOACINA-T-1569). A tab that
  starts with no connection takes it from a connected tab of the same origin,
  so a Cmd-click on a row or a pasted link opens the page, on the tenant of
  the tab it came from. The API key stays in `sessionStorage`. With no
  connected tab, the connect screen shows, and the sign-in returns to the
  link. Disconnect is for one tab.
- **Task docs on the execution page of the web UI** (CLOACINA-T-1546). A
  click on a task of an execution, in the task graph or on its name in the
  task table, opens the doc panel of the workflow page with the task's `what`
  and `why`. The panel shows the docs when the execution ran the package
  version in service. For another version it says that the docs of that
  version are not available. A task, a reactor or an accumulator with no doc
  shows one line with a link to the author guide, and a workflow or a graph
  with no doc says in its Docs tab where to write one, with the same link.
  These places said "No docs" before.
- **Skipped is orange in the web UI** (CLOACINA-T-1537). The web UI uses
  Aurora 0.7.2, whose skipped colour no longer looks like failed. The
  skipped count on the workflow page uses the skipped colour, not the
  scheduled one.
- **Overview of the web UI opens with what needs attention**
  (CLOACINA-T-1545). The page starts with a "Needs attention" list: the
  failed executions that started in the last 24 hours with the failed task
  and its error (the five newest, a count of the others, and a link to all
  failed executions), the running executions with a task that waits and the
  reason (the five newest and a count of the others), the triggers whose last
  poll failed, the components and graphs that are not healthy, and the paused
  workflows. Each name is a link. With no item, one line says so. "Running
  now" and "Recently finished" follow, each with a link to Executions with a
  status filter. The platform rows are the component rows of the Health page
  and link to it. The four count tiles, the search link, the health strip of
  six tiles and the "Computation graphs" section are removed.
- **One Health page in the web UI** (CLOACINA-T-1540). The page
  `/platform/health` replaces Operations and Agent fleet. Its Components tab
  has one row per component and shows the server's version. Its Agents tab
  (`?tab=agents`) has the agents, the tenant's agent limit and provision /
  deprovision. `/operations` and `/fleet` redirect to it. A tenant with no
  agents shows as a neutral state on a server that runs tasks in its own
  process, and as a fault on a server that does not.
- **Links, URL state and page titles in the web UI** (CLOACINA-T-1538). A
  row of the Executions, Workflows and Triggers lists is a link, so the
  browser can open it in a new tab. The execution page links its workflow and
  has a Started by field. Trigger rows and the trigger page link the
  workflow. The workflow and graph pages keep the selected tab in the URL
  (`?tab=`), and their docs are in a Docs tab. The browser title names the
  page or the item.
- **One Access page in the web UI** (CLOACINA-T-1541). API keys, Secrets and
  Accounts are the tabs of one page, `/access`, and the sidebar has one
  Access link. The tab is in the URL (`/access?tab=secrets`,
  `/access?tab=accounts`). `/keys`, `/secrets` and `/accounts` redirect to
  the matching tab.
- **One vocabulary and empty states that name the next action in the web UI**
  (CLOACINA-T-1539). "Execution" is the noun on every page and "Run" the
  verb: the workflow page's "Execute" and the trigger page's "Run now" are
  "Run", and the execution page's "Re-run" is "Run again". The Triggers page
  says "triggers" in its empty and loading states, and the graphs page title
  is "Graphs". A workflow row and the workflow page show `package / workflow`.
  Each empty list says how to get its first item, with the upload page, the
  `cloacinactl` command or a link to the docs. The Graphs page with no graphs
  shows one empty state. The tabs of the Access page are links, as on the
  Health, workflow and graph pages.

### Changed (breaking)

- **Items that only tests call are no longer public** (CLOACINA-T-1435). A
  normal build does not compile them, or makes them `pub(crate)`. The
  `test-support` feature makes them public for the tests of the Cloacina
  crates. The feature is not part of the public API, and semver does not
  cover it. It adds an optional dependency, `visibility` 0.1 (0.1.1, licence
  Zlib OR MIT OR Apache-2.0), which builds only with `test-support` or
  `server-internal`.
- **Items that only the Cloacina binaries use are no longer public**
  (CLOACINA-T-1449). A normal build does not compile them, or makes them
  `pub(crate)`: the DAL of the service tables (`dal::unified::{api_keys,
  oidc_sessions, oidc_login_flows, local_accounts, login_throttle, ws_tickets,
  fleet_agents, fleet_agent_keys, fleet_result_inbox, agent_pools,
  agent_limits, agent_desired, agent_pool_scale, reactor_assignments,
  reactor_checkpoints, tenant_settings, tenant_package_sources,
  tenant_declarations, workflow_secret_refs, retention}` and their `DAL`
  accessors), `fleet::{poll, reactor}` and their re-exports,
  `delivery::{sweeper, DeliverySweeper, SweeperConfig, CompositeDeliverySink,
  run_pg_listener}`, `delivery::envelope::push_from_row`, `run_alerts`, the
  row structs of five of those tables in `dal::unified::models`, and
  `database::schema::postgres`. Also: `dal::unified::{delivery_outbox,
  audit_events, priority_grants, reactor_owner_addresses}`, their `DAL`
  accessors and `dal::unified::PrioritySetter`; `models::delivery_outbox`;
  `models::backfill::BackfillStatus`; `security::{api_keys, audit,
  fleet_secret, workflow_secret}` and their re-exports; the refusal and
  undeclared-binding items of `security` (`SecretRefusal`,
  `SecretRefusalRecorder`, `record_secret_refusal`,
  `register_secret_refusal_recorder`, `secret_bindings`, `UndeclaredBinding`,
  `undeclared_binding`, `undeclared_run_binding`); and the `fleet`
  re-exports `version`, `TaskPlacement`, `parse_cpu_millis`,
  `parse_memory_bytes`, `DEFAULT_AGENT_RESERVED_MEMORY` and
  `DEFAULT_AGENT_RESERVED_MEMORY_BYTES` (use `cloacina-api-types`). The
  `server-internal` feature builds them for `cloacina-server`,
  `cloacina-agent` and `cloacina-compiler`. The feature is not part of the
  public API, and semver does not cover it.
- **Items that only `cloacina` uses are `pub(crate)`, and unused items are
  removed** (CLOACINA-T-1434). The module paths stay, so the `RUST_LOG`
  targets of these modules do not change. Items that the crate uses only
  inside itself are no longer public in these modules (0.14.0 paths):
  `computation_graph::{limits, metrics_relay, packaging_bridge, reactor,
  reactor_host, reactor_lock_key, reactor_ownership, reactor_routing, report,
  scheduler, state_store, stream_backend}`, `security::{audit,
  workflow_secret}`, `registry::{package_description, plugin_interface,
  reconciler, workflow_registry, loader}`, `database::{admin, migration_lock,
  schema_release, connection, schema, universal_types}`,
  `execution_planner::{context_manager, priority, scheduler_loop,
  state_manager}`, `executor::context_size`, `packaging::{build_child,
  constructor_provider, provider_bundle, validation}`, `trigger::{cursor,
  dispatched}`, `models::{backfill, schedule}`, `crypto::signing`,
  `dal::filesystem_dal`, `runner::default_runner::cron_api` and
  `dal::unified`. These public paths are removed, because nothing used
  them:
  - `database::schema::sqlite`;
  - `dal::unified::oidc_sessions::RefreshSession`;
  - `registry::loader::{load_reactor_constructor_node,
    load_reactor_constructor_node_pinned}`;
  - `computation_graph::stream_backend::{StreamBackendRegistry, MockBackend,
    MockBackendProducer, mock_backend}`;
  - `computation_graph::packaging_bridge::dispatch_package_reactors_into_scheduler`
    (`dispatch_package_reactors_into_scheduler_in` stays);
  - five constants of `computation_graph::packaging_bridge`:
    `METHOD_EXECUTE_TASK`, `METHOD_GET_TASK_METADATA`,
    `METHOD_GET_TRIGGERLESS_GRAPH_METADATA`, `METHOD_INVOKE_TRIGGERLESS_GRAPH`
    and `METHOD_INVOKE_TRIGGER_POLL` (they stay in
    `cloacina-workflow-plugin`);
  - `executor::types::ExecutionScope`;
  - `models::{key_trust_acl, package_signature, signing_key, trusted_key,
    workflow_registry}` and `models::workflow_packages::NewWorkflowPackage`;
  - `security::audit::{KEY_SIGNING_CREATE_FAILED,
    log_signing_key_create_failed}`. Nothing emitted the audit event
    `key.signing.create_failed`, and the package-signing reference no longer
    lists it.
- **The fleet protocol types moved to the new crate
  `cloacina-fleet-protocol`** (CLOACINA-T-1448). `cloacina::fleet::protocol`
  is removed, and `cloacina::fleet` no longer re-exports its items (for
  example `WorkPacket`, `AgentRegisterRequest` and
  `AGENT_PROTOCOL_VERSION`). Use `cloacina_fleet_protocol::…`; the names do
  not change. The new crate depends only on `cloacina-api-types`, and
  `cloacina` depends on it. The wire format does not change.
- **Reactor and accumulator code moved out of `cloacina::computation_graph`**
  (CLOACINA-T-1571). Embedded Rust code that names an old path does not
  compile; use the new path. The old paths have no re-export. Macro output,
  Python names, metrics, HTTP routes, the wire format and built packages do
  not change.

  | Old path | New path |
  |---|---|
  | `cloacina::computation_graph::accumulator::*` | `cloacina::accumulator::*` |
  | `cloacina::computation_graph::{Accumulator, AccumulatorContext, AccumulatorError, AccumulatorRuntimeConfig, BatchAccumulator, BatchAccumulatorConfig, BoundarySender, EventSource, PollingAccumulator, accumulator_runtime, accumulator_runtime_with_source, batch_accumulator_runtime, flush_signal, polling_accumulator_runtime, shutdown_signal}` | `cloacina::accumulator::{…}` |
  | `cloacina::computation_graph::stream_backend::*` | `cloacina::accumulator::stream_backend::*` |
  | `cloacina::computation_graph::reactor::*` | `cloacina::reactor::runtime::*`; the main types also at `cloacina::reactor::*` |
  | `cloacina::computation_graph::reactor::Reactor` (struct) | `cloacina::reactor::ReactorRuntime` |
  | `cloacina::computation_graph::reactor::ReactionCriteria` | `cloacina::reactor::ReactionMode` |
  | `cloacina::ComputationReactionMode` | `cloacina::ReactionMode` |
  | `cloacina::computation_graph::reactor_host::*` | `cloacina::reactor::host::*` |
  | `cloacina::computation_graph::reactor_ownership::*` | `cloacina::reactor::ownership::*` |
  | `cloacina::computation_graph::reactor_routing::*` | `cloacina::reactor::routing::*` |
  | `cloacina::computation_graph::reactor_lock_key::*` | `cloacina::reactor::lock_key::*` |
  | `cloacina::computation_graph::registry::*` | `cloacina::reactor::endpoints::*` |
  | `cloacina::computation_graph::registry::RegistryError` | `cloacina::reactor::endpoints::EndpointRegistryError` |
  | `cloacina::computation_graph::state_store::*` | `cloacina::reactor::state_store::*` |
  | `cloacina::computation_graph::limits::*` | `cloacina::reactor::limits::*` |
  | `cloacina::computation_graph::metrics_relay::*` | `cloacina::reactor::metrics_relay::*` |
  | `cloacina::computation_graph::report::*` | `cloacina::reactor::report::*` |

  The trait `cloacina::Reactor` keeps its name. `ReactorRuntime` has the
  same methods as the struct `Reactor` had. `ReactionMode` is the one name of
  the enum that `#[reactor]` and the `Reactor` trait use; its variants
  `WhenAny` and `WhenAll` do not change. `EndpointRegistryError` has the same
  variants and error texts. `cloacina::computation_graph` keeps `scheduler`,
  `types`, `triggerless`, `global_registry`, `embedded` and
  `packaging_bridge`.
- **Package description format 3** (CLOACINA-T-1531).
  `PACKAGE_DESCRIPTION_VERSION` is 3, not 2. The metadata document of a
  package holds the doc of the workflow, the doc of each graph, and the doc
  of each reactor and accumulator. The compiler describes again each stored
  package of an older format.
- **The chart builds packages in release and keeps their `Cargo.lock`**
  (CLOACINA-T-1493). The default of `fleet.compiler.cargoFlags` is
  `[build, --release, --lib, --locked]`, not `[build, --lib]`; the default of
  `compiler.extraArgs` gets the same two flags. Before, the fetch of a build
  updated a `Cargo.lock` that did not agree with `Cargo.toml`, so a package
  could build with other versions than its lock names. With `--locked` in the
  flags, the compiler also runs the fetch with `--locked` when the package
  has a `Cargo.lock`. A lock that does not agree with `Cargo.toml` fails the
  build with the message `Cargo.lock of the package does not agree with its
  Cargo.toml`. A package with no `Cargo.lock` still builds. A release build
  takes longer than a debug build, and its code runs faster.

### Fixed

- **A package build lost to a node or k3s restart builds again**
  (CLOACINA-T-1591). A build Job whose pod was lost (for example
  `Unknown (exit 255)`) ended its package version `failed` for good, and the
  publisher had to publish again. Now a build that ends with no result on its
  row goes back to `pending` and builds again, at most 2 times. After that the
  version ends `failed` with `the build Job failed: <reason> (retried 2 times)`.
  The compiler's own result (exit 3), an OOM and the Job deadline still end
  the version `failed` at once. The Docker actuator has the same rule. Shipped
  in 0.14.0.
- **A Python computation graph runs no node after a route not taken**
  (CLOACINA-T-1527). Before, a node after the target of a route that the
  routing node did not select ran with no argument for that route, and so
  did the route targets of a routing node that did not run. Now a node with
  upstream nodes runs only when one or more of them sent a value to it. A
  node that joins two routes, or a route and another node, runs with the
  values that it got; before, it did not run when one of its upstream edges
  was a route not taken. A node that two routes of one routing node reach
  now runs; before, it never ran.
- **A failed task has its error message in the execution result**
  (CLOACINA-T-1348). `task_results[].error_message` of a failed task was
  `None`, and its status said "Unknown error", when the failure had no
  traceback (a provider member task, for example). The message was only in the
  task's `last_error`. Now the result gives `last_error`.
- **A task that fails before it runs stops its claim heartbeat**
  (CLOACINA-T-1529). With task claiming on, a task that failed before it ran
  (a bad task name, a task the runtime does not have, a version pin that does
  not match, or an input context that cannot be built) kept its heartbeat
  running and its claim set. Now the executor stops the heartbeat and releases
  the claim, as it does after a run.
- **A removed tenant's fleet takeover loop stops** (CLOACINA-T-1525). After a
  tenant delete, the takeover loop of the tenant's fleet executor read the
  removed schema every 15 seconds and logged an error each time. Now the
  removal of a tenant's runner stops the loop. Shipped in 0.13.0.

### Upgrade notes

- With the chart defaults, a package whose `Cargo.lock` does not agree with
  its `Cargo.toml` fails the build; before 0.15.0 it built (CLOACINA-T-1493).
  Run `cargo check` in the package folder to update the lock, then pack and
  publish the package again. To keep the old behavior, set
  `fleet.compiler.cargoFlags` to `[build, --lib]` (and `compiler.extraArgs`
  to `--cargo-flags-replace=build` and `--cargo-flags-replace=--lib`).

- Six `RUST_LOG` targets change with the module move (CLOACINA-T-1571):

  | Old target | New target |
  |---|---|
  | `cloacina::computation_graph::accumulator` | `cloacina::accumulator` |
  | `cloacina::computation_graph::reactor` | `cloacina::reactor::runtime` |
  | `cloacina::computation_graph::registry` | `cloacina::reactor::endpoints` |
  | `cloacina::computation_graph::limits` | `cloacina::reactor::limits` |
  | `cloacina::computation_graph::reactor_ownership` | `cloacina::reactor::ownership` |
  | `cloacina::computation_graph::reactor_routing` | `cloacina::reactor::routing` |

  A filter on the prefix `cloacina::computation_graph` no longer gets the
  reactor and accumulator logs: add `cloacina::reactor` and
  `cloacina::accumulator`. The documented target
  `cloacina::computation_graph::scheduler` does not change.
- Five `RUST_LOG` targets of `cloacinactl` change: the code of its
  `commands/` folder moved into `nouns/` (CLOACINA-T-1455). The commands,
  their flags and their help text do not change.

  | Old target | New target |
  |---|---|
  | `cloacinactl::commands::daemon` | `cloacinactl::nouns::daemon::runtime` |
  | `cloacinactl::commands::watcher` | `cloacinactl::nouns::daemon::watcher` |
  | `cloacinactl::commands::health` | `cloacinactl::nouns::daemon::health_socket` |
  | `cloacinactl::commands::cleanup_events` | `cloacinactl::nouns::admin::cleanup_events` |
  | `cloacinactl::commands::config` | `cloacinactl::nouns::config` |

  The health-socket log lines with the target `cloacina::health` keep it.
- No Helm value, server, agent or compiler flag, or environment variable
  changes in this release, and there is no new migration.
- Stored packages and package description format 3 (CLOACINA-T-1531): no
  package is built again. After the upgrade, the compiler describes again
  each package in service whose metadata document has an older format, five
  packages on each sweep tick, from the stored library (Rust) or the stored
  archive (Python). No package leaves service while it waits.
  `cloacina-compiler --maintenance` runs the same pass once. A package that
  the compiler cannot describe gets a `describe_error` with the reason, and
  this compiler version does not try it again.
- For Rust code that uses the `cloacina` crate:
  - Change the paths of the reactor and accumulator items (the table in
    Changed (breaking), CLOACINA-T-1571).
  - Change `cloacina::fleet::protocol::…` and the fleet protocol items of
    `cloacina::fleet` to the new crate `cloacina-fleet-protocol`
    (CLOACINA-T-1448). Add it as a dependency, at the version of
    `cloacina`.
  - Code that named an item that is now `pub(crate)`, hidden or removed
    (CLOACINA-T-1434, T-1435, T-1449) does not compile. These three
    changes keep public each item that the docs, the examples and the
    macro output use.
  - The features `test-support` and `server-internal` are for the Cloacina
    crates. They are not part of the public API, and semver does not cover
    them.
- The SQL providers (`cloacina-provider-duckdb`, `-mysql` and `-postgres`)
  now share code in a new crate, `cloacina-provider-sql-common` 0.1.0
  (CLOACINA-T-1452). The providers release on their own: this release
  does not publish it or the providers.

## [0.14.0] - 2026-12-13

### Added

- **Tenant members from the tenants file** (CLOACINA-T-1521). Each
  `members` entry of a tenant (`email`, `role`, `max_priority`) becomes an
  OIDC allowlist rule on the new match `email:<address>`. `CLOACINA_OIDC_MAP`
  takes `email:` rules too. An `email:` rule compares the full address
  without case, and matches only when the IdP says `email_verified` is true,
  as a `domain:` rule. The member rules come before the rules of the map.
  Each replica installs them at start and at each change of the file, with
  no restart; a file that is not valid keeps the last members. A person in
  many tenants gets a membership in each. A person taken out of the file,
  or whose tenant is taken out, is refused at the next refresh. No API route
  writes the allowlist.
- **The API refuses writes to what the tenants file declares**
  (CLOACINA-T-1516). For a declared tenant, the tenant create and delete,
  the limit routes, the settings route, and the `PUT` and `DELETE` of a
  declared pool answer `409 declared_in_tenants_file`. So do the `PUT` of a
  new pool, and the secret writes for the name of a declared workflow
  secret. Platform admin keys get the refusal too. The message names the
  tenant or the pool and the file. A tenant or a pool that no file declares
  stays API-managed, also after the file stops listing it. `GET /v1/tenants`
  and the pool answers gain `managed_by` (`file` or `api`), and a tenant
  that the file no longer lists gains `undeclared_at`. `cloacinactl tenant
  list` and `tenant pool list|get` show them.
- **The server chart declares tenants from its values** (CLOACINA-T-1517).
  The new values `tenants.items`, `tenants.allowEmpty`,
  `tenants.existingConfigMap`, `tenants.existingConfigMapKey` and
  `tenants.pollSeconds` (default 30). With `tenants.items` set, the chart
  renders the tenants file into the ConfigMap `<release>-tenants`. With
  `tenants.existingConfigMap` set, the chart mounts that ConfigMap instead and
  does not use `tenants.items`. The server pod mounts the ConfigMap as a
  directory at `/etc/cloacina/tenants` and gets `--tenants-file` and
  `--tenants-file-poll-s`. The pod has no checksum of the ConfigMap, so a
  change does not restart the server. The new `values.schema.json` checks
  `tenants` at `helm template` and `helm install`, and refuses an unknown
  field; the other values stay open. With no `tenants` value, the chart
  renders as before.
- **The operator chooses the sign-in tabs of the UI** (CLOACINA-T-1522).
  `CLOACINA_UI_LOGIN_METHODS` (flag `--ui-login-methods`, chart value
  `server.uiLoginMethods`) lists the tabs of the connect page in order:
  `sso`, `password`, `key`. The page opens on the first tab. Any method can
  be left out, `key` too. A bad list stops the start. Not set: the tabs of
  before. The new public route `GET /v1/auth/methods` gives the list, without
  `sso` when the server has no OIDC sign-in. The page reads it on load and
  when the server URL changes; with no answer (an older server) it shows the
  three tabs. The setting changes only the page: it does not turn off a
  sign-in route. The Rust, Python and TypeScript clients have `auth_methods`
  (`authMethods`).
- **A route that gives the context values of an execution**
  (CLOACINA-T-1507). `GET /v1/tenants/{tenant_id}/executions/{exec_id}/context`
  gives the context of the execution and the context that each task returned.
  Before, a user had to read the `contexts` table in the database. The route
  needs `executions.read`, as the other execution read routes. A string that
  holds a value of a stored secret of the tenant, and the value of an
  encrypted input, come as `{"$redacted": "<reason>"}`. A context over 1 MiB
  comes with its size and `truncated`, and no values. After 4 MiB of contexts
  in one answer, the next contexts also come without values.
  `cloacinactl execution context <ID>` prints them. The Rust, Python and
  TypeScript clients have `get_execution_context` (`getExecutionContext`).
- **A pool names its own Kubernetes Secrets** (CLOACINA-T-1510). Three new
  pool settings: `secret_env` gives the keys of each named Secret to the pods
  as environment variables, after `cloacina-tenant-env`, in order.
  `secret_files` mounts each named Secret as files, read-only, mode 0440,
  below `/var/run/cloacina/secrets/`. `tenant_env: false` leaves
  `cloacina-tenant-env` out of the pool. `PUT /v1/tenants/{tenant_id}/pools/{pool}`
  takes them, and `cloacinactl tenant pool set` has `--secret-env`,
  `--secret-file` and `--no-tenant-env`. The server refuses the Secrets that
  hold its own credentials, and a path outside the root. A pool with none of
  the settings keeps its Deployment, so an upgrade restarts no pod. The
  Docker actuator ignores the settings with a warning. An older `cloacinactl`
  that writes a pool removes the settings: update it first.
- **A pool shows a missing Secret** (CLOACINA-T-1511). The pool routes give
  `problems`: one sentence for each Secret that the pods of the pool wait
  for, with its name and namespace. The Kubernetes actuator reads the waiting
  reason of the pods (`CreateContainerConfigError`) and their `FailedMount`
  events. It does not read Secrets. The new gauge
  `cloacina_pool_secret_missing{tenant,pool}` is `1` for such a pool. The
  problem goes away when the Secret is there and the pods start. The chart's
  fleet ClusterRole gets `list` on `events`.

- **`cloacina-server check-tenants-file`** (CLOACINA-T-1512). The command
  checks a tenants file (`apiVersion: cloacina.io/v1`, `kind: Tenants`) with
  no database and no cluster, for CI. It exits 0 when the file is valid, and
  1 with every error and its place when it is not. A tenant has `name`,
  `max_agents`, `refuse_dirty_packages`, `pools`, `workflow_secrets` and
  `members` (`email`, `role`, `max_priority`). A
  pool body has the field names of `PUT /v1/tenants/{tenant_id}/pools/{pool}`,
  so one body works in the file, in `cloacinactl tenant pool set --file` and
  in the API. The check refuses an unknown field at each level, and applies
  the checks of the tenant and pool routes: the tenant name, the Kubernetes
  namespace, the pool settings and the ServiceAccount annotations. A member
  has an email of plain syntax, once per tenant, the role `read`, `write` or
  `admin`, and a priority limit from 0 to 10, as an OIDC rule. A file
  with no tenant needs `allow_empty: true`.
- **The server applies a tenants file** (CLOACINA-T-1515). With
  `--tenants-file <PATH>`, the server reads the file at start, after the
  migrations, and every `--tenants-file-poll-s` seconds (default 30). It
  compares the SHA-256 digest of the content, so it sees a Kubernetes
  ConfigMap update; a change does not restart the server. One replica applies
  the file, under a Postgres advisory lock. A tenant of the file is made, or
  adopted if it exists; the file's `max_agents`, `refuse_dirty_packages` and
  pools replace the stored ones. A tenant or a pool that the file no longer
  lists is marked undeclared, and nothing is removed. A file that is not
  valid applies nothing, and the last applied file stays. A file that the
  server cannot read at start stops the start. A pool quantity written as a
  YAML number (`cpu_limit: 2`) is read as a string. `GET /v1/tenants-file` and
  `cloacinactl tenants-file status` give the state, the errors and the
  declarations. New metrics: `cloacina_tenants_file_applies_total{outcome}`,
  `cloacina_tenants_file_valid`,
  `cloacina_tenants_file_last_applied_timestamp_seconds` and
  `cloacina_tenants_file_undeclared{kind}`. New audit actions:
  `tenant.adopt`, `tenant.update`, `tenant.undeclare`. The Rust, Python and
  TypeScript clients have `tenants_file_status` (`tenantsFileStatus`). The
  server does not apply `members` yet.
- **Workflow secrets from the tenants file** (CLOACINA-T-1518). A
  `workflow_secrets` entry of a tenant names a Kubernetes Secret and the
  packages whose tasks get it. The server stores the names only. The
  Kubernetes actuator mounts each Secret in every pool of the tenant,
  read-only, mode 0440, at `/var/run/cloacina/workflow-secrets/<name>/`. At
  dispatch, a package outside the list is refused with the audit row
  `secret.refused`. The work packet carries the name (the new optional field
  `workflow_secret_refs`), and the agent reads the files and sends the value
  to the worker over stdin. An agent from before this release refuses the
  name, so the task fails and gets no value. `ctx.secret(name)` gives one
  field per key of the Secret. A single-trust server reads the same path for
  a task in its process; `CLOACINA_WORKFLOW_SECRETS_DIR` moves the path. No
  `CLOACINA_SECRET_KEK` is needed. `GET /v1/tenants/{tenant_id}/secrets`
  lists them with `kind: "kubernetes"`, `k8s_secret` and `packages`; a stored
  secret has `kind: "stored"`. `POST .../secrets` refuses the name of a
  workflow secret with `409 workflow_secret_exists`. Secrets are
  tenant-scoped: any task of the tenant can read the mounted files, and the
  package list decides only which tasks get the value through `ctx.secret`.

### Fixed

- **`package versions` with a workflow name names the package** (CLOACINA-T-1509).
  `cloacinactl package versions smp_probe` said `package 'smp_probe' has no
  versions` when the package was `smp-probe`. Now the error names each package
  of the tenant that holds the workflow `smp_probe`. For a name that is not a
  package or a workflow, the error says so. The error code stays
  `workflow_not_found`. The CLI now shows the message of a 404 as it is, not in
  quotes after the word `resource`.
- **A package build turns on the `packaged` feature** (CLOACINA-T-1502). The
  compiler added an empty `packaged` feature to a package without one, but
  did not turn it on. `cloacinactl package build` did not turn it on either.
  A package that depends only on `cloacina-workflow` then failed with
  `cannot find cloacina`. This includes the package that `cloacinactl package
  new` makes. The compiler now always adds `--features packaged` to the cargo
  flags. `cloacinactl package build` uses `--features packaged` when the
  package declares the feature. Otherwise it turns the feature on for the
  package's own crate, and does not change `Cargo.toml`. A package that turns
  `packaged` on by default still builds.

- **A failed package build fails its build Job** (CLOACINA-T-1503). The
  compiler wrote `failed` on the package and then ended with exit 0, so on
  Kubernetes the build Job reported Succeeded, and on Docker the build
  container exited 0. `cloacina-compiler --build-id` (and its fetch
  container, `--fetch-only`) now ends with exit 3 when the package ends
  `failed`, so the Job is Failed. Kubernetes does not run the build again
  (`backoffLimit: 0`). The build status and the build error are as before,
  and the server writes nothing more on the package. A maintenance build
  still ends with exit 0: the result of each package is on the package.

- **An agent loads a Rust package library from its file** (CLOACINA-T-1505).
  A worker read the whole library into memory, and the load wrote two more
  copies from it. The task's memory limit counted about twice the library's
  size while the package loaded, so a large library could stop the first
  attempt of a task. The worker now copies the library file on disk for each
  load. On Linux the load adds less than 1 MiB to the task's memory for a
  library of any size. A task stopped for memory before its package loaded now says so:
  `task exceeded its memory limit of <limit> while loading the package`.

- **A shorter build error for a failed Rust build** (CLOACINA-T-1508). The
  build error held all of cargo's output, so a package with many
  dependencies stored hundreds of `Compiling` lines before the error. The
  compiler now leaves out the cargo progress lines (`Compiling`,
  `Downloaded`, `Checking`, `Updating` and others) and writes their count:
  `... 118 progress lines left out`. It keeps each other line: the error
  and warning blocks and the end of the output. When the output has no
  error block, the build error is the end of the output, as before. The
  64 KiB cap stays, and the cut is now on a character boundary.

- **A Rust package with two versions does not pack** (CLOACINA-T-1506). A
  Rust package has a version in `Cargo.toml` and in `package.toml`. The
  server reads only the version of `package.toml`. An author who changed only
  `Cargo.toml` got `Package already exists` at upload, with no word on where
  the version came from. `cloacinactl package validate`, `pack`, `build` and
  `publish` now refuse a Rust package whose two versions differ, and name both
  files and both versions. A package that packed before with two different
  versions is now refused. The "already exists" error now says that the
  version is the one in `package.toml`.

### Upgrade notes

- Migration `116_cloacina_t_1513_create_tenant_declarations` adds the tables
  `tenant_declarations` and `tenants_file_state`, on Postgres
  (CLOACINA-T-1513). They hold the tenants and pools that the tenants file
  declares, and the last apply of the file. A server with no tenants file
  leaves them empty. Tenant removal deletes the rows of the tenant.
- Migration `117_cloacina_t_1518_create_workflow_secret_refs` adds the table
  `workflow_secret_refs` to each schema, on Postgres (CLOACINA-T-1518). It
  holds the workflow secrets of the tenant: names, Kubernetes Secret names
  and packages, never a value. A server with no tenants file leaves it empty.
- Update `cloacinactl` before you use the pool fields `tenant_env`,
  `secret_env` and `secret_files` (CLOACINA-T-1519). An older `cloacinactl`
  does not know them: a pool that it writes loses them. The server refuses a
  write to a pool that the tenants file declares, from any client.
- The `cloacina-server` chart has a values schema, `values.schema.json`.
  Helm checks the `tenants` values against it at `helm template`, `helm
  install` and `helm upgrade`, and refuses an unknown field there. The other
  values stay open: the values of 0.13.1 render as before.
- `cloacina-server` does not start when `CLOACINA_UI_LOGIN_METHODS`
  (`--ui-login-methods`, chart `server.uiLoginMethods`) has an unknown
  method, an empty entry or a method two times. The error names the
  setting. An empty value is the same as no value.

## [0.13.1] - 2026-12-10

### Added

- **Package sources per tenant** (CLOACINA-T-1483). A tenant admin, or a
  platform admin, sets the private git hosts, cargo registries and Python
  index that the builds of the tenant fetch from: `GET`
  `/v1/tenants/{tenant_id}/package-sources`, `PUT` and `DELETE`
  `/v1/tenants/{tenant_id}/package-sources/{name}`, and `cloacinactl tenant
  package-source list|set|remove`. The kinds are `git_https` (a token per
  host), `git_ssh` (a private key and `known_hosts`), `cargo_registry` (an
  index URL and an optional token) and `python_index` (a URL with an optional
  user name and password). The server encrypts each credential with its
  secrets key (`CLOACINA_SECRET_KEK`); a source with a URL alone needs no
  key. No answer, log or audit row holds a credential. On Kubernetes, the
  server writes the sources into the Secret `cloacina-package-sources` of the
  tenant namespace before each build; an operator's Secret
  `cloacina-package-sources-operator` in the namespace takes its place. The
  audit rows are `package_source.set` and `package_source.delete`. The new
  how-to "Set Private Package Sources" shows each kind, the operator's Secret, a source inside a VPC and a private
  monorepo (CLOACINA-T-1486).
- **The build fetches with the tenant's package sources** (CLOACINA-T-1484,
  COLLIERY-I-0707). On Kubernetes, the build Job of a package now runs an
  init container `fetch` (`cloacina-compiler --build-id <id> --fetch-only`)
  before the build container. Only the fetch mounts the package sources
  Secrets, and it writes the git, SSH and cargo settings into an `emptyDir`
  in memory. It fetches git dependencies over HTTPS with a token or over SSH
  with a key and `known_hosts`, crates from private cargo registries with or
  without a token, and Python wheels from the tenant's index. The build
  container then fetches offline and runs the package's code with no
  credential in its environment or on its file system. A fetch with a
  credential uses a cargo home of its own and reads no cargo setting of the
  package or of the shared cache. A failed fetch fails the build; the reason
  names the Secret and the source, never a credential. New compiler flags:
  `--fetch-only`, `--fetch-dir`, `--fetch-private-dir`, `--package-sources`.
  The compiler images hold `openssh-client`. A maintenance build has the two
  containers too (CLOACINA-T-1496): its fetch (`--maintenance --fetch-only`)
  fetches the crates of each package that the interface pass may rebuild from
  kept source, so a rebuild after an upgrade reaches the tenant's private
  sources and runs offline. A failed fetch of one package does not stop the
  others. That package waits and a later maintenance build tries again, after
  5, 20, 80 and 320 minutes (CLOACINA-T-1499); a package that waits is not
  due, so it starts no maintenance build. After the fifth failed fetch the
  package needs a new publish: the reason names the Secret and the source,
  and the step is to make the source reachable. When the fetch cannot read
  the sources Secret, no package is marked and each one waits 15 minutes.
  Migration 115 adds `workflow_packages.fetch_failures` and
  `fetch_retry_at`. Pods with `hardened=false` and the
  Docker actuator fetch in one container, with no package sources.
- **Build limits per package** (CLOACINA-T-1485, COLLIERY-I-0707). A
  `package.toml`, Rust or Python, can declare the resources and the timeout
  of its build in `[metadata.build]`: `cpu_request`, `cpu_limit`,
  `memory_request`, `memory_limit` (Kubernetes quantities) and `timeout_s`.
  The build Job on Kubernetes uses them. `CARGO_BUILD_JOBS` is the declared
  CPU limit, rounded up. A declared memory limit sets the address space limit
  of each build process at the operator's ratio of
  `CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM` to
  `CLOACINA_TENANT_COMPILER_MEMORY_LIMIT` (`8G` and `6Gi` give `16384M` for
  `12Gi`). A value the package does not declare is the operator's default,
  the `CLOACINA_TENANT_COMPILER_*` settings of today. New settings
  `CLOACINA_TENANT_COMPILER_MAX_CPU_REQUEST`, `_MAX_MEMORY_REQUEST`,
  `_MAX_CPU_LIMIT`, `_MAX_MEMORY_LIMIT` and `_MAX_BUILD_TIMEOUT_S` (chart
  `fleet.compiler.buildCaps.*`) cap each value; one not set is the default.
  An upload over a cap is refused with `400 build_limits_refused`, and the
  message names the cap. A package over a cap that went down after its upload
  fails its build with the reason; nothing is clamped. A package with no
  `[metadata.build]`, and each package uploaded before, builds as before. A
  maintenance build, which may rebuild packages from kept source, gets the
  largest value of the defaults and of each package it may rebuild. The
  Docker actuator uses the defaults. The server now
  refuses at start a `CLOACINA_TENANT_COMPILER_CPU_REQUEST`, `_MEMORY_REQUEST`
  or `_MEMORY_LIMIT` that is not a quantity, and a default above its cap.
  The package manifest reference lists the section, the defaults and the caps (CLOACINA-T-1486). The
  metric `cloacina_build_jobs_failed_total` has the new `reason` `refused`.

### Changed (breaking)

- **The Python index URL of the server serves the tenant `public` only**
  (CLOACINA-T-1483). On Kubernetes, the builds of another tenant no longer
  get `CLOACINA_TENANT_COMPILER_PYTHON_INDEX_URL`
  (`fleet.compiler.python.indexUrl`). Such a tenant sets its own index as a
  package source. The Docker actuator does not change. The server no longer
  sets `CLOACINA_COMPILER_PYTHON_INDEX_URL` in a Kubernetes build Job: the
  fetch step reads the index from the package sources Secret.

### Fixed

- **`ExecutorMetrics::avg_duration_ms` reports the mean task duration**
  (CLOACINA-T-1474). It was always 0. It is now the mean duration in
  milliseconds of the task attempts that the executor finished since it
  started, and 0 before the first one. The thread executor and the fleet
  executor read the durations that `cloacina_task_duration_seconds` records.
  Code that reads `TaskExecutor::metrics()` gets the new value.

- **The fleet executor reports `total_executed` and `total_failed`**
  (CLOACINA-T-1474). `FleetExecutor::metrics` always reported 0 for both. It
  now reports the counts of its result handler, as the thread executor does.
  - Rust API: `TaskResultHandler` adds `avg_duration_ms`, `total_executed`
    and `total_failed`.

- **The server's LISTEN connections use TLS** (CLOACINA-T-1481). The
  `LISTEN` connections of `delivery_outbox`, `fleet_result_inbox` and
  `cloacina_api_keys_revoked` connected without TLS. A Postgres that requires
  TLS (such as Aurora with `rds.force_ssl=1`) refused them, and the server
  logged `LISTEN connection lost` every second. They now take TLS from
  `sslmode` in the database URL, like the pool: `disable`, `allow`, `prefer`
  (the default), `require`, `verify-ca` and `verify-full`, with
  `sslrootcert`, `PGSSLMODE` and `PGSSLROOTCERT`. A checked certificate may
  chain to the native roots, the extra CA bundle or `sslrootcert`.
  `verify-ca` checks the host name too. A refused connection now logs the
  server's reason, not only `db error`.

- **Cron instance and schedule changes wake the scheduler** (CLOACINA-T-1479).
  `register_cron_workflow_instance`, `register_cron_workflow_instance_with_options`,
  `unregister_workflow_instance` and `update_cron_schedule` did not wake the
  cron scheduler, so a new or changed schedule waited for the scheduler's next
  timer, up to `cron_poll_interval`, before its first fire. They now wake it,
  as the other cron APIs do.

- **A connection method of the wrong backend returns an error, not a panic**
  (CLOACINA-T-1475). In a build with both the `postgres` and `sqlite`
  features, `Database::get_connection_with_schema` and
  `Database::get_postgres_connection` panicked on a SQLite database, and
  `Database::get_sqlite_connection` panicked on a PostgreSQL database. Each
  now returns an error that names the backend of the database.

- **A disabled local account's keys stop working at once** (CLOACINA-T-1423).
  `DELETE /v1/tenants/{tenant_id}/accounts/{account_id}` set only the status
  of the account, so the keys of its sign-ins worked until they expired, up
  to 15 minutes. The server now revokes those keys in the same transaction
  and sends the key revocation notice, so each server refuses them. When the
  account is enabled again, the keys stay revoked.

- **An event for a full accumulator goes to the outbox** (CLOACINA-T-1478).
  When the accumulator was on this server and each of its channels was full,
  `reactor_routing::inject_event` returned an error to the caller (the
  WebSocket and REST forwarding paths). It now writes
  the event to the delivery outbox and logs a warning; the owning server's
  relay delivers it when there is room. With no outbox (embedded), it returns
  `AccumulatorSendFailed`.

- **Builds no longer fail to start threads on a busy node** (CLOACINA-T-1498,
  in 0.13.0). The build children's `RLIMIT_NPROC`
  (`--build-rlimit-procs`, `CLOACINA_COMPILER_BUILD_RLIMIT_PROCS`) was 256.
  The kernel counts every process and thread of the uid on the host against
  it, also those of other pods, and the server, the agents and the builds all
  run as uid 10001. On a node with more than 256 such tasks every build
  failed with `failed to spawn thread: Os { code: 11, kind: WouldBlock }`. The
  default is now 32768, a backstop for the uid. The limit of one build is the
  pids limit of its container: the Docker actuator now starts each build
  container with `--pids-limit 4096`; on Kubernetes it is the kubelet's
  `podPidsLimit`, a node setting.

- **A server roll no longer drops a request in flight** (CLOACINA-T-1501).
  The server chart had no `preStop` delay: a replica that stopped during a
  roll closed its listener while the Service still sent it requests, so a
  request could get no answer. The chart now has `shutdownDelaySeconds`
  (default 5, 0 turns it off): a stopping replica sleeps that long before it
  gets SIGTERM. A roll takes about that much longer per replica.

### Upgrade notes

- The roll from 0.13.0 can drop a request in flight as each replica of
  0.13.0 stops: those replicas have no `preStop` delay. A client that retries
  does not see it. Rolls from 0.13.1 on keep serving until the Service drops
  the replica (CLOACINA-T-1501).
- Migration `113` adds the column `workflow_packages.build_limits`
  (CLOACINA-T-1485). Migration `114` adds the table `tenant_package_sources`,
  on Postgres (CLOACINA-T-1483). Migration `115` adds
  `workflow_packages.fetch_failures` and `fetch_retry_at` (CLOACINA-T-1499).
- A tenant other than `public` that builds Python packages from the index of
  the server needs its own `python_index` package source:
  `cloacinactl tenant package-source set <tenant> <name> --kind python-index
  --url <url>` (CLOACINA-T-1483).
- The server starts build Jobs with the new compiler flags of
  CLOACINA-T-1484: run the compiler image of the same release as the server.
  A compiler image of your own needs `git` and `openssh-client`. The server
  writes the key `python-index-url` of the Secret `cloacina-compiler-db`
  empty; the URL is in the package sources Secret.
- The default of `--build-rlimit-procs` is now 32768 (CLOACINA-T-1498). If
  you set `CLOACINA_COMPILER_BUILD_RLIMIT_PROCS` to work around build
  failures in 0.13.0, you can remove it. To limit the processes of one build
  on Kubernetes, set `podPidsLimit` in the kubelet configuration of the nodes
  that run build Jobs: a pod spec has no such field. The Docker actuator sets
  `--pids-limit 4096` on each build container.

## [0.13.0] - 2026-12-07

### Upgrading to 0.13.0

Read this first. Each line points to its entry below by task code.

0.13.0 is an epoch start. The compatibility promise (rolling upgrades, one
minor of version skew) begins with 0.13.0: the upgrade from 0.12 makes no such
promise. Plan a maintenance window, and expect work in flight at the stop to
be lost.

1. **A full stop from 0.12.** There is no rolling upgrade from 0.12. Stop
   every server and every compiler, back up the database, then start 0.13.0.
   The service is down between the two. Rollback is the restore of the
   backup. On Kubernetes, follow "The upgrade from 0.12 to 0.13.0" in
   Deploying to Kubernetes.
2. **Give every agent you run a new key.** 0.13.0 accepts only keys of the
   role `agent` on the agent routes, and 0.12 made agent keys of the role
   `read`; no migration changes them. Agents that the server's actuator
   manages get new keys and new pods by themselves. An agent you run
   yourself needs `cloacinactl key create --role agent` and a restart with
   the new key before it gets work. A task that ran on such an agent at the
   stop cannot report its result, and ends when the agent restarts
   (CLOACINA-T-1055).
3. **Build every Rust package again.** 0.13.0 has plugin interface 9 (0.12
   has 7), fidius ABI 600 and `CloacinaLog` version 2. The server refuses a
   Rust package or native provider that 0.12 built.
   `cloacinactl package list --needs-new-build --all-tenants` lists them.
   Change each package's `cloacina` pins to `0.13` and publish it again.
   Python packages are not affected (CLOACINA-T-1303, CLOACINA-T-1310,
   CLOACINA-T-1085).
4. **The global tables move to `cloacina_global` at the first start**, once,
   under the migration lock. The state of the reactors and accumulators of
   each named tenant starts empty (CLOACINA-T-1080).

The breaking changes, by who must act.

Operators:

- Chart: say where tasks run (`server.singleTrust`, `fleet.actuator` or
  `fleet.externalAgents`), or the 0.12 values do not render (CLOACINA-T-1075).
- Without single trust the server runs no tenant code;
  `--default-executor default` needs `--single-trust` (CLOACINA-T-1075).
- Chart: network policies are closed by default; list your clients in the
  `networkPolicy.from` values (CLOACINA-T-1069).
- Chart: `/metrics` moves to port 9090 and its own Service (CLOACINA-T-1025).
- Chart: the API Service has no endpoints until the first new server pod is
  ready (CLOACINA-T-1285).
- Kubernetes agent pods roll once; the server needs `list` and `patch` on
  `pods` (CLOACINA-T-1145, CLOACINA-T-1290).
- The Postgres user of the server needs the `ADMIN` option on each
  `<tenant>$server` role; a tenant named `cloacina_global` stops the start
  (CLOACINA-T-1080).
- With `CLOACINA_SECRET_KEK`, stored secrets are rewritten at the first
  start; 0.12 cannot read them (CLOACINA-T-1071).
- The bootstrap key works only while no live platform admin key exists
  (CLOACINA-T-1065).
- A badly formed `CLOACINA_OIDC_MAP` rule, or a bad priority in it, stops the
  start (CLOACINA-T-1231, CLOACINA-T-1123).
- A `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS` that is not whole seconds stops
  the start (CLOACINA-T-1123).
- An agent needs a key of the role `agent`; 0.12 had no such role. The
  Kubernetes actuator makes new keys itself; give each agent that you run a
  new key (CLOACINA-T-1055).
- The agent refuses `--api-key`: use `CLOACINA_API_KEY` or `--api-key-file`
  (CLOACINA-T-1256).
- Agents and their workers set `no_new_privs`: setuid helpers stop working
  (CLOACINA-T-1255, CLOACINA-T-1265).
- Tasks run in worker processes with a memory limit (CLOACINA-T-1028); poll
  triggers too (CLOACINA-T-1143).
- The autoscaler scales on waiting work: `CLOACINA_AUTOSCALE_UP_THRESHOLD`
  and `CLOACINA_AUTOSCALE_DOWN_THRESHOLD` no longer apply (CLOACINA-T-1029).
- The agent drain variable is `CLOACINA_AGENT_DRAIN_SECONDS`
  (CLOACINA-T-1029, CLOACINA-T-1202).
- Keys of the Kubernetes actuator expire and rotate (CLOACINA-T-1083).
- A signing key revoke unloads the packages it signed, with no restart
  (CLOACINA-T-1119, CLOACINA-T-1151).
- Metrics: `cloacina_waiting_tasks` and
  `cloacina_oldest_waiting_task_age_seconds` have a `priority` label
  (CLOACINA-T-1123); the `invalid_signature` label is `invalid_key` and
  `cloacina_reactor_deduped_events_total` is gone (CLOACINA-T-1242).
- Migrations 051 to 079, 086, 087, 089 and 108 to 112 run at the first
  start: back up first (see Upgrade notes).
- Builds run as Jobs: the server deletes each tenant compiler Deployment and
  starts a Job per build. A ClusterRole of your own needs `create`, `delete`,
  `get` and `list` on `batch/jobs`; Kubernetes 1.26 or later. Chart values
  `fleet.compiler.cacheClaim.*` move to `fleet.compiler.cache.*`
  (COLLIERY-I-0705).
- Reactors run on agents: upgrade the agents with the server, and keep one
  live agent for each tenant with a reactor. A reactor holds one agent slot
  all the time (COLLIERY-I-0689).

Package authors and embedded Rust users:

- Rust 1.100 or later (CLOACINA-T-1303).
- Native providers: fidius 0.6, async task and trigger members, `Send`
  futures (CLOACINA-T-1304).
- The tasks of one Rust package run at the same time: check shared state
  (CLOACINA-T-1310).
- `#[task]`: an unknown `retry_backoff` or `retry_condition` does not build;
  pattern lists move to `retry_patterns` (CLOACINA-T-1221). The default
  maximum retry delay is 60 s (CLOACINA-T-1234). The transient words and
  multi-condition rule changed (CLOACINA-T-1220).
- A task reads only the secrets its package declares (CLOACINA-T-1081).
- Each workflow version and fingerprint changes once (CLOACINA-T-1211,
  CLOACINA-T-1260).
- More packages are refused at load: an unknown `accumulator_type`
  (CLOACINA-T-1235), any graph load error (CLOACINA-T-1153), a subscriber
  outside its reactor's contract (CLOACINA-T-1262), a trigger rule that names
  an unknown task (CLOACINA-T-1246), a graph bound to a reactor of another
  input strategy (CLOACINA-T-1135).
- In-process executions are pinned to their package version
  (CLOACINA-T-1137).
- New enum variants: `TaskError::ExecutionFailedWithHint` (CLOACINA-T-1354),
  `TriggerError::CursorTooLarge` (CLOACINA-T-1307),
  `ContextError::InvalidScope` (CLOACINA-T-1241), `TaskState::Cancelled`
  (CLOACINA-T-1166), `ValidationError::UnknownTriggerRuleTask`
  (CLOACINA-T-1246).
- Changed Rust items: `From<cloacina::ContextError> for TaskError` removed
  (CLOACINA-T-1241); `GraphResult::Completed` (CLOACINA-T-1263);
  `BackendType::from_url` (CLOACINA-T-1206); `release_runner_claim`
  (CLOACINA-T-1349); package metadata types (CLOACINA-T-1224);
  `ReactorRegistration` and `ReactorPackageMetadata` (CLOACINA-T-1189);
  `ReconcilerConfig` (CLOACINA-T-1229, CLOACINA-T-1230);
  `#[stream_accumulator(state = T)]` needs `Serialize` (CLOACINA-T-1228);
  unused items removed (CLOACINA-T-1242).
- Python: `context[key]` (CLOACINA-T-1216), `list_trigger_schedules`
  (CLOACINA-T-1214), `WorkflowBuilder` (CLOACINA-T-1215, CLOACINA-T-1267),
  embedded triggers now poll and schedule (CLOACINA-T-1236,
  CLOACINA-T-1268), graph argument order (CLOACINA-T-1217),
  `ComputationGraphBuilder` targets (CLOACINA-T-1213), accumulator kinds
  (CLOACINA-T-1218).
- Stream providers: stream accumulator interface version 2; build each one
  again (CLOACINA-T-1323). Graph runner removals in the Rust API
  (CLOACINA-T-1325).

SDK and CLI users:

- A key request must name its `role` (CLOACINA-T-1055).
- Package delete answers 404 for a missing version and 409 while it builds
  (CLOACINA-T-1122, CLOACINA-T-1296).
- A run or instance that binds an undeclared secret answers
  `400 secret_not_declared` (CLOACINA-T-1134).
- Execute answers `404 workflow_not_loaded` for a workflow the server cannot
  load (CLOACINA-T-1312).
- `PUT .../pools/{pool}` answers `400 invalid_pool_settings`;
  `AgentPoolInfo.settings` has its own type (CLOACINA-T-1149).
- `FireReactorResponse.mode` is `FireModeInfo` (CLOACINA-T-1162).
- `ClientError::Auth` and `ClientError::InvalidRequest` hold an
  `ApiErrorDetail` (CLOACINA-T-1141).
- An expired key answers `401 key_expired` (CLOACINA-T-1083).
- A tenant name whose namespace is taken answers `409 tenant_namespace_taken`
  (CLOACINA-T-1070).
- A `config.toml` that does not parse stops `cloacinactl` (CLOACINA-T-1205).

### Changed (breaking)

- **Server: a package build runs as a Job, not in a long-running compiler
  pod** (COLLIERY-I-0705, CLOACINA-T-1409, CLOACINA-T-1410). With the
  Kubernetes actuator and `fleet.compiler.enabled`, the fleet loop starts one
  Job `cloacina-build-<package id>` in the tenant's namespace for each
  package to build. The Job runs `cloacina-compiler --build-id <id>`, builds
  the package and ends. The tenant compiler Deployment `cloacina-compiler`
  goes: the first tick of the fleet loop of a server of this release deletes
  it in each tenant namespace. A build that ran in it goes back to `pending`
  and builds again as a Job. With the Docker actuator, each build is one
  container that ends; the long-running compiler container goes the same way.
  - At most 4 builds of one tenant run at a time, and
    `CLOACINA_TENANT_COMPILER_MAX_BUILDS` (chart `fleet.compiler.maxBuilds`,
    default 16) in the cluster. Tenants take turns, the oldest package first.
  - A Job has `backoffLimit: 0`. A failed build is not tried again: its
    package ends `failed` with the reason, for example
    `the build Job failed: OOMKilled (exit 137), memory limit 6Gi`. A pod lost
    to a node drain does not count. The Job's deadline is the build timeout
    and 420 s.
  - New defaults of a build pod: request 1 CPU and 4Gi, limit 2 CPU and 6Gi,
    address space 8G (`CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM`, chart
    `fleet.compiler.buildRlimitMem`). `CARGO_BUILD_JOBS` is the CPU limit.
  - The build cache is `CLOACINA_TENANT_COMPILER_CACHE` (chart
    `fleet.compiler.cache.kind`): `volume` (default; the claim
    `cloacina-compiler-cache` of each tenant, with a target folder per
    package) or `none`. `CLOACINA_TENANT_COMPILER_CACHE_ACCESS_MODE` (chart
    `fleet.compiler.cache.accessMode`, default `ReadWriteOnce`: the build
    pods of a tenant run on one node). The chart values
    `fleet.compiler.cacheClaim.size` and `.storageClass` move to
    `fleet.compiler.cache.size` and `.storageClass`.
  - Removed: `CLOACINA_TENANT_COMPILER_COOLDOWN_S`,
    `CLOACINA_TENANT_COMPILER_POLL_INTERVAL_MS`,
    `CLOACINA_TENANT_COMPILER_CACHE_CLAIM`, and the chart values
    `fleet.compiler.cooldownSeconds`, `fleet.compiler.pollIntervalMs` and
    `fleet.compiler.cacheClaim.enabled`. The metrics
    `cloacina_tenant_compiler_starts_total` and
    `cloacina_tenant_compiler_tenants_pending` are replaced by
    `cloacina_builds_running`, `cloacina_builds_waiting`,
    `cloacina_build_jobs_started_total` and
    `cloacina_build_jobs_failed_total{reason}`.
  - RBAC: the server's ClusterRole gets `batch/jobs` `create`, `delete`,
    `get` and `list`. It needs Kubernetes 1.26 or later (`podFailurePolicy`).
  - The chart's own compiler (`compiler.enabled`) and the claim loop of
    `cloacina-compiler` stay, for an install with no actuator.
  - Upgrade: with the Helm chart, you do not delete or create anything. The
    chart gives the RBAC, the server deletes the old Deployments, and the
    builds start as Jobs. The chart ignores the removed values and does not
    stop on them, so change your values file: `cacheClaim.enabled: false`
    becomes `cache.kind: none`, and `cacheClaim.size` and
    `cacheClaim.storageClass` become `cache.size` and `cache.storageClass`.
    With a ClusterRole of your own, add `create`, `delete`, `get` and `list`
    on `batch/jobs` before the upgrade.

- **Server: a reactor runs on an agent of its tenant** (COLLIERY-I-0689,
  CLOACINA-A-0024). On a server without `--single-trust`, each reactor of a
  tenant, its accumulators and the graphs bound to it run in one long-lived
  worker process on an agent of the tenant. Before, they ran in the server
  process, and the server sent each firing of a graph to an agent as a job of
  its own. With `--single-trust` and in embedded use the reactors stay in
  process; only their size limits are new (see below).
  - The server gives each reactor to one agent, with an epoch (the new
    global table `reactor_assignments`, migration 111). The checkpoint of a
    reactor is tenant data: the server stores it in the new table
    `reactor_checkpoints` of the tenant's schema, through the tenant's pool
    and Postgres role (CLOACINA-T-1379). A delete of the tenant removes it
    with the schema. The agent must register the
    capability `job:reactor`; an agent of this release does, on Unix. An
    agent of an earlier release gets no reactor.
  - The worker holds one slot of its agent for as long as the reactor runs.
    It has no time limit, and the memory limit of a task with no request.
  - A tenant with a reactor needs a live agent. With none, the reactor is
    `unassigned` in `GET /v1/health/reactors`, and injected events and manual
    fires wait in the outbox and run when an agent takes the reactor. The
    fleet loop keeps one agent for a tenant with a reactor, as for a poll
    trigger.
  - The worker hands all the state of the reactor to its agent as one
    checkpoint, and the agent sends it on its delivery WebSocket. The server
    stores a checkpoint only from the owner at the current epoch and refuses
    one of an older epoch. An injected event is acked only after a stored
    checkpoint covers it. When the worker stops, its agent starts it again;
    when the agent is dead, the server gives the reactor to another agent
    with a new epoch. In both cases the reactor starts from the last stored
    checkpoint, and an event that no stored checkpoint covers runs again: a
    firing can run twice. A `latest` reactor fires once with the values it
    restored; a `sequential` reactor keeps its queue in the checkpoint.
  - The reactor API (`/v1/health/reactors`, `/graphs`, `/accumulators`, the
    fires, the manual fire, the inject, and the reactor and accumulator
    WebSockets) answers from what the owner agent reports, on any replica.
    The answer to a manual fire, a pause or a resume says that the command
    is sent. A reactor health has the new states `unassigned`, `starting`
    and `stale`. A row of `GET /v1/health/reactors` names the owner agent,
    the epoch and the time of the last report (`owner_agent_id`, `epoch`,
    `reported_at`; `null` for a reactor in the server process). A report
    older than 90 seconds shows as `stale`, with the health of that report
    in `last` (CLOACINA-T-1321).
    An inject answers `delivered: 0` for a reactor with no owner. There is no
    `307` redirect to an owner replica.
  - The server refuses no package for its reactive code. A stream
    accumulator on a native provider, a native reactor member, a Python
    stream accumulator and a polling accumulator of a Rust package load:
    nothing of a reactor loads in the server. A Python polling accumulator
    polls in the worker of its reactor.
  - A `{{ VAR }}` in the config of an accumulator is read from
    `CLOACINA_VAR_<NAME>` in the environment of the agent, not of the server.
  - The reactor and accumulator metrics of a reactor on an agent have the
    new label `tenant` (CLOACINA-T-1367).
  - Rust API: `cloacina::computation_graph::graph_executor` (`GraphExecutor`,
    `InProcessGraphExecutor`), `Reactor::with_graph_executor`,
    `Reactor::with_batch_flush_senders` and `FleetExecutor::with_name` are
    removed (CLOACINA-T-1325). No reactor sent a flush signal: a batch
    accumulator flushes on its timer and its size limit.
  - Not in any release, and gone: the setting `--fleet-graph-firings` /
    `CLOACINA_FLEET_GRAPH_FIRINGS` / chart value `fleet.graphFirings`, the
    agent capability `job:accumulator_poll`, and the metrics
    `cloacina_accumulator_polls_total` and
    `cloacina_fleet_graph_late_report_waits_total`.

- **Stream accumulator interface version 2; the Kafka provider commits what
  is stored** (CLOACINA-T-1323).
  `STREAM_ACCUMULATOR_CONSTRUCTOR_INTERFACE_VERSION` goes from 1 to 2. The
  host does not load a stream provider built for version 1.
  `StreamAccumulatorObject` has the new method `source_acked`, with a default.
  `cloacina-provider-kafka` no longer commits offsets by itself
  (`enable.auto.commit=false`): it commits, for each partition, the offset
  after the last message that the host stored. A message that was read and
  not stored is read again after a restart: at least once.

- **`TaskError` has a new variant, `ExecutionFailedWithHint`**
  (CLOACINA-T-1354). It carries the retry hint of a provider member. A `match`
  on `cloacina_workflow::TaskError` with no wildcard arm needs the arm. Its
  message is the same as `ExecutionFailed`.

- **fidius 0.6.0 and Rust 1.100** (CLOACINA-T-1303). Every crate has
  `rust-version = "1.100"`. A crate that depends on Cloacina needs Rust
  1.100 or later. The fidius crates move from 0.5.10 to `=0.6.0`, and the
  fidius ABI version goes from 500 to 600. The host refuses a native library
  that fidius 0.5 built: `incompatible ABI version: got 500, expected 600:
  ... build the package again with this Cloacina release`. This applies to
  each packaged Rust workflow and each native provider.

- **`TaskExecutionDAL::release_runner_claim` takes the runner id**
  (CLOACINA-T-1349): `release_runner_claim(task_id, runner_id)` releases the
  claim only while `runner_id` holds it, and returns `Result<bool, _>`:
  `true` when it released the claim.

- **The workflow plugin interface goes from version 8 to 9**
  (CLOACINA-T-1310, CLOACINA-T-1306, CLOACINA-T-1308). Version 8 was not
  released: 0.12 has version 7. `execute_task` of `CloacinaPlugin` is an
  `async fn`.
  New last fields: `TaskExecutionRequest.log_context`,
  `TriggerPackageMetadata.poll_timeout`, and `cursor_json` on
  `TriggerInvokeRequest` and `TriggerInvokeResult`. The host refuses a Rust
  package built for version 8 and marks it as needing a new build.

- **`CloacinaLog` host interface version 2** (CLOACINA-T-1310). `write_line`
  takes a log context id as its first argument, and the new `context_ended`
  tells the host that a call stopped. The host does not bind a library built
  for version 1, and the log lines of that library are lost. The log line of
  a native provider member and of a packaged task again carries the span of
  the caller (the task attempt ids), also when the member runs on its own
  async runtime.

- **Provider contract: task and trigger members are async**
  (CLOACINA-T-1304). `TaskObject::execute` and `TriggerObject::poll` return
  a `MemberFuture`. The task and trigger interface versions go from 1 to 2
  (`TASK_CONSTRUCTOR_INTERFACE_VERSION`, `TRIGGER_CONSTRUCTOR_INTERFACE_VERSION`).
  The host still loads a provider of version 1. `#[constructor]` accepts a
  body written as `fn` or as `async fn`. In a native provider:
  - the member future must be `Send`, so a body that holds an `Rc` across an
    `.await` does not build;
  - a provider with a task or trigger member needs
    `fidius-core = { version = "0.6", features = ["async"] }`.

- **`cloacina::trigger::TriggerError` has a new variant `CursorTooLarge
  { size, limit }`** (CLOACINA-T-1307). A `match` on it with no wildcard arm
  needs the arm.

- **A context error keeps its kind and its task ID** (CLOACINA-T-1241).
  - `cloacina_workflow::ContextError` has a new variant `InvalidScope(String)`.
    A `match` on it with no wildcard arm needs the arm.
  - `From<cloacina::ContextError> for TaskError` is removed. Use
    `ContextError::into_task_error(task_id)`. Before, the conversion set the
    task ID to `"unknown"` and made a scope error a database error.
  - A `Database` error of `cloacina_workflow::ContextError` now becomes
    `cloacina::ContextError::Database`. Before, it became `ConnectionPool`.
  - New: `From<cloacina::ContextError> for cloacina_workflow::ContextError`,
    each variant to the variant of the same name.

- **A database URL of no known backend is an error, not a panic**
  (CLOACINA-T-1206). `BackendType::from_url` returns
  `Result<BackendType, DatabaseError>`; the new variant
  `DatabaseError::UnknownBackend` names the scheme of the URL, not the URL.
  `DefaultRunner::with_config`, the runner builder, the server start, the
  compiler start and the Python `DatabaseAdmin` give the error. Before, the
  process panicked and the message held the whole URL.

- **Unused items and a wrong metric label are gone** (CLOACINA-T-1242).
  The `reason` label `invalid_signature` of
  `cloacina_ws_auth_failures_total` is now `invalid_key`: it counts an
  invalid bearer API key, not a signature. The counter
  `cloacina_reactor_deduped_events_total` is removed: no code recorded it.
  `cloacina::packaging::types::MANIFEST_FILENAME` and
  `RegistryError::MissingManifest` are removed: no code used them. Change
  dashboards and alerts that use the old label.

- **`#[task]` refuses an unknown `retry_backoff` or `retry_condition`; error
  patterns move to `retry_patterns`** (CLOACINA-T-1221).
  - `retry_backoff` takes `"fixed"`, `"linear"` or `"exponential"`. Any other
    string is a compile error. Before, the macro used `"exponential"`.
  - `retry_condition` takes `"never"`, `"all"` or `"transient"`. Any other
    string is a compile error. Before, the macro read it as a comma list of
    error patterns, so a typo matched nothing.
  - To keep a pattern list, change `retry_condition = "rate limit,5xx"` to
    `retry_patterns = ["rate limit", "5xx"]`. A pattern can now contain a
    comma. `retry_condition` and `retry_patterns` on one task are a compile
    error.

- **An unknown `accumulator_type` refuses the package** (CLOACINA-T-1235).
  Before, a type such as `"steam"` loaded a passthrough accumulator in its
  place, with a warning. Now the load fails, the version is refused, and the
  error lists the types: `passthrough`, `stream`, `state`, `batch`,
  `polling`.

- **Every computation graph load error fails the package load**
  (CLOACINA-T-1153). Before, only a graph whose shared reactor ran with
  another input strategy did; any other graph error was a warning, and the
  package loaded without its graph. Now the version is refused: its build
  status becomes `failed` with the reason in `build_error`, and it stays out
  of service. `cloacinactl package versions` shows the reason under the row.
  The errors: a reactor that does not start, a graph or trigger-less graph
  library that cannot be read or opened, a library that declares more than
  one reactor-bound graph (it was read as no graph), a graph the graph
  scheduler does not take, a trigger-less graph that cannot be registered,
  and a Python graph that its import does not register or whose
  `entry_module` is not set. The reactors the refused load started are
  stopped.

- **A `config.toml` that does not parse stops the command** (CLOACINA-T-1205).
  Before, `cloacinactl` used the defaults for the whole file when one key was
  unknown, a value had the wrong type, or the TOML was bad, with only a log
  warning that most commands did not show. Now each command that reads the
  file stops with exit code 1, and the error names the file, the key and the
  line. `config set` and `config profile set|use|delete` no longer write the
  defaults over a file that they could not read. A file that loaded with a
  warning before now fails: fix the key that the error names. The daemon on
  `SIGHUP` logs the error and keeps its settings.

- **`GraphResult::Completed` has a third field, `terminal_names`**
  (CLOACINA-T-1263): the name of the terminal node of each output, in the
  order of `outputs`. A match on `Completed { outputs, outputs_json }`
  without `..` no longer compiles; add the field or `..`. A team that read
  an invoked graph's outputs from the context by another terminal's name
  (the old match by position) now finds them under their own names.

- **Workflow versions use SHA-256** (CLOACINA-T-1260). Each workflow
  version, and each `#[workflow]` fingerprint, changes one time with this
  release. See the upgrade note of CLOACINA-T-1211.

- **Reactor subscription fields on the package metadata types**
  (CLOACINA-T-1224). `PackageTasksMetadata` has a new last field
  `reactor_subscriptions`, `WorkflowDescriptorEntry` a field
  `reactor_subscriptions`, and the host `PackageMetadata` a field
  `workflow_reactor_subscriptions`; code that builds them with a struct
  literal adds the field. `ReactorSubscription` (the row of
  `list_reactor_subscriptions`) has a new field `source`. The new field of
  `PackageTasksMetadata` rides plugin interface version 8: a Rust package built
  from an earlier commit of version 8 must be built again.

- **Python `context[key]` returns `None` for a key whose value is `None`**
  (CLOACINA-T-1216). Before, it raised `KeyError`, as for a missing key. A
  missing key still raises `KeyError`. Code that caught `KeyError` to detect
  a `None` value must now check the value.
- **Python `list_trigger_schedules(enabled_only=True)` applies `limit` and
  `offset`** (CLOACINA-T-1214). Before, it gave every enabled trigger and
  ignored both. Now it gives at most `limit` (default 100), newest first, as
  the call without `enabled_only` does. It now also lists an enabled trigger
  that is paused. To read more than 100, page with `offset`.

- **Python `WorkflowBuilder` `with` block: an exception registers nothing,
  and `add_task` sets the tasks** (CLOACINA-T-1215). Before, the block
  registered a workflow also when its body raised, and it took every task of
  its namespace, whatever `add_task` was given. Now a block that raises
  registers no workflow. A block that calls `add_task` registers a workflow
  with those tasks only; a block that does not call it takes every task of
  its namespace, as before.
- **Python: a `WorkflowBuilder` block in a registered constructor registers
  once** (CLOACINA-T-1267). Before, a `with WorkflowBuilder(...)` block in the
  constructor that `register_workflow_constructor(name, ...)` calls also
  registered the workflow under the builder's ID, so it was registered under
  two names. Now a block that ends while the constructor runs registers
  nothing, and the workflow is registered under `name` only. Code that looked
  the workflow up by the builder's ID after it registered it under another
  name no longer finds it: look it up by `name`, or end the block outside the
  constructor.
- **An embedded Python `@cloaca.trigger` with `on=` is polled**
  (CLOACINA-T-1236). Before, only the package loader read the triggers the
  decorator recorded, so in an embedded application the trigger never
  polled. Now `cloaca.DefaultRunner(...)`, `with_config` and `with_schema`
  put each recorded trigger into the runner's runtime and write a trigger
  schedule for each one with `on=` and no `cron=`; a schedule that exists
  keeps its enabled state. A trigger declared after the runner is created is
  not polled by that runner. An application that declared such a trigger
  now sees it poll and fire.

- **A subscriber whose accumulator is outside its upstream reactor's contract
  is refused** (CLOACINA-T-1262). Before, the load failed and was tried again
  on each reconciler pass. Now the version is refused, with a reason that
  names the accumulator and the reactor. A publisher whose new version drops
  an accumulator makes its subscribers' next load refused. A subscriber whose
  publisher is not loaded yet still fails and is tried again.

- **A Python graph node with more than one upstream node gets their outputs
  in the declared order** (CLOACINA-T-1217). Before, the order came from a
  `HashMap` and could change between builds. Now the arguments are the
  node's `inputs` in their order, then the outputs of the upstream nodes in
  the order those nodes are declared in the `graph` dict (for one routing
  node, the order of its `routes`). A node whose parameters were written for
  another order must follow the declared one.
- **`ComputationGraphBuilder` refuses an unknown `next` or `routes` target**
  (CLOACINA-T-1213). It raises `ValueError` that names the target when it
  parses the `graph` dict. Before, the typo failed at run time, or the route
  went nowhere.
- **A packaged Python graph takes the accumulator kinds of its decorators**
  (CLOACINA-T-1218). `@cloaca.stream_accumulator` takes `provider=` and
  `constructor=`. With no `[[metadata.accumulators]]` entry for an
  accumulator, the graph now uses the kind and the configuration its
  decorator gave, where before it made a passthrough. A
  `@cloaca.state_accumulator` of such a graph is now a state accumulator. A
  manifest entry still wins.

- **An embedded Python `@cloaca.trigger(cron=..., on=...)` makes its cron
  schedule** (CLOACINA-T-1268). Before, the Python `DefaultRunner` made no
  schedule for a cron trigger, so it never fired. Now the runner registers
  one cron schedule for the `on` workflow, with the trigger's `timezone`,
  `catchup` and `max_active_runs`, as the package loader does. A runner
  started again on the same database keeps that schedule and makes no second
  one. A cron trigger declared after the runner is created makes no schedule
  for that runner. A cron trigger the runner cannot register (cron
  scheduling off, a wrong expression) is logged and the runner starts.
- **`ReconcilerConfig` has new public fields `no_computation_graphs`,
  `no_rust_packages` and `no_python_packages`** (CLOACINA-T-1229,
  CLOACINA-T-1230). Code that builds the struct with every field named
  needs them; `..ReconcilerConfig::default()` covers them.
- **The runner and `RetryPolicy` have one rule for retry conditions and one
  list of transient words** (CLOACINA-T-1220).
  - Under `retry_condition = "transient"`, the runner now also retries a
    task error whose message contains `busy`, `overloaded` or `rate limit`.
    Before, only `RetryPolicy::should_retry` did. The list is
    `cloacina_workflow::retry::TRANSIENT_ERROR_PATTERNS`.
  - A `RetryPolicy` with more than one condition now retries when any
    condition allows it, in the runner too (`RetryPolicy::conditions_allow`).
    Before, the runner retried only when all of them did. The `#[task]`
    macro and `@cloaca.task` make one condition, so only a policy built in
    Rust with two or more conditions changes.
- **The `#[task]` macro's default maximum retry delay is 60 s, not 30 s**
  (CLOACINA-T-1234). A task with no `retry_max_delay_ms` now waits at most
  60 s between attempts, the value of `RetryPolicy::default()` and of
  `@cloaca.task`. The macro now starts from `RetryPolicy::default()` for each
  retry attribute a task does not set. Set `retry_max_delay_ms = 30000` to
  keep the old cap.
- **`#[stream_accumulator(state = T)]` saves its state** (CLOACINA-T-1228).
  The state is saved to the accumulator's checkpoint after each event and
  loaded when the accumulator starts, so `T` must implement `Serialize` and
  `Deserialize`. The `Accumulator` trait has a new method `save_state`, with a
  default that does nothing; the runtime calls it after each event. The
  macro's `type = "..."` argument also parses now (a keyword key was refused).
- **The agent refuses `--api-key`** (CLOACINA-T-1256, security). A key on the
  command line is in `/proc/<agent pid>/cmdline`, which every process of the
  host can read, a task on the agent too. The agent now stops at start when
  it gets `--api-key`, with a message that names `CLOACINA_API_KEY` and
  `--api-key-file`. It reads `CLOACINA_API_KEY` once and removes it from its
  environment, as before. Agents that the Kubernetes or Docker actuator or the
  `cloacina-agent` chart starts already get the key in `CLOACINA_API_KEY` and
  do not change.
- **A task in a worker cannot gain privileges** (CLOACINA-T-1255, security).
  On Linux each agent worker sets `no_new_privs` before its first job, so a
  program the task starts gets no privilege from a setuid or setgid bit or
  from file capabilities. Agent pods on Kubernetes already ran with
  `allowPrivilegeEscalation: false` and do not change. On Docker and for
  agents started by hand, a task that relies on a setuid helper (`sudo`,
  `ping` on some images) now stops working.
- **The agent process cannot gain privileges** (CLOACINA-T-1265, security).
  On Linux the agent sets `no_new_privs` on itself first at start, as its
  workers do, so an inline task and any program the agent starts get no
  privilege from a setuid or setgid bit or from file capabilities. A
  deployment where the agent or an inline task runs a setuid helper now
  stops working. On other systems the agent logs at start that the setting
  is not available.
- **`TaskState` has a new variant `Cancelled`** (CLOACINA-T-1166).
  `TaskState::Cancelled { cancel_time }` is a terminal state, like `Completed`
  and `Failed`, with `is_cancelled()`. The embedded `WorkflowExecutionResult`
  reports a task of a cancelled run with it. Code that matches on
  `TaskState` exhaustively needs an arm for it.
- **Server: the global tables move to the schema `cloacina_global`, and each
  tenant's pool takes the tenant's server role** (CLOACINA-T-1080).
  - A connection of a tenant's pool, `public`'s included, is still the admin
    user, and at each checkout runs `SET ROLE "<tenant>$server"`
    (`public$server` for `public`). The role is `NOLOGIN`, with no password,
    and reaches only the tenant tables of its own schema, so Postgres refuses
    a query that leaves them. The global runner runs on `public`'s pool; the
    admin pool reads the global tables, with the search path
    `cloacina_global, public`.
  - Each tenant's reactors and accumulators keep their state, firings and
    recovery events in the tenant's own schema. Before, every tenant's were
    in `public`, keyed by graph name only, so two tenants with a graph of the
    same name shared one state row, and a named tenant's runner never saw its
    reactors' firings.
  - The schema name `cloacina_global` is reserved: tenant create refuses it.
  - Embedded use and `cloacinactl daemon` are unchanged: nothing moves.
- Upgrade notes for the above:
  - 0.13.0 is a full stop: stop every server, then start 0.13.0. A 0.12
    server does not work once the global tables have moved. The first start
    moves them, once, under the migration lock. Rollback is the restore of
    the pre-upgrade backup.
  - Work packets and other global rows of `public.delivery_outbox` move with
    their delivery state to `cloacina_global.delivery_outbox`; `public`'s
    pending run-finished notices stay in `public.delivery_outbox` and are
    sent after the start.
  - Named tenants' reactors and accumulators start once with no saved state.
    `public`'s keep theirs.
  - A tenant named `cloacina_global` stops the start.
  - The server makes each tenant's role, its grants and the admin user's
    membership at start; no manual step. The admin user needs the `ADMIN`
    option on each server role: on Postgres 16 and later the user that makes
    a role with `CREATEROLE` has it. A role `<tenant>$server` made by another
    user stops the start with `permission denied to grant role`; grant the
    server's user that role `WITH ADMIN OPTION`, or drop the role. Tenant
    delete drops the role. Connections: 2 per named tenant per replica, as
    before; `public`'s pool has the global runner's pool size, in addition to
    the admin pool.

- **A package's priority is held to its publisher's limit, not to 5**
  (CLOACINA-T-1123). The server keeps who uploaded a package and, at each run
  start, holds the priority its code declares to that principal's limit as
  it is then: the key's own `max_priority`, else its role's default; a
  person's OIDC mapping rule; a local account's role. A package an admin
  publishes now runs at the priority it declares. A package uploaded before
  this change has no record of its publisher and stays held to 5 until it is
  uploaded again. Migration 076 adds `api_keys.max_priority` and the tenant
  table `priority_grants`.
  - Keys take `max_priority` (0 to 10) on create, and
    `PATCH /v1/tenants/{tenant_id}/keys/{key_id}` changes it
    (`cloacinactl key create --max-priority`, `key set-priority`).
  - An OIDC mapping rule takes a third field, the limit of the logins it
    matches: `group:ops=acme:write:2`. A third field that is not 0 to 10
    stops the server at start.
  - Named instances and backfills take `priority`; each run is held to the
    creator's limit at the time of the run.
  - The upload answer has `priority_limit` and `priority_notice`;
    `cloacinactl package upload` and `package publish` print the notice as a
    warning. The workflow, instance and backfill views show `priority`
    (asked and given now).
  - A held package or schedule run writes the audit event `priority.held`
    once for each change of its given priority.
- **The end of each task attempt's output is kept with its result**
  (CLOACINA-T-1091). An agent reads the stdout and stderr of a task's worker
  process as one stream. It writes each line to its own log at info, target
  `task_output`, with the task's ids, in place of the raw line it passed on
  before: a log rule that read a task's raw lines from the pod log reads them
  from the message of these lines now. The agent keeps the last 256 KiB of
  each attempt, success or failure, and sends it with the result; the server
  stores one row per attempt in the tenant's schema (migration 078).
  - Read it in the UI (**Output** on the task table), with `cloacinactl
    execution output`, `GET .../executions/{exec_id}/tasks/{task_id}/output`,
    and `get_task_output` / `getTaskOutput` in the Rust, Python and
    TypeScript clients. The role that reads the run reads it.
  - `--task-output-max-bytes` (default 256 KiB, `0` keeps none) and
    `--task-output-retention-days` (default 30, `0` keeps it for ever) on the
    server, `cloacinactl server start` and the chart
    (`taskOutput.maxBytes`, `retention.taskOutputDays`). The retention job
    now runs by default, for task output only, even with run-history
    retention off.
  - The agent replaces the exact values of the task's own secrets by `***`
    (`--task-output-masking`, on by default). Exact values only.
  - An `inline` task, the server's in-process executor, the embedded runner
    and `cloacinactl daemon` keep no output.

- **Agent keys of the Kubernetes actuator expire and are rotated**
  (CLOACINA-T-1083). A key the actuator mints for a tenant's agents expires
  after 30 days (`--agent-key-lifetime-days`). When 10 days are left
  (`--agent-key-rotate-days`) the actuator mints a new key and every pool's
  pods roll onto it. The old key is revoked only when every pool's rollout is
  complete; before, it was revoked as soon as the Deployments were applied,
  while old pods still used it. On the first reconcile after the upgrade each
  tenant's agents move to an expiring key and roll once. Docker actuator keys
  do not expire.
  - A key a person creates takes an optional `expires_at` (`cloacinactl key
    create --expires-at`); no default.
  - An expired key is answered `401` with the code `key_expired`, also a
    login key past its TTL, where the code was `unauthorized`.
  - An agent logs its key's expiry when it registers, and a warning when less
    than 10 days are left.

- **Server: a run or an instance that binds an undeclared secret is refused**
  (CLOACINA-T-1134). `POST .../workflows/{name}/execute` and
  `POST .../workflows/{name}/instances` answer `400 secret_not_declared` when
  the context or params bind a secret (`{"$secret": "<stored>"}`) under a name
  the workflow's package does not declare. Before, the route accepted it and
  each task of the run was refused the secret. A client that sends bindings
  its package does not declare must drop them, or the package must declare
  them (`secrets(...)`, `@cloaca.workflow_secrets(...)`).
- **Execute answers 404 for a workflow the server cannot load**
  (CLOACINA-T-1312). When a version of the workflow is in service and the
  replica still cannot load it after the pass it runs at the request (the
  package was refused at load, or the load did not end in 10 seconds), the
  answer is `404 workflow_not_loaded`, not `400 execution_failed`. An execute
  in `public` of a name that is neither loaded nor registered answers
  `404 workflow_not_found`, as the other tenants do. A client that handled
  `400 execution_failed` for this case must handle the 404.
- **`cloacina-api-types`: the pool answers carry open settings types**
  (CLOACINA-T-1149). `AgentPoolInfo.settings` is now `AgentPoolSettingsInfo`
  (with `AgentEgressRuleInfo` and `AgentEgressPortInfo`), which ignores a
  field it does not know, so a client reads the answer of a newer server.
  `AgentPoolSettings`, `AgentEgressRule` and `AgentEgressPort` stay the
  request types and still refuse an unknown field. The JSON is the same. A
  Rust caller that read `info.settings` as `AgentPoolSettings` converts it
  with `AgentPoolSettings::from(info.settings)`. `PUT
  /v1/tenants/{tenant_id}/pools/{pool}` answers a body it cannot read
  (an unknown field, a wrong type) with `400 invalid_pool_settings`, as the
  spec documents; it was `422`.
- **`cloacina-api-types`: the fire answer carries an open mode**
  (CLOACINA-T-1162). `FireReactorResponse.mode` is now `FireModeInfo`
  (`ForceFire`, `FireWith`, or `Unknown` for a value the client does not
  know), so a client reads the answer of a newer server. `FireMode` stays the
  request type and still refuses an unknown value. The JSON is the same. In
  the spec the answer's `mode` is a string, so the Python client's
  `FireReactorResponse.mode` is a `str` and the TypeScript type is `string`.
  A Rust caller that matched on `FireMode` matches on `FireModeInfo`.
- **`cloacina-client`: `ClientError::Auth` and `ClientError::InvalidRequest`
  keep the error code** (CLOACINA-T-1141). Each holds an `ApiErrorDetail`
  with the server's `message` and its `code`, in place of a `String`.
  `ClientError::code()` now gives the code of a 400, 401, 403 or 422 too.
  The error text is unchanged. A caller that read the `String` reads
  `detail.message` (or `detail.to_string()`); read the code to tell
  refusals apart.
- **Signing: a revoke unloads the packages it signed, with no restart**
  (CLOACINA-T-1119). With `--require-signatures`, each replica checks its
  loaded packages again within one reconciler pass of a trusted key revoke of
  the tenant's org or the server-wide org. A package with no valid signature
  left starts no new run on any replica (about 10 seconds with the default
  interval), its runs that had not ended are cancelled, its schedules go, and
  that version's build status becomes `failed` with the key's fingerprint; one
  `package.signer_revoked` audit row records it. Before, the package ran until
  the next start of the server. Before you revoke a key, upload each package
  it signed again signed by a live trusted key, or plan the outage. At the
  first start after the upgrade, a loaded package whose signer was revoked
  before is refused at load, as before.
- **Signing: a revoke of a key trusted through a trust ACL, or of the ACL,
  unloads the package** (CLOACINA-T-1151). The revoke check of each replica
  also counts the keys of a child org that the tenant's org or the
  server-wide org trusts through a trust ACL, and the revoked ACLs of those
  two orgs. A package left with no valid signature is refused, its runs
  cancelled and its schedules removed, as for a revoke of the tenant's own
  key. Before, it was refused at its next load only.
- **In-process executions are pinned to their package version**
  (CLOACINA-T-1137). An execution run by the in-process executor runs all its
  tasks on the version of the package its first task ran on, as on the agent
  fleet. After a new version is loaded, a later task of an execution that
  started on the old version fails, with an error that names both versions;
  it no longer runs the code of the new version. Executions that start after
  the swap run on the new version. Tasks not loaded from a package (macros,
  embedded use) are not pinned.
- **A graph's input strategy applies to its reactor, and a Python graph in
  process applies it** (CLOACINA-T-1135). The `input_strategy` of a
  package's `[metadata]` is now the strategy of its graph and of the reactor
  of the same package that the graph binds to, on the in-process load and on
  the load from the stored document, for Rust and Python packages. Before, a
  Python graph loaded in process always ran `latest`, and a graph with a
  `sequential` manifest bound to its own reactor was left unloaded with a
  warning. A graph that binds to a reactor of another package with another
  strategy now fails the package load, with an error that names the graph and
  the reactor; before, it was a warning and the graph did not run.
- **Fleet: tasks run in a worker process by default, with a memory limit**
  (CLOACINA-T-1028). An execution agent starts a child process for each task
  and no longer runs tasks inside its own process. This applies to every task
  of every package that is already published; no new publish is needed.
  - A task's memory request (`memory = "2Gi"`) is now also its limit. The
    agent stops a task that uses more: the attempt fails with
    `task exceeded its memory limit of 2Gi`, and the other tasks on the agent
    go on. A task with no request gets a share of its agent as its limit:
    the agent's memory less 128Mi, divided by its slots (224Mi on the default
    1Gi agent with 4 slots). Raise a task's `memory` request if it needs more.
  - A task past its time limit is killed, with the processes it started. Its
    slot is free when its worker has exited.
  - The server sends the agent a cancel when it gives up waiting for a
    result, and the agent kills that attempt.
  - The first run of a package version on an agent pays for the start of a
    process and the load of the package (for a Python task, a new interpreter
    and the import); later runs reuse a warm worker (below). To keep a short, small
    task inside the agent process, mark it inline: `#[task(inline = true)]`
    in Rust, `@cloaca.task(inline=True)` in Python. An inline task has no
    memory limit and is not killed.
  - An agent reports its memory less its own share (`--reserved-memory`,
    default 128Mi). A task that requests the whole memory of a pool's agent
    is refused at publish: request 128Mi less.
  - Python packages that vendor different versions of one library can now run
    on one agent, each in its worker.
  - CPU is not capped. What is enforced and what is not is in the fleet docs,
    "Worker processes and limits".
  - A server and an agent of different versions work together. An agent from
    before this change ignores `inline` and the cancel, and runs tasks inside
    its own process as before. A server from before it sends no `inline` and
    no cancel.
- **Fleet: warm workers** (CLOACINA-T-1126). After a task
  the worker process stays, with the package loaded, and runs the next job
  of the same package version, tenant and memory limit; never one of another
  tenant, package or version. Measured on a debug build, the median job in a
  warm worker against a new worker: a Rust task 8.7 ms against 792 ms, a
  Python task 1.7 ms against 95 ms.
  - The memory limit, the time limit and the cancel hold for each job; a kill
    ends the warm worker. The agent empties the worker's `TMPDIR` after each
    job. A job that changes the environment or leaves a process running ends
    its worker after it.
  - Jobs of one warm worker share the package's process state, as tasks did
    in the agent process before worker processes: module-level state of a
    Python package, statics of a Rust package, and the memory the worker
    holds, which counts for the next job's memory limit.
  - New agent flags: `--warm-workers` (default: the value of
    `--max-concurrency`; `0` turns warm workers off),
    `--warm-worker-idle-seconds` (60), `--warm-worker-max-jobs` (100),
    `--warm-worker-max-memory-percent` (50). Idle warm workers hold memory
    and no slot; above 80% of its memory the agent ends the largest one.
  - New metrics on the server, from the agents' heartbeats:
    `cloacina_fleet_worker_starts_total{start}` and
    `cloacina_fleet_warm_workers_retired_total{reason}`. An older server
    ignores the counts; an older agent sends none.
- **Packages: the workflow plugin interface goes from version 7 to 8**
  (`plugin_interface`). A Rust package built against the 0.12 crates does
  not load on this server. Change the package's `cloacina` crate pins to the
  new minor and publish it again. Python packages are not affected.
- **API keys: a key request must name its role** (CLOACINA-T-1055).
  `POST /v1/auth/keys` and `POST /v1/tenants/{tenant_id}/keys` answer 400 to
  a request with no `role`; the server does not choose one
  (`CreateKeyRequest.role`). Name the role in each key request.
- **Package delete answers 404 for a missing version, and 409 while it
  builds** (CLOACINA-T-1122).
  `DELETE /v1/tenants/{tenant_id}/workflows/{name}/{version}` answered 200
  when no package matched; it now answers `404 workflow_not_found`. A version
  the compiler is building is refused with `409 package_building`, and
  nothing is removed. A version in any other build state is removed with its
  stored archives. A 0.12 client (Rust, Python or TypeScript) that deletes a
  package or version that does not exist now gets an error (`NotFound` in
  Rust, `CloacinaApiError` with status 404 in Python and TypeScript) where it
  got the deleted envelope (CLOACINA-T-1296).
- **Fleet: poll triggers run in worker processes** (CLOACINA-T-1143). An
  agent runs each poll of a poll trigger in a worker process, as a task: with
  the agent's memory share for a task with no request, and a kill of its
  process group at `--fleet-poll-timeout-s`. Errors: `poll exceeded its memory
  limit of <limit>`, `poll exceeded timeout of <n>s`. Warm workers keep a
  poll's package loaded under a key of their own (kind `poll`): a task never
  takes a poll's warm worker. A trigger's state in memory lasts as long as
  its warm worker, so a trigger whose interval is longer than
  `--warm-worker-idle-seconds` starts fresh at each poll. Measured on a debug
  build, median of 20: a warm poll under 1 ms, a poll in a new worker 17 ms
  (Rust) and 90 ms (Python).
- **The waiting-task gauges carry a `priority` label** (CLOACINA-T-1123).
  `cloacina_waiting_tasks` and `cloacina_oldest_waiting_task_age_seconds`
  have one series per tenant, pool and workflow priority (`0` to `10`). A
  query or alert that reads one series per pool now gets one per priority:
  sum over `priority` for the figure of the pool, for example
  `sum by (tenant, pool) (cloacina_waiting_tasks)`. For the oldest age, take
  `max by (tenant, pool)`.
- **The ageing interval of waiting work is a server flag** (CLOACINA-T-1123):
  `--priority-aging-interval-s`, the `[server]` key `priority_aging_interval_s`
  of `cloacinactl server start`, and still
  `CLOACINA_PRIORITY_AGING_INTERVAL_SECONDS`. A value of that variable that is
  not a whole number of seconds now stops the server at start; before, it was
  ignored with a warning.
- **Fleet: each agent pool scales on the waiting work that does not fit**
  (CLOACINA-T-1029). The autoscaler no longer scales on utilization:
  `CLOACINA_AUTOSCALE_UP_THRESHOLD` and `CLOACINA_AUTOSCALE_DOWN_THRESHOLD`
  no longer apply.
  - Each tick, for each pool of each tenant, the waiting tasks are packed by
    their CPU and memory requests onto the free room of the pool's agents,
    then into new agents of the pool's size; the pool grows to hold them in
    one step, up to its max.
  - A pool goes back to its min when it has been idle (no task in flight,
    none waiting) for `CLOACINA_AUTOSCALE_IDLE_S` (default 300 s).
    `CLOACINA_AUTOSCALE_COOLDOWN_S` (60 s) is now the gap between two
    scale-downs; a scale-up does not wait.
  - A pool other than `default` may set `min_agents` below `max_agents`
    (`cloacinactl tenant pool set ... --min-agents`); `0` lets it scale to
    zero. A pool with no `min_agents` keeps `max_agents` agents, as before.
  - New gauges per tenant and pool: `cloacina_fleet_pool_agents_desired`,
    `_agents_ready`, `_cpu_requested_millis`, `_cpu_offered_millis`,
    `_memory_requested_bytes`, `_memory_offered_bytes`, `_waiting_tasks`,
    `_waiting_unplaceable_tasks`, and `cloacina_fleet_pool_scaled_total`.
  - Migration 072 (Postgres) adds the table `agent_pool_scale`.
- **Fleet: an agent drains on SIGTERM** (CLOACINA-T-1029). It takes no new
  work, lets what it runs finish for `--drain-seconds` /
  `CLOACINA_AGENT_DRAIN_SECONDS` (default 25 s), then hands the rest back:
  those tasks are Ready again with the same attempt. Before, a stopped agent
  dropped its work, which ran again after the stale-claim sweep. With
  `CLOACINA_AGENT_DRAIN_SECONDS` set on the server (the agent's name too,
  CLOACINA-T-1202; a setup built from main that sets `CLOACINA_AGENT_DRAIN_S`
  on the server must change it to this name), the Kubernetes actuator gives
  its agents that drain time and sets the pods'
  `terminationGracePeriodSeconds` to it plus 15 s; setting it rolls the agent
  pods once.
- **Schema guards: each schema records the release that migrated it, and
  only the server migrates** (CLOACINA-T-1087). Migration 074 adds the table
  `cloacina_schema_release`, written in the migration transaction.
  - A server, an embedded runner or `cloacinactl daemon` on a schema more
    than one minor ahead of it refuses to start (a tenant schema: is not
    opened), and the error names both releases. On a schema exactly one
    minor ahead it starts with no migration and logs a warning.
  - `cloacina-compiler` runs no migration, with or without
    `--tenant-schema`. On a schema that lacks migrations of its binary it
    waits for the server, logging every 30 seconds, and exits after 10
    minutes; on a schema too new it exits at once. A compiler that was the
    first process on an empty database now needs a server to migrate it.
  - The build role of a tenant compiler can read `__diesel_schema_migrations`
    and `cloacina_schema_release` of its schema.
  - A new migration must leave the previous minor's server working; CI fails
    a new `up.sql` with a drop, a rename, `SET NOT NULL`, a `NOT NULL` column
    without a default, a unique index or a constraint, unless the file has a
    `-- compat:` line.
- **Version skew: agents of the server's minor and the one before, and
  dispatch by plugin interface version** (CLOACINA-T-1086). Migration 075
  adds nullable columns to `fleet_agents` and `workflow_packages`.
  - An agent sends its release and its plugin interface version at register.
    The server accepts its own minor (up to its own patch) and the minor
    before, and refuses others with `400 agent_version_unsupported` naming
    both releases. An agent that sends no release counts as 0.12, so a 0.14
    server refuses an agent from before this change. Upgrade the server
    first, then the agents.
  - A refused agent logs the server's message and registers again every 60
    seconds. Every failed register now logs the server's code and message.
  - The compiler records the plugin interface version of each Rust build; the
    server sends such a package only to an agent of the same number, and the
    task waits otherwise. Rust packages built before this change, and Python
    packages, go to any agent.
  - The protocol number is checked as a range.
  - `/health` answers `{"status": "ok", "version": "<release>"}`, and every
    answer has the header `x-cloacina-version`. `cloacinactl` warns once on
    stderr when the server is of another minor; the server refuses no client
    by version.
- **Server: tenant code runs in the server process only with single trust**
  (CLOACINA-T-1075). `--single-trust` / `CLOACINA_SINGLE_TRUST` / chart value
  `server.singleTrust` is off by default. Off: the server loads each package
  from the metadata document its compiler stored, opens no tenant library and
  imports no tenant Python module; the executor is `fleet`, and
  `--default-executor default` stops the start (the default of
  `--default-executor` is now not set, where it was `"default"`). A package
  with no metadata document does not load. On: packages load in process as
  before, and `--default-executor default` is allowed, with a warning at
  start. A server that ran tasks in its own process needs `--single-trust`,
  or agents for each tenant. The daemon and embedded use are not changed.
  - The chart fails at render unless it is told where tasks run:
    `fleet.actuator=kubernetes`, `fleet.externalAgents=true` or
    `server.singleTrust=true`. The values file of 0.12 renders only with one
    of them added.
- **Poll triggers run on the tenant's agents** (CLOACINA-T-1077). A package
  with a poll trigger loads on a server that loads from metadata; each poll
  is a work packet to an agent of the tenant, which answers fire or skip. A
  poll with no answer fires nothing; the reason is in `last_poll_error`
  (migration 068). New setting `--fleet-poll-timeout-s` (default 30). A
  tenant with an active poll trigger keeps one agent.
- **A task reads only the secrets its package declares** (CLOACINA-T-1081).
  Any other name answers `secret not granted`, on agents and in the server
  process. A package that declares no secret, or has no metadata document,
  reads none; a package built before `secrets(...)` reads none until a new
  version declares them. Each refusal by the server writes an audit row,
  action `secret.refused`.
- **Colliding tenant names are refused** (CLOACINA-T-1070). `POST
  /v1/tenants` answers `409 tenant_namespace_taken` for a name whose
  Kubernetes namespace another tenant has (`team_a`, `team__a`, `Team_A`,
  `team_a_`, or names alike in their first 47 characters). Tenants that
  exist do not move.
- **Chart: network policies close the API port and bundled Postgres by
  default; bundled Postgres gets a generated password** (CLOACINA-T-1069).
  `server.networkPolicy.enabled` and `postgresql.networkPolicy.enabled` are
  new and `true`. On a CNI that enforces NetworkPolicy, the API port admits
  only the server pods and, with `fleet.actuator=kubernetes`, the managed
  agents: list the ingress controller or gateway, agents you run yourself and
  tools in `server.networkPolicy.from`. The chart compiler's port admits
  nobody (`compiler.networkPolicy.from`); bundled Postgres admits the server
  and the compilers (`postgresql.networkPolicy.from`). The default of
  `postgresql.auth.password` is now empty: a new install gets a generated
  password kept in the Secret `<release>-postgresql`; an install that kept
  the old default keeps its password. With `fleet.networkPolicy.enabled` and
  the Kubernetes actuator, the server does not start when it cannot write the
  agent NetworkPolicy. The agent takes `--ca-file` /
  `CLOACINA_AGENT_CA_FILE`.
- **A trigger rule that names a task the workflow does not have is refused**
  (CLOACINA-T-1246). `Workflow::validate` returns
  `ValidationError::UnknownTriggerRuleTask`, so the workflow does not build and
  its package does not load. Before, the task the rule gates waited for ever.
  Code that matches on `ValidationError` exhaustively needs an arm for it.
- **`ReactorRegistration` and `ReactorPackageMetadata` have a new field
  `criteria_accumulators`** (CLOACINA-T-1189): the accumulators the reactor's
  criteria read, empty for all. Code that builds either struct needs it. The
  field rides plugin interface version 8, at the end of
  `ReactorPackageMetadata`.

- **Kafka provider: two commit modes; `auto` is refused on an agent**
  (CLOACINA-T-1381, CLOACINA-A-0025). `kafka_source` of
  `cloacina-provider-kafka` has the config field `commit`. `after_stored`,
  the default, commits an offset only after the host stored its message.
  `auto` is the auto-commit of librdkafka, as before COLLIERY-I-0689: the
  consumer commits by itself, and a message that was not stored can be lost.
  The host reads the declared `commit` of a stream accumulator. A reactor
  that runs on an agent stores its events at a checkpoint, so its worker
  refuses `commit = "auto"` when the reactor loads: the load fails, and the
  error names the accumulator and the reason (the no-loss rule of
  CLOACINA-A-0024). In embedded use and on a server with `--single-trust`
  both modes load. A stream source of another provider that can commit by
  itself uses the same field (`providers/PROVIDERS.md`).

- **Reactor size limits apply everywhere** (CLOACINA-T-1380,
  CLOACINA-A-0025). A reactor that runs in process now has the size limits of
  a reactor on an agent, with the same defaults: one value 8 KiB, a
  checkpoint warning at 64 KiB, a checkpoint maximum of 256 KiB, and 1 MiB
  for the queue of a `sequential` reactor. Before, only a reactor on an agent
  had them. This changes embedded use and a server with `--single-trust`.
  - A value over the limit into an accumulator is dropped, logged and counted
    (`cloacina_accumulator_values_over_limit_total`); a value over the limit
    that an accumulator emits is not sent to the reactor. A REST inject over
    the limit gets `413 accumulator_event_too_large` on every server.
  - A `sequential` reactor takes no new value while its queue is at the cap.
    It drops nothing.
  - With a database, the two checkpoint sizes apply to the bytes of the
    reactor's rows together. Over the maximum the state is not written, the
    error names the setting, and the reactor runs on. On a server with
    `--single-trust`, `GET /v1/health/reactors` then shows the reactor as
    `degraded` with `checkpoint_over_max` (`bytes`, `max_bytes`,
    `largest_accumulators`), as for a reactor on an agent.
  - To raise a limit in embedded use, give the scheduler its limits:
    `ComputationGraphScheduler::new(registry).with_limits(ReactorLimits {
    value_max_bytes: .., ..ReactorLimits::DEFAULT })`, or start the graph
    with `EmbeddedGraph::spawn_with_limits(decl, limits)`. A field of `0`
    turns that limit off; `ReactorLimits::OFF` turns all of them off.
  - On a server, the flags are `--reactor-value-max-bytes`,
    `--reactor-checkpoint-warn-bytes`, `--reactor-checkpoint-max-bytes` and
    `--reactor-queue-max-bytes` (`CLOACINA_REACTOR_*`). They now apply with
    `--single-trust` too.

### Added

- **Build cache `sccache`, for single trust only** (CLOACINA-T-1411,
  COLLIERY-I-0705). `CLOACINA_TENANT_COMPILER_CACHE=sccache` (chart
  `fleet.compiler.cache.kind=sccache` and `fleet.compiler.cache.sccache.*`)
  keeps the compiled dependencies of the builds in an S3-compatible bucket.
  All tenants use one key, and the build code of a tenant can read it, so the
  server does not start with `sccache` without `--single-trust`.

- **One-shot modes of `cloacina-compiler`** (CLOACINA-T-1408,
  COLLIERY-I-0705). `--build-id <PACKAGE_ID>` builds one row that the server
  set to `building`, writes `success` or `failed`, and stops. It heartbeats
  the row while it builds, and a build past `--build-timeout-s` is written
  `failed` ("the build timed out after N s"). A row that is not `building` is
  not changed. `--maintenance` runs the describe pass and the interface pass
  until both find nothing, then stops. Both modes start no health or metrics
  listener. Exit code 0 when the result is written (a failed build too) or
  there is nothing to do, 1 when the database cannot be read or written. The
  two modes together, or with `--build-target`, are refused. The claim loop
  is unchanged. `BuildQueueStats` has the new count `interface_due`: the
  packages that the interface pass would check.
- **An extra CA file for the HTTPS calls of WASM plugins**
  (CLOACINA-T-1398). `--extra-ca-bundle` / `CLOACINA_EXTRA_CA_BUNDLE` on
  `cloacina-server`, `cloacina-agent` and `cloacina-compiler` (and
  `extra_ca_bundle` in `[server]` and `[compiler]` of `cloacinactl`): a PEM
  file of CA certificates that `wasi:http` calls of WASM plugins trust in
  addition to the public roots. Read once at start; a file that is missing,
  empty or holds a certificate that is not valid stops the start. It grants
  no egress. Agent workers and the compiler's describe step get it too. The
  Kubernetes actuator copies it to the Secret `cloacina-extra-ca-bundle` of
  each tenant namespace and mounts it into the agents and compilers it
  starts. Both charts have `extraCaBundle.configMap` / `.secret` / `.key`.
  Not set: nothing changes.
- **Graph runner: a native reactor member and a Python stream accumulator
  are tested in a worker** (CLOACINA-T-1382). The lane
  `angreal test e2e graph-runner` runs a reactor with a member of a native
  provider, and a Python stream accumulator on a native provider, in a worker
  on an agent. The server accepts the two kinds, as before. The fleet page
  lists the kinds of reactive code that a server accepts.
- **A polling accumulator of a Rust package polls** (CLOACINA-T-1378). Before,
  `#[polling_accumulator]` worked only in embedded use: a package had no way
  to give its poll function to the host, so the accumulator loaded and emitted
  nothing. Now the host calls the function on the interval through the
  package's plugin interface: in the worker of the reactor on an agent, in a
  daemon, and in a server with `--single-trust`.
  - Plugin interface: the new method `invoke_accumulator_poll` (index 11,
    optional since version 9) and the inventory entry
    `PollingAccumulatorEntry`. Interface version 9 is not released, so the
    version does not change. Build a package again to make its polling
    accumulators emit.
  - `#[polling_accumulator]` has the new argument `timeout`: the time limit of
    one poll in a package, 60 seconds by default. A poll that panics or
    passes its limit emits nothing, and the next interval polls again.
  - Rust API: `LoadedGraphPlugin::poll_closure`,
    `packaging_bridge::declaration_from_plugin`,
    `dispatch_package_reactors_from_library`, `declares_polling_accumulator`,
    `PollingAccumulatorFactory::for_accumulator`.

- **Size limits of a reactor on an agent** (CLOACINA-T-1327). A reactor
  reacts to small pushed values; pass large data as a pointer (a key or a
  URL), as with a task context. Four server settings, sent to the worker in
  the reactor's start; `0` turns a limit off. They apply only to a reactor
  that runs on an agent.
  - `--reactor-value-max-bytes` / `CLOACINA_REACTOR_VALUE_MAX_BYTES` (8 KiB):
    one value into an accumulator, and one value from an accumulator to its
    reactor. An injected event over it is refused with `413` and the new
    code `accumulator_event_too_large`. An event over it from the
    accumulator WebSocket or from a stream source is dropped, counted and
    logged, and the stream goes on. A value over it that an accumulator
    emits is not sent to the reactor. An emitted value is measured as it
    goes to the reactor, which for an event passed on as it is adds 8 bytes:
    an injected event within 8 bytes of the limit is accepted and then not
    sent. A state accumulator emits its whole window as one value.
  - `--reactor-checkpoint-warn-bytes` /
    `CLOACINA_REACTOR_CHECKPOINT_WARN_BYTES` (64 KiB): a larger checkpoint
    is logged and counted, and still stored.
  - `--reactor-checkpoint-max-bytes` /
    `CLOACINA_REACTOR_CHECKPOINT_MAX_BYTES` (256 KiB): a larger checkpoint is
    not sent. The reactor keeps running and shows `degraded` with
    `checkpoint_over_max` (`bytes`, `max_bytes`, `largest_accumulators`).
    Nothing after its last stored checkpoint is durable, and its injected
    events are not acked until a checkpoint fits.
  - `--reactor-queue-max-bytes` / `CLOACINA_REACTOR_QUEUE_MAX_BYTES`
    (1 MiB): the values in the queue of a `sequential` reactor. At the cap
    the reactor takes no new value until the queue is shorter; nothing is
    dropped. The checkpoint sizes do not count the queue.
  - Each setting has a `[server]` key in `config.toml`:
    `reactor_value_max_bytes`, `reactor_checkpoint_warn_bytes`,
    `reactor_checkpoint_max_bytes`, `reactor_queue_max_bytes`.
  - New metrics: `cloacina_accumulator_values_over_limit_total{accumulator,
    at}`, `cloacina_reactor_checkpoint_size_warnings_total{reactor}` and
    `cloacina_reactor_checkpoints_over_max_total{reactor}`.

- **The metrics of a reactor on an agent are on the server's `/metrics`**
  (CLOACINA-T-1367). The worker of a reactor has no metrics endpoint. Its
  agent sends what the worker recorded on its delivery WebSocket, and the
  server records it under the names of the metrics catalog, each series with
  the label `tenant`. The server takes a frame only from the owner of the
  reactor at the current epoch, and only the metrics that the graph code
  records.
  - A worker that dies loses up to about two seconds of counts. A gauge of a
    reactor that stopped or moved keeps its last value. With several
    replicas, add the replicas.
  - New metrics: `cloacina_reactor_metrics_left_out_total{reactor, kind}`
    (what a frame had no room for) and
    `cloacina_reactor_metrics_refused_total{reason}` (frames that the server
    did not record).

- **A stream source is told what the host stored** (CLOACINA-T-1323). A
  provider author marks a stream member `acked = true` and writes
  `fn source_acked(&self) -> (impl Iterator<Item = String>, impl Fn(u64) +
  Send + Sync)`. The host calls the function with how many items it has
  stored; keepalive items are not counted. With a state store in the
  database, that is when the boundary of the event is saved. In a worker on
  an agent, that is when the server has stored the checkpoint that covers
  the event. `AckedSource` is the new type of the contract crate.

- **The delivery WebSocket of an agent carries reactor frames**
  (CLOACINA-T-1319, CLOACINA-T-1321, CLOACINA-T-1367). From the agent:
  `reactor_checkpoint`, `reactor_status`, `reactor_metrics`. From the server:
  `reactor_checkpoint_stored`, `reactor_checkpoint_refused`. The protocol
  version stays 1.

- **Server: the address space limit of a build is a setting of the tenant
  compilers** (CLOACINA-T-1394). `CLOACINA_TENANT_COMPILER_BUILD_RLIMIT_MEM`
  (chart value `fleet.compiler.buildRlimitMem`) gives each tenant compiler
  its `--build-rlimit-mem`: bytes, or a size with the suffix `K`, `M` or `G`.
  Not set, a tenant compiler keeps the default of `4G`, as before. Before,
  the server had no setting for it, so a package whose build needs more
  address space could not build in a tenant compiler: a package that bundles
  the Glue or the Iceberg provider is one. The memory limit of the container
  (`CLOACINA_TENANT_COMPILER_MEMORY_LIMIT`) is a different limit. See
  "Set `--build-rlimit-*`" in the how-to on the compiler in production.

- **Compiler, development only: `--dev-workspace` also builds a bundled
  provider against the local crates** (CLOACINA-T-1323). A provider that
  names a crate by a relative `path` builds too: the path means the folder
  beside the provider, not beside the copy that the compiler builds
  (CLOACINA-T-1394).

- **A package records its source** (CLOACINA-T-1372): `[metadata] source =
  { repository, commit, path, dirty }` in `package.toml`, each field optional.
  `cloacinactl package pack` and `package publish` fill it for Rust and Python
  packages packed in a git checkout: the remote URL with no credentials,
  `HEAD`, the package folder from the repository root, and `dirty` when the
  working tree has changes that are not committed. The content hash and the
  signature cover it. `--no-source` turns it off. The versions list
  (`cloacinactl package versions`, `SOURCE` column), the package detail and
  each execution (`packages` of `GET /v1/tenants/{tenant}/executions/{id}`)
  show it. The tenant setting `refuse_dirty_packages` refuses a dirty package
  at upload with `400 dirty_package`; it is off by default. A tenant admin or
  a platform admin reads and sets it with `GET` and `PATCH
  /v1/tenants/{tenant_id}/settings` (permission `settings.manage`, audit
  action `settings.set`) or `cloacinactl tenant settings get|set`; the Rust,
  TypeScript and Python clients have `get_tenant_settings` and
  `update_tenant_settings`. Migration 110 adds the table `tenant_settings`.
  `[metadata]` is closed: a 0.12 server refuses a package with `source`; pack
  with `--no-source` for one.

- **The DuckDB provider reads and writes objects in S3** (CLOACINA-T-1362):
  `s3://` paths in the SQL and in the `path` of `query_to_file`. DuckDB's
  `httpfs` extension loads at run time, from DuckDB's extension site, a
  mirror (`DUCKDB_EXTENSION_REPOSITORY`) or a folder in the agent image
  (`DUCKDB_EXTENSION_DIRECTORY`). The credentials come from the AWS SDK chain.
  The AWS Emulator CI job runs its S3 tests.

- **The `new_rows` trigger of the database providers takes `key`**
  (CLOACINA-T-1357): a unique column that orders rows with one `column`
  value, so rows that share a timestamp are not missed.

- **A task member reads any key of its incoming context with
  `self.input(key)`** (CLOACINA-T-1356). The database providers use it: each
  task member takes `params_key` (default `sql_params`), the context key of
  its SQL parameters, so two members in one workflow need no task between
  them. The members no longer declare a `sql_params` param.

- **A constructor config field can have a default** (CLOACINA-T-1355).
  `#[config(default = <literal>)]` puts the default in the member's manifest;
  a consumer that leaves the field out of `config = { ... }` gets it. A field
  with no default stays required. `ConfigField` has a new optional `default`
  (JSON text); a manifest without it loads as before. The database providers
  give defaults to `max_rows` (1000), `select` (`*`), `filter` and `start`.

- **A task can say how it is retried: the retry hint** (CLOACINA-T-1354). A
  provider member's error carries `RetryHint::Never` (no retry, whatever the
  retry policy says) or `RetryHint::After { secs }` (a retry waits the longer
  of the policy delay and `secs`). `ConstructorError::never_retry` and
  `retry_after` set it; the optional field `retry_hint` of `TaskOutcome` and
  of a fleet agent's `Failure` report carry it, and the result handler reads
  it. The field is optional on both wires, so an old provider or agent sends
  no hint and the policy decides as before; the task constructor interface
  stays at version 2. New: `TaskError::ExecutionFailedWithHint`,
  `TaskError::retry_hint`, `TaskResultHandler::retry_delay`, and
  `TestServer::on_sequence` and `RecordedRequest::received_at` in
  `cloacina-testing`. The HTTP providers use it for a 429: the config field
  `retry_on_429` (see "HTTP Providers").


- **A new crate, `cloacina-tabular`, writes rows to a Parquet or a CSV file**
  (CLOACINA-T-1329). The database providers use it for `query_to_file`. It
  writes one batch of rows at a time, writes to a temporary file and renames
  it at the end, so a failed write leaves no file at the path. It has no
  cloacina dependency and is released with core.

- **The first database provider, `cloacina-provider-postgres`, and the docs
  page "Database Providers"** (COLLIERY-I-0696). The provider has the task
  members `query`, `execute` and `query_to_file`, and the trigger members
  `rows_present` and `new_rows`. It reads its connection settings from
  `POSTGRES_<CONNECTION>_*` variables of the agent. It is published in the
  provider wave. A CI job runs its tests and its certify harness against a
  Postgres service.

- **`cloacina-provider-mysql`** (CLOACINA-T-1332): the same members for
  MySQL, with `MYSQL_<CONNECTION>_*` variables. `angreal services up` starts a
  MySQL container (`cloacina-mysql`, port 13306, volume
  `cloacina_mysql_data`) for its tests.

- **`cloacina-provider-duckdb`** (CLOACINA-T-1333): the same members for
  DuckDB, with `database` (a file path or `:memory:`) in place of
  `connection`. DuckDB is built from source into the provider, with no
  extensions.
- **The PagerDuty provider, `cloacina-provider-pagerduty`**
  (CLOACINA-T-1337, COLLIERY-I-0698). Its task members `trigger_incident`
  and `resolve_incident` send events to the PagerDuty Events API v2 and put
  the `dedup_key` that PagerDuty returns in the context. They read the
  routing key from `PAGERDUTY_<CONNECTION>_ROUTING_KEY`. They are built for
  `wasm32-wasip3` and published in the provider wave. The docs page "HTTP
  Providers" describes them, and the CI job of the HTTP providers runs their
  tests.

- **The Slack provider, `cloacina-provider-slack`** (CLOACINA-T-1336,
  COLLIERY-I-0698). Its task member `post_message` posts a message through
  the Slack Web API and puts `channel` and `ts` in the context. It reads the
  token from `SLACK_<CONNECTION>_TOKEN`. It is built for `wasm32-wasip3` and
  published in the provider wave. The docs page "HTTP Providers" describes
  it, and the CI job of the HTTP providers runs its tests.

- **The first HTTP provider, `cloacina-provider-http`, and the docs page
  "HTTP Providers"** (CLOACINA-T-1335, COLLIERY-I-0698). The provider has the
  task member `request` and the trigger member `url_matches`, built for
  `wasm32-wasip3`. It reads credentials from `HTTP_<CONNECTION>_<KEY>`
  variables of the agent. It is published in the provider wave. A CI job runs
  its tests, its loader test and its certify harness.
  `cloacina_testing::http_server::TestServer::start_on(port)` starts the test
  server on a set port, for a harness whose URLs and grants are literals.

- **The shared HTTP base of the HTTP providers** (CLOACINA-T-1334).
  `cloacina-constructor-contract` has the new feature `http`: the module
  `http` sends a request from a `wasm32-wasip3` member through WASI 0.3
  `wasi:http`, inside the `http` grant. A response body of 1 MiB or less
  stays in memory; a larger body goes to a file in a directory of the
  member's `rw` grant. A 429 fails with the `Retry-After` wait; another 4xx
  or 5xx fails with the status and a body excerpt; nothing is retried. The
  new module `credentials` reads a credential by the pattern
  `<PROVIDER>_<CONNECTION>_<KEY>`. `cloacina-testing` has the new module
  `http_server`: a local HTTP test server with scripted answers. Pinned:
  `wasip3 = "=0.9.0"` (WASI 0.3.0, as fidius-guest 0.6.0 and wasmtime 51).
  The host trusts only public certificate authorities for HTTPS.


- **The agents of a tenant get the `cloacina-tenant-env` Secret as
  environment variables** (CLOACINA-T-1290). The Kubernetes actuator adds an
  optional `envFrom` reference to the Secret `cloacina-tenant-env` in the
  namespace of the tenant. The deployment team creates and fills the Secret;
  providers read their credentials from it. With no Secret, an agent starts as
  before. A variable that the actuator sets keeps its value. The Docker
  actuator does not pass a tenant Secret.

- **A poll trigger keeps a cursor between polls** (CLOACINA-T-1307,
  CLOACINA-T-1308, CLOACINA-T-1309). A poll returns a JSON value, and the
  next poll gets it back, also after a restart. Thus a trigger can fire on
  "new rows since the last poll".
  - Rust: the new default method `Trigger::poll_with_cursor`. A `#[trigger]`
    function can take `cursor: Option<serde_json::Value>` and return
    `(TriggerResult, Option<serde_json::Value>)`.
  - Python: a `@cloaca.trigger` function with a parameter gets the cursor.
    `TriggerResult.skip(cursor=...)` and `TriggerResult.fire(ctx,
    cursor=...)` give the next one.
  - Provider trigger members: `self.cursor()` and `self.set_cursor(..)`;
    `TriggerInvocation.cursor` and `PollOutcome.cursor` on the wire.
  - The cursor is in the new column `schedules.trigger_cursor` (migration
    109). A fire saves it in the transaction that creates the run. A skip
    saves it. A failed poll or a failed fire keeps the old value. A fire
    that the scheduler drops as a duplicate of an active run saves it as a
    skip does. The limit is 64 KiB of JSON text; a larger value fails the
    poll.
  - On a server, the poll packet carries the cursor (`PollWorkPacket.cursor`)
    and the agent's answer carries the next one (the key `"cursor"`). An
    older server ignores the key. A new server keeps the stored cursor when
    an older agent answers.
  - Existing triggers do not change: a trigger that does not use the cursor
    keeps it.

- **Provider members that wait: `async fn` and `wasm32-wasip3`**
  (CLOACINA-T-1304, CLOACINA-T-1305, CLOACINA-T-1306). The host calls task
  and trigger members with fidius's `call_method_async`, so a member that
  waits holds no host thread. A WASM provider builds for `wasm32-wasip3`
  (WASI 0.3) when its `Cargo.toml` has `[package.metadata.cloacina]
  wasm-target = "wasm32-wasip3"`; with no key it builds for
  `wasm32-wasip2`. `cloacinactl constructor package` and the compiler use
  the key. The grants apply to the WASI 0.3 interfaces. Cloacina pins
  wasmtime `=51.0.0`.
  - A task member stops at the task's time limit: the host drops the call.
  - A trigger member keeps one WASM instance. A task member gets a new WASM
    instance for each run.

- **`poll_timeout` on a provider member trigger** (CLOACINA-T-1306). The
  time limit of one poll of the member: `#[trigger(from, constructor,
  poll_timeout = "90s")]` or `@cloaca.trigger(from_=..., constructor=...,
  poll_timeout="90s")`. The default is 60 s. On a server, the poll packet
  uses this limit in place of `--fleet-poll-timeout-s`.

- **A package uses a provider member as a trigger or as a reactor**
  (CLOACINA-T-1292).
  - `#[trigger(from, constructor, config, grants, runtime)]` on a unit struct
    names a provider's trigger member. It needs `poll_interval`.
  - `#[reactor(from, constructor, ...)]` now works in a packaged build: the
    host loads the member from the providers in the package. On a server
    without single trust the member, WASM or native, runs in the worker of
    its reactor on an agent.
  - Python: `@cloaca.trigger` and `@cloaca.reactor` take `from_`,
    `constructor`, `config`, `grants` and `runtime`.
  - The compiler bundles the providers that `#[trigger(from = ..)]` names.
  - `TriggerPackageMetadata` and `ReactorPackageMetadata` have a new last
    field, `member`. A package built from an earlier commit of plugin
    interface version 8 must be built again.

- **The SDKs call the tenant fleet and agent limit routes** (CLOACINA-T-1287).
  The Rust, Python and TypeScript clients have `get_fleet`,
  `provision_agent`, `deprovision_agent`, `get_tenant_limit`,
  `set_tenant_limit` and `clear_tenant_limit` (TypeScript: `getFleet`,
  `provisionAgent`, `deprovisionAgent`, `getTenantLimit`, `setTenantLimit`,
  `clearTenantLimit`). `FleetScaleInfo`, `TenantAgentLimitInfo` and
  `SetAgentLimitRequest` move to `cloacina-api-types`.

- **A pool sets the warm worker idle time of its agents** (CLOACINA-T-1291).
  New pool setting `warm_worker_idle_seconds` (1 to 86400) in
  `PUT /v1/tenants/{tenant_id}/pools/{pool}`, and `cloacinactl tenant pool
  set --warm-worker-idle-seconds`. The Kubernetes and Docker actuators give
  it to the pool's agents as `CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS`. With
  no value, the agent's default (60 s) applies and the manifests do not
  change. An idle worker keeps its memory for that time.

- **A `cloacinactl` profile holds a tenant** (CLOACINA-T-1243).
  `config profile set ... --tenant <TENANT>` writes `tenant` to the profile.
  Each command that acts on a tenant uses it when the command has no
  `--tenant`. `--tenant` replaces it. `cloacina-client`'s profile reader
  uses it too. A profile without a tenant works as before.

- **`cloacinactl admin cleanup-events --tenant <name>` cleans the events of
  one tenant's schema** (CLOACINA-T-1223). It opens the schema with the
  tenant's server role, as the server does. Before, the command cleaned the
  default schema only. New: `cloacina::database::open_tenant_database`.

- **A packaged workflow declares its reactor subscriptions** (CLOACINA-T-1224).
  `#[workflow(triggers = [reactor("pricing", when = "payload.price > 100")])]`
  subscribes the workflow to a reactor; `when` is optional. The registry
  reconciler of the server and of `cloacinactl daemon` writes the
  subscriptions at each load, in the tenant of the package and in one
  transaction, and deletes them when the package is removed. A condition that
  fails the check of `subscribe_workflow_to_reactor` fails the load. A new
  subscription starts at the load; one that a new version declares again keeps
  its watermark. Migration 108 adds `source` (`package` or `api`) to
  `reactor_trigger_subscriptions`: the reconciler never changes or deletes an
  `api` row, and `subscribe_workflow_to_reactor` makes its row an `api` row.
  A Python package declares them at the top level of its entry module with
  `cloaca.workflow(triggers=[cloaca.reactor("pricing", when="...")])`:
  `cloaca.reactor` with the reactor name as its one positional argument gives
  a subscription; the keyword form `@cloaca.reactor(name=..., accumulators=[...])`
  still declares a reactor.

- **A task reads its attempt number** (CLOACINA-T-1174). The executor writes
  the attempt of the task that runs into its input context under the reserved
  key `task_attempt`: 1 for the first run, 2 for the first retry. It does so in
  process and on an agent, where the number travels in the work packet, so a
  retry on another agent reads the next number. Rust reads it with
  `context.attempt()`, Python with `context.attempt`. The executor removes the
  key from the context a task returns, so it is not saved and a later task
  does not see it. A team whose own code uses the key `task_attempt` loses
  that value: the executor's number replaces it on the way in and drops it on
  the way out. The behaviour suite's `standing_flaky` fixture now fails
  `wobble` on attempt 1 only, in place of a note in its temporary folder.
- **Each tenant connection names its Postgres role in `pg_stat_activity`**
  (CLOACINA-T-1170). A tenant pool's checkout sets `application_name` to the
  role it takes with `SET ROLE` (`<tenant>$server`), in the same batch, so a
  check outside the server sees which role each connection uses. A checkout
  that fails to take its role leaves `failed:<tenant>$server`. The server sets
  the name; it is not proof of the role.
- **A route cancels a run** (CLOACINA-T-1166).
  `POST /v1/tenants/{tenant_id}/executions/{exec_id}/cancel` (`workflows.run`:
  a `write` or `admin` key) moves the run and each of its tasks that has not
  ended to `Cancelled`, in one transaction. A waiting task never starts. For
  a task on an agent the server ends its wait at once and tells the agent to
  stop it; a later report changes nothing. A task that runs in the server's
  own process runs to its end, and its result changes nothing. A run that has
  ended is left as it is: `200` with `cancelled: false`. The audit record gets
  `execution.cancel`, and the run's event log `workflow_cancelled`.
  `cloacinactl execution cancel <ID>`, `Client::cancel_execution` (Rust),
  `cancelExecution` (TypeScript) and `cancel_execution` (Python) call it.
  `DefaultRunner::cancel_execution` of an embedded run ends the tasks the same
  way.
- **A task status `Cancelled`** (CLOACINA-T-1166). The task rows of
  `GET .../executions/{id}/tasks` show it for the tasks of a cancelled run.
  `status` stays a string in the spec and the clients: a client of an older
  release reads it as it is.
- **A waiting task says why** (CLOACINA-T-1148). While the agent fleet puts
  a task off, its row in `GET .../executions/{id}/tasks` has `wait_reason`,
  a code and a message (for example `no_capacity`, `no_agent`,
  `plugin_interface`); the UI shows it under the task's status. It is `null`
  once the task is placed or starts. Migration 079 adds the columns.
- **A task held back by a max says so** (CLOACINA-T-1167). When a pool's
  `max_agents` or the tenant's agent limit holds back a scale-up, the
  autoscaler writes `pool_at_max` (with the pool and the max) or
  `tenant_agent_limit` (with the limit) on the pool's waiting tasks, and
  clears it once the pool can grow again. A put-off for `no_capacity` or
  `no_agent` keeps it.
- **The compatibility promise** (CLOACINA-T-1046): a reference page on what a patch, a minor and a major may change, the schema rule, version skew, the upgrade order, and the full stop of the upgrade to 0.13.0.
- **Agent and compiler images at each release** (CLOACINA-T-1088). A release
  publishes `ghcr.io/colliery-io/cloacina-agent` (from
  `docker/Dockerfile.agent`) and `ghcr.io/colliery-io/cloacina-compiler`
  (from `deploy/docker/compiler.Dockerfile`) next to the server image, for
  linux/amd64 and linux/arm64, tagged `X.Y.Z`, `X.Y` and `latest`.
  `docker/Dockerfile.compiler` stays the dev and CI image and is not
  published.
- **Agent chart at each release** (CLOACINA-T-1088). A release publishes
  `charts/cloacina-agent` to `oci://ghcr.io/colliery-io/charts/cloacina-agent`
  next to the server chart, with the release version as its version and
  `appVersion`.

- **Flag reference pages generated from the code** (CLOACINA-T-1271).
  `cloacina-server`, `cloacinactl`, `cloacina-agent` and
  `cloacina-compiler` have a hidden `emit-flags` command that prints each
  command and flag as JSON: name, environment variable, default, help text.
  `angreal docs flags` writes `docs/flags/<binary>.json` and the pages Server
  Flags, cloacinactl Flags, Agent Flags and Compiler Flags; CI checks them with
  `angreal docs flags --check`. The release gate reads the server flags from
  `docs/flags/cloacina-server.json`.

### Changed

- **A release provider package builds its provider one time**
  (CLOACINA-T-1394). `cloacinactl constructor package` and the compiler, when
  it bundles a provider, run the manifest binary of the provider
  (`emit_manifest`) in the profile of the component. Before, the manifest
  binary ran in the dev profile also for a release package. So cargo built
  the provider and each dependency two times: in the release profile for the
  component, then in the dev profile, with debug information, to print the
  manifest. For a provider with a large native library, such as DuckDB, the
  second build took as long as the first. In a compiler with the default
  `--build-rlimit-mem` of `4G`, the dev build of the DuckDB provider failed
  with `failed to mmap file ... Cannot allocate memory (os error 12)`.

- **A provider with a `path` dependency that has no crate fails with an
  error that names it** (CLOACINA-T-1394). `cloacinactl constructor package`
  and the compiler, when it bundles a provider, check each `path` dependency
  of the provider's manifest before cargo runs. The error names the provider,
  the dependency and the folder with no crate, and says that a bundled
  provider must name the core crates by version. Before, the build stopped
  with cargo's `failed to read .../Cargo.toml`.

- **fidius 0.6.1** (CLOACINA-T-1398). The fidius crates move from `=0.6.0`
  to `=0.6.1`, with the providers, examples and fixtures. The ABI version
  stays 600. 0.6.1
  adds the extra CA roots of `wasi:http`, and a dropped handle of a native
  async call waits for the plugin's runtime to stop.
- **`cloacina_fleet_poll_floor_tenants` counts tenants with a reactor too**
  (COLLIERY-I-0689). The fleet loop keeps one agent for a tenant with a poll
  trigger or a reactor.

- **The tasks of one Rust package now run at the same time**
  (CLOACINA-T-1310). Before, a lock held over the whole call let the tasks
  of one package run one at a time in a process (the embedded runner, the
  server, an agent's inline tasks). Now the lock covers only the start of
  the call. The tasks run on the async runtime of the package, with one
  worker for each CPU, and a task that waits holds no host thread.
  - The time limit stops a task at its next `.await`. Code that does not
    await runs on.
  - On an agent, the worker waits 1 s after it drops the call. If the task
    stopped, the worker stays warm. If not, the agent ends the worker and
    its processes. The agent kills a task's worker at the time limit plus
    3 s.
  - A task that the package starts itself (for example with `tokio::spawn`)
    gets no log context and no task id.
- **fidius 0.5.10** (CLOACINA-T-1286). The workspace fidius crates move from
  0.5.7 to 0.5.10: one PyO3 version (0.29) in the lock. The plugin ABI is
  unchanged, so packages built against fidius 0.5.x load as before.
- **`cloacinactl daemon` refuses a package that declares a computation graph
  or a reactor** (CLOACINA-T-1229). The daemon has no graph scheduler. Before,
  such a package could load in part and its graph never ran. The log names
  the graph or reactor and says the daemon has no computation graph support,
  one time for each package version. `ReconcilerConfig` has a new field
  `no_computation_graphs`; `None`, the default, keeps the server and embedded
  behaviour.
- **`cloacinactl daemon` runs Python workflow packages and refuses Rust
  packages** (CLOACINA-T-1230). Before, the daemon loaded no package: a
  Python package failed with "no PythonRuntime is attached", a Rust package
  with "has no compiled_data", on each pass. `cloacinactl` has a new cargo
  feature `python`, on by default, that links the Python runtime (libpython);
  a build without it refuses Python packages with a message that names the
  feature. The release tarball is built without it. The daemon now writes the
  cron and poll triggers of a loaded package as schedules of its runner
  (`DefaultRunner::cron_registrar`). A Rust package is refused with one
  message: the daemon does not build Rust packages. A package of the
  filesystem registry records no task version, so its executions are not
  pinned (`WorkflowRegistry::keeps_package_rows`).
- **`cloacina-compiler --home` reads `CLOACINA_HOME`** (CLOACINA-T-1088). The
  flag wins over the variable. The images set the variable, so a compiler in
  the published image keeps its logs and build scratch in
  `/var/lib/cloacina`, and one in the dev image in `/workspace/.cloacina`,
  not in `$HOME/.cloacina`. A compiler started where `CLOACINA_HOME` is set
  now uses that folder.
- **`cloacina-server --home` and the `cloacinactl` global `--home` read
  `CLOACINA_HOME`** (CLOACINA-T-1155). The flag wins over the variable. The
  server image sets `CLOACINA_HOME=/home/cloacina/.cloacina`, which is the
  folder it used before. A server or `cloacinactl` started where
  `CLOACINA_HOME` is set now uses that folder; `cloacinactl server start` and
  `compiler start` pass it on as `--home`.
- **Warm workers hand over faster and pay no cold start at the job cap**
  (CLOACINA-T-1159). After a job the agent checks the worker's `TMPDIR` and
  empties it only when the job left something there; before, it emptied and
  made it again after every job. A worker at `--warm-worker-max-jobs` is no
  longer retired at once: a new worker of its key loads the package in the
  background (a load-only job, with no secrets and no job data), the old one
  takes the jobs of its key until then, and the new one takes its place. A
  poll's worker is still retired at the cap.
- **A pool with work steps down one idle agent at a time** (CLOACINA-T-1145).
  A pool with work in flight that has had an idle agent, and nothing waiting
  that needs one, for `CLOACINA_AUTOSCALE_IDLE_S` loses one agent per
  `CLOACINA_AUTOSCALE_COOLDOWN_S`, down to its min. An idle pool still goes
  straight to its min. Whenever a count is lowered, the actuator removes idle
  agents first, the one registered last first: the Kubernetes actuator sets
  `controller.kubernetes.io/pod-deletion-cost` on the pool's pods, the Docker
  actuator stops the idle agents' containers by id. A busy agent is never
  removed while an idle one exists. The agent takes `CLOACINA_AGENT_ID` for
  `--agent-id`.

### Fixed

- **A long build error is cut at a character boundary** (CLOACINA-T-1394).
  The compiler keeps the last 64 KiB of the error of a failed build in
  `build_error`. Before, when the cut was in the middle of a character of
  more than one byte, the compiler panicked while it recorded the failure:
  the row stayed `building`, the sweeper set it back to `pending`, and the
  compiler built the package again.

- **Python: a lookup and a registration can no longer stop each other**
  (CLOACINA-T-1403). A lookup of a Python graph executor held the executor
  registry and waited for the interpreter lock, while a registration (the end
  of a `ComputationGraphBuilder` block) held the interpreter lock and waited
  for the registry: both threads stopped, and the process did no more Python
  work. The runtime had the same shape for tasks: it called the constructor
  of a `@cloaca.task` while it held the task registry, and the constructor
  waits for the interpreter lock. Now no registry lock is held across a call
  that takes the interpreter lock.
  - Rust API: `cloacina_python::computation_graph::get_graph_executor` and
    `get_graph_executor_by_key` return `Option<Arc<PythonGraphExecutor>>`
    (before: `Option<PythonGraphExecutor>`).
  - `Runtime::get_task`, `get_workflow`, `get_trigger`,
    `get_computation_graph`, `get_triggerless_graph` and `get_reactor` call
    the registered constructor after they release the registry.

- **A polling accumulator with no poll function fails the load**
  (CLOACINA-T-1397). Before, a packaged polling accumulator whose poll
  function the host could not find loaded and emitted nothing, with one
  warning in the log. Now the host finds the poll function when it loads the
  reactor. With none, the reactor does not load, and the error names the
  package, the reactor, the accumulator and what is missing. A daemon and a
  server with `--single-trust` refuse the package. On an agent the worker of
  the reactor does not start it, and the agent log has the error.
  - Rust: the package library has no method `invoke_accumulator_poll` (a
    build before CLOACINA-T-1378), or a `[[metadata.accumulators]]` entry
    makes `polling` an accumulator that has no `#[polling_accumulator]`
    function.
  - Python: no `@cloaca.polling_accumulator` function has the name of the
    accumulator.
  - Rust API: `LoadedGraphPlugin::poll_closure`, `declaration_from_plugin`,
    `declaration_with_graph_fn`, `build_declaration_from_ffi` and
    `build_declaration_from_ffi_in` return a `Result`.
    `PollingAccumulatorFactory::for_accumulator` replaces `new` and
    `in_library`.
  - Python: the search for a poll function takes the interpreter lock
    before the accumulator registry, as a decorator does. The other order
    could stop a load that ran at the same time as an import.
- **A reactor's count of fires includes each fire its list shows**
  (CLOACINA-T-1400). The report of a reactor's worker read the count first
  and the list of fires after, and a fire went into the list before the
  count. A report written during a fire could show the fire in
  `GET /v1/health/reactors/{name}/fires` while `fires` in
  `GET /v1/health/reactors` did not count it yet; the next report put it
  right. The count, the time of the last fire and the list now change
  together and are read together, and a graph shows the count of its reactor
  from the same read.
- **`package list --needs-new-build` names the interface of a package built
  with an older fidius** (CLOACINA-T-1370). A package built against the 0.12
  crates uses fidius 0.5, which this release does not open. Its row had no
  `built_for` and a vague reason. The loader now reads the plugin interface
  version from the first fields of the old fidius descriptor (fidius 0.5 and
  0.6 lay them out the same way), and the row names it, for example
  `built_for: 7`. The process that reads it is the one that opened the
  library: on a server, the compiler's describe child. When the version
  cannot be read, the reason says so.
- **A late scheduling pass no longer makes a completed task `Ready` again**
  (CLOACINA-T-1366). Two replicas' passes read the same waiting task. One
  made it `Ready`, ran it and completed it; the other then made it `Ready`
  again, a second dispatch claimed it, and its body ran twice under one
  attempt. The run could also end while the task was `Ready`, without the
  task's output in its final context. `mark_ready` now changes only a task
  that waits (`NotStarted` or `Pending`).
- **A runner started right after another runner on the same SQLite file shut
  down failed with "Failed to set WAL mode: database is locked"**
  (CLOACINA-T-1363). The SQLite setup now sets `busy_timeout` before it
  switches to WAL, so it waits for the lock. `DefaultRunner::shutdown` now
  waits (up to 5 s) for the connections in use to close, not only the idle
  ones. New: `Database::open_connections` and `Database::close_and_wait`.

- **A fleet task in flight when the database went away ends once it is
  back** (CLOACINA-T-1349). The outage stopped every claim heartbeat, so a
  replica took over the wait of a dispatch whose replica was alive and still
  waited. The replica that got the agent's report then cleared the other
  replica's claim, and the task was left `Running` with no claim, where no
  sweep found it; or a replica replaced its own wait and failed a task that
  had succeeded. Now a claim is released only by the runner that holds it
  (`release_runner_claim` takes the runner id and returns whether it
  released); a replica does not take over a dispatch it still waits for, it
  renews the claim heartbeat; and after a failed takeover pass, no dispatch
  is taken over for 60 seconds once the database is back. A dispatch whose
  replica stopped during the outage is taken over 60 seconds later.
- **A run asked for right after a publish starts on any server replica**
  (CLOACINA-T-1312). Each replica loads a new version at its own reconcile
  pass, so a request that reached a replica before its pass got 400
  `execution_failed` "Workflow not found in registry". Now a request that
  needs a workflow, graph, reactor or accumulator the replica has not loaded
  makes the tenant's reconciler on that replica run one pass at once, from
  the stored metadata document, then looks again. This covers execute,
  trigger fire (a subscriber is no longer skipped), the graph, reactor and
  accumulator routes and sockets, a tenant runner made at the request, and a
  pass between the unload of the old version and the load of the new one.
  One pass per tenant runs at a time; a request waits 10 seconds at most. A
  backfill no longer takes an interval of a workflow the replica has not
  loaded, which closed the interval as failed with no run: it waits, as a
  cron fire does. `RegistryReconciler::reconcile_now` and
  `DefaultRunner::load_packages_now` are new.
- **Two servers that start together on an empty database both start**
  (CLOACINA-T-1295). One of them exited with `CREATE SCHEMA IF NOT EXISTS
  cloacina_global: duplicate key value violates unique constraint
  "pg_namespace_nspname_index"` and was restarted. The server that waited
  for the migration lock inside its transaction still read the catalog as it
  was before the wait. The move of the global tables now takes the lock
  before its transaction starts, so each server runs it on the catalog the
  one before left. The move and the migrations still run once.
- **Two creates of one new tenant at once make it once** (CLOACINA-T-1299).
  The second one failed with `Failed to create schema ...: duplicate key
  value violates unique constraint "pg_namespace_nspname_index"`, a server
  error. Tenant create now takes the migration lock before its transaction
  starts, so the second one finds the tenant and answers that it exists.
  The server role, the build role and the rewrite of stored secrets already
  run once when two servers do them at once; they are unchanged.
- **The server chart's selectors no longer match the chart's compiler pods**
  (CLOACINA-T-1285). The compiler pods carry the server's selector labels, so
  the PodDisruptionBudget could count a compiler pod as a server. The server
  pods now carry `app.kubernetes.io/component: server`, and the
  PodDisruptionBudget, the API, headless and metrics Services, the pod
  anti-affinity and `CLOACINA_SERVER_POD_SELECTOR` select on it. With
  `metrics.enabled=false`, the ServiceMonitor selects the API Service only.
- **A task ID is unique per workflow, and the check always runs**
  (CLOACINA-T-1208). Before, `#[task]` refused an ID that another workflow
  of the same crate had, and skipped the check when its lock was busy; and
  `#[workflow]` kept the last of two tasks with one ID and dropped the first
  with no error. Now two workflows may each have a task `fetch`, and a
  duplicate ID in one `#[workflow]` module is a compile error that names both
  functions.
- **A crate whose name contains "test" gets the dependency and cycle checks
  of `#[workflow]`** (CLOACINA-T-1198). Before, the macro skipped both checks
  for each such crate (for example `contest` or `latest-prices`), so a cycle
  showed only at run time. Now only the package `cloacina` skips them, by
  exact name. A crate that compiled before with a missing dependency or a
  cycle now fails to compile.
- **`cloacinactl status` runs the compiler probe when the server is down**
  (CLOACINA-T-1203). Before, the server probe ended the process with exit
  code 2, so the compiler part never printed. Now each part runs, and the
  command exits 2 at the end when the server or the compiler is not healthy.
- **Each route that reads a JSON body answers a body it cannot read in the
  `ApiError` envelope** (CLOACINA-T-1240). Before, most routes sent the
  plain-text answer of the web framework. Now bad JSON, a value of the wrong
  type, a missing field and no JSON content type get `400 invalid_request`
  (before: `400`, `422` or `415`), and a body over the limit gets
  `413 body_too_large`. The OpenAPI spec lists the 400 and the 413 on each
  such route.
- **Help texts, doc comments and one message say what the code does**
  (CLOACINA-T-1242). `execution events --follow` says WebSocket, not SSE. The
  compiler `--database-url` help names `DATABASE_URL` only. The package
  unload error gives one piece of advice ("unload subscribers first"), not
  two. Doc comments of `ensure_server_role`, the WebSocket handlers,
  `package!`, `#[reactor]`, `#[computation_graph]`, `#[state_accumulator]`,
  `cloacina-testing` and the TypeScript `followOpsMetrics` are correct. The
  describe text of `cloacina_scheduler_claim_attempts_total` lists the
  outcome `error`.
- **An accumulator logs and counts each event it cannot read**
  (CLOACINA-T-1210). Before, `#[passthrough_accumulator]`,
  `#[stream_accumulator]` and `#[batch_accumulator]` dropped an event that is
  not their event type with no sign. Now each drop writes a warn log with the
  accumulator name and the error, and counts
  `cloacina_accumulator_events_dropped_total{accumulator, kind}`.
- **A graph cache input of the wrong type fails the traversal**
  (CLOACINA-T-1212). Before, the code of `#[computation_graph]` turned a
  deserialize error of a cache input into `None`, so a node could not tell
  bad data from missing data. Now the traversal ends with
  `GraphError::Deserialization`, which names the input. A missing input is
  still `None`.
- **An invoked routing graph's output lands under the name of the terminal
  node that gave it** (CLOACINA-T-1263). Before, `#[task(invokes =
  computation_graph(..))]` matched the graph's outputs to the terminal names
  by position. A routing graph runs the terminals of one branch only, so an
  output could land under another terminal's name. Now each output carries
  its terminal's name, and a terminal that did not run has no key. A
  packaged graph sends its outputs keyed by terminal name; the host still
  reads the array of a package built before.
- **A task fails when an invoked graph gives a terminal output that is not
  a JSON value** (CLOACINA-T-1222). Before, `#[task(invokes =
  computation_graph(..))]` skipped such an output with no error. Now the
  task calls `on_failure` and fails with an error that names the graph and
  the terminal node.
- **An embedded reactor's firing starts its subscribed workflows**
  (CLOACINA-T-1224). `DefaultRunner::set_graph_scheduler` now gives a
  scheduler that has no database the runner's database and tenant
  (`ComputationGraphScheduler::adopt_runner_store`). Its reactors write
  `reactor_firings` rows, a reactor with no tenant under the runner's tenant,
  so a workflow subscribed with `subscribe_workflow_to_reactor` runs. Before,
  such a reactor wrote no rows and the subscription never fired. The
  reactors and accumulators of that scheduler now also keep their state in
  the runner's database. A scheduler made `with_dal` is not changed.
- **The daemon uses `daemon.poll_interval_ms`, `daemon.log_level` and
  `daemon.cron_lost_threshold_min` of `config.toml`** (CLOACINA-T-1204).
  Before, it parsed them and did nothing with them. `--poll-interval` wins
  over `poll_interval_ms`; `-v`/`--verbose` and `RUST_LOG` win over
  `log_level`. A file that sets one of these keys now changes the daemon.
- **Python argument defaults** (CLOACINA-T-1219). `cloaca.TenantConfig` takes
  `password=None` by default, so `create_tenant` generates a password.
  `DefaultRunner.list_cron_schedules` and `get_cron_execution_history` take
  `enabled_only`, `limit` and `offset` as optional arguments. Before, each
  argument was required.
- **A context error that task code turns into a task error with `?` names its
  task** (CLOACINA-T-1261). It said task "unknown". The code of `#[task]`, the
  in-process executor, the agent and the `cloacina-testing` runner now fill the
  task id with the new `TaskError::with_task_id`. Task code does not change; a
  package gets the fix when it is built again.
- **The contexts of a task's dependencies merge in the declared order of the
  dependencies, and a `context_value` trigger rule reads the same merge**
  (CLOACINA-T-1196, CLOACINA-T-1197). Before, the task got the contexts in
  the order the database returned them, so which dependency won a shared
  scalar key was not defined; and the rule replaced each top-level key with
  the later value, with no deep merge, so for a nested or shared key the rule
  and the task could see different values. Now the dependency listed last
  wins a shared scalar key, objects merge key by key and arrays combine, for
  the task and for the rule. A rule over a dependency context that does not
  parse is now an error, as it is for the task.
- **An execution is pinned to its package version when it starts**
  (CLOACINA-T-1192). Before, the pin was written at the first dispatch, so a
  version uploaded between the start and the first dispatch ran the task rows
  of the old version. Now the pin is written with the task rows, from the
  loaded version whose workflow made them. Executions with no pin (started
  before the upgrade) are still pinned at their first dispatch.
- **The release compiler image has `uv`, and the chart's compiler writes to
  its volumes** (CLOACINA-T-1188). `ghcr.io/colliery-io/cloacina-compiler`
  now copies `uv` (0.9.21, as `docker/Dockerfile.compiler`), so a Python
  package with a lock file and no `vendor/` builds. The chart's compiler pod
  sets `CLOACINA_HOME=/home/cloacina/.cloacina` on its home volume (the image's
  `/var/lib/cloacina` is on the read-only root filesystem) and passes
  `--cargo-target-dir /workspace/target`, the volume of
  `compiler.buildCacheSize`. The chart sets `--cargo-target-dir`: remove it
  from `compiler.extraArgs`.
- **The reactor and accumulator routes read the declared slots of the
  caller's tenant** (CLOACINA-T-1247). The interface, fire and inject routes
  and the source package of `GET /v1/health/graphs/{name}` read the declared
  surfaces from the tenant's database, not the server's. Before, a tenant
  with a reactor or an accumulator of the same name as one of `public` saw
  and was checked against `public`'s slots.
- **A task in a worker cannot open its agent's memory** (CLOACINA-T-1252,
  security). The agent and its workers run as one user, and the agent was
  dumpable, so a task could open `/proc/<agent pid>/mem` and read the agent's
  API key and its one-time private keys. Now, on Linux, the agent makes itself
  non-dumpable before it reads its key, and each worker does the same before
  it reads a job: the kernel refuses a process of the same user `mem`,
  `environ`, `fd/`, `maps` and `ptrace` of the agent and of another worker.
  The agent and its workers write no core dump. On Linux 5.11 and later a
  worker gets no descriptor of the agent beyond its stdio and its result pipe.
- **Fleet dispatch sends a Rust package's primary build to agents of the
  compiler's target** (CLOACINA-T-1201). The compiler records the target of
  the library in the metadata document (`target_triple`). Task, graph and
  poll dispatch use it in place of the server's own target, so a server and
  a compiler of different architectures no longer send the primary build to
  agents that refuse it. A package built before the record keeps the old
  rule (the server's target) until it is built again. The poll dispatcher
  also stamps a per-target build with the agent's target.
- **The `x-build-target-triple` header of `GET /v1/agent/artifact/{digest}`
  names the build's target** (CLOACINA-T-1254). It named the server's own
  target. Now it is the target the metadata document records for the
  primary build (the server's target for a build that records none), or the
  target of a per-target build. A package with no library gets no header.
  The agent does not read the header.
- **Every read of a Rust package library checks its plugin interface
  version** (CLOACINA-T-1209). Before, only the task reads did: the graph,
  trigger-less graph, reactor, trigger and constructor reads, a graph run and
  the custom and poll trigger loads called into a library of another
  interface. Now each refuses it with `plugin interface mismatch`, as the task
  reads do.
- **`cloacinactl key list` and `key revoke` use `--tenant`** (CLOACINA-T-1199).
  With `--tenant`, they call `GET /v1/tenants/{tenant}/keys` and
  `DELETE /v1/tenants/{tenant}/keys/{id}`, so a tenant admin manages the keys
  of its tenant. Before, they always called the platform route
  `/v1/auth/keys`, which answers a tenant admin `403`. Without `--tenant`,
  nothing changes.
- **The chart's compiler has a writable cargo home** (CLOACINA-T-1249). The
  pod sets `HOME=/home/cloacina` on its home volume and
  `CARGO_HOME=/var/cloacina/cargo` on a new `emptyDir` with the size limit
  `compiler.buildCacheSize`, as the server does for a tenant compiler. Before,
  cargo wrote fetched crates to the rust image's `/usr/local/cargo`, on the
  read-only root filesystem. The pod can now use up to twice
  `compiler.buildCacheSize` of node disk.
- **A package version superseded before it was built ends `skipped`**
  (CLOACINA-T-1173). Before, it stayed `pending` for ever: the compiler does
  not build a superseded row. Now a newer publish or an activation sets a
  waiting version's `build_status` to `skipped`, with "superseded by version X
  before it was built" in `build_error`. A version superseded while it was
  building also ends `skipped` when its build finishes or its heartbeat goes
  stale; it is still never made active. `cloacinactl package versions` shows
  the state `skipped`. Migration 087 sets the rows that are already superseded
  and `pending` to `skipped`.
- **An agent's one-time secret keys are shared by the server replicas, and
  a task waits when none is left** (CLOACINA-T-1172). Before, each replica
  kept its own pool of an agent's keys in memory, so a dispatch from a
  replica that had not received the agent's keys failed with "one-time
  secret-key pool is exhausted", keys held by a replica that restarted were
  lost, and the agent never replaced them. Now the public keys are in one
  table (`fleet_agent_keys`) that every replica reads, a dispatch takes a key
  with one delete of its row, the heartbeat asks for what the shared pool
  lacks, and the agent mints that many and keeps at most 128 private keys.
  When the chosen agent has no key left, the task waits and keeps its
  attempt, with the wait reason `secret_keys`, instead of failing. Keys are
  still used once and never sent in plain text.
- **Server: an agent evicted while its delivery socket is open registers
  again** (CLOACINA-T-1190). After a Postgres outage the heartbeat sweep
  evicted live agents; an agent whose socket stayed open got no work for
  hours, until the replica that held its socket restarted. Each replica's
  sweeper tick now closes the socket of an agent that has no roster row, so
  the agent registers again. New gauge
  `cloacina_fleet_agent_sockets_unregistered`, new counter
  `cloacina_fleet_agent_sockets_closed_total` (CLOACINA-T-1245), and one warn
  log per socket closed.
- **A running execution keeps its pinned version's edges, retry policy, time
  limit and placement after an upload** (CLOACINA-T-1146). The scheduler
  decides when a task is ready from the edges of the version the execution is
  pinned to, so a new version that removes an edge no longer makes a task
  ready early, and one that adds an edge no longer leaves a task waiting for a
  task the execution has no row for. Fleet dispatch reads the task's retry
  policy, time limit and placement from the pinned version's metadata
  document. Before, all four came from the active version.
- **A cancelled run stays cancelled** (CLOACINA-T-1166). Before, the
  dispatcher still started a `Ready` task of a cancelled run, and the end of
  the run's last task moved the run from `Cancelled` to `Completed` or
  `Failed`.
- **A stored pool row with a field the server does not know loads**
  (CLOACINA-T-1162). A server rolled back one minor reads the pool settings
  that a newer server stored, and drops the fields it does not know. Before,
  the tenant's pools failed to load.
- **Agent and worker text logs carry no ANSI colour codes off a terminal**
  (CLOACINA-T-1168). Before, the text format always wrote colour codes, so a
  pod log or a file held them, and the agent's log of each worker line held
  the worker's codes. Now each process colours its text lines only when its
  own stdout is a terminal and `NO_COLOR` is not set. A worker's stdout is the
  pipe the agent reads, so worker lines have no codes. JSON is unchanged.
- **The `tracing` and `log` lines of a packaged Rust task are written**
  (CLOACINA-T-1099). Before, they were lost: the package is a loaded library
  with its own `tracing` and `log`, and nothing was set there. Now the process
  that runs the task (agent, worker process, server, embedded runner) writes
  them with its own logger and filter, with their level and target, inside
  the span of the task, so they carry its ids. A package gets this when it is
  built again against this release; a package built before still loads and
  runs, and its lines are still lost. The plugin interface stays at version
  8: the lines go through a new host interface, `CloacinaLog`, that the host
  binds by name, and a package that does not import it is not refused.
- **`cloacinactl key create --tenant <name>` makes a key of that tenant**
  (CLOACINA-T-1140). Before, `--tenant` was ignored and the key was made in
  `public`. Now the command calls `POST /v1/tenants/{name}/keys`.
- **The `tracing` and `log` lines of a packaged Rust poll trigger are
  written on the agent** (CLOACINA-T-1144). The agent opened the trigger's
  library without the `CloacinaLog` binding, so its lines were lost. Now they
  are written in the agent's log, in a span `poll` with the tenant, package,
  trigger and poll id.
- **Stopping a tenant's runner leaves the tenant's connection pool open**
  (CLOACINA-T-1152). Before, the stop closed the pool that the tenant's
  routes use. During server shutdown, and while a replica replaced the runner
  of a tenant deleted and made again through another replica, the tenant's
  routes answered 500 (an upload: "store package signature failed"), and a
  runner made in that window stayed on the closed pool, so the tenant's
  schedules stopped on that replica. `DefaultRunner::shutdown_services()`
  stops a runner and leaves its pool open; `shutdown()` still closes it.
- **The `tracing` and `log` lines of a native constructor provider are
  written** (CLOACINA-T-1150). Before, they were lost: the provider's library
  has its own `tracing` and `log`, and `cloacina-constructor-contract` had no
  `CloacinaLog` import. Now the contract has it (native targets only), the
  native glue of `constructor_provider!` installs it, and the constructor
  loader binds it when it opens the library. The process that loaded the
  provider writes the lines in the span of the call. A provider gets this when
  it is built again against this release's `cloacina-macros` and
  `cloacina-constructor-contract`; a provider built before still loads and
  runs, and its lines are still lost. The constructor interfaces keep their
  versions.
- **A trigger rule in a packaged workflow that names a task by its short name
  is met** (CLOACINA-T-1246). Before, `task_success("plan")` in a package
  loaded by a server never found `plan`, whose row has its full name, and the
  task waited for ever. Now the scheduler reads a short name as the task of the
  same workflow, and a full name of the same package and workflow as that task
  in the tenant the workflow runs in. This holds for `task_success`,
  `task_failed` and `task_skipped`, and for executions already waiting.
- **`#[reactor(criteria = when_all(a))]` reads only `a`** (CLOACINA-T-1189).
  Before, the macro checked the list and dropped it, so the reactor waited for
  every accumulator. Now the registration keeps the list, in an embedded and
  in a packaged build, and the reactor's criteria read only the accumulators
  it names. A new value of another accumulator updates the cache and does not
  fire.
- **The `Sequential` input strategy applies the reaction criteria**
  (CLOACINA-T-1225). Before, each queued boundary ran the graph, so
  `when_all` fired on each boundary. Now the boundaries update the cache in
  order and the graph runs when the criteria are met, with the dirty flags of
  `Latest`. `when_any` still runs once per boundary. Under `when_all`, a
  boundary that a later one of the same source replaces before the run gets
  no run of its own. A manual force fire still runs each queued boundary.
- **Under `Sequential`, a reactor's evaluator decides too** (CLOACINA-T-1257).
  Before, the evaluator (a WASM reactor constructor's `evaluate`, or
  `with_evaluator`) was called on the `Latest` path only, and the `Sequential`
  drain read the built-in criteria. Now it is called after each queued
  boundary, with the cache that holds it, and the graph runs when it says to
  fire.

### Upgrade notes

- **Reactors move to agents** (COLLIERY-I-0689). This applies to a server
  without `--single-trust`. A server with `--single-trust` keeps its reactors
  in its own process.
  - Migration `111` (Postgres and SQLite) makes the tables
    `reactor_assignments` (global) and `reactor_checkpoints` (in each
    tenant's schema).
  - A database of a commit of this release from before CLOACINA-T-1379 has
    migration `111` in its first form, with the checkpoint in
    `reactor_assignments`. No migration moves that form: make such a
    development database again. A database of release 0.12.0 or earlier
    needs nothing: it never had the first form.
  - Upgrade the agents with the server. A reactor runs only on an agent of
    this release (`job:reactor`); until a tenant has one, its reactors are
    `unassigned` and their events wait.
  - Keep one live agent for each tenant with a reactor. With an actuator the
    fleet loop does it. A reactor holds one slot of its agent all the time:
    count it in `--max-concurrency`.
  - A reactor that moves to an agent starts with no checkpoint. It does not
    read the state that the server of the earlier release kept in the
    database: the cache, the queue of a `sequential` reactor and the state
    of the accumulators start empty.
  - Move each `CLOACINA_VAR_<NAME>` that an accumulator's config reads (for
    example `CLOACINA_VAR_KAFKA_BROKER`) to the environment of the tenant's
    agents, and let the agents reach the broker.
  - The reactor and accumulator metrics have the label `tenant` now. Check
    the dashboards and alerts that select or group these series.
  - Check the sizes: a value over 8 KiB and a checkpoint over 256 KiB are
    over the default limits. Raise `--reactor-value-max-bytes` and
    `--reactor-checkpoint-max-bytes`, or pass large data as a pointer.
    The limits also apply to a server with `--single-trust` and to embedded
    use (CLOACINA-T-1380): there, raise the fields of `ReactorLimits` with
    `ComputationGraphScheduler::with_limits`.
  - A package that a server of an earlier commit of this release refused
    for its reactive code stays refused: publish a new version.
  - Remove `--fleet-graph-firings`, `CLOACINA_FLEET_GRAPH_FIRINGS` and the
    chart value `fleet.graphFirings` if you set them from an earlier commit
    of this release: the server does not know the flag.
- **Build each stream provider again; Kafka offsets** (CLOACINA-T-1323). The
  host does not load a stream provider of interface version 1. Build
  `cloacina-provider-kafka` and each package that bundles it again. The
  provider commits an offset only after the host stored the message, so
  after a restart or a failover a consumer group reads again the messages
  that were not stored: make the graph safe to run twice on one message.
  This is the provider's default commit mode, `after_stored`. To keep the
  auto-commit of the Kafka client, set `commit = "auto"` in the
  accumulator's config (CLOACINA-T-1381); a server that runs reactors on
  agents refuses that mode.

- **Agent pods roll one time** (CLOACINA-T-1290): the agent pod template has a
  new `envFrom` reference, so each agent Deployment of each tenant rolls on the
  upgrade, together with the new agent image.

- **Build every Rust package and every native provider again**
  (CLOACINA-T-1303, CLOACINA-T-1310, COLLIERY-I-0700). This release moves
  to fidius ABI 600, plugin interface 9 and `CloacinaLog` version 2. The
  host refuses each packaged Rust workflow and each native provider that an
  earlier release built.
  - To list the packages to build again, run
    `cloacinactl package list --needs-new-build` (each tenant's: add
    `--all-tenants`). Then follow the note "After a release that changes
    the plugin interface" below.
  - For a native provider, change the fidius dependencies to 0.6. Add the
    `async` feature to `fidius-core` when the provider has a task or trigger
    member. Then build the provider and the packages that bundle it again.
  - A WASM provider of the earlier contract (interface version 1) loads and
    runs with no change.
  - Python packages are not affected.
- **Rust 1.100 and the `wasm32-wasip3` target** (CLOACINA-T-1303,
  CLOACINA-T-1305). The compiler images of this release have both. If you
  build your own compiler image or CI image, install Rust 1.100 and run
  `rustup target add wasm32-wasip2 wasm32-wasip3`. WASI 0.3 support in
  wasmtime is not semver-stable: a later release can change the WASI 0.3
  interfaces that a `wasm32-wasip3` provider uses.
- **Database migration `109`** (CLOACINA-T-1307, Postgres and SQLite): the
  nullable column `trigger_cursor` on `schedules`. Each row that exists gets
  no cursor.
- **Database migration `110`** (CLOACINA-T-1372, Postgres): the table
  `tenant_settings` in `cloacina_global`, one row per tenant. A tenant with no
  row takes the defaults: dirty packages are accepted.
- **Database migration `112`** (CLOACINA-T-1401, Postgres and SQLite): it
  makes `reactor_checkpoints` where it is missing, and on Postgres drops the
  columns `checkpoint`, `checkpoint_version` and `checkpoint_at` of
  `reactor_assignments` where they exist. Only a database that ran a build of
  main between COLLIERY-I-0689 and CLOACINA-T-1379 has that shape; on any
  other database it changes nothing. A checkpoint in the dropped columns is
  not kept: the reactor starts with no checkpoint.
- **The tasks of one Rust package run at the same time** (CLOACINA-T-1310).
  Before the upgrade, check each package whose tasks share state in the
  process (a static, a file, a connection). Such a task can now run beside
  another task of its package.
- **During the roll, a Python trigger on a server can get no cursor**
  (CLOACINA-T-1309). An agent of the earlier release does not give the
  cursor to the trigger and returns none; the server keeps the stored value.
  A Rust package of interface 9 does not go to such an agent. Roll the
  agents after the server, as the upgrade order says.

- **Server chart: the Services select the new server label**
  (CLOACINA-T-1285). The server Deployment's own `selector` does not change,
  so `helm upgrade` works. The Services change at once, and the server pods
  of the last release lack `app.kubernetes.io/component: server`: the API
  Service has no endpoints until the first new server pod is ready. Plan a
  short API outage, as for a restart of a single replica. Once a new server
  writes the agents' NetworkPolicy from `CLOACINA_SERVER_POD_SELECTOR`, it
  allows the new server pods only.
- **Each task code fingerprint changes once, and so each workflow version**
  (CLOACINA-T-1211). The `#[task]` fingerprint is now the first 8 bytes of
  SHA-256 of a defined input (the reference page "Code Fingerprinting" names
  it), so a new Rust release gives the same value. Before, it used
  `DefaultHasher`, and the body and the return type were not in the hash: a
  change of the body left the fingerprint as it was. The workflow version and
  the `#[workflow]` fingerprint also move from `DefaultHasher` to SHA-256 of
  a defined input with the same encoding (CLOACINA-T-1260), and the version
  now also covers the package name and each task's trigger rules. A workflow
  built with this release reports a new version, and its executions record
  that version; the executions before keep the old one. Both changes are in
  one release, so each version changes one time.
- **A badly formed `CLOACINA_OIDC_MAP` rule stops the server at start**
  (CLOACINA-T-1231). Before, the server skipped it and its identities got no
  membership. A rule needs `<group|domain|sub>:<name>=<tenant>:<role>`; the
  error quotes each rule that does not have this shape. Check the map before
  the upgrade.
- **An agent you start by hand with `--api-key` stops at start**
  (CLOACINA-T-1256). Move the key to the environment
  (`CLOACINA_API_KEY=<key> cloacina-agent --server ...`; in a compose file,
  `environment: { CLOACINA_API_KEY: ... }`), or to a file named with
  `--api-key-file`. Before the upgrade, check each script, compose file and
  unit file that starts `cloacina-agent`.
- **Every Kubernetes agent pod rolls once, and the server needs two pod
  verbs** (CLOACINA-T-1145). The actuator now starts each agent with
  `CLOACINA_AGENT_ID` set to its pod's name, so the pod template of every
  pool changes on the first reconcile after the upgrade; the agents drain
  and restart. The server's ClusterRole needs `list` and `patch` on `pods`;
  the chart renders them. Without them a pool with a busy agent keeps its
  pods, and a pool with no busy agent scales down as before.
- **Database migrations 051 to 079.** The server applies them at start:
  `051`, `052`, `053`, `054`, `055`, `056`, `057`, `058`, `059`, `060`,
  `061`, `062`, `063`, `064`, `065`, `066`, `067`, `068`, `069`, `070`,
  `073`, `074`, `075`, `076`, `077`, `078`, `079` (Postgres and SQLite) and
  `071`, `072` (Postgres only). Back up the database before the upgrade; there
  is no downgrade,
  restore the backup to go back.
- **Database migration `089`** (CLOACINA-T-1166, Postgres and SQLite): the
  check of `task_executions.status` takes `Cancelled`. On Postgres it is
  replaced in place. On SQLite the table is built again with its rows, and the
  rows that point to it stay; the time it takes grows with the number of task
  rows. The down migration makes each `Cancelled` task `Skipped`.
- **Database migration `108`** (CLOACINA-T-1224, Postgres and SQLite): the
  column `source` (`package` or `api`) on `reactor_trigger_subscriptions`. Each
  row that exists gets `api`, so the reconciler does not change it.
- **Database migration `077`** (CLOACINA-T-1085, Postgres and SQLite): two
  nullable columns on `workflow_packages`, `interface_checked_for` and
  `needs_new_build`.
- **Database migration `087`** (CLOACINA-T-1173, Postgres and SQLite): no
  schema change. Package rows that are superseded and `pending` get the build
  status `skipped`, with "superseded by a newer version before it was built"
  in `build_error`. A client that lists versions sees a build status it may
  not know; `build_status` is a string.
- **Database migration `086`** (CLOACINA-T-1172, Postgres and SQLite): a new
  table `fleet_agent_keys`, the agents' one-time public secret keys. The
  server moves it to `cloacina_global` at start, with the other global
  tables. The server no longer holds the keys in memory, so the pools of the
  agents start empty after the upgrade: each agent's next heartbeat asks it
  for a full pool, and until then a task that binds a secret waits
  (`secret_keys`). An agent of the previous minor tops up only to its own
  count of 32 keys, so after the server restarts it posts no keys until it
  registers again: roll the agents after the server, as the upgrade order
  says. Until an agent restarts, its tasks that bind a secret wait; before,
  they failed.
- **After a release that changes the plugin interface: change the pin,
  publish again** (CLOACINA-T-1085). This release changes the plugin
  interface from 7 (0.12) to 9. A Rust package built for the old interface
  does not run on the new agents. The compiler rebuilds each such package once from its kept source;
  a package whose pins allow the new minor runs with no publish. A package
  that pins the old minor (`cloacina = "0.12"`, or its `Cargo.lock`) is
  marked as needing a new publish: change the `cloacina` pin in its
  `Cargo.toml` to the new minor, update `Cargo.lock`, and publish again.
  `cloacinactl package list --needs-new-build` lists a tenant's marked
  packages, `--all-tenants` every tenant's (platform admin,
  `GET /v1/packages/needs-new-build`); the package list and detail carry
  `plugin_interface_version` and `needs_new_build`. A marked package stays
  in service: agents of the old release run it during the roll, and its tasks
  fail at once with the reason when the live agents of its pool all load
  another interface. Every Rust package of every tenant can be on the list
  after this upgrade. A library whose descriptor names another plugin
  interface is now refused at load, with both versions in the error; before,
  it was opened.
- **Upgrade order** (CLOACINA-T-1087, CLOACINA-T-1046): back up the
  database; scale the compilers to zero and pause package uploads; roll the
  server; start the compilers again; then the agents; then `cloacinactl` and
  the SDKs. A compiler of the previous minor during the roll is not covered.
- **Stored secrets are rewritten bound to their tenant and name at the first
  start** (CLOACINA-T-1071). With `CLOACINA_SECRET_KEK` set, the new server
  rewrites the secrets of `public` and of each tenant schema once, one
  transaction per schema, under the migration lock. A replica of the previous
  version cannot read a rewritten secret: scale the old replicas to zero
  before the new one starts. The previous version cannot read rewritten
  secrets after a rollback: restore the backup, or create the secrets again.
  An embedded program that stores secrets with `SecretStore` calls
  `SecretStore::bind_stored_rows(org_id, kek)` once for each `org_id` before
  it reads them. During a roll, an old replica can write a new or rotated
  secret in the old form; a new server reads it after its next start rewrites
  it, and a rotate on an old replica after the rewrite of its tenant fails. A
  schema whose data key does not unwrap under the KEK, and a secret row that
  does not decrypt, stay as they are, with a warning at start that names the
  tenant. A database error during the rewrite stops the start and names each
  schema; the schemas already rewritten stay rewritten.
- **Database migration `060`: one cron schedule for each workflow, cron
  expression and timezone.** The migration adds a unique index; named
  instances are not in it. Where a schema holds the same schedule more than
  once, the migration keeps the row with the latest `last_run_at`, moves the
  `schedule_executions` of the other rows to it (one record for each fire
  time), and deletes the other rows. Run history (`workflow_executions`) does
  not change.
- **The bootstrap key runs when no live platform admin key exists**
  (CLOACINA-T-1065), even when tenant keys exist. Rotate the bootstrap key
  with `cloacinactl key create <name> --platform-admin`, revoke the old key,
  then drop `CLOACINA_BOOTSTRAP_KEY` (chart: `apiKeySecretRef`) or give it a
  new value. A value that was used before fails the start. The last live
  platform admin key cannot be revoked (`409`).
- **From 0.12, active packages:** migration 052 makes the active version of
  a package the newest that is not superseded and whose build succeeded.
  The servers of 0.12 read it as the newest that is not superseded; with no
  uploads during the roll the two read the same version.
- **Python polling accumulators poll on agents** (CLOACINA-T-1156,
  COLLIERY-I-0689). A server without single trust no longer refuses a Python
  package for a polling accumulator: the accumulator runs with its reactor
  in a worker on an agent of the tenant, and the worker calls the poll
  function. A package the previous release refused for its polling
  accumulator stays refused until a new version is uploaded.
- **Chart: `/metrics` moves off the API port** (CLOACINA-T-1025,
  CLOACINA-T-1032). `metrics.enabled` is `true` by default: the server serves
  `/metrics` on `metrics.port` (9090) through the Service
  `<fullname>-metrics`, and the API port answers 404 for it. Scrape the
  metrics Service, and add your Prometheus pods to
  `metrics.networkPolicy.from`: until then the NetworkPolicy refuses the
  scrape. `metrics.enabled=false` keeps `/metrics` on the API port.
  With `serviceMonitor.enabled=true`, the upgrade moves the `ServiceMonitor`
  to the metrics Service. An image of 0.12.0 or older has no
  `--metrics-bind`: with it, set `metrics.enabled=false`.
- **Chart: say where tenant tasks run** (CLOACINA-T-1075). Before, a chart
  install ran each task in the server process. `helm upgrade` with the old
  values fails at render until you set one of `server.singleTrust=true`
  (tasks stay in the server, nothing else changes), `fleet.actuator=kubernetes`
  or `fleet.externalAgents=true`. To move tasks to agents, upgrade the
  compiler first: the server loads a package only from the metadata document
  that its compiler stored, and the compiler describes the earlier packages
  itself. Until then the workflow detail gives `not_loaded_reason`. A
  package with a reactor needs a live agent of its tenant: the reactor runs
  on the agent. A package that the previous release refused for its
  poll trigger stays refused: publish a new version. With
  `CLOACINA_DEFAULT_EXECUTOR=default` in `server.extraEnv`, the server does
  not start without `server.singleTrust=true`.
- **Chart: closed network policies** (CLOACINA-T-1069). If your CNI enforces
  NetworkPolicy, and other pods reached the API port before, set these before
  the upgrade: `server.networkPolicy.from` (the ingress controller or
  gateway, agents of the `cloacina-agent` chart or that you run, tools),
  `compiler.networkPolicy.from` (a reader of the compiler's `/v1/status`) and
  `postgresql.networkPolicy.from` (other clients of the bundled PostgreSQL).
  Or set `server.networkPolicy.enabled=false` and
  `postgresql.networkPolicy.enabled=false` to keep the ports open. The
  policies do not change `kubectl port-forward`.
- **Tenant compilers connect with a build role** (CLOACINA-T-1063). A tenant compiler that an older
  server made holds the URL of the server. On Kubernetes, at the first tick
  with work, the server sets a build role password, writes the Secret and
  applies the Deployment with the annotation `cloacina.io/build-credential`,
  which replaces the pod. A build in progress stops, and the sweeper puts it
  back in the queue. On Docker, the server stops a compiler container without
  the label `cloacina.compiler-credential=build-role`; if there is work, a
  new one starts.

## [0.12.0] - 2026-10-13

### Changed

- **Rust 1.99 and edition 2024** (COLLIERY-I-0618): every crate has
  `rust-version = "1.99"` and edition 2024. A crate that depends on
  Cloacina needs Rust 1.99 or later.
- **Dependency upgrades** (COLLIERY-I-0618): unused dependencies removed,
  `cargo-machete` in pre-commit, lockfiles refreshed, and the major bumps
  (utoipa 6, schemars 1, opentelemetry 0.33, reqwest, tokio-tungstenite,
  deadpool, kube 4, k8s-openapi 0.28, the crypto crates). The providers fs
  and kafka are at 0.1.1.
- **pyo3 0.29** (CLOACINA-T-0966): pyo3 and pythonize 0.25 to 0.29.
- **croner 4** (CLOACINA-T-0964): croner 2 to 4. Fire times do not change:
  at the spring-forward DST gap a schedule still fires once, as with croner
  2, not twice as croner 4 alone would.
- bincode stays on 1.3: it is the plugin wire format and is in stored rows
  (CLOACINA-T-0965).
- The web UI uses Aurora (`colliery-io-aurora`) 0.6.1, with light and dark
  themes and a theme toggle (light / dark / system). Dialogs open at the end
  of `<body>`; focused inputs have a ring.
- The docs site moves from Hugo to Astro Starlight with the starlight-aurora
  theme v0.3.0 (CLOACINA-T-0951). Old addresses redirect to the new pages.
- The API reference is written by plissken: no private items, one `cloaca`
  page for the Python API, an overview at `reference/api/`. The pages are no
  longer in git: the docs workflow renders them with plissken 0.2.1 before
  each build, and `angreal docs build`, `serve` and `api` do the same locally
  (CLOACINA-T-0969).

### Removed

- The leftovers of the separate Nginx UI service: the Nginx config and
  entrypoint, the `window.__CLOACINA_CONFIG__` hook, and
  `deploy/docker/server.Dockerfile` (a server image without the UI, unused by
  CI) (CLOACINA-T-0950).

### Fixed

- Python workflow import no longer hangs on Linux under pyo3 0.29: the
  loader reads `sys.modules` and `sys.path` directly instead of looping on an
  iterator error while it holds the GIL (CLOACINA-T-0966).
- The HTTP API docs: `POST .../triggers/{name}/fire` fans out to the
  trigger's `on =` workflow and its subscribers; the stale caveat is gone and
  the 400 for an event that fails the declared schema is listed
  (CLOACINA-T-0947).
- The ui-e2e test lane drops the tenant roles on reset, fails on a failed
  tenant create, and packs a computation graph so the graph specs run
  (CLOACINA-T-0937, CLOACINA-T-0939).
- ruff 0.17 findings across the Python code (CLOACINA-T-0956).

## [0.11.1] - 2026-09-05

### Changed

- **Dependency pass** (CLOACI-T-0942): pruned 21 unused dependencies across
  seven core crates and vendored the two trivially-replaceable ones — the
  `dirs` crate (a home-directory lookup) leaves the dependency tree entirely,
  and the embedded UI's asset content types are a local extension match
  instead of `mime_guess`. One duplicate crate version (bzip2) eliminated.
- **Docs reflect 0.11 reality** (CLOACI-T-0940): the TypeScript SDK pages
  document the in-repo build (the package was never published to npm); the
  web-UI tutorial and all nine doc-site screenshots now show the shipped
  Leptos UI (dual detail views, trigger sections, availability semantics,
  correct :8080 embedded origin); the HTTP API reference gains the
  `last_poll_at` field, the named workflow-instance endpoints, the corrected
  `items` list envelope, and a caveat for the `on =`-schedule manual-fire
  limitation (CLOACI-T-0929). Version pins in docs are now swept by the
  release bump (106 lockstep touchpoints).

### Fixed

- **Web UI health tiles connect** (CLOACI-T-0941): since the Leptos port the
  warm ops-metrics WebSocket spawned dueling subscribers that closed each
  other's sockets every ~2 seconds, so the Overview service-health row showed
  "connecting…" forever. The subscriber is now keyed on connection identity
  and superseded loops actually terminate; the first snapshot lands within 5s.
- **`charts/cloacina-ui` retired**: the chart was still published each release
  but deployed a container image that no longer exists (the standalone UI was
  retired in CLOACI-I-0130 — the UI ships embedded in `cloacina-server`).
  Deploy the server chart; the UI is at the server origin.
- The `angreal ui up` banner and docs no longer point at the retired
  standalone UI port (:8082); the embedded UI serves at the server origin.

## [0.11.0] - 2026-08-30

### Added

- **The web UI is now Rust end-to-end** (CLOACI-I-0141) — the control plane
  is a Leptos/WASM app built on the Aurora Dark design pack
  (`colliery-io-aurora`), replacing the React SPA at strict parity (all 18
  routes; the full Playwright e2e corpus passes against it). The UI consumes
  the same contract-tested `cloacina-client` SDK as the CLI — which now
  compiles for wasm32 with a browser WebSocket transport — so client drift
  can no longer split the UI from the SDKs. Served exactly as before
  (rust-embed, same origin, same URLs); live sessions survive the swap.
- **Reactive-layer high availability** (CLOACI-T-0851 / ADR A-0012) — reactors
  and their accumulator state survive replica loss on a multi-replica server.
  Each reactor has exactly one owner, claimed via Postgres session-level
  advisory locks (one ownership session holding N locks); a self-check watchdog
  detects lock loss and halts the unowned copy, and surviving replicas claim
  and respawn orphaned reactors, restoring accumulator state windows from the
  durable store. Event injection stays on the hot path: each owner publishes
  its pod address and a non-owner replica answers an inject with a 307 redirect
  to the owner (a durable outbox catches only the mid-takeover gap). The Helm
  chart gains `reactorAffinity`; migration 050 adds `reactor_owner_addresses`.
  Proven live on a 2-replica k3s cluster: kill the owner, the survivor takes
  over, republishes, and a 3-of-8 state window comes back intact.
- **Named workflow instances on the server** (CLOACI-T-0894 / T-0927) —
  register named, param-bound, cron-scheduled instances of a packaged workflow
  over HTTP (`/v1/tenants/{t}/workflows/{name}/instances`), with the instance
  surface proven against a live stack (which also surfaced and fixed two
  routing/notify bugs).
- **`defer_until` for packaged tasks** (CLOACI-T-0897) — deferral now crosses
  the plugin FFI boundary, so packaged workflows can park a task until a
  wall-clock instant, not just embedded ones.
- **Provider release waves** (CLOACI-T-0871 / T-0872) — first-party providers
  (`cloacina-provider-kafka`, `cloacina-provider-fs`) moved out of examples
  into `providers/` in ship form, with certify harnesses, a wave release
  workflow, a PR guard, and a published compat table. Inaugural wave
  2026.08 shipped.
- **Python cron scaffold** (CLOACI-T-0913) — `cloacinactl package new` can
  scaffold a Python package with a cron trigger wired.
- **The packaged example standard is now written down** (CLOACI-T-0886,
  CONTRIBUTING.md) — placement, `package.toml`-keyed auto-discovery into the
  demos harness + CI matrix, version-deps-never-path-deps, the canonical
  README shape, and the enforcement contract: every documented command runs
  in CI.
- **Constructor grants demo in CI** (CLOACI-T-0892) — `fs-grant-demo` (the
  provider lifecycle + default-closed capability grants, including the
  denied-without-grant case) joined the demos surface and the CI examples
  matrix; the remaining constructor-contract dirs are inventoried as
  provider crates / fixtures with reasons.

### Changed (breaking)

- **Building the server UI no longer involves Node** (CLOACI-I-0141):
  `embedded-ui` builds run `trunk` against the Leptos crate in `ui/` —
  install `trunk` and the `wasm32-unknown-unknown` target. npm/vite are gone
  from every server build path (node remains only for the TypeScript SDK and
  the Playwright test tooling).
- **Python `@cloaca.task` retry kwargs now validate** (CLOACI-T-0930):
  unrecognized `retry_backoff` / `retry_condition` strings raise `ValueError`
  naming the accepted values, instead of silently defaulting to `fixed` /
  `all`. A workflow that previously passed a typo (e.g.
  `retry_backoff="exponentail"`) was already misconfigured — it ran with Fixed
  backoff regardless of intent; it now fails at decoration time with a message
  that names the fix. Accepted values are unchanged: `fixed`/`linear`/
  `exponential` and `never`/`transient`/`all`.

### Fixed

- **Packaged/Python accumulator state windows were write-only** (found by the
  T-0851 e2e): state windows whose events were `serde_json::Value` persisted
  but could never be restored (bincode cannot deserialize `Value`). Buffers
  now persist as JSON with a legacy-bincode read fallback; a pinning test
  keeps the failure mode documented. Every packaged/Python state accumulator
  window had been silently unrecoverable since the feature shipped.
- **`trigger fire` now fires `#[trigger(on = ...)]` workflows**
  (CLOACI-T-0929): the route only consulted registry subscribers and 404'd
  the schedules-table shape; it now unions both. The packaged-triggers
  example's "Operate it" verb works as documented and is asserted in CI.
- **The cron backstop could never elapse** (CLOACI-T-0928): the unified
  scheduler rebuilt its backstop sleep every loop iteration, so the 1s
  trigger tick always won and a cron row written without a notification
  (e.g. by a replica that died before firing) sat due forever. The sleep now
  persists across iterations; a regression test proves a DAL-written,
  unnotified row fires via the backstop on both backends.
- **`execution events` was completely broken** (CLOACI-T-0893) and is now
  asserted on every demo lane.
- **Execution-core crash edges** (CLOACI-T-0914): unsweepable claim window,
  recovery cap, fail-closed claims, outbox removal ordering, cron
  duplicate-fires.
- **Computation-graph runtime defects** (CLOACI-T-0915): CEL tenant stub,
  reactor state restore, lock-free supervisor backoff.
- **Server HA truthfulness** (CLOACI-T-0916): WebSocket tickets and the agent
  roster are DB-backed (multi-replica correct); `/ready` is platform-scoped.
- **Tenant isolation hardening**: process-global registries keyed by tenant,
  not bare name (CLOACI-T-0921, T-0924); provider resolution scoped per load
  instead of a process-global path (T-0925); tenant connection strings derived
  from the admin endpoint (T-0888).
- **Cron recovery attempt cap persisted + CAS'd** (CLOACI-T-0926) — the cap
  survives restarts and concurrent recoverers can't double-fire.
- **CEL predicate errors hold the watermark** (CLOACI-T-0922) so an erroring
  predicate can't silently skip events; predicates lint at subscribe time.
- **Auth hardening** (CLOACI-T-0923): OIDC session refresh, login throttling,
  and a username-enumeration timing oracle closed.
- **Python runtime robustness** (CLOACI-T-0919): hung imports are
  interruptible, a wedged runtime surfaces on `/ready`, and the workflow
  context stack is thread-local.
- **Contract-crate convergence** (CLOACI-T-0920) and an explicit native trust
  cliff at the call site.
- **`import cloaca` unbroken locally** (CLOACI-T-0882) — the RetryPolicy value
  objects are wired through the shared authoring registration.
- **glibc getenv/setenv segfault race killed** (CLOACI-T-0910) —
  `gssencmode=disable` plus env-mutation hygiene.
- **Docs corpus verified against code** (CLOACI-T-0911 / T-0912) — every page
  of the docs overhauled and drift fixed (image org, scaffold claims, inert
  sqlite URLs, retired compose).
- CI verification-lattice holes closed (CLOACI-T-0917); the constructor test
  suite now runs nightly. Installer convergence and compiler `env_clear`
  (CLOACI-T-0918). The Python SDK generator is pinned in CI (CLOACI-T-0899).

### Investigated

- **Typed constructor FFI rejected with evidence** (CLOACI-T-0931): converting
  the constructor loader's four JSON-String bridges to typed fidius calls is
  infeasible on the wasm component path — user types in a `plugin_interface`
  signature require per-crate `build.rs` WIT generation that cannot see
  macro-emitted traits or cross-crate wire types (fidius 0.5.5–0.5.8). The
  String wire is load-bearing; unlock conditions are recorded in the ticket.

## [0.10.0] - 2026-07-28

### Added

- **First-party Kafka event-source provider** (CLOACI-I-0139) — `cloacina-provider-kafka`, the flagship of the new **native provider** path: providers can now ship as native (non-WASM) per-architecture artifacts (`provider.json` with `runtime = "native"`, packaged via `cloacinactl constructor package --native`, opt-in with `features = ["native"]`), with artifacts for multiple architectures coexisting per provider version. Includes stream-accumulator wiring proven end-to-end against a real broker. Kafka support lives entirely in the provider — not in cloacina core. The provider crate ships in-repo in this release; crates.io publication of first-party providers follows on its own independent cadence (ADR A-0010, CLOACI-T-0871/0872).
- **Python runners are now safe to leak** (CLOACI-I-0140) — the `cloaca` module registers an `atexit` backstop that joins every live runner's runtime threads before interpreter finalization begins. Forgetting `runner.shutdown()` can no longer segfault interpreter teardown.
- **Secrets — encrypted named-field objects** (CLOACI-I-0133) — the encrypted sibling of parameters. A tenant-scoped `Secret` is a named object of named fields (`db_prod = { host, user, password }`), encrypted at rest under a per-tenant data key. A workflow declares required secrets (`#[workflow(secrets(...))]` / `@cloaca.workflow_secrets`) and reads them at run time via `context.secret(name)` / `secret_field(name, field)` (Rust **and** Python); an instance param binds one with the `{"$secret":"name"}` reference form. The resolved value **never** enters the durable `Context`, `schedules.params`, or the fires log (a leak test gates it). On the execution-agent fleet, secrets are delivered per-execution via RFC 9180 HPKE envelope wrap to a one-time agent key (true per-execution forward secrecy). Managed with `cloacinactl secret create/rotate/list/delete` and the embedded-UI Secrets view; the server reads its key encryption key from `CLOACINA_SECRET_KEK`. Authorization is by tenant scope. See [Secrets]({{< ref "/service/explanation/secrets" >}}).
- **Compiler build sandbox** (CLOACI-I-0105) — `cargo build` runs attacker-controlled `build.rs` / proc-macros, so each build now runs under a fail-closed isolation ladder selected by `CLOACINA_COMPILER_SANDBOX = required|preferred|off`: bubblewrap namespaces (no network, cleared env, RO toolchain) or a landlock fallback. `required` refuses to boot when it can't sandbox. Templated into the Helm chart (`compiler.enabled`, `seccompProfile: Unconfined`). See [Compiler Build Sandbox]({{< ref "/service/compiler-sandbox" >}}).
- **Embedded web UI** (CLOACI-I-0130) — a single `cloacina-server` binary now serves the engine, API, and the web UI (the `embedded-ui` feature; SPA embedded via `rust-embed`, same-origin by default). One container, no separate UI service.
- **Constructors — reusable polyglot configured-instance factories** (CLOACI-I-0132) — author a WASM operator (task / trigger / accumulator / reactor) once, distribute it as a signed, independently-versioned **provider package** (rides Cargo's dependency model, ADR A-0010/A-0011), and instantiate it with bound config via `constructor!(from = "name@version", …)` (Rust and Python, embedded and packaged, including on the fleet). Capabilities/egress are tenant-granted at construction time, default-closed (ADR A-0009).
- **Parameterized workflow instances** (CLOACI-I-0116) — register named, scheduled, param-bound instances of a workflow; the instance's declared params are snapshot at registration (immutable) and merged into each fire's context (reserved scheduler keys win).
- **Computation graphs on the execution-agent fleet** (CLOACI-T-0722 / T-0841) — a whole-graph firing can dispatch to the fleet (Rust and Python), not just run in-process.
- **Graph operational instrumentation & health API** (CLOACI-I-0117 / I-0131) — accumulator buffer/fill + events-rate, reactor fires log + per-minute cadence, surfaced in the health API and the graph view.
- **Kubernetes-first execution-agent fleet** (CLOACI-I-0127) — UI-driven agent/tenant assignment, a pluggable `FleetActuator` (K8s + Docker), per-tenant autoscaling within limits, and K8s production-hardening (agent pod securityContext/probes, per-tenant NetworkPolicy, server PDB + anti-affinity).

### Changed (breaking)

- **Authoring-surface minimization** (CLOACI-I-0125) — a Rust package is now a 4-dependency shell (`cloacina-workflow` + `cloacina-workflow-plugin` + serde) with `cloacina_workflow_plugin::package!()`; the compiler injects the cdylib crate-type + `packaged` feature. **No more `build.rs`, `[lib] crate-type`, `[features]`, or `cloacina-build` in a package.** `package.toml` is minimized (name + version + `workflow_name`; the rest is defaulted/inferred). **Migration:** re-scaffold with `cloacinactl package new` or delete the retired ceremony.
- **`ReactionMode` / `ReactionCriteria` collapsed** (CLOACI-T-0740) — the two enums merged; `criteria = when_any` with no accumulator list now means "all declared". Reactor declarations built against the split enums must update.
- **Standalone Nginx UI container retired** (CLOACI-I-0130) — the web UI is served by the server (embedded). The separate `ui/Dockerfile` + `docker-compose.ui.yml` path is gone; deploy the embedded UI.

### Changed

- **Examples are packaged-first** (CLOACI-I-0138) — the examples suite now leads with the packaged path (package → upload → compile → reconcile → execute) as the gold adoption story, with Python peers for the gold-path examples and the package→execute pipeline exercised in CI. Embedded examples remain first-class.
- **One authoring registration for `cloaca`** (CLOACI-I-0137) — the pip wheel and the embedded server now build the `cloaca` module from a single `register_authoring()` contract, making wheel/server symbol drift structurally impossible.
- **DAL backend twins collapsed** (CLOACI-I-0135) — the duplicated postgres/sqlite DAL implementations merged onto one backend-agnostic path (`interact_on_backend!`); only genuinely divergent pairs remain.
- **Single source of version truth** (CLOACI-I-0134) — the whole workspace version now lives in the root `Cargo.toml` `[workspace.package]` + `[workspace.dependencies]` (crates inherit via `{ workspace = true }`); `angreal release bump <version>` sets every core touchpoint (Rust / npm / python / scaffold) from one input, and a `version-lockstep` pre-commit hook fails CI on any drift. Providers version independently (ADR A-0010).

### Fixed

- **Execution-path reliability under transient DB contention** (CLOACI-I-0140) — a long-standing intermittent instability class (workflow executions hanging forever, tasks that succeeded reporting `Failed`, and interpreter-teardown segfaults in the Python bindings) was root-caused: transient database contention (sqlite busy/locked, postgres deadlock/serialization) on execution-path writes was being silently dropped. Terminal task-state writes, retry scheduling, the workflow-scheduling entry, status reads, and the delivery sweeper's redelivery reset now retry transient errors and never silently drop a state transition — a task can no longer be left `Running` forever, a succeeding task can no longer be failed by a lost context write, and a transient lock can no longer defer an outbox redelivery by a sweep interval. The GIL-safe `py_block_on` bridge (CLOACI-I-0136) and the runner `atexit` backstop harden the Python side of the same story.
- Rust-cdylib accumulator kinds carried the wrong type in FFI metadata, and the accumulator macros were unusable from packaged crates (CLOACI-T-0896).
- Scaffold dependency pin (`cloacinactl package new`) tracked `cloacina-workflow = "0.7"`, three minors stale — generated packages couldn't resolve against the current toolchain. Now tracks the release (CLOACI-T-0869 / I-0134).
- Web UI displayed a hardcoded, drifted version (shell showed `v0.8.0` while the release was 0.9.0); the version is now injected from `package.json` at build time (CLOACI-I-0134).

## [0.9.0] - 2026-06-24

### Added

- **Server authentication & authorization model** (CLOACI-I-0118) — a complete identity + authorization layer for `cloacina-server`, **server-only** (the embedded library and daemon are untouched). It comprises:
  - **ABAC route-table authorization** — every `/v1/*` route is classified once at startup into a declarative `(method, path) → {scope, level}` table, and a small total matcher evaluates each authenticated request. The layer is **fail-closed**: a route absent from the table is denied, never allowed by default. This replaces the per-handler `can_access_tenant` / `can_write` / `can_admin` checks.
  - **Local accounts (self-managed, no IdP)** — username/password accounts a tenant-admin provisions under `/v1/tenants/{t}/accounts` (passwords hashed with argon2id, unique per `(tenant, username)`). `POST /v1/auth/local/login` mints a short-TTL, tenant-scoped bearer key.
  - **OIDC single sign-on** — configure an issuer with `CLOACINA_OIDC_*` and `/v1/auth/oidc/login` runs the authorization-code + PKCE flow (spec-compliant discovery, JWKS, ID-token validation via the `openidconnect` crate). A **god-owned allowlist** (`CLOACINA_OIDC_MAP`: group / email-domain / subject → tenant+role) maps the validated identity to tenant memberships; an unmapped identity is denied.
  - **Multi-tenant single sign-on** — one OIDC login resolves to the *set* of `{tenant, role}` memberships the allowlist grants, minting a scoped key per tenant; the web UI shows a tenant picker. The bearer key always stays scoped to one tenant — multi-tenancy is "hold N scoped keys + switch", never a multi-tenant subject.
  - **Session lifecycle** — minted keys carry a TTL and `issued_via` provenance. `POST /v1/auth/refresh` re-validates and re-mints (the UI refreshes silently before expiry); `POST /v1/auth/logout` revokes the key and forgets the server-side session.
  - **Web UI** — username/password and SSO sign-in on the connect screen, a tenant-admin account-management view, and the tenant switcher for multi-tenant operators. Controls are **role-gated**: write/admin actions (run, upload, pause, fire/inject, key + account management) are hidden for read-only keys, resolved via a new `GET /v1/auth/whoami`.
  - See [Security Model]({{< ref "/service/explanation/security-model" >}}), [Configure Local Accounts]({{< ref "/service/how-to/configure-local-accounts" >}}), and [Configure OIDC Single Sign-On]({{< ref "/service/how-to/configure-oidc-sso" >}}).
- **Declared, typed workflow inputs** (CLOACI-I-0128) — a `#[workflow(params(name: Type [= default], …))]` clause (and `@cloaca.workflow_params(...)` in Python) declares typed inputs; their JSON-Schema `InputSlot`s surface on `WorkflowDetail.declared_params` and are validated at execute time. See [Declare Workflow Inputs]({{< ref "/embed/how-to/declare-workflow-inputs" >}}).
- **Opinionated task documentation** (CLOACI-I-0126) — a `what:` / `why:` convention in `#[task]` doc-comments (and Python docstrings) is parsed by the compiler into the package manifest and surfaced on `WorkflowTaskNode`.
- **Workflow source retrieval** — `GET /v1/tenants/{t}/workflows/{name}/source` returns the retained package's source files (read-only, language-tagged, tenant-scoped). (CLOACI-T-0750)
- **Operator inject / fire surfaces** (CLOACI-I-0128) — manually drive graph surfaces with typed JSON: reactor `force_fire` / `fire_with` (`POST /v1/health/reactors/{name}/fire`), accumulator inject (`POST /v1/health/accumulators/{name}/inject`), and typed-slot discovery (`GET /v1/health/{reactors,accumulators}/{name}/interface`), plus `cloacinactl reactor fire/force-fire` and `accumulator inject`. Every manual fire/inject is audit-logged.
- **Manual trigger fire** — `POST /v1/tenants/{t}/triggers/{name}/fire` pushes a typed event and fans out to every subscribed workflow; `GET /v1/tenants/{t}/triggers/{name}/interface` returns the trigger's typed event surface — the *union of its subscribed workflows' declared params* (there is no per-trigger `params(...)` declaration). (CLOACI-T-0777)
- **Universal pause / resume** — pause and resume triggers and workflows; paused state is surfaced on summary/detail responses and excluded from all fire paths. (CLOACI-T-0749)
- **Multi-architecture execution-agent fleet** (CLOACI-T-0780) — a package can carry per-target cdylibs (`package_artifacts`), and dispatch hands each agent the artifact matching its `target_triple`, so heterogeneous fleets (e.g. aarch64 + x86) are supported. Interpreted (Python) packages run on any agent architecture.
- **Per-tenant operational metrics & build isolation** (CLOACI-T-0779) — the ops-metrics stream is tenant-scoped (each connected view sees its own tenant's build queue / reconciler / fleet / graph health), and per-tenant compilers isolate builds.
- **Aurora Dark web-UI redesign** (CLOACI-I-0129 / I-0131) — operational graph instrumentation, manual-intervention indicators on manual runs, and a graph-node code inspector.
- **SDK coverage gate** (CLOACI-T-0772) — all OpenAPI operations (fire / inject / pause / resume / interface / source, …) are reachable from the TypeScript, Rust, and Python clients.

### Changed (breaking)

- **Plugin ABI `CloacinaPlugin` v2 → v3** (CLOACI-I-0128) — adds the optional FFI method `get_input_interface`. Packages built against the old ABI still load (the host treats it as an empty interface), but **a package must be recompiled against 0.9.0 to declare params or expose typed interfaces**.
- **Authorization moved to the fail-closed ABAC route table** (CLOACI-I-0118), which **fixes a cross-tenant key-management leak**: the global `GET/POST/DELETE /v1/auth/keys` surface is now platform-scoped (god-only). A tenant-admin key can no longer enumerate or mint keys outside its tenant — it manages its own keys via `/v1/tenants/{t}/keys`. A tenant-scoped key calling the global surface now returns `403`. **Operator action:** if any tooling used a tenant key against the global `/auth/keys` surface, repoint it at the tenant-scoped surface.
- **Trigger fan-out is now a single named fan-out point** (CLOACI-T-0777 / T-0778) — a trigger fires *all* workflows subscribed via `#[workflow(triggers=[…])]`, across packages, on both manual and auto-poll firing (previously only the trigger's primary `on` workflow ran). Fan-out is resolved from registry workflow metadata, not the schedules table, so cross-package subscribers that were silently dropped now run. Secondary fan-out is best-effort (a secondary failure is logged, never fails the primary); cron schedules still bind exactly one workflow.
- **Workflows with declared params are validated at execute time** — a missing required param or a top-level type mismatch is rejected with `400 workflow_input_invalid` before the run starts. Workflows that declare no params keep free-form, unvalidated context (non-breaking for them).
- **Executing a paused workflow is refused** with `409 workflow_paused`.

### Security

- **Cross-tenant key-management leak fixed** (CLOACI-I-0118) — see *Changed (breaking)*.
- Local-account passwords are hashed with **argon2id**; OIDC refresh-token material (when present) is stored **server-side encrypted (AES-256-GCM)** and never returned to the browser; OIDC in-flight login state is **Postgres-backed** (multi-replica safe, no sticky sessions).

### Fixed

- **Tenant execution isolation** (CLOACI-T-0781 / T-0779) — tenant tasks are namespaced `tenant::pkg::wf::task` (previously hardcoded `public::…`), so they route to the tenant's own agents and fetch their cdylib from the tenant schema. Tenant runs previously hung.
- **PyO3 ↔ tokio GIL deadlock** (CLOACI-T-0622) — computation-graph invocation, `post_invocation`, `on_failure`, and `on_success` now run off the async worker via `spawn_blocking`, fixing the deadlock that hung scenario_30 / scenario_32.
- **Macros: typed terminal outputs restored** in the reactor computation-graph path (a T-0775 regression had pushed only the JSON copy, breaking in-process accumulator/reactor consumers that downcast to the concrete type); the task-embedded computation-graph match arm tolerates the new `GraphResult::Completed { outputs_json, .. }` field.
- **Web UI** — skipped DAG nodes render distinctly; trigger-gated task source displays correctly; the ops-metrics stream is an app-level warm connection (no cold-start "connecting…" flash on navigation).

### Migrations

- New Postgres-only auth tables (`api_keys` TTL/provenance columns, `oidc_sessions`, `local_accounts`, `oidc_login_flows`; migrations 032–035) and `package_artifacts` (Postgres 031 / SQLite 027) for multi-arch fleets, plus `schedules.paused` / `workflow_packages.paused` (Postgres 029 / SQLite 025). All applied automatically on server boot.

## [0.8.0] - 2026-06-18

> Backfilled — 0.8.0 shipped without a CHANGELOG entry. Headline items below; see the git history (`v0.7.0..v0.8.0`) for the full set.

### Added

- **Server SDKs** (CLOACI-I-0113) — a published OpenAPI contract plus generated Rust, Python, and TypeScript clients for the `cloacina-server` HTTP API.
- **Web UI control plane** (CLOACI-I-0117) — the operator web interface for the server (workflows, executions, triggers, graphs, keys), with subsequent UI-polish passes (task Gantt + runtime distributions, agent-fleet views, demo overhaul).
- **Packaged-workflow authoring DX** (CLOACI-I-0119) — ergonomics improvements for authoring and packaging workflows.
- **Timer-driven cron scheduling** (CLOACI-T-0743) — sleep-until-next-due scheduling with change-notify, replacing tight polling.
- **Python authoring parity** (CLOACI-T-0688) — state-accumulator and cron-trigger authoring in `cloaca`.

### Changed

- **Documentation overhaul** (CLOACI-I-0120) — audience-first restructure into two co-equal entry points (embedded library and server), a `/engine` primitives section, and dual-language tutorials.

### Fixed

- Closed SDK endpoint-coverage gaps blocking the release; migrated remaining `cloacinactl` list commands to the items-envelope response shape (CLOACI-T-0681).

## [0.7.0] - 2026-06-09

### Added

- **Execution-agent fleet** (CLOACI-I-0114 / CLOACI-I-0115) — a horizontally scalable, database-less execution tier. Remote `cloacina-agent` workers pull ready work from the server, run it, and report results back over HTTP, so task execution scales out independently of the scheduler and without granting workers direct database access. Ships with a `cloacina-agent` Helm chart (server + compiler + N agents), in-flight reclaim on agent loss, and a fleet soak harness (roster/outbox/drift). See [Execution-Agent Fleet](https://cloacina.colliery.io/platform/explanation/execution-agent-fleet/) and [Deploy an Execution-Agent Fleet](https://cloacina.colliery.io/platform/how-to-guides/deploy-an-execution-agent-fleet/).
- **Server-level default executor** (CLOACI-T-0640) — execution topology is now a single deployment knob (Airflow `[core] executor` style). The preferred surface is `[server].default_executor` in `~/.cloacina/config.toml`; override it ad-hoc with `--default-executor` or the `CLOACINA_DEFAULT_EXECUTOR` env var (precedence: explicit CLI/env > `config.toml` > built-in `default`). Set it to `fleet` to route all work to the execution-agent fleet. The configured key is **hard-matched** against the registered executors at startup — an unknown key fails fast with an error listing the valid keys, never a silent fallback.

### Security

- **`cloacina-compiler` Phase 1 hardening** (CLOACI-I-0104) — bounded-cost mitigations for malicious `build.rs` source. `cargo build` now runs with `--frozen --offline` by default against an operator-curated `CARGO_HOME` (`--vendor-dir` / `CLOACINA_COMPILER_VENDOR_DIR`); packages whose deps aren't vendored fail fast with a structured rejection naming the missing crates. Builds are bounded by a wall-clock timeout (`--build-timeout-s`, default 600s) — overruns are SIGKILL'd and reclaimed by the existing stale-build sweeper. On Linux, four kernel-enforced rlimits are applied to the cargo subprocess via `setrlimit` in a `pre_exec` hook: CPU-seconds (tracks `--build-timeout-s`), virtual address space (`--build-rlimit-mem`, default `4G`, accepts `K`/`M`/`G` suffixes), open file descriptors (`--build-rlimit-files`, default 1024), and user processes (`--build-rlimit-procs`, default 256). Every build emits a `compiler.build.started` and `compiler.build.finished` structured audit event via `tracing`, including build-claim id, `Cargo.toml` / `Cargo.lock` SHA-256, outcome, cargo exit code/signal, wall-clock duration, and a process-wide `compiler_instance_id`. See [Run cloacina-compiler in Production](https://cloacina.colliery.io/platform/how-to-guides/running-the-compiler/) for the deployment runbook. Phase 2 (CLOACI-I-0105) adds a bubblewrap + landlock sandbox.

  **Operator action required** for existing deployments:

  - Run `cargo vendor` against your known-good source tree and point `--vendor-dir` at the result, or pre-populate `~/.cargo` on the compiler host with the deps your authors submit. Packages that previously succeeded by fetching deps online will now fail until vendored.
  - Verify the compiler runs under an unprivileged UID with a database role limited to `workflow_packages` (`SELECT`/`UPDATE`) — a shared admin DB role would be a privilege-escalation path for any malicious `build.rs`.
  - Tune `--build-rlimit-mem` if your release builds peak above 4 GiB (large generic-heavy crates can).

### Changed (breaking)

- **Computation graphs and reactors are now declared separately** (CLOACI-I-0101) — the bundled `#[computation_graph(react = when_any(...), graph = { ... })]` form is removed. A reactor is now its own top-level primitive declared with `#[reactor(...)]`, and computation graphs reference it by string name via `trigger = reactor("name")`. Trigger-less graphs (no `trigger =` clause) are first-class and can be invoked from a workflow task with `#[task(invokes = computation_graph("name"))]`. Multiple computation graphs may now subscribe to the same reactor. Python mirrors the split: `@cloaca.reactor(...)` declares the reactor class; `ComputationGraphBuilder(..., reactor=ReactorClass, ...)` binds the graph; `@cloaca.task(invokes=graph_builder)` wraps a trigger-less graph as a workflow task. No deprecation window; rewrite required.

  **Before (Rust):**

  ```rust
  #[cloacina_macros::computation_graph(
      react = when_any(orderbook),
      graph = { ingest(orderbook) -> output },
  )]
  pub mod pricing_pipeline { /* ... */ }
  ```

  **After (Rust):**

  ```rust
  #[cloacina_macros::reactor(
      name = "pricing_pipeline_reactor",
      accumulators = [orderbook],
      criteria = when_any(orderbook),
  )]
  pub struct PricingPipelineReactor;

  #[cloacina_macros::computation_graph(
      trigger = reactor("pricing_pipeline_reactor"),
      graph = { ingest(orderbook) -> output },
  )]
  pub mod pricing_pipeline { /* ... */ }
  ```

  **Before (Python):**

  ```python
  with cloaca.ComputationGraphBuilder(
      "pricing_pipeline",
      react={"mode": "when_any", "accumulators": ["orderbook"]},
      graph={...},
  ) as builder:
      ...
  ```

  **After (Python):**

  ```python
  @cloaca.reactor(
      name="pricing_pipeline_reactor",
      accumulators=["orderbook"],
      mode="when_any",
  )
  class PricingPipelineReactor:
      pass

  with cloaca.ComputationGraphBuilder(
      "pricing_pipeline",
      reactor=PricingPipelineReactor,
      graph={...},
  ) as builder:
      ...
  ```

  See [CLOACI-S-0011](https://github.com/colliery-io/cloacina/blob/main/.metis/specs/CLOACI-S-0011.md) for the primitive nomenclature and the [Computation Graph in a Workflow Task](https://cloacina.colliery.io/computation-graphs/how-to-guides/computation-graph-in-workflow/) how-to for the new embedded-CG pattern.

- **Glob-based task routing removed** (CLOACI-T-0640) — the per-task routing surface is gone. `Router`, `RoutingConfig`, and `RoutingRule` are removed from the public prelude (`cloacina::dispatcher`), and `cloacina-server` no longer accepts `--route` / `CLOACINA_FLEET_ROUTES`. The dispatcher now sends every task to the single configured default executor (see **Added → Server-level default executor**); choosing which node or compute a task lands on is an executor-internal concern, not a scheduler/dispatcher one. **Migration:** replace any `--route "**=fleet"` / `CLOACINA_FLEET_ROUTES` usage with `--default-executor fleet` (or `[server].default_executor = "fleet"`); library consumers that referenced `RoutingConfig`/`RoutingRule`/`Router` should remove them and configure the default executor via `DefaultRunnerConfig::default_executor`.

## [0.6.1] - 2026-05-09

### Fixed

- **Cron `schedule_executions` never marked complete → cron_recovery infinite loop** (CLOACI-T-0572) — `process_cron_schedule` created the audit row with `started_at` populated but never called `.complete()`. `cron_recovery::find_lost_executions` selects rows where `completed_at IS NULL` and `started_at < threshold`, so every successful firing was rescheduled on every recovery tick. Workloads with `cron_enable_recovery(true)` (the default) saw ~37x execution amplification (e.g. 906 firings in 6 hours instead of 24). Both the success and failure branches now call `schedule_execution().complete(audit_record_id, Utc::now())`, mirroring the existing trigger-failure pattern. Workaround for older versions: `.cron_enable_recovery(false)` on the runner config.

## [0.6.0] - 2026-05-07

### Added

- **Unified `cloacina::package!()` plugin shell** (CLOACI-I-0102) — single fidius plugin per cdylib emitted by one shell macro for any combination of declared primitives (tasks, workflows, reactors, triggers, computation graphs). Replaces per-macro plugin emission; primitives self-declare via `#[workflow]`, `#[reactor]`, `#[trigger]`, `#[computation_graph]` etc.
- **Trigger FFI bridge for packaged cdylibs** — workflow→trigger subscriptions cross the ABI; cron registration runs through the reconciler at load/unload, closing the gap where packaged cron triggers never fired under `cloacina-server`.
- **Trigger-less computation graphs over FFI** — packaged cdylibs can declare CGs that bind to externally-owned reactors (cross-package fan-out) and run through the unified pipeline.
- **Server-side opt-in signature verification** (CLOACI-I-0103) — `cloacina-server --require-signatures --verification-org-id <UUID>` (or `CLOACINA_VERIFICATION_ORG_ID` env) gates uploads against `package_signatures` matched to a trusted org. Misconfiguration is rejected at boot, not at first upload. Verified + rejected uploads emit structured audit events via `audit::log_package_load_*`. New ADR-0005 codifies the deployment-mode trust model: daemon = high-trust hobbyist, server = enterprise multi-tenant, server is Linux-only.
- **`org_id` column on `package_signatures`** (T-0566) — additive migrations on Postgres + SQLite, prerequisite for scoped signature trust.
- **Reverse-order package unload pipeline** (T-0554 Phase 2) — Python paths route through the unified pipeline; subscribers are unbound before owners are torn down.
- **fidius 0.2.0** across the workspace (T-0546) — adopts `#[optional(since)]` for ABI evolvability.

### Changed

- **Per-macro plugin emission stripped** (T-0549) — the unified shell macro is now the only path. In-tree packaged crates migrated.
- **Manifest cleanup** (T-0551) — `[[triggers]]` and `package_type` removed from `package.toml`. `#[serde(deny_unknown_fields)]` on `CloacinaMetadata` produces friendly migration hints.
- **Reconciler `load_package` precedence-pipeline restructure** (T-0554) — single canonical lifecycle for tasks, workflows, triggers, reactors, computation graphs.
- **Documentation sweep** — tutorials, how-tos, and reference brought in line with the unified package shell; CLI and HTTP API reference rewritten; post-I-0096 ctor references refreshed; I-0102 / pipeline / vtable docs authored.
- **Internal API surface narrowed** (T-0565) — selected `pub` → `pub(crate)` to reduce accidental cross-crate coupling.

### Fixed

- **Server signature verification at upload** (T-0557 Bug 2) — verifies via `package_signer` against the configured trusted org; structured 403 codes (`package_tampered`, `untrusted_signer`, `invalid_signature`, `signature_not_found`).
- **API key escalation guard** (T-0557 Bug 3) — non-admins can no longer create admin keys.
- **Workflow `build_status` accuracy** (T-0557 Bug 4) — package status now reflects compile outcome, not just upload acceptance.
- **Server tests + startup banner + banned-phrase scrubbing** (T-0557 Bugs 1, 6, 7).
- **Python TriggerResult API unified** (T-0557 Bug 5).
- **Reconciler reactor-unload arm + canonical method-index constants** (T-0564).
- **Build/test config drift** (T-0561) — workspace lints, feature flag flags, and angreal harness reorganization aligned.
- **Stale comments + dead daemon manifest plumbing** (T-0562) — runtime strings and code references brought current with closed work.

### Removed

- **Dead code uncovered by post-I-0102 audit** (T-0555, T-0556, T-0563) — orphan modules, dead branches in reconciler `load_package` and scheduler, dead back-compat shims, register_package_triggers shim, unused `PackageLoadView.tasks`, six `todo!()` placeholder signing tests (T-0569; multi-org SaaS scenarios are deferred per ADR-0005 — re-introduce when CLOACI-I-0106 ships).

### Migration notes

- **`package_signatures.org_id`** is added as a nullable column on both backends. Existing rows have `org_id IS NULL` and will not pass verification once `--require-signatures` is enabled — operators upgrading to the verification gate must re-sign packages with `org_id` populated.
- **`package_type` and `[[triggers]]` removed from manifest** — packages still using either fail to load with a friendly migration hint pointing at the unified macro shell.

## [0.5.1] - 2026-04-14

### Changed

- **Pipeline-to-workflow terminology migration** — complete rename across code, DB schema (Diesel migrations for Postgres + SQLite), DAL, models, error messages, metrics, and all tests. `pipeline_executions` table renamed to `workflow_executions`; all `pipeline_*` columns and fields renamed to `workflow_*`. `ExecutionEventType` variants renamed (`PipelineStarted` → `WorkflowStarted`, etc.) with backward-compatible `from_str` parsing.
- **Config builder returns Result** — `DefaultRunnerConfigBuilder::build()` now returns `Result<DefaultRunnerConfig, ConfigError>` with validation for `scheduler_poll_interval >= 10ms` and `cron_max_catchup_executions <= 1000`. Default `cron_max_catchup_executions` capped at 100.
- **Python runner DRY refactor** — 40% reduction in `runner.rs` via extracted `run_event_loop()`, `spawn_runtime()`, `send_and_recv()`, and dict conversion helpers. Fixed `with_schema()` double-construction bug.

### Added

- **Daemon health observability** — Unix domain socket (`daemon.sock`) serves JSON health on connect. Structured log pulse every 60s. `cloacinactl status` command for querying daemon health.
- **Claim ownership guard** — `mark_completed`/`mark_failed` now check `claimed_by` column before updating, preventing race conditions between concurrent runners.
- **TOML config validation** — `deny_unknown_fields` on `CloacinaConfig`, `DaemonSection`, `WatchSection` for early typo detection.

### Fixed

- Integration test `.build()` calls updated for `Result` return type.

## [0.5.0] - 2026-04-10

### Added

- **Computation Graph System** — reactive, event-driven data processing primitive alongside the existing workflow system:
  - `#[computation_graph]` proc macro with compile-time topology validation, cycle detection, and code generation
  - Accumulator trait and built-in types: passthrough, polling, batch, stream (Kafka), and state accumulators
  - Reactor with `WhenAny`/`WhenAll` reaction criteria and `Latest`/`Sequential` input strategies
  - Reactive Scheduler for spawning, supervising, and restarting accumulator/reactor task trees
  - Checkpoint-based crash recovery for accumulators and reactor input cache via DAL
  - Health state machines: `Starting` → `Warming` → `Live` → `Degraded` for both accumulators and reactors
  - Supervisor with exponential backoff (max 5 retries, 1-60s backoff, 60s success reset)
  - Reactor manual commands: `ForceFire`, `FireWith`, `Pause`, `Resume`, `GetState`
- **WebSocket integration** for computation graphs:
  - Accumulator endpoints for pushing events from external producers
  - Reactor endpoints for manual commands and state queries
  - Single-use ticket authentication (`POST /auth/ws-ticket`)
  - Per-endpoint authorization policies scoped to tenant
- **Computation graph packaging** for both Rust and Python:
  - `cdylib` shared library packages with FFI plugin interface via fidius
  - Python computation graph loading via `import_python_computation_graph`
  - Reconciler routing: detects `has_computation_graph()` and routes to reactive scheduler
  - `package.toml` metadata for graph declarations, accumulator config, and reaction mode
- **Kafka stream backend** — `StreamBackend` trait with `KafkaStreamBackend` implementation (KRaft mode, no ZooKeeper)
- **Python computation graph bindings** — `@node`, `@passthrough_accumulator`, `@stream_accumulator`, `@polling_accumulator`, `@batch_accumulator` decorators and `ComputationGraphBuilder`
- **Variable registry** — `CLOACINA_VAR_{NAME}` environment variable convention with `var()`, `var_or()`, and `resolve_template()` for runtime configuration
- **Routing graphs in soak tests** — market maker scenario with enum dispatch routing
- **7 new documentation pages** following Diataxis framework:
  - Tutorial: Python packaged triggers
  - Reference: package manifest schema
  - How-to guides: packaging Python workflows, custom task routing, migrating library to service mode, variable registry
  - Explanation: reactive scheduling architecture
- **REST health endpoints** for computation graphs: `/v1/health/accumulators`, `/v1/health/reactors`, `/v1/health/reactors/{name}`

### Changed

- Documentation site restructured by feature area (workflows, computation graphs, Python, platform)
- Reconciler now routes Python packages through workflow or computation graph paths based on package metadata

### Fixed

- Quick start guide referenced stale version number (0.1.0 → 0.5.0)
- Stale API references in examples and tutorials updated
- CI: shared build cache, libpq-dev installation, retry logic for flaky tutorial tests
- Release pipeline: Python wheel build restored, crate publish ordering fixed, macOS x86_64 wheel dropped

## [0.4.0] - 2026-03-15

Initial public release with workflow orchestration, cron scheduling, multi-tenancy, packaging, Python bindings, and HTTP API server.
