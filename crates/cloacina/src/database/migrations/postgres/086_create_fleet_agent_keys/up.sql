-- The one-time secret keys of the fleet agents (CLOACINA-T-1172).
--
-- An agent mints one-time X25519 keypairs and posts the public halves. The
-- server wraps a dispatch's secrets to one of them. The keys were held in the
-- memory of the replica that got them, so a dispatch from another replica
-- found no key, and the keys of a replica that restarted were lost. Here they
-- are in one table that every replica reads (a global table, CLOACINA-T-1080).
--
-- A dispatch takes a key with one delete of its row: of two replicas that
-- pick the same key, only the one whose delete removed the row uses it.
-- The keys of an agent go with its roster row.
CREATE TABLE fleet_agent_keys (
    agent_id TEXT NOT NULL REFERENCES fleet_agents (agent_id) ON DELETE CASCADE,
    key_id TEXT NOT NULL,
    public_key_b64 TEXT NOT NULL,
    added_at TIMESTAMP NOT NULL,
    PRIMARY KEY (agent_id, key_id)
);

-- The oldest key of an agent is taken first.
CREATE INDEX idx_fleet_agent_keys_agent_added
    ON fleet_agent_keys (agent_id, added_at);
