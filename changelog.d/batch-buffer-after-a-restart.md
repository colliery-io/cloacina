### Fixed

- **A restart does not send a batch again that the graph ran**
  (CLOACINA-T-1792). A batch accumulator kept a batch in its stored buffer
  after a flush by the timer or by the size. After a restart, the graph got
  the same events again. The batch now leaves the stored buffer when the
  stored state of the reactor has it, so a kill loses no event either.
  - After a kill, a batch can run again when the reactor did not save the end
    of its run. `accumulator-types` in the docs says what you can rely on.
  - At shutdown, an accumulator with a store keeps its buffer for the next
    start. Before, it flushed the buffer, and the store kept it too.
  - A batch over the value limit no longer comes back at each start.
- **A reactor runs what it restored at start** (CLOACINA-T-1792). Before, a
  restored `sequential` queue waited for the next boundary. A `latest` reactor
  did the same with a boundary that it had not run.
- A fire that failed does not run again after a restart (CLOACINA-T-1792).
