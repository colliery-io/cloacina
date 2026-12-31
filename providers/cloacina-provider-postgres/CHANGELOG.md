# Changelog — cloacina-provider-postgres

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.2.0] - UNRELEASED

### Changed

- Core 0.16 and fidius 0.7.0: `cloacina-macros`, `cloacina-constructor-contract` and `cloacina-tabular`
  "0.16", `fidius-core` and `fidius-macro` "=0.7.0". The library has plugin
  ABI 700, so it loads on cloacina 0.16 and not on 0.15. On cloacina 0.15,
  stay on 0.1.0. That is why this is a new minor version. A package that
  names 0.1.0 must name this version before cloacina 0.16 can build it
  (CLOACINA-T-1734). No behavior or config-schema change.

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
  `POSTGRES_<CONNECTION>_SSLROOTCERT`; tests of `SSLMODE=require` against a
  server with a test CA (CLOACINA-T-1360).
- `key` on `new_rows`: a unique column that orders rows with one `column`
  value; the cursor is then `{"last": v, "key": k}` (CLOACINA-T-1357).
- `params_key` on `query`, `execute` and `query_to_file`: the context key of
  the SQL parameters, default `sql_params` (CLOACINA-T-1356).
- Defaults for config fields: `max_rows` 1000; for `new_rows`, `select`
  `*`, and `filter` and `start` empty. Needs a core with config defaults
  (CLOACINA-T-1355).
- `query`: runs SQL with parameters and puts `rows` and `row_count` in the
  context. Config: `connection`, `sql`, `max_rows` (CLOACINA-T-1328).
- `execute`: runs SQL with parameters and puts `rows_affected` in the context.
  Config: `connection`, `sql` (CLOACINA-T-1328).
- `query_to_file`: runs SQL and writes the rows to a Parquet or CSV file;
  puts `file_path` and `row_count` in the context. Config: `connection`,
  `sql`, `format`, `path`; the `output_path` param replaces `path` for one
  run (CLOACINA-T-1330).
- `rows_present`: a trigger that fires when its query returns rows. Config:
  `connection`, `sql`, `max_rows` (CLOACINA-T-1331).
- `new_rows`: a trigger that fires on rows whose `column` is above the last
  value it saw, and keeps that value in its cursor. Config: `connection`,
  `table`, `column`, `select`, `filter`, `start`, `max_rows`
  (CLOACINA-T-1331).
- Connection settings from `POSTGRES_<CONNECTION>_*` environment variables,
  TLS with rustls, and one connection pool for each set of settings
  (CLOACINA-T-1328).
