### Fixed

- **A package version keeps its own library when two builds share a target
  folder** (CLOACINA-T-1759). When two versions of one package built at the same
  time in one cargo target folder, a version could be stored with the library of
  the other build, and its runs then used the wrong code. This applied to the
  build Jobs of one tenant with the cache `volume` (the default), and to
  compilers that you start with the same `--cargo-target-dir`. The builds in one
  target folder now run one after the other. To repair a version that has the
  wrong library, publish the package again as a new version.
- **A provider from a folder or from git is built from its own source**
  (CLOACINA-T-1759). A compiler could put the component of an earlier provider in
  a package, when the two providers had the same crate name and version but
  different source.
