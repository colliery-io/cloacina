### Fixed

- **A database error does not lose the fire of a poll trigger**
  (CLOACINA-T-1747). Before, one failed read of the subscribing workflows lost
  the fire for each of them, and one failed start lost it for that workflow,
  with only a warning in the log. A trigger with no cursor lost the fire for
  its own workflow too. The server now keeps the fire and tries again, for 10
  minutes for a refused start. Each workflow gets one execution for each fire.
- A start that cannot work now writes an error that names the trigger and the
  workflow. Before, it was a warning.
