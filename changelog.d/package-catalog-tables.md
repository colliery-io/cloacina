### Upgrade notes

- **Migration `120_cloacina_t_1777_package_catalog` adds the tables of the
  package catalog** (CLOACINA-T-1777). `workflow_registry` gets the columns
  `digest`, `size` and `stored_at`, and the tables `catalog_packages` and
  `catalog_versions` are new. The migration fills no rows and changes no stored
  package. The build role of each tenant gets `INSERT` and `UPDATE (stored_at)`
  on `workflow_registry`, and `SELECT`, `INSERT` and `UPDATE` on the two new
  tables, in the schema of that tenant only.
