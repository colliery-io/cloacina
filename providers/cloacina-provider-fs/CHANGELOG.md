# Changelog — cloacina-provider-fs

All notable changes to this provider. Providers version independently of
cloacina core (ADR A-0010); config-schema changes are breaking changes.

## [0.1.2] - UNRELEASED

### Changed

- The core range is ">=0.14, <0.17": it now admits 0.16. The component keeps fidius
  0.6.1, which cloacina 0.16 loads. No behavior or config-schema change
  (CLOACINA-T-1763).

## [0.1.1] - UNRELEASED

### Changed

- Core range `>=0.14, <0.16`, in the provider and in the certify harness:
  the provider certifies against core 0.14 and 0.15. No behavior or
  config-schema change (CLOACINA-T-1593).
- Edition 2024 and `rust-version = "1.99"`, with the 2024 rustfmt style; no
  behavior or config-schema change (CLOACINA-T-0954).
- fidius 0.5.10 (`fidius-guest`, `fidius-macro`), the version the cloacina host
  loads; no behavior or config-schema change (CLOACINA-T-1288).
- fidius 0.6.0 (`fidius-guest`, `fidius-macro`) and `rust-version = "1.100"`;
  the WASM component loads as before. No behavior or config-schema change
  (CLOACINA-T-1303).
- Core 0.14: `cloacina-macros` and `cloacina-constructor-contract` "0.14".
  No behavior or config-schema change (CLOACINA-T-1452).

## [0.1.0] - UNRELEASED

### Added

- `read_file` / `write_file` — a WASM task suite for sandboxed file I/O.
  Capability-gated by the consumer's `grants = { fs = [...] }` at the
  `constructor!` call site; default-closed (no grant → the operation fails and
  the node fails closed). Config: `path`; `write_file` takes `contents` as a
  required param (CLOACI-T-0834/T-0837).
