"""
Scenario 36: a program reads back what a run did (CLOACINA-T-1613).

The result of a run has the execution id and the result of each task, with
the number of attempts. The runner reads the same result again by the id, also
for a run that a schedule started.
"""

import time
import uuid

import cloaca
import pytest


def _by_task(result):
    return {task.task_name.split("::")[-1]: task for task in result.task_results}


class TestReadBack:
    def test_a_result_gives_the_attempts_of_each_task(self, shared_runner):
        with cloaca.WorkflowBuilder("read_back_retry") as builder:
            builder.description("The first task fails two times")

            @cloaca.task(
                id="flaky", retry_attempts=3, retry_delay_ms=50, retry_jitter=False
            )
            def flaky(context):
                if context.attempt < 3:
                    raise RuntimeError(f"no route (attempt {context.attempt})")
                return context

            @cloaca.task(id="last", dependencies=["flaky"], retry_attempts=1)
            def last(context):
                raise RuntimeError("disk full")

        result = shared_runner.execute("read_back_retry", cloaca.Context({}))

        assert str(uuid.UUID(result.execution_id)) == result.execution_id
        tasks = _by_task(result)
        assert set(tasks) == {"flaky", "last"}
        assert tasks["flaky"].status == "Completed"
        assert tasks["flaky"].attempt_count == 3
        assert tasks["flaky"].start_time <= tasks["flaky"].end_time
        assert tasks["last"].status == "Failed"
        assert tasks["last"].attempt_count == 1
        assert "disk full" in tasks["last"].error_message

        again = shared_runner.get_execution_result(result.execution_id)
        assert again.execution_id == result.execution_id
        assert again.status == result.status
        assert _by_task(again)["flaky"].attempt_count == 3

    def test_an_id_with_no_execution_is_an_error(self, shared_runner):
        with pytest.raises(ValueError, match="Invalid execution ID"):
            shared_runner.get_execution_result("run-7")
        with pytest.raises(ValueError, match="Failed to read the execution result"):
            shared_runner.get_execution_result(str(uuid.uuid4()))

    def test_a_scheduled_run_is_read_by_its_id(self, run_db_url):
        with cloaca.WorkflowBuilder("read_back_scheduled") as builder:
            builder.description("A schedule starts it")

            @cloaca.task(id="mark")
            def mark(context):
                context.set("marked", True)
                return context

        config = cloaca.DefaultRunnerConfig(cron_poll_interval_seconds=1)
        with cloaca.DefaultRunner.with_config(run_db_url, config) as runner:
            schedule = runner.register_cron_workflow(
                "read_back_scheduled", "* * * * * *", "UTC"
            )
            result = None
            end = time.monotonic() + 60
            while time.monotonic() < end:
                # The newest run can be active still: look at all of them.
                ids = [
                    row["workflow_execution_id"]
                    for row in runner.get_cron_execution_history(schedule)
                    if row["workflow_execution_id"]
                ]
                results = [runner.get_execution_result(run) for run in ids]
                result = next((r for r in results if r.status == "Completed"), None)
                if result:
                    break
                time.sleep(0.5)
            runner.delete_cron_schedule(schedule)

        assert result is not None, "no scheduled run completed in 60 seconds"
        assert result.final_context.get("marked") is True
        assert _by_task(result)["mark"].attempt_count == 1
