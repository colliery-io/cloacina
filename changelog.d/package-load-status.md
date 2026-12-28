### Added

- **A package version has a load status** (CLOACINA-T-1665). The workflow
  list, the workflow detail and the versions list have `load_status`
  (`waiting`, `loaded` or `failed`) and `load_error`. `cloacinactl package
  versions` shows the version in service as `loading` or `not loaded` with the
  reason, `package list` has a `LOAD` column, and the web UI marks the
  package.

### Fixed

- **A version that built and did not load no longer looks like one in
  service** (CLOACINA-T-1665). A first version whose load failed was `active`
  with no reason, and only the server log had the error. A run start now gives
  the reason too.
  - **Changed behavior:** the server tries a failed load again after 5, 10, 20
    seconds and so on, up to 5 minutes, not on each pass. It tries at once after
    another package loads, and after `cloacinactl package activate` of the
    version. The log has the error one time for each reason, not on each pass.
  - When a server restarts between the build of a new version and its first
    load, and that load fails, the server goes back to the version that was in
    service before. When the load passes, the schedules of the triggers that the
    new version does not declare go away.
  - For implementations of the library traits: `WorkflowRegistry` has the new
    methods `record_load`, `versions_with_load_error` and
    `version_in_service_before`, and `CronWorkflowRegistrar` has
    `schedule_ids_of_triggers`. Each has a default, so an implementation from
    before still compiles.

### Upgrade notes

- Migration `119_cloacina_t_1665_package_load_state` adds two nullable columns,
  `loaded_at` and `load_error`, to `workflow_packages`, on both backends
  (CLOACINA-T-1665). It fills nothing in: a version in service is `waiting`
  until a server of this release loads it. A server of the release before keeps
  working on the new schema and does not write the columns.
