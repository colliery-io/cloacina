### Fixed

- **A new version of a package keeps the schedules of its triggers**
  (CLOACINA-T-1697, CLOACINA-T-1640). The load of a new version deleted the
  schedule rows of the old one and made new ones. A cron fire that came due
  between the unload and the load was lost, with both catch-up policies.
  Older scheduled runs lost their origin in `cloacinactl execution list`, and
  the schedule lost the time of its last run.
  - **Changed behavior:** a trigger that both versions declare keeps its
    schedule row. A cron fire that comes due while no version is loaded runs
    after the load, by the catch-up policy of the trigger. This also holds
    when the new version does not load and the server goes back to the old
    one. A cron trigger is the same one when its workflow, its expression and
    its timezone are the same; a poll trigger when its name is the same.
  - A fire that the scheduler took just before the unload of its package goes
    back to its schedule when its run cannot start, and runs after the load.
    The scheduler closed such a fire with no run before. The same holds for
    the intervals of a backfill.
  - **Changed behavior:** a trigger that an operator paused stays paused in
    the new version, and a poll trigger keeps its cursor. Before, the new
    version started with no pause and no cursor.
  - The catch-up policy and the limit on active runs are those that the new
    version declares, or the defaults.
  - A poll trigger whose code is not loaded yet is not polled, and stays due.
    The poll failed before, and the next one came one poll interval later.
  - For registrar implementations: `CronWorkflowRegistrar` has the new
    methods `release_trigger_names` and `replace_cron_options`. Each has a
    default, so an implementation from before still compiles.
