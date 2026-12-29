### Fixed

- **An import inside a Python task function gets the package version of the
  task** (CLOACINA-T-1724). On a server that runs tasks itself
  (`--single-trust`), in an embedded runner and in an inline task of an agent, a
  task of an old version that ran `from <own package> import x` inside the
  function got `x` of the version in service, with no error. Two packages whose
  modules have the same top-level name got the modules of the package that
  loaded last. `importlib.import_module` and `pickle` still read the modules of
  the version in service.
