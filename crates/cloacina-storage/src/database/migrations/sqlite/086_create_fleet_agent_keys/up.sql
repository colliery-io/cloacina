-- The one-time secret keys of the fleet agents (CLOACINA-T-1172).
-- See the Postgres migration 086 for the reasons.
--
-- The fleet runs on Postgres; this table exists on SQLite for schema parity
-- and for the DAL tests. SQLite does not check the foreign key here, so the
-- DAL deletes an agent's keys with its roster row.
CREATE TABLE fleet_agent_keys (
    agent_id TEXT NOT NULL REFERENCES fleet_agents (agent_id) ON DELETE CASCADE,
    key_id TEXT NOT NULL,
    public_key_b64 TEXT NOT NULL,
    added_at TEXT NOT NULL,
    PRIMARY KEY (agent_id, key_id)
);

CREATE INDEX idx_fleet_agent_keys_agent_added
    ON fleet_agent_keys (agent_id, added_at);
