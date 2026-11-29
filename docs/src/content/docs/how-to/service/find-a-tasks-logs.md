---
title: "Find a Task's Logs"
description: "Read the end of a task's output and the traceback of a failed Python task, find a task's lines in the agent's log by its ids, and link the task view to your log stack."
sidebar:
  order: 84
---

Cloacina keeps the result of a task. For a task that runs on an agent, it
also keeps the end of what each attempt printed. The full output is in the
log of the process that ran the task. This page shows:

- what Cloacina keeps for a task;
- how to find the lines of a task in the process log;
- how to link the web UI to your log stack.

## What Cloacina keeps for a task

| Where | What |
|-------|------|
| `last_error` | The failure message of the last attempt. For a Python task: the exception type and text. |
| `error_details` | For a failed Python task: the traceback. For a skipped or abandoned task: the reason. |
| `attempt_errors` | The error of each failed attempt, with its attempt number: the message and the traceback. A task that the runner tried again keeps the errors of the earlier attempts. |

All three are fields of each task in
`GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks`. In the task table
of an execution, the web UI shows these fields:

- `last_error` in the cell of the task;
- the details under **Details** in the same cell;
- the errors of the earlier attempts under **Earlier attempts**.

Run-history retention deletes them together with the execution.

The traceback is the output of Python's `traceback.format_exception`: the
frames, the exception, and the exceptions that caused it. Cloacina keeps a
maximum of 16 KiB. For a longer traceback, it keeps the end. The first line
then tells how many bytes it removed.

```text
Traceback (most recent call last):
  File "/cache/etl/tasks.py", line 12, in inner
    raise ValueError('bad row 7')
ValueError: bad row 7

The above exception was the direct cause of the following exception:

Traceback (most recent call last):
  File "/cache/etl/tasks.py", line 18, in load
    raise RuntimeError('load failed') from e
RuntimeError: load failed
```

Retry conditions (`TransientOnly`, error patterns) read the message only. A
word in the traceback does not make a failure transient.

`last_error` and `error_details` hold the failure of the attempt that failed
the task. An attempt that failed before a retry leaves no error in these
fields. Find it in `attempt_errors`, or in the process log by its `attempt`.

A Rust task has no traceback. Its failure is the message of the error that
it returns.

## The end of the output of a task

An agent runs each task in a worker process. It reads the stdout and stderr
of the worker as one stream, and keeps the last 256 KiB of each attempt.
The server stores this text with the result, one row for each attempt. It
does this for an attempt that succeeded and for one that failed. A worker
that the agent stops at the memory or time limit of the task leaves the
text that it wrote before the stop.

Read the output when the attempt has ended:

| Where | How |
|-------|-----|
| Web UI | **Output** in the task table of an execution: each attempt, with its number and size. |
| `cloacinactl` | `cloacinactl execution output <execution id> <task id> [--attempt N]` |
| HTTP | `GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output[?attempt=N]` |
| Rust client | `Client::get_task_output(exec_id, task_id, attempt, tenant)` |
| Python client | `client.get_task_output(exec_id, task_id, attempt=None, tenant=None)` |
| TypeScript client | `client.getTaskOutput(execId, taskId, { attempt, tenant })` |

The task id is the `id` of the task in
`GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks`. A key that can
read the execution can read its output (the `read` role of the tenant).

The response has these fields for each attempt:

- `attempt`: the attempt number;
- `output`: the kept text;
- `total_bytes`: the number of bytes that the attempt wrote in total;
- `cut`: `true` when Cloacina removed the start;
- `recorded_at`: the time of the record.

A task with no stored output gives an empty list.

Cloacina cuts longer output at its start, and keeps the end. Output never
causes a task to fail. Cloacina replaces bytes that are not UTF-8 with
U+FFFD.

| Setting | Env var | Default | Purpose |
|---------|---------|---------|---------|
| `cloacina-server --task-output-max-bytes` | `CLOACINA_TASK_OUTPUT_MAX_BYTES` | `262144` (256 KiB) | Bytes kept for each attempt. The server sends it to the agent with each task, and cuts again to it. `0` keeps none. |
| `cloacina-server --task-output-retention-days` | `CLOACINA_TASK_OUTPUT_RETENTION_DAYS` | `30` | Days that the server keeps a stored output. After that, the retention task deletes it, also when run-history retention is off. `0` keeps it for ever. |
| `cloacina-agent --task-output-masking` | `CLOACINA_AGENT_TASK_OUTPUT_MASKING` | `true` | Replace the exact values of the secrets of the task with `***`. |

`cloacinactl server start` takes the two server settings as flags, as env
vars, and as the `[server]` keys `task_output_max_bytes` and
`task_output_retention_days`. In the Helm chart `cloacina-server`, they are
`taskOutput.maxBytes` and `retention.taskOutputDays`. Run-history retention
deletes the output of an execution together with the execution.

### What masking covers

For each attempt, the agent unwraps the secrets of the task. It replaces the
exact value of each field of each such secret, one line at a time. It does
this before the line goes to its log or into the kept output. It does not
find:

- a value that the task encoded (base64, URL encoding, JSON escapes), cut,
  or put into a longer string;
- a value on two lines;
- a secret that the task got itself, a value in the context of the task, or
  personal data;
- the secrets of a graph traversal or a poll (they have none).

Stored output is tenant data. Treat it as you treat the logs of the task.

### What keeps no output

These run the task with no worker process. Their stdout and stderr belong to
the process, not to the task. Cloacina stores no output, and the output
route gives an empty list:

- a task marked `inline = true`, and each task on an agent on a system with
  no worker processes (not Unix);
- the in-process executor of the server (`--default-executor default`);
- the embedded runner and `cloacinactl daemon`;
- graph traversals and the polls of poll triggers.

You cannot see the output while the attempt runs. If an agent stops
unexpectedly, you lose the output end of the attempts that it ran. The pod
log still has the lines.

## Where the output of a task goes

| Task runs in | Output goes to |
|--------------|----------------|
| An agent (`cloacina-agent`), in a worker process | The log of the agent (stdout: the pod or container log), one line for each line of output, with the ids of the task. The server stores the end with the result (above). |
| An agent, `inline = true` | The stdout and stderr of the agent, as the task wrote them. |
| The in-process executor of the server | The stderr of the server. Log lines also go to the JSON log file under `--home`. |
| The embedded runner, `cloacinactl daemon` | The stdout of the host program and its logger. |

An agent runs the tasks of one tenant. The in-process executor of the server
runs the tasks of all tenants in one process.

## Ids on log lines

Each log line that the agent or the server writes while a task runs has the
ids of that attempt. They are the fields of a span named `task`:

| Field | Value |
|-------|-------|
| `tenant` | The tenant (`public` when there is none). |
| `workflow` | The workflow name. |
| `execution_id` | The id of the execution. |
| `task` | The full task name, as the task API gives it: `tenant::package::workflow::task`. |
| `attempt` | The attempt number, from 1. |
| `dispatch_id` | The id of this dispatch to an agent. Agent only. |

In the text format, the fields come before the message:

```text
2026-11-26T10:15:02.118Z  WARN task{tenant=acme workflow=etl execution_id=6f1c2b1e-58a0-4d0e-9a53-0c8a2f1f4a10 task=acme::etl_pkg::etl::load attempt=2 dispatch_id=0d9c7a52-4f43-41f0-8a39-5b0a3f6f7f11}: cloacina::registry: ...
```

In the JSON format, they are under `span`:

```json
{"timestamp":"2026-11-26T10:15:02.118Z","level":"WARN","fields":{"message":"..."},"target":"cloacina::registry","span":{"attempt":2,"dispatch_id":"0d9c7a52-4f43-41f0-8a39-5b0a3f6f7f11","execution_id":"6f1c2b1e-58a0-4d0e-9a53-0c8a2f1f4a10","name":"task","task":"acme::etl_pkg::etl::load","tenant":"acme","workflow":"etl"},"spans":[...]}
```

The ids are on a line at all log levels: `RUST_LOG=warn` keeps them on the
lines that it lets through.

### Which lines have the ids

- Lines that the agent, the server or the engine write with their logger
  while the task call runs. This includes the Rust side of a Python task.
- Lines of an embedded Rust task (compiled into the host program) that uses
  the `tracing` macros.
- Lines of a packaged Rust task that uses the `tracing` macros or the `log`
  crate. The process that runs the task writes them with its own logger: the
  agent or its worker process, the server, or the embedded runner. Each line
  keeps its level and target, and the filter of the process applies to it:
  `RUST_LOG=info` drops a `debug!` of the task.
- Lines of a packaged Rust poll trigger that an agent polls, with the
  `tracing` macros or the `log` crate. This applies in the agent process
  and in its worker process. These lines have the ids of the poll: the
  fields `tenant`, `package`, `trigger` and `poll_id` of a span named
  `poll`. The agent writes each line of a worker process at info, with the
  target `worker_output` and the `pid` of the worker.
- Lines of a native constructor provider (`runtime = "native"`) that uses the
  `tracing` macros or the `log` crate, from a task, trigger, accumulator or
  reactor member. The process that loaded the provider writes them, in the
  span of the call.
- Each line that a task writes on stdout or stderr in a worker process of an agent. This includes
  `print`, the Python `logging` module, `println!` / `eprintln!`,
  and native libraries. The agent writes each line to its log at info, with
  the target `task_output`, in the span of the task.

These lines do not have the ids:

- `print` in a Python task, and `println!` / `eprintln!` in a Rust task,
  outside a worker process of an agent. Examples are `inline = true`, the
  in-process executor of the server, and the embedded runner. The lines go
  to the stdout or stderr of the process, as the task wrote them.
- The Python `logging` module outside a worker process of an agent. Its
  handlers write on their own, to stderr unless the task sets them up.
- Lines that a worker process writes while no task runs on it (its start, a
  graph traversal, a poll). The agent writes them with the target
  `worker_output` and the `pid` of the worker.
- `tracing` and `log` lines of a packaged Rust task that come from a thread
  or a tokio task that the task starts itself. The process writes them with
  no ids.
- `tracing` and `log` lines of a package built against
  `cloacina-workflow-plugin` 0.12 or earlier. The process does not write
  them, and the package runs as before. To get them, build and publish the
  package again.
- `tracing` and `log` lines from the `source` iterator of a stream
  accumulator (`mode = stream`) of a native provider. The process writes
  them with no ids, because the iterator runs on its own thread.
- `tracing` and `log` lines of a native provider built against
  `cloacina-constructor-contract` 0.12 or earlier, and of a wasm provider.
  The process does not write them, and the provider runs as before.

To find the output of a task that has no ids, use the labelled lines:

1. Get the time range of the attempt from the labelled lines.
2. Read the log of the same pod in that time range.

With `--max-concurrency 1`, an agent runs one task at a time, so the range
holds one task.

## JSON log lines

A log stack reads JSON lines without a parse rule.

| Process | Flag | Env var | Default |
|---------|------|---------|---------|
| `cloacina-agent` | `--log-format <text\|json>` | `CLOACINA_AGENT_LOG_FORMAT` | `text` |
| `cloacina-server` | `--log-format <text\|json>` | `CLOACINA_LOG_FORMAT` | `text` |

The agent writes its log to stdout. The flag of the server sets the format
of stderr. The log file of the server under `--home` is JSON in both
formats.

The text lines of the agent have ANSI colour codes only in this case:
its stdout is a terminal, and `NO_COLOR` has no value. A pod log
or a file gets plain text. The same rule applies to the worker processes of
the agent. Their stdout is the pipe that the agent reads, so their lines
come to the log of the agent with no colour codes.

In the Helm charts: `logFormat: json` in `cloacina-agent`, and
`server.logFormat: json` in `cloacina-server`.

The agents that the fleet actuator of the server starts get their format
from the server:

- Set `CLOACINA_AGENT_LOG_FORMAT=json` in the environment of the server
  (`fleet.agentLogFormat: json` in the `cloacina-server` chart). The
  actuator then sets the same variable on each agent that it starts.
- It is one value for all tenants and pools. The default is `text`.
- A value that is not `text` or `json` stops the server at start.
- On Kubernetes, a change restarts the agent pods on the next reconcile.
- With the Docker actuator, a running agent container keeps its format. A
  container that starts after the change gets the new format.

`cloacinactl daemon` and the embedded runner use the logger of the host
program. Set a JSON format there.

## A log link on the task view

Set a URL template on the server. The task API then gives a `log_url` for
each task. The web UI shows it as **Logs ↗** in the task table of an
execution. With no template, there is no `log_url` and no link.

```bash
cloacina-server \
  --task-log-url-template 'https://logs.example.com/search?tenant={tenant}&run={execution_id}&task={task}&attempt={attempt}'
```

| Flag | Env var | Default | Purpose |
|------|---------|---------|---------|
| `--task-log-url-template <URL>` | `CLOACINA_TASK_LOG_URL_TEMPLATE` | — | URL of the logs of a task, with placeholders. Not set, or empty: no link. |

| Placeholder | Value |
|-------------|----------------|
| `{tenant}` | The tenant of the execution. |
| `{execution_id}` | The id of the execution. |
| `{task}` | The full task name. |
| `{attempt}` | The attempt number of the task. |

The values are the same as on the log lines, so a query made from them
finds the lines. The server percent-encodes each value. It keeps all other
text in braces as it is. The template must start with `http://` or
`https://`. With a different scheme, the server does not start.

`cloacinactl server start` takes the same flag and env var, and gives them
to the server. In the Helm chart `cloacina-server`, the value is
`server.taskLogUrlTemplate`.

The link opens your log stack. It works for a person who can sign in there.
The server does not get logs and does not check the URL.

### Example: Grafana with Loki

The JSON lines of the agents are in Loki under the label
`app="cloacina-agent"`. This query finds the lines of one attempt:

```text
{app="cloacina-agent"} | json | span_execution_id="<execution id>" | span_attempt="<attempt>"
```

To make the template:

1. In Grafana Explore, make the query for a known execution.
2. Copy the URL from the browser.
3. Put `{execution_id}` and `{attempt}` in place of the execution id and the
   attempt.

That URL is the template.

## See also

- [Alert on a Failed Run](../alert-on-a-failed-run/): a webhook with the failed tasks and their last error.
- [Observability](../../../explanation/service/observability/): metrics, logs and traces.
- [Environment Variables](../../../reference/environment-variables/) and the [CLI reference](../../../reference/cli/).
