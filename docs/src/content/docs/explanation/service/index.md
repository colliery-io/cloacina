---
title: "Service Explanation"
description: "How the service works: security, tenants, the agent fleet, scaling, packages, the database and observability."
sidebar:
  order: 40
  label: "Explanation"
---

Background for running `cloacina-server`.

- [Security Model](security-model/): trust by mode, keys and roles, signatures, the compiler, tenant isolation.
- [Multi-Tenancy Architecture](multi-tenancy/): a tenant's schema, runner, compiler and agents, and its removal.
- [The Agent Fleet](execution-agent-fleet/): how tasks run on `cloacina-agent`.
- [Horizontal Scaling](horizontal-scaling/): claims, heartbeats, and what server replicas share.
- [Secrets](secrets/): how secrets are stored and delivered.
- [Reconciler Pipeline](reconciler-pipeline/): how a package is loaded and unloaded.
- [Database Backends](database-backends/): PostgreSQL and SQLite.
- [Observability](observability/): the design of the metrics, logs and traces.
