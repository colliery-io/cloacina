### Fixed

- **The start of a task does not undo a pause or a cancel**
  (CLOACINA-T-1633). When the scheduler had chosen a task and the execution
  was paused or cancelled before the executor started the task, the executor
  wrote `Running` over the new status. The pause was lost, and a resume
  failed with "Cannot resume workflow with status 'Running'". The executor
  now writes `Running` only over `Pending`.
- **A build claim on SQLite waits for another writer** (CLOACINA-T-1633). A
  claim could fail with "database is locked" when another connection wrote
  between its read and its update. The claim now takes the write lock first.
- **`cloacina-server` names the port it listens on** (CLOACINA-T-1633). With
  `--bind` on port 0 the start line gave port 0; it now gives the port that
  the system chose.
