### Fixed

- **A healthy run writes no needless warning or error** (CLOACINA-T-1614).
  - A scheduled run wrote a warning for each key that the scheduler adds to
    the context.
  - The Python runner wrote an error, and the advice to call `shutdown()`,
    after an explicit `shutdown()`.
  - A run with an empty context wrote a warning.
  - An idle runner wrote a line at each pass of the reconciler.
  - The background services of a tenant on the server logged under the
    request that made the tenant.
- **A crate that embeds Cloacina builds with no warning from the macros**
  (CLOACINA-T-1614). Before, rustc gave `unexpected cfg condition value:
  packaged` at each macro.
