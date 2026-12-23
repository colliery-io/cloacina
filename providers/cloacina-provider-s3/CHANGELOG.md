# Changelog — cloacina-provider-s3

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.0] - UNRELEASED

### Changed

- Core from crates.io: `cloacina-macros` and
  `cloacina-constructor-contract` "0.15", not by path; the certify
  harness names `cloacina` "0.15". First publish, in the provider wave
  2026.12. No behavior or config-schema change (CLOACINA-T-1593).

### Added

- `fire_on_existing` defaults to `false`: a consumer may leave it out
  (CLOACINA-T-1364).
- The first version (CLOACINA-T-1339, COLLIERY-I-0697). A native provider on
  the AWS SDK for Rust, with the S3 features it needs only.
- Task members `get_object`, `put_object`, `list`, `copy`, `delete`,
  `presign_get` and `presign_put`; trigger member `new_objects`.
- Config of each member: `region`, `bucket`, `prefix`, `endpoint`, and the
  fields of the member. Keys in params and in the context are relative to
  `prefix`.
- `get_object` puts an object of 1 MiB or less in the context, and writes a
  larger one to a file under `output_dir`.
- `new_objects` keeps the last key that fired in its cursor
  (`{"last_key": ...}`). It sees only keys that sort after the cursor.
- `new_objects` config `fire_on_existing`. With no cursor and an empty
  `start_after`, `false` makes the first poll store the newest key under the
  prefix and not fire; `true` makes it fire on the keys already there.
- Credentials come only from the SDK's default chain. The provider reads no
  credential variable.
- Core (`cloacina-macros`, `cloacina-constructor-contract`) is a path
  dependency until the release with the async provider contract.
