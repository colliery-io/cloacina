### Fixed

- **After a restart, the graph of another package gets the stored events of its
  reactor** (CLOACINA-T-1796). A reactor could run its stored events before the
  package of a graph was loaded. The events were then lost for that graph. A
  reactor now fires after the load of all the packages. A reactor whose graph does
  not come back runs its stored events after a limited wait. A program that loads
  the graphs itself can call `ComputationGraphScheduler::hold_first_fires`.
