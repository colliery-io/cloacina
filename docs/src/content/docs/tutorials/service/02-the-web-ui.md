---
title: "02 - The Web UI"
description: "Connect the Cloacina web UI to a server, run a workflow, and watch its execution live."
sidebar:
  order: 12
---

In this tutorial, you start the Cloacina web UI and connect it to a `cloacina-server`.
Then you watch an execution of a workflow in real time.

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
- A `cloacina-compiler`, which builds the packages that you upload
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

The UI and the API have the same origin, because `cloacina-server` **embeds the web UI**. See [Embedded Web UI](../../../how-to/service/deploy-the-web-ui/).

> **Why the compiler?** `cloacina-server` does not build the packages that you upload.
> Without a compiler, uploaded packages stay `pending`.

## Step 2 — Connect

Open <http://localhost:8080>. The **Connect** screen opens. It shows the server URL and the tenant (`public`).
Paste the bootstrap API key from step 1, and click **Connect**.

The UI keeps the API key in the `sessionStorage` of the browser tab. A link that you open in a new tab opens connected: the new tab takes the connection from the open tab. When you close the last tab, the browser deletes the key. See [The API key in the browser](../../../explanation/service/security-model/#the-api-key-in-the-browser).

## A tour of the views

The top bar is on every page. From left to right, it has these parts:

- The tenant switcher. It shows the tenant of the tab. Its list has the saved tenants of the tab, a button to remove each one, and **Add tenant**, which opens the connect screen.
- The breadcrumb of the page. Each part but the last is a link.
  An execution that you open from the page of a workflow shows **Workflows / package / execution**.
  An execution that you open from the page of a trigger shows **Triggers / trigger / execution**.
  An execution that you open in another way, or after a reload or from a link, shows **Executions / execution**.
- The search control, **Search or run a workflow**. See [Search](#search).
- The health control. It shows **Healthy** or the number of issues. An issue is a row of the **Health** page that shows a fault or a warning.
  When the live connection to the server closes and does not come back in 10 seconds, the control shows **Not answering**.
  Its menu lists each issue with a link to **Health**.
  The menu also has the theme (light, dark, hyper or system), the server URL, the server version and **Disconnect**.

<img src="../../../images/web-ui/11-health-menu.png" alt="The top bar with the tenant public, the breadcrumb Overview, the search control and the health control with 1 issue. The open health menu lists the issue, Open Health, the theme, the server URL and version, and Disconnect." />

The sidebar has three groups: **Overview** and **Executions**; **Orchestration**, with Workflows, Triggers and Graphs; and **Platform**, with Health and Access.
Below a width of 768 pixels, the sidebar opens from the menu button, and the breadcrumb is on a second row of the top bar.

**Disconnect** is for the tab: the tab shows the connect screen, and the other tabs stay connected.

### Search

Press `/` or Cmd-K (Ctrl-K on Linux and Windows) on any page, or click the search control, to open the search.
While you type in a field, `/` is a character and does not open it.
Below a width of 768 pixels, the search control is an icon, and the search takes the full width.

The search shows its results in groups:

- **Pages**: the pages of the sidebar.
- **Workflows**: by workflow or package name, the one-line description, a task name, or a word of the workflow doc or of a task doc. A match in a doc shows the words around it.
- **Executions**: by the first characters of the execution id (three or more), or by workflow name. The search asks the server when the typing stops, so it finds any execution of the tenant by its id. For a workflow name it shows the newest executions of the workflow that matches best. **All executions of** a workflow opens **Executions** with that workflow filter.
- **Triggers**: by trigger name, workflow name or cron expression.
- **Graphs**: by graph name, reactor or accumulator name, or a word of the graph doc or of a node doc.

Type `run`, or `run` and part of a name, to list the workflows as run actions.
Enter opens the run dialog of the workflow, as **Run** on the workflow page does.

Up and Down move through the results, and Enter opens the selected one.
Cmd-Enter (Ctrl-Enter) or a Cmd-click opens it in a new tab.
Esc closes the search.
When nothing matches, the search says what to try.

<img src="../../../images/web-ui/10-search-palette.png" alt="The search with demo_slow typed. The Workflows group shows demo-slow-rust / demo_slow_workflow. The Executions group shows All executions of demo_slow_workflow and the executions of that workflow." />

**Overview** opens with **Needs attention**. The list shows these items:

- The failed executions that started in the last 24 hours, each with its failed task and the error of that task.
  The list shows the five newest, and a line counts the others. A link opens all failed executions.
- The running executions that have a task that waits, each with the reason.
  The list shows the five newest, and a line counts the others.
- The triggers whose last poll failed, each with the error. A paused or disabled trigger is not in the list.
- The components that are not healthy. These are the rows of the **Health** page that show a fault or a warning.
- The graphs whose state is `stopped` or `failed`.
- The paused workflows.

Each name in the list is a link to the page of that item.
When there are no items, one line says that nothing needs attention.

Below the list, **Running now** shows the executions that run, and **Recently finished** shows the last executions that ended.
Each of the two has a link that opens **Executions** with a status filter.
**Platform** shows the component rows of the **Health** page, with the same states. Each row is a link to that page.

<img src="../../../images/web-ui/01-overview.png" alt="Overview with Needs attention (failed executions and a degraded component), Running now, Recently finished and the Platform rows." />

**Workflows** shows the package catalog in the order of the package names, with a strip of recent executions for each package. A row and the page of a workflow name the package and the workflow as `package / workflow`. **Upload package** registers a new `.cloacina` archive.

The packages with no build are at the end of the list. Each one shows its build state, and has no **Pause** and no **Run**.
The mark `kind not known yet` shows that only the build can tell if the package is a workflow or a graph.

An empty list says how to get its first item. It names the upload page, a `cloacinactl` command or a page of the docs.

<img src="../../../images/web-ui/02-workflows.png" alt="Workflows: each package and workflow with its version, task count, a strip of recent executions, and the pause and run buttons." />

The page of a workflow has three tabs: its current execution, an operational history of its recent executions, and the docs of the workflow. The URL keeps the selected tab.

<img src="../../../images/web-ui/03-workflow-detail.png" alt="The page of demo-cron-rust / demo_cron_workflow on the Operational history tab, with the Workflows pane on the left." />

**Executions** lists all executions, newest first. The URL keeps the status filter and the workflow filter.

<img src="../../../images/web-ui/04-executions.png" alt="Executions: the status filters, the filter field, and the executions, newest first, with status, duration and start time." />

The page of an execution, a workflow, a trigger or a graph has the list of its section in a pane on the left.
The pane shows a mark on the open item. A click on another row opens that item, and the pane keeps its scroll position.
When you open an item from a filtered list, the pane keeps the filter.
The name of the pane opens the full list with that filter.
An item that you open from a link, after a reload or from another page has the pane with no filter.

With the focus on a row of the pane, the Up and Down arrow keys open the item before or after it.
The « button hides the pane to a narrow rail, and » shows it again. The tab keeps that choice for all four sections.
A task doc or a node doc opens over the item, not as a third column.
Below a width of 768 pixels, the UI hides the pane: the item takes the full width, and the breadcrumb leads back to the list.
An execution that you open from the pane shows **Executions / execution** in the breadcrumb.

The page of an execution shows the task graph in status colors, the task table, a timeline and the live **Event log**. A skipped task is on a branch that the execution did not take.
**Run again** starts a new execution of the workflow.

The page links to the workflow. **Started by** says `manual` for an execution that an operator started. For an execution that a trigger or a cron schedule started, it links that trigger. A deleted trigger keeps its name there, with no link. It shows a dash when the server names neither.

<img src="../../../images/web-ui/05-execution-detail.png" alt="A completed execution of demo_slow_workflow: the task graph in status colors, the task table with one skipped task, and the timeline. The Executions pane on the left marks this execution." />

**Triggers** shows the cron schedules and the polling triggers. **Fire** (⚡) sends an event to the trigger and its subscribers. **Run** (▶) runs the workflow now.

<img src="../../../images/web-ui/06-triggers.png" alt="Triggers: the cron schedules and the polling triggers, each with its state, next and last fire, and the Fire and Run buttons." />

**Graphs** shows the computation graphs, reactors and accumulators, with their fire rates. With no graphs, the page shows one line that links to the upload page and to the guide for a graph package.

<img src="../../../images/web-ui/07-graphs.png" alt="Graphs: the totals, the five demo graphs with their accumulators, and the reactors." />

The page of a graph shows its topology, its accumulators and its recent fires. Its **Docs** tab shows the docs of the graph.

<img src="../../../images/web-ui/08-graph-detail.png" alt="The page of the graph market_pipeline: the topology and the accumulators with their inject buttons. The Graphs pane on the left marks market_pipeline." />

**Force-fire** fires the reactor. In each accumulator row, **inject** opens a typed form from the boundary schema of the source.

<img src="../../../images/web-ui/09-inject-modal.png" alt="The inject form of the accumulator pricing, with one field for its object." />

**Health** has two tabs. **Components** shows one row for each component, with its state.
The rows are the server and its version, the database and the graphs, the compiler, the reconciler and the executor.
The compiler row counts the packages of the tenant of the connection.
For a platform admin, **Builds by tenant** below the rows lists each tenant that has a package that waits or builds.
A tenant whose packages wait while no build runs shows `backlogged`: start a compiler for that tenant.

<img src="../../../images/web-ui/12-health.png" alt="Health on the Components tab: the rows Server, Database and graphs, Compiler, Reconciler and Executor, each with its state and detail." />

When the tenant has no agents, the executor row and the **Agents** tab say what that means on this server.
On a server that runs tasks in its own process (`--single-trust` with the in-process executor), the row is neutral and names the in-process executor.
On each other server, the row is a fault: the tasks wait for an agent.
If the server is older and does not report where tasks run, the row says so.
The **Platform** rows of **Overview** show the same executor row. When the row is a fault, it is also in **Needs attention**.

**Agents** shows the agents of the tenant and the agent limit of the tenant. A tenant admin can provision or deprovision an agent there. See
[Execution-Agent Fleet](../../../explanation/service/execution-agent-fleet/#capacity-limits--autoscaling).
The page is at `/platform/health`, and `/platform/health?tab=agents` opens the Agents tab.

**Access** has three tabs: **API keys**, **Secrets** and **Accounts**. The URL keeps the tab
(`/access`, `/access?tab=secrets`, `/access?tab=accounts`). Only an admin can create, rotate,
revoke, delete or disable on these tabs.

## Step 3 — See the live demo

You do not need to add data. The stack has a continuous workload:

- A driver starts executions of `demo_slow_workflow` at an interval.
- A cron trigger and a poll trigger fire on their own schedules.
- The producer sends market data to the computation graphs, so they fire continuously.

Thus the **Executions**, **Triggers** and **Graphs** views show live activity when you connect.

## Step 4 — Watch an execution live

Go to **Executions**. Click an execution of `demo_slow_workflow` that runs now.
Its page shows a **live** badge. The **Event log** shows the task events as each of the six tasks completes.
When the execution ends, the page shows its final status.

This is the live delivery stream. It is the same WebSocket that the SDK uses.

Open a **failed** execution to see its error and its event history.
`demo_fail_workflow` gives failed executions to examine.

## Step 5 — Upload and run your own workflow

1. Go to **Workflows → Upload**.
2. Select a `.cloacina` package, and upload it.
3. Wait for the compiler to build it. Then open the page of the workflow.
4. Click **Run**. You can give a JSON context. The UI starts the execution and opens its live view.

## What's next

- [Deploy the web UI](../../../how-to/service/deploy-the-web-ui/) as a container for any server.
- Manage tenant API keys on the **API keys** tab of the **Access** page. When you create an API key, the page shows it only one time. Copy it then.
