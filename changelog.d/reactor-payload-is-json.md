### Fixed

- **A workflow that subscribes to a packaged reactor gets the payload as JSON**
  (CLOACINA-T-1727). A `when` on a field of the payload, for example
  `payload.quote.price > 100`, never matched: each firing failed with
  `No such key` and went to the dead letters. A workflow with no `when` got each
  source as a hex string. This was so for Python and Rust packages, on a server
  and on an agent. A workflow that decodes the hex string itself must now read
  the JSON value.

### Added

- `AccumulatorFactory::boundary_is_json`, for an accumulator factory of your own
  in embedded use. With `true`, a subscribed workflow gets the value of the
  source as JSON.
