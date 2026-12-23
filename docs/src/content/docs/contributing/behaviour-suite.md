---
title: "The Behaviour Suite"
description: "A standing deployment that runs real work without end, a checker that judges the system's promises against it, and how to add a chapter."
sidebar:
  order: 62
---

The behaviour suite is a Cloacina deployment that stays up and runs work without end. A checker compares the promises of the system with what the deployment really did. It tests cases that unit tests do not run end to end. Examples are a long task, a publish during an execution, and a full tenant.

It has three parts:

| Part | What it is | Where |
|---|---|---|
| The promises | Sentences that a user relies on, in rows. Each row is a chapter. Each chapter is a Gherkin feature. | `features/<chapter>/` |
| The standing workload | Three tenants. Each tenant has its own agents, tasks on schedules, and a workflow that drives the server. | `examples/fixtures/standing-*`, `.angreal/test/bdd/` |
| The checker | A program outside the deployment. It reads the server's API and database, judges each promise on each pass, and writes the report. | `.angreal/test/bdd/suite/` |

The rows are Publish, Run once, Schedules, Failure, Tenants, Capacity, Operations, Upgrade, Reactors and Providers. The table of promises is `.angreal/test/bdd/suite/promises.py`. Each promise has an ID, for example `publish.bad_build`. `check.py --list` prints each rule and each promise that no rule judges yet.

The workload is `.angreal/test/bdd/suite/workload.py`: the tenants, packages and schedules, and the workflows that give evidence for each promise. The driver and the checker both read it.

The suite does not remove a promise that fails. The promise stays as a **named gap**: a scenario with the tags `@gap` and its task code, or a rule with `gap="…"`.

## Check everything without a cluster

```bash
angreal test bdd standing --dry-run
angreal test bdd standing --self-test
```

`--dry-run` parses each feature, matches each step to exactly one definition, loads the rules, and checks the workload description. `--self-test` runs the unit tests of the checker (also `python3 -I .angreal/test/bdd/suite/tests/run.py`). Neither needs a cluster. The CI job Quick Checks runs the unit tests of the checker on each pull request that changes `.angreal/`.

## Bring the deployment up

The full run needs `docker`, `kubectl` and `helm` on the host. It builds the server, agent and compiler images. It also builds the image of the AWS Emulator, when Docker does not have it. It starts a k3s cluster and a local registry in Docker, and leaves the cluster up.

```bash
angreal test bdd standing                  # bring up, deploy the workload, run its feature
angreal test bdd standing --chapter all    # run the features of each chapter on the deployment
angreal test bdd standing --down           # remove the cluster and everything in it
```

For each option, run `angreal test bdd standing --help`.

The first call makes the cluster `cloacina-k8s-bdd-standing`. Later calls attach to it.

**The host folder.** The task keeps the state of the deployment on the host in `~/.local/state/cloacina/cloacina-k8s-bdd-standing` (`$XDG_STATE_HOME/cloacina/...` when the environment has `XDG_STATE_HOME`). The folder holds the two kubeconfigs of the cluster, the settings of the checker and of the disturbance schedule, and the Helm values. The OS does not clean this folder.

The first call of the task with this version copies the files of the old folder, `$TMPDIR/cloacina-k8s-bdd-standing`, when the new folder is empty. It does not delete the old files. `--down` deletes the two folders.

**The task does not make the k3s container again.** A new container changes the name of the node and strands the volume of Postgres. Before the bring-up, the task finds the k3s container of the compose project with `docker ps`:

- The container runs: the task copies each kubeconfig that the host folder does not have from the container's volume `/output` (`kubeconfig.host.yaml` and `kubeconfig.docker.yaml`). Then it uses the cluster. If the cluster's API does not answer, the task stops. It does not run `docker compose up`.
- The container does not run: the task stops, and tells you to start it with `docker start`.
- There is no container: the task brings the cluster up with `docker compose up`.

The task installs the server with the fleet executor and two replicas. Then it makes the tenants, publishes the packages, and runs `features/standing/standing_workload.feature`. Each step makes only what is missing. So you can run the task again on a deployment that is up.

**Each run deploys the code of the checkout.** The task builds the three images from the checkout and tags them with the commit. It adds `-dirty` when the tree has changes that you did not commit. It reads the digest of each image from the registry and deploys each image by its digest.

- The server: `helm upgrade`.
- The agents and the builds: the server's settings, or without `--chart-actuator`, the Deployments that the task applies.

With `--chart-actuator`, each build is a Kubernetes Job `cloacina-build-<id>` in the namespace of the team. The server starts the Job and deletes it after the build. No compiler pod runs between builds. The task applies no compiler, and it deletes the `cloacina-compiler-<team>` Deployments that an older run left in the server namespace. It logs each one.

A server of this version deletes the `cloacina-compiler` Deployment of an older server in each team namespace, at its first tick as leader. After the roll, the task waits until no team namespace has this Deployment. It also waits until no compiler pod runs outside a build Job. It waits 5 minutes at most. If one stays, the task stops.

**The task builds one package at a time.** It publishes the packages of a tenant in the order of `suite/workload.py`. It waits for the build of each package before it publishes the next. It completes one tenant before it starts the next. Thus only one build Job runs at a time.

The task prints one line when a package is in service. While it waits for a build, it prints the build status each five minutes. The wait has a limit for each package, `build_timeout_s` in `suite/workload.py`. The default is 900 seconds. A package with one bundled provider has 2400 seconds. `standing-providers-py` and `standing-aws-py` have 5400 seconds.

The task does not publish a version again when the version has a good build. Thus a second run of the task, or the run of a chapter, builds nothing. When a build fails, the task stops and builds nothing more. The message starts with the line of the build error that names the error. Then it gives the last 40 lines of the error.

The full error is in `build_error` of the version (`cloacinactl package inspect`). The next run of the task removes a version whose build failed and publishes it again. Thus a run after a correction needs no clean-up.

With `--chart-actuator`, the task gives the build Jobs these values (`suite/workload.py`, `suite/builds.py`):

| Value | Standing | Default | Why |
|---|---|---|---|
| Build time (`fleet.compiler.buildTimeoutSeconds`) | 3600 s | 600 s | One cargo call builds DuckDB from its C++ source. |
| Address space of a build process (`fleet.compiler.buildRlimitMem`) | `8G` | `8G` | The `rustc` of the crate `aws-sdk-glue` had 3.8 GiB of resident memory in a build on macOS. A process needs more address space than that. The value is set, so that a change of the default does not change the run. |
| Build Jobs in the cluster (`fleet.compiler.maxBuilds`) | 1 | 16 | A build Job requests 1 CPU and 4Gi. The Docker VM of the standing deployment also runs other stacks. |

The memory of a build Job is the default of the chart: a request of 4Gi and a limit of 6Gi. The build cache is the default, `volume`. A tenant has 4 build Jobs at most, but with a cluster cap of 1 this limit has no effect.

When a build waits because of the cluster cap, the server writes the log line `build waits: cluster cap 1`. The build stays `pending` and starts when the Job before it ends.

On a deployment that is up, the pods of the server and the agents roll to the new images. Then the task checks that each of these pods runs the digest that it pushed. It fails if a pod does not within 15 minutes. A run with no change of image restarts nothing. `--skip-build` pushes the images that are there under the tag `bdd-standing`; `--tag` sets the tag.

Before the image builds, the task prints the size of the build context and stops when the free disk is under 30 GiB (`--disk-floor-gib`). `.dockerignore` leaves `bdd-standing-report/`, the chapter reports and `target/` out of the context.

The task plans the roll of pods that ran other images. It takes the lock of the disturbance schedule, and no disturbance starts during the roll. It writes a window of the kind `roll` in the disturbance record. Each rule tolerates a `roll` window. The task writes the commit and the digests to `bdd-standing-report/deployed.json`.

With the lock held, the task waits until no disturbance window is open or settling. Then the checker judges the roll on its own.

Each feature run of a chapter writes `bdd-<chapter>-report.txt` at the root of the repository. The file begins with the commit and the image digests that it tested. It shows each scenario with its outcome and the facts that it found.

| Outcome | Meaning |
|---|---|
| pass | Each step held. |
| new failure | A step failed in a scenario with no `@gap` tag. The run fails. |
| known gap | A step failed in a scenario with the tag `@gap` and a task code (or `@unfiled`). The run does not fail. |
| unexpected pass | A scenario with the tag `@gap` passed. Maybe the gap is closed: check, then remove the tags. |
| cannot judge | A step raised `CannotJudge`: the case that the scenario needs is not there yet. The scenario stops, and the run does not fail. If a step failed before it, the scenario is a failure or a known gap. |

The retention scenario of the Operations chapter gives "cannot judge" until team A has run for longer than the retention period of two days.

## The reactors

Each tenant runs one reactor on its own agents (the graph runner). The package is `examples/fixtures/standing-reactor-py`. Its reactor `standing_reactor_rx` has two sources, and its input strategy is `sequential`, so each event is one traversal:

- `standing_events`: a Kafka stream accumulator. The bundled provider `cloacina-provider-kafka` reads the tenant's topic `standing.reactor.<tenant>` (two partitions), with the consumer group `standing-reactor-<tenant>`.
- `standing_polled`: a polling accumulator. It gives a tick each minute.

The fixture is a Python package.

The broker is one Redpanda pod in the deployment's namespace, `standing-redpanda`, in dev mode with 512 MB of memory (`suite/redpanda.py`). Its data is in an `emptyDir`. The bring-up applies it, waits until it is ready, and makes the topic of each tenant. In each tenant's namespace it applies two objects:

- the Secret `cloacina-tenant-env`. Each agent of the tenant gets its keys as environment variables: `CLOACINA_VAR_KAFKA_BROKER`, the topic, the group and the address of the broker's HTTP proxy. The worker resolves `{{ KAFKA_BROKER }}` and the other names of the package from them. When the Secret changes, the bring-up restarts the agents of the tenant.
- a NetworkPolicy that lets the agents reach the broker on ports 9092 and 8082.

On each run, the self-driving workflow produces three events to the tenant's topic, through the broker's HTTP proxy. It also injects two events into `standing_events` through `POST /v1/health/accumulators/{name}/inject`. Each event has an id, `rx.<tenant>.<k|i>.<run>.<n>`. The workflow keeps the id of each event, and the partition and the offset of each produced event.

The checker finds an event in a firing in two places:

- the marks: on each firing, the graph prints `STANDING_REACTOR_MARK` and the ids that it saw. The agent writes the output of the worker to its log.
- the stored firings: for each firing of a checkpoint that it stored, the server writes a row of `<tenant>.reactor_firings`. The ids are text in its payload. A row stays when the pod of its agent stops.

The checker reads the committed offset of each partition with `rpk group describe` in the broker's pod, before it reads the database. The rules of the row:

| Rule | Holds when | Tolerates |
|---|---|---|
| `reactors.every_event` | each produced or injected event that is ten minutes old is in a mark or a stored firing | `kill_agent`, `restart_server`, `postgres_away`: a disturbance can hold an event for longer than ten minutes |
| `reactors.no_lost_firing` | after a kill of an agent of the tenant, a server restart, a Postgres outage or a roll has settled, each event sent from five minutes before the window to its end is in a firing | none: it judges a window only after the window closes |
| `reactors.committed_offset` | each produced event below the committed offset of its partition is in a stored firing | none: an offset past a stored checkpoint is a lost event under any disturbance |
| `reactors.stale_epoch` | the server refused a checkpoint of an epoch below the reactor's epoch, and the stored checkpoint of each reactor has its owner's epoch | none. "Cannot judge" while no stale checkpoint was sent |

The server logs each checkpoint that it refuses. The checker reads these lines.

## The provider tasks

Each tenant runs the workflow `standing_providers` each five minutes. The package is `examples/fixtures/standing-providers-py`, a Python package. Nine of its tasks are members of six providers. A build Job of the tenant builds each provider into the package.

| Task | Provider and member | What it does |
|---|---|---|
| `pg_write`, `pg_read` | `cloacina-provider-postgres`: `execute`, `query` | Writes one row for the run in the table `provider_marks`, then counts the rows of the run. |
| `http_call` | `cloacina-provider-http`: `request` | Sends a POST to the receiver. |
| `slack_post` | `cloacina-provider-slack`: `post_message`, with `retry_on_429 = true` | Posts a message to the receiver. |
| `fs_write`, `fs_read` | `cloacina-provider-fs`: `write_file`, `read_file` | Writes the ID of the run to a file in `/tmp` of the agent, then reads the file. |
| `duck_write`, `duck_read` | `cloacina-provider-duckdb`: `query_to_file`, `query` | Writes the ID of the run to a CSV file in `/tmp` of the agent, then reads the file. |
| `page` | `cloacina-provider-pagerduty`: `trigger_incident`, with the default `retry_on_429` (false) | Sends an event to the receiver. |

The ID of a run is `pv.<tenant>.<fire time in epoch seconds>`. Python tasks between the members give each member its parameters and keep the result of each member in the context of the run, in `standing_providers_result`.

The bring-up applies two services in the namespace of the deployment:

- The receiver, `standing-receiver` (`suite/receiver.py`), on the agent image. It keeps each call of the HTTP, Slack and PagerDuty members and gives the list at `GET /calls`. It keeps a digest of the credential of a call, not the credential.
- A Postgres pod, `standing-providers-pg` (`suite/provider_services.py`), with a role, a database and the table `provider_marks` for each tenant. Its data is in an `emptyDir`. A new pod makes the roles and the databases from a script in a Secret.

The Postgres members do not use the Postgres of the deployment. The agents of a tenant have no route to that Postgres, and the rule `tenants.probe_reach` checks this.

In the namespace of each tenant, the bring-up adds the variables of the provider tasks to the Secret `cloacina-tenant-env`. The connection `standing` of the package selects them: `POSTGRES_STANDING_HOST` and the other Postgres settings, `HTTP_STANDING_TOKEN`, `SLACK_STANDING_TOKEN` and `PAGERDUTY_STANDING_ROUTING_KEY`. The first bring-up makes the four credentials. A later bring-up keeps them. The bring-up also applies a NetworkPolicy that lets the agents send to the receiver and to the Postgres pod. It sets the build time limit of the build Jobs to 3600 seconds, because one build of the package compiles DuckDB from source.

A member prints no mark. The checker counts what each start did: a call that the receiver kept, or a row in the table of the tenant.

On some fire times the receiver gives an error on purpose:

| Minute of the fire time | Call | Answer | What the contract of the provider says |
|---|---|---|---|
| 10 | the first HTTP call of the run | 503 | The retry policy of the task retries it. |
| 25 | the first Slack call of the run | 429 with `Retry-After: 5` | With `retry_on_429 = true`, the engine retries the task after the `Retry-After` time. |
| 40 | the first PagerDuty call of the run | 500 | The retry policy of the task retries it. |
| 55 | each PagerDuty call of the run | 429 | With `retry_on_429` false, the task fails and the engine does not retry it. The run ends Failed on purpose. |

The two agents of a tenant do not share `/tmp`. Thus the write task and the read task of a run can go to different agents. When the module of the package loads, it makes an empty file at each path. A read on an agent that did not run the write then gives old text or no text, and the task does not fail. The checker compares the text only when the two tasks ran on one agent (`fleet_agent_id` of the task rows). The DuckDB members use the in-memory database and a CSV file, because only one process can open a DuckDB database file.

The rules of the row:

| Rule | Holds when | Tolerates |
|---|---|---|
| `providers.run_once` | each ended run ended Completed, or Failed on the fire time of minute 55, or Failed at a task whose service was stopped; each provider task has one attempt when no disturbance was near; the Postgres task wrote one row for each attempt | `postgres_away` |
| `providers.calls` | for each ended run, the receiver got one call for each attempt of `http_call`, `slack_post` and `page`, each with a credential | `postgres_away` |
| `providers.retry` | after each planned error, the task did what the contract of its provider says | `postgres_away` |
| `providers.read_back` | in each completed run, the Postgres query found the row of the run, and the fs read and the DuckDB read gave the ID of the run when both tasks of the pair ran on one agent | `postgres_away` |
| `providers.service_away`, `providers.service_back` | see [A stopped service](#a-stopped-service) | `postgres_away` |

A run next to a `kill_agent`, `restart_server` or `postgres_away` window can have one more attempt or one call less. The rules do not count these as faults. The fs and DuckDB members have no count of their starts: the rules judge their attempts and the text that the read gave.

The rules `failure.postgres_runs_end` and `capacity.no_failure_while_full` do not count the planned failures of this workflow. `capacity.no_failure_while_full` also does not count a provider task that failed during a stop of its service. The Providers row judges them.

## The MySQL tasks

Each tenant runs the workflow `standing_mysql` each five minutes. The package is `examples/fixtures/standing-mysql-py`, a Python package. Two of its tasks are members of `cloacina-provider-mysql`. The rules of these tasks are in the Providers row. They are a chapter of their own, `mysql`.

| Task | Member | What it does |
|---|---|---|
| `my_write` | `execute` | Calls the stored procedure `provider_mark`. The procedure writes one row for the run in the table `provider_marks`. |
| `my_read` | `query` | Counts the rows of the run. |

The ID of a run is `my.<tenant>.<fire time in epoch seconds>`. A Python task before the members gives each member its parameters. A Python task after them keeps the counts in the context of the run, in `standing_mysql_result`.

The bring-up applies a MySQL pod, `standing-mysql` (`suite/mysql_pod.py`), in the namespace of the deployment. The image is `mysql:8.4`. The pod has a user and a database for each tenant, with the table and the procedure. The user of a tenant can read its table and call its procedure, and has no access to another database.

The data of the pod is in an `emptyDir`. A new pod makes the users, the databases, the tables and the procedures from a script in a Secret. It does this before the server accepts a TCP connection. The bring-up also sends that script to a pod that is there, on standard input. A procedure that is there stays as it is: delete the pod to get a changed procedure.

In the namespace of each tenant, the bring-up adds the MySQL variables to the Secret `cloacina-tenant-env`. They are `MYSQL_STANDING_HOST`, `MYSQL_STANDING_PASSWORD` and the other settings of the connection `standing`. The first bring-up makes the password. A later bring-up keeps it. The bring-up also applies a NetworkPolicy, `standing-mysql-egress`, that lets the agents connect to the MySQL pod.

A member prints no mark. The procedure writes one row for each call, so the rows of a run are the starts of `my_write`.

The MySQL provider does not retry. When the server gives an error, the attempt fails, and the retry policy of the task starts the task again. The procedure gives no error on purpose. The disturbance `provider_away` stops the MySQL pod: see [A stopped service](#a-stopped-service).

The rules:

| Rule | Holds when | Tolerates |
|---|---|---|
| `mysql.run_once` | each ended run ended Completed, or Failed at a MySQL task while the MySQL pod was stopped; each MySQL task has one attempt when no disturbance was near | `postgres_away` |
| `mysql.rows` | in each completed run, `my_read` found the rows of the run: one row for each attempt of `my_write` | `postgres_away` |
| `mysql.service_away`, `mysql.service_back` | see [A stopped service](#a-stopped-service) | `postgres_away` |

A run next to a `kill_agent`, `restart_server` or `postgres_away` window can have one more attempt or a different number of rows. The rules do not count these as faults.

## The AWS provider tasks

Each tenant runs the workflow `standing_aws` each five minutes. The package is `examples/fixtures/standing-aws-py`, a Python package. Thirteen of its tasks are members of the four AWS providers. Each member is native. A build Job of the tenant builds each provider into the package.

| Task | Provider and member | What it does |
|---|---|---|
| `s3_put`, `s3_list` | `cloacina-provider-s3`: `put_object`, `list` | Writes one CSV row with the ID of the run to an object, then lists the keys of the run. |
| `glue_db`, `glue_table` | `cloacina-provider-glue`: `create_database`, `create_table` | Makes the database of the tenant and the table `marks` over the folder of the object. Each succeeds when the same one is there. |
| `lake_table` | `cloacina-provider-athena`: `run_query` | Makes the Iceberg table `lake` if it is not there. |
| `athena_query`, `s3_get` | `cloacina-provider-athena`: `run_query`; `cloacina-provider-s3`: `get_object` | Selects the row of the run from `marks`, then reads the result file of the query. |
| `lake_before`, `lake_append`, `lake_after` | `cloacina-provider-iceberg`: `list_snapshots`; `cloacina-provider-athena`: `run_query` | Counts the snapshots of `lake`, inserts the row of the run, and counts the snapshots again. |
| `lake_trim` | `cloacina-provider-athena`: `run_query` | Drops `lake` when it has 48 snapshots. If not, it runs `SELECT 1`. |
| `scratch_list`, `s3_delete` | `cloacina-provider-s3`: `list`, `delete` | Deletes the objects of the run, the result files that no task reads, and data objects that are more than one hour old. |

The ID of a run is `aw.<tenant>.<fire time in epoch seconds>`. Python tasks between the members give each member its parameters and keep the result of each member in the context of the run, in `standing_aws_result`.

The iceberg provider only reads. The Athena insert of `lake_append` commits the snapshot that `lake_after` reads.

The bring-up builds the image of `providers/aws-emulator/Dockerfile` and pushes it to the registry of the cluster. The tag of the image comes from the Dockerfile, so the bring-up builds the image only when Docker does not have it. Then the bring-up applies the pod `standing-aws-emulator` (`suite/aws_emulator.py`) in the namespace of the deployment. The pod has two containers:

- `emulator`: the AWS Emulator, on the loopback address of the pod. It runs with `--auth off`, as in the provider tests. It accepts only HTTPS, and it makes a new certificate each time it starts.
- `relay`: a Python program on the agent image. It accepts plain TCP on port 9298 and sends each connection to the emulator through TLS. It reads the certificate of the emulator from a folder that the two containers share. The members call `http://standing-aws-emulator.<namespace>.svc.cluster.local:9298`.

The emulator keeps its buckets, objects, databases and tables in memory. A new emulator is empty. A run after a restart of the pod must still pass:

- The s3 provider has no member that makes a bucket. The relay makes the bucket of each tenant, and makes it again each five seconds. The pod is ready when the emulator has each bucket.
- Each run makes the database and the two tables when they are not there.

The emulator is one AWS account with one Glue catalog, and it does not examine a credential. Each tenant has its own bucket (`standing-<tenant>`) and its own Glue database (`standing_<tenant>`). In the namespace of each tenant, the bring-up adds these variables to the Secret `cloacina-tenant-env`: `AWS_ENDPOINT_URL`, `AWS_REGION`, `AWS_DEFAULT_REGION`, `AWS_EC2_METADATA_DISABLED`, `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. The first bring-up makes the secret access key of each tenant. A later bring-up keeps it.

The members get the variables from the default credential chain of the AWS SDK. The module of the package reads the tenant and the endpoint when it loads, and sets the endpoint in the config of each member. With an endpoint in its config, a member calls S3 in path style, and the emulator accepts only path style. The NetworkPolicy of the provider tasks lets the agents send to the relay.

A member prints no mark, and the emulator keeps no list of its calls. The checker reads the task rows of the server, and the data that the members of a run read from the emulator.

The rules of the AWS tasks are in the Providers row. Their chapter is `providers_aws`:

| Rule | Holds when | Tolerates |
|---|---|---|
| `providers_aws.run_once` | each ended run ended Completed, or Failed at an AWS task while the AWS Emulator was stopped; each AWS task has one attempt when no disturbance was near | `postgres_away` |
| `providers_aws.written_once` | each completed run wrote in the bucket and the database of its tenant: `s3_list` found one key with the ID of the run, `glue_table` gave the table `marks` over the folder of the object, and `lake` got one snapshot with one record for each attempt of `lake_append` | `postgres_away` |
| `providers_aws.read_back` | in each completed run, the Athena query found one row, the row with the ID of the run, and `s3_get` read it from the result file | `postgres_away` |
| `providers_aws.service_away`, `providers_aws.service_back` | see [A stopped service](#a-stopped-service) | `postgres_away` |

A run next to a `kill_agent`, `restart_server` or `postgres_away` window can have one more attempt. The rules do not count this as a fault. The rule `providers_aws.written_once` does not count the snapshots of a run next to a disturbance. It also does not count them when two runs of a tenant ran at the same time. The two runs insert into one table. For such a run, the rule only checks that the table got a snapshot.

The rule reads the runs that started in the last 170 minutes. A run that started before that window can still overlap a run in it. So the rule counts the snapshots of a run only when the run started 30 minutes or more after the start of the window. Thirty minutes is longer than the longest run. `capacity.others_on_time` uses the same guard. It judges a fire time only when the fire time is 30 minutes or more after the start of the window of its hold rows.

No run of this workflow fails on purpose, and the emulator gives no planned error. The disturbance `provider_away` stops the pod of the emulator: see [A stopped service](#a-stopped-service).

The test `crates/cloacina-python/tests/standing_aws_fixture.rs` loads the package and runs its tasks in sequence against the AWS Emulator, three times. The third time is after a drop of the Iceberg table. It runs in the CI job `AWS Emulator`. The job runs it again through the relay, with plain HTTP.

## A stopped service

The disturbance `provider_away` stops one service of the provider tasks for 330 seconds. That is more than one period of the five-minute schedules, so each tenant has a run that finds the service away. The runner scales the Deployment of the service to zero, waits, scales it to one, and waits for its rollout. The record of the window names the service.

| Service | Workflow | Tasks that need it |
|---|---|---|
| `standing-providers-pg` | `standing_providers` | `pg_write`, `pg_read` |
| `standing-receiver` | `standing_providers` | `http_call`, `slack_post`, `page` |
| `standing-mysql` | `standing_mysql` | `my_write`, `my_read` |
| `standing-aws-emulator` | `standing_aws` | each AWS task |

The table is `PROVIDER_SERVICES` in `suite/workload.py`.

Each pod keeps its data in an `emptyDir` or in memory. The pod that comes back is new, and it is ready only when it has what the tasks need:

- `standing-providers-pg` and `standing-mysql`: the image runs the setup script of the Secret before the server accepts a TCP connection. The script makes the roles, the databases, the tables and the procedure of each tenant. The new pod has no rows of earlier runs.
- `standing-receiver`: the new receiver has no record of an earlier call. Its list gives the time that it started, and `providers.calls` does not count a run that started before that time.
- `standing-aws-emulator`: the relay makes the bucket of each tenant. Each run makes its database and its tables.

The contract of the providers for a service that is away:

- The postgres, mysql, http, slack and pagerduty members do not retry. An attempt that cannot connect fails.
- An AWS member lets the AWS SDK retry the call, three times in one attempt. Then the attempt fails.
- The retry policy of the task starts a failed attempt again. No provider task sets a policy, so each has the default: three attempts, with a delay that starts at one second and doubles.
- A task that has no attempt left fails, and its run ends Failed. A stop of 330 seconds is longer than the three attempts.

Two rules judge each stop, for each of the three workflows:

| Rule | Holds when |
|---|---|
| `providers.service_away`, `mysql.service_away`, `providers_aws.service_away` | in each run that was active while the service was away, a task that needs the service and failed has used each attempt of its retry policy, and the run ended Failed; each completed task of the run that does not need the service has one attempt |
| `providers.service_back`, `mysql.service_back`, `providers_aws.service_back` | the first run of each tenant that started after the service was back ended Completed, and its reads gave back what it wrote |

A Service sends connections to a new pod some seconds after the pod is ready. Thus a run that starts in the first 15 seconds is a run of the stop.

The other rules of the row tolerate a stop only where a retry or a failure is correct:

- A run that failed at a task that needs the stopped service is not a fault of `providers.run_once`, `mysql.run_once` or `providers_aws.run_once`. The same failure with no stop, or at a task that does not need the service, is a fault.
- A task that needs the service can have more than one attempt from the start of the stop to the end of its window. A task of a different provider must have one attempt.
- Next to a stop, a task did not write more than its attempts. This applies to the rows of `pg_write` and `my_write`, the calls to the receiver, and the snapshots of `lake_append`. An attempt that found the service away wrote nothing.
- A run of a workflow that does not use the service gets no tolerance.

A failed run of a stop sends its alert, as each failed run does.

## The build Jobs

Three rules of the row **Publish** judge the build Jobs. With a kubeconfig, the checker reads the build Jobs, the compiler pods and the `cloacina-compiler` Deployments of the team namespaces with `kubectl get` (`sources.Builds`). It also reads the build rows of each team (`workflow_packages`) and the server log lines `build waits: cluster cap 1`.

| Rule | Does not hold when |
|---|---|
| `publishing.builds_as_jobs` | A team namespace has a `cloacina-compiler` Deployment, or a compiler pod runs that no Job owns. |
| `publishing.build_waits_at_cap` | More build Jobs live than the cluster cap. A row waits for its build for more than 3 times the build time. A row of a team waited on the cap, and then its Job failed (`the build Job failed: ...`). A planned build error of the driver workflow is not a fault. Before the first wait, the rule cannot judge. |
| `publishing.build_never_stuck` | A row is `building` and its Job sent no heartbeat for 600 seconds. A failed row has no reason. |

`publishing.build_never_stuck` and `publishing.build_waits_at_cap` tolerate a server restart and a Postgres outage: in these windows the server does not end the builds. `kill_agent` does not touch a build Job.

### The chapter `tenant_code` and the build Jobs

The chapter `tenant_code` reads the log of a compiler and the Postgres role of its connections. Between builds, no compiler pod runs. The build pass deletes a Job at its next tick after the Job ends: on the standing deployment, about 5 seconds after the end. Thus four scenarios make a new build:

- The scenarios of the Rust package, the Python package and `public` publish a new version of the mark package.
- The scenario of the build role publishes a new version of the Rust mark package.

While the build runs, the chapter reads the log of the Job's pod to its end (`kubectl logs -f`). It also reads the roles of the pod's connections from `pg_stat_activity`. Each run of the chapter adds four builds. The cluster cap is 1, so these builds wait for the other builds. The chapter removes the versions that its earlier runs made. Version `0.1.0` stays.

At its start, a run takes the version that the server has loaded. A server loads a new version some seconds after its build. So the WASM provider scenario reads the version of each run from the run's detail. It runs the workflow again until a run is on the version it checks.

A tenant with a poll trigger or a reactor keeps one agent: the server's actuator holds a count of 0 at 1. So the reactor scenario takes team D's agent away with a quota of no pods in team D's namespace, and deletes the agent pods. To bring the agent back, it removes the quota and restarts the agent Deployment. A run that stops in between leaves the quota; the next scenario of the chapter removes it.

## Run the checker

```bash
angreal test bdd standing --check
```

This command forwards the deployment to localhost, and runs the checker until you stop it. The report is at `http://127.0.0.1:8377/`, and the JSON report is at `http://127.0.0.1:8377/report.json`. The report names the commit and the image digests of the last bring-up (`deployed.json`). The checker keeps the newest 200 snapshots in `bdd-standing-report/snapshots` and deletes older ones (`--keep-snapshots`). No rule reads an old snapshot.

On each pass the checker also asks the cluster's API if it answers (`kubectl get --raw /healthz` with the kubeconfig of the host folder). A missing kubeconfig is no answer. When the API does not answer for one pass window (`--interval`) or more, the cluster is unreachable. Then the report shows red, its field `errors` names the error, and its field `cluster` gives the state, the time and the error.

The page shows the error at the top. Each pass writes a line `ERROR: the cluster is unreachable ...` to the checker's output. The rules that read the cluster cannot judge in this time.

Each rule keeps its last 20 changes of state. Each change keeps the details of its verdict: at most 50 lines. For a run-once rule, a line names the task, its start count and its pods. You can read a break after the checker deletes its snapshots.

The checker is a separate program, and it runs against any deployment:

```bash
python3 -I .angreal/test/bdd/suite/check.py --config suite.json
```

The docstring of `check.py` gives the config file, the keys and the database user that the checker needs. For each option, run `check.py --help`. With admin and agent keys, the checker also tries the keys of each tenant on the other tenants (`tenant_wall.py`).

### How the checker reads the logs

Some rules read lines from the output of the pods. They read the marks of the tasks (`STANDING_MARK`) and of the reactors (`STANDING_REACTOR_MARK`) from the agent pods, and lines of the server pods. On each pass, the checker reads each of these sources (`sources.Logs`) in three steps:

1. It reads the current log of each pod with `kubectl logs --since`, from a time 120 seconds before its last pass (minimum 5 minutes).
2. The kubelet rotates the log file of a container at its size limit. The lines printed before a rotation are in the rotated file only, and `kubectl logs` does not give them. Thus the checker also reads each rotated file that is newer than the start of the read. It lists the log folder of the container through the node proxy, `kubectl get --raw /api/v1/nodes/<node>/proxy/logs/pods/<namespace>_<pod>_<uid>/<container>/`, and reads the files `0.log.<time>` and `0.log.<time>.gz` from that folder. It joins the parts of a long line (`P`) into one line.
3. It keeps each line one time, also when a rotated file and the current log both have it. It keeps the lines of the marks for 6 hours and the other lines for 3 hours, also after the pod stops.

When the checker cannot read the log of a pod for a time, it records a gap for that time. This occurs when the log folder or a rotated file does not answer. It also occurs when the folder no longer has the file before the oldest rotated file. The next pass reads the time of a gap again, unless the kubelet deleted the file.

The run-once rules, the reactor rules and `tenants.ack_refused` do not judge a task, an event or an ack that has no line in a gap. Their verdict line says "cannot judge" and names the gap. The failure rules show the start count of a run in a gap as not known.

## Read the report

The report has one block for each promise, in the order of the rows. The first row, **Workload**, tells you if the agents, the schedules and the driver workflow are alive. When that row does not hold, the other rows have little work to judge.

Each promise shows one state:

| State | Meaning |
|---|---|
| holds | Each rule found evidence, and the evidence agrees with the promise. |
| does not hold | A rule found evidence against the promise, and no task owns it. This is a new failure. The report is red. |
| known gap | A rule found evidence against the promise, and the rule names the task that owns it. |
| known gap, holds now | A rule that has a gap mark holds. Maybe the gap is closed: check, then remove the mark. |
| disturbed | A rule does not hold in a disturbance window that it tolerates. The checker keeps the streak. |
| cannot judge | There is no evidence yet, or a source was not available. This is not "holds". |
| no rule yet | No rule judges this promise. The row names the task of its chapter. |

**Held for** counts only the time in which a pass found that the rule holds. The page marks itself stale when no pass occurred for three intervals, and for a minimum of three minutes.

A disturbance is a failure that the suite causes on purpose, for example a killed agent pod. Each disturbance is a window. In a window of a kind that the rule tolerates, "does not hold" shows as "disturbed". In a window of a different kind, or after the window, it is a break. Each rule tolerates a `roll` window, the roll of a bring-up to new images.

## The disturbance schedule

```bash
angreal test bdd standing --disturb --dry-run   # the schedule of the next day and each command; touches nothing
angreal test bdd standing --disturb             # run the schedule until stopped
angreal test bdd standing --disturb-stop        # stop it
```

The schedule, the kinds of disturbance and the promises that each kind tests are in `.angreal/test/bdd/suite/disturb.py` (`SCHEDULE`) and `promises.py` (`DISTURBANCE_TESTS`). The dry run checks that two windows never overlap.

The cycle is four hours. `kill_agent`, `restart_server`, `postgres_away` and `fill_capacity` each have one slot in a cycle, at minute 2 of an hour. `provider_away` has two slots in a cycle, at minute 32, and the service changes with each slot. In one day, each of the four kinds occurs six times, and each of the four services stops three times. A service that has no Deployment in the cluster is a skip.

A `kill_agent` kills an agent of the tenant that has a task in flight. In every second turn of the tenants, it kills the agent that owns the tenant's reactor, as `GET /v1/health/reactors` names it. The window then records the reactor and its epoch. Each tenant has one kill of each kind a day.

**It acts only on the cluster of the suite.** The runner runs only `kubectl` with the kubeconfig of the suite, and never `docker`. It checks the cluster before each disturbance, and each command against a short list. A refusal stops the schedule. The docstring of `disturb.py` gives the full list.

**The runner records everything.** The checker reads the record, `bdd-standing-report/disturbances.jsonl`. The log of the run, `bdd-standing-report/disturbance-log.jsonl`, holds each check, command, refusal and skip.

**A stop leaves nothing half done.** `--disturb-stop` and Ctrl-C end the current disturbance and bring Postgres, the server or the stopped service back. If a part does not come back, the record shows `"recovered": false`, and the schedule stops. Use the command that the runner prints to bring the deployment back by hand, and make a task for the failure.

## Add a chapter

A chapter owns three files. It does not change a file of a different chapter. There is no list of chapters to change: the driver and the checker find the files by their names. The Failure chapter (`features/failure/failure.feature` and `suite/rules/failure.py`) is a full example.

1. **The feature**, `features/<chapter>/<name>.feature`. Write one scenario for each promise of the row, in the words of a team. The docstring of `.angreal/test/bdd/gherkin.py` gives the Gherkin that the runner reads.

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

   A step gets the `StandingWorld` of the deployment: the API with a selected key, `cloacinactl`, `kubectl`, the tenants and their keys. A pattern is a regular expression that must match the full step.

3. **The rules**, `.angreal/test/bdd/suite/rules/<chapter>.py`:

   ```python
   from ..engine import broken, holds, unknown

   CHAPTER = "schedules"


   def register(registry):
       registry.need_db("recent_runs", "SELECT ... FROM {schema}.workflow_executions ...")
       registry.need_api("triggers", "/v1/tenants/{tenant}/triggers")

       @registry.rule("schedules.one_run_per_fire", "schedules.on_time", CHAPTER,
                      tolerates=("postgres_away",),
                      about="each fire time of the last hour has one run")
       def one_run_per_fire(snapshot):
           ...
           return holds("12 fire times, 12 runs, in 3 tenants")
   ```

   The checker collects each source one time for each tenant on each pass (`Registry` in `suite/engine.py`). A rule returns `holds(...)`, `broken(...)` or `unknown(...)`, with one line of evidence. The second argument of `registry.rule` is the ID of the promise in `promises.py`. If the promise does not hold today, give the rule `gap="CLOACINA-T-…"` (the task that owns it), or `gap="unfiled"`.

Then do these steps:

1. Run `angreal test bdd standing --dry-run`. It fails on a step with no definition or with two. It also fails on a feature that no steps file names, a rule for an unknown promise, and a rules file with no steps file.
2. Add unit tests for the rules in `.angreal/test/bdd/suite/tests/`, on snapshots, in the form of `test_rules.py`. To get a snapshot from a deployment, run `check.py --once --record`.
3. Run the feature on the standing deployment: `angreal test bdd standing --chapter <chapter>`.

If the chapter needs work that the standing workload does not do, add the package to `examples/fixtures/` and to `workload.py`. Then name the workflow in `EVIDENCE` for the promises that it serves.
