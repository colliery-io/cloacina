### Changed

- **The storage layer is in a new crate, `cloacina-storage`**
  (CLOACINA-T-1680). The database connections, the migrations, the data
  access layer, the database models and the error types move out of the crate
  `cloacina`. `cloacina` depends on the new crate and has the modules at their
  old paths: `cloacina::dal`, `cloacina::database`, `cloacina::models`,
  `cloacina::error` and `cloacina::context`. Its features do not change. Do
  not depend on `cloacina-storage` yourself: it has no API promise. The
  database schema does not change.

### Changed (breaking)

- **Two traits give methods of the DAL that need the package registry**
  (CLOACINA-T-1680). For `DAL::workflow_registry` and
  `DAL::try_workflow_registry`, add `use cloacina::registry::RegistryDal;`.
  For `WorkflowPackagesDAL::task_settings_in_version`, add
  `use cloacina::registry::PackageTaskSettings;`. The calls do not change.
  `VersionTaskSettings` is now `cloacina::registry::VersionTaskSettings`; it
  was in `cloacina::dal::unified::workflow_packages`.
