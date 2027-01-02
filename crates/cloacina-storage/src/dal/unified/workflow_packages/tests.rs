/*
 *  Copyright 2025-2026 Colliery Software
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

//! The unit tests of `workflow_packages`.

use super::*;
#[cfg(feature = "sqlite")]
use crate::registry::package_metadata::{PackageMetadata, TaskMetadata};

#[cfg(feature = "sqlite")]
async fn unique_dal() -> DAL {
    let db = crate::database::test_database().await;
    DAL::new(db)
}

#[cfg(feature = "sqlite")]
impl WorkflowPackagesDAL<'_> {
    /// Writes the library of a version for one target, as the registry does
    /// after a per-target build.
    async fn insert_artifact(
        &self,
        package_name: &str,
        version: &str,
        target_triple: &str,
        content_hash: &str,
        compiled_data: Vec<u8>,
    ) {
        use crate::database::schema::unified::package_artifacts;
        use crate::database::universal_types::{
            UniversalBinary, UniversalTimestamp, UniversalUuid,
        };
        let row = crate::dal::unified::models::NewPackageArtifact {
            id: UniversalUuid::new_v4(),
            package_name: package_name.to_string(),
            version: version.to_string(),
            tenant_id: None,
            target_triple: target_triple.to_string(),
            content_hash: content_hash.to_string(),
            compiled_data: UniversalBinary::new(compiled_data),
            created_at: UniversalTimestamp::now(),
        };
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(package_artifacts::table)
                .values(&row)
                .execute(conn)
        })
        .unwrap();
    }
}

#[cfg(feature = "sqlite")]
fn sample_metadata(name: &str, version: &str) -> PackageMetadata {
    PackageMetadata {
        package_name: name.to_string(),
        workflow_name: name.to_string(),
        version: version.to_string(),
        description: Some("A test package".to_string()),
        author: Some("test-author".to_string()),
        tasks: vec![TaskMetadata {
            index: 0,
            local_id: "task1".to_string(),
            namespaced_id_template: "{tenant}.{package}.{workflow}.task1".to_string(),
            dependencies: vec![],
            description: "test task".to_string(),
            source_location: "test.rs:1".to_string(),
            doc_what: None,
            doc_why: None,
        }],
        graph_data: None,
        architecture: "x86_64".to_string(),
        symbols: vec![],
        workflow_triggers: vec![],
        workflow_reactor_subscriptions: vec![],
        declared_params: vec![],
        declared_surfaces: vec![],
        task_docs: Default::default(),
        python_platforms: None,
        source: None,
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_store_and_get_package_metadata() {
    let dal = unique_dal().await;
    let registry_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("my-package", "1.0.0");

    let pkg_id = dal
        .workflow_packages()
        .store_package_metadata(
            &registry_id,
            &meta,
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();

    assert_ne!(pkg_id, Uuid::nil());

    // Retrieve by name and version
    let result = dal
        .workflow_packages()
        .get_package_metadata("my-package", "1.0.0")
        .await
        .unwrap();
    assert!(result.is_some());
    let (reg_id, retrieved_meta) = result.unwrap();
    assert_eq!(reg_id, registry_id);
    assert_eq!(retrieved_meta.package_name, "my-package");
    assert_eq!(retrieved_meta.version, "1.0.0");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_package_metadata_not_found() {
    let dal = unique_dal().await;

    let result = dal
        .workflow_packages()
        .get_package_metadata("nonexistent", "0.0.0")
        .await
        .unwrap();
    assert!(result.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_package_metadata_by_id() {
    let dal = unique_dal().await;
    let registry_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("id-lookup", "2.0.0");

    let pkg_id = dal
        .workflow_packages()
        .store_package_metadata(
            &registry_id,
            &meta,
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();

    let result = dal
        .workflow_packages()
        .get_package_metadata_by_id(pkg_id)
        .await
        .unwrap();
    assert!(result.is_some());
    let (_, retrieved_meta) = result.unwrap();
    assert_eq!(retrieved_meta.package_name, "id-lookup");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_package_metadata_by_id_not_found() {
    let dal = unique_dal().await;

    let result = dal
        .workflow_packages()
        .get_package_metadata_by_id(Uuid::new_v4())
        .await
        .unwrap();
    assert!(result.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_list_all_packages() {
    let dal = unique_dal().await;
    let registry_id = Uuid::new_v4().to_string();

    // Initially empty
    let list = dal.workflow_packages().list_all_packages().await.unwrap();
    assert!(list.is_empty());

    // Store two packages
    let meta1 = sample_metadata("pkg-a", "1.0.0");
    let meta2 = sample_metadata("pkg-b", "1.0.0");
    dal.workflow_packages()
        .store_package_metadata(
            &registry_id,
            &meta1,
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();
    dal.workflow_packages()
        .store_package_metadata(
            &registry_id,
            &meta2,
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();

    let list = dal.workflow_packages().list_all_packages().await.unwrap();
    assert_eq!(list.len(), 2);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete_package_metadata() {
    let dal = unique_dal().await;
    let registry_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("to-delete", "1.0.0");

    dal.workflow_packages()
        .store_package_metadata(
            &registry_id,
            &meta,
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();

    // Confirm it exists
    let result = dal
        .workflow_packages()
        .get_package_metadata("to-delete", "1.0.0")
        .await
        .unwrap();
    assert!(result.is_some());

    // Delete it
    dal.workflow_packages()
        .delete_package_metadata("to-delete", "1.0.0")
        .await
        .unwrap();

    // Confirm it is gone
    let result = dal
        .workflow_packages()
        .get_package_metadata("to-delete", "1.0.0")
        .await
        .unwrap();
    assert!(result.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete_package_metadata_by_id() {
    let dal = unique_dal().await;
    let registry_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("delete-by-id", "1.0.0");

    let pkg_id = dal
        .workflow_packages()
        .store_package_metadata(
            &registry_id,
            &meta,
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();

    // Delete by ID
    dal.workflow_packages()
        .delete_package_metadata_by_id(pkg_id)
        .await
        .unwrap();

    // Confirm it is gone
    let result = dal
        .workflow_packages()
        .get_package_metadata_by_id(pkg_id)
        .await
        .unwrap();
    assert!(result.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete_nonexistent_does_not_error() {
    let dal = unique_dal().await;

    // Deleting something that does not exist should succeed
    dal.workflow_packages()
        .delete_package_metadata("nonexistent", "0.0.0")
        .await
        .unwrap();

    dal.workflow_packages()
        .delete_package_metadata_by_id(Uuid::new_v4())
        .await
        .unwrap();
}
// ────────────────────────────────────────────────────────────────────
// CLOACINA-T-1018: version pins and the per-target lookup.
// ────────────────────────────────────────────────────────────────────

/// Test helper: store a row and set its build state with plain updates.
#[cfg(feature = "sqlite")]
async fn store_built(dal: &DAL, name: &str, version: &str, hash: &str, compiled: Vec<u8>) -> Uuid {
    use crate::database::universal_types::UniversalBinary;
    let id = dal
        .workflow_packages()
        .store_package_metadata(
            &Uuid::new_v4().to_string(),
            &sample_metadata(name, version),
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();
    let (pid, hash) = (UniversalUuid(id), hash.to_string());
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
            .set((
                workflow_packages::build_status.eq("success"),
                workflow_packages::content_hash.eq(hash),
                workflow_packages::compiled_data.eq(Some(UniversalBinary::new(compiled))),
            ))
            .execute(conn)
    })
    .unwrap();
    id
}

#[cfg(feature = "sqlite")]
async fn set_superseded(dal: &DAL, id: Uuid, superseded: bool) {
    let pid = UniversalUuid(id);
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
            .set(workflow_packages::superseded.eq(UniversalBool(superseded)))
            .execute(conn)
    })
    .unwrap();
}

#[test]
fn test_python_platforms_of_metadata() {
    assert_eq!(python_platforms_of_metadata("{}"), None);
    assert_eq!(
        python_platforms_of_metadata(r#"{"python_platforms":null}"#),
        None
    );
    assert_eq!(
        python_platforms_of_metadata(r#"{"python_platforms":[]}"#),
        None
    );
    assert_eq!(python_platforms_of_metadata("not json"), None);
    assert_eq!(
        python_platforms_of_metadata(r#"{"python_platforms":["aarch64-linux","x86_64-linux"]}"#),
        Some(vec![
            "aarch64-linux".to_string(),
            "x86_64-linux".to_string()
        ])
    );
}

/// CLOACINA-T-1048: dispatch gets the platforms of a Python package with
/// native vendored dependencies, and "any" for one without, and for a
/// Rust package.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_dispatch_package_carries_python_platforms() {
    use crate::database::universal_types::UniversalBinary;
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();

    async fn store(dal: &DAL, name: &str, platforms: Option<Vec<String>>, compiled: Vec<u8>) {
        let mut meta = sample_metadata(name, "1.0.0");
        meta.python_platforms = platforms;
        let id = dal
            .workflow_packages()
            .store_package_metadata(
                &Uuid::new_v4().to_string(),
                &meta,
                crate::models::workflow_packages::StorageType::Database,
                None,
            )
            .await
            .unwrap();
        let (pid, hash) = (UniversalUuid(id), format!("hash-{name}"));
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
                .set((
                    workflow_packages::build_status.eq("success"),
                    workflow_packages::content_hash.eq(hash),
                    workflow_packages::compiled_data.eq(Some(UniversalBinary::new(compiled))),
                ))
                .execute(conn)
        })
        .unwrap();
    }

    let linux = vec!["aarch64-linux".to_string(), "x86_64-linux".to_string()];
    store(&dal, "py-native", Some(linux.clone()), Vec::new()).await;
    store(&dal, "py-pure", None, Vec::new()).await;
    store(&dal, "rust-pkg", Some(linux.clone()), vec![1, 2, 3]).await;

    let native = wp
        .get_active_dispatch("py-native", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(native.language, "python");
    assert_eq!(native.python_platforms, Some(linux));

    let pure = wp
        .get_active_dispatch("py-pure", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pure.python_platforms, None);

    let rust = wp
        .get_active_dispatch("rust-pkg", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rust.language, "rust");
    assert_eq!(rust.python_platforms, None);
}

/// CLOACINA-T-1073: the store keeps one vendored set per platform for a
/// Python package version. A write replaces all the sets. No read gives a
/// set as the library of a platform.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_python_vendor_artifacts_are_stored_per_platform() {
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let set = |p: &str, b: &[u8]| (p.to_string(), format!("digest-{p}"), b.to_vec());

    wp.replace_python_vendor_artifacts(
        "etl",
        "1.0.0",
        vec![set("x86_64-linux", b"x86"), set("aarch64-linux", b"arm")],
    )
    .await
    .unwrap();
    wp.replace_python_vendor_artifacts("etl", "2.0.0", vec![set("x86_64-linux", b"v2")])
        .await
        .unwrap();

    assert_eq!(
        wp.python_vendor_platforms("etl", "1.0.0").await.unwrap(),
        vec!["aarch64-linux".to_string(), "x86_64-linux".to_string()]
    );
    assert_eq!(
        wp.get_python_vendor_artifact("etl", "1.0.0", "aarch64-linux")
            .await
            .unwrap(),
        Some(b"arm".to_vec())
    );
    // Version is part of the key.
    assert_eq!(
        wp.get_python_vendor_artifact("etl", "2.0.0", "x86_64-linux")
            .await
            .unwrap(),
        Some(b"v2".to_vec())
    );
    // A platform with no set gets none: another platform's set never serves.
    assert_eq!(
        wp.get_python_vendor_artifact("etl", "2.0.0", "aarch64-linux")
            .await
            .unwrap(),
        None
    );
    // The row is not the library of the platform: the reconciler and
    // dispatch ask by the bare triple.
    assert_eq!(
        wp.get_artifact_data_for_target("etl", "1.0.0", "x86_64-linux")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        wp.get_artifact_digest_for_target("etl", "1.0.0", "x86_64-linux")
            .await
            .unwrap(),
        None
    );

    // A library row of the same version is left alone by a replace.
    wp.insert_artifact("etl", "1.0.0", "x86_64-linux", "lib", b"lib".to_vec())
        .await;
    wp.replace_python_vendor_artifacts("etl", "1.0.0", vec![set("x86_64-linux", b"new")])
        .await
        .unwrap();
    assert_eq!(
        wp.python_vendor_platforms("etl", "1.0.0").await.unwrap(),
        vec!["x86_64-linux".to_string()]
    );
    assert_eq!(
        wp.get_python_vendor_artifact("etl", "1.0.0", "x86_64-linux")
            .await
            .unwrap(),
        Some(b"new".to_vec())
    );
    assert_eq!(
        wp.get_artifact_data_for_target("etl", "1.0.0", "x86_64-linux")
            .await
            .unwrap(),
        Some(b"lib".to_vec())
    );

    // A build with nothing to vendor removes the sets.
    wp.replace_python_vendor_artifacts("etl", "1.0.0", Vec::new())
        .await
        .unwrap();
    assert!(
        wp.python_vendor_platforms("etl", "1.0.0")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        wp.python_vendor_platforms("etl", "2.0.0")
            .await
            .unwrap()
            .len(),
        1
    );
}

/// CLOACINA-T-1073: the compiler records where a vendored set with
/// compiled code runs, and dispatch reads it.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_python_vendor_set_python_platforms_reaches_dispatch() {
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let id = wp
        .store_package_metadata(
            &Uuid::new_v4().to_string(),
            &sample_metadata("py-lock", "1.0.0"),
            crate::models::workflow_packages::StorageType::Database,
            None,
        )
        .await
        .unwrap();
    let pid = UniversalUuid(id);
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
            .set((
                workflow_packages::build_status.eq("success"),
                workflow_packages::content_hash.eq("hash-py-lock"),
            ))
            .execute(conn)
    })
    .unwrap();

    let linux = vec!["aarch64-linux".to_string(), "x86_64-linux".to_string()];
    wp.set_python_platforms(id, Some(linux.clone()))
        .await
        .unwrap();
    let got = wp
        .get_active_dispatch("py-lock", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.python_platforms, Some(linux));

    wp.set_python_platforms(id, None).await.unwrap();
    let got = wp
        .get_active_dispatch("py-lock", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.python_platforms, None);

    // A row that is gone is not an error.
    wp.set_python_platforms(Uuid::new_v4(), None).await.unwrap();
}

/// CLOACINA-T-1081: dispatch reads the declared secrets of the version
/// from its stored metadata document; no document reads as `None`.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_declared_secrets_reach_dispatch() {
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let id = store_built(&dal, "declares", "1.0.0", "digest-d", vec![1]).await;
    assert_eq!(
        wp.get_active_dispatch("declares", None)
            .await
            .unwrap()
            .unwrap()
            .declared_secrets,
        None
    );

    let pid = UniversalUuid(id);
    let document = serde_json::json!({
        "format_version": 1,
        "declared_secrets": ["warehouse", "api"],
    })
    .to_string();
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
            .set(workflow_packages::metadata_document.eq(Some(document)))
            .execute(conn)
    })
    .unwrap();
    assert_eq!(
        wp.get_active_dispatch("declares", None)
            .await
            .unwrap()
            .unwrap()
            .declared_secrets,
        Some(vec!["warehouse".to_string(), "api".to_string()])
    );

    assert_eq!(declared_secrets_of_document("{}"), Some(Vec::new()));
    assert_eq!(declared_secrets_of_document("not json"), None);
}

/// CLOACINA-T-1878: the poll triggers of a package come from its metadata
/// document. A cron trigger, a superseded version and a package with no document
/// give none.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn the_poll_triggers_come_from_the_active_versions() {
    let dal = unique_dal().await;
    let watch = serde_json::json!({"name": "watch"});
    let nightly = serde_json::json!({"name": "nightly", "cron_expression": "0 0 * * *"});
    for (name, triggers, superseded) in [
        ("polls", Some(vec![&watch, &nightly]), false),
        ("crons", Some(vec![&nightly]), false),
        ("old", Some(vec![&watch]), true),
        ("plain", None, false),
    ] {
        let id = store_built(&dal, name, "1.0.0", name, vec![1]).await;
        set_superseded(&dal, id, superseded).await;
        let document = triggers.map(|t| serde_json::json!({"triggers": t}).to_string());
        let id = UniversalUuid(id);
        crate::interact_on_backend!(dal, |conn| {
            diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(id)))
                .set(workflow_packages::metadata_document.eq(document))
                .execute(conn)
        })
        .unwrap();
    }
    let polls = dal.workflow_packages().poll_triggers_by_package().await;
    let expected = vec![("polls".to_string(), vec!["watch".to_string()])];
    assert_eq!(polls.unwrap(), expected);
}

/// CLOACINA-T-1878: a read of a build for dispatch asks for the length of the
/// library, and not for its bytes.
#[cfg(feature = "sqlite")]
#[test]
fn a_read_for_dispatch_does_not_ask_for_the_library() {
    let query = workflow_packages::table.select(DispatchRow::as_select());
    let sql = diesel::debug_query::<diesel::sqlite::Sqlite, _>(&query).to_string();
    assert_eq!(sql.matches("compiled_data").count(), 1, "{sql}");
    assert!(sql.contains("LENGTH(compiled_data)"), "{sql}");
}

/// CLOACINA-T-1201: the target of the primary build is the document's
/// `target_triple`; a document with none, or no JSON, records none.
#[test]
fn the_target_of_a_document_is_its_target_triple() {
    assert_eq!(
        target_triple_of_document(r#"{"target_triple":"aarch64-linux"}"#).as_deref(),
        Some("aarch64-linux")
    );
    assert_eq!(target_triple_of_document(r#"{"target_triple":""}"#), None);
    assert_eq!(target_triple_of_document("{}"), None);
    assert_eq!(target_triple_of_document("not json"), None);
}

/// CLOACINA-T-1254: a build that a digest read finds carries its target.
/// For the primary build, it is the target of the document, or of the
/// server when the document records none. For a per-target build, it is
/// the target of the artifact. Empty bytes have no target.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_build_by_digest_carries_its_target() {
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let id = store_built(&dal, "targets", "1.0.0", "digest-primary", vec![7]).await;

    let build = wp
        .get_build_by_content_hash("digest-primary")
        .await
        .unwrap()
        .expect("the primary build");
    assert_eq!(build.data, vec![7]);
    assert_eq!(
        build.target_triple,
        Some(cloacina_fleet_protocol::host_target_triple())
    );

    let pid = UniversalUuid(id);
    let document = serde_json::json!({ "target_triple": "riscv64-linux" }).to_string();
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
            .set(workflow_packages::metadata_document.eq(Some(document)))
            .execute(conn)
    })
    .unwrap();
    let build = wp
        .get_build_by_content_hash("digest-primary")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(build.target_triple.as_deref(), Some("riscv64-linux"));

    wp.insert_artifact("targets", "1.0.0", "s390x-linux", "digest-s390x", vec![8])
        .await;
    let build = wp
        .get_build_by_content_hash("digest-s390x")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(build.data, vec![8]);
    assert_eq!(build.target_triple.as_deref(), Some("s390x-linux"));

    store_built(&dal, "python", "1.0.0", "digest-empty", vec![]).await;
    let build = wp
        .get_build_by_content_hash("digest-empty")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(build.target_triple, None);

    assert_eq!(wp.get_build_by_content_hash("unknown").await.unwrap(), None);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_execution_stays_on_the_version_it_started_with() {
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let v1 = store_built(&dal, "pinned", "1.0.0", "digest-v1", vec![1]).await;

    let running = UniversalUuid::new_v4();
    let first = wp
        .resolve_dispatch_for_execution(running, "pinned", None)
        .await
        .unwrap()
        .expect("an active version");
    assert_eq!(first.package_id, v1);
    assert_eq!(first.version, "1.0.0");
    assert_eq!(first.content_hash, "digest-v1");
    assert_eq!(first.language, "rust");

    // Version 2 becomes active while the execution runs.
    set_superseded(&dal, v1, true).await;
    let v2 = store_built(&dal, "pinned", "2.0.0", "digest-v2", vec![2]).await;
    let active = wp
        .get_active_dispatch("pinned", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active.package_id, v2);

    // The next task of the running execution still gets version 1.
    let later = wp
        .resolve_dispatch_for_execution(running, "pinned", None)
        .await
        .unwrap()
        .unwrap();
    let superseded = DispatchPackage {
        superseded: true,
        ..first
    };
    assert_eq!(later, superseded);
    // The artifact of the superseded version is still served by digest.
    assert_eq!(
        wp.get_compiled_data_by_content_hash("digest-v1")
            .await
            .unwrap(),
        Some(vec![1])
    );

    // An execution that starts now runs on version 2.
    let fresh = wp
        .resolve_dispatch_for_execution(UniversalUuid::new_v4(), "pinned", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.package_id, v2);
    assert_eq!(fresh.content_hash, "digest-v2");

    // Going back to version 1 does not move an execution pinned to 2.
    let on_v2 = UniversalUuid::new_v4();
    wp.resolve_dispatch_for_execution(on_v2, "pinned", None)
        .await
        .unwrap()
        .unwrap();
    set_superseded(&dal, v2, true).await;
    set_superseded(&dal, v1, false).await;
    let still = wp
        .resolve_dispatch_for_execution(on_v2, "pinned", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still.package_id, v2);
}

/// CLOACINA-T-1137: the dependencies of a task come from the task list of
/// the row in the call, also when another version is active.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_task_dependencies_in_version() {
    use cloacina_workflow::TaskNamespace;
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let v1 = store_built(&dal, "deps", "1.0.0", "digest-v1", vec![1]).await;

    // Version 1: `load` depends on `extract` (a local id) and on `clean`
    // (a template).
    let mut meta = sample_metadata("deps", "1.0.0");
    let task = |index, id: &str, deps: Vec<&str>| TaskMetadata {
        index,
        local_id: id.to_string(),
        namespaced_id_template: format!("{{tenant}}::deps::deps::{id}"),
        dependencies: deps.into_iter().map(str::to_string).collect(),
        description: String::new(),
        source_location: String::new(),
        doc_what: None,
        doc_why: None,
    };
    meta.tasks = vec![
        task(0, "extract", vec![]),
        task(1, "clean", vec![]),
        task(2, "load", vec!["extract", "{tenant}::deps::deps::clean"]),
    ];
    let (pid, json) = (UniversalUuid(v1), serde_json::to_string(&meta).unwrap());
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
            .set(workflow_packages::metadata.eq(json))
            .execute(conn)
    })
    .unwrap();

    // Version 2 is active, and its `load` (the sample task list) is not
    // the same.
    set_superseded(&dal, v1, true).await;
    let v2 = store_built(&dal, "deps", "2.0.0", "digest-v2", vec![2]).await;

    let load = TaskNamespace::new("acme", "deps", "deps", "load");
    assert_eq!(
        wp.task_dependencies_in_version(v1, &load).await.unwrap(),
        Some(vec![
            TaskNamespace::new("acme", "deps", "deps", "extract"),
            TaskNamespace::new("acme", "deps", "deps", "clean"),
        ])
    );
    let extract = TaskNamespace::new("acme", "deps", "deps", "extract");
    assert_eq!(
        wp.task_dependencies_in_version(v1, &extract).await.unwrap(),
        Some(vec![])
    );

    // A task the version does not have is an error.
    let err = wp
        .task_dependencies_in_version(v2, &load)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("version 2.0.0 of package `deps` has no task `load`"),
        "{err}"
    );

    // A row with no stored task list: the caller uses the loaded task.
    let mut empty = sample_metadata("deps", "2.0.0");
    empty.tasks = vec![];
    let (pid, json) = (UniversalUuid(v2), serde_json::to_string(&empty).unwrap());
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
            .set(workflow_packages::metadata.eq(json))
            .execute(conn)
    })
    .unwrap();
    assert_eq!(
        wp.task_dependencies_in_version(v2, &load).await.unwrap(),
        None
    );

    // A row that is gone is an error.
    assert!(
        wp.task_dependencies_in_version(Uuid::new_v4(), &load)
            .await
            .is_err()
    );
}

/// No pin and no active version: nothing to dispatch. A delete of the
/// pinned version gives an error, not a move to another version.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_pin_with_no_active_version_and_with_deleted_version() {
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let exec = UniversalUuid::new_v4();

    // Only a pending row: no active version, and no pin is written.
    wp.store_package_metadata(
        &Uuid::new_v4().to_string(),
        &sample_metadata("gone", "0.1.0"),
        crate::models::workflow_packages::StorageType::Database,
        None,
    )
    .await
    .unwrap();
    assert!(
        wp.resolve_dispatch_for_execution(exec, "gone", None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(wp.get_execution_pin(exec, "gone").await.unwrap().is_none());

    let v1 = store_built(&dal, "gone", "1.0.0", "digest-gone", Vec::new()).await;
    let pinned = wp
        .resolve_dispatch_for_execution(exec, "gone", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        pinned.language, "python",
        "an empty build is a Python package"
    );
    let pin = wp.get_execution_pin(exec, "gone").await.unwrap().unwrap();
    assert_eq!(pin.package_id.0, v1);
    assert_eq!(pin.version, "1.0.0");

    wp.delete_package_metadata_by_id(v1).await.unwrap();
    let _v2 = store_built(&dal, "gone", "2.0.0", "digest-gone-2", Vec::new()).await;
    let err = wp
        .resolve_dispatch_for_execution(exec, "gone", None)
        .await
        .expect_err("the execution must not move to version 2");
    assert!(
        format!("{err}").contains("pinned to version 1.0.0"),
        "{err}"
    );
}

/// CLOACINA-T-1098: when an unfinished execution has a pin on a version, a
/// delete of that version fails and removes nothing. After the execution
/// finishes, the delete removes the row and its `package_providers` rows.
/// It also removes its `package_artifacts` rows (library per target,
/// vendored Python sets). An agent fetch by any of its digests then finds
/// nothing.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete_is_refused_while_pinned_and_then_removes_artifacts() {
    use crate::database::schema::unified::workflow_executions;
    use crate::models::workflow_execution::NewWorkflowExecution;

    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let id = store_built(&dal, "t1098", "1.0.0", "digest-primary", vec![9]).await;
    wp.insert_artifact(
        "t1098",
        "1.0.0",
        "aarch64-unknown-linux-gnu",
        "digest-lib",
        vec![1],
    )
    .await;
    wp.replace_python_vendor_artifacts(
        "t1098",
        "1.0.0",
        vec![(
            "x86_64-linux".to_string(),
            "digest-vendor".to_string(),
            vec![2],
        )],
    )
    .await
    .unwrap();
    wp.upsert_provider(
        "t1098",
        "1.0.0",
        None,
        "prov",
        "0.1.0",
        "digest-provider",
        vec![3],
        "wasm",
        None,
    )
    .await
    .unwrap();

    // A running execution whose first task pinned this version.
    let exec = dal
        .workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: "t1098".into(),
            workflow_version: "1.0".into(),
            status: "Running".into(),
            context_id: None,
        })
        .await
        .unwrap()
        .id;
    let pinned = wp
        .resolve_dispatch_for_execution(exec, "t1098", None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pinned.package_id, id);

    let err = wp
        .delete_package_metadata("t1098", "1.0.0")
        .await
        .expect_err("a pinned version must not be deleted");
    match err {
        RegistryError::PackageInUse { active_count, .. } => assert_eq!(active_count, 1),
        other => panic!("expected PackageInUse, got {other:?}"),
    }
    // CLOACINA-T-1639: the reconciler keeps a version with such a run.
    let other = Uuid::new_v4();
    assert_eq!(
        wp.versions_with_open_runs(&[id, other]).await.unwrap(),
        std::collections::HashSet::from([id])
    );
    // The by-id path is refused the same way.
    assert!(matches!(
        wp.delete_package_metadata_by_id(id).await,
        Err(RegistryError::PackageInUse { .. })
    ));
    // Nothing was removed.
    assert!(wp.get_package_metadata_by_id(id).await.unwrap().is_some());
    assert_eq!(
        wp.get_artifact_triples_for_package("t1098", "1.0.0")
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        wp.get_providers_for_package("t1098", "1.0.0", None)
            .await
            .unwrap()
            .len(),
        1
    );

    // The execution finishes: the delete goes through.
    let done = exec;
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_executions::table.find(done))
            .set(workflow_executions::status.eq("Completed"))
            .execute(conn)
    })
    .unwrap();
    assert!(wp.versions_with_open_runs(&[id]).await.unwrap().is_empty());
    wp.delete_package_metadata_by_id(id).await.unwrap();

    assert!(wp.get_package_metadata_by_id(id).await.unwrap().is_none());
    assert!(
        wp.get_artifact_triples_for_package("t1098", "1.0.0")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        wp.get_providers_for_package("t1098", "1.0.0", None)
            .await
            .unwrap()
            .is_empty()
    );
    // An agent fetch by the digest of the deleted version finds nothing.
    for digest in ["digest-primary", "digest-lib", "digest-vendor"] {
        assert!(
            wp.get_compiled_data_by_content_hash(digest)
                .await
                .unwrap()
                .is_none(),
            "{digest} is still served"
        );
    }
    assert!(
        wp.get_python_vendor_artifact("t1098", "1.0.0", "x86_64-linux")
            .await
            .unwrap()
            .is_none()
    );
}

// CLOACINA-T-1130's Postgres race test (a pin cannot land between the
// in-use check and the delete) needs a live Postgres: it is in
// tests/integration/dal/workflow_packages.rs.

/// The per-target lookups are for one version: they never return the
/// artifact of another version of the same package and triple.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_artifact_digest_for_target_is_version_scoped() {
    let dal = unique_dal().await;
    let wp = dal.workflow_packages();
    let triple = "aarch64-unknown-linux-gnu";

    // Version 1 has builds for two triples, version 2 for one. The row of
    // version 1 is stored first, so a lookup with no version returned it.
    wp.insert_artifact("multi", "1.0.0", triple, "arm-v1", vec![1])
        .await;
    wp.insert_artifact(
        "multi",
        "1.0.0",
        "riscv64gc-unknown-linux-gnu",
        "rv-v1",
        vec![3],
    )
    .await;
    wp.insert_artifact("multi", "2.0.0", triple, "arm-v2", vec![2])
        .await;

    assert_eq!(
        wp.get_artifact_digest_for_target("multi", "2.0.0", triple)
            .await
            .unwrap()
            .as_deref(),
        Some("arm-v2")
    );
    assert_eq!(
        wp.get_artifact_digest_for_target("multi", "1.0.0", triple)
            .await
            .unwrap()
            .as_deref(),
        Some("arm-v1")
    );
    // A version with no build for the triple: none, not another version's.
    assert!(
        wp.get_artifact_digest_for_target("multi", "3.0.0", triple)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        wp.get_artifact_digest_for_target("multi", "2.0.0", "riscv64gc-unknown-linux-gnu")
            .await
            .unwrap()
            .is_none()
    );

    let mut v1 = wp
        .get_artifact_triples_for_package("multi", "1.0.0")
        .await
        .unwrap();
    v1.sort();
    assert_eq!(
        v1,
        vec![
            triple.to_string(),
            "riscv64gc-unknown-linux-gnu".to_string()
        ]
    );
    assert_eq!(
        wp.get_artifact_triples_for_package("multi", "2.0.0")
            .await
            .unwrap(),
        vec![triple.to_string()]
    );
}
