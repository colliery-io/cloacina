### Fixed

- **A fire of a poll trigger waits for a subscribing workflow of another
  package that is unloaded at that moment** (CLOACINA-T-1729). Before, that
  workflow lost the fire. The server now starts its execution after the load,
  one for each fire, in order. The other workflows of the trigger do not wait.
- A fire of a poll trigger no longer starts a subscribing workflow that is
  paused. The fire waits for the resume (CLOACINA-T-1729).
