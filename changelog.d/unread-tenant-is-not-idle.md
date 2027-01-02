### Fixed

- **An upgrade removes the old compiler of each tenant** (CLOACINA-T-1791).
  Before, a server that could not read the build queue of a tenant at its
  first tick left the old compiler of that tenant in place. The old compiler
  and a build Job then built the same package at the same time, and the result
  of the old compiler could replace the result of the Job.
- A maintenance build starts only when the server can read the build limits of
  the packages. Before, a failed read started the build with the default
  limits.
- After a failed read of the reactors of a dead agent, the server moves only
  the tasks of that agent. The events of a reactor wait for its next owner.
- The Operations page of a tenant whose database does not answer no longer
  shows the build counts of the tenant `public`. After a failed read, the page
  keeps the last values. Before, it showed an idle compiler, no failed build
  and an empty fleet.
