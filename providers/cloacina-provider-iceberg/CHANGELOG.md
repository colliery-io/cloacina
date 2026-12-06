# Changelog — cloacina-provider-iceberg

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.0] - UNRELEASED

### Fixed

- The catalog that the members keep is now one for each tokio runtime, not
  one for the process (CLOACINA-T-1405). A catalog keeps its connections,
  and a connection stops when the runtime that opened it stops. A call from
  a different runtime could get such a connection and fail with `hyper`'s
  `DispatchGone` ("runtime dropped the dispatch task"). A loaded provider
  has one runtime; the host can stop it, and the next call starts a new
  one. `tokio` (feature `rt`) is now a dependency of the library, for the
  id of the runtime.

### Added

- The first version (CLOACINA-T-1342, COLLIERY-I-0697). A native provider
  for Apache Iceberg tables in the Glue Data Catalog, on the `iceberg` and
  `iceberg-catalog-glue` crates 0.11.0 (Apache-2.0, pinned). No REST
  catalog.
- Task member `list_snapshots`: puts the snapshots of a table in the
  context (id, parent, sequence number, time, operation, summary), oldest
  first by sequence number, with a cap (`max_snapshots`); over the cap the
  task fails.
- Trigger member `new_snapshot`: fires when the table's current snapshot
  comes after the one in its cursor (sequence number, then time). The first
  poll stores the current snapshot and does not fire. Commits between two
  polls fire once, with `new_snapshot_ids`. A rollback moves the cursor
  without a fire.
- A table or database that is not there fails with a message that names
  both.
- The metadata files are read from S3 through the AWS SDK's S3 client, made
  as in `cloacina-provider-s3` (iceberg's public storage traits), not
  through the catalog's own OpenDAL storage. TLS and credentials work as in
  the other AWS providers.
- Config of each member: `region`, `endpoint`, `catalog_id`, `warehouse`,
  `database`, `table`.
- Credentials come only from the SDK's default chain. The provider reads no
  credential variable and puts no key in the catalog properties.
- `aws-sdk-glue` is pinned to 1.191.0, the version that the AWS Emulator
  smoke test runs, so the build has one Glue SDK.
- Feature `fixture` and binary `iceberg_fixture`: make a table and commit
  snapshots with Parquet data files, for the tests and the certify harness.
  Not for workflows.
- Core (`cloacina-macros`, `cloacina-constructor-contract`) is a path
  dependency until the release with the async provider contract.
