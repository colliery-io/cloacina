---
title: "02 - The Web UI"
description: "Connect the Cloacina web UI to a server, execute a workflow, and watch it run live."
sidebar:
  order: 12
---

In this tutorial, you start the Cloacina web UI and connect it to a `cloacina-server`.
Then you watch a workflow execute in real time.
You learn how the UI authenticates, where each view of the server is, and how the live execution stream works.

## What you learn

- How to start the full UI demo stack with one command.
- How to connect the UI to a server with an API key.
- How to upload a packaged workflow, execute it, and follow its events live.
- Where the continuous workload of the demo comes from.

## Prerequisites

- A checkout of the Cloacina repository, with `angreal` and Docker (with Compose).
  The server, the compiler, the execution-agent fleet and the UI build and run in containers.
  Thus you do not need Rust or Node on your host.

## Step 1 — Start the stack

From the root of the repository, run:

```bash
angreal ui up
```

This command builds and starts the Docker Compose demo stack. The stack has these parts:

- PostgreSQL and Kafka
- A `cloacina-server` with CORS (cross-origin resource sharing) on
- A `cloacina-compiler` in the stack, which builds the packages that you upload
- An execution-agent fleet of 3 agents, which runs the tasks
- A packer and a seed job that run one time and load the demo packages
- A producer that sends live data to the computation graphs

The first start builds the images and compiles the demo packages, so it takes some minutes.
When the stack is ready, the command prints the connection details:

```
  UI:      http://localhost:8080
  Server:  http://localhost:8080
  Connect with →  server:  http://localhost:8080
                  api key: clk_demo_bootstrap_key_0001
                  tenant:  public
```

The UI and the API have the same origin, because `cloacina-server` **embeds the web UI**. See [Embedded Web UI](../../../how-to/service/embedded-ui/).

> **Why the compiler?** `cloacina-server` does not build the packages that you upload.
> A separate `cloacina-compiler` polls the database and builds them. The demo stack runs a compiler.
> Without a compiler, uploaded packages stay `pending`.

## Step 2 — Connect

Open <http://localhost:8080>. The **Connect** screen opens. It shows the server URL and the tenant (`public`).
Paste the bootstrap API key from step 1, and click **Connect**.
The UI keeps the API key in `sessionStorage` for the browser tab only. When you close the tab, the browser deletes the key.

The **Overview** dashboard opens. It shows a status summary, a graph summary and the most recent executions.

## A tour of the views

The console has two sections. **Orchestration** has Workflows, Triggers and Graphs.
**System** has Operations, Agent fleet, API Keys, Accounts and Settings.

### Overview

The first dashboard shows:

- The counts of registered, running, completed and failed executions.
- A live **service health** row: server, compiler, reconciler, scheduler, database and agents.
- The executions that run now, a summary of the computation graphs, and the most recent completed executions.

<img src="../../../images/web-ui/01-overview.png" alt="Overview dashboard" />

### Workflows

This view shows the package catalog as a table. Each row shows the package, the version, the task count and the last update.
It also shows a strip of recent executions: one dot for each execution, with the color of its result.
Each row also has a **Pause** column and a **Run** column. **Upload package** registers a new `.cloacina` archive.

<img src="../../../images/web-ui/02-workflows.png" alt="Workflows list" />

The page of a workflow has two tabs:

- **Current execution** (the default) shows the most recent execution of the workflow.
  If an execution runs now, the tab shows that execution. The view has the DAG in status colors, the task table,
  a timeline and the live event log. A link opens the full execution page.
- **Operational history** shows totals for the recent executions:
  - A summary strip: executions analyzed, success rate, average duration and failed executions.
  - An **outcomes** table for each task: completed, failed, skipped and retried counts, and the average duration ± σ.
  - An **average task timing** gantt chart with variance bands.
  - The task DAG, a heatmap of recent executions, and the named instances of the workflow.

<img src="../../../images/web-ui/03-workflow-detail.png" alt="Workflow detail — operational view" />

### Executions

This view lists all executions, newest first, with their status and times.

<img src="../../../images/web-ui/04-executions.png" alt="Executions list" />

The page of an execution shows the **task graph** in status colors:

- Running is blue.
- Completed is green.
- Failed shows in red.
- **Skipped** is salmon, with a dashed line. A skipped task is on a branch that the execution did not take.

The page also shows the task table, a timeline and the live **Event log**.
Click a task node to see the definition of that task.

<img src="../../../images/web-ui/05-execution-detail.png" alt="Execution detail — status-colored DAG, tasks, timeline, event log" />

### Triggers

This view has two sections:

- **Cron schedules** show cron expressions with the time of the next and the last execution.
- **Polling triggers** show triggers that the scheduler polls at each poll interval.
  The last and next times come from the real poll times of the scheduler, and they update live.

Each row has a **Fire** column and a **Run** column. **Fire** (⚡) sends an event to the trigger,
and the trigger sends it to all its subscribers. **Run** (▶) runs the workflow now.

<img src="../../../images/web-ui/06-triggers.png" alt="Triggers" />

### Graphs

This view is a dashboard of the computation graphs. An overview strip shows the graphs that run,
the total fires, the last fire, the live accumulators and the most active graph.
Below it are the graphs, reactors and accumulators sections. Each graph shows its fire rate,
and each reactor has a **force-fire** control.

<img src="../../../images/web-ui/07-graphs.png" alt="Graphs list" />

The page of a graph has two tabs:

- **Live** shows the topology (accumulators → reactor → compute nodes) and a table of accumulators.
  The table shows availability, event counts and the age of the last event.
  A `socket_only` source is healthy when its ingest endpoint is up.
- **Operational history** shows a sparkline of the fires in each minute of the last hour.
  It also shows a log of recent fires, with the outcome, duration and inputs of each fire.

<img src="../../../images/web-ui/08-graph-detail.png" alt="Graph detail — operational view" />

You can fire a graph yourself. **Force-fire** fires the reactor, with typed inputs if the reactor declares them.
In each accumulator row, **inject** opens a typed form. The form comes from the boundary schema that the source declares.

<img src="../../../images/web-ui/09-inject-modal.png" alt="Typed inject form for an accumulator" />

### Agent fleet

In **System**, the **Agent fleet** view shows the execution-agent pool of this tenant:

- **Provisioned**: the requested count of agents.
- **Running**: the agents that the server has registered now.
- **Effective limit**: the limit of the tenant.

A tenant admin can change the size of the pool in the view.

**Provision +1** adds an agent, and it is off at the limit. **Deprovision −1** removes an agent, down to 0.
A user with read access sees the numbers but not the controls.
The UI shows the controls by role, and the server also checks the role of each request. See
[Execution-Agent Fleet](../../../explanation/service/execution-agent-fleet/#capacity-limits--autoscaling).

## Step 3 — See the live demo

You do not need to add data. The stack has a continuous workload:

- A driver starts executions of `demo_slow_workflow` at an interval.
- A cron trigger and a poll trigger fire on their own schedules.
- The producer sends market data to the computation graphs, so they fire continuously.

Thus the **Executions**, **Triggers** and **Graphs** views show live activity when you connect.

The demo also loads more example packages. These include a DAG of 20 tasks (`complex_dag_workflow`) and
some computation graphs.

## Step 4 — Watch an execution live

Go to **Executions**. New executions appear in the list. Click an execution of `demo_slow_workflow` that runs now.
Its page shows a **live** badge. The **Event log** shows the task events as each of the six tasks completes.
When the execution ends, the page shows its final status.

This is the live delivery stream. It is the same WebSocket that the SDK uses. The UI removes duplicate events by their sequence number.

Open a **failed** execution to see its error and its event history.
`demo_fail_workflow` gives failed executions to examine.

## Step 5 — Upload and execute your own workflow

1. Go to **Workflows → Upload**.
2. Select a `.cloacina` package, and upload it.
3. Wait for the compiler to build it. Then open the page of the workflow.
4. Click **Execute**. You can give a JSON context. The UI starts the execution and opens its live view.

## What's next

- [Deploy the web UI](../../../how-to/service/deploy-the-web-ui/) as a container for any server.
- Manage tenant API keys in the **API Keys** view. When you create an API key, the view shows it only one time. Copy it then.
