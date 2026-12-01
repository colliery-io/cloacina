---
title: "Engine Explanation"
description: "How the engine works and why: workflows and tasks, scheduling, computation graphs, packages and the FFI boundary."
sidebar:
  order: 50
  label: "Explanation"
---

How the engine works, whichever way you run it, and why it is built that way.

**Workflows and tasks**

- [Architecture overview](architecture-overview/)
- [Task execution](dispatcher-architecture/)
- [Context](context-management/)
- [Trigger rules](trigger-rules/)
- [Task deferral](task-deferral/)
- [Workflow versioning](workflow-versioning/)
- [Cron scheduling](cron-scheduling/)

**Computation graphs**

- [Computation graph architecture](architecture/)
- [Accumulator design](accumulator-design/)
- [Reactor load and unload](../service/reconciler-pipeline/)
- [Trigger-less graphs](trigger-less-graphs/)
- [Subscription fan-out](subscription-fan-out/)

**Packages**

- [Package format](package-format/)
- [Packages and the FFI boundary](packaging/)
- [Macros and runtime seeding](inventory-and-runtime-seeding/)
