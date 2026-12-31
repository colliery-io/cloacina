### Fixed

- **The order of two uploads does not decide if a subscriber loads**
  (CLOACINA-T-1757). A package whose workflow subscribes to a trigger of
  another package failed when it loaded before that package in the same pass.
  It now waits for the end of the pass. Two packages that subscribe to a
  trigger of each other now load together. They did not load before.
