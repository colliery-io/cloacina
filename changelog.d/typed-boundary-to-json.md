### Added

- `AccumulatorFactory::boundary_to_json`, for an accumulator factory of your own
  in embedded use whose boundary has a type of its own (CLOACINA-T-1737). It
  gives the JSON of one boundary. A subscribed workflow then gets that value, and
  its `when` can read the fields. The default gives nothing, so the factories
  that you have do not change.

### Changed

- **A `when` on a source that is a hex string gives a warning** (CLOACINA-T-1737).
  Such a `when` cannot read a field, so the workflow does not start. The warning
  names the source, the reactor and `boundary_to_json`. When the evaluation
  fails, `last_predicate_error` of the subscription has the text too.
