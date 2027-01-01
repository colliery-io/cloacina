### Fixed

- **A failed read of the builds of a package does not fail a task**
  (CLOACINA-T-1793). It concerns a Rust package with builds for more than one
  platform. Before, the server could send the primary build to an agent of a
  different platform. The agent refused it, and the task lost an attempt. A
  task with no retry failed. Now the task waits with its attempt kept and the
  reason `dispatch_retry`. Polls and reactor starts follow the same rule.
