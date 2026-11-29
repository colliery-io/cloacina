---
title: "Engine & Primitives"
description: "The core objects Cloacina is built from — described once, shared by both the embedded and service paths."
sidebar:
  order: 30
---

The concepts on this page are the core of Cloacina. They apply when you **[embed the library](../embed/)** and when you **[run the service](../service/)**. Each page describes one object one time, with its Rust and Python interfaces.

**Who this is for:** each person who learns the engine primitives: workflows, computation graphs, schedules and packages. The pages apply to the two languages.

**Prerequisites:** the concepts of **[Start Here](../start/)**.

The core primitives:

- **Workflow**: a durable directed acyclic graph (DAG) of tasks that a database keeps. The scheduler schedules each task.
- **Task**: one unit of work in a workflow.
- **Context**: typed data that tasks share. The database keeps it, and recovery gets it back.
- **Computation graph**: a graph that runs in your process, from events. The unit is the full traversal.
- **Node**: one step of a computation graph.
- **Reactor**: connects accumulators to a graph, and fires the graph when its criteria are true.
- **Accumulator**: changes a source or a stream into boundary events. The kinds are passthrough, stream, polling, batch and state.
- **Boundary event**: the typed event that an accumulator sends and a reactor receives.
- **Trigger**: fires one or more workflows from a poll function or a cron expression.
- **Cron schedule**: fires a workflow at set times.
- **Package (`.cloacina`)**: the unit that you distribute.
- **Runner**: `DefaultRunner`, the host that runs workflows against a database.

- [Workflows](../explanation/primitives/workflows/)
  - [Workflow](../explanation/primitives/workflows/workflow/)
  - [Task](../explanation/primitives/workflows/task/)
  - [Context](../explanation/primitives/workflows/context/)
  - [Runner](../explanation/primitives/workflows/runner/)
  - [How-to Guides](../how-to/workflows/)
    - [Build Workflows with WorkflowBuilder](../how-to/workflows/build-workflows-with-the-builder/)
    - [Use Secrets in a Workflow](../how-to/workflows/use-secrets/)
- [Computation Graphs](../explanation/primitives/computation-graphs/)
  - [Computation Graph](../explanation/primitives/computation-graphs/computation-graph/)
  - [Node](../explanation/primitives/computation-graphs/node/)
  - [Reactor](../explanation/primitives/computation-graphs/reactor/)
  - [Accumulator](../explanation/primitives/computation-graphs/accumulator/)
  - [Boundary event](../explanation/primitives/computation-graphs/boundary/)
  - [How-to Guides](../how-to/computation-graphs/)
    - [Package a Python Computation Graph](../how-to/computation-graphs/package-a-python-computation-graph/)
    - [Choosing and Using Accumulator Types](../how-to/computation-graphs/accumulator-types/)
    - [Filter Reactor Subscriptions (Python)](../how-to/computation-graphs/filter-reactor-subscriptions/)
    - [Monitoring Computation Graph Health](../how-to/computation-graphs/computation-graph-health/)
    - [Manually Driving Graph Surfaces](../how-to/computation-graphs/drive-graph-surfaces-manually/)
    - [Computation Graph in a Workflow Task](../how-to/computation-graphs/computation-graph-in-workflow/)
    - [Triggering Workflows from Reactor Firings](../how-to/computation-graphs/reactor-triggered-workflows/)
    - [Using when_all Reaction Criteria](../how-to/computation-graphs/when-all-criteria/)
    - [Filter reactor firings with CEL](../how-to/computation-graphs/filter-reactor-firings-with-cel/)
    - [Using Sequential Input Strategy](../how-to/computation-graphs/sequential-strategy/)
- [Scheduling & Triggers](../explanation/primitives/scheduling/)
  - [Workflow Instances](../explanation/primitives/scheduling/workflow-instances/)
  - [Trigger](../explanation/primitives/scheduling/trigger/)
  - [Cron schedule](../explanation/primitives/scheduling/cron-schedule/)
- [Packaging](../explanation/primitives/packaging/)
  - [Package](../explanation/primitives/packaging/package/)
- [Constructors & Providers](../explanation/primitives/constructors/)
  - [Author a Constructor Provider](../how-to/constructors/author-a-provider/)
  - [Consume a Constructor Provider](../how-to/constructors/consume-a-provider/)
  - [Capability Grants](../explanation/primitives/constructors/grants/)
- [Explanation](../explanation/engine/)
  - [Architecture Overview](../explanation/engine/architecture-overview/)
  - [Task Execution](../explanation/engine/dispatcher-architecture/)
  - [Context](../explanation/engine/context-management/)
  - [Trigger Rules](../explanation/engine/trigger-rules/)
  - [Task Deferral](../explanation/engine/task-deferral/)
  - [Workflow Versioning](../explanation/engine/workflow-versioning/)
  - [Cron Scheduling](../explanation/engine/cron-scheduling/)
  - [Computation Graph Architecture](../explanation/engine/architecture/)
  - [Accumulator Design](../explanation/engine/accumulator-design/)
  - [Reactor Lifecycle](../explanation/engine/reactor-lifecycle/)
  - [Trigger-less Computation Graphs](../explanation/engine/trigger-less-graphs/)
  - [Subscription fan-out](../explanation/engine/subscription-fan-out/)
  - [Macros and Runtime Seeding](../explanation/engine/inventory-and-runtime-seeding/)
  - [Packages and the FFI Boundary](../explanation/engine/packaging/)
  - [Package Format](../explanation/engine/package-format/)
