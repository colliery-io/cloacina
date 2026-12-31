"""The standing workload, described once (CLOACINA-T-1107).

The driver deploys what this module lists; the checker's rules judge it.
Tenants, packages, schedules, and which workflow gives evidence for which
promise. Nothing here talks to a server.

The self-driving workflow runs on an agent and cannot import this module. The
few values it shares with the checker (the cycle, the package names, the key
of its action list) are also in its own source, and a unit test compares the
two copies. What it does on each run is in the docstring of
`examples/fixtures/standing-driver-py/workflow/standing_driver/tasks.py`.

The server runs `SERVER_REPLICAS` replicas, so the result of a task can reach
a replica that did not dispatch it. The server counts each such result in
`cloacina_fleet_results_stored_for_replica_total`, by tenant; the checker
adds the values of each ready replica (`sources.ReplicaMetrics`). The checker
calculates the fire times of each schedule from its cron expression here
(`cron.py`), not from the next fire time of the server.
"""

from __future__ import annotations

import re

from . import promises

# A schema name allows no hyphen, so `team_a`, not `team-a`.
TENANTS = ("team_a", "team_b", "team_c")
AGENTS_PER_TENANT = 2
# Tasks one agent runs at once: the default of `cloacina-agent --max-concurrency`.
AGENT_SLOTS = 4
# The tenant's limit on agents. Equal to AGENTS_PER_TENANT, so a full tenant
# stays full until its held work ends.
MAX_AGENTS_PER_TENANT = 2
# Days of finished runs the standing deployment keeps (`retention.runHistoryDays`;
# decided on COLLIERY-I-0685, note n-3).
RUN_HISTORY_DAYS = 2

# The tenant secret that holds a write key of the tenant itself, for its
# self-driving workflow. One field, `key`.
DRIVER_SECRET = "standing_driver_key"
DRIVER_WORKFLOW = "standing_driver"
DRIVER_INSTANCE = "drive"
# The key in the self-driving run's context that holds the list of what it did.
DRIVER_ACTIONS_KEY = "standing_driver_actions"

# The self-driving workflow's cycle: twelve slots of five minutes.
SLOT_SECONDS = 300
CYCLE_SLOTS = 12
SLOT_ACTIONS = {
    0: ("publish", "py"),
    3: ("publish_broken", "rust"),
    4: ("start_holds", ""),
    6: ("publish", "py"),
    7: ("step_back", "py"),
    9: ("publish", "rust"),
}
# Each tenant is shifted in the cycle, so the Rust builds do not start together.
TENANT_OFFSETS = {"team_a": 0, "team_b": 4, "team_c": 8}

# The packages the self-driving workflow publishes itself.
TARGET_PY = "standing-target-py"
TARGET_PY_WORKFLOW = "standing_target_py"
TARGET_RUST = "standing-target-rust"
TARGET_RUST_WORKFLOW = "standing_target_rust"
TARGETS = {"py": TARGET_PY, "rust": TARGET_RUST}

HOLD_WORKFLOW = "standing_hold"
HOLD_SECONDS = 120

# The probe of the chapter "tenants" (CLOACINA-T-1113): a task that reports
# what it can reach of another tenant. The self-driving workflow starts it in
# these slots of its cycle, so each tenant runs it every fifteen minutes.
PROBE_PACKAGE = "standing-probe-py"
PROBE_WORKFLOW = "standing_probe"
PROBE_SLOTS = (1, 4, 7, 10)
# The key in the probe run's context that holds its report.
PROBE_REPORT_KEY = "standing_probe_report"
# The secret the probe declares, one field `token` whose value names the
# tenant (`<tenant>-probe-only`), so another tenant's probe can look for it.
PROBE_SECRET = "standing_probe_secret"

# Each task body of the workload prints one line that starts with this when
# it starts, with a JSON object after it (CLOACINA-T-1107, CLOACINA-T-1110):
# the workflow, the task, and what names the run (`schedule_id` and
# `scheduled_time` for a scheduled run, `run_once_tag` for a run by hand).
MARK = "STANDING_MARK "
# The context key a run by hand carries so its marks name it.
RUN_TAG_KEY = "run_once_tag"

# Where the pods are, for the checker's `kubectl logs`.
AGENT_SELECTOR = "app.kubernetes.io/name=cloacina-agent"
SERVER_SELECTOR = "app.kubernetes.io/name=cloacina-server"
SERVER_REPLICAS = 2

# The interpreter of the agent image, for the suite's own pods on it.
# `docker/Dockerfile.agent` installs the Debian package `python3.11`, which
# has no `python3` name (CLOACINA-T-1301).
AGENT_PYTHON = "python3.11"


def agent_namespace(tenant):
    """The namespace of a tenant's agents: the rule of the server's actuator
    (`actuator::kubernetes::tenant_namespace`) for a schema name."""
    segment = "".join(char if char.isalnum() else "-" for char in tenant.lower()).strip("-")
    while "--" in segment:
        segment = segment.replace("--", "-")
    return f"cloacina-tenant-{segment or 'unnamed'}"
# More holds at once than the tenant's agents can take.
HOLD_BURST = 12

# --- the reactor of each tenant (CLOACINA-T-1393) ----------------------------
# Each tenant runs one reactor on an agent (the graph runner of
# COLLIERY-I-0689). It has two sources: a Kafka stream accumulator on the
# tenant's topic of the standing Redpanda broker, and a polling accumulator.
# The self-driving workflow produces events to the topic and injects events
# through the API, each with an id; the graph prints a mark with the ids it
# saw on each firing. The fixture is Python: on the packaged path only a
# Python package's polling accumulator polls. Its names are also in the
# fixture's own source; a unit test compares them.
REACTOR_PACKAGE = "standing-reactor-py"
REACTOR_GRAPH = "standing_reactor"
REACTOR = "standing_reactor_rx"
# The Kafka stream accumulator. Injected events go to it too.
REACTOR_EVENTS = "standing_events"
REACTOR_POLLED = "standing_polled"
REACTOR_POLL_SECONDS = 60
# The mark the graph prints on each firing, with a JSON object after it: the
# ids it saw (`ids`), and which source held each.
REACTOR_MARK = "STANDING_REACTOR_MARK "
# What one run of the self-driving workflow sends: events produced to the
# topic, and events injected through the API.
REACTOR_PRODUCE = 3
REACTOR_INJECT = 2
REACTOR_PARTITIONS = 2
# The key of the actions of the self-driving workflow that send events.
REACTOR_PRODUCE_ACTION = "reactor_produce"
REACTOR_INJECT_ACTION = "reactor_inject"
# An event id: `rx.<tenant>.<k|i|p>.<epoch seconds>.<n>`; `k` produced to the
# topic, `i` injected, `p` polled.
EVENT_ID = re.compile(r"rx\.[a-z0-9_]+\.[kip]\.\d+\.\d+")

# The Kafka broker of the standing cluster: one Redpanda pod in the
# deployment's namespace.
REDPANDA = "standing-redpanda"
REDPANDA_KAFKA_PORT = 9092
REDPANDA_PROXY_PORT = 8082
REDPANDA_ADMIN_PORT = 9644
# The Secret in a tenant's namespace whose keys every agent of the tenant
# gets as environment variables (`actuator::kubernetes::TENANT_ENV_SECRET_NAME`).
TENANT_ENV_SECRET = "cloacina-tenant-env"


def event_id(tenant, kind, run, number):
    return f"rx.{tenant}.{kind}.{int(run)}.{int(number)}"


def reactor_topic(tenant):
    return f"standing.reactor.{tenant}"


def reactor_group(tenant):
    """The consumer group of a tenant's Kafka accumulator."""
    return f"standing-reactor-{tenant}"


def redpanda_host(namespace):
    return f"{REDPANDA}.{namespace}.svc.cluster.local"


def tenant_env(tenant, namespace):
    """The variables a tenant's agents get from `TENANT_ENV_SECRET`. A worker
    resolves `{{ NAME }}` in the package from `CLOACINA_VAR_<NAME>`."""
    host = redpanda_host(namespace)
    return {
        "CLOACINA_VAR_KAFKA_BROKER": f"{host}:{REDPANDA_KAFKA_PORT}",
        "CLOACINA_VAR_STANDING_REACTOR_TOPIC": reactor_topic(tenant),
        "CLOACINA_VAR_STANDING_REACTOR_GROUP": reactor_group(tenant),
        "CLOACINA_VAR_STANDING_REDPANDA_PROXY": f"http://{host}:{REDPANDA_PROXY_PORT}",
        "CLOACINA_VAR_STANDING_TENANT": tenant,
    }


# --- the provider tasks of each tenant (CLOACINA-T-1394) ----------------------
# Each tenant runs one workflow whose tasks are members of six providers:
# postgres, http, slack, fs, duckdb and pagerduty. The HTTP, Slack and
# PagerDuty members call the suite's receiver (`receiver.py`); the Postgres
# members use the suite's own Postgres pod (`provider_services.py`); the fs
# and DuckDB members write in the `/tmp` of the agent. A member prints no
# mark, so the evidence of each start is what the member did: a call the
# receiver kept, a row in the tenant's table. The names below are also in the
# fixture's own source; a unit test compares them.
PROVIDERS_PACKAGE = "standing-providers-py"
PROVIDERS_WORKFLOW = "standing_providers"
# The key in the run's context that holds what the provider tasks gave back.
PROVIDERS_RESULT_KEY = "standing_providers_result"
# The key in the run's context that holds the run's id.
PROVIDERS_RUN_KEY = "standing_providers_run"
# The build time limit of the build Jobs of the standing deployment, in
# seconds. The compiler's default is 600: one cargo call that builds DuckDB
# from its C++ source for the provider package can take longer.
COMPILER_BUILD_TIMEOUT_S = 3600
# The address space limit of each process of a build (`--build-rlimit-mem`).
# One rustc of the AWS provider package (the crate `aws-sdk-glue`) had 3.8 GiB
# of resident memory at its peak in a build on macOS, and a process needs more
# address space than resident memory: with 4G, rustc fails with "Cannot
# allocate memory (os error 12)". The limit is address space, not memory in
# use. The chart's default is 8G now (COLLIERY-I-0705); the standing values
# keep it named, so a change of the default does not change the soak.
COMPILER_BUILD_RLIMIT_MEM = "8G"
# The most build Jobs in the cluster (`fleet.compiler.maxBuilds`,
# `CLOACINA_TENANT_COMPILER_MAX_BUILDS`; the default is 16). The Docker VM of
# the standing deployment also runs other stacks: a build Job requests 1 CPU
# and 4Gi (the chart's defaults, limit 6Gi), so one build at a time
# (CLOACINA-T-1414). The cap of 4 builds for each tenant is a constant of the
# server and does not bind under this one.
COMPILER_MAX_BUILDS = 1
# The line of the server's log when a build waits on the cluster cap.
BUILD_WAITS_CLUSTER = f"build waits: cluster cap {COMPILER_MAX_BUILDS}"
# The name of a build Job: `cloacina-build-<package id>`, or
# `cloacina-build-maintenance-<id>` (`actuator::compiler::BUILD_JOB_PREFIX`).
BUILD_JOB_PREFIX = "cloacina-build-"
# The Deployment of the long-running tenant compiler of an older server. The
# server deletes it at its first tick as leader.
OLD_COMPILER_DEPLOYMENT = "cloacina-compiler"
# The provider tasks, in the order they run, each with its provider.
PROVIDER_TASKS = (
    ("pg_write", "postgres"),
    ("pg_read", "postgres"),
    ("http_call", "http"),
    ("slack_post", "slack"),
    ("fs_write", "fs"),
    ("fs_read", "fs"),
    ("duck_write", "duckdb"),
    ("duck_read", "duckdb"),
    ("page", "pagerduty"),
)
# The provider task that makes each kind of call to the receiver.
PROVIDER_CALLS = {"http": "http_call", "slack": "slack_post", "pagerduty": "page"}
# The pair of tasks that write and read back in the `/tmp` of an agent.
PROVIDER_FILE_PAIRS = {"fs": ("fs_write", "fs_read"), "duckdb": ("duck_write", "duck_read")}


def provider_run_id(tenant, fired):
    """The id of a scheduled run of the provider workflow: its tenant and
    its fire time, in epoch seconds."""
    return f"pv.{tenant}.{int(fired)}"


# --- the MySQL tasks of each tenant (CLOACINA-T-1395) -------------------------
# Each tenant runs one more workflow, whose two provider tasks are members of
# `cloacina-provider-mysql`. They use the suite's MySQL pod (`mysql_pod.py`):
# `my_write` calls a stored procedure that writes one row for each attempt,
# and `my_read` counts the rows of the run. The names below are also in the
# fixture's own source; a unit test compares them.
MYSQL_PACKAGE = "standing-mysql-py"
MYSQL_WORKFLOW = "standing_mysql"
# The keys in the run's context: what the MySQL tasks gave back, and the
# run's id.
MYSQL_RESULT_KEY = "standing_mysql_result"
MYSQL_RUN_KEY = "standing_mysql_run"
# The MySQL tasks, in the order they run.
MYSQL_TASKS = ("my_write", "my_read")


def mysql_run_id(tenant, fired):
    """The id of a scheduled run of the MySQL workflow: its tenant and its
    fire time, in epoch seconds."""
    return f"my.{tenant}.{int(fired)}"
# --- the AWS tasks of each tenant (CLOACINA-T-1396) ----------------------------
# Each tenant runs one workflow whose tasks are members of the four AWS
# providers: s3, glue, athena and iceberg. They call the AWS Emulator of the
# suite (`aws_emulator.py`). A member prints no mark, so the evidence of what
# a member did is what a later member of the same run read back; it is in the
# run's context. The names below are also in the fixture's own source; a unit
# test compares them.
AWS_PACKAGE = "standing-aws-py"
AWS_WORKFLOW = "standing_aws"
# The key in the run's context that holds what the AWS tasks gave back.
AWS_RESULT_KEY = "standing_aws_result"
# The key in the run's context that holds the run's id.
AWS_RUN_KEY = "standing_aws_run"
# The AWS tasks, in the order they run, each with its provider.
AWS_TASKS = (
    ("s3_put", "s3"),
    ("s3_list", "s3"),
    ("glue_db", "glue"),
    ("glue_table", "glue"),
    ("lake_table", "athena"),
    ("athena_query", "athena"),
    ("s3_get", "s3"),
    ("lake_before", "iceberg"),
    ("lake_append", "athena"),
    ("lake_after", "iceberg"),
    ("lake_trim", "athena"),
    ("scratch_list", "s3"),
    ("s3_delete", "s3"),
)
# The table of the Glue provider task, and the Iceberg table.
AWS_MARKS_TABLE = "marks"
AWS_LAKE_TABLE = "lake"
# The Iceberg table is dropped when it has this many snapshots.
AWS_LAKE_MAX_SNAPSHOTS = 48


def aws_run_id(tenant, fired):
    """The id of a scheduled run of the AWS workflow: its tenant and its
    fire time, in epoch seconds."""
    return f"aw.{tenant}.{int(fired)}"


# --- the services of the provider tasks ----------------------------------------
# Each service that the suite runs for the provider tasks, by the name of its
# Deployment: the workflow that uses it, and the tasks of that workflow that
# need it. The disturbance `provider_away` (`disturb.py`) stops one of them at
# a time. The names are also in the module that makes each pod; a unit test
# compares them.
PROVIDER_SERVICES = {
    "standing-providers-pg": (PROVIDERS_WORKFLOW, ("pg_write", "pg_read")),
    "standing-receiver": (PROVIDERS_WORKFLOW, tuple(PROVIDER_CALLS[kind] for kind in
                                                    ("http", "slack", "pagerduty"))),
    "standing-mysql": (MYSQL_WORKFLOW, MYSQL_TASKS),
    "standing-aws-emulator": (AWS_WORKFLOW, tuple(task for task, _provider in AWS_TASKS)),
}
# The attempts that the default retry policy gives a task
# (`RetryPolicy::default`). No provider task of the fixtures sets another.
PROVIDER_TASK_ATTEMPTS = 3


class Package:
    """A package the driver publishes from `examples/fixtures/<fixture>`.

    `kind` is `workflow`, or `graph` for a computation graph package; for a
    graph, `workflow` is the name of the graph."""

    def __init__(self, name, workflow, language, what, version="0.1.0", kind="workflow",
                 build_timeout_s=900):
        self.name = name
        self.fixture = name
        self.workflow = workflow
        self.language = language
        self.what = what
        # The version the bring-up publishes. A fixture change that a running
        # deployment needs gets a new version, so the bring-up publishes it.
        self.version = version
        self.kind = kind
        # How long the bring-up waits for the build of the package.
        self.build_timeout_s = build_timeout_s


# The version of each package that has no other: 0.1.1, built again as a
# build Job (CLOACINA-T-1414). A bring-up does not build a version that is
# built; a new version makes each package build once more, one at a time,
# while the old version stays in service until the new one is built.
JOB_BUILD_VERSION = "0.1.1"

PACKAGES = (
    Package("standing-rollup-rust", "standing_rollup", "rust",
            "a short data job on a five-minute schedule; writes its interval",
            version=JOB_BUILD_VERSION),
    Package("standing-extract-py", "standing_extract", "python",
            "three short tasks in a row on a five-minute schedule; writes its interval",
            version=JOB_BUILD_VERSION),
    Package("standing-archive-py", "standing_archive", "python",
            "one task that holds for six minutes, on an hourly schedule",
            version=JOB_BUILD_VERSION),
    Package("standing-flaky-py", "standing_flaky", "python",
            "fails once and passes on a retry; twice an hour the run fails for good",
            version=JOB_BUILD_VERSION),
    Package("standing-hold-py", HOLD_WORKFLOW, "python",
            "holds an agent for two minutes; started through the API",
            version=JOB_BUILD_VERSION),
    # 0.1.1: the trigger rule of `act` taken out again (CLOACINA-T-1246).
    # 0.1.2: the trigger rule of `act` back, now that it is met (CLOACINA-T-1246).
    # 0.1.3: it sends the events of the reactor (CLOACINA-T-1393).
    # 0.1.4: built again, as a build Job (CLOACINA-T-1414).
    # 0.1.5: its Rust target pins cloacina 0.14.
    # 0.1.6: its Rust target pins cloacina 0.15.
    # 0.1.7: its Rust target pins cloacina 0.16.
    Package("standing-driver-py", DRIVER_WORKFLOW, "python",
            "the self-driving workflow", version="0.1.7"),
    Package(PROBE_PACKAGE, PROBE_WORKFLOW, "python",
            "reports what a task can reach of another tenant; started by the self-driving workflow",
            version=JOB_BUILD_VERSION),
    Package(REACTOR_PACKAGE, REACTOR_GRAPH, "python",
            "a reactor on an agent, fed by a Kafka topic and a polling accumulator; its graph "
            "prints the ids of each firing", kind="graph",
            # The compiler builds the bundled Kafka provider (librdkafka) too,
            # as the graph runner's Kafka lane allows for.
            build_timeout_s=2400,
            version=JOB_BUILD_VERSION),
    Package(PROVIDERS_PACKAGE, PROVIDERS_WORKFLOW, "python",
            "a task for each of six providers (postgres, http, slack, fs, duckdb, pagerduty); "
            "the receiver and the tenant's table keep each start",
            # The compiler builds six providers, one cargo call for each;
            # DuckDB is built from its C++ source.
            build_timeout_s=3 * COMPILER_BUILD_TIMEOUT_S // 2,
            version=JOB_BUILD_VERSION),
    Package(MYSQL_PACKAGE, MYSQL_WORKFLOW, "python",
            "writes a row for each attempt with the mysql provider and reads the rows back",
            # The compiler builds the bundled MySQL provider too.
            build_timeout_s=2400,
            version=JOB_BUILD_VERSION),
    # 0.1.1: the iceberg member pins the provider's 0.2.0 (CLOACINA-T-1394).
    # 0.1.2: built again, as a build Job (CLOACINA-T-1414).
    Package(AWS_PACKAGE, AWS_WORKFLOW, "python",
            "tasks of the four AWS providers (s3, glue, athena, iceberg) on the AWS Emulator; "
            "each run reads back what it wrote", version="0.1.2",
            # The compiler builds four native providers, one cargo call for
            # each; each one builds the AWS SDK.
            build_timeout_s=3 * COMPILER_BUILD_TIMEOUT_S // 2),
)


class Schedule:
    """A schedule of the workload.

    `kind` is `package` for a cron trigger the package declares itself, and
    `instance` for a workflow instance the driver creates through the API.
    `cron` is the standard five-field form.
    """

    def __init__(self, workflow, cron, period_s, kind="package", instance=None,
                 catchup=None, max_active_runs=None, bind_driver_secret=False):
        self.workflow = workflow
        self.cron = cron
        self.period_s = period_s
        self.kind = kind
        self.instance = instance
        self.catchup = catchup
        self.max_active_runs = max_active_runs
        self.bind_driver_secret = bind_driver_secret


FIVE_MINUTES = "*/5 * * * *"
HOURLY = "0 * * * *"

SCHEDULES = (
    Schedule("standing_rollup", FIVE_MINUTES, 300),
    Schedule("standing_extract", FIVE_MINUTES, 300),
    # A second schedule of the same workflow: every missed fire runs, oldest
    # first, one at a time. It is the backlog the "Schedules" row judges.
    Schedule("standing_extract", FIVE_MINUTES, 300, kind="instance", instance="in_order",
             catchup="run_all", max_active_runs=1),
    Schedule("standing_archive", HOURLY, 3600),
    Schedule("standing_flaky", FIVE_MINUTES, 300),
    Schedule(PROVIDERS_WORKFLOW, FIVE_MINUTES, 300),
    Schedule(MYSQL_WORKFLOW, FIVE_MINUTES, 300),
    Schedule(AWS_WORKFLOW, FIVE_MINUTES, 300),
    Schedule(DRIVER_WORKFLOW, FIVE_MINUTES, 300, kind="instance", instance=DRIVER_INSTANCE,
             bind_driver_secret=True),
)

# `standing_flaky` fails for good, on purpose, when the minute of its fire
# time is one of these.
PLANNED_FAILURE_MINUTES = (0, 30)

# Which workflow gives evidence for which promise. A promise with an empty
# list has no work in this workload yet; the reason is in WITHOUT_EVIDENCE.
EVIDENCE = {
    "workload.agents": [],
    "workload.schedules": ["standing_rollup", "standing_extract", "standing_archive",
                           "standing_flaky", DRIVER_WORKFLOW],
    "workload.self_driving": [DRIVER_WORKFLOW],
    "publish.own_package": [DRIVER_WORKFLOW, TARGET_PY_WORKFLOW, TARGET_RUST_WORKFLOW],
    "publish.bad_build": [DRIVER_WORKFLOW, TARGET_RUST_WORKFLOW],
    "publish.step_back": [DRIVER_WORKFLOW, TARGET_PY_WORKFLOW],
    "publish.build_job": [DRIVER_WORKFLOW, TARGET_PY_WORKFLOW, TARGET_RUST_WORKFLOW],
    "publish.build_waits": [DRIVER_WORKFLOW, TARGET_PY_WORKFLOW, TARGET_RUST_WORKFLOW],
    "publish.build_ends": [DRIVER_WORKFLOW, TARGET_PY_WORKFLOW, TARGET_RUST_WORKFLOW],
    "run_once.long_task": ["standing_archive"],
    "run_once.no_free_agent": [HOLD_WORKFLOW, "standing_rollup", "standing_extract"],
    "run_once.other_replica": ["standing_rollup", "standing_extract", "standing_archive",
                               HOLD_WORKFLOW],
    "schedules.on_time": ["standing_rollup", "standing_extract", "standing_archive", HOLD_WORKFLOW],
    "schedules.interval": ["standing_rollup", "standing_extract"],
    "schedules.backlog": ["standing_extract"],
    "failure.agent_dies": ["standing_archive", HOLD_WORKFLOW],
    "failure.server_restart": ["standing_archive", HOLD_WORKFLOW, "standing_extract"],
    "failure.postgres_away": ["standing_rollup", "standing_extract", "standing_flaky"],
    "tenants.key": [DRIVER_WORKFLOW],
    "tenants.task": [PROBE_WORKFLOW, DRIVER_WORKFLOW],
    "tenants.signing": [],
    "tenants.network": [],
    "tenants.code_rust_load": [],
    "tenants.code_python_import": [],
    "tenants.code_default_chart": [],
    "tenants.code_graph_no_agent": [],
    "tenants.code_poll_trigger": [],
    "tenants.code_reactive_layer": [],
    "tenants.code_public": [],
    "tenants.code_build_role": [],
    "tenants.code_older_package": [],
    "tenants.code_pool_role": [],
    "capacity.waits": [HOLD_WORKFLOW],
    "capacity.fits": [],
    "operations.alert": ["standing_flaky"],
    "operations.audit": [DRIVER_WORKFLOW],
    "operations.backlog": [HOLD_WORKFLOW],
    "operations.retention": ["standing_rollup", "standing_extract", "standing_flaky"],
    "upgrade.in_flight": ["standing_archive", HOLD_WORKFLOW],
    "reactors.every_event": [REACTOR_GRAPH, DRIVER_WORKFLOW],
    "reactors.no_lost_firing": [REACTOR_GRAPH, DRIVER_WORKFLOW],
    "reactors.committed_offset": [REACTOR_GRAPH, DRIVER_WORKFLOW],
    "reactors.stale_epoch": [REACTOR_GRAPH],
    "providers.run_once": [PROVIDERS_WORKFLOW],
    "providers.calls": [PROVIDERS_WORKFLOW],
    "providers.retry": [PROVIDERS_WORKFLOW],
    "providers.read_back": [PROVIDERS_WORKFLOW],
    "providers.mysql_run_once": [MYSQL_WORKFLOW],
    "providers.mysql_rows": [MYSQL_WORKFLOW],
    "providers.aws_run_once": [AWS_WORKFLOW],
    "providers.aws_written_once": [AWS_WORKFLOW],
    "providers.aws_read_back": [AWS_WORKFLOW],
    "providers.service_away": [PROVIDERS_WORKFLOW, MYSQL_WORKFLOW, AWS_WORKFLOW],
    "providers.service_back": [PROVIDERS_WORKFLOW, MYSQL_WORKFLOW, AWS_WORKFLOW],
}

WITHOUT_EVIDENCE = {
    "workload.agents": "judged from the agent roster, not from a workflow",
    "capacity.fits": "no workflow of the workload names a pool; the Capacity chapter adds one",
    "tenants.signing": "shown by a scenario of the chapter tenants (CLOACINA-T-1113), "
                       "not by a workflow of the workload",
    "tenants.network": "shown by a scenario of the chapter tenants (CLOACINA-T-1113), "
                       "from pods it starts",
}
# The claims of CLOACINA-A-0019 are shown by the scenarios of the chapter
# tenant_code, on its own tenant, and two of them from Postgres's catalogue.
for _promise in [p for p in EVIDENCE if p.startswith("tenants.code_")]:
    WITHOUT_EVIDENCE[_promise] = ("shown by the scenarios of the chapter tenant_code "
                                  "(CLOACINA-T-1079), not by a workflow of the workload")
del _promise


def scheduled_workflows():
    """workflow name -> the shortest period of its schedules, in seconds."""
    out = {}
    for schedule in SCHEDULES:
        current = out.get(schedule.workflow)
        if current is None or schedule.period_s < current:
            out[schedule.workflow] = schedule.period_s
    return out


def slot_of(epoch_seconds, offset=0):
    """The slot of the self-driving cycle that a fire time falls in."""
    return (int(epoch_seconds) // SLOT_SECONDS + int(offset)) % CYCLE_SLOTS


def problems():
    """What is wrong with this description. Empty when it is sound."""
    found = []
    known = {package.workflow for package in PACKAGES} | {TARGET_PY_WORKFLOW, TARGET_RUST_WORKFLOW}
    for promise_id in promises.PROMISES:
        if promise_id not in EVIDENCE:
            found.append(f"promise {promise_id} has no line in EVIDENCE")
        elif not EVIDENCE[promise_id] and promise_id not in WITHOUT_EVIDENCE:
            found.append(f"promise {promise_id} has no workflow and no reason in WITHOUT_EVIDENCE")
    for promise_id, workflows in EVIDENCE.items():
        if promise_id not in promises.PROMISES:
            found.append(f"EVIDENCE names an unknown promise: {promise_id}")
        for workflow in workflows:
            if workflow not in known:
                found.append(f"EVIDENCE of {promise_id} names an unknown workflow: {workflow}")
    for row in promises.ROWS:
        ids = [p for p in promises.PROMISES if promises.row_of(p) == row]
        if not any(EVIDENCE.get(p) for p in ids) and row != "Workload":
            found.append(f"row {row!r} has no work to judge")
    for schedule in SCHEDULES:
        if schedule.workflow not in known:
            found.append(f"a schedule names an unknown workflow: {schedule.workflow}")
        if len(schedule.cron.split()) != 5:
            found.append(f"the cron of {schedule.workflow} does not have five fields")
        if schedule.kind == "instance" and not schedule.instance:
            found.append(f"an instance schedule of {schedule.workflow} has no name")
    for tenant in TENANTS:
        if tenant not in TENANT_OFFSETS:
            found.append(f"tenant {tenant} has no offset in the self-driving cycle")
    if HOLD_BURST <= AGENTS_PER_TENANT * AGENT_SLOTS:
        found.append("HOLD_BURST does not exceed the tenant's agent slots: the burst fills nothing")
    return found
