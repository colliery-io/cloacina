### Fixed

- **An embedded runner starts with the database user of its tenant**
  (CLOACINA-T-1702). `DefaultRunner::with_schema` (Rust and Python) with the
  credentials of `DatabaseAdmin::create_tenant` failed with
  `Failed to create schema: permission denied for database <name>`, because
  `Database::setup_schema` ran `CREATE SCHEMA IF NOT EXISTS` for a schema that
  exists. It now makes the schema only when the schema does not exist, so the
  tenant user needs no right on the database.
