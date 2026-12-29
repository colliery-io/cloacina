### Fixed

- **A `WorkflowBuilder` in the module of a Python package no longer replaces
  code of another tenant or package** (CLOACINA-T-1731). On a server with
  `--single-trust`, and on a daemon, each such workflow was registered as
  `public::embedded::<name>`. When two tenants used the same name, a trigger of
  one tenant ran the code of the other. With the arguments `tenant=` and
  `package=`, a package could replace the tasks of any other package, also
  after its delete. Now the workflow belongs to the package that loads and to
  its tenant, the arguments have no effect, and the delete of the package takes
  the workflow away.

  A package that is in service continues to load. A new version whose module
  uses `cloaca.WorkflowBuilder` is refused: the build fails and says to use
  `@cloaca.task` functions, with `workflow_name` in `package.toml`. Embedded use
  of `WorkflowBuilder` does not change.

### Upgrade notes

- On a server with `--single-trust`, and on a daemon, an open run of a workflow
  that a `WorkflowBuilder` in a Python package makes does not go on after the
  upgrade: its tasks have a new namespace (CLOACINA-T-1731). Let these runs end
  before the upgrade, or cancel them after it. New runs are not affected, and
  runs of the workflow in `package.toml` are not affected.
