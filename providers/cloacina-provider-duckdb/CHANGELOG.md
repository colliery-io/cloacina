# Changelog — cloacina-provider-duckdb

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.0] - UNRELEASED

### Added

- The members of `cloacina-provider-postgres` for DuckDB: `query`,
  `execute`, `query_to_file` (with DuckDB's `COPY ... TO`), and the triggers
  `rows_present` and `new_rows`. Config takes `database`, a file path or
  `:memory:`, in place of `connection`. DuckDB is built from source with no
  extensions (CLOACINA-T-1333).
