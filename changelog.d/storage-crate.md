### Changed

- **The storage layer is in a new crate, `cloacina-storage`**
  (CLOACINA-T-1680). The database connections, the migrations, the data
  access layer, the database models and the error types move out of the crate
  `cloacina`. `cloacina` depends on the new crate and has the modules at their
  old paths: `cloacina::dal`, `cloacina::database`, `cloacina::models`,
  `cloacina::error` and `cloacina::context`. Its features do not change. Do
  not depend on `cloacina-storage` yourself: it has no API promise. The
  database schema does not change.

- **The log lines of the storage layer have a new target**
  (CLOACINA-T-1680): `cloacina_storage::…` in place of `cloacina::…`, for
  example `cloacina_storage::dal::unified::context`. In the programs of
  Cloacina, in `cloacina::init_logging` and in the Python runner, a `RUST_LOG`
  directive or `daemon.log_level` for `cloacina::dal`, `cloacina::database` or
  a different moved module keeps its effect. A tool that reads the target of a
  log line must know the new one.

### Changed (breaking)

- **Two traits give methods of the DAL that need the package registry**
  (CLOACINA-T-1680). For `DAL::workflow_registry` and
  `DAL::try_workflow_registry`, add `use cloacina::registry::RegistryDal;`.
  For `WorkflowPackagesDAL::task_settings_in_version`, add
  `use cloacina::registry::PackageTaskSettings;`. The calls do not change.
  `VersionTaskSettings` is now `cloacina::registry::VersionTaskSettings`; it
  was in `cloacina::dal::unified::workflow_packages`.

### Upgrade notes

- **A program that embeds `cloacina` and makes its own `EnvFilter`**
  (CLOACINA-T-1680): a directive for a module such as `cloacina::dal=debug` no
  longer matches the lines of the storage layer. Make the filter with
  `cloacina::logging::env_filter(text)` or
  `cloacina::logging::env_filter_from_env()`, or add the same directive for
  `cloacina_storage::dal`. A directive for `cloacina` with no module still
  matches those lines.
