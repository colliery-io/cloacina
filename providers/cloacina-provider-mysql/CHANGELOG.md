# Changelog — cloacina-provider-mysql

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.0] - UNRELEASED

### Added

- The members of `cloacina-provider-postgres` for MySQL: `query`, `execute`,
  `query_to_file`, and the triggers `rows_present` and `new_rows`, with the
  same config (CLOACINA-T-1332).
- Connection settings from `MYSQL_<CONNECTION>_*` environment variables, TLS
  with rustls, and one connection pool for each set of settings
  (CLOACINA-T-1332).
