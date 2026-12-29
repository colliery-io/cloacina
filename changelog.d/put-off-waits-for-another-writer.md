### Fixed

- **A task that waits for an agent keeps its reason and its delay on SQLite**
  (CLOACINA-T-1369). When another connection wrote to the database at the same
  moment, the put-off of the task failed at once with "database is locked". The
  task then showed no reason for its wait, and its next dispatch came with no
  delay. The put-off now waits for the other writer. PostgreSQL does not change.
