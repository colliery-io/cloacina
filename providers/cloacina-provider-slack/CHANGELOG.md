# Changelog — cloacina-provider-slack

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
  `post_message`.
- `post_message`: posts text, and optional Block Kit blocks, to a channel
  through the Slack Web API method `chat.postMessage`, and puts `channel` and
  `ts` in the context. An answer with `"ok": false` fails the task with
  Slack's error code. A 429 fails with the `Retry-After` wait; the member
  does not retry. Config: `connection`, `api_url` (empty:
  `https://slack.com/api`), `channel`, `text`, `timeout_ms`. The params
  `message_text` and `message_blocks` replace the text and add blocks for one
  run (CLOACINA-T-1336).
- The bot token is the credential `SLACK_<CONNECTION>_TOKEN` from the
  environment, read through the member's `env` grant (CLOACINA-T-1336).
- Built for `wasm32-wasip3` on the shared HTTP base of
  `cloacina-constructor-contract` (feature `http`, `wasip3 = "=0.9.0"`),
  with `fidius-guest` and `fidius-macro` `=0.6.0` (`wasi-p3`) and
  `wit-bindgen` 0.62. Core is a path dependency until the release with the
  async provider contract (CLOACINA-T-1336).
