### Fixed

- **A call with no answer no longer stops the fleet control loop**
  (CLOACINA-T-1701). Each step of the loop now has a limit of 5 minutes, and
  the server waits at most 60 s for an answer of the Kubernetes API. The log
  names the step, the loop goes on with the next tenant, and the fleet lock is
  free after the tick. Before, a call to the Kubernetes API or to the database
  that got no answer stopped the builds, the agents and the scaling on all
  replicas until a restart, with no log line.
- **The fleet lock is free after a failed unlock** (CLOACINA-T-1701). The
  server closes the database connection that still holds the lock. A replica
  that does not get the lock for 10 minutes logs the database session that
  holds it.
- **A new database connection has a limit of 30 s** (CLOACINA-T-1701), as the
  wait for a free connection of the pool has.
