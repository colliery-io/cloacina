### Fixed

- **An accumulator ends at an unload while its reactor takes nothing**
  (CLOACINA-T-1402). Before, an accumulator that waited for room in the channel
  of its reactor did not see the shutdown signal. The unload took 5 seconds for
  each one, and the task went on in the process with its stream source. A Kafka
  source then kept its place in the consumer group, and the next load of the
  package got no messages from its partitions. The unload now stops the
  accumulator and its source.
- **An event that no reactor got is not acknowledged** (CLOACINA-T-1402). When
  the send of a boundary failed, the accumulator told its stream source that the
  event was stored. A Kafka source committed the offset, and the event was
  lost. The accumulator now stops, and its source gives the event again at the
  next start.
