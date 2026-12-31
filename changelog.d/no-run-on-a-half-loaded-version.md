### Fixed

- **No run starts on a package version before its load ends**
  (CLOACINA-T-1756). A run that started while a version loaded got no version
  of the package. When the load then failed, or a newer version replaced it,
  a task of the run failed with `Task not found` or ran the code of another
  version. Such a start now gets the answer for a workflow that is not loaded,
  and a trigger fire waits for the end of the load.
  - A load that fails stops the graph and the reactors that it started. Those
    of a Rust package continued to run.
