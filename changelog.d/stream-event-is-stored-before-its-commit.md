### Fixed

- **A kill no longer loses a message of a stream source** (CLOACINA-T-1794).
  This is for a reactor in the server process (`--single-trust`) and in
  embedded use. The Kafka provider committed the offset of a message when the
  reactor got it. A message that waited behind a long run was not stored at
  that time, and a kill lost it. The source now gets the count of a message
  when the stored state of the reactor has it. The rule is the same for each
  stream source.
  - A message can come two times after a kill, as before.
  - With no state store, nothing stores a message. The source then gets the
    count when the reactor takes the message.
- **A stop or an unload no longer drops the queue of a `sequential` reactor**
  (CLOACINA-T-1794). The graph left its reactor before the reactor stopped. In
  that time, the reactor took events from its queue and no graph ran on them.
  The graph now stays until the reactor ends, and the next start runs the rest
  of the queue.
