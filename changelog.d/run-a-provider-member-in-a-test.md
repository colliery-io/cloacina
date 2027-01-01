### Added

- **A unit test runs a member of a provider from its config**
  (CLOACINA-T-1608). `TaskMemberRunner` and `TriggerMemberRunner` of
  `cloacina-testing` take the config as JSON, keyed by field name. A test reads
  the returned context, the fire decision and the cursor, or the error with its
  retry hint. It names no type that `#[constructor]` makes.
