### Fixed

- **Run history retention deletes the contexts that no run uses**
  (CLOACINA-T-1788). The output of a run takes the place of its input, and the
  row of the input stayed in the table `contexts` for ever, with its data. The
  output of a runner that lost its claim stayed too. With
  `--run-history-retention-days`, the server now deletes such a row when it is
  older than the period.
- **A lost claim or a refused start leaves no context row** (CLOACINA-T-1788).
  The context goes to the database in the same transaction as its task or run.

### Upgrade notes

- **The first retention passes can delete many rows of `contexts`**
  (CLOACINA-T-1788). This applies only when `--run-history-retention-days` is
  set. A pass deletes at most 12,500 of these rows for each schema. The server
  does not know a row that your own code wrote to `contexts`, and deletes it
  when it is older than the period.
