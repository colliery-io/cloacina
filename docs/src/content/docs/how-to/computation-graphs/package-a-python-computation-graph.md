---
title: "Package a Python Computation Graph"
description: "Build, validate, pack, and upload a .cloacina archive containing a Python computation graph."
sidebar:
  order: 10
---

You package and deploy a Python computation graph in the same way as a Python
workflow: a `package.toml` and a module tree under `workflow/`. The server loads
it through the same path as a Rust computation graph. This guide packages the
`market_maker` graph from start to end. For the workflow form, see
[Packaging Python Workflows](../../embed/packaging-python-workflows/).

## Prerequisites

- A Python computation graph (see [Python API: Computation Graphs](../../../reference/python-api/computation-graphs/)).
- `cloacinactl`, and a server that runs, to upload to.

To make the files of a new graph package, you can use `cloacinactl package new <name> --lang python --kind graph`.

## Step 1: Make the package layout

```
market-maker/
├── package.toml
└── workflow/
    └── market_maker/
        ├── __init__.py
        └── graph.py        # @cloaca.reactor + ComputationGraphBuilder + @cloaca.node
```

The module tree **must** be under `workflow/`. `graph.py` holds the reactor,
the accumulators, the `ComputationGraphBuilder` and the `@cloaca.node` functions
(see the [Topology Dict Schema](../../../reference/topology-dict-schema/)).

## Step 2: Write `package.toml`

A computation graph package sets `graph_name`. This key tells the loader that the
package is a computation graph and not a workflow. It also sets `entry_module`:
the dotted path, relative to `workflow/`, that the loader imports.

```toml
[package]
name = "market-maker"
version = "0.1.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
language = "python"
graph_name = "market_maker"
entry_module = "market_maker.graph"
reaction_mode = "when_any"     # or "when_all"
input_strategy = "latest"      # or "sequential"
requires_python = ">=3.10"
```

`reaction_mode` and `input_strategy` are optional. Their defaults are `when_any` and `latest`.

- Set `reaction_mode` to the `mode=` of your `@cloaca.reactor`. With `when_any`,
  the reactor fires when any accumulator has new data. With `when_all`, it waits
  for all accumulators.
- `input_strategy` sets how the reactor uses the boundaries in its queue. With
  `latest`, it keeps only the newest boundary and runs one traversal on the most
  recent data. With `sequential`, it applies each boundary in order. After each
  boundary that meets the reaction criteria, it runs a traversal. With
  `when_any`, it runs one traversal for each boundary.

When the loader imports `entry_module`, your decorators run and register the graph.

## Step 3: Validate and pack

```bash
cloacinactl package validate market-maker
cloacinactl package pack market-maker --out market-maker-0.1.0.cloacina
```

`validate` checks the layout and the closed `[metadata]` schema. `pack` writes
the `.cloacina` archive. A Python package ships its source, so there is no
compile step.

## Step 4: Upload and verify

```bash
cloacinactl --tenant my_tenant package upload market-maker-0.1.0.cloacina
cloacinactl --tenant my_tenant graph list
```

When the server loads the package, the graph shows in `graph list`. To see its health,
use `cloacinactl --tenant my_tenant graph status market_maker`.

## See also

- [Topology Dict Schema](../../../reference/topology-dict-schema/)
- [Packaging Python Workflows](../../embed/packaging-python-workflows/): the same packaging model for workflows.
- [Package Format](../../../explanation/engine/package-format/): the structure of the `.cloacina` archive.
