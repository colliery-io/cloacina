# Changelog — cloacina-provider-http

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
  `request`.
- `request`: sends one HTTP request and puts `status`, `headers`, `body_len`,
  and `body` (with `json` when the body is JSON) or `body_path` in the
  context. A status from 400 to 599 fails the task unless it is in
  `accepted_statuses`. Config: `connection`, `method`, `url`, `headers`,
  `body`, `accepted_statuses`, `timeout_ms`, `output_dir`. The params
  `request_body` and `request_path` replace the body and the path for one run
  (CLOACINA-T-1335).
- `url_matches`: a trigger that polls a URL and fires when the status equals
  `status`, or when the value at the JSON Pointer `json_pointer` equals
  `json_value`. With `once = true` it fires once when the answer starts to
  match, and keeps `{"matched": <bool>}` in its cursor. Config: `connection`,
  `method`, `url`, `headers`, `body`, `timeout_ms`, `status`, `json_pointer`,
  `json_value`, `once` (CLOACINA-T-1335).
- `${KEY}` in `url` or in a header value is the credential
  `HTTP_<CONNECTION>_<KEY>` from the environment, read through the member's
  `env` grant (CLOACINA-T-1335).
- Built for `wasm32-wasip3` on the shared HTTP base of
  `cloacina-constructor-contract` (feature `http`, `wasip3 = "=0.9.0"`),
  with `fidius-guest` and `fidius-macro` `=0.6.0` (`wasi-p3`) and
  `wit-bindgen` 0.62. Core is a path dependency until the release with the
  async provider contract (CLOACINA-T-1334, CLOACINA-T-1335).
