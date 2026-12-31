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

//! The unit tests of `database`.

use super::*;
use crate::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use crate::database::Database;
use crate::registry::loader::package_loader::{PackageMetadata, TaskMetadata};

#[cfg(feature = "sqlite")]
async fn create_test_registry() -> WorkflowRegistryImpl<UnifiedRegistryStorage> {
    let db = crate::database::test_database().await;
    let storage = UnifiedRegistryStorage::new(db.clone());
    WorkflowRegistryImpl::new(storage, db).unwrap()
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
            local_id: "my_task".to_string(),
            namespaced_id_template: "{tenant}.{package}.{workflow}.my_task".to_string(),
            dependencies: vec![],
            description: "a task".to_string(),
            source_location: "lib.rs:1".to_string(),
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

/// CLOACINA-T-0905 (more than one architecture): `get_compiled_data_for_target`
/// selects the artifact of exactly `(package, version, triple)`. A
/// simulated second architecture gets ITS bytes. A triple with no
/// artifact gets `None`, and the caller then uses the primary build. The
/// artifact of another VERSION never serves the load of this version.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_compiled_data_for_target_is_version_and_triple_scoped() {
    use crate::registry::traits::WorkflowRegistry as _;

    let db = crate::database::test_database().await;
    let storage = UnifiedRegistryStorage::new(db.clone());
    let registry = WorkflowRegistryImpl::new(storage, db.clone()).unwrap();

    // A success package whose PRIMARY build is the compiler host's arch.
    let registry_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("arch-pkg", "1.0.0");
    let pkg_id = registry
        .store_package_metadata(&registry_id, &meta)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();
    registry
        .mark_build_success(pkg_id, b"primary-arch-bytes".to_vec())
        .await
        .unwrap();

    // Simulated second arch: the per-target compiler stored ITS cdylib.
    let dal = crate::dal::DAL::new(db);
    dal.workflow_packages()
        .upsert_artifact(
            "arch-pkg",
            "1.0.0",
            None,
            "testarch-testos",
            "digest-testarch",
            b"testarch-bytes".to_vec(),
        )
        .await
        .unwrap();
    // A DIFFERENT VERSION's artifact for the same triple — must never leak
    // into 1.0.0's selection.
    dal.workflow_packages()
        .upsert_artifact(
            "arch-pkg",
            "2.0.0",
            None,
            "otherarch-testos",
            "digest-otherarch-v2",
            b"v2-otherarch-bytes".to_vec(),
        )
        .await
        .unwrap();

    // The simulated arch loads ITS OWN cdylib.
    let got = registry
        .get_compiled_data_for_target("arch-pkg", "1.0.0", "testarch-testos")
        .await
        .unwrap();
    assert_eq!(got.as_deref(), Some(b"testarch-bytes".as_slice()));

    // No artifact for this triple+version → None (caller falls back to the
    // primary build) — including when only ANOTHER version has that triple.
    assert!(
        registry
            .get_compiled_data_for_target("arch-pkg", "1.0.0", "missing-arch")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        registry
            .get_compiled_data_for_target("arch-pkg", "1.0.0", "otherarch-testos")
            .await
            .unwrap()
            .is_none()
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_store_and_get_package_metadata() {
    let registry = create_test_registry().await;
    let registry_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("reg-pkg", "1.0.0");

    let pkg_id = registry
        .store_package_metadata(&registry_id, &meta)
        .await
        .unwrap();
    assert_ne!(pkg_id, Uuid::nil());

    // Filtered reads require build_status = 'success'
    registry.claim_next_build().await.unwrap();
    registry
        .mark_build_success(pkg_id, Vec::new())
        .await
        .unwrap();

    let result = registry
        .get_package_metadata("reg-pkg", "1.0.0")
        .await
        .unwrap();
    assert!(result.is_some());
    let (reg_id, retrieved, _compiled) = result.unwrap();
    assert_eq!(reg_id, registry_id);
    assert_eq!(retrieved.package_name, "reg-pkg");
    assert_eq!(retrieved.version, "1.0.0");
}

/// CLOACINA-T-0754: a Python package has NO tasks at build time (no
/// cdylib). `persist_task_graph_db` writes its task list later. The
/// docstring parse of the compiler must stay after that rewrite.
/// `mark_build_success_with_docs` stores the raw docs map on the
/// metadata, and the task rewrite at load merges it again. The test
/// follows the real Python flow: upload (no tasks), build with docs, task
/// graph from the reconciler, docs on each task.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_python_task_docs_survive_load_time_task_rewrite() {
    use crate::registry::loader::package_loader::TaskDocs;

    let registry = create_test_registry().await;
    let registry_id = Uuid::new_v4().to_string();
    // Python-style row: no tasks at upload/build time.
    let mut meta = sample_metadata("py-docs-pkg", "1.0.0");
    meta.tasks = vec![];
    let pkg_id = registry
        .store_package_metadata(&registry_id, &meta)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();

    let mut docs = std::collections::HashMap::new();
    docs.insert(
        "prepare".to_string(),
        TaskDocs {
            what: Some("Stage the batch".to_string()),
            why: Some("Bad seeds fail the run".to_string()),
        },
    );
    registry
        .mark_build_success_with_docs(pkg_id, Vec::new(), docs, Vec::new(), Vec::new())
        .await
        .unwrap();

    // The reconciler writes the task graph at load (the step that previously
    // clobbered docs with None).
    registry
        .persist_task_graph_db(
            pkg_id,
            vec![
                ("prepare".to_string(), vec![]),
                ("undocumented".to_string(), vec!["prepare".to_string()]),
            ],
        )
        .await
        .unwrap();

    let (_, retrieved, _) = registry
        .get_package_metadata("py-docs-pkg", "1.0.0")
        .await
        .unwrap()
        .unwrap();
    let prepare = retrieved
        .tasks
        .iter()
        .find(|t| t.local_id == "prepare")
        .expect("prepare task persisted");
    assert_eq!(prepare.doc_what.as_deref(), Some("Stage the batch"));
    assert_eq!(prepare.doc_why.as_deref(), Some("Bad seeds fail the run"));
    let undoc = retrieved
        .tasks
        .iter()
        .find(|t| t.local_id == "undocumented")
        .unwrap();
    assert!(undoc.doc_what.is_none() && undoc.doc_why.is_none());
}

/// CLOACINA-T-1073: the flow of a compiler that vendors a Python package.
/// The build stores the sets, and the metadata of the row names where the
/// package runs. Both stay after the build-success write and the task
/// rewrite at load. A loader gets the set of its platform and no other.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_python_vendor_sets_survive_build_success_and_load() {
    use crate::registry::traits::WorkflowRegistry;

    let registry = create_test_registry().await;
    let mut meta = sample_metadata("py-lock-pkg", "1.0.0");
    meta.tasks = vec![];
    let pkg_id = registry
        .store_package_metadata(&Uuid::new_v4().to_string(), &meta)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();

    let linux = vec!["aarch64-linux".to_string(), "x86_64-linux".to_string()];
    registry
        .store_python_vendor(
            pkg_id,
            "py-lock-pkg",
            "1.0.0",
            vec![
                ("aarch64-linux".to_string(), b"arm-set".to_vec()),
                ("x86_64-linux".to_string(), b"x86-set".to_vec()),
            ],
            Some(linux.clone()),
        )
        .await
        .unwrap();
    registry
        .mark_build_success_with_docs(
            pkg_id,
            Vec::new(),
            std::collections::HashMap::new(),
            Vec::new(),
            Vec::new(),
        )
        .await
        .unwrap();
    registry
        .persist_task_graph_db(pkg_id, vec![("prepare".to_string(), vec![])])
        .await
        .unwrap();

    let (_, retrieved, _) = registry
        .get_package_metadata("py-lock-pkg", "1.0.0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retrieved.python_platforms, Some(linux.clone()));
    assert_eq!(
        registry
            .python_vendor_platforms("py-lock-pkg", "1.0.0")
            .await
            .unwrap(),
        linux
    );
    assert_eq!(
        registry
            .get_python_vendor("py-lock-pkg", "1.0.0", "x86_64-linux")
            .await
            .unwrap(),
        Some(b"x86-set".to_vec())
    );
    assert_eq!(
        registry
            .get_python_vendor("py-lock-pkg", "1.0.0", "aarch64-macos")
            .await
            .unwrap(),
        None
    );
    // The set is not the library of the platform.
    assert_eq!(
        registry
            .get_compiled_data_for_target("py-lock-pkg", "1.0.0", "x86_64-linux")
            .await
            .unwrap(),
        None
    );

    // A later build of the same version that vendors nothing leaves no set.
    registry
        .clear_python_vendor("py-lock-pkg", "1.0.0")
        .await
        .unwrap();
    assert_eq!(
        registry
            .get_python_vendor("py-lock-pkg", "1.0.0", "x86_64-linux")
            .await
            .unwrap(),
        None
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_workflow_pause_resume() {
    // CLOACINA-T-0749: pause/resume a workflow by name and observe the flag
    // through list_all_packages + is_workflow_paused (the execute gate's
    // source of truth).
    let registry = create_test_registry().await;
    let registry_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("pause-pkg", "1.0.0");
    let pkg_id = registry
        .store_package_metadata(&registry_id, &meta)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();
    registry
        .mark_build_success(pkg_id, Vec::new())
        .await
        .unwrap();

    // Not paused on registration.
    assert!(!registry.is_workflow_paused("pause-pkg").await.unwrap());
    assert!(
        registry
            .list_all_packages()
            .await
            .unwrap()
            .iter()
            .all(|w| !w.paused)
    );

    // Pause by name → flag set everywhere the gate / API read it.
    let affected = registry
        .set_workflow_paused("pause-pkg", true)
        .await
        .unwrap();
    assert_eq!(affected, Some(pkg_id));
    assert!(registry.is_workflow_paused("pause-pkg").await.unwrap());
    assert!(
        registry
            .list_all_packages()
            .await
            .unwrap()
            .iter()
            .any(|w| w.package_name == "pause-pkg" && w.paused)
    );

    // Resume clears it.
    registry
        .set_workflow_paused("pause-pkg", false)
        .await
        .unwrap();
    assert!(!registry.is_workflow_paused("pause-pkg").await.unwrap());

    // Unknown workflow: not paused, and set is a no-op returning None.
    assert!(!registry.is_workflow_paused("nope").await.unwrap());
    assert_eq!(
        registry.set_workflow_paused("nope", true).await.unwrap(),
        None
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_package_metadata_not_found() {
    let registry = create_test_registry().await;

    let result = registry
        .get_package_metadata("nonexistent", "0.0.0")
        .await
        .unwrap();
    assert!(result.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_list_all_packages() {
    let registry = create_test_registry().await;

    // Initially empty
    let list = registry.list_all_packages().await.unwrap();
    assert!(list.is_empty());

    // Store two packages and mark both as successfully built.
    let reg_id = Uuid::new_v4().to_string();
    let meta1 = sample_metadata("list-a", "1.0.0");
    let meta2 = sample_metadata("list-b", "2.0.0");
    let id1 = registry
        .store_package_metadata(&reg_id, &meta1)
        .await
        .unwrap();
    let id2 = registry
        .store_package_metadata(&reg_id, &meta2)
        .await
        .unwrap();
    for id in [id1, id2] {
        registry.claim_next_build().await.unwrap();
        registry.mark_build_success(id, Vec::new()).await.unwrap();
    }

    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 2);

    let names: Vec<&str> = list.iter().map(|w| w.package_name.as_str()).collect();
    assert!(names.contains(&"list-a"));
    assert!(names.contains(&"list-b"));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete_package_metadata() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("del-pkg", "1.0.0");

    let pkg_id = registry
        .store_package_metadata(&reg_id, &meta)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();
    registry
        .mark_build_success(pkg_id, Vec::new())
        .await
        .unwrap();

    // Confirm exists
    assert!(
        registry
            .get_package_metadata("del-pkg", "1.0.0")
            .await
            .unwrap()
            .is_some()
    );

    // Delete
    registry
        .delete_package_metadata("del-pkg", "1.0.0")
        .await
        .unwrap();

    // Confirm gone
    assert!(
        registry
            .get_package_metadata("del-pkg", "1.0.0")
            .await
            .unwrap()
            .is_none()
    );
}

/// CLOACINA-T-1122: the delete of a name and version in each build state.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn t1122_delete_version_rows_in_each_build_state() {
    let registry = create_test_registry().await;

    assert_eq!(
        registry.delete_version_rows("none", "1.0.0").await.unwrap(),
        PackageVersionDelete::NotFound
    );

    // Pending: removed.
    let pending = registry
        .store_package_metadata(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pend", "1.0.0"),
        )
        .await
        .unwrap();
    match registry.delete_version_rows("pend", "1.0.0").await.unwrap() {
        PackageVersionDelete::Removed { package_ids, .. } => {
            assert_eq!(package_ids, vec![pending])
        }
        other => panic!("pending: {other:?}"),
    }
    assert_eq!(
        registry.delete_version_rows("pend", "1.0.0").await.unwrap(),
        PackageVersionDelete::NotFound
    );

    // Building: refused, the row stays; failed: removed.
    let built = registry
        .store_package_metadata(
            &Uuid::new_v4().to_string(),
            &sample_metadata("bld", "1.0.0"),
        )
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap().expect("a claim");
    assert_eq!(
        registry.delete_version_rows("bld", "1.0.0").await.unwrap(),
        PackageVersionDelete::Building
    );
    registry.mark_build_failed(built, "boom").await.unwrap();
    assert!(matches!(
        registry.delete_version_rows("bld", "1.0.0").await.unwrap(),
        PackageVersionDelete::Removed { .. }
    ));
    assert!(
        registry
            .inspect_package_by_id(built)
            .await
            .unwrap()
            .is_none()
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_package_metadata_by_id() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("by-id-pkg", "3.0.0");

    let pkg_id = registry
        .store_package_metadata(&reg_id, &meta)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();
    registry
        .mark_build_success(pkg_id, Vec::new())
        .await
        .unwrap();

    let result = registry.get_package_metadata_by_id(pkg_id).await.unwrap();
    assert!(result.is_some());
    let (_, wf_meta, _compiled) = result.unwrap();
    assert_eq!(wf_meta.package_name, "by-id-pkg");
    assert_eq!(wf_meta.version, "3.0.0");
    assert!(wf_meta.tasks.contains(&"my_task".to_string()));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_get_package_metadata_by_id_not_found() {
    let registry = create_test_registry().await;

    let result = registry
        .get_package_metadata_by_id(Uuid::new_v4())
        .await
        .unwrap();
    assert!(result.is_none());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete_package_metadata_by_id() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("del-id-pkg", "1.0.0");

    let pkg_id = registry
        .store_package_metadata(&reg_id, &meta)
        .await
        .unwrap();

    registry
        .delete_package_metadata_by_id(pkg_id)
        .await
        .unwrap();

    assert!(
        registry
            .get_package_metadata_by_id(pkg_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_delete_nonexistent_does_not_error() {
    let registry = create_test_registry().await;

    registry
        .delete_package_metadata("nonexistent", "0.0.0")
        .await
        .unwrap();

    registry
        .delete_package_metadata_by_id(Uuid::new_v4())
        .await
        .unwrap();
}

// ========================================================================
// Package lifecycle tests (CLOACINA-T-0497)
// ========================================================================

/// Test helper: uploads a candidate and runs its build to `success`.
#[cfg(feature = "sqlite")]
async fn upload_and_build(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
    version: &str,
    hash: &str,
) -> Uuid {
    let id = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata(name, version),
            hash,
            None,
            None,
        )
        .await
        .unwrap();
    let claimed = registry.claim_next_build().await.unwrap().expect("claim");
    assert_eq!(claimed.id, id);
    registry.mark_build_success(id, Vec::new()).await.unwrap();
    id
}

/// Test helper: `(superseded, build_status)` of a row, read with no filter.
#[cfg(feature = "sqlite")]
async fn row_state(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
    id: Uuid,
) -> (bool, String) {
    let v = registry
        .list_package_versions(name)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.id == id)
        .expect("row exists");
    (v.superseded, v.build_status)
}

/// Test helper: `build_error` of a row, read with no filter.
#[cfg(feature = "sqlite")]
async fn build_error_of(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
    id: Uuid,
) -> Option<String> {
    registry
        .list_package_versions(name)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.id == id)
        .expect("row exists")
        .build_error
}

/// Test helper: `load_error` of a row, read with no filter.
#[cfg(feature = "sqlite")]
async fn load_error_of(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    name: &str,
    id: Uuid,
) -> Option<String> {
    registry
        .list_package_versions(name)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.id == id)
        .expect("row exists")
        .load
        .load_error
}

/// CLOACINA-T-1665: the stored state of the load, and the version that was in
/// service before a version that no server has loaded.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn the_load_state_tells_never_loaded_from_failed() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-l", "1", "hash-v1").await;
    let status = async |id: Uuid| {
        registry
            .load_states()
            .await
            .unwrap()
            .get(&id)
            .and_then(|state| state.status(true))
    };
    assert_eq!(status(id_v1).await, Some("waiting"));

    registry
        .record_package_load(id_v1, Some("no such secret"))
        .await
        .unwrap();
    assert_eq!(status(id_v1).await, Some("failed"));
    assert_eq!(
        registry.load_error_of_workflow("pkg-l").await.unwrap(),
        Some("no such secret".to_string())
    );
    // An activation of the version in service removes the reason.
    registry
        .activate_package_version("pkg-l", "1")
        .await
        .unwrap();
    assert_eq!(status(id_v1).await, Some("waiting"));
    registry.record_package_load(id_v1, None).await.unwrap();
    assert_eq!(status(id_v1).await, Some("loaded"));

    // Version 1 was in service before version 2, until a server loads 2.
    let id_v2 = upload_and_build(&registry, "pkg-l", "2", "hash-v2").await;
    let before = async |id: Uuid| {
        registry
            .version_loaded_before(id)
            .await
            .unwrap()
            .map(|metadata| metadata.id)
    };
    assert_eq!(before(id_v2).await, Some(id_v1));
    registry
        .record_package_load(id_v2, Some("no"))
        .await
        .unwrap();
    assert_eq!(before(id_v2).await, Some(id_v1));
    registry.record_package_load(id_v2, None).await.unwrap();
    assert_eq!(before(id_v2).await, None);

    // Version 1 has no state in the versions list: no server loads it.
    let versions = registry.list_package_versions("pkg-l").await.unwrap();
    let states: Vec<_> = versions
        .iter()
        .map(|v| (v.version.as_str(), v.load.status(v.active)))
        .collect();
    assert_eq!(states, [("2", Some("loaded")), ("1", None)]);
}

/// CLOACINA-T-1173: a version that a newer publish supersedes before its
/// build ends `skipped`, with the newer version in its reason. The
/// compiler never claims it. Before this task, it stayed `pending`.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_version_superseded_before_its_build_ends_skipped() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-s", "0.1.0", "hash-s1").await;
    let id_v2 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-s", "0.1.1"),
            "hash-s2",
            None,
            None,
        )
        .await
        .unwrap();
    // 0.1.2 arrives before 0.1.1 is claimed.
    let id_v3 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-s", "0.1.2"),
            "hash-s3",
            None,
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        row_state(&registry, "pkg-s", id_v2).await,
        (true, BUILD_SKIPPED.to_string())
    );
    assert_eq!(
        build_error_of(&registry, "pkg-s", id_v2).await.as_deref(),
        Some("superseded by version 0.1.2 before it was built")
    );
    // The active row and the new candidate are not touched.
    assert_eq!(
        row_state(&registry, "pkg-s", id_v1).await,
        (false, "success".into())
    );
    assert_eq!(
        row_state(&registry, "pkg-s", id_v3).await,
        (false, "pending".into())
    );
    let claimed = registry.claim_next_build().await.unwrap().expect("claim");
    assert_eq!(claimed.id, id_v3);
    assert!(registry.claim_next_build().await.unwrap().is_none());
}

/// CLOACINA-T-1173: a publish of bytes with an earlier build (reuse by
/// content hash, active at once) replaces the waiting candidate. That
/// candidate also ends `skipped`.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_prebuilt_publish_skips_the_waiting_candidate() {
    let registry = create_test_registry().await;
    let _id_v1 = upload_and_build(&registry, "pkg-p", "1", "hash-p1").await;
    let id_v2 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-p", "2"),
            "hash-p2",
            None,
            None,
        )
        .await
        .unwrap();
    let id_v3 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-p", "3"),
            "hash-p1",
            Some(Vec::new()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        row_state(&registry, "pkg-p", id_v2).await,
        (true, BUILD_SKIPPED.to_string())
    );
    assert_eq!(
        build_error_of(&registry, "pkg-p", id_v2).await.as_deref(),
        Some("superseded by version 3 before it was built")
    );
    assert_eq!(
        row_state(&registry, "pkg-p", id_v3).await,
        (false, "success".into())
    );
}

/// CLOACINA-T-1173: the stale sweeper puts a live build back to
/// `pending`, and ends a superseded one `skipped`.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn the_sweeper_ends_a_superseded_stale_build_skipped() {
    let registry = create_test_registry().await;
    let id_v1 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-w", "1"),
            "hash-w1",
            None,
            None,
        )
        .await
        .unwrap();
    let claimed = registry.claim_next_build().await.unwrap().expect("claim");
    assert_eq!(claimed.id, id_v1);
    let id_v2 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-w", "2"),
            "hash-w2",
            None,
            None,
        )
        .await
        .unwrap();
    let claimed = registry.claim_next_build().await.unwrap().expect("claim");
    assert_eq!(claimed.id, id_v2);

    let n = registry
        .sweep_stale_builds(std::time::Duration::from_secs(0))
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(
        row_state(&registry, "pkg-w", id_v1).await,
        (true, BUILD_SKIPPED.to_string())
    );
    assert_eq!(
        build_error_of(&registry, "pkg-w", id_v1).await.as_deref(),
        Some(SKIPPED_WHILE_BUILDING)
    );
    assert_eq!(
        row_state(&registry, "pkg-w", id_v2).await,
        (false, "pending".into())
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_insert_candidate_fresh_name() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("pkg-a", "1");

    let pkg_id = registry
        .insert_candidate(&reg_id, &meta, "hash-v1", None, None)
        .await
        .unwrap();

    let live = registry.get_live_rows_by_name("pkg-a").await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].0, pkg_id);
    assert_eq!(live[0].1, "hash-v1");
    assert_eq!(live[0].2, "pending");
    // A candidate is not in service.
    assert!(registry.list_all_packages().await.unwrap().is_empty());
}

/// CLOACINA-T-1636: a package with no version in service is in the list of
/// its own, with its build state. A package in service is not, also while a
/// newer version of it waits.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_package_with_no_version_in_service_is_listed_with_its_state() {
    let registry = create_test_registry().await;
    upload_and_build(&registry, "pkg-live", "1", "hash-live-1").await;
    let first = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-first", "1"),
            "hash-first",
            None,
            None,
        )
        .await
        .unwrap();
    registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-live", "2"),
            "hash-live-2",
            None,
            None,
        )
        .await
        .unwrap();

    let waiting = registry.list_packages_not_in_service().await.unwrap();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].metadata.id, first);
    assert_eq!(waiting[0].metadata.package_name, "pkg-first");
    assert_eq!(waiting[0].build_status, "pending");

    // A failed first build stays in the list, with its state.
    let claimed = registry.claim_next_build().await.unwrap().expect("claim");
    assert_eq!(claimed.id, first);
    registry.mark_build_failed(first, "no").await.unwrap();
    let waiting = registry.list_packages_not_in_service().await.unwrap();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].build_status, "failed");
}

/// CLOACINA-T-1085: the in-process path asks for one rebuild for each
/// package and interface version, and the row records it. A rebuild that
/// still has the old interface puts the row back in service, with the
/// mark. The next load failure does not ask again. A new upload of
/// another interface fails as any build does.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn the_in_process_path_asks_for_one_rebuild_per_interface_then_marks() {
    use crate::registry::plugin_interface::needs_new_build_reason;

    let registry = create_test_registry().await;
    let id = upload_and_build(&registry, "iface-pkg", "1", "hash-iface-1").await;
    let reason = needs_new_build_reason(Some(7), "the rebuilt library still fails to load");

    assert_eq!(
        registry
            .request_interface_rebuild(id, Some(7), &reason)
            .await
            .unwrap(),
        InterfaceRebuild::Requested
    );
    assert_eq!(
        row_state(&registry, "iface-pkg", id).await,
        (false, "pending".to_string())
    );

    // The compiler builds it again; the build still has interface 7.
    let claimed = registry.claim_next_build().await.unwrap().expect("claim");
    assert_eq!(claimed.id, id);
    assert!(
        registry
            .end_interface_rebuild(id, Some(7), &reason)
            .await
            .unwrap()
    );
    assert_eq!(
        row_state(&registry, "iface-pkg", id).await,
        (false, "success".to_string())
    );
    let listed = registry.list_packages_needing_new_build().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert_eq!(listed[0].built_for, Some(7));
    assert_eq!(listed[0].reason, reason);

    // The next load failure marks; it asks for no rebuild.
    assert_eq!(
        registry
            .request_interface_rebuild(id, Some(7), &reason)
            .await
            .unwrap(),
        InterfaceRebuild::Marked
    );
    assert_eq!(
        row_state(&registry, "iface-pkg", id).await,
        (false, "success".to_string())
    );

    // A new upload: its build is not ended this way.
    let new_id = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("iface-pkg", "2"),
            "hash-iface-2",
            None,
            None,
        )
        .await
        .unwrap();
    let claimed = registry.claim_next_build().await.unwrap().expect("claim");
    assert_eq!(claimed.id, new_id);
    assert!(
        !registry
            .end_interface_rebuild(new_id, Some(7), &reason)
            .await
            .unwrap()
    );
}

/// CLOACINA-T-1018: the old version stays active until the build of the
/// new one succeeds. The build success swaps the two.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_old_version_stays_active_until_new_build_succeeds() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-b", "1", "hash-v1").await;

    let id_v2 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-b", "2"),
            "hash-v2",
            None,
            None,
        )
        .await
        .unwrap();
    assert_ne!(id_v1, id_v2);

    // Uploaded, not built: v1 is still the one the reconciler loads.
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v1);
    assert_eq!(
        row_state(&registry, "pkg-b", id_v1).await,
        (false, "success".into())
    );
    assert_eq!(
        row_state(&registry, "pkg-b", id_v2).await,
        (false, "pending".into())
    );

    // Building: still v1.
    let claimed = registry
        .claim_next_build()
        .await
        .unwrap()
        .expect("claim v2");
    assert_eq!(claimed.id, id_v2);
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v1);
    assert!(
        registry
            .get_package_metadata("pkg-b", "1")
            .await
            .unwrap()
            .is_some()
    );

    // Build success: the swap.
    registry
        .mark_build_success(id_v2, Vec::new())
        .await
        .unwrap();
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v2);
    assert_eq!(
        row_state(&registry, "pkg-b", id_v1).await,
        (true, "success".into())
    );
    assert_eq!(
        row_state(&registry, "pkg-b", id_v2).await,
        (false, "success".into())
    );

    // The old row is no longer visible through the active reads.
    assert!(
        registry
            .get_package_metadata("pkg-b", "1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        registry
            .get_package_metadata_by_id(id_v1)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        registry
            .get_package_metadata("pkg-b", "2")
            .await
            .unwrap()
            .is_some()
    );
}

/// CLOACINA-T-1018: a failed build leaves the old version in service.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_failed_build_leaves_old_version_active() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-f", "1", "hash-v1").await;

    let id_v2 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-f", "2"),
            "hash-v2",
            None,
            None,
        )
        .await
        .unwrap();
    registry
        .claim_next_build()
        .await
        .unwrap()
        .expect("claim v2");
    registry
        .mark_build_failed(id_v2, "error[E0425]")
        .await
        .unwrap();

    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v1);
    assert_eq!(
        row_state(&registry, "pkg-f", id_v1).await,
        (false, "success".into())
    );
    assert_eq!(
        row_state(&registry, "pkg-f", id_v2).await,
        (false, "failed".into())
    );
    // The failed candidate can still be inspected by id.
    let ins = registry
        .inspect_package_by_id(id_v2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ins.build_status, "failed");

    // A fixed upload replaces the failed candidate and then swaps in.
    let id_v3 = upload_and_build(&registry, "pkg-f", "3", "hash-v3").await;
    assert_eq!(
        row_state(&registry, "pkg-f", id_v2).await,
        (true, "failed".into())
    );
    assert_eq!(
        row_state(&registry, "pkg-f", id_v1).await,
        (true, "success".into())
    );
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v3);
}

/// CLOACINA-T-1018: a newer upload replaces a candidate with no build.
/// The late build of the replaced candidate cannot become active.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_newer_upload_abandons_candidate_and_its_late_build() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-n", "1", "hash-v1").await;

    let id_v2 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-n", "2"),
            "hash-v2",
            None,
            None,
        )
        .await
        .unwrap();
    // The compiler claims v2, then v3 arrives.
    registry
        .claim_next_build()
        .await
        .unwrap()
        .expect("claim v2");
    let id_v3 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-n", "3"),
            "hash-v3",
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        row_state(&registry, "pkg-n", id_v2).await,
        (true, "building".into())
    );

    // The late success of v2 is refused, and v1 stays active.
    let err = registry
        .mark_build_success(id_v2, Vec::new())
        .await
        .expect_err("an abandoned build must not become active");
    assert!(format!("{err}").contains("stale build claim"), "{err}");
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v1);
    // CLOACINA-T-1173: the refused build ends `skipped`, not `building`.
    assert_eq!(
        row_state(&registry, "pkg-n", id_v2).await,
        (true, "skipped".into())
    );
    assert_eq!(
        build_error_of(&registry, "pkg-n", id_v2).await.as_deref(),
        Some(SKIPPED_WHILE_BUILDING)
    );

    // v3 builds and swaps in.
    let claimed = registry
        .claim_next_build()
        .await
        .unwrap()
        .expect("claim v3");
    assert_eq!(claimed.id, id_v3);
    registry
        .mark_build_success(id_v3, Vec::new())
        .await
        .unwrap();
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v3);
}

/// The partial unique index keeps one active row for each name. A second
/// built row of a name cannot become active beside the first.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_partial_unique_rejects_second_active_for_same_name() {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalBool, UniversalUuid};

    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-c", "1", "hash-v1").await;
    let _id_v2 = upload_and_build(&registry, "pkg-c", "2", "hash-v2").await;

    // Force v1 back to "not superseded" with no swap: the index refuses.
    let dal = registry.dal();
    let pid = UniversalUuid(id_v1);
    let res: Result<usize, diesel::result::Error> = crate::interact_on_backend!(dal, |conn| {
        Ok::<_, diesel::result::Error>(
            diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
                .set(workflow_packages::superseded.eq(UniversalBool(false)))
                .execute(conn),
        )
    })
    .unwrap();
    assert!(
        matches!(
            res,
            Err(diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::UniqueViolation,
                _
            ))
        ),
        "expected a unique violation, got {:?}",
        res
    );

    // The same version number cannot be uploaded again.
    let err = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-c", "2"),
            "hash-other",
            None,
            None,
        )
        .await
        .expect_err("version numbers are single-use");
    assert!(
        matches!(err, RegistryError::PackageExists { .. }),
        "{err:?}"
    );
}

/// CLOACINA-T-1509: the packages that hold a workflow name, sorted, once
/// each, from rows in each build state.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_packages_holding_workflow() {
    let registry = create_test_registry().await;
    let insert = |package: &'static str, version: &'static str, workflow: &'static str| {
        let registry = &registry;
        async move {
            let mut metadata = sample_metadata(package, version);
            metadata.workflow_name = workflow.to_string();
            registry
                .insert_candidate(
                    &Uuid::new_v4().to_string(),
                    &metadata,
                    &format!("hash-{package}-{version}"),
                    None,
                    None,
                )
                .await
                .unwrap();
        }
    };
    insert("etl-b", "1", "etl").await;
    insert("etl-a", "1", "etl").await;
    insert("etl-a", "2", "etl").await;
    insert("other", "1", "other_flow").await;
    insert("blank", "1", "").await;

    assert_eq!(
        registry.packages_holding_workflow("etl").await.unwrap(),
        vec!["etl-a".to_string(), "etl-b".to_string()]
    );
    assert_eq!(
        registry
            .packages_holding_workflow("other_flow")
            .await
            .unwrap(),
        vec!["other".to_string()]
    );
    // A package name is not a workflow name here.
    assert!(
        registry
            .packages_holding_workflow("etl-a")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        registry
            .packages_holding_workflow("")
            .await
            .unwrap()
            .is_empty()
    );
}

/// CLOACINA-T-1018: the versions list shows every row, and `activate`
/// makes an earlier built version the active one in one step.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_list_versions_and_activate_earlier_version() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-r", "1", "hash-v1").await;
    let id_v2 = upload_and_build(&registry, "pkg-r", "2", "hash-v2").await;
    // A candidate that waits while the operator goes back.
    let id_v3 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-r", "3"),
            "hash-v3",
            None,
            None,
        )
        .await
        .unwrap();
    // v2 is paused: the pause must survive the activation.
    assert!(registry.set_package_paused(id_v2, true).await.unwrap());

    let versions = registry.list_package_versions("pkg-r").await.unwrap();
    assert_eq!(versions.len(), 3);
    let by_id = |id: Uuid| versions.iter().find(|v| v.id == id).unwrap().clone();
    assert!(!by_id(id_v1).active && by_id(id_v1).superseded);
    assert!(by_id(id_v2).active && !by_id(id_v2).superseded);
    assert!(!by_id(id_v3).active && by_id(id_v3).build_status == "pending");
    assert!(
        registry
            .list_package_versions("no-such")
            .await
            .unwrap()
            .is_empty()
    );

    // Go back to version 1.
    let active = registry
        .activate_package_version("pkg-r", "1")
        .await
        .unwrap();
    assert_eq!(active, id_v1);
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v1);
    assert!(
        list[0].paused,
        "the paused flag moves with the active version"
    );
    assert_eq!(
        row_state(&registry, "pkg-r", id_v2).await,
        (true, "success".into())
    );
    // The candidate was abandoned: its build cannot undo the activation.
    // It ends `skipped`, naming the version made active (CLOACINA-T-1173).
    assert_eq!(
        row_state(&registry, "pkg-r", id_v3).await,
        (true, "skipped".into())
    );
    assert_eq!(
        build_error_of(&registry, "pkg-r", id_v3).await.as_deref(),
        Some("superseded by version 1 (made active) before it was built")
    );
    assert!(registry.claim_next_build().await.unwrap().is_none());

    // Activating the active version changes nothing.
    let again = registry
        .activate_package_version("pkg-r", "1")
        .await
        .unwrap();
    assert_eq!(again, id_v1);

    // And forward again to version 2.
    let active = registry
        .activate_package_version("pkg-r", "2")
        .await
        .unwrap();
    assert_eq!(active, id_v2);
    assert_eq!(
        row_state(&registry, "pkg-r", id_v1).await,
        (true, "success".into())
    );

    // A version that does not exist, and one that was never built.
    let err = registry
        .activate_package_version("pkg-r", "9")
        .await
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::PackageNotFound { .. }),
        "{err:?}"
    );
    let err = registry
        .activate_package_version("pkg-r", "3")
        .await
        .unwrap_err();
    assert!(
        matches!(err, RegistryError::ValidationError { .. }),
        "{err:?}"
    );
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list[0].id, id_v2, "a refused activation changes nothing");
}

/// CLOACINA-T-1664: the load of the active version failed. The registry goes
/// back to the version before it, and writes the reason on the version that
/// failed.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_return_to_the_earlier_version_retires_the_failed_one_with_its_reason() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-b", "1", "hash-v1").await;
    assert!(registry.set_package_paused(id_v1, true).await.unwrap());
    let id_v2 = upload_and_build(&registry, "pkg-b", "2", "hash-v2").await;
    // A newer upload that waits for its build.
    let id_v3 = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("pkg-b", "3"),
            "hash-v3",
            None,
            None,
        )
        .await
        .unwrap();

    let reason = "version 2 did not load: no; the server went back to version 1";
    assert!(
        registry
            .return_to_package_version(id_v2, id_v1, reason)
            .await
            .unwrap()
    );
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v1, "version 1 is active again");
    assert!(list[0].paused, "the workflow is still paused");
    assert_eq!(
        row_state(&registry, "pkg-b", id_v2).await,
        (true, "success".into()),
        "the failed version is retired and keeps its build"
    );
    assert_eq!(
        load_error_of(&registry, "pkg-b", id_v2).await.as_deref(),
        Some(reason)
    );
    assert_eq!(
        row_state(&registry, "pkg-b", id_v3).await,
        (false, "pending".into()),
        "the candidate still waits for its build"
    );

    // A second replica whose load of version 2 failed: nothing to change.
    assert!(
        !registry
            .return_to_package_version(id_v2, id_v1, "again")
            .await
            .unwrap()
    );
    assert_eq!(
        load_error_of(&registry, "pkg-b", id_v2).await.as_deref(),
        Some(reason)
    );

    // An activation of the version that failed tries its load again, and
    // drops the old reason.
    registry
        .activate_package_version("pkg-b", "2")
        .await
        .unwrap();
    assert_eq!(load_error_of(&registry, "pkg-b", id_v2).await, None);
}

/// CLOACINA-T-1664: the registry does not go back when the earlier version
/// cannot be active, or when a third version is active.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_return_to_the_earlier_version_changes_nothing_when_it_cannot_hold() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-c", "1", "hash-v1").await;
    let id_v2 = upload_and_build(&registry, "pkg-c", "2", "hash-v2").await;

    // The earlier version is of another package.
    let other = upload_and_build(&registry, "pkg-d", "1", "hash-d1").await;
    upload_and_build(&registry, "pkg-d", "2", "hash-d2").await;
    assert!(
        !registry
            .return_to_package_version(id_v2, other, "no")
            .await
            .unwrap()
    );
    // No such earlier version.
    assert!(
        !registry
            .return_to_package_version(id_v2, Uuid::new_v4(), "no")
            .await
            .unwrap()
    );

    // The load refused version 2, and version 3 is active since: it stays.
    assert!(registry.refuse_package(id_v2, "refused").await.unwrap());
    let id_v3 = upload_and_build(&registry, "pkg-c", "3", "hash-v3").await;
    assert!(
        !registry
            .return_to_package_version(id_v2, id_v1, "no")
            .await
            .unwrap()
    );
    let list = registry.list_all_packages().await.unwrap();
    let active: Vec<Uuid> = list
        .iter()
        .filter(|p| p.package_name == "pkg-c")
        .map(|p| p.id)
        .collect();
    assert_eq!(active, vec![id_v3]);
    assert_eq!(
        build_error_of(&registry, "pkg-c", id_v2).await.as_deref(),
        Some("refused")
    );
}

/// CLOACINA-T-1664: the registry also goes back from a version that the load
/// refused (build status `failed`).
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_return_to_the_earlier_version_after_a_refused_load() {
    let registry = create_test_registry().await;
    let id_v1 = upload_and_build(&registry, "pkg-e", "1", "hash-v1").await;
    let id_v2 = upload_and_build(&registry, "pkg-e", "2", "hash-v2").await;
    assert!(registry.refuse_package(id_v2, "refused").await.unwrap());
    assert!(registry.list_all_packages().await.unwrap().is_empty());

    assert!(
        registry
            .return_to_package_version(id_v2, id_v1, "version 2 did not load")
            .await
            .unwrap()
    );
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, id_v1);
    assert_eq!(
        row_state(&registry, "pkg-e", id_v2).await,
        (true, "failed".into())
    );
}

/// Runs statements on the SQLite database of the registry.
#[cfg(feature = "sqlite")]
async fn sqlite_batch(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    statements: &'static str,
) {
    use diesel::connection::SimpleConnection as _;
    let conn = registry.database.get_sqlite_connection().await.unwrap();
    conn.interact(move |conn| conn.batch_execute(statements))
        .await
        .unwrap()
        .unwrap();
}

/// CLOACINA-T-1745: the check after a revoke, in a process that has loaded
/// nothing, on SQLite. A replaced version and the active one have the signature
/// of the same key. After the revoke, the first cancel fails, and the next pass
/// cancels each run of the two.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn the_check_after_a_revoke_goes_over_the_stored_versions_until_each_run_is_cancelled() {
    use crate::models::workflow_execution::NewWorkflowExecution;
    use crate::registry::reconciler::{ReconcilerConfig, RegistryReconciler};
    use crate::registry::traits::{VersionInUse, WorkflowRegistry as _};
    use crate::security::{DbKeyManager, DbPackageSigner, KeyManager as _, PackageSigner as _};

    let registry = std::sync::Arc::new(create_test_registry().await);
    let dal = crate::dal::DAL::new(registry.database.clone());
    let config = ReconcilerConfig {
        require_signatures: true,
        ..ReconcilerConfig::default()
    };
    let org = config.signature_org_ids()[0];
    let keypair = crate::crypto::generate_signing_keypair();
    let keys = DbKeyManager::new(dal.clone());
    let key = keys
        .trust_public_key(org, &keypair.public_key, None)
        .await
        .unwrap();
    let signer = DbPackageSigner::new(dal.clone());
    let run = async |pin: Option<(Uuid, &str)>| {
        let id = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "pkg-r".to_string(),
                workflow_version: "1".to_string(),
                status: "Running".to_string(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        if let Some((package_id, version)) = pin {
            dal.workflow_packages()
                .pin_execution_to_version(id, "pkg-r", crate::UniversalUuid(package_id), version)
                .await
                .unwrap();
        }
        id
    };
    let status = async |id| dal.workflow_execution().get_by_id(id).await.unwrap().status;

    let mut hashes = Vec::new();
    let mut ids = Vec::new();
    for version in ["1", "2"] {
        let row = signer
            .sign_package_data(
                version.as_bytes(),
                &keypair.private_key,
                &keypair.public_key,
            )
            .unwrap();
        signer.store_signature_for_org(org, &row).await.unwrap();
        ids.push(upload_and_build(&registry, "pkg-r", version, &row.package_hash).await);
        hashes.push(row.package_hash);
    }
    let on_replaced = run(Some((ids[0], "1"))).await;
    let on_active = run(Some((ids[1], "2"))).await;
    let no_pin = run(None).await;

    let version = |n: usize, workflow: Option<&str>| VersionInUse {
        id: ids[n],
        package_name: "pkg-r".to_string(),
        version: (n + 1).to_string(),
        workflow_name: workflow.map(str::to_string),
        package_hash: hashes[n].clone(),
    };
    assert_eq!(
        registry.versions_in_use().await.unwrap(),
        vec![version(1, Some("pkg-r")), version(0, None)]
    );
    // A run with no pin belongs to the version in service.
    let cancelled = registry
        .cancel_package_runs("pkg-r", "1", Some("pkg-r"), "no")
        .await
        .unwrap();
    assert_eq!(cancelled, 1);
    assert_eq!(status(on_replaced).await, "Cancelled");
    assert_eq!(status(no_pin).await, "Running");
    // With no open run, the replaced version is not in use.
    assert_eq!(
        registry.versions_in_use().await.unwrap(),
        vec![version(1, Some("pkg-r"))]
    );
    let on_replaced = run(Some((ids[0], "1"))).await;

    keys.revoke_trusted_key(org, key.id).await.unwrap();
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let reconciler = RegistryReconciler::new(registry.clone(), config, rx).unwrap();
    sqlite_batch(
        &registry,
        "CREATE TRIGGER refuse BEFORE UPDATE ON workflow_executions \
         WHEN NEW.status = 'Cancelled' \
         BEGIN SELECT RAISE(ABORT, 'refused by the test'); END;",
    )
    .await;
    reconciler.reconcile().await.unwrap();
    for id in [on_replaced, on_active, no_pin] {
        assert_eq!(status(id).await, "Running");
    }
    for id in &ids {
        assert_eq!(registry.build_status(*id).await.unwrap().unwrap(), "failed");
    }

    sqlite_batch(&registry, "DROP TRIGGER refuse;").await;
    reconciler.reconcile().await.unwrap();
    for id in [on_replaced, on_active, no_pin] {
        assert_eq!(status(id).await, "Cancelled");
    }
}

// ========================================================================
// Build queue tests (COLLIERY-I-0096)
// ========================================================================

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_claim_next_build_returns_pending_row() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("claim-pkg", "1");
    let pkg_id = registry
        .insert_candidate(&reg_id, &meta, "hash-claim", None, None)
        .await
        .unwrap();

    let claimed = registry.claim_next_build().await.unwrap().expect("row");
    assert_eq!(claimed.id, pkg_id);
    assert_eq!(claimed.package_name, "claim-pkg");

    // Second claim sees nothing — it's `building` now.
    assert!(registry.claim_next_build().await.unwrap().is_none());
}

/// CLOACINA-T-1705: a change of the version in service waits for another
/// writer on SQLite. Before, it read first and then failed at once with
/// `SQLITE_BUSY`.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn an_activation_on_sqlite_waits_for_another_writer() {
    use diesel::{Connection, RunQueryDsl};

    let dir = tempfile::TempDir::new().unwrap();
    let file = dir.path().join("activate.db");
    let db = Database::new(&format!("sqlite://{}", file.display()), "", 5);
    db.run_migrations().await.expect("migrations");
    let registry =
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone()).unwrap();
    upload_and_build(&registry, "pkg-busy", "1", "hash-1").await;
    upload_and_build(&registry, "pkg-busy", "2", "hash-2").await;

    let mut other = diesel::SqliteConnection::establish(file.to_str().unwrap()).unwrap();
    diesel::sql_query("BEGIN IMMEDIATE")
        .execute(&mut other)
        .unwrap();
    let free = async move {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        diesel::sql_query("COMMIT").execute(&mut other).unwrap();
    };
    let (activated, ()) = tokio::join!(registry.activate_package_version("pkg-busy", "1"), free);
    activated.expect("the activation waits");
}

/// CLOACINA-T-1633: a claim on SQLite waits for another writer. A second
/// connection writes to the table without a stop, as the services of a
/// runner write to their tables. Each of 200 claims gets its row. Before the
/// fix a claim failed with the SQLite lock error when the other connection
/// committed between the read and the update of the claim.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_claim_on_sqlite_waits_for_another_writer() {
    use diesel::RunQueryDsl;
    use std::sync::atomic::{AtomicBool, Ordering};

    const CLAIMS: usize = 200;
    // A database file, as a runner has it: the connections of a database in
    // memory share one cache and lock by table.
    let dir = tempfile::TempDir::new().unwrap();
    let url = format!("sqlite://{}", dir.path().join("claims.db").display());
    let db = Database::new(&url, "", 5);
    db.run_migrations().await.expect("migrations");
    let registry =
        WorkflowRegistryImpl::new(UnifiedRegistryStorage::new(db.clone()), db.clone()).unwrap();
    let reg_id = Uuid::new_v4().to_string();
    for n in 0..CLAIMS {
        registry
            .insert_candidate(
                &reg_id,
                &sample_metadata(&format!("busy-{n}"), "1"),
                &format!("hash-busy-{n}"),
                None,
                None,
            )
            .await
            .unwrap();
    }

    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let writer = {
        let db = db.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let conn = db.get_sqlite_connection().await.unwrap();
            let mut round = 0u64;
            while !stop.load(Ordering::SeqCst) {
                round += 1;
                conn.interact(move |conn| {
                    diesel::sql_query(format!(
                        "UPDATE workflow_packages SET build_error = 'round {round}' \
                         WHERE build_status = 'building'"
                    ))
                    .execute(conn)
                })
                .await
                .unwrap()
                .expect("the write of the other connection");
            }
        })
    };

    let mut failures = Vec::new();
    for _ in 0..CLAIMS {
        match claim_next_build(&db).await {
            Ok(Some(_)) => {}
            Ok(None) => failures.push("no row".to_string()),
            Err(e) => failures.push(e.to_string()),
        }
    }
    stop.store(true, Ordering::SeqCst);
    writer.await.unwrap();
    assert!(
        failures.is_empty(),
        "{} claims failed: {:?}",
        failures.len(),
        failures.first()
    );
}

/// CLOACINA-T-1409: the server claims a row and lists the `building`
/// rows. It writes the reason of a Job that ended with no result. It puts
/// back a row that has no Job.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn the_server_claims_fails_and_releases_build_rows_by_id() {
    let registry = create_test_registry().await;
    let db = registry.database.clone();
    let reg_id = Uuid::new_v4().to_string();
    let a = registry
        .insert_candidate(
            &reg_id,
            &sample_metadata("job-a", "1"),
            "hash-ja",
            None,
            None,
        )
        .await
        .unwrap();
    let b = registry
        .insert_candidate(
            &reg_id,
            &sample_metadata("job-b", "1"),
            "hash-jb",
            None,
            None,
        )
        .await
        .unwrap();
    assert!(building_build_ids(&db).await.unwrap().is_empty());
    assert!(oldest_pending_build_at(&db).await.unwrap().is_some());

    let first = claim_next_build(&db).await.unwrap().expect("row");
    let second = claim_next_build(&db).await.unwrap().expect("row");
    let mut names = [first.package_name, second.package_name];
    names.sort();
    assert_eq!(names, ["job-a".to_string(), "job-b".to_string()]);
    assert!(claim_next_build(&db).await.unwrap().is_none());
    assert!(oldest_pending_build_at(&db).await.unwrap().is_none());
    let mut ids = building_build_ids(&db).await.unwrap();
    ids.sort();
    let mut want = vec![a, b];
    want.sort();
    assert_eq!(ids, want);

    // A Job that failed: the reason is written once.
    assert!(
        fail_building_build(&db, a, "the build Job failed: OOMKilled (exit 137)")
            .await
            .unwrap()
    );
    assert_eq!(row_state(&registry, "job-a", a).await.1, "failed");
    assert_eq!(
        build_error_of(&registry, "job-a", a).await.as_deref(),
        Some("the build Job failed: OOMKilled (exit 137)")
    );
    assert!(!fail_building_build(&db, a, "again").await.unwrap());

    // A row with no Job goes back to `pending`, and is claimed again.
    assert!(release_build(&db, b).await.unwrap());
    assert_eq!(row_state(&registry, "job-b", b).await.1, "pending");
    assert!(!release_build(&db, b).await.unwrap());
    assert_eq!(claim_next_build(&db).await.unwrap().map(|c| c.id), Some(b));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_mark_build_success_flips_state_and_writes_bytes() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("ok-pkg", "1");
    let pkg_id = registry
        .insert_candidate(&reg_id, &meta, "hash-ok", None, None)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();

    registry
        .mark_build_success(pkg_id, vec![0xAA, 0xBB, 0xCC])
        .await
        .unwrap();

    // Row now reachable again via the normal read methods
    let found = registry
        .get_package_metadata("ok-pkg", "1")
        .await
        .unwrap()
        .expect("should still be visible");
    assert_eq!(found.0, reg_id);
    assert_eq!(found.2, Some(vec![0xAA, 0xBB, 0xCC]));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_mark_build_failed_writes_error() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("bad-pkg", "1");
    let pkg_id = registry
        .insert_candidate(&reg_id, &meta, "hash-bad", None, None)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();
    registry
        .mark_build_failed(pkg_id, "compile error on line 42")
        .await
        .unwrap();
}

/// CLOACINA-T-1394: the error of a build is the output of the failed
/// command, and its cause is in the last lines. A long error keeps its
/// end. The cut is on a character boundary. Before this task, a cut in
/// the middle of a character made the compiler panic, and the row stayed
/// `building`.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_long_build_error_keeps_its_last_lines() {
    let registry = create_test_registry().await;
    let pkg_id = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("long-error-pkg", "1"),
            "hash-long-error",
            None,
            None,
        )
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();

    let last_lines = "error[E0786]: found invalid metadata files for crate `tokio_util`\n\
                      error: could not compile `a-provider` (lib) due to 1 previous error";
    // Characters of 3 bytes, and a length that puts the cut in one.
    let mut error = "\u{2026}".repeat(40 * 1024);
    error.push('x');
    error.push_str(last_lines);
    assert!(!error.is_char_boundary(error.len() - 64 * 1024));
    registry.mark_build_failed(pkg_id, &error).await.unwrap();

    let kept = build_error_of(&registry, "long-error-pkg", pkg_id)
        .await
        .expect("the row has its error");
    assert!(kept.ends_with(last_lines), "the end of the error is kept");
    assert!(kept.len() <= 64 * 1024 && kept.len() > 64 * 1024 - 3);
    assert!(kept.starts_with('\u{2026}'));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_heartbeat_updates_claim_timestamp_only_while_building() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("hb-pkg", "1");
    let pkg_id = registry
        .insert_candidate(&reg_id, &meta, "hash-hb", None, None)
        .await
        .unwrap();

    // Not yet building → heartbeat is no-op (doesn't error).
    registry.heartbeat_build(pkg_id).await.unwrap();
    assert_eq!(registry.build_reported_at(pkg_id).await.unwrap(), None);

    // Claim → building → heartbeat updates.
    registry.claim_next_build().await.unwrap();
    let claimed = registry.build_reported_at(pkg_id).await.unwrap().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    registry.heartbeat_build(pkg_id).await.unwrap();
    let reported = registry.build_reported_at(pkg_id).await.unwrap().unwrap();
    assert!(reported > claimed, "{reported} is after {claimed}");

    // Mark success → heartbeat no-ops again.
    registry.mark_build_success(pkg_id, vec![]).await.unwrap();
    registry.heartbeat_build(pkg_id).await.unwrap();
    assert_eq!(registry.build_reported_at(pkg_id).await.unwrap(), None);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_sweep_stale_builds_resets_old_rows() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("stale-pkg", "1");
    registry
        .insert_candidate(&reg_id, &meta, "hash-stale", None, None)
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap();

    // Threshold of zero means every `building` row looks stale.
    let n = registry
        .sweep_stale_builds(std::time::Duration::from_secs(0))
        .await
        .unwrap();
    assert_eq!(n, 1, "expected one row reset to pending");

    // Next claim picks it up again.
    let re_claimed = registry.claim_next_build().await.unwrap();
    assert!(re_claimed.is_some());
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_find_success_by_hash_returns_matching_artifact() {
    let registry = create_test_registry().await;
    let reg_id = Uuid::new_v4().to_string();
    let meta = sample_metadata("hash-reuse-pkg", "1");

    // No match when nothing has been built.
    assert!(
        registry
            .find_success_by_hash("abc")
            .await
            .unwrap()
            .is_none()
    );

    let pkg_id = registry
        .insert_candidate(&reg_id, &meta, "abc", None, None)
        .await
        .unwrap();

    // Still no match — row is pending, not success.
    assert!(
        registry
            .find_success_by_hash("abc")
            .await
            .unwrap()
            .is_none()
    );

    registry.claim_next_build().await.unwrap();
    registry
        .mark_build_success(pkg_id, vec![0xDE, 0xAD, 0xBE, 0xEF])
        .await
        .unwrap();

    let hit = registry
        .find_success_by_hash("abc")
        .await
        .unwrap()
        .expect("should find the artifact");
    assert_eq!(hit.0, pkg_id);
    assert_eq!(hit.1, vec![0xDE, 0xAD, 0xBE, 0xEF]);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_insert_candidate_with_prebuilt_skips_queue() {
    let registry = create_test_registry().await;
    let reg_id_a = Uuid::new_v4().to_string();
    let reg_id_b = Uuid::new_v4().to_string();
    let meta_a = sample_metadata("prebuilt-a", "1");
    let meta_b = sample_metadata("prebuilt-b", "1");

    let prebuilt = vec![0xCA, 0xFE, 0xBA, 0xBE];
    // Insert package A as already-successful via the prebuilt path.
    registry
        .insert_candidate(
            &reg_id_a,
            &meta_a,
            "shared-hash",
            Some(prebuilt.clone()),
            None,
        )
        .await
        .unwrap();

    // It's already success, so claim_next_build returns None.
    assert!(registry.claim_next_build().await.unwrap().is_none());

    // Insert package B as pending (normal path) so we can confirm the
    // queue still works when no prebuilt is supplied.
    registry
        .insert_candidate(&reg_id_b, &meta_b, "other-hash", None, None)
        .await
        .unwrap();
    assert!(registry.claim_next_build().await.unwrap().is_some());
}

// ========================================================================
// The metadata document (CLOACINA-T-1074)
// ========================================================================

/// A document as the describe child writes it for a Rust library with two
/// tasks, a trigger subscription and a declared secret.
#[cfg(feature = "sqlite")]
fn sample_document(
    workflow_name: &str,
) -> crate::registry::package_description::PackageDescription {
    use crate::registry::package_description::{PackageDescription, RustLibraryMetadata};
    use cloacina_workflow_plugin::types::{PackageTasksMetadata, TaskMetadataEntry};

    let task = |index: u32, id: &str, deps: &[&str]| TaskMetadataEntry {
        index,
        id: id.to_string(),
        namespaced_id_template: format!("{{tenant}}::pkg::{workflow_name}::{id}"),
        dependencies: deps.iter().map(|d| d.to_string()).collect(),
        description: format!("{id} step"),
        source_location: "src/lib.rs".to_string(),
        trigger_rules: "{\"type\":\"Always\"}".to_string(),
        requires_handle: false,
        retry_policy: String::new(),
        timeout_seconds: Some(30),
        pool: Some("large".to_string()),
        cpu: None,
        memory: Some("2Gi".to_string()),
        inline: false,
        priority: None,
        workflow_priority: None,
    };
    PackageDescription::from_rust_library(RustLibraryMetadata {
        tasks: PackageTasksMetadata {
            workflow_name: workflow_name.to_string(),
            package_name: "pkg".to_string(),
            package_description: None,
            package_author: None,
            workflow_fingerprint: None,
            graph_data_json: None,
            tasks: vec![task(0, "extract", &[]), task(1, "load", &["extract"])],
            triggers: vec!["nightly".to_string()],
            reactor_subscriptions: Vec::new(),
        },
        declared_params: vec![cloacina_api_types::InputSlot::secret("warehouse")],
        declared_surfaces: Vec::new(),
        graph: None,
        reactors: Vec::new(),
        triggers: Vec::new(),
        triggerless_graphs: Vec::new(),
        constructors: Vec::new(),
    })
}

/// A described build stores the document, and fills the `metadata` of the
/// row from it. The compiled bytes here are not a library, and nothing
/// opens them.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_described_build_stores_the_document_and_opens_no_library() {
    use crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION;

    let registry = create_test_registry().await;
    let mut manifest_meta = sample_metadata("described-pkg", "1.0.0");
    manifest_meta.workflow_name = String::new();
    manifest_meta.tasks = Vec::new();
    let id = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &manifest_meta,
            "h-described",
            None,
            None,
        )
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap().expect("claim");

    let mut document = sample_document("etl_workflow");
    let docs = std::collections::HashMap::from([(
        "load".to_string(),
        crate::registry::loader::package_loader::TaskDocs {
            what: Some("loads".to_string()),
            why: None,
        },
    )]);
    document.overlay_source_parse(
        &docs,
        &crate::registry::package_description::PackageDocs::default(),
        &[],
        &[],
    );

    registry
        .mark_build_success_described(
            id,
            b"not a library: a described build never opens it".to_vec(),
            &document,
            docs,
            Vec::new(),
            Vec::new(),
        )
        .await
        .expect("a described build needs no loadable library");

    let stored = registry
        .get_package_description(id)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(stored.version, Some(PACKAGE_DESCRIPTION_VERSION));
    assert!(stored.describe_error.is_none());
    let stored_doc = stored.document.expect("document");
    assert_eq!(
        serde_json::to_value(&stored_doc).unwrap(),
        serde_json::to_value(&document).unwrap()
    );
    assert_eq!(stored_doc.tasks[1].pool.as_deref(), Some("large"));
    assert_eq!(stored_doc.tasks[1].timeout_seconds, Some(30));
    assert_eq!(stored_doc.declared_secrets, vec!["warehouse"]);

    // The fields the library used to be opened for are in `metadata`.
    let inspected = registry
        .inspect_package_by_id(id)
        .await
        .unwrap()
        .expect("row");
    assert_eq!(inspected.build_status, "success");
    assert_eq!(inspected.metadata.workflow_name, "etl_workflow");
    assert_eq!(inspected.metadata.tasks, vec!["extract", "load"]);
    assert_eq!(
        inspected.metadata.task_graph[1].dependencies,
        vec!["extract"]
    );
    assert_eq!(
        inspected.metadata.task_graph[1].doc_what.as_deref(),
        Some("loads")
    );
    assert_eq!(inspected.metadata.workflow_triggers, vec!["nightly"]);
    assert_eq!(inspected.metadata.declared_params.len(), 1);
    assert!(inspected.describe_error.is_none());

    assert!(
        registry
            .list_undescribed_packages(10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 0);

    // CLOACINA-T-1086: a described Rust build records the plugin
    // interface version of the compiler that built it; dispatch reads it.
    let dispatch = registry
        .dal()
        .workflow_packages()
        .get_active_dispatch("described-pkg", None)
        .await
        .unwrap()
        .expect("active build");
    assert_eq!(dispatch.language, "rust");
    assert_eq!(
        dispatch.plugin_interface_version,
        Some(crate::fleet::PLUGIN_INTERFACE_VERSION)
    );
}

/// CLOACINA-T-1485: the `[metadata.build]` of each package that a
/// maintenance build may rebuild: built, in service, interface not
/// checked, with a declared section.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn maintenance_build_limits_lists_the_packages_due_for_a_check() {
    let registry = create_test_registry().await;
    let limits = r#"{"memory_limit":"12Gi"}"#;
    let big = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("big", "1"),
            "h-big",
            None,
            Some(limits.to_string()),
        )
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap().expect("claim");
    registry.mark_build_success(big, Vec::new()).await.unwrap();
    upload_and_build(&registry, "plain", "1", "h-plain").await;

    assert_eq!(
        maintenance_build_limits(&registry.database).await.unwrap(),
        vec![limits.to_string()]
    );
    registry.record_interface_current(big).await.unwrap();
    assert!(
        maintenance_build_limits(&registry.database)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Test helper: `(fetch_failures, fetch_retry_at is set)` of a row.
#[cfg(feature = "sqlite")]
async fn fetch_state(
    registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    id: Uuid,
) -> (i32, bool) {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
    let pid = UniversalUuid(id);
    let dal = crate::dal::unified::DAL::new(registry.database.clone());
    let (failures, retry_at): (i32, Option<UniversalTimestamp>) =
        crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .select((
                    workflow_packages::fetch_failures,
                    workflow_packages::fetch_retry_at,
                ))
                .first(conn)
        })
        .unwrap();
    (failures, retry_at.is_some())
}

/// CLOACINA-T-1499: a package whose maintenance fetch waits for its next
/// try is not due. The list and `interface_due` leave it out, and its
/// `[metadata.build]` does not size the maintenance build. When the wait
/// ends, it is due again with its failed fetches. Each end of a check
/// clears the count and the wait: the current interface, the record of
/// the check, and the mark.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_package_waiting_for_its_next_fetch_try_is_not_due() {
    use std::time::Duration;
    let registry = create_test_registry().await;
    let limits = r#"{"memory_limit":"12Gi"}"#;
    let waiting = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("waiting", "1"),
            "h-waiting",
            None,
            Some(limits.to_string()),
        )
        .await
        .unwrap();
    registry.claim_next_build().await.unwrap().expect("claim");
    registry
        .mark_build_success(waiting, Vec::new())
        .await
        .unwrap();
    let checked = upload_and_build(&registry, "checked", "1", "h-checked").await;
    let marked = upload_and_build(&registry, "marked", "1", "h-marked").await;
    async fn listed(
        registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
    ) -> std::collections::HashMap<Uuid, u32> {
        registry
            .list_packages_to_check_interface(10)
            .await
            .unwrap()
            .into_iter()
            .map(|p| (p.id, p.fetch_failures))
            .collect()
    }
    assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 3);

    for id in [waiting, checked, marked] {
        assert!(
            registry
                .record_fetch_failure(id, 2, Duration::from_secs(3600))
                .await
                .unwrap()
        );
        assert_eq!(fetch_state(&registry, id).await, (2, true));
    }
    assert!(listed(&registry).await.is_empty());
    assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 0);
    assert!(
        maintenance_build_limits(&registry.database)
            .await
            .unwrap()
            .is_empty()
    );

    // The wait ends.
    for id in [waiting, checked, marked] {
        assert!(
            registry
                .defer_interface_check(id, Duration::ZERO)
                .await
                .unwrap()
        );
    }
    assert_eq!(
        listed(&registry).await,
        [(waiting, 2), (checked, 2), (marked, 2)].into()
    );
    assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 3);
    assert_eq!(
        maintenance_build_limits(&registry.database).await.unwrap(),
        vec![limits.to_string()]
    );

    // A wait with no failed fetch counted keeps the count.
    assert!(
        registry
            .defer_interface_check(waiting, Duration::from_secs(900))
            .await
            .unwrap()
    );
    assert_eq!(fetch_state(&registry, waiting).await, (2, true));
    assert!(!listed(&registry).await.contains_key(&waiting));

    // The end of the check clears both.
    registry.record_interface_current(waiting).await.unwrap();
    registry.record_interface_checked(checked).await.unwrap();
    registry
        .mark_needs_new_build(marked, None, "the reason")
        .await
        .unwrap();
    for id in [waiting, checked, marked] {
        assert_eq!(fetch_state(&registry, id).await, (0, false));
    }

    // A row not in service is not written.
    assert!(
        !registry
            .record_fetch_failure(Uuid::new_v4(), 1, Duration::ZERO)
            .await
            .unwrap()
    );
}

/// The list holds a package in service with no document until a describe
/// succeeds or fails for it. The build state does not change.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn test_undescribed_packages_are_listed_until_described_or_marked() {
    use crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION;

    let registry = create_test_registry().await;
    // Built the old way: no document.
    let ok_id = upload_and_build(&registry, "old-ok", "1", "h-old-ok").await;
    let bad_id = upload_and_build(&registry, "old-bad", "1", "h-old-bad").await;
    // A candidate that is not built is not listed.
    let pending_id = registry
        .insert_candidate(
            &Uuid::new_v4().to_string(),
            &sample_metadata("old-pending", "1"),
            "h-old-pending",
            None,
            None,
        )
        .await
        .unwrap();

    let listed: std::collections::HashSet<Uuid> = registry
        .list_undescribed_packages(10)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.id)
        .collect();
    assert_eq!(listed, std::collections::HashSet::from([ok_id, bad_id]));
    assert_eq!(
        registry.list_undescribed_packages(1).await.unwrap().len(),
        1
    );
    assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 2);

    // Neither write touches a row that is not built.
    assert!(
        !registry
            .store_package_description(pending_id, &sample_document("wf"))
            .await
            .unwrap()
    );
    assert!(
        !registry
            .store_describe_error(pending_id, "not built")
            .await
            .unwrap()
    );

    assert!(
        registry
            .store_package_description(ok_id, &sample_document("old_ok_workflow"))
            .await
            .unwrap()
    );
    assert!(
        registry
            .store_describe_error(bad_id, "the library does not load")
            .await
            .unwrap()
    );

    let ok = registry
        .get_package_description(ok_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        ok.document.expect("document").workflow_name,
        "old_ok_workflow"
    );
    assert!(ok.describe_error.is_none());

    let bad = registry
        .get_package_description(bad_id)
        .await
        .unwrap()
        .unwrap();
    assert!(bad.document.is_none());
    assert_eq!(bad.version, Some(PACKAGE_DESCRIPTION_VERSION));
    assert_eq!(
        bad.describe_error.as_deref(),
        Some("the library does not load")
    );

    // Both stay in service; the mark is on the inspect and versions reads.
    for (name, id) in [("old-ok", ok_id), ("old-bad", bad_id)] {
        assert_eq!(
            row_state(&registry, name, id).await,
            (false, "success".to_string())
        );
    }
    let inspected = registry
        .inspect_package_by_id(bad_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        inspected.describe_error.as_deref(),
        Some("the library does not load")
    );
    let versions = registry.list_package_versions("old-bad").await.unwrap();
    assert_eq!(
        versions[0].describe_error.as_deref(),
        Some("the library does not load")
    );

    assert!(
        registry
            .list_undescribed_packages(10)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 0);

    // A new build of the row with no document makes it "not described"
    // again: the document of the earlier bytes is gone.
    registry.request_recompile(ok_id).await.unwrap();
    registry.claim_next_build().await.unwrap().expect("claim");
    registry
        .mark_build_success(ok_id, Vec::new())
        .await
        .unwrap();
    let rebuilt = registry
        .get_package_description(ok_id)
        .await
        .unwrap()
        .unwrap();
    assert!(rebuilt.document.is_none() && rebuilt.version.is_none());
}

/// CLOACINA-T-1698: an operator pauses a workflow, not one version of it. A
/// new version takes the flag that the workflow has when it comes into
/// service.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_new_version_takes_the_pause_of_the_workflow() {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::UniversalUuid;

    let registry = create_test_registry().await;
    let candidate = |version: &'static str, prebuilt: Option<Vec<u8>>| {
        let registry = &registry;
        async move {
            registry
                .insert_candidate(
                    &Uuid::new_v4().to_string(),
                    &sample_metadata("pkg-p", version),
                    &format!("hash-{version}"),
                    prebuilt,
                    None,
                )
                .await
                .unwrap()
        }
    };
    let set = |paused: bool| {
        let registry = &registry;
        async move {
            registry
                .set_workflow_paused("pkg-p", paused)
                .await
                .unwrap()
                .unwrap()
        }
    };
    let build = |id: Uuid| {
        let registry = &registry;
        async move {
            assert_eq!(registry.claim_next_build().await.unwrap().unwrap().id, id);
            registry.mark_build_success(id, Vec::new()).await.unwrap();
        }
    };

    upload_and_build(&registry, "pkg-p", "1", "hash-1").await;
    set(true).await;
    let id_v2 = upload_and_build(&registry, "pkg-p", "2", "hash-2").await;
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!((list.len(), list[0].id), (1, id_v2));
    assert!(list[0].paused, "the new version of a paused workflow");
    let versions = registry.list_package_versions("pkg-p").await.unwrap();
    assert_eq!(versions.len(), 2);

    // The resume works on the new version, and holds for the next one.
    assert_eq!(set(false).await, id_v2);
    upload_and_build(&registry, "pkg-p", "3", "hash-3").await;
    assert!(!registry.is_workflow_paused("pkg-p").await.unwrap());

    // A pause and a resume during the build count.
    let id_v4 = candidate("4", None).await;
    set(true).await;
    build(id_v4).await;
    assert!(registry.is_workflow_paused("pkg-p").await.unwrap());
    let id_v5 = candidate("5", None).await;
    set(false).await;
    build(id_v5).await;
    assert!(
        !registry.is_workflow_paused("pkg-p").await.unwrap(),
        "resumed while version 5 was built"
    );

    // A version that needs no build comes into service at the upload.
    set(true).await;
    let id_v6 = candidate("6", Some(vec![1])).await;
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!((list[0].id, list[0].paused), (id_v6, true));

    // Version 6 does not load. The operator resumed the workflow before the
    // server went back.
    set(false).await;
    assert!(
        registry
            .return_to_package_version(id_v6, id_v5, "no")
            .await
            .unwrap()
    );
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!((list[0].id, list[0].paused), (id_v5, false));

    // Version 5 is paused and waits for a rebuild when version 7 arrives.
    set(true).await;
    let dal = registry.dal();
    crate::interact_on_backend!(dal, |conn| {
        diesel::update(workflow_packages::table.find(UniversalUuid(id_v5)))
            .set(workflow_packages::build_status.eq("pending"))
            .execute(conn)
    })
    .unwrap();
    let id_v7 = candidate("7", None).await;
    build(id_v7).await;
    let list = registry.list_all_packages().await.unwrap();
    assert_eq!((list[0].id, list[0].paused), (id_v7, true));
}
