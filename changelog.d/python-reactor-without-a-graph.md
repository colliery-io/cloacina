### Added

- **`cloacinactl reactor list`** shows the reactors with their health, their
  fires, their owner agent, their epoch and the time of the last report. The
  last known health of a stale reactor is under its row (CLOACINA-T-1736,
  CLOACINA-T-1384).

### Fixed

- **A Python package with a reactor and no graph runs on an agent**
  (CLOACINA-T-1736). On a server without `--single-trust` such a reactor never
  ran, and a workflow that subscribed to it never started. The same was true
  for a graph that binds to the reactor of such a package.
- **A reactor that its agent cannot run shows the reason** (CLOACINA-T-1736).
  The API, `cloacinactl reactor list` and the web UI show the reactor as
  `failed` with the error, the number of failures in a row and the time of the
  next try. Before, it showed as `starting` or `stale`, and only the log of the
  agent had the reason.
  - **Changed behavior:** after a load that failed, the agent waits up to 5
    minutes before the next try, not 30 seconds. The time of the load no longer
    counts as time that the reactor ran, so an import that hits its time limit
    is not tried again after 1 second each time.

### Upgrade notes

- An agent of 0.15.0 cannot run a Python reactor with no graph, and it does not
  report why a reactor failed (CLOACINA-T-1736). The server still gives it such
  a reactor, which then shows as `starting`. Upgrade the agents with the server.
