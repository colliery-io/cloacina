### Changed

- **A second trigger with the same name in a tenant is refused**
  (CLOACINA-T-1632). A trigger name is unique in a tenant, for cron and poll
  triggers together. `cloacinactl package validate` refuses a package that has
  two triggers with one name. The server does not load a package whose trigger
  has the name of a trigger of another package in service. The error names the
  two triggers and their packages. It is in the server log, in
  `cloacinactl package versions`, in the API and in the web UI. Before, the
  package loaded with a warning in the server log only. A poll trigger with the
  name of a cron trigger never fired, and a cron trigger with the name of a
  poll trigger had no name on its schedule and its runs.
  - For implementations of the library traits: `CronWorkflowRegistrar` has the
    new method `schedules_of_triggers`. With its default, the reconciler does
    not know which package has the schedule of a name.

### Fixed

- **An embedded Python cron trigger has its name on its schedule**
  (CLOACINA-T-1632). `list_cron_schedules()` and `get_cron_schedule()` have the
  new key `trigger_name`.

### Upgrade notes

- A server can refuse a package that the release before loaded
  (CLOACINA-T-1632). This occurs when two packages of a tenant have a trigger
  with the same name, or when one package has two such triggers. The server
  starts, and all other packages load. Of two packages, the one whose trigger
  has the schedule with that name stays in service. That is the poll trigger
  when the other one is a cron trigger. With no such schedule, the older
  version stays.

  After the upgrade, look for `failed` in the `LOAD` column of
  `cloacinactl package list`. `cloacinactl package versions <NAME>` gives the
  reason. Change the name of the trigger in one of the two packages and publish
  that package again, or delete the package that you do not need. The refused
  package then loads.
