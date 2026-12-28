### Fixed

- **A run that is open when a new version of its package loads ends on the
  version that it started with** (CLOACINA-T-1639). On a server that runs tasks
  itself (`--single-trust`) and in an embedded runner, the next task of the run
  failed with `is pinned to version ... but version ... is loaded`. The agent
  fleet had the correct rule for the code of a task.
  - The process keeps the tasks of the old version until no open run uses them,
    at most 16 old versions for each tenant. When a run needs a version that is
    not loaded, for example after a restart, the server loads its tasks from the
    registry.
  - A run that is ready to go on when a server starts waits for the load of its
    package. The task failed with `Task not found` before when it came first.
  - A trigger rule on a context value reads the context of the dependencies in
    the version of the run, also on an agent fleet. It read those of the newest
    version.
  - A Python task with `invokes=` runs the graph of its own version.
  - An unload removes the constructor nodes of a Rust package. They stayed, and
    could join the workflow of the next version.
  - For implementations of the library traits: `WorkflowRegistry` has the new
    methods `get_workflow_version` and `versions_with_open_runs`, and
    `PythonRuntime` has `load_earlier_workflow_package`. Each has a default, so
    an implementation from before still compiles.
