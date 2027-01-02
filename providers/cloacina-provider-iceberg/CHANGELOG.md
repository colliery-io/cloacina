# Changelog — cloacina-provider-iceberg

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.3.0] - UNRELEASED

### Changed

- Core 0.16 and fidius 0.7.0: `cloacina-macros` and `cloacina-constructor-contract`
  "0.16", `fidius-core` and `fidius-macro` "=0.7.0". The library has plugin
  ABI 700, so it loads on cloacina 0.16 and not on 0.15. On cloacina 0.15,
  stay on 0.2.0. That is why this is a new minor version. A package that
  names 0.2.0 must name this version before cloacina 0.16 can build it
  (CLOACINA-T-1734). No behavior or config-schema change.

## [0.2.0] - UNRELEASED

### Changed

- Core from crates.io: `cloacina-macros` and
  `cloacina-constructor-contract` "0.15", not by path; the certify
  harness names `cloacina` "0.15". First publish, in the provider wave
  2026.12. No behavior or config-schema change (CLOACINA-T-1593).

### Added

- Task member `append_rows` (CLOACINA-T-1405): appends the rows of the
  context (`rows`, a list of objects from column name to value) to a table.
  It writes one Parquet data file to S3 and commits one snapshot (a fast
  append) through the Glue catalog, with the data file writer and the
  transaction of the `iceberg` crate. Athena takes no part. Context out:
  `database`, `table`, `snapshot_id`, `row_count`, `committed`,
  `data_files`, `metadata_location`.
- The column types that `append_rows` writes: boolean, int, long, float,
  double, date, timestamp and string. A table with a column of a different
  type, or with partitions, is refused. `timestamptz` is not in the list:
  the Glue catalog of `iceberg-catalog-glue` 0.11.0 refuses each commit to
  a table with such a column. Rows that do not match
  the table fail the task before a file is written.
- `append_key` (context, optional): the snapshot keeps it in its summary as
  `cloacina.append-key`. A run whose key is in a snapshot of the table
  commits nothing and gives that snapshot. With no key, a second attempt of
  a task appends its rows again.
- A commit that a different writer wins is tried again on the new state of
  the table (the table properties `commit.retry.*`). When each try loses,
  the task fails with a message that has "commit conflict". The table then
  has no snapshot of the run; the data file of the run stays in S3.
- The append does not read the manifests of the table: the name of its data
  file is new for each run, so the duplicate check of the fast append is
  off.
- On the AWS Emulator 1.0.1031, Athena does not read and does not insert
  into a table after `append_rows` (or any writer on the `iceberg` crate)
  committed to it: its query engine does not read the manifest list of that
  snapshot. `list_snapshots`, `new_snapshot` and the scan of the `iceberg`
  crate read it. The emulator tests hold this fact.
- `arrow-array`, `parquet` and `uuid` are dependencies of the library now.
  The feature `fixture` appends with the same code as the member.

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
