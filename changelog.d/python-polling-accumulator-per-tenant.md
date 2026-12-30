### Fixed

- **Two tenants of one process can each have a Python polling accumulator of
  the same name** (CLOACINA-T-1741). The poll function was found by the name
  alone. So the package that loaded second was refused with `polling accumulator
  '...' has no poll function`. The load now finds the function of its own
  tenant and package. The type and the settings of an accumulator with that
  name in another tenant change nothing.

### Added

- `register_polling_accumulator_builder_in` in `cloacina::computation_graph::packaging_bridge`
  sets a function that finds a poll function from the tenant, the package and
  the name of the accumulator (CLOACINA-T-1741).
  `register_polling_accumulator_builder` stays as it was.
