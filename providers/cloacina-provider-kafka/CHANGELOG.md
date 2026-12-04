# Changelog — cloacina-provider-kafka

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.1] - UNRELEASED

### Changed

- The consumer commits no offset by itself (`enable.auto.commit=false`). The
  host tells the source how many items it stored, and the source commits the
  offset after the last of them for each partition. A message that the host
  did not store is read again after a restart. The stream accumulator
  interface is version 2: a cloacina host of the interface version 1 does not
  load this build. Needs the `cloacina-macros` and
  `cloacina-constructor-contract` of the release after 0.12.0: the
  requirement in `Cargo.toml` goes to that version when it is published
  (CLOACINA-T-1323).
- Edition 2024 and `rust-version = "1.99"`; `cargo fix --edition` and the 2024
  rustfmt style. No behavior or config-schema change (CLOACINA-T-0954).
- fidius 0.5.10 (`fidius-core`, `fidius-macro`), the version the cloacina host
  loads; no behavior or config-schema change (CLOACINA-T-1288).
- fidius 0.6.0 (`fidius-core`, `fidius-macro`) and `rust-version = "1.100"`.
  fidius 0.6 uses ABI 600: a cloacina host on fidius 0.6 does not load a
  build of this provider on fidius 0.5. Build it again. No behavior or
  config-schema change (CLOACINA-T-1303).

## [0.1.0] - UNRELEASED

### Added

- `kafka_source` — native (non-WASM) stream accumulator: a synchronous rdkafka
  `BaseConsumer` poll loop on fidius's dedicated pump thread, emitting message
  payloads to the accumulator boundary channel. Config: `broker`, `topic`,
  `group`. Ships rdkafka inside the provider — cloacina core carries no Kafka
  dependency (CLOACI-I-0139).
