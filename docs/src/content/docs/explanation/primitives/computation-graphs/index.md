---
title: "Computation Graphs"
description: "The in-process dataflow cluster: Computation Graph, Reactor and Accumulator."
sidebar:
  order: 20
---

Fast, in-process graphs where one whole traversal is the unit of work. A
**Computation Graph** is built from nodes; a **Reactor** fires it when its
criteria are met; **Accumulators** turn sources into the boundary events the
reactor reads.

- [Computation Graph](computation-graph/)
- [Reactor](reactor/)
- [Accumulator](accumulator/)
