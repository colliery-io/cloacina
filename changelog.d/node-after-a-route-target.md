### Added

- **A Rust `#[computation_graph]` can have a node after a route target**
  (CLOACINA-T-1592). The node runs only when its route is taken. Before, the
  compiler gave an error about a name that is not in the source. A node that
  gets values from two routes is a compile error that names the nodes and the
  routes.
