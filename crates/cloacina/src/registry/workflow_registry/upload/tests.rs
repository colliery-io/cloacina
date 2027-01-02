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

use std::time::Duration;

use super::*;
use crate::crypto::{GeneratedKeypair, generate_signing_keypair};
use crate::dal::PackageBlobStore;
use crate::models::workflow_packages::StorageType;
use crate::security::{DbKeyManager, KeyManager as _};
use fidius_catalog::BlobStore;

/// Packs a minimal Rust source package. With `key`, the archive has the
/// signature of its files.
pub(in super::super) fn source_package(
    name: &str,
    version: &str,
    body: &str,
    key: Option<&GeneratedKeypair>,
) -> Vec<u8> {
    package(name, version, &[("src/lib.rs", body.as_bytes())], key)
}

fn package(
    name: &str,
    version: &str,
    files: &[(&str, &[u8])],
    key: Option<&GeneratedKeypair>,
) -> Vec<u8> {
    let work = tempfile::tempdir().unwrap();
    let source = work.path().join("source");
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"{version}\"\n\
         interface = \"cloacina-workflow-plugin\"\ninterface_version = 1\n\
         extension = \"cloacina\"\n\n[metadata]\nlanguage = \"rust\"\n\
         workflow_name = \"{name}\"\n"
    );
    for (path, bytes) in files.iter().chain([&("package.toml", manifest.as_bytes())]) {
        let path = source.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    if let Some(key) = key {
        let digest = package_digest(&source).unwrap();
        let signature = crate::crypto::sign_package(&digest, &key.private_key).unwrap();
        std::fs::write(source.join(PACKAGE_SIGNATURE), signature).unwrap();
    }
    let out = work.path().join("out.cloacina");
    fidius_core::package::pack_package(&source, Some(&out)).unwrap();
    std::fs::read(out).unwrap()
}

/// CLOACINA-T-1780: the checks that `cloacinactl package pack` and `validate`
/// make with no server. They give the errors of an upload.
#[tokio::test]
async fn check_archive_finds_what_an_upload_refuses() {
    let key = generate_signing_keypair();
    let source: &[(&str, &[u8])] = &[("src/lib.rs", b"")];
    let check = |archive| check_archive(archive);
    check(package("jobs", "1.0.0", source, None)).await.unwrap();
    check(package("jobs", "1.0.0", source, Some(&key)))
        .await
        .unwrap();

    for key in [None, Some(&key)] {
        for version in ["1.0", "2026-01-31a", "v1.0.0"] {
            let error = check(package("jobs", version, source, key))
                .await
                .unwrap_err();
            assert!(
                matches!(&error, RegistryError::InvalidVersion { .. }),
                "{error}"
            );
            assert!(error.to_string().contains(version), "{error}");
        }
        let extra: &[(&str, &[u8])] = &[("src/lib.rs", b""), ("old.sig", b"x")];
        let error = check(package("jobs", "1.0.0", extra, key))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("old.sig"), "{error}");
        assert!(error.contains("cloacinactl package pack"), "{error}");
    }
    let error = check(b"PK\x03\x04".to_vec()).await.unwrap_err().to_string();
    assert!(error.contains("not a .cloacina archive"), "{error}");
}

#[cfg(feature = "sqlite")]
pub(in super::super) mod stored {
    use super::*;
    use crate::UniversalUuid;
    use crate::database::Database;
    use crate::registry::traits::WorkflowRegistry as _;
    use diesel::connection::SimpleConnection;
    use parking_lot::Mutex;
    use std::sync::Arc;

    /// What a [`TestStore`] does after it stores an archive.
    #[derive(Clone)]
    pub(in super::super::super) enum AfterPut {
        Nothing,
        /// The process stops here: the call does not come back.
        Stop,
        /// An administrator revokes the key here.
        Revoke(UniversalUuid, UniversalUuid),
    }

    /// The blob store of the database, with an event between the put of the
    /// archive and the transaction.
    #[derive(Clone)]
    pub(in super::super::super) struct TestStore {
        inner: PackageBlobStore,
        keys: Arc<DbKeyManager>,
        after_put: Arc<Mutex<AfterPut>>,
    }

    #[async_trait]
    impl BlobStore for TestStore {
        async fn put(&self, digest: &Digest, bytes: Bytes) -> Result<(), CatalogError> {
            self.inner.put(digest, bytes).await?;
            let after = self.after_put.lock().clone();
            match after {
                AfterPut::Nothing => {}
                AfterPut::Stop => std::future::pending().await,
                AfterPut::Revoke(org, key) => {
                    self.keys.revoke_trusted_key(org, key).await.unwrap();
                }
            }
            Ok(())
        }
        async fn get(&self, digest: &Digest) -> Result<Bytes, CatalogError> {
            self.inner.get(digest).await
        }
        async fn delete(&self, digest: &Digest) -> Result<(), CatalogError> {
            self.inner.delete(digest).await
        }
        async fn delete_older(
            &self,
            digest: &Digest,
            min_age: Duration,
        ) -> Result<bool, CatalogError> {
            self.inner.delete_older(digest, min_age).await
        }
        async fn list(&self) -> Result<Vec<BlobRef>, CatalogError> {
            self.inner.list().await
        }
    }

    impl RegistryStorage for TestStore {
        fn storage_type(&self) -> StorageType {
            StorageType::Database
        }
    }

    pub(in super::super::super) struct Fixture {
        pub(in super::super::super) registry: WorkflowRegistryImpl<TestStore>,
        pub(in super::super::super) keys: Arc<DbKeyManager>,
        pub(in super::super::super) after_put: Arc<Mutex<AfterPut>>,
        pub(in super::super::super) org: UniversalUuid,
        pub(in super::super::super) db: Database,
    }

    impl Fixture {
        pub(in super::super::super) async fn new(required: bool) -> Self {
            Self::with_database(crate::database::test_database().await, required)
        }

        pub(in super::super::super) fn with_database(db: Database, required: bool) -> Self {
            let keys = Arc::new(DbKeyManager::new(DAL::new(db.clone())));
            let after_put = Arc::new(Mutex::new(AfterPut::Nothing));
            let org = UniversalUuid::new_v4();
            let store = TestStore {
                inner: PackageBlobStore::new(db.clone()),
                keys: keys.clone(),
                after_put: after_put.clone(),
            };
            let registry = WorkflowRegistryImpl::new(store, db.clone())
                .unwrap()
                .author_trust(AuthorTrust::of_database(vec![org], db.clone(), required));
            Self {
                registry,
                keys,
                after_put,
                org,
                db,
            }
        }

        pub(in super::super::super) async fn trust(&self, key: &GeneratedKeypair) -> UniversalUuid {
            let trusted = self.keys.trust_public_key(self.org, &key.public_key, None);
            trusted.await.unwrap().id
        }

        pub(in super::super::super) async fn sql(&self, sql: &'static str) {
            let conn = self.db.get_sqlite_connection().await.unwrap();
            conn.interact(move |conn| conn.batch_execute(sql))
                .await
                .unwrap()
                .unwrap();
        }

        /// Each row of the registry and each entry of the catalog, by version.
        /// It fails for a version with no row in the queue, or the reverse.
        async fn versions(&self) -> Vec<(String, String, String)> {
            let conn = self.db.get_sqlite_connection().await.unwrap();
            let (rows, entries) = conn
                .interact(|conn| {
                    let rows: Vec<(UniversalUuid, String, String, String)> =
                        workflow_packages::table
                            .order(workflow_packages::created_at)
                            .select((
                                workflow_packages::id,
                                workflow_packages::package_name,
                                workflow_packages::version,
                                workflow_packages::build_status,
                            ))
                            .load(conn)?;
                    let entries: Vec<(Option<UniversalUuid>, String, String)> =
                        catalog_versions::table
                            .select((
                                catalog_versions::workflow_package_id,
                                catalog_versions::name,
                                catalog_versions::version,
                            ))
                            .load(conn)?;
                    Ok::<_, diesel::result::Error>((rows, entries))
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(rows.len(), entries.len(), "{rows:?} {entries:?}");
            for (id, name, version, _) in &rows {
                let entry = (Some(*id), name.clone(), version.clone());
                assert!(entries.contains(&entry), "no entry for {entry:?}");
            }
            rows.into_iter()
                .map(|(_, name, version, status)| (name, version, status))
                .collect()
        }

        async fn content_hash(&self, id: Uuid) -> String {
            let conn = self.db.get_sqlite_connection().await.unwrap();
            conn.interact(move |conn| {
                workflow_packages::table
                    .find(UniversalUuid(id))
                    .select(workflow_packages::content_hash)
                    .first(conn)
            })
            .await
            .unwrap()
            .unwrap()
        }

        async fn refused(&self, archive: Vec<u8>) -> (String, String) {
            match self.registry.publish_package(archive).await.unwrap_err() {
                RegistryError::AuthorRefused { code, reason } => (code.to_string(), reason),
                e => panic!("not a refusal of the author: {e}"),
            }
        }
    }

    fn pending(name: &str, version: &str) -> (String, String, String) {
        (name.into(), version.into(), "pending".into())
    }

    /// An upload that stops between two steps leaves no version and no row.
    /// The next try stores both.
    #[tokio::test]
    async fn an_upload_that_stops_leaves_nothing() {
        let f = Fixture::new(false).await;
        let archive = source_package("jobs", "1.0.0", "// one\n", None);

        // The process stops after the archive is stored.
        *f.after_put.lock() = AfterPut::Stop;
        let upload = f.registry.publish_package(archive.clone());
        tokio::time::timeout(Duration::from_secs(3), upload)
            .await
            .expect_err("the upload stops");
        assert_eq!(f.versions().await, []);
        assert!(f.registry.claim_next_build().await.unwrap().is_none());
        *f.after_put.lock() = AfterPut::Nothing;

        // Each statement of the transaction fails, one after the other.
        for (table, when) in [
            ("catalog_versions", "INSERT"),
            ("workflow_packages", "INSERT"),
            ("catalog_versions", "UPDATE"),
        ] {
            let sql: &'static str = format!(
                "CREATE TRIGGER stop BEFORE {when} ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'stopped by the test'); END;"
            )
            .leak();
            f.sql(sql).await;
            let error = f.registry.publish_package(archive.clone()).await;
            let error = error.unwrap_err().to_string();
            assert!(error.contains("stopped by the test"), "{error}");
            f.sql("DROP TRIGGER stop;").await;
            assert_eq!(f.versions().await, [], "{when} {table}");
        }

        f.registry.publish_package(archive).await.unwrap();
        assert_eq!(f.versions().await, [pending("jobs", "1.0.0")]);
    }

    const CHILD: &str = "CLOACINA_TEST_UPLOAD_CHILD";

    /// A kill of the process at any time leaves each stored version with its
    /// row in the build queue. A child process uploads one package after the
    /// other, and this test kills it again and again.
    #[tokio::test]
    async fn a_kill_during_uploads_leaves_no_version_without_a_queue_row() {
        if let Ok(url) = std::env::var(CHILD) {
            let f = Fixture::with_database(Database::new(&url, "", 1), false);
            println!("uploads start");
            for n in 0..u32::MAX {
                let name = format!("jobs-{}-{n}", std::process::id());
                let archive = source_package(&name, "1.0.0", "", None);
                f.registry.publish_package(archive).await.unwrap();
            }
        }
        let (_dir, url) = crate::database::test_database_file();
        let db = Database::new(&url, "", 1);
        db.run_migrations().await.unwrap();
        let f = Fixture::with_database(db, false);
        let name = std::thread::current().name().unwrap().to_string();
        for round in 0..12 {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([name.as_str(), "--exact", "--nocapture"])
                .env(CHILD, &url)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut lines =
                std::io::BufRead::lines(std::io::BufReader::new(child.stdout.take().unwrap()));
            lines
                .find(|line| line.as_ref().unwrap().contains("uploads start"))
                .unwrap()
                .unwrap();
            std::thread::sleep(Duration::from_millis(60 + round * 17));
            child.kill().unwrap();
            child.wait().unwrap();
            f.versions().await;
        }
        let stored = f.versions().await;
        assert!(!stored.is_empty(), "the child stored a version");
        assert!(stored.iter().all(|(_, _, status)| status == "pending"));
    }

    /// The check of the author with signatures not required. Only an archive
    /// with no signature needs no trusted key.
    #[tokio::test]
    async fn a_bad_signature_is_refused_when_none_is_required() {
        let f = Fixture::new(false).await;
        let (trusted, unknown) = (generate_signing_keypair(), generate_signing_keypair());
        let key = f.trust(&trusted).await;

        let refused = f
            .refused(source_package("jobs", "1.0.0", "", Some(&unknown)))
            .await;
        assert_eq!(refused.0, "untrusted_signer");
        assert!(refused.1.contains("trust your public key"), "{}", refused.1);

        let short: &[(&str, &[u8])] = &[("package.sig", b"{\"version\": 1}")];
        let refused = f.refused(package("jobs", "1.0.0", short, None)).await;
        assert_eq!(refused.0, "malformed_signature");

        let signed = source_package("jobs", "1.0.0", "", Some(&trusted));
        let published = f.registry.publish_package(signed.clone()).await.unwrap();
        let author = published.author.unwrap();
        assert_eq!(author.fingerprint, trusted.fingerprint);
        assert_eq!(author.trusted_by, f.org);
        let plain = source_package("plain", "1.0.0", "", None);
        let published = f.registry.publish_package(plain).await.unwrap();
        assert!(published.author.is_none());

        f.keys.revoke_trusted_key(f.org, key).await.unwrap();
        let refused = f.refused(signed).await;
        assert_eq!(refused.0, "signer_revoked");
        assert!(refused.1.contains(&trusted.fingerprint), "{}", refused.1);
    }

    /// With signatures required, each archive needs the signature of a trusted
    /// key for exactly its files. A refusal stores nothing.
    #[tokio::test]
    async fn only_the_signed_files_of_a_trusted_key_pass_when_one_is_required() {
        let f = Fixture::new(true).await;
        let key = generate_signing_keypair();
        f.trust(&key).await;

        let refused = f.refused(source_package("jobs", "1.0.0", "", None)).await;
        assert_eq!(refused.0, "signature_required");
        assert!(refused.1.contains("pack --sign"), "{}", refused.1);

        // The signature of one package in an archive with other files.
        let archive = source_package("jobs", "1.0.0", "// one\n", Some(&key));
        let signature = unpack(&archive).unwrap().signature.unwrap();
        let changed: &[(&str, &[u8])] = &[("src/lib.rs", b"// two\n"), ("package.sig", &signature)];
        let refused = f.refused(package("jobs", "1.0.0", changed, None)).await;
        assert_eq!(refused.0, "untrusted_signer");
        assert!(
            refused.1.contains("changed after you signed"),
            "{}",
            refused.1
        );
        assert_eq!(f.versions().await, []);

        f.registry.publish_package(archive).await.unwrap();
        assert_eq!(f.versions().await, [pending("jobs", "1.0.0")]);
    }

    /// A revoke between the first check and the transaction refuses the
    /// upload, and the registry has no such version.
    #[tokio::test]
    async fn a_revoke_during_the_upload_refuses_it() {
        for required in [false, true] {
            let f = Fixture::new(required).await;
            let key = generate_signing_keypair();
            let id = f.trust(&key).await;
            *f.after_put.lock() = AfterPut::Revoke(f.org, id);
            let archive = source_package("jobs", "1.0.0", "", Some(&key));
            assert_eq!(f.refused(archive).await.0, "signer_revoked");
            assert_eq!(f.versions().await, []);
        }
    }

    /// The same files with the signature of a new key replace the archive only
    /// after the trust of the first key ended. A version that the check after
    /// the revoke refused waits for a build again.
    #[tokio::test]
    async fn a_new_signature_replaces_the_archive_of_a_revoked_key() {
        let f = Fixture::new(true).await;
        let (first, second) = (generate_signing_keypair(), generate_signing_keypair());
        let first_id = f.trust(&first).await;
        f.trust(&second).await;
        let archive = |key| source_package("jobs", "1.0.0", "", Some(key));
        let hash = |bytes: &[u8]| Digest::of(bytes).to_hex();
        let (one, two) = (archive(&first), archive(&second));

        let id = f.registry.publish_package(one.clone()).await.unwrap().id;
        // The first key has its trust: its archive stays.
        let again = f.registry.publish_package(two.clone()).await.unwrap();
        assert_eq!(again.id, id);
        assert_eq!(f.content_hash(id).await, hash(&one));
        f.registry.claim_next_build().await.unwrap().unwrap();
        f.registry.mark_build_failed(id, "refused").await.unwrap();

        f.keys.revoke_trusted_key(f.org, first_id).await.unwrap();
        assert_eq!(f.refused(one).await.0, "signer_revoked");
        let replaced = f.registry.publish_package(two.clone()).await.unwrap();
        assert_eq!(replaced.id, id);
        assert_eq!(f.versions().await, [pending("jobs", "1.0.0")]);
        assert_eq!(f.content_hash(id).await, hash(&two));

        // Different files still need a new version number.
        let other = source_package("jobs", "1.0.0", "// two\n", Some(&second));
        let error = f.registry.publish_package(other).await.unwrap_err();
        assert!(
            matches!(&error, RegistryError::PackageExists { .. }),
            "{error}"
        );
        assert!(error.to_string().contains("new version number"), "{error}");
    }

    /// CLOACINA-T-1780: nobody uses a version number again that a release
    /// before 0.16.0 stored, also not for the same bytes.
    #[tokio::test]
    async fn a_version_number_of_an_earlier_release_is_refused() {
        let f = Fixture::new(false).await;
        let archive = source_package("jobs", "1.0.0", "", None);
        let manifest = unpack(&archive).unwrap().manifest;
        // What 0.15.0 stored: a row with the hash of the archive, no entry.
        f.registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &metadata_before_build(&manifest),
                &Digest::of(&archive).to_hex(),
                None,
            )
            .await
            .unwrap();
        f.sql("DELETE FROM catalog_versions; DELETE FROM catalog_packages;")
            .await;
        for archive in [archive, source_package("jobs", "1.0.0", "// two\n", None)] {
            let error = f.registry.publish_package(archive).await.unwrap_err();
            assert!(
                matches!(&error, RegistryError::VersionBeforeCatalog { .. }),
                "{error}"
            );
            let text = error.to_string();
            assert!(text.contains("jobs v1.0.0"), "{text}");
            assert!(text.contains("Set a new version number"), "{text}");
        }
        let next = source_package("jobs", "1.0.1", "", None);
        f.registry.publish_package(next).await.unwrap();
    }

    /// A delete takes the row and the entry in one step.
    #[tokio::test]
    async fn a_delete_removes_the_row_and_the_entry() {
        let mut f = Fixture::new(false).await;
        let archive = source_package("jobs", "1.0.0", "", None);
        let id = f.registry.publish_package(archive.clone()).await;
        f.registry.claim_next_build().await.unwrap().unwrap();
        let id = id.unwrap().id;
        f.registry.mark_build_success(id, Vec::new()).await.unwrap();
        f.registry
            .unregister_workflow("jobs", "1.0.0")
            .await
            .unwrap();
        assert_eq!(f.versions().await, []);
        f.registry.publish_package(archive).await.unwrap();
        assert_eq!(f.versions().await, [pending("jobs", "1.0.0")]);
    }
}
