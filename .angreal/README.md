# Angreal task harness

All project automation — build, test, lint, demos, services, CI — lives under
this directory and is exposed through the `angreal` CLI. Run `angreal tree`
for the full command surface.

## Layout

```
.angreal/
├── task_project.py    # the one root task file: it imports each package below
├── harness/           # the shared library: no command, no `import angreal` on load
│   └── tests/         # its unit tests
├── test/              # `angreal test …`: unit, integration, macros, auth, coverage, …
│   ├── e2e/           # `angreal test e2e …`: each lane against a live server
│   ├── soak/          # `angreal test soak …`: each lane under a long load
│   └── bdd/           # `angreal test bdd …`: the behaviour suite on Kubernetes
│       └── suite/     # its checker: it runs on its own in the standing deployment
├── demos/             # `angreal demos …`: tutorials, features, matrix
├── lint/              # `angreal lint …`: fmt, clippy, credential-logging, workflows, all
├── ci/                # `angreal ci …`: fast, full
├── check/             # `angreal check …`: static cargo checks
├── docs/              # `angreal docs …`: the site, the generated pages, the text checks
├── helm/              # `angreal helm …`: lint, docs, test, fleet
├── performance/       # `angreal performance …`
├── providers/         # `angreal providers …`: the provider wave
├── release/           # `angreal release …`, and the version lockstep script
├── services/          # `angreal services …`: up, down, reset, clean, purge
├── build_times/       # `angreal build-times …`: the build times, here and in CI
├── ui/                # `angreal ui …`: the demo stack of the web UI
├── aws_emulator/      # `angreal aws-emulator …`
├── purge/             # `angreal purge`
├── files/             # compose files that a lane fills in
└── docker-compose.yaml  # the dev services
```

angreal loads each `task_*.py` at the root of `.angreal/` into one Python
namespace, so a name of one file replaces the same name of a second file. For
this reason `task_project.py` has imports only, and each command is in a
package.

## The shared library

A lane takes shared code from `harness/`, and never from a second lane.

| Module                         | Has                                                       |
| ------------------------------ | --------------------------------------------------------- |
| `paths`                        | the folders of the repository                             |
| `docker`                       | the dev services of `docker-compose.yaml`                 |
| `postgres`                     | a database for each run                                   |
| `processes`                    | start, stop, free ports, tails of logs                    |
| `waits`                        | wait for a condition or an HTTP answer                    |
| `api`, `metrics`, `fleet_api`  | requests to the server, and its `/metrics`                |
| `binaries`, `cargo`, `wheel`   | build the programs, run cargo, install the Python package |
| `cloacinactl`                  | run the CLI: profile, upload, build, run                  |
| `fixtures`                     | stage a package of `examples/fixtures`                    |
| `services`                     | start a server or a compiler                              |
| `signing`                      | make a key pair that signs a package                      |
| `fleet_stack`, `demo_stack`    | a server with agents; the compose stack of the demo       |
| `k3s`                          | a k3s cluster in Docker, its images and the chart         |
| `rust_tests`                   | which command runs each Rust test program                 |
| `scenarios`                    | run one Python scenario, with its known interpreter exits |
| `build_times`                  | tables from `cargo --timings` and from a CI run           |
| `shards`                       | divides the examples over the CI runners                  |
| `provider_guide`               | the provider crate that the author guide shows            |
| `steps`                        | a long lane as a list of named steps                      |
| `output`                       | headings                                                  |
| `structure`                    | the checks of the rules on this page                      |

The unit tests need the standard library only:

```sh
python3 -I .angreal/harness/tests/run.py
```

## Flag conventions

Consistency makes the harness easier to remember.

| Pattern            | Meaning                                                |
| ------------------ | ------------------------------------------------------ |
| `--skip-<thing>`   | Opt-out of an otherwise-default step                   |
| `--no-<thing>`     | Disable a feature (e.g. `--no-warnings`)               |
| `--<thing>`        | Opt-in flag (e.g. `--check`, `--html`)                 |
| `-v` / `--verbose` | Increase verbosity (reserved — use angreal's own `-v`) |
| `<FILTER>` (pos.)  | Optional substring filter for tests where it applies   |
| `--backend`        | `postgres` or `sqlite` on integration/tutorial tasks   |

Short flags (`-i`, `-c`) should be reserved for tasks where they are
genuinely common, and always come with a matching long form.

## Risk levels

Tasks that destroy state (remove docker volumes, wipe `target/`, scrub
artifacts) carry `tool=angreal.ToolDescription(..., risk_level="destructive")`
so AI agents and automation can gate on it.

Marked destructive:

- `purge`, `services purge` — wipes docker volumes, all `target/` dirs, Python venvs
- `services down`, `services clean`, `services reset` — stop the shared dev
  services; with a flag, or always (`clean`), remove their volumes
- `ui down`, `ui fleet-down` — stop the shared demo stack; with `--clean`, remove
  its volumes
- `test ui-e2e`      — can make the shared Dex container again
- `test bdd standing` — with `--down`, removes the standing cluster and its data
- each lane that removes the volumes of a compose project of its own: `test e2e
  compose`, `build-jobs`, `k8s-fleet` and `k8s-leader`, `test bdd publish` and
  `upgrade`, and `test soak k8s-fleet`

## The dev Postgres and its volume

Only `angreal services` (`down --volumes`, `reset --clean`, `clean`, `purge`)
and `angreal purge` remove the volumes of `docker-compose.yaml`. A test or a
demo never does.

A lane that needs Postgres makes a database of its own and drops it at the end,
after a failure too:

```python
from harness.postgres import run_database

with run_database("my-lane") as database:
    start_server(database.url)
```

So two runs at the same time do not share data, and the database `cloacina`
stays as it is. A run that is killed prints the name of its database first, and
the next run of the same lane drops it. A run starts the services that are
missing, and stops none: use `angreal services down`.

To keep a run off the dev Postgres, start a Postgres of your own and name it
with `CLOACINA_DEV_POSTGRES=HOST:PORT`. The superuser is `cloacina`, with the
password `cloacina`. Do this for tests that make many connections or roles while
a second session works on the machine:

```sh
docker run -d --name my-postgres -p 25432:5432 \
  -e POSTGRES_USER=cloacina -e POSTGRES_PASSWORD=cloacina \
  postgres:16 postgres -c max_connections=500
CLOACINA_DEV_POSTGRES=localhost:25432 angreal test integration --backend postgres
```

Two runs from one checkout share `target/` and the Python venv. For Python
scenarios in two runs at the same time, use two checkouts.

## Adding a lane

1. Make `test/e2e/<lane>.py` (or `test/soak/<lane>.py`) and import it in
   `test/__init__.py`.
2. Take the database from `harness.postgres.run_database`, and the server, the
   CLI and the waits from `harness/`. When a second lane needs a helper of the
   first, move the helper to `harness/` with a unit test.
3. Write a long lane as named steps. The set up is a context manager, and its
   exit is the tear down. A step that fails names itself, and the tear down
   runs after it:

   ```python
   @contextmanager
   def _lane():
       with run_database("my-lane") as database:
           server = start_server(...)
           try:
               yield MyLane(database, server)
           finally:
               stop_process(server)

   STEPS = (package_builds, workflow_runs)

   run_steps(_lane(), STEPS)
   ```

4. Add the lane to a workflow, and its files to the path filter of that
   workflow in `.github/workflows/ci.yml`. A lane that no workflow runs breaks
   unseen.

| Lane                                                    | Where it runs                             |
| ------------------------------------------------------- | ----------------------------------------- |
| `test e2e cli`, `ws`, `service-tutorial`, `compose`     | `cli-e2e.yml`: pull requests, nightly     |
| `test e2e fleet*`, `graph-runner*`                      | `fleet-e2e.yml`: pull requests, nightly   |
| `test e2e signed-publish`, `signed-revoke`              | `signing-e2e.yml`: pull requests, nightly |
| `test ui-e2e`, `test soak daemon`                       | `nightly.yml`                             |

## What CI checks

The job "Quick Checks" runs `python3 -I .angreal/harness/structure.py` and
both suites of unit tests (`harness/tests/run.py`,
`test/bdd/suite/tests/run.py`). `structure.py` fails when:

- a module imports a module that registers a command (`__init__.py`, `ci/` and
  each `all.py` may);
- a BDD step file imports a second step file;
- code outside `services/` and `purge/` removes the volume of the dev Postgres;
- a command that can remove a volume of a compose project, or make a shared
  container again, has no description for agents with the risk level
  `destructive`;
- a root task file has more than imports, or two root task files have one name
  in common.

The unit tests also fail when no task and no CI step runs a Rust test program
(`crates/<crate>/tests/`): name a new one in a lane or in a workflow.

## Adding a command

1. Put it in the package of its group. For a new group, make a package and import
   it in `task_project.py`.
2. Register it under its command group(s):

   ```python
   import angreal

   test = angreal.command_group(name="test", about="...")
   e2e  = angreal.command_group(name="e2e",  about="...")

   @test()
   @e2e()
   @angreal.command(name="new-thing", about="...", when_to_use=[...], when_not_to_use=[...])
   def new_thing():
       ...
   ```

   Decorator nearest `def` = innermost group. Stacked groups produce
   `angreal test e2e new-thing`.
3. If the task destroys state, pass
   `tool=angreal.ToolDescription("...", risk_level="destructive")`.
4. Verify with `angreal tree` and `angreal <your> --help`.
