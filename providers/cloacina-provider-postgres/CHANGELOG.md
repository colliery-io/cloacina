# Changelog — cloacina-provider-postgres

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.0] - UNRELEASED

### Added

- `query`: runs SQL with parameters and puts `rows` and `row_count` in the
  context. Config: `connection`, `sql`, `max_rows` (CLOACINA-T-1328).
- `execute`: runs SQL with parameters and puts `rows_affected` in the context.
  Config: `connection`, `sql` (CLOACINA-T-1328).
- Connection settings from `POSTGRES_<CONNECTION>_*` environment variables,
  TLS with rustls, and one connection pool for each set of settings
  (CLOACINA-T-1328).
