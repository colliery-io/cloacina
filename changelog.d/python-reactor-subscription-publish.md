### Fixed

- **`cloacinactl package` accepts a Python workflow that subscribes to a
  reactor** (CLOACINA-T-1666). `validate`, `pack` and `publish` read
  `cloaca.reactor` in the entry module as a computation graph and asked for a
  `graph_name`. They now ask for it only when the module uses
  `ComputationGraphBuilder`. A Python package that only declares reactors is
  accepted too.
