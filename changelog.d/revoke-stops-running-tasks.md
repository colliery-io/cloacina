### Security

- **After a revoke of a signing key, the agents stop the tasks of the packages
  that the key signed** (CLOACINA-T-1748). Before, the server changed the runs
  to `Cancelled`, but a task that an agent already ran went on to its end or
  its time limit. The revoke now has the same effect as a cancel by a person:
  each open task ends `Cancelled`, the server tells the agent to stop the work,
  and the event log of the run has one `workflow_cancelled` event with the
  reason. A run on an earlier version of the package stops too. A task marked
  `inline` still runs to its end, and its result is not used.
