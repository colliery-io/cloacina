### Fixed

- **`@cloaca.trigger` in the module of a Python computation graph package
  works** (CLOACINA-T-1645). The load ignored the trigger and said nothing.
  Now the trigger gets its schedule, as in a workflow package, in an embedded
  application and in a Rust package.
  - **Changed behavior:** a graph package that has such a trigger starts to
    fire it. A server or a daemon that imports packages in its process does so
    at its next start. A server that loads a package from the document of its
    build does so after you publish a new version of the package.
  - **Changed behavior:** a graph module that calls
    `cloaca.workflow(triggers=[...])` does not load, and the message names the
    reactor. The load ignored the call before: a graph package has no workflow
    to subscribe.
- **A new version of a Python computation graph package runs its new code**
  (CLOACINA-T-1645). A server or a daemon that imports packages in its process
  used the module of the version before, until its next start. It also loaded
  a new version whose module does not import.
