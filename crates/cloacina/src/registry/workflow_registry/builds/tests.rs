/*
 *  Copyright 2027 Colliery Software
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

//! The tests of `build`.

use super::*;

impl<S: RegistryStorage> WorkflowRegistryImpl<S> {
    /// Writes the entry of a Rust package with no stored archive. A test that
    /// runs no build uses it.
    pub(in crate::registry::workflow_registry) async fn insert_entry(
        &self,
        name: &str,
        version: &str,
    ) {
        use crate::database::schema::unified::{catalog_packages, catalog_versions};
        use fidius_catalog::{BlobRef, Digest};

        let manifest = serde_json::from_value(serde_json::json!({
            "package": {
                "name": name,
                "version": version,
                "interface": "cloacina-workflow-plugin",
                "interface_version": 1,
            },
            "metadata": {},
        }))
        .unwrap();
        let files = format!("{name} {version}");
        let digest = Digest::of(files.as_bytes());
        let namespace = NAMESPACE.parse().unwrap();
        let entry = Entry::new(namespace, manifest, digest, BlobRef::of(&[])).unwrap();
        let (name, version) = (name.to_string(), version.to_string());
        let entry = serde_json::to_string(&entry).unwrap();
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            diesel::insert_into(catalog_packages::table)
                .values((
                    catalog_packages::namespace.eq(NAMESPACE),
                    catalog_packages::name.eq(&name),
                    catalog_packages::scheme.eq("semver"),
                    catalog_packages::strict.eq(UniversalBool(false)),
                ))
                .on_conflict_do_nothing()
                .execute(conn)?;
            diesel::insert_into(catalog_versions::table)
                .values((
                    catalog_versions::namespace.eq(NAMESPACE),
                    catalog_versions::name.eq(&name),
                    catalog_versions::version.eq(&version),
                    catalog_versions::entry.eq(entry),
                ))
                .on_conflict_do_nothing()
                .execute(conn)
        })
        .unwrap();
    }
}

#[cfg(feature = "sqlite")]
mod stored {
    use std::time::Duration;

    use super::*;
    use crate::crypto::generate_signing_keypair;
    use crate::dal::PackageBlobStore;
    use crate::registry::workflow_registry::upload::tests::source_package;
    use crate::registry::workflow_registry::upload::tests::stored::{AfterPut, Fixture};
    use crate::security::{BuilderKey, KeyManager as _};
    use fidius_catalog::CatalogIndex as _;

    /// A registry with a builder key.
    async fn fixture(required: bool) -> (Fixture, BuilderKey) {
        let mut f = Fixture::new(required).await;
        let key = BuilderKey::generate();
        f.registry = f.registry.builder_key(Some(key.clone()));
        (f, key)
    }

    /// Publishes a package and claims its build.
    async fn claimed(f: &Fixture, archive: Vec<u8>) -> Uuid {
        let id = f.registry.publish_package(archive).await.unwrap().id;
        let claim = f.registry.claim_next_build().await.unwrap().unwrap();
        assert_eq!(claim.id, id);
        id
    }

    async fn entry(f: &Fixture, version: &str) -> Entry {
        let (entry, _) = f
            .registry
            .stored_entry("jobs", version)
            .await
            .unwrap()
            .unwrap();
        entry
    }

    /// The version in service, by the catalog.
    async fn active(f: &Fixture) -> Option<String> {
        let (namespace, name) = (NAMESPACE.parse().unwrap(), "jobs".parse().unwrap());
        let index = PackageIndex::new(f.db.clone());
        match index.resolve(&namespace, &name, None).await {
            Ok(entry) => Some(entry.id.version.to_string()),
            Err(CatalogError::NoActiveVersion { .. }) => None,
            Err(e) => panic!("{e}"),
        }
    }

    /// The library that a loader with `key` gets from the catalog.
    async fn library(
        f: &Fixture,
        version: &str,
        key: &BuilderKey,
    ) -> Result<Vec<u8>, CatalogError> {
        let cache = tempfile::tempdir().unwrap();
        let catalog = Catalog::builder()
            .namespace(NAMESPACE)
            .index(PackageIndex::new(f.db.clone()))
            .blobs(PackageBlobStore::new(f.db.clone()))
            .cache(cache.path())
            .builder_keys([key.signing_key().verifying_key()])
            .build()?;
        let library = catalog.verified_library("jobs", version).await?;
        Ok(std::fs::read(library.path()).unwrap())
    }

    fn built_row(library: &[u8]) -> BuiltRow {
        BuiltRow {
            compiled: UniversalBinary::new(library.to_vec()),
            metadata: None,
            document: Some(("{}".to_string(), 1)),
            plugin_interface: Some(1),
        }
    }

    fn refused_code(error: &RegistryError) -> &'static str {
        match error {
            RegistryError::AuthorRefused { code, .. } => code,
            e => panic!("not a refusal of the author: {e}"),
        }
    }

    /// A finished build has the signature of the builder key of this tenant, and
    /// a key of a different tenant does not count for it.
    #[tokio::test]
    async fn a_build_is_signed_and_active() {
        let (f, key) = fixture(true).await;
        let author = generate_signing_keypair();
        f.trust(&author).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", Some(&author))).await;
        assert_eq!(active(&f).await, None);
        f.registry
            .mark_build_success(id, b"library".to_vec())
            .await
            .unwrap();
        assert_eq!(active(&f).await.as_deref(), Some("1.0.0"));
        assert_eq!(library(&f, "1.0.0", &key).await.unwrap(), b"library");
        let other = library(&f, "1.0.0", &BuilderKey::generate()).await;
        assert!(
            matches!(other, Err(CatalogError::SignatureInvalid { .. })),
            "{other:?}"
        );
    }

    /// A registry that requires signatures stores no build without a builder key.
    #[tokio::test]
    async fn no_builder_key_stores_no_build_when_signatures_are_required() {
        let f = Fixture::new(true).await;
        let author = generate_signing_keypair();
        f.trust(&author).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", Some(&author))).await;
        let error = f.registry.mark_build_success(id, b"library".to_vec()).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("no builder key"), "{error}");
        assert_eq!(active(&f).await, None);
        assert!(entry(&f, "1.0.0").await.builds.is_empty());
    }

    /// The row, its document, the build and the active version change together.
    /// When one write fails, the version in service stays.
    #[tokio::test]
    async fn a_store_that_fails_changes_nothing() {
        let (f, key) = fixture(false).await;
        let first = claimed(&f, source_package("jobs", "1.0.0", "", None)).await;
        f.registry
            .mark_build_success(first, b"one".to_vec())
            .await
            .unwrap();
        let second = claimed(&f, source_package("jobs", "1.1.0", "", None)).await;
        for (table, change) in [
            ("workflow_packages", "OF compiled_data"),
            ("catalog_versions", "OF entry"),
            ("catalog_versions", "OF active"),
        ] {
            let sql: &'static str = format!(
                "CREATE TRIGGER stop BEFORE UPDATE {change} ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'stopped by the test'); END;"
            )
            .leak();
            f.sql(sql).await;
            let error = f.registry.mark_build_success(second, b"two".to_vec()).await;
            let error = error.unwrap_err().to_string();
            assert!(error.contains("stopped by the test"), "{error}");
            f.sql("DROP TRIGGER stop;").await;
            assert_eq!(active(&f).await.as_deref(), Some("1.0.0"), "{change}");
            assert!(entry(&f, "1.1.0").await.builds.is_empty(), "{change}");
            let status = f.registry.build_status(second).await.unwrap();
            assert_eq!(status.as_deref(), Some("building"), "{change}");
            let status = f.registry.build_status(first).await.unwrap();
            assert_eq!(status.as_deref(), Some("success"), "{change}");
        }
        f.registry
            .mark_build_success(second, b"two".to_vec())
            .await
            .unwrap();
        assert_eq!(active(&f).await.as_deref(), Some("1.1.0"));
        assert_eq!(library(&f, "1.1.0", &key).await.unwrap(), b"two");
    }

    /// A compiler that stops after it stored the bytes leaves no build. The queue
    /// gives the package to a compiler again.
    #[tokio::test]
    async fn a_compiler_that_stops_during_the_store_leaves_the_claim() {
        let (f, key) = fixture(false).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", None)).await;
        *f.after_put.lock() = AfterPut::Stop;
        let store = f.registry.mark_build_success(id, b"library".to_vec());
        tokio::time::timeout(Duration::from_secs(3), store)
            .await
            .expect_err("the store stops");
        *f.after_put.lock() = AfterPut::Nothing;
        assert!(entry(&f, "1.0.0").await.builds.is_empty());
        assert_eq!(active(&f).await, None);

        assert!(f.registry.claim_next_build().await.unwrap().is_none());
        f.sql("UPDATE workflow_packages SET build_claimed_at = '2020-01-01T00:00:00+00:00';")
            .await;
        let swept = f.registry.sweep_stale_builds(Duration::from_secs(60)).await;
        assert_eq!(swept.unwrap(), 1);
        let claim = f.registry.claim_next_build().await.unwrap().unwrap();
        assert_eq!(claim.id, id);
        f.registry
            .mark_build_success(id, b"library".to_vec())
            .await
            .unwrap();
        assert_eq!(library(&f, "1.0.0", &key).await.unwrap(), b"library");
    }

    /// A revoke after the first check and before the transaction: no build, and
    /// the version does not go into service.
    #[tokio::test]
    async fn a_revoke_during_the_build_ends_in_no_active_version() {
        for required in [true, false] {
            let (f, _) = fixture(required).await;
            let author = generate_signing_keypair();
            let trusted = f.trust(&author).await;
            let archive = source_package("jobs", "1.0.0", "", Some(&author));
            let id = claimed(&f, archive).await;
            f.registry.check_package_author(id).await.unwrap();
            *f.after_put.lock() = AfterPut::Revoke(f.org, trusted);
            let error = f.registry.mark_build_success(id, b"library".to_vec()).await;
            assert_eq!(refused_code(&error.unwrap_err()), "signer_revoked");
            assert_eq!(active(&f).await, None);
            assert!(entry(&f, "1.0.0").await.builds.is_empty());
            let status = f.registry.build_status(id).await.unwrap();
            assert_eq!(status.as_deref(), Some("building"));
        }
    }

    /// The build of a version again, for the same platform and ABI version, takes
    /// the place of the first build. Its bytes are different.
    #[tokio::test]
    async fn a_second_build_replaces_the_first() {
        let (f, key) = fixture(false).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", None)).await;
        for bytes in [b"one", b"two"] {
            f.registry
                .mark_build_success(id, bytes.to_vec())
                .await
                .unwrap();
            assert_eq!(entry(&f, "1.0.0").await.builds.len(), 1);
            assert_eq!(library(&f, "1.0.0", &key).await.unwrap(), bytes);
            assert_eq!(active(&f).await.as_deref(), Some("1.0.0"));
            // Out of service until the new build ends.
            assert!(f.registry.request_recompile(id).await.unwrap());
            assert_eq!(active(&f).await, None);
            f.registry.claim_next_build().await.unwrap().unwrap();
        }
    }

    /// Two compilers end the same build. One wins, and the entry has its library.
    #[tokio::test]
    async fn two_compilers_that_end_one_build_store_one_library() {
        let (f, key) = fixture(false).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", None)).await;
        let (one, two) = tokio::join!(
            f.registry.mark_build_success(id, b"one".to_vec()),
            f.registry.mark_build_success(id, b"two".to_vec()),
        );
        let (won, lost) = match (one, two) {
            (Ok(()), Err(lost)) => (b"one", lost),
            (Err(lost), Ok(())) => (b"two", lost),
            both => panic!("not one winner: {both:?}"),
        };
        assert!(lost.to_string().contains("stale build claim"), "{lost}");
        assert_eq!(entry(&f, "1.0.0").await.builds.len(), 1);
        assert_eq!(library(&f, "1.0.0", &key).await.unwrap(), won);
    }

    /// A version has one build for each target. A rebuild of one target keeps the
    /// others. A rebuild for a new plugin interface keeps none.
    #[tokio::test]
    async fn two_targets_have_two_builds() {
        let (f, key) = fixture(false).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", None)).await;
        f.registry
            .mark_build_success(id, b"here".to_vec())
            .await
            .unwrap();
        let other = "riscv64gc-unknown-linux-gnu";
        let artifact = |library: &[u8]| NewPackageArtifact {
            id: UniversalUuid::new_v4(),
            package_name: "jobs".to_string(),
            version: "1.0.0".to_string(),
            tenant_id: None,
            target_triple: "riscv64-linux".to_string(),
            content_hash: crate::crypto::compute_package_hash(library),
            compiled_data: UniversalBinary::new(library.to_vec()),
            created_at: UniversalTimestamp::now(),
        };
        for library in [b"there 1", b"there 2"] {
            let store = StoreBuild::Target(artifact(library));
            assert!(f.registry.store_build(id, other, store).await.unwrap());
            let entry = entry(&f, "1.0.0").await;
            assert_eq!(entry.builds.len(), 2);
            let build = entry.build(other, fidius_core::descriptor::ABI_VERSION);
            assert_eq!(
                build.unwrap().library.digest,
                fidius_catalog::Digest::of(library)
            );
        }
        assert_eq!(library(&f, "1.0.0", &key).await.unwrap(), b"here");

        let store = StoreBuild::Replace(built_row(b"new interface"));
        assert!(f.registry.store_build(id, PLATFORM, store).await.unwrap());
        let builds = entry(&f, "1.0.0").await.builds;
        assert_eq!(builds.len(), 1);
        assert_eq!(library(&f, "1.0.0", &key).await.unwrap(), b"new interface");
        assert_eq!(active(&f).await.as_deref(), Some("1.0.0"));

        // The version is not in service: neither form writes anything.
        f.registry.request_recompile(id).await.unwrap();
        for store in [
            StoreBuild::Replace(built_row(b"late")),
            StoreBuild::Target(artifact(b"late")),
        ] {
            assert!(!f.registry.store_build(id, PLATFORM, store).await.unwrap());
            assert_eq!(entry(&f, "1.0.0").await.builds, builds);
        }
    }

    /// A package with no library has an entry, no build, and an active version.
    #[tokio::test]
    async fn a_package_with_no_library_is_active_with_no_build() {
        let (f, _) = fixture(false).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", None)).await;
        f.registry.mark_build_success(id, Vec::new()).await.unwrap();
        assert_eq!(active(&f).await.as_deref(), Some("1.0.0"));
        assert!(entry(&f, "1.0.0").await.builds.is_empty());
    }

    /// The active version of the catalog is the version in service after each
    /// change of it.
    #[tokio::test]
    async fn the_catalog_has_the_version_in_service() {
        let (f, _) = fixture(false).await;
        let mut ids = Vec::new();
        for version in ["1.0.0", "1.1.0"] {
            let id = claimed(&f, source_package("jobs", version, "", None)).await;
            f.registry
                .mark_build_success(id, b"x".to_vec())
                .await
                .unwrap();
            assert_eq!(active(&f).await.as_deref(), Some(version));
            ids.push(id);
        }
        let back = f.registry.activate_package_version("jobs", "1.0.0").await;
        assert_eq!(back.unwrap(), ids[0]);
        assert_eq!(active(&f).await.as_deref(), Some("1.0.0"));

        f.registry
            .activate_package_version("jobs", "1.1.0")
            .await
            .unwrap();
        let returned = f
            .registry
            .return_to_package_version(ids[1], ids[0], "the load failed")
            .await;
        assert!(returned.unwrap());
        assert_eq!(active(&f).await.as_deref(), Some("1.0.0"));

        assert!(f.registry.refuse_package(ids[0], "no pool").await.unwrap());
        assert_eq!(active(&f).await, None);
    }

    /// The source comes only after the check of the author.
    #[tokio::test]
    async fn a_source_needs_an_author_with_trust() {
        let (f, _) = fixture(true).await;
        let author = generate_signing_keypair();
        let trusted = f.trust(&author).await;
        let archive = source_package("jobs", "1.0.0", "// the code\n", Some(&author));
        let id = claimed(&f, archive).await;
        let work = tempfile::tempdir().unwrap();
        let source = f.registry.fetch_source(id, work.path()).await.unwrap();
        assert_eq!(source.metadata.package_name, "jobs");
        let code = std::fs::read_to_string(source.dir.join("src/lib.rs")).unwrap();
        assert_eq!(code, "// the code\n");

        f.keys.revoke_trusted_key(f.org, trusted).await.unwrap();
        let work = tempfile::tempdir().unwrap();
        let error = f.registry.fetch_source(id, work.path()).await.unwrap_err();
        assert_eq!(refused_code(&error), "signer_revoked");
        assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
    }

    /// The bytes in the store are not the ones of the entry: no folder.
    #[tokio::test]
    async fn a_source_with_changed_files_is_refused() {
        let (f, _) = fixture(false).await;
        let id = claimed(&f, source_package("jobs", "1.0.0", "", None)).await;
        // A writer of the database gives the entry an archive with other files.
        let other = bytes::Bytes::from(source_package("jobs", "1.0.0", "// changed", None));
        let blob = fidius_catalog::BlobRef::of(&other);
        let store = PackageBlobStore::new(f.db.clone());
        fidius_catalog::BlobStore::put(&store, &blob.digest, other)
            .await
            .unwrap();
        let version = entry(&f, "1.0.0").await.id;
        let conn = f.db.get_sqlite_connection().await.unwrap();
        conn.interact(move |conn| conn.set_archive(&version, blob))
            .await
            .unwrap()
            .unwrap();
        let work = tempfile::tempdir().unwrap();
        let error = f.registry.fetch_source(id, work.path()).await.unwrap_err();
        assert!(error.to_string().contains("digest"), "{error}");
        assert!(!work.path().join("jobs-1.0.0").exists());
    }
}
