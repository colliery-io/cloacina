### Fixed

- **`cloacinactl server start` and `compiler start` name a missing program.**
  When `cloacina-server` or `cloacina-compiler` is not on the `PATH`, the error
  says how to get it. A failed start leaves no PID file, and it no longer
  overwrites the PID file of a process that runs (CLOACINA-T-1691).
