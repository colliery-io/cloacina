### Fixed

- **The released Linux files start on Debian 12, Ubuntu 22.04 and RHEL 9**
  (CLOACINA-T-1749). `cloacinactl` needed glibc 2.39 and the `cloaca` wheel
  glibc 2.38. The binary stopped with ``version `GLIBC_2.39' not found``, and
  `pip` built `cloaca` from source. The two now need glibc 2.28 or later.
