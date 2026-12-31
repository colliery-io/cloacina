### Added

- **`CronWorkflowRegistrar::unregister_replaced_schedule`** (CLOACINA-T-1755).
  The reconciler calls it for a schedule of an unloaded package version. The
  registrar deletes the schedule only when no version in service uses it. The
  default calls `unregister_cron_workflow`.

### Deprecated

- **`CronWorkflowRegistrar::existing_schedule_ids`** (CLOACINA-T-1755). The
  reconciler does not call it. A load writes its schedule rows after its last
  step that can fail, so a failed load has no row to remove.
