---
title: "The Behaviour Suite"
description: "A standing deployment that runs real work without end, a checker that judges the system's promises against it, and how to add a chapter."
sidebar:
  order: 62
---

The behaviour suite is a Cloacina deployment that stays up and runs work without end. A checker compares the promises of the system with what the deployment really did. Unit and integration tests can pass on a behaviour that nobody ran end to end. Examples are a task longer than a minute, a publish during an active execution, and a full tenant. The suite tests these cases.

It has three parts:

| Part | What it is | Where |
|---|---|---|
| The promises | Sentences that a user relies on, in rows. Each row is a chapter. Each chapter is a Gherkin feature. | `features/<chapter>/` |
| The standing workload | Three tenants. Each tenant has its own agents, tasks on schedules, and a workflow that drives the server. | `examples/fixtures/standing-*`, `.angreal/test/bdd/` |
| The checker | A program outside the deployment. It reads the server's API and database, judges each promise on each pass, and writes the report. | `.angreal/test/bdd/suite/` |

## The promises

| Row | Promise |
|---|---|
| Publish | A team builds and publishes its own package with no restart. A bad build leaves the running version in service. A team can go back a version. |
| Run once | A task runs one time: a long task, a task with no free agent, a task whose result lands on another replica. |
| Schedules | A schedule fires on time while other work is slow. An execution knows its interval. A backlog drains in order at its limit. |
| Failure | An agent dies during a task, and the task finishes on another agent. The server restarts, and the executions continue. Postgres goes away for minutes, and nothing is lost or doubled beyond the stated rule. |
| Tenants | A key of one team does nothing in another. A task of one team cannot read the packages or secrets of another team. A package that a trusted key of its team signs loads. The server refuses a package that a key of another team signs. A pod outside the allowed set cannot reach the server API, the compiler or Postgres. The claims of the ADR on tenant code (the chapter `tenant_code`). |
| Capacity | Work waits when a tenant is full, and runs when capacity arrives. A task lands on an agent that fits it. |
| Operations | A failed execution raises an alert. The audit record shows who did what. The backlog and the lag are visible. The server removes old history when retention is set. |
| Upgrade | An operator upgrades the server during executions, and the executions finish. |

The table is `.angreal/test/bdd/suite/promises.py`. Each promise has an ID, for example `publish.bad_build`. The report lists each promise of the table, also the promises that no rule judges yet.

The suite does not remove a promise that fails. The promise stays in the suite as a **named gap**. A named gap is a scenario with the tag `@gap` and the code of the task that owns it, or a checker rule with `gap="…"`. So the suite lists what holds and what does not hold.

## The standing workload

There are three tenants: `team_a`, `team_b` and `team_c`. Each tenant has two agents, a compiler, its own keys and one secret. Each tenant runs the same packages:

| Package | Language | Schedule | What it does |
|---|---|---|---|
| `standing-rollup-rust` | Rust | every five minutes | A short data task. It writes the interval that it got back into its context. |
| `standing-extract-py` | Python | every five minutes, and a second schedule that runs each missed fire, one at a time | Three short tasks in a row. It writes its interval back. |
| `standing-archive-py` | Python | hourly | One task that holds for six minutes. |
| `standing-flaky-py` | Python | every five minutes | Its first task fails one time in each execution, and passes on a retry. At minutes 0 and 30, the execution fails permanently. |
| `standing-hold-py` | Python | none | Holds an agent for two minutes. A client starts it through the API. |
| `standing-driver-py` | Python | every five minutes | The self-driving workflow. |
| `standing-probe-py` | Python | four times an hour, started by the self-driving workflow | Reports what a task can reach of another tenant, of its own tenant's undeclared secret, and of its agent's key and token. Names, counts and status codes only. |

The self-driving workflow acts on the server that it runs on. It uses a write key of its own tenant, which it reads from a tenant secret. In an hourly cycle, it does these actions:

- It publishes new versions of two packages, `standing-target-py` and `standing-target-rust`. It carries their source.
- It publishes one Rust version with a build error.
- It goes back one version.
- It starts twelve holding executions at the same time. This is more than the agents of the tenant take.

On each execution, it also starts one execution by hand, and tries its key on another tenant. Four times an hour, it starts the probe (the chapter `tenants`). It writes each action, with its status code, into its context under `standing_driver_actions`. The checker reads that list.

Each task of the workload prints one line that starts with `STANDING_MARK` when its body starts. These lines count the real starts, without the records of the server. The JSON object after the mark names the workflow, the task and the execution. A scheduled execution has `schedule_id` and `scheduled_time`. An execution by hand has `run_once_tag`, a key of its context. The checker reads these lines from the output of the agent pods. It compares them with the attempts that the server recorded (the chapter `run_once`).

The server runs two replicas. So the result of a task can reach a replica that did not dispatch the task. The server counts each such result in `cloacina_fleet_results_stored_for_replica_total`, by tenant. With a kubeconfig, the checker reads the metrics of each ready server replica. It opens a `kubectl port-forward` of its own to each pod, and adds the values. The metrics forward of `--check` reaches only one replica (the chapter `run_once`).

The checker calculates the fire times of each schedule from its cron expression in the workload description (`.angreal/test/bdd/suite/cron.py`). It does not use the next fire time of the server. It compares these times with the fires that the server recorded (the chapter `schedules`).

The file `.angreal/test/bdd/suite/workload.py` describes the workload one time. It gives the tenants, the packages, the schedules, and the workflows that give evidence for each promise. The driver deploys from this file, and the checker judges from it.

## Check everything without a cluster

```bash
angreal test bdd standing --dry-run
angreal test bdd standing --self-test
```

`--dry-run` does these checks, and starts no container:

- It finds each chapter and parses each feature.
- It makes sure that each step matches exactly one definition.
- It loads the rules of the checker, and checks the workload description.
- It prints each promise, with the number of rules that judge it and the workflows that give it evidence.

`--self-test` runs the unit tests of the checker and of the workload fixtures. They need no server. You can also run these tests with the system Python:

```bash
python3 -I .angreal/test/bdd/suite/tests/run.py
```

## Bring the deployment up

The full run needs `docker`, `kubectl` and `helm` on the host. It builds the server, agent and compiler images. It starts a k3s cluster and a local registry in Docker, and leaves the cluster up.

```bash
angreal test bdd standing                  # bring up, deploy the workload, run its feature
angreal test bdd standing --skip-build     # use the images of an earlier run again
angreal test bdd standing --chart-actuator # the server makes the agents and the compilers
angreal test bdd standing --chapter all    # run the features of each chapter on the deployment
angreal test bdd standing --chapter publishing --only 3,5
angreal test bdd standing --down           # remove the cluster and everything in it
```

| Option | Meaning |
|---|---|
| `--chapter NAME` | The chapter whose features run. Default `standing`. `all` runs each chapter. |
| `--only N,N` | Run only these scenario numbers of the chapter. |
| `--server-replicas N` | The number of server replicas. Default 2. |
| `--skip-build` | Use the images that are there. Do not build them again. |
| `--tag TAG` | The image tag in the local registry. Default `bdd-standing`. |
| `--chart-actuator` | The Kubernetes actuator of the server makes the agents and the compilers. |
| `--down` | Remove the cluster and everything in it. |

The first call makes the cluster `cloacina-k8s-bdd-standing`. Later calls attach to it. The task installs the server with the Helm chart, with these settings:

- the fleet executor,
- two server replicas,
- a database that keeps its data when its pod restarts,
- a retention of two days for the execution history,
- an alert webhook that points to the alert receiver of the suite.

The alert receiver (`.angreal/test/bdd/suite/alerts.py`) runs on the agent image in the namespace of the deployment. It is the Deployment and Service `cloacina-bdd-alerts`, and it keeps each alert that it gets.

Then the task does these steps:

1. It makes the three tenants, with their agents, keys and compilers.
2. It publishes the packages of the workload with the key of each tenant.
3. It stores the secret of each tenant.
4. It makes the scheduled workflow instances.
5. It runs `features/standing/standing_workload.feature`.

Each step makes only what is missing. So you can run the task again on a deployment that is up.

Each feature run of a chapter writes `bdd-<chapter>-report.txt` at the root of the repository. The file shows each scenario with its outcome and the facts that it found. The summary line counts each outcome.

| Outcome | Meaning |
|---|---|
| pass | Each step held. |
| new failure | A step failed in a scenario with no `@gap` tag. The run fails. |
| known gap | A step failed in a scenario with the tag `@gap` and a task code (or `@unfiled`). The run does not fail. |
| unexpected pass | A scenario with the tag `@gap` passed. Maybe the gap is closed: check, then remove the tags. |
| cannot judge | A step raised `CannotJudge`: the case that the scenario needs is not there yet. The scenario stops. It is not a pass and not a failure, and the run does not fail. If a step failed before it, the scenario is a failure or a known gap. |

The retention scenario of the Operations chapter gives "cannot judge" until team A has run for longer than the retention period of two days. So it gives "cannot judge" before the third day of the deployment.

## Run the checker

```bash
angreal test bdd standing --check
```

This command forwards these parts of the standing deployment to localhost:

- the server,
- the database,
- the alert receiver, to port 18090,
- the metrics listener of one server replica, to port 19090.

Then it runs the checker until you stop it. The report is at `http://127.0.0.1:8377/`, and the JSON report is at `http://127.0.0.1:8377/report.json`. `--interval` sets the seconds between passes (default 60). `--port` sets the port of the report.

The checker is a separate program, and it runs against any deployment:

```bash
python3 -I .angreal/test/bdd/suite/check.py --config suite.json
```

```json
{
  "server": "http://192.0.2.10:8080",
  "database_url": "postgres://checker:PASSWORD@192.0.2.11:5432/cloacina",
  "keys": {"team_a": "KEY", "team_b": "KEY", "team_c": "KEY"},
  "kubeconfig": "/path/to/kubeconfig",
  "namespace": "cloacina-bdd-standing",
  "admin_keys": {"team_a": "KEY", "team_b": "KEY", "team_c": "KEY"},
  "agent_keys": {"team_a": "KEY", "team_b": "KEY", "team_c": "KEY"}
}
```

With `admin_keys` and `agent_keys`, the checker also tries the keys of each tenant on the routes of each other tenant, on each pass. This is the tenant wall of the chapter `tenants` (`.angreal/test/bdd/suite/tenant_wall.py`). `admin_keys` holds the `admin` key of each tenant. `agent_keys` holds an `agent` key of each tenant that no agent uses. `angreal test bdd standing` writes both into the settings of the checker.

The tenant wall does these calls:

- The read and admin keys go to the packages, package source, executions, secrets, keys and runs of the other tenants.
- The agent key goes to the heartbeat, the result, the register and the delivery stream of a live agent of each other tenant.
- The read key of each tenant opens a delivery stream of its own. On it, the key acks a row of each other tenant that has an ack already. The checker reads the refusal line of the server from the output of the server replicas.

Each refusal has a control: the same call with the key of the tenant, or the recent heartbeat of the agent itself. A refused call changes nothing. Each control also changes nothing: it is a list, a read, or a run of a workflow name that no tenant has. The snapshot keeps names, status codes and error codes only.

With `kubeconfig`, the checker also reads the output of the pods with `kubectl logs`. It reads the marks of the agent pods of each tenant, and lines of the server replicas in `namespace`. It keeps each line for three hours in `<out>/logs`. So the lines of a pod that a disturbance deleted stay in later passes. Without a kubeconfig, the rules that read the output of the pods cannot judge. `angreal test bdd standing --check` gives both values.

| Option | Meaning |
|---|---|
| `--config FILE` | A JSON file with `server`, `database_url` and `keys`. It holds keys, so give it owner-only access. |
| `--server URL`, `--keys FILE` | The same values, one at a time. A flag has priority over the config file. |
| `--database-url URL` | The database. The environment variable `CLOACINA_SUITE_DATABASE_URL` does the same, and does not show in the process list. |
| `--kubeconfig FILE`, `--namespace NS` | Read the output of the pods with `kubectl logs`. The server replicas are in `NS`. A flag has priority over the config file. |
| `--psql PATH` | The `psql` program. The checker reads the database with `psql`, and looks for `psql`, `psql17`, `psql16` and `psql15` on the path. |
| `--out DIR` | The folder for the report, the state and the snapshots. Default `bdd-standing-report`. |
| `--interval N` | Seconds between passes. Default 60. |
| `--port N` | Serve the report on `127.0.0.1:N`. Default 8377. 0 does not serve the report. |
| `--once` | Make one pass and stop. The exit code is 1 when a promise with no owner task does not hold. |
| `--record` | Keep each snapshot as a file in `<out>/snapshots`. |
| `--replay FILE…` | Judge recorded snapshots again, with no server. |
| `--list` | Print the rules, and the promises with no rule yet. |
| `--disturbances FILE` | The disturbance record. Default `<out>/disturbances.jsonl`. |
| `--alerts-url URL` | The list of the alert receiver (`alerts_url` in the config file). Without it, the alert rules cannot judge. |
| `--metrics-url URL` | The `/metrics` of the server (`metrics_url` in the config file). Without it, the gauge rules cannot judge. |

The checker needs one key for each tenant with the `read` role. It also needs a database user that can read the schema of each tenant and `cloacina_global`. The tenant wall needs the admin and agent keys above. The checker uses only the Python standard library. The checker never writes its keys or the database password to the report or to a snapshot.

A source that is not available does not stop the checker. If a pass has no server or no database, the checker records "cannot judge" for the rules that need it. The next pass tries again.

## Read the report

The report has one block for each promise, in the rows of the table above. The first row, **Workload**, tells you if the standing workload is alive: the agents, the schedules and the self-driving workflow. When that row does not hold, the other rows have little work to judge.

Each promise shows one state:

| State | Meaning |
|---|---|
| holds | Each rule of the promise found evidence, and the evidence agrees with the promise. The block shows for how long, and since when. |
| does not hold | A rule found evidence against the promise, and no task owns it. This is a new failure. The report is red. |
| known gap | A rule found evidence against the promise, and the rule names the task that owns it. |
| known gap, holds now | A rule that has a gap mark holds. Maybe the gap is closed: check, then remove the mark. |
| disturbed | A rule does not hold in a disturbance window that it tolerates. The checker keeps the streak. |
| cannot judge | There is no evidence yet, or a source was not available. This is not "holds". |
| no rule yet | No rule judges this promise. The row names the task of its chapter. |

Under each promise are its rules. Each rule shows these items:

- what it checks,
- the evidence of the last pass (what it read, and how many),
- since when it is in its state, how long it held, and its longest streak,
- the number of breaks, and the time of the last break and of the last recovery,
- its last changes of state.

**Held for** counts the time in which a pass found that the rule holds. It does not count the time after a pass that could not judge, the time in a tolerated disturbance window, or the time in which the checker did not run. The checker keeps the state in `<out>/state.json`. So a restart of the checker does not reset "held since".

The page shows the time of the last pass. It marks itself stale when no pass occurred for three intervals, and for a minimum of three minutes.

### Disturbance windows

A disturbance is a failure that the suite causes on purpose. Examples are a killed agent pod, a restarted server replica, Postgres not available, and a full tenant. The program that causes it writes one JSON line for each disturbance to the disturbance record:

```json
{"id": "d-0001", "kind": "kill_agent", "target": "team_a", "start": "2026-11-27T12:00:00Z", "end": "2026-11-27T12:00:05Z", "settle_until": "2026-11-27T12:05:00Z"}
```

`start` is necessary. A line with no `end` is a window that is still open. `settle_until` is the time by which the system must be well again. After that time, the window excuses nothing.

A rule names the kinds that it tolerates. In a window of such a kind, "does not hold" shows as "disturbed", and the checker keeps the streak. In a window of a different kind, it is a break, and the report shows the window next to it. After the window, "does not hold" is a break. A rule can also read the windows, to judge what occurred near one. For example: each execution that was active when the agent died ended `Completed`.

The record holds two lines with the same `id` for each disturbance. The program writes one line before the action, with no `end`, and one line when the action ends. The checker uses the last line of an ID. The other fields of the line (`tenant`, `pod`, `mode`, `outcome`) are for the rules of a chapter.

The report lists the disturbances of the last 24 hours. Each one shows the promises that it tests, and their state.

## The disturbance schedule

```bash
angreal test bdd standing --disturb --dry-run   # the schedule of the next day and each command; touches nothing
angreal test bdd standing --disturb             # run the schedule until stopped
angreal test bdd standing --disturb-stop        # stop it
```

The schedule is one table, `SCHEDULE` in `.angreal/test/bdd/suite/disturb.py`. A cycle is four hours long, with one kind of disturbance each hour at minute 2. At that time, the hourly six-minute task of `standing_archive` runs on an agent of each tenant. The tenant changes with each cycle. The mode of a kill changes every second cycle. In one day, each kind runs six times, two times on each tenant.

| Kind | What it does | Promises that it tests |
|---|---|---|
| `kill_agent` | The roster names an agent of the tenant with a task in progress. The agent ID is the name of its pod. The runner deletes that pod, in one of two modes. In the plain mode (SIGTERM), the agent drains its work. With `--grace-period=0 --force`, the agent dies with the pod. | An agent dies during a task, and the task finishes on another agent. A long task runs one time. |
| `restart_server` | The runner deletes one pod of the server Deployment, in the same two modes, and waits for the Deployment. The standing deployment runs two server replicas (`--server-replicas 1` runs one). A scenario can ask for all server pods in one window. The runner then deletes each pod by its name (the chapter `schedules`). | The server restarts, and the executions continue. A task whose result lands on another replica runs one time. A schedule fires on time. |
| `restart_server`, mode `down` | Only a scenario asks for it (schedules scenario 5). It is not in the schedule. The runner reads the replica count of the server Deployment and scales it to zero. It keeps it at zero until the time that the scenario gives (a fire time and 30 s, at most ten minutes). Then it scales it back to that count, and waits for its rollout and the `/ready` of the server. The record line has `mode: down`, `replicas` and `down_until`. | The server does not lose a fire that is due while no server runs. The rules that tolerate `restart_server` tolerate this window. |
| `postgres_away` | The runner scales the Postgres Deployment to zero for eleven minutes, then back to one. Eleven minutes holds two fire times of the five-minute schedules, so the catch-up policies give different answers. The runner then waits for Postgres and for the `/ready` of the server. | Postgres goes away, and nothing is lost or doubled. A backlog drains in order. |
| `fill_capacity` | The runner starts sixteen held executions of `standing_hold` through the API, with the write key of the tenant. This is two times what its agents take at the same time. | Work waits when a tenant is full, and runs when capacity arrives. A task with no free agent runs one time. A schedule fires on time. |

Each disturbance has a window that ends 15 or 20 minutes after the action, for recovery. The schedule puts space between the windows, so that two windows never overlap. The dry run checks this.

**It acts only on the cluster of the suite.** The runner runs only `kubectl`, and never `docker`. Each call names the kubeconfig of the suite, `<tmp>/cloacina-k8s-bdd-standing/kubeconfig.host.yaml`, and its context `default`. The runner refuses a different kubeconfig, and no other kubeconfig is in the environment of the call. Before each disturbance, the runner reads that kubeconfig and the cluster. It refuses to act unless all these conditions are true:

- The kubeconfig has one context and one cluster at `https://localhost:6443`.
- The cluster holds the namespace `cloacina-bdd-standing` with the Deployment `bdd-standing-cloacina-server`.

The runner checks each command against a short list:

- the verbs `get`, `logs`, `delete pod`, `rollout status`, and `scale` of the Postgres Deployment to 0 or 1,
- `scale` of the server Deployment to 0, or to the replica count that the runner read from it before,
- the namespaces of the suite and of its tenants,
- no `--all-namespaces`, and no selector on a delete.

The API that it calls is on a loopback address. A refusal stops the schedule.

**The runner records everything.** The disturbance record is `bdd-standing-report/disturbances.jsonl`, the file that the checker reads. The log of the run, `bdd-standing-report/disturbance-log.jsonl`, holds each check, command (with its exit code), refusal and skip, with its time and target. If a `kill_agent` finds no agent with work in progress in three minutes, the runner does not do it, and the log tells why.

**A stop leaves nothing half done.** `--disturb-stop` writes a stop file. The runner reads the file between steps. It ends the current disturbance. It scales Postgres back if Postgres is away, and the server back to its replica count if the server is down. Then it closes the record and exits. Ctrl-C does the same.

A runner that starts closes each window that an earlier runner left open. It brings Postgres back, or the server back to the replica count in the record.

One disturbance runs at a time, across processes. While one runs, a lock file makes each other disturbance a skip with a line in the log. This applies to the schedule and to a scenario.

If Postgres or the server does not come back, the record shows `"recovered": false`. The schedule stops, and the runner prints the command that brings Postgres or the server back. That is a finding of the run: bring the deployment back by hand, and make a task for the failure.

## The Failure chapter

```bash
angreal test bdd standing --chapter failure
```

`features/failure/failure.feature` holds one scenario for each way that a part goes away:

- an agent killed with no time to stop,
- an agent stopped the Kubernetes way,
- each server replica restarted in turn,
- Postgres not available for eleven minutes.

Each scenario asks the runner of the disturbance schedule for its disturbance now, and reads its window from the record. A held execution of five minutes carries a marker in its context. The line that its task prints at the start names the pod. So the scenario kills the pod that runs it, and counts its starts.

The feature states its rules from `explanation/service/execution-agent-fleet.md` and `explanation/engine/cron-scheduling.md`:

- A task on an agent that dies runs again from its start on a live agent, at least one time.
- A task in progress when a server replica stops finishes one time.
- A missed fire time follows the catch-up policy of the schedule. `skip` gives one execution for the missed fire times. `run_all` gives one execution for each.
- No fire time has two executions.

The docs give no rule for a task that runs while Postgres is not available. The chapter uses the rule "it ends, one time".

Its checker rules (`suite/rules/failure.py`) judge each disturbance of the schedule in the same way. For each closed window, they find each execution that was active when the window started, and how it ended. For a `postgres_away`, they also find each fire time of the window. The rules do not judge a window that is still open.

## Add a chapter

A chapter owns three files. It does not change a file of a different chapter. There is no list of chapters to change: the driver and the checker find the files by their names.

1. **The feature**, `features/<chapter>/<name>.feature`. Write one scenario for each promise of the row, in the words of a team. The runner reads `Feature`, `Background`, `Scenario`, tags, comments and the step keywords `Given`, `When`, `Then`, `And`, `But`.

2. **The steps**, `.angreal/test/bdd/<chapter>_steps.py`:

   ```python
   from .gherkin import StepRegistry

   steps = StepRegistry()
   CHAPTER = "schedules"
   FEATURES = ("features/schedules/schedules.feature",)


   @steps.then("each fire time of the last hour has one run")
   def one_run_for_each_fire(world):
       ...
   ```

   A step gets the `StandingWorld` of the deployment. It gives the API with a selected key, `cloacinactl`, `kubectl`, the tenants and their keys. A pattern is a regular expression that must match the full step. A failed `Given` or `When` stops the scenario. The runner records a failed `Then`, and the scenario continues.

3. **The rules**, `.angreal/test/bdd/suite/rules/<chapter>.py`. The file names the sources that it needs, and registers its rules:

   ```python
   from ..engine import broken, holds, unknown

   CHAPTER = "schedules"

   RUNS_SQL = (
       "SELECT workflow_name, started_at FROM {schema}.workflow_executions "
       "WHERE started_at > now() - interval '1 hour'"
   )


   def register(registry):
       registry.need_db("recent_runs", RUNS_SQL)
       registry.need_api("triggers", "/v1/tenants/{tenant}/triggers")

       @registry.rule("schedules.one_run_per_fire", "schedules.on_time", CHAPTER,
                      tolerates=("postgres_away",),
                      about="each fire time of the last hour has one run")
       def one_run_per_fire(snapshot):
           for tenant in snapshot.tenants:
               runs = snapshot.db(tenant, "recent_runs")
               ...
           return holds("12 fire times, 12 runs, in 3 tenants")
   ```

   The checker collects a source one time for each tenant on each pass. It replaces `{tenant}` in an API path and `{schema}` in SQL. `need_admin_db` is a query that runs one time for the deployment. A rule returns `holds(...)`, `broken(...)` or `unknown(...)`, with one line of evidence that tells what it read. A rule with no evidence returns `unknown`. If a source is not available, the rule shows "cannot judge", with no code in the rule.

   The second argument of `registry.rule` is the ID of the promise in `promises.py`. If the promise does not hold today, give the rule `gap="CLOACINA-T-…"` (the task that owns it), or `gap="unfiled"`.

Then do these steps:

1. Run `angreal test bdd standing --dry-run`. It fails on a step with no definition or with two definitions. It also fails on a feature that no steps file names, a rule for an unknown promise, and a rules file with no steps file.
2. Add unit tests for the rules in `.angreal/test/bdd/suite/tests/`, on snapshots. `test_rules.py` shows the form: one recorded snapshot, and one test for each changed fact. To get a snapshot from a deployment, run `check.py --once --record`.
3. Run the feature on the standing deployment: `angreal test bdd standing --chapter <chapter>`.

If the chapter needs work that the standing workload does not do, add the package to `examples/fixtures/` and to `workload.py`. Then name the workflow in `EVIDENCE` for the promises that it serves.

## Where the features go later

The project decision on behaviour specifications puts the Gherkin features in a test crate, `crates/cloacina-bdd`. That crate is not on the main branch. Until it is, the features of this suite are in `features/` at the root of the repository. They move into the crate as a file move. The driver stays an angreal task over a Kubernetes deployment.
