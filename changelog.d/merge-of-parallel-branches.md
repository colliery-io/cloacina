### Changed (breaking)

- **A change of one branch wins over a branch that only passed the key on**
  (CLOACINA-T-1723). A task got the value of the dependency listed last, also
  when that dependency had only passed on an old value. The change of the other
  branch was lost, with no message. The merge now knows which task changed a
  key. The rule is the same in Rust and Python, in process and on the agent
  fleet, and for a `context_value` trigger rule. The upgrade notes list the
  results that change.
- **A key that a task removes stays removed** (CLOACINA-T-1723). Before, a
  parallel branch that passed the key on brought it back. Only a call of the
  context API removes a key: `context.remove(key)`, or `del context[key]` in
  Python. A task that returns a new context with only its own keys removes
  nothing.

### Fixed

- **A Rust package can remove a context key** (CLOACINA-T-1723). The host laid
  the result of the task over its input, so the key was still there for the
  next task.
- **A runner that lost its claim does not replace the context of a completed
  task** (CLOACINA-T-1723). The context and the status of a task now go to the
  database in one transaction, and the transaction checks the claim.
- **A float in a context keeps its value** (CLOACINA-T-1723). A float could
  change in its last decimal place each time that Cloacina read the context.

### Upgrade notes

- **The input of a task that joins branches can change** (CLOACINA-T-1723).
  Look at each task with two or more dependencies, and at each `context_value`
  rule on such a task. These results are different from 0.15:
  - One branch changed a key, and the other only passed it on. The task now
    gets the changed value. Before, it got the value of the dependency listed
    last.
  - The same for a list. The task now gets the changed list. Before, it got the
    items of the two lists, so an item that a task took out came back.
  - One branch removed a key with the context API, and the other only passed it
    on. The key is now absent. Before, it came back.
  - A task of a Rust package removed a key. The key is now absent for each
    later task, also with no parallel branch.

  When each branch changed the key, nothing changes: the dependency listed last
  wins, lists join, and objects merge key by key.
- **A run that started before the upgrade can keep the rule of 0.15**
  (CLOACINA-T-1723). Each task now saves which keys it changed. Where branches
  differ and a task before them was completed by a server of 0.15, the
  dependency listed last wins, and the server logs a warning. The run does not
  fail. An agent of 0.15 does not report the keys that a task removed, so such
  a key can come back until you upgrade the agent.
- **The upgrade has no migration for this, and a server of 0.15 can go on with
  the runs** (CLOACINA-T-1723). It ignores the new data and uses its own rule.
