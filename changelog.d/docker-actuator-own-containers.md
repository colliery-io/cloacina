### Fixed

- **Two servers can use one Docker daemon** (CLOACINA-T-1761). With the Docker
  actuator, a server took the containers of a different server for its own. It
  removed the agents and the ended builds of a tenant with the same name, and
  `public` is on each server. It also counted the builds of the other server
  for its build limit. Each container now has the label `cloacina.deployment`
  with the identity of the database, and a server uses only its own containers.

### Security

- **The build cache on Docker belongs to one deployment** (CLOACINA-T-1761). Two
  servers on one Docker daemon shared the cache volume of a tenant with the
  same name, so a build of one server could change what the other one built.
  The volume is now `cloacina-compiler-cache-<deployment>-<tenant>`.

### Upgrade notes

- With `CLOACINA_FLEET_ACTUATOR=docker`:
  - The first build of each tenant has a cold cache. The volume
    `cloacina-compiler-cache-<tenant>` of the earlier version stays. Remove it
    with `docker volume rm` when no server of an earlier version uses it.
  - The server keeps the agents that the earlier version started, when their
    key is in its database. It keeps a build of the earlier version when the
    build has the same database host, port and name, and the same Docker
    network. It leaves each other container with no label alone, and logs a
    warning with its id.
  - A server of an earlier version on the same daemon still removes the
    containers of the other servers. Upgrade each server on the daemon.
