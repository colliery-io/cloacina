---
title: "Find a Task's Logs"
description: "Read the end of a task's output and the traceback of a failed Python task, find a task's lines in the agent's log by its ids, and link the task view to your log stack."
sidebar:
  order: 84
---

Cloacina keeps the result of a task. For a task that runs on an agent, it
also keeps the end of what each attempt printed. The full output is in the
log of the process that ran the task.

## What Cloacina keeps for a task

| Where | What |
|-------|------|
| `last_error` | The failure message of the last attempt. For a Python task: the exception type and text. |
| `error_details` | For a failed Python task: the traceback. For a skipped or abandoned task: the reason. |
| `attempt_errors` | The error of each failed attempt, with its attempt number: the message and the traceback. A task that the runner tried again keeps the errors of the earlier attempts. |

All three are fields of each task in
`GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks`, and the task table
of the web UI shows them. Run-history retention deletes them together with
the execution.

The traceback is the output of Python's `traceback.format_exception`, at
most 16 KiB. For a longer traceback, Cloacina keeps the end, and the first
line tells how many bytes it removed. Retry conditions read the message only,
not the traceback. A Rust task has no traceback.

## The end of the output of a task

An agent runs each task in a worker process. It reads the stdout and stderr
of the worker as one stream, and keeps the end of each attempt, whether it
succeeded or failed. The server stores this text with the result. A worker
that the agent stops at a limit leaves the text that it wrote before the
stop.

Read the output when the attempt has ended:

| Where | How |
|-------|-----|
| Web UI | **Output** in the task table of an execution: each attempt, with its number and size. |
| `cloacinactl` | `cloacinactl execution output <execution id> <task id> [--attempt N]` |
| HTTP | `GET /v1/tenants/{tenant_id}/executions/{exec_id}/tasks/{task_id}/output[?attempt=N]` |
| Clients | `get_task_output` (Rust, Python), `getTaskOutput` (TypeScript) |

The task id is the `id` of the task in the task list. A `read` key of the
tenant can read the output.

For each attempt, the response has `attempt`, `output`, `total_bytes`,
`cut` (`true` when Cloacina removed the start) and `recorded_at`. Cloacina
cuts longer output at its start, and keeps the end. Output never
causes a task to fail. Cloacina replaces bytes that are not UTF-8 with
U+FFFD.

`--task-output-max-bytes` of the server sets the bytes kept for each attempt
(default 256 KiB, `0` keeps none). The server deletes a stored output after
`--task-output-retention-days` (default 30), also when run-history retention
is off. The agent replaces the exact values of the
secrets of the task with `***` (`--task-output-masking`, default `true`).
See the [server flags](../../../reference/server-flags/#cloacina-server--task-output-max-bytes)
and the [agent flags](../../../reference/agent-flags/#cloacina-agent--task-output-masking).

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
| An agent, in a worker process | The log of the agent (the pod or container log), one line for each line of output, with the ids of the task. |
| An agent, `inline = true` | The stdout and stderr of the agent, as the task wrote them. |
| The in-process executor of the server | The stderr of the server, and the JSON log file under `--home`. |
| The embedded runner, `cloacinactl daemon` | The stdout of the host program and its logger. |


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

In the text format, the fields come before the message
(`task{tenant=acme workflow=etl execution_id=… attempt=2 …}: …`). In the JSON
format, they are under `span`. The ids are on a line at all log levels.

### Which lines have the ids

The ids are on each line that the agent, the server or the engine write with
their logger while the task runs. They are also on these lines:

- the `tracing` and `log` lines of a Rust task, and of a native constructor
  provider, that run in the call of the task. The process filter applies:
  `RUST_LOG=info` drops a `debug!` of the task.
- each line that a task writes on stdout or stderr in a worker process of an
  agent (`print`, Python `logging`, `println!`, native libraries). The
  agent writes it at info, with the target `task_output`.
- the lines of a Rust poll trigger that an agent polls. They have the ids of
  the poll: `tenant`, `package`, `trigger` and `poll_id` of a span named
  `poll`.

These lines do not have the ids:

- stdout, stderr and Python `logging` outside a worker process of an agent
  (`inline = true`, the in-process executor, the embedded runner);
- lines that a worker process writes while no task runs on it (target
  `worker_output`, with the `pid` of the worker);
- lines from a thread that the task starts itself, and from the `source`
  iterator of a stream accumulator of a native provider.

A package built against `cloacina-workflow-plugin` 0.12 or earlier writes no
`tracing` and `log` lines. A native provider built against
`cloacina-constructor-contract` 0.12 or earlier, and a wasm provider, write
none. To get them, build and
publish the package again.

To find the output of a task that has no ids, get the time range of the
attempt from the labelled lines. Then read the log of the same pod in that
range. With `--max-concurrency 1`, the range holds one task.

## JSON log lines

A log stack reads JSON lines without a parse rule. Set `--log-format json` on
`cloacina-agent` (`CLOACINA_AGENT_LOG_FORMAT`) and on `cloacina-server`
(`CLOACINA_LOG_FORMAT`). The default is `text`. The log file of the server
under `--home` is JSON in both formats. In the Helm charts, set `logFormat:
json` in `cloacina-agent`, and `server.logFormat: json` in
`cloacina-server`. The text lines of the agent have ANSI colour codes only
when its stdout is a terminal and `NO_COLOR` has no value.

The agents that the fleet actuator starts get their format from the server.
Set `CLOACINA_AGENT_LOG_FORMAT=json` in the environment of the server (chart:
`fleet.agentLogFormat: json`). It is one value for all tenants and pools. A
value that is not `text` or `json` stops the server at start. On Kubernetes,
a change restarts the agent pods. With Docker, a running container keeps its
format.

`cloacinactl daemon` and the embedded runner use the logger of the host
program.

## A log link on the task view

Set a URL template on the server. The task API then gives a `log_url` for
each task. The web UI shows it as **Logs ↗** in the task table of an
execution. With no template, there is no `log_url` and no link.

```bash
cloacina-server \
  --task-log-url-template 'https://logs.example.com/search?tenant={tenant}&run={execution_id}&task={task}&attempt={attempt}'
```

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

The variable is `CLOACINA_TASK_LOG_URL_TEMPLATE`, and the Helm value is
`server.taskLogUrlTemplate`.

The link opens your log stack. It works for a person who can sign in there.
The server does not get logs and does not check the URL.

### Example: Grafana with Loki

Make the query for a known execution in Grafana Explore, for example
`{app="cloacina-agent"} | json | span_execution_id="<execution id>" | span_attempt="<attempt>"`.
Copy the URL from the browser, and put `{execution_id}` and `{attempt}` in
place of the values. That URL is the template.

## See also

- [Alert on a Failed Run](../alert-on-a-failed-run/): a webhook with the failed tasks and their last error.
- [Observability](../../../explanation/service/observability/): metrics, logs and traces.
- [Environment Variables](../../../reference/environment-variables/) and the [CLI reference](../../../reference/cli/).
