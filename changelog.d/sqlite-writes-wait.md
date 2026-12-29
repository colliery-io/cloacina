### Fixed

- **A write on SQLite waits for another writer in place of a failure with
  "database is locked"** (CLOACINA-T-1705). A transaction that read a row and then
  wrote it failed at once when another connection wrote in between, although
  SQLite is set to wait up to 30 seconds. Each transaction that writes now takes the write lock at its
  start. Some of these failures lost something without a retry: a failed login
  did not count for the lockout, and the runs of a package whose key an operator
  revoked were not cancelled.
- **The delete of a schedule with many runs lets other writers in on SQLite**
  (CLOACINA-T-1705). It deletes the history of the schedule 1000 rows at a time. Before,
  one statement held the only writer of the database, for more than a minute
  with a million runs, and other writes failed.

### Added

- `cloacina::database::WriteTransaction`, for a query of your own that writes in
  a transaction: a plain transaction on PostgreSQL and an immediate one on SQLite.
