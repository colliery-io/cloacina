### Fixed

- **A write on SQLite waits for another writer, and does not fail at once with
  "database is locked"** (CLOACINA-T-1705). A transaction that read a row and
  then wrote it failed when another connection wrote at the same moment,
  although SQLite is set to wait up to 30 seconds. Each transaction that writes
  now takes the write lock at its start. Two of these failures had an effect on
  security: a failed login did not count for the lockout, and the runs of a
  package went on after an operator revoked its signing key. PostgreSQL does not
  change.
- **The delete of a schedule with many runs lets other writers in on SQLite**
  (CLOACINA-T-1705). It deletes the links to the runs 1000 at a time. Before, one
  statement deleted all of them and held the only writer of the database for its
  full time. PostgreSQL does not change.

### Added

- `cloacina::database::WriteTransaction`, for a query of your own that writes in
  a transaction. It opens a plain transaction on PostgreSQL and an immediate one
  on SQLite.
