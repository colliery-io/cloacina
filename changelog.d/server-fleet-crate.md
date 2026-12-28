### Changed

- **The agent fleet of the server is in a new crate, `cloacina-server-fleet`**
  (CLOACINA-T-1706). `cloacina-server` depends on it, and its HTTP API, flags
  and database do not change. Do not depend on the new crate yourself: it has
  no API promise. The log lines of this code have the target
  `cloacina_server_fleet::…` in place of `cloacina_server::…`, for example
  `cloacina_server_fleet::actuator::builds`. A `RUST_LOG` directive for the old
  target keeps its effect in the server. A tool that reads the target of a log
  line must know the new one.
