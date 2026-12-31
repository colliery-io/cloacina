### Added

- **`cloacina::TriggerError` converts to `cloacina_workflow::TriggerError`**
  (CLOACINA-T-1619). So `?` in a Rust `#[trigger]` function takes an error of
  `cloacina`. The docs of the two types say which one a trigger returns.
