### Fixed

- **A run keeps the schedule that started it** (CLOACINA-T-1640). A delete
  of a schedule took the origin of each run that it had started:
  `cloacinactl execution list` showed `-`, and `trigger` was `null` in the
  API. This happened when a new version of a package did not declare a
  trigger or changed its cron expression, and after the delete of a workflow
  instance.
  - The run now stores its schedule at the fire: the id, the type, the
    workflow, the trigger name, the cron expression and the fire time.
    Migration 118 adds the columns to `workflow_executions` on both
    backends, and fills them in for each run whose schedule still exists.
  - **Changed behavior:** `trigger` of an execution has the values from the
    time of the fire. A later change of the name of the schedule does not
    show on an older run.
  - The execution page of the web UI shows the name of a deleted trigger
    with no link (CLOACINA-T-1720).

### Upgrade notes

- Migration `118_cloacina_t_1640_execution_schedule_origin` adds six nullable
  columns to `workflow_executions`, on both backends (CLOACINA-T-1640). It
  fills them in with one update of each run whose schedule still exists, so
  the first start on a database with many scheduled runs takes longer. A
  server of the release before keeps working on the new schema.
