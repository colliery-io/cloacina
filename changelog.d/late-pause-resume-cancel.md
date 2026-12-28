### Changed

- **A cancel of an execution that has ended is an error in the library**
  (CLOACINA-T-1704). `WorkflowExecution::cancel` and
  `DefaultRunner::cancel_execution` returned `Ok` when the execution had ended
  or did not exist. They now return an error that names its status. The HTTP
  route does not change: it answers `cancelled: false` with the status.

### Fixed

- **A late pause, resume or cancel does not undo the end of an execution**
  (CLOACINA-T-1704). An execution that ended at the moment of a pause could
  show `Paused` over `Completed`, and a resume could put `Running` over
  `Cancelled`. Each write now goes over the statuses it is valid for only, and
  a late one is refused with the status it found. On PostgreSQL the answer to
  a cancel at the end of a run gave the status from before the end. On SQLite
  such a cancel could fail with "database is locked".
- **The recovery of a stale claim does not start a task that has ended**
  (CLOACINA-T-1704). A task that ended while the sweeper recovered it could go
  back to `Ready` or to `Failed`.
