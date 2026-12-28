-- CLOACINA-T-1317 (CLOACINA-A-0024): the owner of each reactor that runs on
-- an agent. One row per reactor of a tenant ('' is no tenant). `agent_id`
-- is the owner agent, null while the reactor has none. `epoch` rises by one
-- each time the reactor is given to an agent; a checkpoint of an older epoch
-- is refused. `spec` is the JSON of what the agent needs to run the reactor.
-- `start_push_id` is the outbox row of the start sent to the owner.
-- `status` is the last report of the owner: the JSON the reactor API
-- answers from (CLOACINA-T-1321).
-- `needs_placement` is 1 from a change of the spec until the reactor is
-- given to an agent with that spec.
CREATE TABLE reactor_assignments (
    tenant_id TEXT NOT NULL DEFAULT '',
    reactor_name TEXT NOT NULL,
    spec TEXT NOT NULL,
    agent_id TEXT NULL,
    epoch BIGINT NOT NULL DEFAULT 0,
    start_push_id BIGINT NULL,
    needs_placement INTEGER NOT NULL DEFAULT 1,
    status TEXT NULL,
    status_at TIMESTAMP NULL,
    assigned_at TIMESTAMP NULL,
    updated_at TIMESTAMP NOT NULL,
    PRIMARY KEY (tenant_id, reactor_name)
);

CREATE INDEX idx_reactor_assignments_agent ON reactor_assignments (agent_id);

-- CLOACINA-T-1379: the last checkpoint the owner of a reactor stored
-- (CLOACINA-T-1319): the reactor and its accumulators together. This is a
-- tenant table: on a server the row is in the tenant's schema, and the
-- global table above holds no checkpoint. `epoch` is the epoch of the owner
-- that wrote the row or that started from it. A write is one statement with
-- a compare: a checkpoint of an epoch below the row's epoch is not stored.
-- `version` is the owner's count of the checkpoint. `state` is null until
-- an owner stores one.
CREATE TABLE reactor_checkpoints (
    tenant_id TEXT NOT NULL DEFAULT '',
    reactor_name TEXT NOT NULL,
    epoch BIGINT NOT NULL,
    version BIGINT NULL,
    state BYTEA NULL,
    stored_at TIMESTAMP NULL,
    PRIMARY KEY (tenant_id, reactor_name)
);
