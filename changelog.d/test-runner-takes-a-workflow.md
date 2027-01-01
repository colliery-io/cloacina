### Added

- **`TestRunner` takes a whole workflow** (CLOACINA-T-1607).
  `TestRunner::new().register_workflow("orders")` registers each task of a
  `#[workflow]` with its dependencies. The tasks run in dependency order, and
  the dependents of a failed task are skipped. No list by hand is necessary.
- **`TestRunner` applies the retry policy of a task when you ask for it**
  (CLOACINA-T-1607). Call `with_retries()`. It does not wait for the delay.
- `Task::declared_dependencies` gives the dependencies in the source of a task
  (CLOACINA-T-1607). It has a default.

### Changed

- A task that a test registers alone has the dependencies of its `#[task]`
  attribute (CLOACINA-T-1607). `TestRunner` then runs the tasks in the right
  order. Before, it ran them in the order of registration. If a task fails and
  one of its dependencies is not registered, the error names the dependency.
- **A plain `cargo test` compiles a new Rust package** (CLOACINA-T-1607). The
  `Cargo.toml` of `cloacinactl package new` turns on the `packaged` feature by
  default. Before, the build stopped with a hint to add `cloacina`. To correct
  an older package, add `[features]` with `default = ["packaged"]` and
  `packaged = []`.
