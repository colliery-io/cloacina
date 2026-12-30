### Security

- **A Python package runs its own module next to its package folder**
  (CLOACINA-T-1746). A process that loads packages itself (a server with
  `--single-trust`, a daemon, an embedded runner, an agent for its inline tasks)
  had one copy of a module such as `workflow/helpers.py`. So a new version of
  the package ran the module of the old one. Another package with a module of
  that name ran the module of the package that loaded first, also when it was of
  another tenant. There was no error. Now each version of each package has its
  own copy.

### Changed

- A package can no longer import a module that is next to the package folder of
  another package (CLOACINA-T-1746). The import fails with
  `ModuleNotFoundError`. Put the module into each package that uses it.
