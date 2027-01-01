-- CLOACINA-T-1777: the tables of the database hold its fidius catalog
-- (CLOACINA-D-0029, section 2). ADD COLUMN and new tables only, and no fill:
-- each stored row stays as it is.
-- compat: a server of the previous minor writes no digest, and the unique
-- index takes any number of NULLs. It does not know the two new tables.

-- A blob of the catalog is a row here. digest: the SHA-256 digest of data, as
-- `sha256:` and hex. size: the bytes of data. stored_at: the last put, in UTC,
-- by the clock of the database. The three are NULL on an archive that was
-- stored without the catalog: the catalog does not list or delete it. A unique
-- index takes any number of NULLs.
ALTER TABLE workflow_registry ADD COLUMN digest TEXT;
ALTER TABLE workflow_registry ADD COLUMN size INTEGER;
ALTER TABLE workflow_registry ADD COLUMN stored_at TEXT;
CREATE UNIQUE INDEX workflow_registry_digest ON workflow_registry (digest);

-- The version rules of each package. scheme: `semver` or `increasing`. strict:
-- a new version must be higher than each earlier one. A change of a package
-- locks its row.
CREATE TABLE catalog_packages (
    namespace TEXT NOT NULL,
    name TEXT NOT NULL,
    scheme TEXT NOT NULL,
    strict INTEGER NOT NULL,
    PRIMARY KEY (namespace, name)
);

-- One row for each published version. entry: the JSON of
-- `fidius_catalog::Entry`. removed: no publish can use the version again.
-- active: a copy of the version in service, which `workflow_packages` decides.
-- author_signature: the bytes of `package.sig`; NULL on an unsigned package.
-- workflow_package_id: the row of the version in `workflow_packages`. It is no
-- foreign key: a removed version stays here after its row there goes.
CREATE TABLE catalog_versions (
    namespace TEXT NOT NULL,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    entry TEXT NOT NULL,
    removed INTEGER NOT NULL DEFAULT 0,
    active INTEGER NOT NULL DEFAULT 0,
    author_signature BLOB,
    workflow_package_id BLOB,
    PRIMARY KEY (namespace, name, version),
    FOREIGN KEY (namespace, name) REFERENCES catalog_packages (namespace, name)
);
CREATE UNIQUE INDEX catalog_versions_active ON catalog_versions (namespace, name)
    WHERE active = 1;
