# Changelog — cloacina-provider-sql-common

All notable changes to this crate. It versions on its own, as the providers
do (ADR A-0010). Release a new version before a provider release that needs it.

## [0.1.0] - UNRELEASED

### Added

- The code that the SQL providers share, from `cloacina-provider-duckdb`,
  `cloacina-provider-mysql` and `cloacina-provider-postgres`: the `new_rows`
  poll (`new_rows::Spec::poll`) and the connection settings from the
  environment (`settings::Settings`). The feature `test-support` holds the
  TLS test harness of the providers (CLOACINA-T-1452).
