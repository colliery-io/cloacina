### Changed (breaking)

- **0.16 refuses each server, compiler and agent of an earlier release**
  (CLOACINA-T-1778). The upgrade to 0.16.0 is a full stop, not a rolling
  upgrade.
  - A server, a compiler, an embedded runner or a daemon of 0.15 does not start
    on a database that 0.16 migrated. Its error says
    `the schema's release row cannot be read`, and to use release 0.16.
  - A server or an embedded runner of 0.16 does not migrate a PostgreSQL
    database while a server of 0.15 is connected to it. It exits, changes
    nothing, and names each connection.
  - A server of 0.16 refuses the register and the heartbeat of an agent of
    0.15.
  - The upgrades after 0.16.0 are rolling upgrades again.

### Added

- `cloacina::database::schema_release::release_row` gives the text that a
  release writes into `cloacina_schema_release` (CLOACINA-T-1778). For 0.16.x
  the text has a mark behind the version, for example
  `0.16.0 (full stop: use release 0.16 here, or restore the backup from before the upgrade)`.

### Upgrade notes

- **Stop each server, compiler and agent of 0.15 before you start 0.16.0**
  (CLOACINA-T-1778). To go back to 0.15, restore the backup of the database.
  For the errors and what to do, see
  [The full stop at 0.16.0](https://colliery-io.github.io/cloacina/how-to/service/production-deployment/#the-full-stop-at-0160).
