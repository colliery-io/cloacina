### Fixed

- **A task does not stay `Running` for ever with no claim** (CLOACINA-T-1770).
  When the write of the end of a task failed, or a recovery stopped between its
  two writes, the task could stay `Running` with an empty `claimed_by`. No
  runner took it, and its run did not end. A runner now keeps the claim of a
  task that is still `Running`, so the stale claim sweeper recovers the task. A
  runner that lost its claim no longer sets a task to `Running`.

### Upgrade notes

- **Tasks that are `Running` with no claim end as `Failed`.** The stale claim
  sweeper ends each such task 48 hours after its last write, with an
  `ABANDONED:` error, and does not run it again. After the upgrade, runs that
  have been in this state for a longer time end at the first sweep. To do the
  work, start a new run.
