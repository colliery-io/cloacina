# Changelog — cloacina-provider-duckdb

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.2.0] - UNRELEASED

### Changed

- Core 0.16 and fidius 0.7.0: `cloacina-macros`, `cloacina-constructor-contract` and `cloacina-tabular`
  "0.16", `fidius-core` and `fidius-macro` "=0.7.0". The library has plugin
  ABI 700, so it loads on cloacina 0.16 and not on 0.15. On cloacina 0.15,
  stay on 0.1.0. That is why this is a new minor version. A package that
  names 0.1.0 must name this version before cloacina 0.16 can build it
  (CLOACINA-T-1734). No config-schema change.

### Fixed

- The AWS SDK config of S3 is now one for each tokio runtime, not one for the
  process (CLOACINA-T-1407).

## [0.1.0] - UNRELEASED

### Changed

- Core from crates.io: `cloacina-macros`, `cloacina-constructor-contract`
  and `cloacina-tabular` "0.15", not by path; the certify
  harness names `cloacina` "0.15". First publish, in the provider wave
  2026.12. No behavior or config-schema change (CLOACINA-T-1593).
- `cloacina-provider-sql-common` by version only ("0.1"), not by path
  (CLOACINA-T-1593).

### Added

- Objects in S3: `s3://` paths in the SQL and in the `path` of
  `query_to_file`. DuckDB's `httpfs` extension loads at run time (DuckDB's
  extension site, `DUCKDB_EXTENSION_REPOSITORY` or
  `DUCKDB_EXTENSION_DIRECTORY`); credentials from the AWS SDK chain; config
  `s3_region` and `s3_endpoint` (CLOACINA-T-1362).
- `query_to_file` writes CSV with `cloacina-tabular`, in the text forms of
  the postgres and mysql providers; Parquet stays on `COPY ... TO`
  (CLOACINA-T-1358).
- `key` on `new_rows`: a unique column that orders rows with one `column`
  value; the cursor is then `{"last": v, "key": k}` (CLOACINA-T-1357).
- `params_key` on `query`, `execute` and `query_to_file`: the context key of
  the SQL parameters, default `sql_params` (CLOACINA-T-1356).
- Defaults for config fields: `max_rows` 1000; for `new_rows`, `select`
  `*`, and `filter` and `start` empty. Needs a core with config defaults
  (CLOACINA-T-1355).
- The members of `cloacina-provider-postgres` for DuckDB: `query`,
  `execute`, `query_to_file` (with DuckDB's `COPY ... TO`), and the triggers
  `rows_present` and `new_rows`. Config takes `database`, a file path or
  `:memory:`, in place of `connection`. DuckDB is built from source with no
  extensions (CLOACINA-T-1333).
