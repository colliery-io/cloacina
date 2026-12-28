### Fixed

- **A trigger fired by hand starts no paused workflow** (CLOACINA-T-1711).
  `cloacinactl trigger fire`, the web UI and the fire route started a run of a
  paused workflow. A fire now skips it, starts the other workflows of the
  trigger and names the skipped ones in the new field `skipped_paused`. When
  every workflow of the trigger is paused, the server refuses the fire with
  `409 workflow_paused`, as it does for `workflow run`.
