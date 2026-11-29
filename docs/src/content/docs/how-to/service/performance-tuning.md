---
title: "Performance Tuning"
description: "How to optimize Cloacina for high-throughput and low-latency workflow execution"
sidebar:
  order: 50
---

This page tells you how to tune the configuration of the runner
(`DefaultRunnerConfig`) for different kinds of work. The defaults on this
page come from `DefaultRunnerConfig` and the scheduler code.

`DefaultRunnerConfig::builder()...build()` returns a `Result`. The build
fails if a value is out of bounds: `max_concurrent_tasks` or `db_pool_size` is
0, `scheduler_poll_interval` is below 10 ms, `stale_claim_threshold` is not
greater than `heartbeat_interval`, or `cron_max_catchup_executions` is above
1000. The examples use `?`.

## 1. Concurrency

The `max_concurrent_tasks` setting (default **4**) sets how many tasks can run
at the same time, across all active executions. For throughput, this is the
most important setting.

### Size it for your work

| Kind of work | Value to start with | Reason |
|--------------|---------------------|-----------|
| CPU-bound (ML inference, image processing) | number of CPU cores | More tasks than cores only adds context switches |
| IO-bound (API calls, database queries, file reads) | CPU cores × 2 | Tasks wait most of the time, so more tasks than cores help |
| Mixed | CPU cores × 1.5 | A balance between CPU use and IO wait |

### Slots and waiting tasks

The executor uses a semaphore of slots. When a task ends (success or
failure), it releases its slot at once. A task in the `Ready` state waits for
a free slot before the dispatcher sends it. The scheduler sends a task through
the dispatcher when its dependencies are complete and a slot is free.

An execution with a chain of tasks (A → B → C) uses only one slot at a time.
More concurrency helps when many executions run at the same time, or when a
workflow has parallel stages.

### Example

```rust
use cloacina::runner::DefaultRunnerConfig;

// An 8-core machine with IO-bound tasks:
let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(16)  // 8 cores × 2
    .build()?;

// An 8-core machine with CPU-bound tasks:
let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(8)   // the number of cores
    .build()?;
```

## 2. Scheduler

The `scheduler_poll_interval` (default **100 ms**) sets how often the
scheduler loop looks at the active executions, checks which tasks are ready,
and sends ready tasks to the executors. The lowest value is 10 ms.

### Latency against CPU

| Interval | Use | Effect |
|----------|----------|----------|
| 10-50 ms | Real-time or interactive workflows | Lower latency, more CPU and more database queries |
| 100 ms (default) | General use | A good balance for most work |
| 250-500 ms | Batch work, tasks of low priority | Less overhead, more scheduling latency |
| 1000 ms or more | Background maintenance workflows | Very low overhead, seconds of scheduling delay |

### What one poll does

At each tick, the scheduler:

1. Reads all active executions.
2. Loads the pending tasks of all active executions in one batch.
3. Groups the tasks by execution and checks the trigger rules.
4. Sets a task to `Ready` when its dependencies are complete.
5. Sends all `Ready` tasks to the executors through the dispatcher.

On an error, the scheduler waits longer before the next try (exponential
backoff, at most 30 seconds). After 5 errors in a row it logs a warning
(circuit-breaker).

### Configuration

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

// Low latency: check every 50 ms
let config = DefaultRunnerConfig::builder()
    .scheduler_poll_interval(Duration::from_millis(50))
    .build()?;

// Batch work: check every 500 ms
let config = DefaultRunnerConfig::builder()
    .scheduler_poll_interval(Duration::from_millis(500))
    .build()?;
```

### Database queries per poll

At an interval of 100 ms, the scheduler runs about 10 query batches each
second. With N active executions, each batch has:

- 1 query for the active executions;
- 1 batch query for the pending tasks of all executions;
- N completion checks (one for each execution);
- some queries to dispatch `Ready` tasks.

A longer interval gives fewer queries in the same proportion.

## 3. Database

### Pool size

The `db_pool_size` (default **10**) sets the number of connections in the
pool. Use this rule:

```
db_pool_size >= max_concurrent_tasks + background_services + headroom
```

These background services use connections:

- the scheduler loop;
- the cron scheduler;
- the registry reconciler;
- the stale claim sweeper (the only path that recovers tasks);
- the cron recovery service.

```rust
use cloacina::runner::DefaultRunnerConfig;

// For 16 concurrent tasks:
let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(16)
    .db_pool_size(25)  // 16 tasks + 5 background services + 4 headroom
    .build()?;
```

### PostgreSQL and SQLite

| Property | SQLite | PostgreSQL |
|---------------|--------|------------|
| Concurrent writes | One writer at a time (a lock) | Many writers at the same time (MVCC) |
| Network latency | None (in the process) | Yes (also on localhost) |
| WAL mode | On for each connection | Not applicable (MVCC) |
| Best for | Development, one node, low concurrency | Production, many nodes, high concurrency |

### SQLite WAL

Cloacina sets `PRAGMA journal_mode=WAL` and `PRAGMA busy_timeout=30000` on
each SQLite connection. You give no URL parameter, and Cloacina reads none:

```
sqlite:///path/to/cloacina.db
```

In WAL mode, readers can read while a writer writes. The busy timeout (30
seconds) prevents an immediate `SQLITE_BUSY` error when connections compete.

### The connection pool

The pool is a `deadpool` pool:

- It makes connections when it needs them, up to `db_pool_size`.
- It uses idle connections again, so a query does not open a new connection.
- When the pool has no free connection, the caller waits until a connection
  comes back.
- On PostgreSQL, each connection runs `SET search_path` (and `SET ROLE` for a
  tenant pool) when the pool gives it out.

If the log shows warnings that the pool is exhausted, increase `db_pool_size`
or decrease `max_concurrent_tasks`.

## 4. Time limits

### Time limit of a task

The `task_timeout` (default **300 seconds**, 5 minutes) is the longest time
that one task can run. If a task runs longer, the runner sets it to failed.
The retry policy of the task then decides if it runs again.

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

// A short limit for fast tasks (API calls)
let config = DefaultRunnerConfig::builder()
    .task_timeout(Duration::from_secs(30))
    .build()?;

// A long limit for ML training tasks
let config = DefaultRunnerConfig::builder()
    .task_timeout(Duration::from_secs(1800))  // 30 minutes
    .build()?;
```

A task can set its own time limit. For that task, it replaces
`task_timeout`:

```rust
#[task(timeout_seconds = 1800)] // 30 minutes for this task only
async fn train_model(context: &mut Context<Value>) -> Result<(), TaskError> {
    // ...
    Ok(())
}
```

In Python: `@cloaca.task(timeout_seconds=1800)`. On an
[agent fleet](../../../explanation/service/execution-agent-fleet/#time-limits-and-retries),
a task that sets no limit gets the server's `--fleet-task-timeout-s`
(default 300). `--fleet-task-timeout-max-s` is the highest limit that a task
can get.

### Time limit of an execution

The `workflow_timeout` (default **`Some(3600 seconds)`**, 1 hour) is the
longest time of one execution, from start to end. Set it to `None` for no
limit.

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

// A strict limit for workflows with a service level agreement
let config = DefaultRunnerConfig::builder()
    .workflow_timeout(Some(Duration::from_secs(600)))  // 10 minutes in total
    .build()?;

// No limit for the execution (each task still has its own limit)
let config = DefaultRunnerConfig::builder()
    .workflow_timeout(None)
    .build()?;
```

### Time limits and retries

When a task passes its time limit:

1. The runner sets the task to `Failed`.
2. If the retry policy allows it (attempt < max_attempts), the task goes back
   to `Ready` with an exponential backoff delay (the `retry_at` timestamp).
3. The scheduler takes the task at the first poll after `retry_at`.
4. Each retry counts toward the time limit of the execution.

If `workflow_timeout` expires while a task waits for a retry, the execution
fails. Make the limit of the execution large enough for the worst case of
retries:

```
workflow_timeout >= (task_timeout * max_attempts * num_sequential_tasks) + scheduling_overhead
```

## 5. Cron schedules

### Poll interval

The `cron_poll_interval` (default **30 seconds**) sets how often the cron
scheduler checks all registered schedules and starts the executions that are
due.

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

// For schedules that need precision below one minute
let config = DefaultRunnerConfig::builder()
    .cron_poll_interval(Duration::from_secs(10))
    .build()?;

// Only hourly schedules: fewer database queries
let config = DefaultRunnerConfig::builder()
    .cron_poll_interval(Duration::from_secs(60))
    .build()?;
```

### Catch-up

Catch-up applies only to schedules with the `run_all` policy. With the
default policy, `skip`, a schedule runs one time after downtime. A `run_all`
schedule runs each fire time that it missed, the oldest first, one execution
at a time, so downtime does not start a storm. For example, a schedule that
runs every minute has 1,440 fire times after 24 hours of downtime. It runs
them one after the other.

`cron_max_catchup_executions` (default **100**, at most 1000) is the number of
missed fire times that the scheduler takes from the cron expression in one
pass. It is a batch size. It does not limit the catch-up, and it drops no
fire time: the fire times after the batch stay due.

```rust
use cloacina::runner::DefaultRunnerConfig;

let config = DefaultRunnerConfig::builder()
    .cron_max_catchup_executions(20)
    .build()?;
```

For no catch-up, use the `skip` policy on the schedule.

### Cron recovery

Cron recovery finds lost executions and runs them again:

| Parameter | Default | Purpose |
|-----------|---------|---------|
| `cron_enable_recovery` | `true` | Turns recovery on or off |
| `cron_recovery_interval` | 300 s (5 min) | How often recovery looks for lost executions |
| `cron_lost_threshold_minutes` | 10 | Minutes before recovery treats an execution as lost |
| `cron_max_recovery_age` | 86400 s (24 h) | Recovery ignores executions older than this |
| `cron_max_recovery_attempts` | 3 | Recovery stops after this number of tries |

For schedules that fire every minute or more often, set
`cron_lost_threshold_minutes` above the expected duration of an execution.
Otherwise recovery can treat a running execution as lost.

### Database load of frequent schedules

At each poll, the cron scheduler:

- reads all registered schedules;
- checks the last execution time of each;
- creates new executions for the schedules that are due;
- writes catch-up records when it is behind.

Increase `db_pool_size` for many schedules.

## 6. Registry and reconciler

### Reconcile interval

The `registry_reconcile_interval` (default **5 seconds**) sets how often the
reconciler looks for new or changed packages.

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

// Development: a short interval to load new packages quickly
let config = DefaultRunnerConfig::builder()
    .registry_reconcile_interval(Duration::from_secs(10))
    .build()?;

// Production: packages do not change often
let config = DefaultRunnerConfig::builder()
    .registry_reconcile_interval(Duration::from_secs(300))  // 5 minutes
    .build()?;
```

### Reconcile at start

With `registry_enable_startup_reconciliation` (default **true**), the runner
loads all packages at start. All workflows are then available at once, but
the start takes longer when there are many packages.

To make the start shorter:

```rust
use cloacina::runner::DefaultRunnerConfig;

let config = DefaultRunnerConfig::builder()
    .registry_enable_startup_reconciliation(false)
    .build()?;
```

### Storage backend

| `registry_storage_backend` | Where the runner keeps package archives |
|---------|-----------|
| `"filesystem"` (default) | In `registry_storage_path`, or in the folder `cloacina_registry` of the system temporary folder when no path is set |
| `"database"` (also `"sqlite"` or `"postgres"`) | In the database of the runner |

For `filesystem`, set `registry_storage_path` to a fast local disk (SSD or
NVMe), not a network mount. The default path is in the temporary folder.

```rust
use std::path::PathBuf;
use cloacina::runner::DefaultRunnerConfig;

let config = DefaultRunnerConfig::builder()
    .registry_storage_backend("filesystem")
    .registry_storage_path(Some(PathBuf::from("/var/lib/cloacina/registry")))
    .build()?;
```

## 7. Computation graphs

A computation graph runs for a long time and reacts to events. It runs apart
from the workflow scheduler. A workflow keeps its state in the database. A
graph keeps its state in memory. To tune workflows, you tune database
throughput. To tune graphs, you tune channel capacity and reactor latency.

### Channel capacity

The boundary channel between the accumulators and the reactor has **256
slots** (set in `load_graph` of the graph scheduler). The merge channel in
each accumulator has **1024 slots** by default
(`AccumulatorRuntimeConfig::default()`).

If the accumulators make data faster than the reactor can use it, the channel
fills and backpressure slows the producers.

For sources with high throughput, increase `merge_channel_capacity`:

```rust
use cloacina::computation_graph::accumulator::AccumulatorRuntimeConfig;

let config = AccumulatorRuntimeConfig {
    merge_channel_capacity: 4096,  // 4 × the default, for sources with high volume
};
```

### Batch accumulators

A batch accumulator keeps events in a buffer and flushes them on a signal, on
a timer or at a size:

| Parameter | Default | Effect |
|-----------|---------|--------|
| `flush_interval` | None | Flush on a timer (for example every 100 ms) |
| `max_buffer_size` | None | Flush at a size (for example every 1000 events) |

For streams with high throughput, set both to limit memory and latency:

```rust
use std::time::Duration;
use cloacina::computation_graph::accumulator::BatchAccumulatorConfig;

let config = BatchAccumulatorConfig {
    flush_interval: Some(Duration::from_millis(100)),
    max_buffer_size: Some(1000),
};
```

### Input strategy of the reactor

The `InputStrategy` sets how the reactor uses boundaries:

- **Latest**: one slot for each source. Each update writes over the slot. The
  reactor fires with the newest data. Use it for a real-time dashboard where
  only the newest value is important.
- **Sequential**: the reactor keeps the boundaries in order, and runs one
  traversal for each boundary. Use it for event sourcing, where each boundary
  must have a traversal.

Under high load, `Latest` is faster because it joins rapid updates.
`Sequential` skips no boundary, but it falls behind if the graph function is
slower than the rate of input.

### Graph compilation

The runner compiles a graph (from the DSL into a `CompiledGraphFn`) one time,
when it loads the graph. The compiled function is a closure over the input
cache. A traversal does not compile again. For a packaged graph, the
compilation occurs during reconciliation.

### Health polls of the reactor

At start, the reactor checks the health of the accumulators every **100 ms**
until all accumulators are `Live`. After that, a monitor checks every
**1 second** for disconnected accumulators. You cannot change these
intervals.

## 8. Monitoring

### Metrics to watch

Cloacina writes these metrics through the `metrics` crate:

| Metric | Type | Labels | What it tells you |
|--------|------|--------|-------------------|
| `cloacina_tasks_total` | Counter | `status`, `reason`, `workflow`, `tenant` | The rate of finished tasks |
| `cloacina_workflows_total` | Counter | `status`, `reason`, `workflow`, `tenant` | The rate of finished executions |
| `cloacina_waiting_tasks` | Gauge | `tenant`, `pool`, `priority` | Ready tasks that wait for capacity (an agent or an executor slot) |
| `cloacina_oldest_waiting_task_age_seconds` | Gauge | `tenant`, `pool`, `priority` | How long the oldest of them has waited |
| `cloacina_schedule_lag_seconds` | Gauge | `tenant` | How late the most overdue cron schedule is |

Watch these values with the system metrics:

- **Queue depth:** `cloacina_waiting_tasks` for `Ready` tasks that wait for
  capacity. For executions in `Pending`, query the database.
- **Execution latency:** the time from the start of an execution to its end.
- **Pool use:** the wait time for a connection from the pool.
- **Duration of a scheduler loop:** the `debug` log level shows each cycle.

### Log levels to find the cause of slow work

```bash
# Production
RUST_LOG=cloacina=info

# Find the cause of scheduling delays
RUST_LOG=cloacina::execution_planner=debug

# Find the cause of task problems
RUST_LOG=cloacina::executor=debug

# All details (a large overhead: never in production)
RUST_LOG=cloacina=trace
```

At the `debug` level, the scheduler loop logs the result of each cycle
(`Scheduling loop completed successfully`). Use it to measure the real poll
timing. At an interval of 100 ms, this adds 10 log lines each second.

### OpenTelemetry

If you use the `metrics` crate with an OpenTelemetry exporter:

- A counter increment is an atomic add.
- A histogram observation also sorts into buckets.
- The export interval sets the network overhead. In production, use an export
  interval of 10 to 30 seconds.
- The runner makes a tracing span (`runner_task`) for each task.

## 9. Production profiles

### Low latency (target: less than 100 ms scheduling delay)

For interactive workflows where users wait for the result:

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(16)
    .scheduler_poll_interval(Duration::from_millis(25))
    .task_timeout(Duration::from_secs(30))
    .workflow_timeout(Some(Duration::from_secs(120)))
    .db_pool_size(30)
    .enable_cron_scheduling(false)       // turn off if you do not use it
    .enable_registry_reconciler(false)   // load workflows at start only
    .enable_claiming(true)
    .heartbeat_interval(Duration::from_secs(5))
    .build()?;
```

What it needs:

- PostgreSQL (SQLite has one writer at a time, which adds latency under load).
- SSD storage for the database.
- Network latency to PostgreSQL below 1 ms (the same host or the same
  availability zone).

### High throughput (target: more than 1000 executions each minute)

For batch work with many executions at the same time:

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(32)
    .scheduler_poll_interval(Duration::from_millis(50))
    .task_timeout(Duration::from_secs(300))
    .workflow_timeout(Some(Duration::from_secs(3600)))
    .db_pool_size(50)
    .cron_poll_interval(Duration::from_secs(30))
    .cron_max_catchup_executions(10)
    .registry_reconcile_interval(Duration::from_secs(120))
    .enable_claiming(true)
    .heartbeat_interval(Duration::from_secs(10))
    .build()?;
// stale_claim_sweep_interval (default 30 s) and stale_claim_threshold
// (default 60 s) also have builder setters to tune failover.
```

What it needs:

- PostgreSQL.
- A database connection limit of at least (number of runners ×
  `db_pool_size`) plus the connections of other applications.
- Horizontal scale: run many runner instances with `enable_claiming(true)`,
  so that they share the work.

### Batch work (low resource use)

For nightly or weekly batch work where latency is not important:

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(4)
    .scheduler_poll_interval(Duration::from_millis(500))
    .task_timeout(Duration::from_secs(1800))       // 30 min for each task
    .workflow_timeout(Some(Duration::from_secs(14400)))  // 4 hours in total
    .db_pool_size(10)
    .cron_poll_interval(Duration::from_secs(60))
    .cron_max_catchup_executions(1)     // read one missed fire time in each pass
    .registry_reconcile_interval(Duration::from_secs(300))
    .enable_claiming(false)             // one node: no claim overhead
    .build()?;
```

SQLite is acceptable for batch work on one node.

### PostgreSQL settings for Cloacina

These PostgreSQL settings are a start point:

```ini
# Connections
max_connections = 200              # >= the sum of all runner pool sizes + overhead
idle_in_transaction_session_timeout = '30s'  # stops leaked connections

# Write performance
synchronous_commit = on            # keep on for durability; off only for benchmarks
wal_level = replica                # allows streaming replication
checkpoint_completion_target = 0.9

# Query performance
effective_cache_size = 12GB        # about 75% of the RAM
shared_buffers = 4GB               # about 25% of the RAM
work_mem = 64MB                    # memory for each sort or hash
```

### Connection pools with PgBouncer

PgBouncer is a connection pooler for PostgreSQL. It sits between the
application and PostgreSQL, and sends many client connections over fewer
server connections.

When a Cloacina pool gives out a connection, it runs `SET search_path` (and
`SET ROLE` for a tenant pool). These are session settings. In PgBouncer
`transaction` mode, a session setting does not stay with the client between
transactions, so a later query can run with a different schema. Use
`session` mode:

```ini
[pgbouncer]
pool_mode = session        # Cloacina sets search_path and role for each session
max_client_conn = 400      # all clients of all runners
default_pool_size = 40     # connections to PostgreSQL for each database
reserve_pool_size = 5      # more connections for bursts of load
reserve_pool_timeout = 3   # seconds before PgBouncer uses the reserve pool
server_idle_timeout = 300  # close idle server connections after 5 min
```

### Horizontal scale with task claims

When you run many runner instances:

```rust
use std::time::Duration;
use cloacina::runner::DefaultRunnerConfig;

let config = DefaultRunnerConfig::builder()
    .max_concurrent_tasks(16)
    .enable_claiming(true)
    .heartbeat_interval(Duration::from_secs(10))
    .stale_claim_threshold(Duration::from_secs(60))     // must be greater than heartbeat_interval
    .stale_claim_sweep_interval(Duration::from_secs(30))
    .runner_id(Some("runner-east-1".to_string()))
    .runner_name(Some("East Region Runner 1".to_string()))
    .build()?;
```

The claim system:

- makes sure that one runner runs each task;
- uses heartbeats to show that a runner is alive (default: every 10 seconds);
- takes back a claim after the threshold (default: 60 seconds; it must be
  greater than the heartbeat interval);
- uses the sweep interval (default: 30 seconds) to set how fast another
  runner gets the tasks of a crashed runner.

Set `stale_claim_threshold` from your longest expected network partition or
pause. If it is too short, a task can run twice. If it is too long, failover
is slow.

## Summary of defaults

| Parameter | Default | Unit |
|-----------|---------|------|
| `max_concurrent_tasks` | 4 | tasks |
| `scheduler_poll_interval` | 100 | ms |
| `task_timeout` | 300 | seconds |
| `workflow_timeout` | 3600 | seconds |
| `db_pool_size` | 10 | connections |
| `cron_poll_interval` | 30 | seconds |
| `cron_max_catchup_executions` | 100 | executions |
| `cron_recovery_interval` | 300 | seconds |
| `cron_lost_threshold_minutes` | 10 | minutes |
| `cron_max_recovery_age` | 86400 | seconds |
| `cron_max_recovery_attempts` | 3 | attempts |
| `trigger_base_poll_interval` | 1 | seconds |
| `trigger_poll_timeout` | 30 | seconds |
| `registry_reconcile_interval` | 5 | seconds |
| `heartbeat_interval` | 10 | seconds |
| `stale_claim_sweep_interval` | 30 | seconds |
| `stale_claim_threshold` | 60 | seconds |

## Related resources

- [Explanation: Performance Characteristics](../../../explanation/service/performance-characteristics/)
- [Explanation: Database Backends](../../../explanation/service/database-backends/)
- [How-to: Production Deployment](../production-deployment/)
- [How-to: Multi-Tenant Setup](../multi-tenant-setup/)
