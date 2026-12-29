### Fixed

- **A `:memory:` SQLite database leaves no files behind** (CLOACINA-T-1369). The
  runner uses a temporary file for it. When the runner ended, the `-wal` file of
  about 3 MB and the `-shm` file stayed in the temporary folder. They now go away
  with the database.
