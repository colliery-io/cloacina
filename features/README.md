# Behaviour specs

Each folder here is one chapter of the behaviour suite: a row of the system's
promises, written as a Gherkin feature and run against a Kubernetes
deployment of server, compilers and agents.

| Folder | Chapter | Driver |
|---|---|---|
| `capacity/` | Work waits when a team is full, and a task lands on an agent that fits it (CLOACINA-T-1114) | `angreal test bdd standing --chapter capacity` |
| `publishing/` | A team publishes its own jobs to a shared orchestrator: build with no server, publish, a bad build, a new version mid-run, going back (CLOACINA-T-1026) | `angreal test bdd publish`, or `angreal test bdd standing --chapter publishing` |
| `operations/` | Alerts, the audit record, the backlog and the lag, retention, a server log with no task output (CLOACINA-T-1115) | `angreal test bdd standing --chapter operations` |
| `standing/` | The standing workload of several teams (CLOACINA-T-1107) | `angreal test bdd standing` |
| `tenants/` | A key or a task of one team reaches nothing of another: keys, agent routes, secrets, the agent's credentials, signing, network policies (CLOACINA-T-1113) | `angreal test bdd standing --chart-actuator --chapter tenants` |
| `tenant_code/` | Tenant code runs only on the tenant's agents and in its compiler: one scenario for each claim of CLOACINA-A-0019 (CLOACINA-T-1079) | `angreal test bdd standing --chart-actuator --chapter tenant_code` |
| `failure/` | An agent dies, the server restarts, Postgres goes away, and work survives (CLOACINA-T-1112) | `angreal test bdd standing --chapter failure` |
| `run_once/` | A task runs one time: a long task, a task with no free agent, a task whose result reaches the other server replica (CLOACINA-T-1110) | `angreal test bdd standing --chapter run_once` |
| `schedules/` | A schedule fires on time, a run knows its interval, a backlog drains in order (CLOACINA-T-1111) | `angreal test bdd standing --chapter schedules` |
| `reactors/` | Each team's reactor runs on its own agents, fed by its Kafka topic and a polling accumulator; every event fires, the committed offset never passes a stored checkpoint, the reactor moves when its owner dies (CLOACINA-T-1393) | `angreal test bdd standing --chart-actuator --chapter reactors` |
| `providers/` | Each team's workflow has a task for each of six providers (postgres, http, slack, fs, duckdb, pagerduty); each task runs one time for each attempt, a service gets one call for each attempt, and a task is retried after an error as its provider says (CLOACINA-T-1394) | `angreal test bdd standing --chart-actuator --chapter providers` |
| `mysql/` | Each team's workflow writes a row for each attempt with the MySQL provider and reads the rows back (CLOACINA-T-1395) | `angreal test bdd standing --chart-actuator --chapter mysql` |
| `providers_aws/` | Each team's workflow has tasks of the four AWS providers (s3, glue, athena, iceberg) on the AWS Emulator of the suite; each task runs one time for each attempt, a run writes one object, its tables and one Iceberg snapshot, and reads back the row with its ID (CLOACINA-T-1396) | `angreal test bdd standing --chart-actuator --chapter providers_aws` |
| `upgrade/` | A rolling upgrade from the previous release with runs in flight, each check by name (CLOACINA-T-1046); a full-stop upgrade that follows the Kubernetes steps of the upgrade to 0.13.0 (CLOACINA-T-1368) | `angreal test bdd upgrade`, `angreal test bdd upgrade --mode full-stop` |

The chapters `providers`, `mysql` and `providers_aws` have no scenario that
stops a service. The disturbance `provider_away` of the schedule stops the
Postgres pod of the provider tasks, the receiver, the MySQL pod and the AWS
Emulator in turn, and the checker's rules `service_away` and `service_back`
of each of the three chapters judge each stop (`angreal test bdd standing
--disturb`, `--check`).

The `upgrade` chapter has its own cluster: it installs the previous release
and upgrades it. On the standing deployment its scenarios say "cannot
judge". `angreal test bdd upgrade --plan` prints the release it upgrades
from; before 0.13.0 the rolling run stops there, since the upgrade to 0.13.0
is a full stop. `--mode full-stop` runs `full_stop_upgrade.feature` from
any release one minor back, 0.12 included: the agent and compiler images
that a release did not publish are built from its tag. To run it before a
release exists, name a git ref as the previous side: `angreal test bdd
upgrade --previous-ref origin/main` builds the images of that ref too. Its
k3s takes ports 6443 and 5050, as the standing deployment does: do not run
the two at once on one host.

The `tenant_code` chapter makes a tenant of its own, `team_d`, and takes its
agent away in one scenario. Its compiler scenarios need `--chart-actuator`:
the compilers that the driver applies itself connect with the admin
database URL, not with the tenant's build role. With `--chart-actuator`, a
build is a Job, and no compiler pod runs between builds. Thus each compiler
scenario publishes a new version of a mark package. It reads the log and the
database role of the build Job's pod while the build runs.

The `capacity` scenario of a pool at its max needs `--chart-actuator`: the
autoscaler writes the wait reason `pool_at_max`, and it runs only with the
server's actuator. Without it the scenario fails at its first step with that
reason.

The `tenants` chapter publishes a signed ledger job to team A, adds one
trusted signing key to team A and one to team B on each run, and starts
short pods in the deployment's namespace and in team A's agent namespace to
try the network policies. It stores one secret in team B whose name team A
does not have. Its scenario 7 needs `--chart-actuator`: the compilers that
the driver applies itself have no NetworkPolicy. Signing, other teams' keys
and other teams' secrets are judged here only; the `publishing` chapter
stores no secret and has no signing scenario.

The `failure` chapter makes its own disturbances through the runner of the
disturbance schedule, so it acts on the suite's own cluster only. Its
Postgres scenario takes the database away for eleven minutes. Do not run it
while `--disturb` runs a disturbance: the runner's lock makes the second a
skip, and the scenario fails with that reason.

The `schedules` chapter makes two schedules of its own on team B and removes
them at the end of their scenarios. Its last two scenarios restart both
server replicas at once through the runner of the disturbance schedule, which
writes each restart to the disturbance record
(`bdd-standing-report/disturbances.jsonl`), and open a port forward of their
own on port 18110. Do not run them while `--disturb` runs a disturbance: the
runner's lock makes the second a skip, and the scenario fails with that
reason.

Each bring-up of the standing deployment builds the images from the
checkout, tags them with the commit, and deploys them by digest. On a
deployment that is up, the server, the agents and the compilers roll to the
new images, and the bring-up fails unless each of their pods runs the pushed
digest. The roll is a `roll` window in the disturbance record, and it holds
the runner's lock. Each chapter report begins with the commit it tested.

```
angreal test bdd standing --dry-run     # every feature parsed, every step resolved; no cluster
angreal test bdd standing --self-test   # unit tests of the checker and the fixtures; no server
angreal test bdd standing --disturb --dry-run   # the disturbance schedule and its commands; touches nothing
```

A chapter owns its feature here, its steps in
`.angreal/test/bdd/<chapter>_steps.py` and its checker rules in
`.angreal/test/bdd/suite/rules/<chapter>.py`. The files are found by their
names; no list names the chapters.

What the suite is, how to bring it up, how to read the checker's report and
how to add a chapter:
`docs/src/content/docs/contributing/behaviour-suite.md`.

A scenario tagged `@gap` does not hold today. It still runs, and its failure
does not fail the run. The tag after it is the Kairos task that owns the gap,
or `@unfiled`.
