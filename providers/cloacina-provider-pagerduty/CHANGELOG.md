# Changelog — cloacina-provider-pagerduty

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.1] - UNRELEASED

### Changed

- The core range is ">=0.15, <0.17": it now admits 0.16. The component keeps fidius
  0.6.1, which cloacina 0.16 loads. No behavior or config-schema change
  (CLOACINA-T-1763).

## [0.1.0] - UNRELEASED

### Changed

- Core from crates.io: `cloacina-macros` and
  `cloacina-constructor-contract` "0.15", not by path; the certify
  harness names `cloacina` "0.15". First publish, in the provider wave
  2026.12. No behavior or config-schema change (CLOACINA-T-1593).

### Added

- `retry_on_429` defaults to `false`: a consumer may leave it out
  (CLOACINA-T-1364).
- `retry_on_429` (CLOACINA-T-1354): a 429 answer fails the task with no
  retry when `false`; with `true` the engine retries the task after the
  `Retry-After` wait (the retry policy of the task still decides). On
  `trigger_incident` and `resolve_incident`.
- `trigger_incident`: sends a trigger event with `summary`, `source`,
  `severity` and an optional dedup key to the PagerDuty Events API v2, and
  puts the `dedup_key` that PagerDuty returns in the context. Config:
  `connection`, `events_url` (empty:
  `https://events.pagerduty.com/v2/enqueue`), `summary`, `source`,
  `severity`, `dedup_key`, `timeout_ms`. The params `incident_summary`,
  `incident_dedup_key` and `incident_details` replace the summary and the
  dedup key, and add custom details, for one run (CLOACINA-T-1337).
- `resolve_incident`: sends a resolve event for a dedup key from the config
  or from the param `incident_dedup_key`, and puts `dedup_key` in the
  context. Config: `connection`, `events_url`, `dedup_key`, `timeout_ms`
  (CLOACINA-T-1337).
- A rejected event fails with PagerDuty's message and errors. A 429 fails
  with the `Retry-After` wait; the members do not retry (CLOACINA-T-1337).
- The routing key is the credential `PAGERDUTY_<CONNECTION>_ROUTING_KEY`
  from the environment, read through the member's `env` grant
  (CLOACINA-T-1337).
- Built for `wasm32-wasip3` on the shared HTTP base of
  `cloacina-constructor-contract` (feature `http`, `wasip3 = "=0.9.0"`),
  with `fidius-guest` and `fidius-macro` `=0.6.0` (`wasi-p3`) and
  `wit-bindgen` 0.62. Core is a path dependency until the release with the
  async provider contract (CLOACINA-T-1337).
