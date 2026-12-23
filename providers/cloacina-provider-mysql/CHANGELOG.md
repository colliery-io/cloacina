# Changelog — cloacina-provider-mysql

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.0] - UNRELEASED

### Changed

- Core from crates.io: `cloacina-macros`, `cloacina-constructor-contract`
  and `cloacina-tabular` "0.15", not by path; the certify
  harness names `cloacina` "0.15". First publish, in the provider wave
  2026.12. No behavior or config-schema change (CLOACINA-T-1593).
- `cloacina-provider-sql-common` by version only ("0.1"), not by path
  (CLOACINA-T-1593).

### Added

- An untrusted server certificate fails with a message that says to set
  `MYSQL_<CONNECTION>_SSLROOTCERT`; tests of `SSLMODE=require` against a
  server with a test CA (CLOACINA-T-1360).
- `key` on `new_rows`: a unique column that orders rows with one `column`
  value; the cursor is then `{"last": v, "key": k}` (CLOACINA-T-1357).
- `params_key` on `query`, `execute` and `query_to_file`: the context key of
  the SQL parameters, default `sql_params` (CLOACINA-T-1356).
- Defaults for config fields: `max_rows` 1000; for `new_rows`, `select`
  `*`, and `filter` and `start` empty. Needs a core with config defaults
  (CLOACINA-T-1355).
- The members of `cloacina-provider-postgres` for MySQL: `query`, `execute`,
  `query_to_file`, and the triggers `rows_present` and `new_rows`, with the
  same config (CLOACINA-T-1332).
- Connection settings from `MYSQL_<CONNECTION>_*` environment variables, TLS
  with rustls, and one connection pool for each set of settings
  (CLOACINA-T-1332).
