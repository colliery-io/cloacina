# Cloaca: Cloacina for Python

`cloaca` is the Python package of [Cloacina](https://github.com/colliery-io/cloacina), a workflow orchestration engine written in Rust. The package runs the engine inside your Python process. Its only dependency outside the process is a database: SQLite or PostgreSQL.

## Install

```bash
pip install cloaca
```

One wheel holds the two database backends. The database URL selects the backend at runtime. Wheels exist for Linux (x86_64, glibc 2.28 or later) and macOS (Apple silicon), for Python 3.9 and later.

The wheel has the PostgreSQL client library (`libpq`) and OpenSSL in it, so you install no system library. That `libpq` has no Kerberos (GSSAPI) login.

## A first workflow

```python
import cloaca

with cloaca.WorkflowBuilder("my_workflow") as builder:
    builder.description("A simple workflow")

    @cloaca.task(id="process_data")
    def process_data(context):
        context.set("processed", True)
        return context

if __name__ == "__main__":
    runner = cloaca.DefaultRunner("sqlite://my_app.db")
    result = runner.execute("my_workflow", cloaca.Context())
    print("status:", result.status)
    runner.shutdown()
```

## What you get

- Tasks and workflows as Python functions, with dependencies between tasks.
- A context that moves data from one task to the next.
- Retry policies, cron schedules and event triggers.
- Computation graphs for work that reacts to streams of events.
- One schema for each tenant on PostgreSQL.

To call a Cloacina server over HTTP, use the client package [`cloacina-client`](https://pypi.org/project/cloacina-client/).

## Documentation

- [Documentation](https://colliery-io.github.io/cloacina/)
- [Quick start](https://colliery-io.github.io/cloacina/embed/quick-start/)
- [Tutorials](https://colliery-io.github.io/cloacina/tutorials/embed/)
- [Python API reference](https://colliery-io.github.io/cloacina/reference/python-api/)
- [Examples](https://github.com/colliery-io/cloacina/tree/main/examples)

## License

Apache License 2.0. See the [LICENSE](https://github.com/colliery-io/cloacina/blob/main/LICENSE) file of the repository.
