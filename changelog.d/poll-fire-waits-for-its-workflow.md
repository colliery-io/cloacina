### Fixed

- **An upload does not lose the fire of a poll trigger** (CLOACINA-T-1713).
  When a trigger fired between the unload of the old version and the load of
  the new one, the run could not start, and the fire of a trigger with no
  cursor was lost. The fire now waits for the load, then starts one run. A
  trigger with a cursor still sees the same rows at its next poll.
