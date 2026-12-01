---
title: "Running the Daemon"
description: "How to run the Cloacina daemon to watch for workflow packages and execute cron schedules and triggers"
sidebar:
  order: 50
---

This guide shows how to start and configure the Cloacina daemon. The daemon is a small local scheduler with a SQLite database. It watches directories for `.cloacina` packages, and it runs the cron schedules and the triggers of those packages.

## Prerequisites

- The `cloacinactl` binary, on your `PATH`
- One or more `.cloacina` workflow packages. [Tutorial 03 - Packaged Workflows](../../../tutorials/service/03-packaged-workflows/) shows how to build a package.

## Start the daemon

1. Start the daemon in the foreground:

   ```bash
   cloacinactl daemon start --watch-dir /opt/cloacina/workflows
   ```

   The daemon uses the home directory `~/.cloacina/`. To use a different directory, set `--home` or `CLOACINA_HOME`. The daemon makes the home directory if it does not exist, and opens the SQLite database `cloacina.db` in it. It always watches `packages/` in the home directory. `--watch-dir` adds a directory, and you can give it more than one time. The daemon writes its process ID (PID) to `daemon.pid` in the home directory.

2. Copy the `.cloacina` package files into a watched directory:

   ```bash
   cp my-workflow.cloacina ~/.cloacina/packages/
   ```

   The daemon sees the new file through a filesystem event, and the registry reconciler loads the package. Then the reconciler registers each cron schedule and trigger that the package declares **in code**: `#[trigger(cron = "...", on = "...")]` or `#[trigger(poll_interval = "...", on = "...")]` in Rust, `@cloaca.trigger(...)` in Python. The manifest has a closed schema, and the loader rejects a `[[triggers]]` section. The log shows the load:

   ```
   Reconciliation: 1 loaded, 0 unloaded
   Package my-workflow v1.0.0: registered cron schedule for workflow 'cleanup' (trigger 'nightly_cleanup', cron='0 0 * * *', timezone='UTC', id=...)
   ```

To remove a workflow, delete its `.cloacina` file from the watched directory. The daemon unloads it at the next reconciliation.

`cloacinactl daemon stop`, `daemon status` and `daemon health` control a running daemon. The [CLI reference](../../../reference/cli/#daemon-start) gives the commands and the flags. `--poll-interval` sets the periodic reconciliation and the cron poll interval of the runner. It wins over `daemon.poll_interval_ms`; with neither, the interval is 500 ms.

## Configure with config.toml

At startup, the daemon reads `config.toml` in its home directory. Edit the file, or use `cloacinactl config get|set|list`, for example `cloacinactl config set daemon.shutdown_timeout_s 60`.

```toml
[daemon]
poll_interval_ms = 500           # reconciliation and cron poll interval (--poll-interval wins)
log_level = "info"               # or a RUST_LOG filter (--verbose and RUST_LOG win)
shutdown_timeout_s = 30          # graceful shutdown timeout, in seconds
watcher_debounce_ms = 500        # filesystem watcher debounce, in milliseconds
trigger_poll_interval_ms = 1000  # trigger scheduler base poll interval
# cron_max_catchup = 10          # omit to use the runner default of 100
cron_recovery_interval_s = 300   # cron recovery check interval, in seconds
cron_lost_threshold_min = 10     # minutes after which cron recovery treats a started execution as lost

[watch]
directories = ["/opt/cloacina/workflows", "~/my-project/packages"]
```

The daemon reads these keys at startup; `SIGHUP` reloads only the watch directories. The daemon replaces a `~/` at the start of a watch path with the home directory of the user.

## Logs

The daemon writes lines for people to stderr, and JSON lines to `~/.cloacina/logs/cloacina.YYYY-MM-DD.log`. `RUST_LOG` sets the level; without it, `daemon.log_level` does (default `info`). `--verbose` sets `debug` and ignores both. The fields of a line are in [Observe Execution State](../../service/observe-execution-state/#structured-logs).

## Signals

| Signal | Behavior |
|--------|----------|
| **SIGINT** (Ctrl+C) | Starts a graceful shutdown. The runner completes the executions in progress, within `shutdown_timeout_s` (default 30 s). A second SIGINT stops the daemon immediately. |
| **SIGTERM** | Starts the same graceful shutdown as SIGINT. |
| **SIGHUP** | Reads `config.toml` again, without a restart. The daemon watches new directories and stops the watch of removed directories. Then it runs a reconciliation. Other settings change only at the next start. |

To reload the configuration, send `kill -HUP $(cat ~/.cloacina/daemon.pid)`. The log shows `Configuration reload complete.`

## Troubleshooting

### Package does not load

1. Make sure that the file has the `.cloacina` extension and is in a watched directory.
2. Look for reconciliation errors in the log, for example with `grep -i "failed"`. A package for a different platform, or a corrupt archive, shows `Package <id> failed: <error>`.
3. Make sure that the daemon can read the package file and the watched directory.

### Cron schedule does not fire

1. Look for `registered cron schedule` in the log. If the package code has no cron trigger, the reconciler registers no schedule. `cloacinactl package new --kind cron` makes a package with a cron trigger, in Rust or Python. The `python-cron` example is a complete Python package.
2. If the daemon did not run for some time, make sure that `cron_max_catchup` is not too low.
3. Make sure that the cron expression is correct. It has 5 fields (minute, hour, day of month, month, day of week). A 6-field expression has a seconds field first.
4. After a restart, the cron recovery runs after `cron_recovery_interval_s` seconds (default 300).

### Trigger does not poll

1. Look for `registered poll-trigger schedule for workflow '...'` in the log. A trigger with a `cron` attribute becomes a cron schedule. It does not poll.
2. If a schedule registration fails, the reconciler logs a warning with the package name and the error.
3. Change `trigger_poll_interval_ms` if the default of 1000 ms is too fast or too slow.

### High CPU or disk I/O

Increase `watcher_debounce_ms`, so that the daemon processes fewer filesystem events. Increase `--poll-interval`, so that the periodic reconciliation runs less frequently. The filesystem watcher finds changes immediately; the periodic reconciliation is only a fallback.
