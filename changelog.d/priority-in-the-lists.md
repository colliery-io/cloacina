### Fixed

- **The list commands show the priority as a number** (CLOACINA-T-1718).
  `cloacinactl execution list` has a PRIORITY column, with the asked priority
  when it is different from the given one. `cloacinactl backfill list` and
  `cloacinactl instance list` have the same text. Before, the column had a
  JSON object. The JSON output is unchanged.
