### Fixed

- **Two tenants can each have a Python computation graph of the same name on a
  server with `--single-trust`** (CLOACINA-T-1738). The package that loaded
  second failed with `registered no computation graph`.
