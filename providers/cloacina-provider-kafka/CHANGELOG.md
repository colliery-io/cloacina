# Changelog — cloacina-provider-kafka

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.2.0] - UNRELEASED

### Changed

- Core 0.16 and fidius 0.7.0: `cloacina-macros` and `cloacina-constructor-contract`
  "0.16", `fidius-core` and `fidius-macro` "=0.7.0". The library has plugin
  ABI 700, so it loads on cloacina 0.16 and not on 0.15. On cloacina 0.15,
  stay on 0.1.1. That is why this is a new minor version. A package that
  names 0.1.1 must name this version before cloacina 0.16 can build it
  (CLOACINA-T-1734). No behavior or config-schema change.

## [0.1.1] - UNRELEASED

### Changed

- Core 0.15: `cloacina-macros` and `cloacina-constructor-contract` "0.15".
  The certify harness builds against `cloacina` 0.15 (it was 0.10): it
  imports `cloacina::accumulator` (the path after CLOACINA-T-1571) and sets
  `commit`. The floor is 0.15 because the harness does not build against
  0.13 or 0.14. No behavior or config-schema change (CLOACINA-T-1593).
- The consumer commits no offset by itself (`enable.auto.commit=false`). The
  host tells the source how many items it stored, and the source commits the
  offset after the last of them for each partition. A message that the host
  did not store is read again after a restart. The stream accumulator
  interface is version 2: a cloacina host of the interface version 1 does not
  load this build. Needs `cloacina-macros` and
  `cloacina-constructor-contract` 0.13 (the `acked` constructor argument):
  the requirement in `Cargo.toml` is `0.13` (CLOACINA-T-1323,
  CLOACINA-T-1368).
- `kafka_source` has two commit modes, in the new config field `commit`
  (CLOACINA-T-1381). `after_stored` is the default: the source commits only
  what the host stored, as above. `auto` is the auto-commit of librdkafka
  (`enable.auto.commit=true`): the consumer commits the offsets of the
  messages it gave, stored or not, so a message can be lost when the host
  stops. A cloacina host refuses `auto` for a reactor that runs in a graph
  runner on an agent, when the reactor loads: there an offset must wait for a
  stored checkpoint. A value other than the two stops the source at its
  start. The field has a default, so a package that does not set it is not
  changed; this needs the `cloacina-macros` with `#[config(default = ..)]`.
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
