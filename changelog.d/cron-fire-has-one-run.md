### Fixed

- **A cron fire has one run, also when the server is killed** (CLOACINA-T-1765).
  When the server was killed just after it started the run of a cron fire or of
  a backfill interval, the cron recovery started a second run for the same fire
  time. It now finds the run that exists and links it to the fire.
  - The run of a cron fire has the id of its row in `schedule_executions`.
  - For executor implementations: `WorkflowExecutor` has the new method
    `execute_as`. It has a default, so an implementation from before still
    compiles.
