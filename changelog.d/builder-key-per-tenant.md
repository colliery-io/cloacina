### Added

- **Each tenant has a builder key, for the signatures of its builds**
  (CLOACINA-T-1779). The server makes the key, encrypts it with
  `CLOACINA_SECRET_KEK` and gives it only to the builds of that tenant. Without
  `CLOACINA_SECRET_KEK`, the server makes no key. A compiler that you run
  yourself makes its own key in its home folder, or reads it from
  `CLOACINA_BUILDER_KEY`.
- **`cloacina-server builder-key` lists, changes and revokes the builder keys of
  a tenant** (CLOACINA-T-1779). After a change, the packages that have a build
  continue to run. See
  [Builder Keys](https://colliery-io.github.io/cloacina/how-to/service/security/manage-builder-keys/).
