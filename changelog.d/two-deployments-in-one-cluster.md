### Added

- **The prefix of the tenant namespaces is a value** (CLOACINA-T-1769).
  `fleet.namespacePrefix` of the server chart
  (`CLOACINA_FLEET_NAMESPACE_PREFIX`) sets the first part of the name of each
  tenant namespace. The default is `cloacina-tenant-`, as before.

### Fixed

- **Two deployments can use one Kubernetes cluster** (CLOACINA-T-1769). Two
  servers with a tenant of the same name used the same namespace, and `public`
  is on each server. Each one replaced the agents, the agent key and the build
  settings of the other, and removed its build Jobs. Each tenant namespace now
  has the label `cloacina.deployment` with the identity of the database. A
  server changes nothing in the namespace of a different deployment. `problems`
  of the pool and the server log give the reason.

### Security

- **A deployment does not write its secrets into the namespace of another
  one** (CLOACINA-T-1769). The agent key, the database URL of the builds and
  the package sources of a tenant went to the namespace of a different
  deployment that had a tenant with the same name.

### Upgrade notes

- With `CLOACINA_FLEET_ACTUATOR=kubernetes`:
  - The server needs the verb `get` on `namespaces`. The chart grants it. If
    you made the ClusterRole yourself, add the verb before the upgrade: without
    it, the server does not start.
  - The server needs to call the PostgreSQL function `pg_control_system()`. By
    default, each role can call it.
  - The server puts its label on the namespaces of its tenants at the first
    pass. The agents do not restart.
  - A server of an earlier version in the same cluster still changes the
    namespaces of the other deployments. Upgrade each deployment. If two of
    them have a tenant with the same name, set `fleet.namespacePrefix` on one
    of them at its upgrade. `public` is on each one.
  - After a restore into a new database, one `kubectl label` command gives the
    namespaces to the restored deployment. See "Take the tenant namespaces
    back" in the backup guide.
