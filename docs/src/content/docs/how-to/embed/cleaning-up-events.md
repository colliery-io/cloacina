---
title: "Cleaning Up Events"
description: "How to manage execution event table growth by purging old records"
sidebar:
  order: 65
---

This guide shows how to use the `cloacinactl admin cleanup-events` command.
The command deletes old rows from the `execution_events` table. Each task
execution adds rows to this table, and a large table makes queries slow.

:::note
A `cloacina-server` deployment can delete old execution history itself. Set
`--run-history-retention-days` to a number of days to turn this on (the
default `0` keeps all history). The server then deletes each finished
execution and all its rows, events included. See
[Run history retention](../../service/production-deployment/#run-history-retention).
The daemon and embedded applications have no retention job, so they use
this command. It deletes event rows only.
:::

## Prerequisites

- The `cloacinactl` binary.
- Access to the Cloacina database (PostgreSQL or SQLite).
- The database URL in `--database-url`, in the `DATABASE_URL` environment
  variable, or in `~/.cloacina/config.toml`.

## Why to clean up events

Each task execution adds rows to the execution events table. In a busy
system, the table can have millions of rows. Regular cleanup keeps the
database fast, and you keep the data of recent executions.

## Run the cleanup

### Step 1: Preview with a dry run

Always start with `--dry-run`. The command then counts the events that it
deletes, but it does not delete them:

```bash
cloacinactl admin cleanup-events \
  --database-url postgresql://cloacina:cloacina@localhost:5432/cloacina \
  --older-than 90d \
  --dry-run
```

The command writes the result as an `INFO` log line. The message is:

```
[DRY RUN] Would delete 284391 execution event(s) older than 2026-01-02 14:30:00.123456 UTC
```

### Step 2: Delete the events

If the preview is correct, run the command again without `--dry-run`:

```bash
cloacinactl admin cleanup-events \
  --database-url postgresql://cloacina:cloacina@localhost:5432/cloacina \
  --older-than 90d
```

The log message is:

```
Deleted 284391 execution event(s) older than 2026-01-02 14:30:00.123456 UTC
```

If no events are older than the cutoff, the message is:

```
No execution events found older than 2026-01-02 14:30:00.123456 UTC
```

### Clean the events of one tenant

On a PostgreSQL database with tenant schemas, add `--tenant` with the name of
the tenant. The command then cleans the events of that schema only:

```bash
cloacinactl admin cleanup-events \
  --database-url postgresql://cloacina:cloacina@localhost:5432/cloacina \
  --tenant acme \
  --older-than 90d \
  --dry-run
```

Without `--tenant`, the command cleans the default schema (`public`). Run the
command once for each tenant that you clean.

## Duration format

The `--older-than` flag accepts a duration with these units:

| Unit | Meaning | Example |
|------|---------|---------|
| `d` | Days | `90d` = 90 days |
| `h` | Hours | `24h` = 24 hours |
| `m` | Minutes | `30m` = 30 minutes |
| `s` | Seconds | `60s` = 60 seconds |

You can combine units:

```bash
# 7 days and 12 hours
cloacinactl admin cleanup-events --older-than 7d12h --dry-run

# 1 day, 2 hours, 30 minutes
cloacinactl admin cleanup-events --older-than 1d2h30m --dry-run
```

The units are not case-sensitive: `90D` is the same as `90d`. Each number
must have a unit, and the total must be more than zero. If you do not set
`--older-than`, the command uses `90d`.

## Put the database URL in the config file

To use the same URL each time, set it in the config file:

```bash
cloacinactl config set database_url "postgresql://cloacina:cloacina@localhost:5432/cloacina"
```

Then run the cleanup without the flag:

```bash
cloacinactl admin cleanup-events --older-than 30d --dry-run
```

The command reads the database URL from the first of these that has a value:

1. The `--database-url` flag.
2. The `DATABASE_URL` environment variable.
3. The `database_url` key in `~/.cloacina/config.toml`.

The command has no schema option. On PostgreSQL, it cleans the tables of the
default schema.

## Run the cleanup on a schedule

### System cron (weekly)

To run the cleanup each Sunday at 03:00, add a cron entry:

```bash
crontab -e
```

```cron
0 3 * * 0 /usr/local/bin/cloacinactl admin cleanup-events --older-than 90d >> /var/log/cloacina-cleanup.log 2>&1
```

### System cron (daily, shorter retention)

If a high-volume system needs events for one week only, use this entry:

```cron
0 2 * * * /usr/local/bin/cloacinactl admin cleanup-events --older-than 7d >> /var/log/cloacina-cleanup.log 2>&1
```

### Environment variables

If an environment file holds the database URL, load it in the cron entry:

```cron
0 3 * * 0 . /etc/cloacina/env && /usr/local/bin/cloacinactl admin cleanup-events --older-than 90d >> /var/log/cloacina-cleanup.log 2>&1
```

The file `/etc/cloacina/env` contains:

```bash
export DATABASE_URL="postgresql://cloacina:secret@db.example.com:5432/cloacina"
```

## Considerations

### Retention periods

Select a retention period that agrees with your operational needs and your
storage costs:

| Use Case | Suggested Retention | Reason |
|----------|-------------------|-----------|
| Development | `7d` | Only recent executions are important for debug work |
| Staging | `30d` | Enough history to validate a release |
| Production | `90d` | Three months of history for incident investigation |
| Strict compliance | `365d` or longer | Regulations can require longer retention |

### Before the cleanup

- **Back up first**: If you possibly need old events for compliance or an
  audit, back up the database before you run the cleanup.
- **Low-traffic hours**: Run the cleanup when traffic is low. This decreases
  lock contention on the events table.
- **Dry run in production**: In production, always run with `--dry-run`
  first. Make sure that the count is correct.

### What the command deletes

The command deletes the rows of the `execution_events` table that have a
`created_at` value older than the cutoff. It does not delete:

- Workflow execution records (the parent execution data)
- Task execution records
- Workflow packages or schedules
- API keys or tenant data

The execution records stay. Thus you can still see that an execution ran.
But the detailed event log of each task of an old execution goes away.
