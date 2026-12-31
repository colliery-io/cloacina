### Fixed

- **A process opens the library of a package version one time**
  (CLOACINA-T-1758). A server with `--single-trust` and an embedded runner
  opened about 10 copies of the library of each Rust package version. On
  macOS, the process then aborted after about 50 versions, because each library
  takes one of the 512 thread-local keys of a process. A version now takes one
  key and less memory, and an old version that no execution needs keeps no worker
  threads. The daemon opens 2 copies. When few keys are free, the load of a new
  version fails with a message, and the process continues.
- **Tasks, graphs and triggers of a Rust package share its `static` values**
  (CLOACINA-T-1758), because they run in the same library.
