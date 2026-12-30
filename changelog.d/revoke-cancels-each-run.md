### Security

- **After a revoke of a signing key, the server cancels each run of the
  packages that the key signed** (CLOACINA-T-1745). Before, the runs went on
  without a limit in four cases: the database refused the cancel one time, the
  database refused the record of the refusal, the server stopped between the
  revoke and the cancel, or the run used a version that a later one had
  replaced on a server that sends its tasks to agents. The server now tries
  again on each pass until each step is on record, and it checks the stored
  versions at its start. A run of a later version, which a trusted key signed,
  goes on.
- The audit row `package.signer_revoked` no longer has `cancelled_runs: 0` when
  the cancel failed. It has `null`. The new audit action
  `package.revoked_runs_cancelled` records the runs that the server cancels
  later.
- A package whose key was revoked while the server was down now gets the build
  status `failed` at the next start, as it does on a running server. Before, the
  server tried its load again and again.
