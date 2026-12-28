### Fixed

- **A runner that lost its claim does not send the task back to the queue**
  (CLOACINA-T-1710). A task that failed on a runner whose claim had passed to
  another runner was set back to `Ready` with one attempt more, while the other
  runner ran it. The late failure now changes nothing.
- **The stale claim sweeper recovers a task in one step** (CLOACINA-T-1710). It
  released the claim first and reset the task after. A runner that claimed the
  task in between lost its start, or its task was marked `Failed`. A stop of the
  server in between left a `Running` task that nothing took up again. A
  heartbeat that comes during the sweep now keeps the claim.
