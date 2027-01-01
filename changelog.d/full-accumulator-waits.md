### Fixed

- **A full accumulator drops no event** (CLOACINA-T-1383). This is for a reactor
  in the process: a server with `--single-trust`, and embedded use. Before, the
  accumulator WebSocket closed with `4404`, and the inject route answered 404
  `accumulator_not_found`, when the channel of the accumulator was full. If two
  channels had the name and one was full, that one lost the event with only a
  warning. Now the WebSocket and `EmbeddedGraph::push` wait for room. The inject
  route waits for 5 seconds, then answers 503.

### Added

- The error code `accumulator_full` (503) of
  `POST /v1/health/accumulators/{name}/inject` (CLOACINA-T-1383). The server did
  not take the event: send it again later.

### Changed (breaking)

- `EndpointRegistry::send_to_accumulator` is gone, because it dropped what a full
  channel could not take (CLOACINA-T-1383). Call `send_to_accumulator_waiting`
  with the same arguments. It waits for room; put a time limit around it if you
  must not wait.
