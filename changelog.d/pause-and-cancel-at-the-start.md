### Fixed

- **A pause holds a run that is about to start** (CLOACINA-T-1772). A cron
  schedule, a backfill, a poll trigger, a reactor or the cron recovery read the
  pause and then started the run. A pause between the two did not hold that
  run. The transaction that creates the run now reads the pause of the workflow
  and of the schedule. The fire waits, and its run starts after the resume. A
  run that a person starts does not change.
- **`execute()` returns when its run is cancelled** (CLOACINA-T-1772). A caller
  that waited for a run that a person cancelled waited until
  `workflow_timeout`, one hour by default. The call now returns the result of
  the run, with the status `Cancelled`.
