-- CLOACINA-T-1518: the workflow secrets of a tenant (design CLOACINA-D-0023,
-- section 3.6). Each row names a Kubernetes Secret of the tenant namespace
-- and the packages whose tasks the agent hands it to. No row holds a value:
-- the agent reads the value from the files of the mounted Secret. A tenant
-- table: each tenant schema has its own. The tenants file reconciler writes
-- the rows; no route writes them. Server mode only: Postgres. A SQLite
-- server has no tenants.
CREATE TABLE workflow_secret_refs (
    -- The name a task reads with `ctx.secret(name)`.
    name TEXT PRIMARY KEY,
    -- The name of the Kubernetes Secret in the tenant namespace.
    k8s_secret TEXT NOT NULL,
    -- A JSON list of package names.
    packages TEXT NOT NULL,
    -- false: the tenants file no longer declares the tenant. The row stays,
    -- as the pools of an undeclared tenant stay.
    declared BOOLEAN NOT NULL DEFAULT true,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
