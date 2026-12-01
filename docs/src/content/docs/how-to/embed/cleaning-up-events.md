---
title: "Cleaning Up Events"
description: "How to manage execution event table growth by purging old records"
sidebar:
  order: 65
---

This guide shows how to use `cloacinactl admin cleanup-events`. The command deletes old rows from the `execution_events` table. Each task execution adds rows to this table, and a large table makes queries slow.

:::note
A `cloacina-server` deployment can delete old execution history itself, with `--run-history-retention-days` (see [Run history retention](../../service/production-deployment/#run-history-retention)). The daemon and embedded applications have no retention job, so they use this command.
:::

## What the command deletes

The command deletes the rows of `execution_events` with a `created_at` older than the cutoff. It does not delete execution records, task execution records, packages, schedules, API keys or tenant data. Thus you can still see that an execution ran, but the event log of each task of an old execution goes away. If you need old events for compliance or an audit, back up the database first.

On PostgreSQL, the command cleans the default schema (`public`). With `--tenant <name>`, it cleans the schema of that tenant only, with the tenant's server role. Run the command once for each tenant that you clean.

## Run the cleanup

The command reads the database URL from the first of these that has a value:

1. `--database-url`.
2. The `DATABASE_URL` environment variable.
3. The `database_url` key in `~/.cloacina/config.toml` (`cloacinactl config set database_url <URL>`).

To run the cleanup, do these steps:

1. Count the events with `--dry-run`. The command deletes nothing:

   ```bash
   cloacinactl admin cleanup-events --older-than 90d --dry-run
   ```

   The command writes the count in an `INFO` log line: `[DRY RUN] Would delete 284391 execution event(s) older than <cutoff>`.

2. If the count is correct, run the command again without `--dry-run`. The log line is `Deleted <n> execution event(s) older than <cutoff>`, or `No execution events found older than <cutoff>`.

Run the cleanup when the traffic is low, to decrease lock contention on the table.

`--older-than` takes a duration in the units `d`, `h`, `m` and `s`, for example `90d` or `7d12h`. The units are not case-sensitive. Each number must have a unit, and the total must be more than zero. The default is `90d`.

## Run the cleanup on a schedule

This cron entry runs the cleanup each Sunday at 03:00. It reads the database URL from an environment file:

```cron
0 3 * * 0 . /etc/cloacina/env && /usr/local/bin/cloacinactl admin cleanup-events --older-than 90d >> /var/log/cloacina-cleanup.log 2>&1
```
