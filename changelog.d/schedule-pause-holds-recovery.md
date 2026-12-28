### Fixed

- **The cron recovery starts no run of a paused schedule** (CLOACINA-T-1712).
  A fire whose start was lost, for example at a restart, started again while its
  schedule was paused with `cloacinactl trigger pause`. It now waits for the
  resume.
- **A resumed schedule that is due starts at once** (CLOACINA-T-1712). After
  `cloacinactl trigger resume` the first run could come up to 30 s late. The
  help of `trigger pause` and the API reference now say that the catch-up policy
  decides about the fires missed during the pause.
