### Fixed

- **A Python package with a WASM provider builds on a compiler with its
  default settings** (CLOACINA-T-1625). The describe step failed with
  `mmap failed to reserve 0x104000000 bytes`: the WASM engine reserves more
  than 4 GiB of address space for each guest, and the default limit was 4G.
  With a limit of 8G, a package with two provider triggers still failed.
  - **Changed behavior:** in the describe step, `--build-rlimit-mem` limits the
    writable memory of the process (`RLIMIT_DATA`) and not its address space.
    The limit does not count shared memory: set a memory limit on the
    container of the compiler.
  - When a process of a build gets no more memory, the build error names the
    limit and the flag.

### Changed

- The default of `--build-rlimit-mem` (`CLOACINA_COMPILER_BUILD_RLIMIT_MEM`) is
  now `8G`, the value that the Helm chart and the server give to a tenant
  compiler (CLOACINA-T-1625). It was `4G`, too small to build the providers for
  AWS Glue and Iceberg. Each process of a build can now use up to 8 GiB of
  address space. To keep the old limit, set `--build-rlimit-mem 4G`.
