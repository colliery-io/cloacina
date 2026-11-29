---
title: "Quick Start (Service)"
description: "Start a cloacina-server on your machine and send it requests in about five minutes."
sidebar:
  order: 5
  label: "Quick Start"
---

Start a `cloacina-server` on a local PostgreSQL database, get the bootstrap admin API key,
and make sure that the server answers. This is the short path.
The **[full tutorial](../01-deploy-a-server/)** gives the same steps in more detail,
and adds a compiler, tenants, packages and executions.

You need the `cloacinactl` and `cloacina-server` binaries on your `PATH`, a PostgreSQL server,
`curl` and, optionally, `jq`.

## 1. Start the server

The `cloacina-server` binary of a release supports only PostgreSQL. Make a database, then start the server:

```bash
createdb cloacina-quickstart
export DATABASE_URL='postgres://localhost/cloacina-quickstart'

cloacinactl server start --bind 127.0.0.1:8080 --database-url "$DATABASE_URL"
```

Change the URL to the user and host of your PostgreSQL server.
The server runs in the foreground. Open a second terminal for the next steps.

## 2. Get the bootstrap admin API key

At the first start, the server finds no live platform admin API key. Thus it makes an admin API key and writes it to
`~/.cloacina/bootstrap-key`. The server shows the plaintext key **only in this file**.
In a real deployment, put the key in your secret manager immediately.

```bash
ADMIN_KEY=$(cat ~/.cloacina/bootstrap-key)
echo "Admin key captured: ${ADMIN_KEY:0:8}..."
```

## 3. Make sure that the server is up

```bash
curl -s http://127.0.0.1:8080/health | jq .
# {"status": "ok", "version": "..."}

curl -s http://127.0.0.1:8080/ready | jq .
# {"status": "ready"}
```

The server answers on `127.0.0.1:8080`, and you have an admin API key.

## Next

- **[01 — Deploy a Server](../01-deploy-a-server/)**:
  the full first tutorial. Start a compiler, create a tenant, upload a `.cloacina` package, and run and examine an execution.
- **[Service tutorials](../)**: continue step by step from here.
- **[Engine & Primitives](../../../engine/)**: what a workflow, a package and a runner are.
