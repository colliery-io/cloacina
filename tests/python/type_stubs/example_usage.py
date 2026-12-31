"""A small program that uses the public API of cloaca (CLOACINA-T-1584).

`test_scenario_35_type_stubs.py` runs `mypy --strict` on this file. The file
is not run: it is a type check of the stubs only.
"""

from typing import Any

import cloaca


def build_workflow() -> cloaca.Workflow:
    with cloaca.WorkflowBuilder("typed_example") as builder:
        builder.description("A workflow for the type check")

        @cloaca.task(id="extract", retry_attempts=2)
        def extract(context: cloaca.Context) -> cloaca.Context:
            context.set("rows", [1, 2, 3])
            return context

        @cloaca.task(
            id="load",
            dependencies=["extract"],
            trigger_rules=cloaca.all_of(cloaca.task_success("extract")),
        )
        def load(context: cloaca.Context) -> cloaca.Context:
            rows: Any = context.get("rows", [])
            context["count"] = len(rows)
            return context

    return builder.build()


def retry_policy() -> cloaca.RetryPolicy:
    return (
        cloaca.RetryPolicy.builder()
        .max_attempts(3)
        .initial_delay(0.5)
        .backoff_strategy(cloaca.BackoffStrategy.exponential(2.0))
        .retry_condition(cloaca.RetryCondition.transient_only())
        .with_jitter(True)
        .build()
    )


def run(database_url: str) -> str:
    config = cloaca.DefaultRunnerConfig(max_concurrent_tasks=4)
    config.db_pool_size = 5
    with cloaca.DefaultRunner.with_config(database_url, config) as runner:
        result: cloaca.WorkflowResult = runner.execute(
            "typed_example", cloaca.Context({"source": "typing"})
        )
        read_back: cloaca.WorkflowResult = runner.get_execution_result(result.execution_id)
        attempts: dict[str, int] = {t.task_name: t.attempt_count for t in read_back.task_results}
        print(attempts)
        count: Any = result.final_context.get("count")
        return f"{result.status}: {count}"


def namespace() -> bool:
    ns = cloaca.TaskNamespace("public", "embedded", "typed_example", "load")
    return ns.parent().task_id == "" and ns == cloaca.TaskNamespace.from_string(str(ns))


def subscription() -> cloaca.ReactorSubscription:
    return cloaca.reactor("pricing", when="true")


__all__ = ["build_workflow", "namespace", "retry_policy", "run", "subscription"]
