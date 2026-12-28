### Fixed

- **A new version of a paused workflow is paused** (CLOACINA-T-1698). An
  upload during a pause started the workflow again: the new version came into
  service with no pause. It now takes the pause of the version it replaces. A
  resume during the upload counts, also at the moment of the change.
- **A paused workflow gets no scheduled run** (CLOACINA-T-1698). The pause of
  a workflow stopped the executions by hand only: its cron schedules, poll
  triggers, reactor subscriptions and backfills went on. They now wait for
  the resume, as a paused schedule does. A cron schedule then follows its
  catch-up policy.
