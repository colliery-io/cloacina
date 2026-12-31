---
title: "Run Cloacina with Docker Compose"
description: "A Docker Compose file that starts PostgreSQL, the server and a compiler from the release images, a second file that adds an agent, and what to change for a named tenant"
sidebar:
  order: 56
---

This page gives a Docker Compose file that starts PostgreSQL, the server and
one compiler from the release images. On this stack, a Rust package and a
Python package build and run. A second file adds an agent. The two files are
in the repository, in `deploy/docker-compose/`.

## Before you start

- Docker with Docker Compose version 2.
- `cloacinactl`: see [Install cloacinactl](../../install/).
- `jq`, to read a JSON field.
- A clone of the repository. The commands of this page run in its root
  folder. Without a clone, save the files of this page with the same names
  and change the paths in the commands.

## The default stack

```yaml title="deploy/docker-compose/cloacina.yml"
---
# cloacina: PostgreSQL, the server and one compiler, for one user or one team.
#
#   docker compose -f deploy/docker-compose/cloacina.yml up -d
#
# The server runs with --single-trust: it runs each task in its own process,
# so the stack needs no agent. Use it only where each person who can upload a
# package is trusted as much as the server. To run tasks on an agent, add
# cloacina-agent.yml.
#
# The compiler builds the packages of the tenant `public`. Its cargo flags let
# a build fetch crates from crates.io.
#
# The server is on http://127.0.0.1:8080. To use other host ports, set
# CLOACINA_PORT and CLOACINA_COMPILER_PORT.

services:
  postgres:
    image: postgres:16
    environment:
      POSTGRES_USER: cloacina
      POSTGRES_PASSWORD: cloacina
      POSTGRES_DB: cloacina
    volumes:
      - pgdata:/var/lib/postgresql/data
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U cloacina"]
      interval: 5s
      timeout: 5s
      retries: 10

  cloacina-server:
    image: ghcr.io/colliery-io/cloacina-server:0.15.0
    command:
      - "--bind"
      - "0.0.0.0:8080"
      - "--database-url"
      - "postgres://cloacina:cloacina@postgres:5432/cloacina"
      - "--single-trust"
    depends_on:
      postgres:
        condition: service_healthy
    ports:
      - "127.0.0.1:${CLOACINA_PORT:-8080}:8080"
    # The home of the server (/home/cloacina/.cloacina) holds the bootstrap
    # key, which the server writes one time only.
    volumes:
      - server-home:/home/cloacina

  cloacina-compiler:
    image: ghcr.io/colliery-io/cloacina-compiler:0.15.0
    command:
      - "--bind"
      - "0.0.0.0:9000"
      - "--database-url"
      - "postgres://cloacina:cloacina@postgres:5432/cloacina"
      # The default flags are `build --release --lib --frozen --offline`,
      # which need a vendor folder. This list fetches from crates.io.
      - "--cargo-flags-replace=build"
      - "--cargo-flags-replace=--release"
      - "--cargo-flags-replace=--lib"
      - "--cargo-flags-replace=--locked"
      # The memory limit of each process of a build. The compiler of release
      # 0.15 has a default of 4G, which is too small for a package with a
      # WASM provider. Later releases have a default of 8G.
      - "--build-rlimit-mem"
      - "8G"
    # The folders of this container from which a package can use a provider or
    # a crate by an absolute path, separated by commas. Mount them too. Empty:
    # the compiler refuses an absolute path. The compiler of release 0.15 does
    # not read this variable, and accepts each absolute path.
    environment:
      CLOACINA_COMPILER_ALLOW_LOCAL_PATH: ${CLOACINA_COMPILER_ALLOW_LOCAL_PATH:-}
    depends_on:
      postgres:
        condition: service_healthy
    # /health and /v1/status, for `cloacinactl compiler status`.
    ports:
      - "127.0.0.1:${CLOACINA_COMPILER_PORT:-9000}:9000"
    volumes:
      - compiler-home:/var/lib/cloacina

volumes:
  pgdata:
  server-home:
  compiler-home:
```

The file does these things:

- It pins each image to the release. Use the same version for all images.
- It starts the server with `--single-trust`. The server then runs each task
  in its own process, and the stack needs no agent.
- It starts one compiler, for the packages of the tenant `public`.
- It lets a build get crates from crates.io.
- It publishes the server and the status port of the compiler on
  `127.0.0.1` only. It does not publish PostgreSQL.

:::caution[Single trust is for one trusted team]
With `--single-trust`, the server runs tenant code in its own process. Each
person who can upload a package can then reach what the process holds: the
database, the secrets key and the data of all tenants. Use this stack on
your own machine, or for one team. For more than one team, use
[the stack with an agent](#the-stack-with-an-agent) or
[Kubernetes](../deploying-to-kubernetes/).
:::

### Start the stack

1. Start the containers:

   ```bash
   docker compose -f deploy/docker-compose/cloacina.yml up -d
   ```

   If port 8080 or port 9000 is in use, set `CLOACINA_PORT` or
   `CLOACINA_COMPILER_PORT` to a free port before each `docker compose`
   command.

2. Read the bootstrap admin key. The server writes it one time, in its home
   folder:

   ```bash
   ADMIN_KEY=$(docker compose -f deploy/docker-compose/cloacina.yml exec -T cloacina-server cat /home/cloacina/.cloacina/bootstrap-key)
   ```

3. Save the server URL and the key in a profile:

   ```bash
   cloacinactl config profile set compose http://127.0.0.1:8080 --api-key "$ADMIN_KEY"
   cloacinactl config profile use compose
   ```

### Build and run a package

1. Make a Rust package and upload it:

   ```bash
   cloacinactl package new hello-rust --lang rust
   cloacinactl package pack hello-rust
   cloacinactl package upload hello-rust-0.1.0.cloacina
   ```

   The last line of the output is the package ID.

2. Wait for the build. The first Rust build takes one to three minutes,
   because cargo downloads and compiles the dependencies:

   ```bash
   cloacinactl workflow list
   ```

   The list shows `hello_rust` when the build is complete. If it does not,
   read the build status and the build error of the package:

   ```bash
   cloacinactl package inspect <package_id>
   ```

3. Run the workflow, and read the status of the execution:

   ```bash
   echo '{"input": "hello"}' > /tmp/context.json
   cloacinactl workflow run hello_rust --context /tmp/context.json
   ```

   The last line of the output is the execution ID:

   ```bash
   cloacinactl execution status <execution_id>
   ```

   The `status` field is `Completed` when the tasks are complete.

A Python package builds in some seconds:

```bash
cloacinactl package new hello-python
cloacinactl package pack hello-python
cloacinactl package upload hello-python-0.1.0.cloacina
cloacinactl workflow run hello_python --context /tmp/context.json
```

### Stop the stack

```bash
docker compose -f deploy/docker-compose/cloacina.yml down
```

The volumes keep the database and the bootstrap key. To remove them too, add
`-v`.

## The stack with an agent

Without `--single-trust`, the server runs no tenant code. It sends each task
to an [agent](../deploy-an-execution-agent-fleet/). A poll trigger and a
reactor also run on an agent. This second file takes `--single-trust` from
the server and adds one agent:

```yaml title="deploy/docker-compose/cloacina-agent.yml"
---
# cloacina with an agent: use this file together with cloacina.yml.
#
#   docker compose -f deploy/docker-compose/cloacina.yml \
#     -f deploy/docker-compose/cloacina-agent.yml up -d
#
# The server runs without --single-trust: it runs no tenant code, and sends
# each task to the agent. The agent needs an API key of role `agent` in
# CLOACINA_AGENT_KEY. Until the key is set, the agent stops at start and
# Docker starts it again.

services:
  cloacina-server:
    command:
      - "--bind"
      - "0.0.0.0:8080"
      - "--database-url"
      - "postgres://cloacina:cloacina@postgres:5432/cloacina"

  cloacina-agent:
    image: ghcr.io/colliery-io/cloacina-agent:0.15.0
    environment:
      CLOACINA_SERVER: "http://cloacina-server:8080"
      CLOACINA_API_KEY: "${CLOACINA_AGENT_KEY:-}"
    depends_on:
      - cloacina-server
    restart: unless-stopped
```

An agent needs an API key of role `agent`, and the server must run before
you can make the key. Thus the stack starts in two steps.

1. Start [the default stack](#start-the-stack), if it does not run.

2. Make the key of the agent. This key is a key of the tenant `public`:

   ```bash
   export CLOACINA_AGENT_KEY=$(cloacinactl -o json key create compose-agent --role agent | jq -r '.key')
   ```

3. Start the stack with the two files:

   ```bash
   docker compose -f deploy/docker-compose/cloacina.yml -f deploy/docker-compose/cloacina-agent.yml up -d
   ```

   Docker Compose makes the server again, without `--single-trust`, and
   starts the agent. The database and the packages stay.

Give the two files and `CLOACINA_AGENT_KEY` to each later `docker compose`
command. To keep the key, put the line `CLOACINA_AGENT_KEY=<the key>` in a
file `.env` in the folder where you run `docker compose`.

The workflows of the default stack now run on the agent:

```bash
cloacinactl workflow run hello_python --context /tmp/context.json
```

### Run a workflow that uses a provider

The agent runs each
[provider member](../../constructors/consume-a-provider/) that a workflow
uses. This example reads a file of the agent container with the
provider `cloacina-provider-fs`.

1. Make a Python package:

   ```bash
   cloacinactl package new read-hostname
   ```

2. Add the provider at the end of `read-hostname/package.toml`:

   ```toml
   [metadata.providers]
   cloacina-provider-fs = "0.1.1"
   ```

3. Replace the content of `read-hostname/workflow/read_hostname/tasks.py`:

   ```python
   import cloaca

   cloaca.constructor(
       id="reader",
       from_="cloacina-provider-fs@0.1.1",
       constructor="read_file",
       config={"path": "/etc/hostname"},
       grants={"fs": ["ro:/etc"]},
   )


   @cloaca.task(id="report", dependencies=["reader"])
   def report(context):
       context.set("hostname", context.get("contents").strip())
       return context
   ```

4. Upload the package and run the workflow. The compiler builds the provider
   and puts it in the package:

   ```bash
   cloacinactl package pack read-hostname
   cloacinactl package upload read-hostname-0.1.0.cloacina
   cloacinactl workflow run read_hostname --context /tmp/context.json
   ```

5. Read the context of the execution:

   ```bash
   cloacinactl execution context <execution_id>
   ```

   The key `hostname` holds the host name of the agent container. A path in
   `config` and in `grants` is a path in the agent container: mount there
   the folders that a provider reads.

## A named tenant

A compiler builds the packages of one tenant only. The compiler of the file
above builds the packages of `public`. For each tenant that you create, add
one compiler.

1. Create the tenant:

   ```bash
   cloacinactl tenant create acme
   ```

2. Write a file `acme.yml` with a compiler for the tenant. It is the
   compiler of the default stack with `--tenant-schema`, its own volume and
   no host port:

   ```yaml title="acme.yml"
   ---
   services:
     cloacina-compiler-acme:
       image: ghcr.io/colliery-io/cloacina-compiler:0.15.0
       command:
         - "--bind"
         - "0.0.0.0:9000"
         - "--database-url"
         - "postgres://cloacina:cloacina@postgres:5432/cloacina"
         - "--tenant-schema"
         - "acme"
         - "--cargo-flags-replace=build"
         - "--cargo-flags-replace=--release"
         - "--cargo-flags-replace=--lib"
         - "--cargo-flags-replace=--locked"
         - "--build-rlimit-mem"
         - "8G"
       depends_on:
         postgres:
           condition: service_healthy
       volumes:
         - compiler-acme-home:/var/lib/cloacina

   volumes:
     compiler-acme-home:
   ```

3. Start it with the other files:

   ```bash
   docker compose -f deploy/docker-compose/cloacina.yml -f acme.yml up -d
   ```

4. Name the tenant in each command:

   ```bash
   cloacinactl package upload hello-python-0.1.0.cloacina --tenant acme
   cloacinactl workflow run hello_python --tenant acme --context /tmp/context.json
   ```

A package of a tenant that has no compiler stays `pending`, and
`cloacinactl package inspect <package_id> --tenant acme` says so after one
minute.

You can also start the compiler before you create the tenant. The compiler
then waits: its log says `waiting for the tenant schema` every 30 seconds,
and it builds nothing. It starts to build when the tenant exists, with no
restart.

In the stack with an agent, each tenant also needs its own agent, because an
agent takes the tasks of the tenant of its key. Make the key with
`cloacinactl key create acme-agent --tenant acme --role agent`. Then add a
copy of the service `cloacina-agent` that has this key in `CLOACINA_API_KEY`.

## Before you use the stack for real work

The files are for a first deployment on one machine. Change these things
first:

- **The build can reach the network.** The cargo flags of the compiler let a
  build get each crate that the package names from crates.io. The default
  flags of the compiler, `build --release --lib --frozen --offline`, let a
  build use only the crates of a folder that you fill. For that posture,
  remove the four `--cargo-flags-replace` lines, mount your vendor folder in
  the compiler container, and name it:

  ```yaml
        - "--vendor-dir"
        - "/vendor"
  ```

  See [No outbound network other than the vendor folder](../running-the-compiler/#2-no-outbound-network-other-than-the-vendor-folder).
- **The compiler has the database role of the server.** A build runs code of
  the package. Give each compiler the build role of its tenant: see
  [Run cloacina-compiler in Production](../running-the-compiler/).
- **The database password is `cloacina`.** Set your own password in the
  three database URLs and in `POSTGRES_PASSWORD`.
- **The server has no TLS.** See [Transport Security](../transport-security/).

For the full list, see [Production Deployment](../production-deployment/).
