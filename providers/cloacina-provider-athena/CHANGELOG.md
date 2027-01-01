# Changelog — cloacina-provider-athena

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

- The first version (CLOACINA-T-1340, COLLIERY-I-0697). A native provider on
  the AWS SDK for Rust, with the Athena features it needs only.
  `aws-sdk-athena` is pinned to 1.133.0: the AWS Emulator that the tests use
  refuses the request format of 1.134.0.
- Task member `run_query`: starts a query and waits for it. The result stays
  on S3; the context gets `result_location`, `result_bucket`, `result_key`
  (also as `object_key`, for `get_object` of `cloacina-provider-s3`),
  `query_execution_id`, `state` and `data_scanned_bytes`. A failed or
  cancelled query fails the task with Athena's reason. After `timeout_secs`
  the member stops the query and fails the task.
- Trigger member `query_returns_rows`: runs its query on each poll and fires
  when the first page of the result has a row. No cursor.
- Config of each member: `region`, `endpoint`, `workgroup`, `database`,
  `output_location`, `query`, `timeout_secs`.
- Credentials come only from the SDK's default chain. The provider reads no
  credential variable.
- Core (`cloacina-macros`, `cloacina-constructor-contract`) is a path
  dependency until the release with the async provider contract.
