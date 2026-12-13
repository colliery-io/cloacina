-- CLOACINA-T-1483: the package sources of each tenant, set by a tenant admin
-- or a platform admin (`PUT /v1/tenants/{tenant_id}/package-sources/{name}`).
-- `settings` is a JSON object of the fields that are not credentials (host,
-- URL, user name, known hosts). `encrypted_credential` is the JSON object of
-- the credentials (token, password, private key), encrypted with the server
-- secrets key (`CLOACINA_SECRET_KEK`) and bound to the tenant and the name;
-- NULL for a source with no credential. A global table (`cloacina_global`);
-- tenant removal deletes the rows. Server mode only: Postgres. Migration 113:
-- the next free number after 112.
CREATE TABLE tenant_package_sources (
    tenant_id TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    settings TEXT NOT NULL,
    encrypted_credential BYTEA,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, name)
);
