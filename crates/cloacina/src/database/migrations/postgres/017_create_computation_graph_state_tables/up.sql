-- Computation graph resilience tables (COLLIERY-I-0080 / CLOACINA-T-0407)
-- Stores checkpoint, boundary, reactor, and state accumulator data
-- for restart recovery across all computation graph components.

-- Accumulator checkpoint state (poll counters, custom state, etc.)
CREATE TABLE accumulator_checkpoints (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    graph_name TEXT NOT NULL,
    accumulator_name TEXT NOT NULL,
    checkpoint_data BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX idx_acc_checkpoints_graph_acc
    ON accumulator_checkpoints (graph_name, accumulator_name);

-- Last-emitted boundary per accumulator (for reactor self-seeding on restart)
CREATE TABLE accumulator_boundaries (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    graph_name TEXT NOT NULL,
    accumulator_name TEXT NOT NULL,
    boundary_data BYTEA NOT NULL,
    sequence_number BIGINT NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX idx_acc_boundaries_graph_acc
    ON accumulator_boundaries (graph_name, accumulator_name);

-- Reactor input cache and dirty flags snapshot
CREATE TABLE reactor_state (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    graph_name TEXT NOT NULL,
    cache_data BYTEA NOT NULL,
    dirty_flags BYTEA NOT NULL,
    sequential_queue BYTEA,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX idx_reactor_state_graph
    ON reactor_state (graph_name);

-- State accumulator VecDeque buffer persistence
CREATE TABLE state_accumulator_buffers (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    graph_name TEXT NOT NULL,
    accumulator_name TEXT NOT NULL,
    buffer_data BYTEA NOT NULL,
    capacity INTEGER NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX idx_state_acc_buffers_graph_acc
    ON state_accumulator_buffers (graph_name, accumulator_name);
