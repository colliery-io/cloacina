### Fixed

- **An upload does not lose the fire of a poll trigger** (CLOACINA-T-1713).
  When a new version of a package unloaded the workflow while its trigger was
  polled, the run could not start, and the fire of a trigger with no cursor
  was lost. The fire now waits for the load, then starts one run. A trigger
  with a cursor still sees the same rows at its next poll.
