---
title: "Agent Flags"
description: "Each flag of cloacina-agent, generated from its command."
sidebar:
  order: 16
---

This page is generated from the command of `cloacina-agent` (its `clap` definition). Do not edit it by hand. To write it again, run `angreal docs flags`. In CI, `angreal docs flags --check` fails when the page is different from the code.

Each flag has an anchor: the command path and the flag joined by `--`, for example `#cloacina-agent--flag-name`. A default is the value that `--help` shows; `~` is the home folder of the user that runs the program.

## cloacina-agent

DB-less execution agent for the Cloacina fleet.

| Flag | Environment variable | Default | Description |
|------|----------------------|---------|-------------|
| <a id="cloacina-agent--server"></a>`--server <SERVER>` | `CLOACINA_SERVER` | — | Server base URL (e.g. `http://localhost:8080` or `https://api.example.com`).<br><br>Required. |
| <a id="cloacina-agent--ca-file"></a>`--ca-file <CA_FILE>` | `CLOACINA_AGENT_CA_FILE` | — | A PEM file of CA certificates to trust for an `https://` server, in addition to the system roots: for a mesh or gateway whose certificate a private CA signs. A file that cannot be read or holds no certificate stops the agent at start. |
| <a id="cloacina-agent--api-key-file"></a>`--api-key-file <API_KEY_FILE>` | `CLOACINA_API_KEY_FILE` | — | File that holds the API key (surrounding whitespace is ignored). Use it in place of `CLOACINA_API_KEY`, not with it. |
| <a id="cloacina-agent--agent-id"></a>`--agent-id <AGENT_ID>` | `CLOACINA_AGENT_ID` | — | Optional caller-chosen agent id; server assigns one if omitted. The Kubernetes actuator sets it to the pod's name. |
| <a id="cloacina-agent--max-concurrency"></a>`--max-concurrency <MAX_CONCURRENCY>` | `CLOACINA_AGENT_MAX_CONCURRENCY` | `4` | Max concurrent work packets this agent will accept. |
| <a id="cloacina-agent--drain-seconds"></a>`--drain-seconds <DRAIN_SECONDS>` | `CLOACINA_AGENT_DRAIN_SECONDS` | `25` | On SIGTERM, how long the agent lets the work it runs finish before it hands the rest back to the server and exits. It takes no new work from the signal on. Keep it under the pod's termination grace period. |
| <a id="cloacina-agent--capabilities"></a>`--capabilities <CAPABILITIES>` | — | — | Free-form capability tags advertised at registration.<br><br>Takes a list separated by `,`. |
| <a id="cloacina-agent--pool"></a>`--pool <POOL>` | `CLOACINA_AGENT_POOL` | — | The agent pool this agent is in. Registered as the capability `pool:<name>`. Not set: the server counts the agent in `default`. |
| <a id="cloacina-agent--cpu"></a>`--cpu <CPU>` | `CLOACINA_AGENT_CPU` | — | Total CPU this agent offers to tasks, a Kubernetes quantity (`4`, `500m`). Reported at registration; the server places tasks by their CPU requests against it. Not set: the agent reports none and the server packs it by `--max-concurrency` only. The agent does not cap a task's CPU by it. |
| <a id="cloacina-agent--memory"></a>`--memory <MEMORY>` | `CLOACINA_AGENT_MEMORY` | — | Total memory of this agent, a Kubernetes quantity (`32Gi`, `512Mi`): the memory limit of its pod. The agent keeps `--reserved-memory` of it and reports the rest at registration as what it offers to tasks. A task's memory request is its limit; a task with no request gets the offered memory divided by `--max-concurrency`. Not set: the agent reports none, and uses the limit of its own cgroup, if it has one, for the task limits. |
| <a id="cloacina-agent--reserved-memory"></a>`--reserved-memory <RESERVED_MEMORY>` | `CLOACINA_AGENT_RESERVED_MEMORY` | `128Mi` | The agent's own share of its memory, a Kubernetes quantity, or `0`. Taken off `--memory` before the rest is offered to tasks. |
| <a id="cloacina-agent--task-address-space-factor"></a>`--task-address-space-factor <TASK_ADDRESS_SPACE_FACTOR>` | `CLOACINA_AGENT_TASK_ADDRESS_SPACE_FACTOR` | `8` | The address-space ceiling of a task's worker process, as a multiple of the task's memory limit (64 GiB is added). A backstop behind the memory watchdog, set with `setrlimit` on Linux. `0`: no ceiling. |
| <a id="cloacina-agent--warm-workers"></a>`--warm-workers <WARM_WORKERS>` | `CLOACINA_AGENT_WARM_WORKERS` | — | The most idle warm workers the agent keeps: worker processes that keep a package version loaded for the next job of the same package version, tenant and memory limit. Default: the value of `--max-concurrency`. `0`: none; each job gets a new worker. |
| <a id="cloacina-agent--warm-worker-idle-seconds"></a>`--warm-worker-idle-seconds <WARM_WORKER_IDLE_SECONDS>` | `CLOACINA_AGENT_WARM_WORKER_IDLE_SECONDS` | `60` | Seconds a warm worker may stay idle before the agent ends it. |
| <a id="cloacina-agent--warm-worker-max-jobs"></a>`--warm-worker-max-jobs <WARM_WORKER_MAX_JOBS>` | `CLOACINA_AGENT_WARM_WORKER_MAX_JOBS` | `100` | The jobs after which a worker process is replaced. A new worker of its key loads the package in the background; the old one takes jobs until the new one has loaded, then ends. |
| <a id="cloacina-agent--warm-worker-max-memory-percent"></a>`--warm-worker-max-memory-percent <WARM_WORKER_MAX_MEMORY_PERCENT>` | `CLOACINA_AGENT_WARM_WORKER_MAX_MEMORY_PERCENT` | `50` | A worker that holds more than this share of its jobs' memory limit after a job, in percent, is ended and not used again. |
| <a id="cloacina-agent--task-output-masking"></a>`--task-output-masking <TASK_OUTPUT_MASKING>` | `CLOACINA_AGENT_TASK_OUTPUT_MASKING` | `true` | Replace the exact values of a task's own secrets by `***` in the output the agent logs and sends with the result. Only exact values: an encoded, cut or joined value, a secret the task fetched itself, and context values are not found. Default `true`.<br><br>Values: `true`, `false`. |
| <a id="cloacina-agent--target-triple-override"></a>`--target-triple-override <TARGET_TRIPLE_OVERRIDE>` | — | — | Override the host target triple the agent advertises (rarely needed — useful for testing the fail-closed target-triple check on a homogeneous host). |
| <a id="cloacina-agent--cache-dir"></a>`--cache-dir <CACHE_DIR>` | `CLOACINA_AGENT_CACHE_DIR` | — | Directory used to cache fetched artifacts by digest. Defaults to `<TMPDIR>/cloacina-agent-cache`. Reuses cached cdylibs across work packets to skip the REST fetch on cache hit. |
| <a id="cloacina-agent--max-unpacked-bytes"></a>`--max-unpacked-bytes <MAX_UNPACKED_BYTES>` | `CLOACINA_MAX_UNPACKED_BYTES` | `524288000` | The largest size, in bytes, that a package archive may unpack to. The agent refuses to load a package or a provider archive that unpacks to more. Default: 524288000 (500 MiB). The limits of 10,000 entries and of 10 times the archive size stay. |
| <a id="cloacina-agent--log-format"></a>`--log-format <LOG_FORMAT>` | `CLOACINA_AGENT_LOG_FORMAT` | `text` | Format of the agent's log lines on stdout: `text`, or `json` (one JSON object per line, for a log stack). In `json`, a line written while a task runs has the task's ids under `span`. |
| <a id="cloacina-agent--extra-ca-bundle"></a>`--extra-ca-bundle <PATH>` | `CLOACINA_EXTRA_CA_BUNDLE` | — | A PEM file of CA certificates that the outbound HTTPS calls (`wasi:http`) of WASM plugins trust in addition to the public roots: for an internal service whose certificate a private CA signs. The agent's workers get it too. The file is read once at start; a file that is missing, empty or holds a certificate that is not valid stops the start. It grants no egress. Not the CA of the server connection: that is `--ca-file`. |
