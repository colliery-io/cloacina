---
title: "C4 Diagrams"
description: "The rule that keeps the C4 diagrams current, and the style of a C4 diagram: the Mermaid types, the names, the descriptions and the layout."
sidebar:
  order: 62
---

The docs show the architecture as [C4 model](https://c4model.com/) diagrams. The diagrams are Mermaid C4 blocks in the page source.

## The rule

If a pull request changes the containers or the components of a feature, it also updates the diagram of that feature. Do not make a second pull request for the diagram.

A change is one of these: you add, remove or rename a container or a component, or you change what one of them calls.

## Where the diagrams are

| Diagrams | Page |
|----------|------|
| The system: context and containers | [Architecture overview](../../explanation/engine/architecture-overview/) |
| Workflow execution | [Task execution](../../explanation/engine/dispatcher-architecture/) |
| The agent fleet | [The agent fleet](../../explanation/service/execution-agent-fleet/) |
| Reactors on agents | [Computation graph architecture](../../explanation/engine/architecture/) |
| Providers and packages | [Packages and the FFI boundary](../../explanation/engine/packaging/) |
| Tenants and secrets | [Multi-tenancy](../../explanation/service/multi-tenancy/) and [Secrets](../../explanation/service/secrets/) |
| Embedded use | [Embedded explanation](../../explanation/embed/) |

## Levels

| Level | Mermaid type | Shows | Where |
|-------|--------------|-------|-------|
| 1. Context | `C4Context` | Cloacina, its users and the outside systems | Architecture overview only |
| 2. Container | `C4Container` | The binaries, the web UI and the database | Architecture overview, and a feature page for the containers of the feature |
| 3. Component | `C4Component` | The parts of one container | Feature pages |

Stop at the component level. Do not draw a code-level diagram, and do not use `C4Dynamic` or `C4Deployment`. For the order of calls, use a Mermaid `sequenceDiagram`.

## Elements

- **Name.** Use the name that the code has: the binary (`cloacina-server`), the type (`TaskScheduler`) or the module. Write the name the same way in each diagram. A person or an outside system has the name that the context diagram gives it.
- **Description.** Write one sentence that says what the element does. Start with a verb, and end with a full stop.
- **Technology.** Give it for a container and for a component, for example `Rust, axum`. A person or an outside system has none.
- **Name without a type.** If a step has no type and no module, use the name of its function (`prepare_package`). A database schema has the name of the schema (`cloacina_global`) or the words "Tenant schema". A Kubernetes object has the name of the object (`cloacina-tenant-env`) and is an outside system.
- **Alias.** Use the name in lower case with `_` for each other character: `tenant_team`, `cloacina_server`. A short alias is also correct when the diagram has one shape of that kind: `server`, `agent`, `db`.

Use these macros:

| Element | Macro |
|---------|-------|
| A user | `Person` |
| Cloacina, on the context diagram | `System` |
| An outside system | `System_Ext`, or `SystemDb_Ext` for a database |
| A container | `Container`, or `ContainerDb` for the database |
| A component | `Component`, or `ComponentDb` for a table or a store |
| The edge of Cloacina | `System_Boundary(cloacina, "Cloacina")` |
| The edge of one container | `Container_Boundary` with the name of the container |

## Relations

- Use `Rel(from, to, "label")`. The label starts with a verb: "Reads topics".
- On a container or component diagram, add the protocol as the fourth argument: `"HTTP"`, `"SQL"`.
- Draw a relation in the direction of the call. Do not use `BiRel`.

## Title and text

- Each diagram has a `title` line that names the level and the subject: "Components of the fleet executor".
- A paragraph after the diagram tells what the diagram cannot show. Do not repeat the descriptions of the elements.

## Layout

Mermaid puts the shapes in rows, in the order of the source. It puts the shapes that are outside a boundary first, and each boundary below them. You cannot set a position.

- End each diagram with `UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")`. Use a maximum of 3 shapes in each row.
- Use a maximum of 9 shapes and 10 relations in a diagram. If a diagram needs more, make two diagrams. For example, one diagram shows the people and the containers, and a second diagram shows the containers and the outside systems.
- Put the shapes in an order that keeps the lines apart. Put a caller in the row above the shape that it calls, in the same column or the next column.
- Mermaid writes a label at the middle of its line. If a label is on a shape or on a different label, move it: `UpdateRelStyle(from, to, $offsetX="-40", $offsetY="-45")`. For a relation between two shapes of one row, move the label above or below the row.
- The label starts at the middle of the line, so a negative `$offsetX` of half the width of the label puts it at the centre. The offsets are in the units of the diagram. On a desktop screen the page shows the diagram at about half size. An offset of 40 then moves the label about 20 pixels.
- Mermaid does not start a new row count at a boundary. The first row of a boundary holds 3 shapes minus the number of shapes in the last row before it. The shapes of a second boundary can then stack in one column. To correct this, end the boundary before it on a full row of 3 shapes, or use one boundary in the diagram.
- Mermaid breaks a row when the row is wider than the screen. The site gives Mermaid the width of a desktop screen, so a diagram has one layout on each device. On a phone the diagram is wider than the page, and the reader moves it sideways. Do the check of the layout on a desktop screen.

## Colours

Do not set a colour. Do not use `UpdateElementStyle`, and do not give `$textColor`, `$lineColor` or `$bgColor`. The site theme changes the default C4 colours of Mermaid to its own colours, for the light theme and the dark theme. It does not change a colour that a diagram sets.

The site configuration (`docs/astro.config.mjs`) sets the space between the shapes. Do not put an `init` directive in a diagram.

## Example

Copy these lines into a code block with the language `mermaid`, and change them.

```text
C4Component
    title Components of task execution in an application

    ContainerDb(db, "Database", "PostgreSQL or SQLite", "Holds the executions, the tasks and the contexts.")

    Container_Boundary(application, "Application") {
        Component(task_scheduler, "TaskScheduler", "Rust", "Marks a task Ready when its dependencies are done.")
        Component(default_dispatcher, "DefaultDispatcher", "Rust", "Gives a ready task to the executor.")
        Component(thread_task_executor, "ThreadTaskExecutor", "Rust", "Claims a task and runs it in this process.")
    }

    Rel(task_scheduler, default_dispatcher, "Sends a TaskReadyEvent")
    Rel(default_dispatcher, thread_task_executor, "Calls execute")
    Rel(thread_task_executor, db, "Claims the task, saves the context", "SQL")

    UpdateRelStyle(task_scheduler, default_dispatcher, $offsetY="60")
    UpdateRelStyle(default_dispatcher, thread_task_executor, $offsetY="60")
    UpdateRelStyle(thread_task_executor, db, $offsetX="30", $offsetY="-45")
    UpdateLayoutConfig($c4ShapeInRow="3", $c4BoundaryInRow="1")
```

## Check a diagram

1. Compare each name and each relation with the code.
2. Run `angreal docs build`.
3. Run `npm run preview` in `docs/`, and open the page.
4. Look at each diagram in the light theme and in the dark theme. Make sure that you can read each label, and that no label is on a shape.
