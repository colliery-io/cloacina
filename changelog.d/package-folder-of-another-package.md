### Security

- **A Python package no longer gets the package folder of another package**
  (CLOACINA-T-1753). In a process that loads packages itself (a server with
  `--single-trust`, a daemon, an embedded runner, an agent for its inline
  tasks), a package that imported a name that it did not have got the code of
  the package with that package folder. This was also true when the other
  package was of another tenant. Now the import fails with
  `ModuleNotFoundError`. A vendored or installed library with that name is
  found as before.

### Changed

- A package can no longer import the package folder of another package
  (CLOACINA-T-1753). Such an import worked only when the other package loaded
  first. Put the shared code into each package, or into a library that each
  package vendors.
