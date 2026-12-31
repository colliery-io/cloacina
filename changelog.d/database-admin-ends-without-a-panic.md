### Fixed

- **A Python program that used `DatabaseAdmin` ends with no panic.** Before, a
  Rust panic went to stderr when Python dropped the object (CLOACINA-T-1715).
- **The Rust tutorial 06 fails when its admin part fails.** Before, it logged
  "skipped" and gave exit code 0. It now removes the tenant of an earlier run
  first, so you can run it again (CLOACINA-T-1715).
