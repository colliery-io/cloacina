"""The promises table of the behaviour suite.

One entry for each promise: its row, its sentence, and the Kairos task of the
chapter that judges it. A checker rule names the promise it judges by id. A
promise with no rule yet still shows in the report, with its chapter's task,
so the report never looks more complete than it is.

To add a promise, add a line here. To add a row, add it to `ROWS` too.
"""

from __future__ import annotations

# The order of the report. "Workload" is not a promise of the product: it
# says whether the standing workload itself is alive. When it does not hold,
# the verdicts below it have little work to judge.
ROWS = (
    "Workload",
    "Publish",
    "Run once",
    "Schedules",
    "Failure",
    "Tenants",
    "Capacity",
    "Operations",
    "Upgrade",
    "Reactors",
    "Providers",
)

# The task of each row's chapter.
CHAPTER_TASK = {
    "Workload": "CLOACINA-T-1107",
    "Publish": "CLOACINA-T-1026",
    "Run once": "CLOACINA-T-1110",
    "Schedules": "CLOACINA-T-1111",
    "Failure": "CLOACINA-T-1112",
    "Tenants": "CLOACINA-T-1113",
    "Capacity": "CLOACINA-T-1114",
    "Operations": "CLOACINA-T-1115",
    "Upgrade": "CLOACINA-T-1046",
    "Reactors": "CLOACINA-T-1393",
    "Providers": "CLOACINA-T-1394",
}

# id -> (row, sentence)
PROMISES = {
    "workload.agents": ("Workload", "Each tenant has its own agents, and they are alive."),
    "workload.schedules": ("Workload", "Each schedule of the workload has a recent run."),
    "workload.self_driving": ("Workload", "The self-driving workflow of each tenant acted recently."),
    "publish.own_package": ("Publish", "A team builds and publishes its own package with no restart."),
    "publish.bad_build": ("Publish", "A bad build leaves the running version in service."),
    "publish.step_back": ("Publish", "A team can go back a version."),
    # COLLIERY-I-0705, CLOACINA-T-1414: a package build runs as a Job.
    "publish.build_job": (
        "Publish",
        "A build runs as a Job: no compiler Deployment, and no compiler pod between builds, is "
        "left in a tenant namespace.",
    ),
    "publish.build_waits": (
        "Publish", "A build past the cap of builds waits for a free place and does not fail."),
    "publish.build_ends": (
        "Publish",
        "A build whose Job stops ends failed with its reason, or waits again; it never stays "
        "building.",
    ),
    "run_once.long_task": ("Run once", "A long task runs one time."),
    "run_once.no_free_agent": ("Run once", "A task with no free agent runs one time."),
    "run_once.other_replica": ("Run once", "A task whose result lands on another replica runs one time."),
    "schedules.on_time": ("Schedules", "A schedule fires on time while other work is slow."),
    "schedules.interval": ("Schedules", "A run knows its interval."),
    "schedules.backlog": ("Schedules", "A backlog drains in order at its limit."),
    "failure.agent_dies": ("Failure", "An agent dies mid-task and the task finishes on another agent."),
    "failure.server_restart": ("Failure", "The server restarts and runs survive."),
    "failure.postgres_away": (
        "Failure",
        "Postgres goes away for minutes and nothing is lost or doubled beyond the stated rule.",
    ),
    "tenants.key": ("Tenants", "A key of one team does nothing in another."),
    "tenants.task": ("Tenants", "A task of one team cannot read another team's packages or secrets."),
    # Decided by Dylan for the chapter of CLOACINA-T-1113 (its notes n-1, n-2).
    "tenants.signing": (
        "Tenants",
        "A package signed by a key its team trusts loads and runs; one signed by another team's "
        "key is refused.",
    ),
    "tenants.network": (
        "Tenants",
        "A pod outside the allowed set reaches neither the server API, the compiler nor Postgres.",
    ),
    # The claims of the ADR CLOACINA-A-0019, in its order. Their scenarios
    # are in the chapter tenant_code (CLOACINA-T-1079), not in the chapter of
    # this row's task.
    "tenants.code_rust_load": (
        "Tenants", "A Rust package's load-time code never runs in the server process."),
    "tenants.code_python_import": (
        "Tenants", "A Python package's import never runs in the server process."),
    "tenants.code_default_chart": (
        "Tenants", "A default chart install runs no packaged work in the server process."),
    "tenants.code_graph_no_agent": (
        "Tenants", "A reactor with no agent waits for one; the server does not run it."),
    "tenants.code_poll_trigger": (
        "Tenants", "A poll trigger's code runs on the tenant's agent, not in the server."),
    "tenants.code_reactive_layer": (
        "Tenants",
        "Native provider and Python accumulator or reactor code do not run in the server; "
        "a WASM provider runs under its grants.",
    ),
    "tenants.code_public": (
        "Tenants", "A package of public is treated the same as a package of a named tenant."),
    "tenants.code_build_role": (
        "Tenants", "A tenant's compiler holds a credential that opens only that tenant's build tables."),
    "tenants.code_older_package": (
        "Tenants",
        "A package built before the change runs after an upgrade with no publish, "
        "or is shown as not loaded with the reason.",
    ),
    "tenants.code_pool_role": (
        "Tenants", "A query from a tenant's pool on another tenant's schema is refused by Postgres."),
    "capacity.waits": ("Capacity", "Work waits when a tenant is full and runs when capacity arrives."),
    "capacity.fits": ("Capacity", "A task lands on an agent that fits it."),
    "operations.alert": ("Operations", "A failed run raises an alert."),
    "operations.audit": ("Operations", "Who did what is on record."),
    "operations.backlog": ("Operations", "The backlog and the lag are visible."),
    "operations.retention": ("Operations", "Old history is removed when retention is set."),
    "upgrade.in_flight": ("Upgrade", "The server is upgraded with runs in flight and they finish."),
    # COLLIERY-I-0704, CLOACINA-T-1393: a reactor of each tenant on an agent.
    "reactors.every_event": (
        "Reactors",
        "Each event a team produces to its topic or injects through the API reaches a firing of "
        "its reactor, at least once.",
    ),
    "reactors.no_lost_firing": (
        "Reactors",
        "No firing is lost when an agent is killed, a server replica restarts, Postgres goes "
        "away or the deployment rolls.",
    ),
    "reactors.committed_offset": (
        "Reactors", "The committed offset of each partition never passes the last stored checkpoint."),
    "reactors.stale_epoch": (
        "Reactors", "A checkpoint of a stale epoch is refused after the reactor moves to another agent."),
    # COLLIERY-I-0704, CLOACINA-T-1394: a task for each provider, in a
    # workflow of each tenant.
    "providers.run_once": (
        "Providers",
        "Each provider task of a team's workflow runs one time for each attempt, and the run "
        "ends completed.",
    ),
    "providers.calls": (
        "Providers", "A service that a provider task calls gets one call for each attempt of the task."),
    "providers.retry": (
        "Providers",
        "After an error of the service, a provider task is retried as the contract of its "
        "provider says.",
    ),
    "providers.read_back": (
        "Providers", "A provider task reads back what a provider task of the same run wrote."),
    # CLOACINA-T-1395: the mysql provider, in a workflow of its own.
    "providers.mysql_run_once": (
        "Providers",
        "Each MySQL task of a team's workflow runs one time for each attempt, and the run ends "
        "completed.",
    ),
    "providers.mysql_rows": (
        "Providers", "A MySQL task writes one row for each attempt, and the run reads the rows back."),
    # COLLIERY-I-0704, CLOACINA-T-1396: the s3, glue, athena and iceberg
    # providers on the AWS Emulator, in a workflow of each tenant.
    "providers.aws_run_once": (
        "Providers",
        "Each AWS provider task of a team's workflow runs one time for each attempt, and the run "
        "ends completed.",
    ),
    "providers.aws_written_once": (
        "Providers",
        "A completed run of the AWS provider tasks wrote one object, one table of each kind and "
        "one Iceberg snapshot for each attempt.",
    ),
    "providers.aws_read_back": (
        "Providers",
        "An AWS provider task reads back, with the id of the run, what a task of the same run "
        "wrote.",
    ),
    # A stopped service of the provider tasks (the disturbance `provider_away`).
    "providers.service_away": (
        "Providers",
        "While the service of a provider task is stopped, the task fails after the attempts of "
        "its retry policy and its run ends failed; no task of another provider changes.",
    ),
    "providers.service_back": (
        "Providers",
        "The first run that starts after a stopped service is back ends completed and reads "
        "back what it wrote.",
    ),
}


# Each kind of disturbance of the schedule (CLOACINA-T-1109), and the
# promises it puts to the test. The report shows them next to each
# disturbance; the runner refuses a kind that is not here.
DISTURBANCE_TESTS = {
    "kill_agent": ("failure.agent_dies", "run_once.long_task", "reactors.no_lost_firing",
                   "reactors.stale_epoch", "providers.run_once", "providers.mysql_run_once",
                   "providers.aws_run_once"),
    "restart_server": ("failure.server_restart", "run_once.other_replica", "schedules.on_time",
                       "reactors.no_lost_firing", "providers.run_once",
                       "providers.mysql_run_once", "providers.aws_run_once",
                       "publish.build_ends"),
    "postgres_away": ("failure.postgres_away", "schedules.backlog", "reactors.no_lost_firing",
                      "providers.run_once", "providers.mysql_run_once",
                      "providers.aws_run_once", "publish.build_ends"),
    "fill_capacity": ("capacity.waits", "run_once.no_free_agent", "schedules.on_time"),
    "provider_away": ("providers.service_away", "providers.service_back", "providers.run_once",
                      "providers.mysql_run_once", "providers.aws_run_once"),
}


def row_of(promise_id):
    return PROMISES[promise_id][0]


def sentence_of(promise_id):
    return PROMISES[promise_id][1]


def problems():
    """What is wrong with the table itself. Empty when it is sound."""
    found = []
    for promise_id, (row, sentence) in PROMISES.items():
        if row not in ROWS:
            found.append(f"promise {promise_id}: row {row!r} is not in ROWS")
        if not sentence.endswith("."):
            found.append(f"promise {promise_id}: the sentence does not end with a full stop")
    for row in ROWS:
        if row not in CHAPTER_TASK:
            found.append(f"row {row!r} has no chapter task")
    for kind, tested in DISTURBANCE_TESTS.items():
        for promise_id in tested:
            if promise_id not in PROMISES:
                found.append(f"disturbance {kind} tests an unknown promise: {promise_id}")
    return found
