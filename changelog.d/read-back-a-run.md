### Added

- **A Python program reads back what a run did** (CLOACINA-T-1613).
  `WorkflowResult` has `execution_id` and `task_results`: one `TaskResult` for
  each task, with its status, its times, its error and `attempt_count`.
  `DefaultRunner.get_execution_result(execution_id)` gives the result of an
  execution by its id, also when a schedule or a trigger started it.
- **The event of a retry has the error of the failed attempt**
  (CLOACINA-T-1613). The data of a `task_retry_scheduled` event has `error`,
  as the data of a `task_failed` event has. `cloacinactl execution events`
  shows it in the `DATA` column.
