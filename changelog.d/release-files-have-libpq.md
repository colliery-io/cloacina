### Changed

- **The released `cloacinactl` binaries and `cloaca` wheels have their own
  libpq and OpenSSL** (CLOACINA-T-1602). This libpq has no Kerberos (GSSAPI)
  login and no LDAP lookup of connection parameters: build from source to use
  one of them. For `sslrootcert=system`, it reads the certificates of the
  system from `/etc/ssl`. The container images and a build from source do not
  change. The cargo feature `bundled-libpq` of `cloacinactl` and
  `cloacina-python` gives the same result in your own build.

### Fixed

- **`cloacinactl` and `cloaca` start on a machine with no libpq**
  (CLOACINA-T-1602). On macOS the released binary and the wheel stopped with
  `Library not loaded: /opt/homebrew/opt/libpq/lib/libpq.5.dylib`. On Linux
  the released binary stopped with `libpq.so.5: cannot open shared object
  file`. The release now fails before it publishes when a file needs such a
  library.
