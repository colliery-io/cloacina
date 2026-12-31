### Added

- **A package that waits on a server that starts the builds itself says why**
  (CLOACINA-T-1623). `cloacinactl package inspect`, the web UI and
  `pending_reason` of the API say that the limit of builds is reached, that the
  start of the build failed, or that the build started and does not report.
  Before, only a server with standing compilers gave a reason. A `building`
  package can have a `pending_reason` too.
