---
title: "Running the Daemon"
description: "How to run the Cloacina daemon to watch for workflow packages and execute cron schedules and triggers"
sidebar:
  order: 50
---

This guide shows how to start and configure the Cloacina daemon. The daemon is a small local scheduler with a SQLite database. It watches directories for `.cloacina` packages, and it runs the cron schedules and the triggers of those packages.

## Which Packages the Daemon Runs

The daemon runs **Python workflow packages**. It refuses the other packages with one message for each package version:

| Package | What the daemon does |
|---------|----------------------|
| Python workflow (`cloacinactl package new --lang python`, also `--kind cron`) | Loads it and runs its workflow. |
| Rust package | Refuses it. The daemon does not build Rust packages, and a package in a watch directory holds only source. Run Rust packages on `cloacina-server`. |
| Package that declares a computation graph or a reactor (`--kind graph`) | Refuses it. The daemon has no computation graph support. Run graph packages on `cloacina-server`. |

The daemon runs Python packages only when `cloacinactl` is built with the `python` feature. The feature is on by default, so `cargo install cloacinactl` and a build from source have it. It links the Python library (libpython) into `cloacinactl`. The `cloacinactl` release tarball that `install.sh` installs is built without the feature: its daemon refuses Python packages too.

## Prerequisites

- The `cloacinactl` binary with the `python` feature, on your `PATH`. Install it with `cargo install cloacinactl`. The host needs the Python library that the build linked.
- One or more `.cloacina` Python workflow packages. `cloacinactl package new` and `cloacinactl package pack` make one.

## Start the Daemon

### Step 1: Start with the Default Settings

Start the daemon in the foreground with no arguments:

```bash
cloacinactl daemon start
```

The daemon uses the home directory `~/.cloacina/`. To use a different directory, set `--home` or the `CLOACINA_HOME` environment variable. At startup, the daemon does these steps:

1. It makes the home directory, if the directory does not exist.
2. It opens the SQLite database `~/.cloacina/cloacina.db`.
3. It watches `~/.cloacina/packages/` for `.cloacina` files.

The daemon writes its process ID (PID) to `~/.cloacina/daemon.pid`.

### Step 2: Watch More Directories

To watch more directories, use the `--watch-dir` flag. You can give the flag more than one time:

```bash
cloacinactl daemon start \
  --watch-dir /opt/cloacina/workflows \
  --watch-dir ~/my-project/packages
```

The daemon always watches the default packages directory.

### Step 3: Deploy Packages

Copy the `.cloacina` package files into a watched directory:

```bash
cp my-workflow.cloacina ~/.cloacina/packages/
```

The daemon sees the new file through a filesystem event. The registry reconciler loads the package. Then the reconciler registers each cron schedule and trigger that the package declares **in code**, with `@cloaca.trigger(...)`.

Schedules are not in `package.toml`. The manifest has a closed schema, and the loader rejects a `[[triggers]]` section. The log shows the load:

```
Reconciliation: 1 loaded, 0 unloaded
Package my-workflow v1.0.0: registered cron schedule for workflow 'cleanup' (trigger 'nightly_cleanup', cron='0 0 * * *', timezone='UTC', id=...)
```

To remove a workflow, delete its `.cloacina` file from the watched directory. The daemon unloads it at the next reconciliation.

### Refused Packages

The daemon refuses a Rust package, a package that declares a computation graph (`graph_name` in `package.toml`) or a reactor, and, in a build without the `python` feature, a Python package. It refuses the package before any code of the package runs. The log shows the reason one time for each package version:

```
package my-graph v0.1.0 is refused: it declares the computation graph 'my_graph', and cloacinactl daemon has no computation graph support (run graph packages on cloacina-server)
package my-rust v0.1.0 is refused: it is a Rust package, and cloacinactl daemon runs only Python packages: it does not build Rust packages (run Rust packages on cloacina-server)
```

The daemon does not try a refused version again. To try again, remove the file from the watched directory, then add it again.

## Daemon Commands

| Command | Behavior |
|---------|----------|
| `cloacinactl daemon start` | Runs the daemon in the foreground. |
| `cloacinactl daemon stop` | Reads the PID file and sends SIGTERM. With `--force`, it sends SIGKILL. |
| `cloacinactl daemon status` | Shows the status from the Unix socket of the daemon. |
| `cloacinactl daemon health` | Exits with 0 if the daemon is up, and with 2 if it is not. |

`cloacinactl daemon start` has these flags:

| Flag | Default | Behavior |
|------|---------|----------|
| `--watch-dir <DIR>` | none | A directory to watch, in addition to the default packages directory. You can give it more than one time. |
| `--poll-interval <MS>` | `daemon.poll_interval_ms`, else `500` | The interval of the periodic reconciliation, in milliseconds. The daemon also uses it as the cron poll interval of the runner. The flag wins over the key. |
| `--log-retention-days <N>` | `14` | The number of daily log files to keep. `0` keeps all log files. |
| `--verbose`, `-v` | off | Sets the log level to `debug`. |
| `--home <DIR>` | `~/.cloacina` | The home directory. The environment variable is `CLOACINA_HOME`. |

## Configure with config.toml

At startup, the daemon reads `config.toml` in its home directory. You can edit the file, or use the `config` subcommand.

### Daemon Settings

```toml
[daemon]
# Periodic reconciliation and cron poll interval in milliseconds
# (--poll-interval wins over it)
poll_interval_ms = 500

# Log level, or a RUST_LOG filter (--verbose and RUST_LOG win over it)
log_level = "info"

# Graceful shutdown timeout in seconds
shutdown_timeout_s = 30

# Filesystem watcher debounce interval in milliseconds
watcher_debounce_ms = 500

# Trigger scheduler base poll interval in milliseconds
trigger_poll_interval_ms = 1000

# Maximum cron catchup executions after downtime
# (omit to use the runner default of 100)
# cron_max_catchup = 10

# Cron recovery check interval in seconds
cron_recovery_interval_s = 300

# Minutes after which cron recovery treats a started execution as lost
cron_lost_threshold_min = 10
```

The daemon reads these keys at startup. `SIGHUP` reloads only the watch directories.

### Watch Directories in Config

```toml
[watch]
directories = [
  "/opt/cloacina/workflows",
  "~/my-project/packages",
]
```

The daemon replaces a `~/` at the start of a path with the home directory of the user. The daemon watches these directories and the `--watch-dir` directories.

### Use the Config CLI

```bash
# View a single value
cloacinactl config get daemon.shutdown_timeout_s

# Change a value
cloacinactl config set daemon.shutdown_timeout_s 60

# List all values
cloacinactl config list
```

## Examine the Logs

The daemon writes logs to two destinations at the same time:

- **stderr**: a human-readable format, for interactive use
- **File**: JSON logs in `~/.cloacina/logs/`. The daemon starts a new file each day, with the name `cloacina.YYYY-MM-DD.log`.

### Control the Log Level

Use the `RUST_LOG` environment variable to set the log level for each module:

```bash
# Debug logging for Cloacina, info for everything else
RUST_LOG=cloacina=debug,info cloacinactl daemon start

# Or use the --verbose flag for global debug output
cloacinactl daemon start --verbose
```

If `RUST_LOG` is not set, the log level is `daemon.log_level` of `config.toml` (default `info`). `--verbose` sets the level to `debug` and ignores `RUST_LOG` and `daemon.log_level`.

### Read the Log File

```bash
# Tail today's log file
tail -f ~/.cloacina/logs/cloacina.$(date +%F).log

# Parse JSON logs with jq
tail -f ~/.cloacina/logs/cloacina.$(date +%F).log | jq '.fields.message'
```

## Signal Handling

The daemon responds to these Unix signals:

| Signal | Behavior |
|--------|----------|
| **SIGINT** (Ctrl+C) | Starts a graceful shutdown. The runner completes the executions in progress, within `shutdown_timeout_s` (default 30 s). A second SIGINT stops the daemon immediately. |
| **SIGTERM** | Starts the same graceful shutdown as SIGINT. |
| **SIGHUP** | Reads `config.toml` again, without a restart. The daemon watches new directories and stops the watch of removed directories. Then it runs a reconciliation to load packages from the new directories. Other settings change only at the next start. |

### Example: Reload the Configuration

Add a watch directory to `config.toml`. Then send SIGHUP:

```bash
kill -HUP $(cat ~/.cloacina/daemon.pid)
```

The daemon log shows the reload:

```
Received SIGHUP — reloading configuration...
Added watch directory: /opt/cloacina/new-workflows
Triggering reconciliation after config reload...
Configuration reload complete.
```

## Troubleshooting

### Package Does Not Load

1. Make sure that the file has the `.cloacina` extension and is in a watched directory.
2. Look for reconciliation errors in the daemon log:
   ```bash
   grep -i "failed" ~/.cloacina/logs/cloacina.$(date +%F).log | tail -20
   ```
3. If the package is for a different platform, or the archive is corrupt, the log shows `Package <id> failed: <error>`.
4. If the log says `is refused`, the daemon does not run this kind of package. See [Refused Packages](#refused-packages).
5. Make sure that the daemon can read the package file and the watched directory.

### Cron Schedule Does Not Fire

1. Look for `registered cron schedule` in the log. The cron schedules come from `@cloaca.trigger(cron=..., on=...)` in the package code. If the package code has no cron trigger, the reconciler registers no schedule. `cloacinactl package new --kind cron` makes a Python package with a cron trigger. The `python-cron` example is a complete Python package.
2. If the daemon was stopped for some time, make sure that `cron_max_catchup` is not too low. If it is not set, the runner default of 100 catch-up executions applies.
3. Make sure that the cron expression is correct. It has 5 fields (minute, hour, day of month, month, day of week). A 6-field expression has a seconds field first.
4. After a restart, the cron recovery runs after `cron_recovery_interval_s` seconds (default 300).

### Trigger Does Not Poll

1. You declare a poll trigger in the package code with `@cloaca.trigger(poll_interval=..., on=...)`. Look for `registered poll-trigger schedule for workflow '...'` in the log. A trigger with a `cron` attribute becomes a cron schedule. It does not poll.
2. Look for warnings with the trigger name in the log. If a schedule registration fails, the reconciler logs a warning with the package name and the error.
3. Change `trigger_poll_interval_ms` if the default of 1000 ms is too fast or too slow.

### High CPU or Disk I/O

- Increase `watcher_debounce_ms` (default 500 ms). Then the daemon processes fewer filesystem events.
- Increase `--poll-interval`. Then the periodic reconciliation runs less frequently.
- The periodic reconciliation can be expensive with many packages. The filesystem watcher finds changes immediately. The periodic reconciliation is only a fallback.
