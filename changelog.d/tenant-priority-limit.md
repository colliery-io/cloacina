### Added

- **Each tenant has a priority limit** (CLOACINA-T-1813). A platform admin sets
  the best priority that the work of a tenant can have, with
  `cloacinactl tenant priority-limit set <tenant> <n>`,
  `PUT /v1/tenants/{tenant_id}/limits/priority`, or `max_priority` on a tenant
  of the tenants file. A run that asks for a better priority runs at the limit,
  and the answer, the log, the audit record and
  `cloacina_priority_held_total` say so. The limit also holds the runs of a
  schedule and the priorities that a package declares. Each member of the
  tenant can read the limit. A tenant with no setting has no limit.

### Upgrade notes

- Migration 121 adds the column `max_priority` to `tenant_settings`
  (CLOACINA-T-1813). Each tenant that exists has no limit after the upgrade.
