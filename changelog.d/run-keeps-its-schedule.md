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
    backends.
  - A run from before the upgrade shows its schedule as long as the schedule
    exists. The delete of the schedule then stores it on the run.
  - **Changed behavior:** `trigger` of an execution has the values from the
    time of the fire. A later change of the name of the schedule does not
    show on an older run.
  - The execution page of the web UI shows the name of a deleted trigger
    with no link (CLOACINA-T-1720).

### Upgrade notes

- Migration `118_cloacina_t_1640_execution_schedule_origin` adds six nullable
  columns to `workflow_executions`, on both backends (CLOACINA-T-1640,
  CLOACINA-T-1722). It fills nothing in, so its time does not grow with the
  number of runs: with 5 million runs, migrations 118 and 119 together took
  less than 1 second. On PostgreSQL they need an exclusive lock on
  `workflow_executions` and `workflow_packages`. They wait for each open
  transaction that uses these tables, and new reads and writes of the tables
  wait behind them. So end long transactions, such as a `pg_dump`, before the
  upgrade. A server of the release before keeps working on the new schema.
- The delete of a schedule takes longer when it started many runs before the
  upgrade: 30 seconds to 3 minutes for 1 million runs (CLOACINA-T-1722). This is also so when a new version of a
  package removes a trigger. The server copies the schedule to these runs in
  pages of 1000, and other work goes on.
