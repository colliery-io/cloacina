### Fixed

- **A fire of a poll trigger has one run, also when the server is killed**
  (CLOACINA-T-1771). When the server was killed just after it started the run,
  the cron recovery started a second run for the same fire, with none of the
  context of the trigger. The recovery now finds the run that exists and links
  it to the fire. When the server was killed before the start, the recovery no
  longer starts a run without the context: a trigger with a cursor sees the
  same data at its next poll. For a trigger that gave a context and has no
  cursor, the log has a warning.

### Upgrade notes

- **A fire that a server of 0.15.0 started just before a kill can get a second
  run.** Version 0.15.0 does not give the run the id of its fire. So the
  recovery cannot find a run that 0.15.0 started and did not link. This needs a
  hard kill in the few milliseconds between the two writes. To prevent it, let
  the old server stop on its own signal and do not kill it.
