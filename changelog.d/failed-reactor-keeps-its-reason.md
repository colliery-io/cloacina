### Fixed

- **An agent always gives the reason of a reactor that failed**
  (CLOACINA-T-1752). At times it gave only
  `the worker exited with exit status: 1`, when the worker sent the reason and
  exited at the same moment.
