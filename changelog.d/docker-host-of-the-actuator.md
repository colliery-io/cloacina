### Fixed

- **The Docker actuator uses the daemon that `DOCKER_HOST` names**
  (CLOACINA-T-1760). With `tcp://<host>:<port>`, the server started, and ran
  the agents and the builds on the local Docker socket with no warning. Now it
  uses the named daemon, with no TLS, and logs the address at start.
  - **Changed behavior:** a value that does not work stops the server at start
    and names the values that work. Before, each value that was not `unix://`
    gave the local socket.

### Upgrade notes

- With `CLOACINA_FLEET_ACTUATOR=docker`, look at `DOCKER_HOST` before the
  upgrade. The values that work are `unix:///<path>` and `tcp://<host>:<port>`.
  The server does not start with a different value, also an empty one, or with
  `DOCKER_TLS_VERIFY` and a `tcp://` address. To keep the local socket, remove
  `DOCKER_HOST`. With `tcp://`, the server now uses the named daemon: remove
  the agent and build containers that it left on the local one.
