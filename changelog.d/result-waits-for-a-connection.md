### Fixed

- **The result of a task waits for a database connection** (CLOACINA-T-1766).
  When the pool had no free connection at the end of a task, the task was
  `Failed`, with no new try. The engine now does the write again for up to 60
  seconds. When the save fails for good, the retry policy of the task decides
  on the next attempt. The metric `cloacina_tasks_total` counts such a failure
  with the reason `infrastructure`.
