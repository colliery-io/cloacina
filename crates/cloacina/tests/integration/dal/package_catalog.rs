/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! The storage of the package catalog (CLOACINA-T-1777): the suite of
//! `fidius-catalog`, damaged rows, the packages of an earlier release, and
//! changes at the same time. Each test runs on each backend of the build, on a
//! storage of its own.

use std::sync::Arc;
use std::time::Duration;

use cloacina::dal::unified::package_catalog::{PackageBlobStore, PackageIndex};
use cloacina::dal::{DAL, UnifiedRegistryStorage};
use cloacina::database::Database;
use cloacina::interact_on_backend;
use cloacina::registry::traits::RegistryStorage;
use diesel::connection::SimpleConnection;
use diesel::migration::{Migration, MigrationSource};
use diesel::prelude::*;
use diesel_migrations::MigrationHarness;
use fidius_catalog::testing::{test_blob_store, test_catalog_index};
use fidius_catalog::{BlobStore, Catalog, CatalogError, CatalogIndex, Digest, Name, Published};

const HOUR: Duration = Duration::from_secs(3600);

/// An empty storage, and two clients of it with a pool each.
struct Storage {
    clients: [Database; 2],
    #[cfg(feature = "postgres")]
    schema: Option<String>,
    /// The folder of the SQLite file.
    _dir: Option<tempfile::TempDir>,
}

impl Storage {
    #[cfg(feature = "sqlite")]
    fn sqlite() -> Self {
        let (dir, url) = cloacina::database::test_database_file();
        Self {
            clients: [(); 2].map(|()| Database::new(&url, "", 4)),
            #[cfg(feature = "postgres")]
            schema: None,
            _dir: Some(dir),
        }
    }

    #[cfg(feature = "postgres")]
    fn postgres() -> Self {
        let url = crate::fixtures::postgres_test_url();
        let schema = format!("t1777_{}", uuid::Uuid::new_v4().simple());
        PgConnection::establish(&url)
            .and_then(|mut conn| {
                conn.batch_execute(&format!("CREATE SCHEMA {schema}"))
                    .map_err(|e| ConnectionError::BadConnection(e.to_string()))
            })
            .expect("make the schema");
        Self {
            clients: [(); 2].map(|()| Database::new_with_schema(&url, "", 8, Some(&schema))),
            schema: Some(schema),
            _dir: None,
        }
    }

    /// One for each backend, with no tables.
    fn each() -> Vec<Self> {
        vec![
            #[cfg(feature = "sqlite")]
            Self::sqlite(),
            #[cfg(feature = "postgres")]
            Self::postgres(),
        ]
    }

    /// One for each backend, with the tables.
    async fn each_migrated() -> Vec<Self> {
        let all = Self::each();
        for storage in &all {
            storage.migrate(|_| true).await;
        }
        all
    }

    /// Runs the pending migrations whose version `wanted` takes.
    async fn migrate(&self, wanted: fn(&str) -> bool) {
        let dal = DAL::new(self.clients[0].clone());
        let result: QueryResult<()> = interact_on_backend!(dal, |conn| {
            run_migrations(conn, wanted);
            Ok(())
        });
        result.expect("migrate");
    }

    async fn sql(&self, sql: &str) {
        let (dal, sql) = (DAL::new(self.clients[0].clone()), sql.to_string());
        interact_on_backend!(dal, |conn| conn.batch_execute(&sql)).expect("sql");
    }

    /// The rows of the one text column `text` that `sql` gives.
    async fn texts(&self, sql: &str) -> Vec<String> {
        #[derive(QueryableByName)]
        struct Row {
            #[diesel(sql_type = diesel::sql_types::Text)]
            text: String,
        }
        let (dal, sql) = (DAL::new(self.clients[0].clone()), sql.to_string());
        let rows: QueryResult<Vec<Row>> =
            interact_on_backend!(dal, |conn| diesel::sql_query(sql).load(conn));
        rows.expect("query").into_iter().map(|r| r.text).collect()
    }

    fn blobs(&self, client: usize) -> PackageBlobStore {
        PackageBlobStore::new(self.clients[client].clone())
    }

    fn index(&self, client: usize) -> PackageIndex {
        PackageIndex::new(self.clients[client].clone())
    }

    fn catalog(&self, client: usize) -> Catalog {
        Catalog::builder()
            .namespace("tenant")
            .index(self.index(client))
            .blobs(self.blobs(client))
            .cache(std::env::temp_dir().join("t1777-cache"))
            .allow_unsigned()
            .build()
            .expect("catalog")
    }

    /// A blob literal of the backend.
    fn bytes(&self, hex: &str) -> String {
        match self._dir {
            Some(_) => format!("X'{hex}'"),
            None => format!("'\\x{hex}'"),
        }
    }

    /// A UUID literal of the backend, from its last digit.
    fn uuid(&self, digit: u8) -> String {
        let hex = format!("{digit:032x}");
        match self._dir {
            Some(_) => format!("X'{hex}'"),
            None => format!("'{hex}'"),
        }
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        #[cfg(feature = "postgres")]
        if let Some(schema) = &self.schema {
            let dropped = PgConnection::establish(&crate::fixtures::postgres_test_url())
                .map(|mut conn| conn.batch_execute(&format!("DROP SCHEMA {schema} CASCADE")));
            if !std::thread::panicking() {
                dropped.expect("connect").expect("drop the schema");
            }
        }
    }
}

/// The migrations of the backend of a connection.
trait Migrations: diesel::Connection {
    fn all() -> Vec<Box<dyn Migration<Self::Backend>>>;
}

#[cfg(feature = "postgres")]
impl Migrations for PgConnection {
    fn all() -> Vec<Box<dyn Migration<Self::Backend>>> {
        MigrationSource::<diesel::pg::Pg>::migrations(&cloacina::database::POSTGRES_MIGRATIONS)
            .expect("migrations")
    }
}

#[cfg(feature = "sqlite")]
impl Migrations for SqliteConnection {
    fn all() -> Vec<Box<dyn Migration<Self::Backend>>> {
        MigrationSource::<diesel::sqlite::Sqlite>::migrations(
            &cloacina::database::SQLITE_MIGRATIONS,
        )
        .expect("migrations")
    }
}

fn run_migrations<C>(conn: &mut C, wanted: fn(&str) -> bool)
where
    C: Migrations + MigrationHarness<C::Backend>,
    C::Backend: diesel::backend::Backend,
{
    let applied = conn.applied_migrations().expect("applied migrations");
    let mut pending = C::all();
    pending.retain(|m| !applied.contains(&m.name().version()));
    pending.sort_by_key(|m| m.name().version().to_string());
    for migration in pending {
        if wanted(&migration.name().version().to_string()) {
            conn.run_migration(migration.as_ref()).expect("migration");
        }
    }
}

/// The archive of a Python package, which needs no build.
fn archive(name: &str, version: &str, content: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("folder");
    let package = dir.path().join(name);
    std::fs::create_dir(&package).expect("package folder");
    std::fs::write(
        package.join("package.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"{version}\"\ninterface = \"test\"\n\
             interface_version = 1\nruntime = \"python\"\n\n\
             [python]\nentry_module = \"tool\"\n\n[metadata]\ncategory = \"test\"\n"
        ),
    )
    .expect("manifest");
    std::fs::write(package.join("tool.py"), content).expect("module");
    let packed = dir.path().join("packed");
    fidius_core::package::pack_package(&package, Some(&packed)).expect("pack");
    std::fs::read(&packed).expect("archive")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_storage_passes_the_suite_of_the_catalog() {
    for storage in Storage::each_migrated().await {
        test_blob_store(Arc::new(storage.blobs(0)), Arc::new(storage.blobs(1))).await;
        test_catalog_index(Arc::new(storage.index(0)), Arc::new(storage.index(1))).await;
    }
}

/// The rules that the suite cannot test, because it cannot damage a row.
#[tokio::test]
async fn a_damaged_row_is_found() {
    for storage in Storage::each_migrated().await {
        let (catalog, blobs) = (storage.catalog(0), storage.blobs(0));
        for (name, content) in [("good", "a = 1"), ("bad", "a = 2")] {
            catalog
                .publish_archive::<serde_json::Value>(archive(name, "1.0.0", content).into())
                .await
                .expect("publish");
        }
        let changed = b"the right bytes".to_vec();
        let digest = Digest::of(&changed);
        blobs.put(&digest, changed.into()).await.expect("put");
        storage
            .sql(&format!(
                "UPDATE workflow_registry SET data = {} WHERE digest = '{digest}'; \
                 UPDATE catalog_versions SET entry = '{{}}' WHERE name = 'bad';",
                storage.bytes("00")
            ))
            .await;

        let read = blobs.get(&digest).await;
        assert!(
            matches!(read, Err(CatalogError::DigestMismatch { .. })),
            "{read:?}"
        );
        let tenant = Name::new("tenant").unwrap();
        let listed = storage.index(0).list(&tenant).await.expect("list");
        let readable: Vec<_> = listed
            .iter()
            .map(|l| (l.name.as_str(), l.entry.is_ok()))
            .collect();
        assert_eq!(readable, [("bad", false), ("good", true)]);
        // A prune does not know the bytes of the broken entry: it deletes none.
        let pruned = catalog.prune(Duration::ZERO).await;
        assert!(
            matches!(pruned, Err(CatalogError::BrokenEntry { .. })),
            "{pruned:?}"
        );
        assert!(blobs.contains(&digest).await.expect("contains"));
    }
}

/// The packages of the release before are there after migration 120, with the
/// same rows. A prune deletes none of them, and it deletes no archive that a
/// row of `workflow_packages` names.
#[tokio::test]
async fn migration_120_and_a_prune_keep_the_stored_packages() {
    let rows = [
        "SELECT CAST(id AS TEXT) || CAST(created_at AS TEXT) || CAST(data AS TEXT) AS text \
         FROM workflow_registry ORDER BY 1",
        "SELECT CAST(id AS TEXT) || CAST(registry_id AS TEXT) || package_name || version \
         || build_status || CAST(updated_at AS TEXT) AS text FROM workflow_packages ORDER BY 1",
    ];
    for storage in Storage::each() {
        storage.migrate(|version| version < "120").await;
        for digit in [1, 2] {
            storage
                .sql(&format!(
                    "INSERT INTO workflow_registry (id, created_at, data) \
                     VALUES ({id}, '2026-01-01T00:00:00+00:00', {data}); \
                     INSERT INTO workflow_packages (id, registry_id, package_name, version, \
                         build_status, created_at, updated_at) \
                     VALUES ({id}, {id}, 'old-{digit}', '1.0', 'success', \
                         '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');",
                    id = storage.uuid(digit),
                    data = storage.bytes("616263"),
                ))
                .await;
        }
        let before = [storage.texts(rows[0]).await, storage.texts(rows[1]).await];
        assert_eq!(before.each_ref().map(Vec::len), [2, 2]);

        storage.migrate(|_| true).await;
        let after = [storage.texts(rows[0]).await, storage.texts(rows[1]).await];
        assert_eq!(before, after);
        let filled = storage
            .texts(
                "SELECT 'filled' AS text FROM workflow_registry \
                 WHERE digest IS NOT NULL OR size IS NOT NULL OR stored_at IS NOT NULL",
            )
            .await;
        assert!(filled.is_empty());

        // Two more blobs: a package row with no entry names the first one.
        let blobs = storage.blobs(0);
        let [named, unused] = [b"named".as_slice(), b"unused"].map(Digest::of);
        blobs.put(&named, b"named".as_slice().into()).await.unwrap();
        blobs
            .put(&unused, b"unused".as_slice().into())
            .await
            .unwrap();
        storage
            .sql(&format!(
                "INSERT INTO workflow_packages (id, registry_id, package_name, version, \
                     created_at, updated_at) \
                 SELECT {}, id, 'new', '1.0.0', created_at, created_at \
                 FROM workflow_registry WHERE digest = '{named}';",
                storage.uuid(3)
            ))
            .await;
        let pruned = storage
            .catalog(0)
            .prune(Duration::ZERO)
            .await
            .expect("prune");
        let pruned: Vec<_> = pruned.iter().map(|blob| blob.digest).collect();
        assert_eq!(pruned, [unused]);
        assert!(blobs.contains(&named).await.expect("contains"));

        let archives = UnifiedRegistryStorage::new(storage.clients[0].clone());
        for digit in [1, 2] {
            let id = uuid::Uuid::from_u128(digit).to_string();
            let old = archives.retrieve_binary(&id).await.expect("read");
            assert_eq!(old.as_deref(), Some(b"abc".as_slice()));
        }
    }
}

/// Two publishes of one package, and a prune that finds its old blob, all at
/// the same time. A version that a client published always has its bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn publishes_and_a_prune_at_the_same_time_lose_no_bytes() {
    for storage in Storage::each_migrated().await {
        for round in 0..40 {
            let archive = archive("tool", &format!("1.{round}.0"), "a = 1");
            let digest = Digest::of(&archive);
            // The same bytes are left from an upload of the day before.
            storage
                .blobs(0)
                .put(&digest, archive.clone().into())
                .await
                .expect("put");
            storage
                .sql(&format!(
                    "UPDATE workflow_registry SET stored_at = '2026-01-01T00:00:00.000+00:00' \
                     WHERE digest = '{digest}'"
                ))
                .await;

            let publish = |client: usize| {
                let (catalog, archive) = (storage.catalog(client), archive.clone());
                tokio::spawn(async move {
                    catalog
                        .publish_archive::<serde_json::Value>(archive.into())
                        .await
                        .expect("publish")
                        .published
                })
            };
            let (first, second) = (publish(0), publish(1));
            let pruner = storage.catalog(1);
            // A later start in each round, to find each step of the publishes.
            let start = Duration::from_micros(500) * round;
            let prune = tokio::spawn(async move {
                tokio::time::sleep(start).await;
                pruner.prune(HOUR).await.expect("prune")
            });
            let published = [first.await.unwrap(), second.await.unwrap()];
            prune.await.unwrap();

            let new = published.iter().filter(|p| **p == Published::New).count();
            assert_eq!(new, 1, "{published:?}");
            storage.blobs(0).get(&digest).await.expect("the bytes");
        }
    }
}

/// PostgreSQL: a prune that waits for a put does not delete the bytes that the
/// put stored again.
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prune_waits_for_a_put_and_keeps_its_bytes() {
    let storage = Storage::postgres();
    storage.migrate(|_| true).await;
    let blobs = storage.blobs(0);
    let digest = Digest::of(b"again");
    blobs
        .put(&digest, b"again".as_slice().into())
        .await
        .unwrap();
    storage
        .sql("UPDATE workflow_registry SET stored_at = '2026-01-01'")
        .await;

    // The statement of a put, in a transaction that is still open.
    let schema = storage.schema.clone().unwrap();
    let mut put = PgConnection::establish(&crate::fixtures::postgres_test_url()).unwrap();
    put.batch_execute(&format!(
        "BEGIN; UPDATE {schema}.workflow_registry \
         SET stored_at = clock_timestamp() AT TIME ZONE 'UTC'"
    ))
    .unwrap();
    let pruner = blobs.clone();
    let prune = tokio::spawn(async move { pruner.delete_older(&digest, HOUR).await });
    let waits = format!(
        "SELECT query AS text FROM pg_stat_activity WHERE wait_event_type = 'Lock' \
         AND query LIKE 'DELETE%workflow_registry%' \
         AND pid IN (SELECT pid FROM pg_locks WHERE relation = '{schema}.workflow_registry'::regclass)"
    );
    tokio::time::timeout(Duration::from_secs(30), async {
        while storage.texts(&waits).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the prune waits for the put");
    put.batch_execute("COMMIT").unwrap();

    assert!(!prune.await.unwrap().expect("prune"));
    blobs.get(&digest).await.expect("the bytes stay");
}
