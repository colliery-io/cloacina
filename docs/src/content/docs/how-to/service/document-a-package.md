---
title: "Write Package Docs for the Web UI"
description: "Write the workflow doc, the graph doc, and the task, reactor and accumulator docs that the web UI shows, as markdown with Mermaid diagrams."
sidebar:
  order: 16
---

The web UI shows the docs of a package next to its workflows and graphs. You
write the docs in the code of the package. The compiler reads them when it
builds the package, and the API gives them to the UI.

A package has docs at two levels. The workflow doc or the graph doc tells what
the whole package does. A task, reactor or accumulator doc tells what one part
does.

| Level | Rust | Python |
|---|---|---|
| Workflow doc | `///` on the `#[workflow]` module | the module docstring of the entry module |
| Graph doc | `///` on the `#[computation_graph]` module | the module docstring of the entry module |
| Task doc | `///` on the `#[task]` function | the docstring of the `@cloaca.task` function |
| Reactor doc | `///` on the `#[reactor]` struct | the docstring of the `@cloaca.reactor` class |
| Accumulator doc | `///` on the accumulator function | the docstring of the accumulator function |

The workflow page shows the workflow doc in its Docs tab. The graph page
shows the graph doc in its Docs tab. A click on a task, a reactor or an
accumulator opens a panel with its doc.

The execution page opens the same panel for a task: click the task in the
task graph, or its name in the task table. The panel shows the docs of the
package version that the execution ran, also after a newer version replaced
it. If the execution names no version, or the server no longer has that
version, the panel says that the docs are not available.

A workflow, a graph, a task, a reactor or an accumulator with no doc shows a
link to this page in place of the doc.

## Keep the description as the summary

The one-line `description` stays the summary. The workflow list shows it.
Set it as before, in `#[workflow(description = "...")]` or in the
`description` field of `package.toml`. The doc is the long text that
the detail page shows.

## Write the workflow doc

### Rust

Put a doc comment on the `#[workflow]` module. The whole comment is the
workflow doc, as markdown.

```rust
/// # Data processing
///
/// Collects a batch of records, processes it, and writes a summary report.
///
/// ```mermaid
/// flowchart LR
///   collect_data -->|raw_data| process_data
///   process_data -->|processed_data| generate_report
/// ```
#[workflow(
    name = "data_processing",
    description = "Simple data processing workflow for demonstration"
)]
pub mod data_processing {
    // tasks
}
```

The doc comment can come before or after the `#[workflow(...)]` attribute.
The compiler does not read the `//!` comment of the crate.

### Python

A Python package has no workflow decorator. Its workflow is the package. So
the workflow doc is the module docstring of the entry module: the module in
`entry_module` of `package.toml`. With no `entry_module`, the entry module is
`<name>.tasks`, where `<name>` is the package name with each `-` changed to
`_`.

````python
# Comments and blank lines can come before the docstring.
"""# Data pipeline

Collects a batch of records, checks it, and writes a report.

```mermaid
flowchart LR
  collect_data -->|raw_records| process_data
  process_data -->|processed_records| generate_report
```
"""
from __future__ import annotations

import cloaca
````

The docstring must be the first statement of the module. Use a triple-quoted
string (`"""` or `'''`). The docstring of another module of the package is
not the workflow doc.

## Write the graph doc

### Rust

Put a doc comment on the `#[computation_graph]` module. The UI shows it for
the graph of the same name as the module.

```rust
/// # Doubler
///
/// Doubles each reading of `alpha`.
///
/// ```mermaid
/// flowchart LR
///   alpha --> compute --> output
/// ```
#[cloacina_macros::computation_graph(
    trigger = reactor("docs_reactor"),
    graph = { compute(alpha) -> output },
)]
pub mod docs_graph {
    // nodes
}
```

### Python

A Python graph has no decorator. You declare it in a
`with cloaca.ComputationGraphBuilder(...)` block. So the graph doc is the
module docstring of the entry module, as for a workflow. When `package.toml`
has a `graph_name`, the compiler stores the docstring as the doc of that graph.
Else it stores it as the workflow doc.

```toml
[metadata]
graph_name = "market_maker_py"
language = "python"
entry_module = "market_maker.graph"
```

## Write task, reactor and accumulator docs

A task doc, a reactor doc and an accumulator doc each have two parts:

- **what**: what the task or the node does.
- **why**: the reason for it.

The UI shows each part as markdown. A marker at the start of a line starts a
part:

- `what:` starts the what part.
- `why:` starts the why part.

The text after a marker, and the lines after it, go into that part. The next
marker ends the part. The markers ignore case. The compiler removes the
indent that all lines of the doc share, and keeps each line.

If a doc has no marker, all of it goes into the what part. The why part is
empty.

### Rust

```rust
/// what: collects the input records and writes them to `raw_data`.
///
/// why: each later task reads this batch. A bad source fails here, not in
/// the processing.
#[task(retry_attempts = 2)]
pub async fn collect_data(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
    // ...
}

/// Writes a summary report of the processed batch to `final_report`.
#[task(dependencies = ["process_data"])]
pub async fn generate_report(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
    // ...
}
```

The doc of `collect_data` has both parts. The doc of `generate_report` has no
marker, so all of it is the what part. The UI finds a task doc by the task
id: the `id` of `#[task(id = "...")]`, else the function name.

For a reactor, put the doc on the `#[reactor]` struct. The UI finds it by the
`name` of the attribute, else by the struct name. For an accumulator, put the
doc on the function of `#[passthrough_accumulator]`, `#[stream_accumulator]`,
`#[batch_accumulator]`, `#[polling_accumulator]` or `#[state_accumulator]`.
The UI finds it by the function name.

```rust
/// what: the last five readings.
///
/// why: an operator reads the recent values when a graph result looks wrong.
#[state_accumulator(capacity = 5)]
pub fn history() -> VecDeque<u64> {
    VecDeque::new()
}

/// what: fires the graph on each new reading.
#[reactor(name = "docs_reactor", accumulators = [alpha, history], criteria = when_any(alpha, history))]
pub struct DocsReactor;
```

### Python

```python
@cloaca.task(id="collect_data", dependencies=[])
def collect_data(context):
    """what: Gather the input batch and stage it on the context.

    why: Every downstream task keys off this data; making collection its own
    observable step means a bad source fails here, not deep in processing.
    """
    ...


@cloaca.boundary_schema(best_bid=float, best_ask=float)
@cloaca.passthrough_accumulator
def orderbook(event):
    """what: the latest best bid and best ask.

    why: the decision trades only when the spread is narrow.
    """
    return event


@cloaca.reactor(name="market_maker", accumulators=["orderbook", "pricing"], mode="when_any")
class MarketMakerReactor:
    """Fires the graph when the order book or the price changes."""
```

The rules:

- A task doc is the docstring of a function with `@task`, `@cloaca.task` or
  `@cloacina.task`. The UI finds it by the `id` of the decorator, else by the
  function name.
- An accumulator doc is the docstring of a function with one of the
  accumulator decorators, for example `@cloaca.passthrough_accumulator`. Other
  decorators can be on the same function.
- A reactor doc is the docstring of the class of `@cloaca.reactor`. The
  decorator must have a `name="..."` argument. The UI finds the doc by that
  name.
- The `def` or `class` line must be at most ten lines below the decorator
  line.

The nodes of a graph (the `@cloaca.node` functions, and the functions of a
Rust graph module) get no doc in the UI.

## Use markdown

Each doc is markdown. The UI shows headings, lists, tables, links, code
blocks, strikethrough and task lists. A link keeps its URL only for `http`,
`https`, `mailto` or a relative URL.

Raw HTML in a doc is not markup. The UI shows it as text. For example, the UI
shows `<b>bold</b>` as those characters, not as bold text. Use markdown for
the format.

## Add a Mermaid diagram

A code block of language `mermaid` shows as a diagram. Use it for the data
flow of a workflow or a graph: the sources, the context keys, and the
outputs. The UI draws the task dependency graph itself, so a diagram does not
have to show it again.

````markdown
```mermaid
flowchart LR
  source[(demo database)] -->|raw_data| collect_data
  collect_data -->|raw_data| process_data
  process_data -->|processed_data| generate_report
```
````

The UI holds its own copy of Mermaid, so a diagram shows without access to
the internet. Mermaid runs in strict security mode. If a diagram has an
error, the UI shows its source and a "Diagram error" line. The rest of the
doc shows as usual.

A `mermaid` block in a Rust doc comment is not a doctest: `cargo test` runs
only Rust code blocks.

## Publish the docs

The compiler reads the docs from the source when it builds the package. To
change the docs, change the code, then publish a new version of the package.

A package that a compiler built before this feature has a metadata document
of format 2 or lower. It has no workflow, graph, reactor or accumulator doc.
The compiler finds such packages itself.

At each sweep tick, it describes up to five of them again, from the stored
build and source, and adds the docs. The package stays in service, and you do
not upload it again. To describe all of them at once, run
`cloacina-compiler --maintenance`. If the describe fails, `describe_error`
holds the reason, and the package does not get these docs until you publish
a changed archive. For the describe step, see
[Running the Compiler](../running-the-compiler/#the-describe-step).

The parse does not fail a build. A source file that does not parse gives no
docs, and the package builds as before.

## Examples

These examples in the repository have docs at each level:

- `examples/features/workflows/simple-packaged`: a Rust workflow.
- `examples/features/workflows/python-packaged`: a Python workflow.
- `examples/features/computation-graphs/python-packaged-graph`: a Python
  graph, with its reactor and accumulators.
- `examples/fixtures/docs-rust`: a Rust workflow and a Rust graph, with a
  reactor and an accumulator.

For the API fields that hold the docs, see
[Package Manifest](../../../reference/package-manifest/#what-the-manifest-does-not-hold).
