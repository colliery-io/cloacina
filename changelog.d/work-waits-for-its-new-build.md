### Fixed

- **A task waits for the new build of its package** (CLOACINA-T-1774). After an
  upgrade that changes the plugin interface, a task failed at once when all
  agents were new and the compiler had not built the package again yet. The
  task now waits, and it runs after the build. It fails at once only when no
  build can come.
- **A reactor goes only to an agent that can load its package**
  (CLOACINA-T-1775). In a rolling upgrade, the server could give a reactor to an
  agent of another plugin interface. The reactor now waits for an agent that
  loads its package. A reactor stays on its agent until an agent can load a
  new version of its package.
