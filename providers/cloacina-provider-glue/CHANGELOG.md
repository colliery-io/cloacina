# Changelog — cloacina-provider-glue

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.2.0] - UNRELEASED

### Changed

- Core 0.16 and fidius 0.7.0: `cloacina-macros` and `cloacina-constructor-contract`
  "0.16", `fidius-core` and `fidius-macro` "=0.7.0". The library has plugin
  ABI 700, so it loads on cloacina 0.16 and not on 0.15. On cloacina 0.15,
  stay on 0.1.0. That is why this is a new minor version. A package that
  names 0.1.0 must name this version before cloacina 0.16 can build it
  (CLOACINA-T-1734). No config-schema change.

### Fixed

- The SDK client that the members keep is now one for each tokio runtime, not
  one for the process (CLOACINA-T-1407).

## [0.1.0] - UNRELEASED

### Changed

- Core from crates.io: `cloacina-macros` and
  `cloacina-constructor-contract` "0.15", not by path; the certify
  harness names `cloacina` "0.15". First publish, in the provider wave
  2026.12. No behavior or config-schema change (CLOACINA-T-1593).

### Added

- The first version (CLOACINA-T-1341, COLLIERY-I-0697). A native provider on
  the AWS SDK for Rust, with the Glue features it needs only, for the Glue
  Data Catalog. No member for Glue jobs, crawlers or Glue triggers.
  `aws-sdk-glue` is pinned to 1.191.0, the version that the AWS Emulator
  smoke test runs.
- Task members `create_database` and `create_table`: each succeeds when the
  same database or table is there (`created` false), and fails when one with
  other settings is there. Tables are external, over S3, in `parquet`,
  `csv`, `json` or `orc`.
- Task member `update_table_schema`: sets the columns of a table and puts
  the new `version_id` and `previous_version_id` in the context. The update
  names the version that it read, so a concurrent change fails the task.
- Task member `get_table_schema`: puts the columns, partition keys,
  location, format and version of a table in the context.
- Task members `add_partitions` (existing partitions are reported, not an
  error) and `list_partitions` (with a filter expression and a cap; over the
  cap the task fails).
- Trigger member `schema_changed`: fires when a table gets a version with
  another schema. The cursor holds the version id and a schema hash. The
  first poll stores the current version and does not fire.
- Columns and partitions come from the config as JSON text, or from the
  context (`new_columns`, `partition_values`).
- Config of each member: `region`, `endpoint`, `catalog_id`, and the
  member's own fields.
- Credentials come only from the SDK's default chain. The provider reads no
  credential variable.
- Core (`cloacina-macros`, `cloacina-constructor-contract`) is a path
  dependency until the release with the async provider contract.
