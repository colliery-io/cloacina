### Fixed

- **A trigger fired by hand names each workflow that did not start**
  (CLOACINA-T-1721). When the server could not load a workflow of the
  trigger, or its start failed, `cloacinactl trigger fire`, the web UI and
  the fire route left it out with no word. The new field `not_started` names
  it, with the code and the reason.
  - **Changed behavior:** a fire that starts no workflow is an error, not
    `200` with `fired: 0`. The code is `workflow_not_loaded` (404) or
    `execution_failed` (400), as for `workflow run`.
