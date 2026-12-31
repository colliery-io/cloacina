### Fixed

- **The order of two uploads does not decide if a graph finds its reactor**
  (CLOACINA-T-1767). A Rust computation graph that uses a reactor of another
  package failed when it loaded before that package in the same pass. A new
  version of the graph then went back to the earlier version and was not tried
  again. The server now loads the graph at the end of the pass.
