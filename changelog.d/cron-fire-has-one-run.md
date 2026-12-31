### Fixed

- **A cron fire has one run, also when the server is killed** (CLOACINA-T-1765).
  When the server was killed just after it started the run of a cron fire or of
  a backfill interval, the cron recovery started a second run for the same fire
  time. It now finds the run that exists and links it to the fire.
  - The run of a cron fire has the id of its row in `schedule_executions`.
  - For executor implementations: `WorkflowExecutor` has the new method
    `execute_as`. It has a default, so an implementation from before still
    compiles.
- **A cron fire whose start the database refuses is not lost**
  (CLOACINA-T-1764). The scheduler closed such a fire with no run. The cron
  recovery now starts it, from 10 minutes after the fire was taken. The same
  holds for a fire whose package was unloaded just before the start, when
  another server had already taken a later fire.
- **A recovered cron run has the params of its schedule** (CLOACINA-T-1764).
  The cron recovery started the run of a named instance with no params, and
  without the priority of the schedule.
