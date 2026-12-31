### Added

- **A trigger function sets the time limit of its poll** (CLOACINA-T-1495).
  `poll_timeout` of `#[trigger]` and `@cloaca.trigger` works for a function,
  not only for a provider member. A poll that lists a large store can take
  longer than the 30 s of the host. A trigger with no `poll_timeout` keeps
  the limit it had.

### Changed

- The limit of a poll on an agent is 24 hours at most, also for a provider
  member (CLOACINA-T-1495). A part of a second counts as one second. Before,
  the agent cut it off.
