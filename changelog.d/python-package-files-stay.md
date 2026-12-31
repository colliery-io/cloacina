### Fixed

- **A Python function can be the first to import a module of its package**
  (CLOACINA-T-1740). On a server that runs tasks itself (`--single-trust`), a
  daemon and an embedded runner, such an import failed with `cannot import
  name`, because the files of the package were removed after the load. The files
  now stay while the version is in service or a run that started with it is
  open. So a function can also read a data file of its package, and import a
  vendored library that nothing imported before. The files are in a folder
  `cloacina-packages-<random>` of the temporary folder. The process removes
  them, and after a kill the next start does.
