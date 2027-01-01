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

//! The unit tests of `from_document`.

use super::*;
use crate::registry::reconciler::{PackageLoadMode, ReconcilerConfig};
use crate::registry::traits::WorkflowRegistry;
use crate::registry::types::{LoadedWorkflow, WorkflowPackageId};
use async_trait::async_trait;
use cloacina_workflow_plugin::{ReactorPackageMetadata, TriggerPackageMetadata};
use std::sync::Mutex;

/// A task list in the form that `persist_task_graph` takes.
type TaskGraph = Vec<(String, Vec<String>)>;

/// A registry that holds one stored document. It records the refusals and
/// the task graph that a load writes.
#[derive(Default)]
struct DocumentRegistry {
    stored: Mutex<Option<StoredDescription>>,
    refused: Mutex<Vec<(WorkflowPackageId, String)>>,
    task_graphs: Mutex<Vec<(WorkflowPackageId, TaskGraph)>>,
    /// CLOACINA-T-1119: the revoke marker, the answer of the check after a
    /// revoke (`None`: a check that cannot run), and a count of the checks.
    revoke_marker: Mutex<Option<crate::registry::traits::SignerRevokeMarker>>,
    recheck: Mutex<Option<&'static str>>,
    rechecks: Mutex<usize>,
}

#[async_trait]
impl WorkflowRegistry for DocumentRegistry {
    async fn register_workflow(
        &mut self,
        _package_data: Vec<u8>,
    ) -> Result<WorkflowPackageId, RegistryError> {
        unimplemented!("stub")
    }
    async fn get_workflow(
        &self,
        _package_name: &str,
        _version: &str,
    ) -> Result<Option<LoadedWorkflow>, RegistryError> {
        Ok(None)
    }
    async fn list_workflows(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
        Ok(vec![])
    }
    async fn unregister_workflow(
        &mut self,
        _package_name: &str,
        _version: &str,
    ) -> Result<(), RegistryError> {
        Ok(())
    }
    async fn refuse_package(
        &self,
        package_id: WorkflowPackageId,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        self.refused
            .lock()
            .unwrap()
            .push((package_id, reason.to_string()));
        Ok(true)
    }
    async fn persist_task_graph(
        &self,
        package_id: WorkflowPackageId,
        tasks: Vec<(String, Vec<String>)>,
    ) -> Result<(), RegistryError> {
        self.task_graphs.lock().unwrap().push((package_id, tasks));
        Ok(())
    }
    async fn get_package_description(
        &self,
        _package_id: WorkflowPackageId,
    ) -> Result<Option<StoredDescription>, RegistryError> {
        Ok(self.stored.lock().unwrap().clone())
    }
    async fn signer_revoke_marker(
        &self,
        _org_ids: &[crate::UniversalUuid],
        _trust_database: Option<&crate::Database>,
    ) -> Result<Option<crate::registry::traits::SignerRevokeMarker>, RegistryError> {
        Ok(self.revoke_marker.lock().unwrap().clone())
    }
    async fn recheck_package_signature(
        &self,
        package_hash: &str,
        _org_ids: &[crate::UniversalUuid],
        _trust_database: Option<&crate::Database>,
    ) -> Result<
        Result<
            crate::registry::traits::LoadSignature,
            crate::registry::traits::LoadSignatureRefusal,
        >,
        RegistryError,
    > {
        *self.rechecks.lock().unwrap() += 1;
        match *self.recheck.lock().unwrap() {
            None => Err(RegistryError::Internal("database down".to_string())),
            Some("ok") => Ok(Ok(crate::registry::traits::LoadSignature {
                package_hash: package_hash.to_string(),
                signer_fingerprint: "fp-live".to_string(),
                trusted_by: crate::UniversalUuid::new_v4(),
            })),
            Some(code) => Ok(Err(crate::registry::traits::LoadSignatureRefusal {
                code,
                reason: format!("refused: {code}"),
                revoked_signer: (code == "revoked_signer").then(|| "fp-old".to_string()),
            })),
        }
    }
}

/// CLOACINA-T-1119: the check after a revoke. A check that cannot run
/// refuses nothing, and runs again at the next pass. An unchanged marker
/// checks nothing. A code that is not a revoke keeps the package. A
/// revoked signer refuses the package, with the fingerprint, and unloads it.
#[tokio::test]
async fn the_check_after_a_revoke_refuses_only_a_revoked_signer() {
    use crate::registry::traits::{LoadSignature, SignerRevokeMarker};

    let registry = Arc::new(DocumentRegistry::default());
    let schedules = Arc::new(Schedules::default());
    let mut reconciler = reconciler("acme", registry.clone(), schedules);
    reconciler.config.require_signatures = true;
    let meta = metadata("pkg");
    *registry.stored.lock().unwrap() = Some(stored(document("rust", vec![task("only", &[])])));
    load(&reconciler, &meta, "rust").await.expect("loads");
    reconciler.loaded_signatures.write().await.insert(
        meta.id,
        LoadSignature {
            package_hash: "hash-1".to_string(),
            signer_fingerprint: "fp-old".to_string(),
            trusted_by: crate::UniversalUuid::new_v4(),
        },
    );
    let marker = |n| SignerRevokeMarker {
        revoked_keys: n,
        revoked_trust_acls: 0,
        last_revoked_at: None,
    };
    let loaded = |r: &RegistryReconciler| {
        let runtime = r.runtime.clone().unwrap();
        runtime.get_workflow("wf").is_some()
    };

    // The first pass checks; the check cannot run: nothing is refused.
    *registry.revoke_marker.lock().unwrap() = Some(marker(0));
    assert!(reconciler.recheck_after_revoke().await.is_empty());
    assert_eq!(*registry.rechecks.lock().unwrap(), 1);
    assert!(loaded(&reconciler));
    // The marker was not taken, so the next pass checks again.
    *registry.recheck.lock().unwrap() = Some("ok");
    assert!(reconciler.recheck_after_revoke().await.is_empty());
    assert_eq!(*registry.rechecks.lock().unwrap(), 2);
    // The same marker: no check.
    assert!(reconciler.recheck_after_revoke().await.is_empty());
    assert_eq!(*registry.rechecks.lock().unwrap(), 2);

    // A revoke; an answer that is not a revoke leaves the package.
    *registry.revoke_marker.lock().unwrap() = Some(marker(1));
    *registry.recheck.lock().unwrap() = Some("missing_signature");
    assert!(reconciler.recheck_after_revoke().await.is_empty());
    assert!(loaded(&reconciler));
    assert!(registry.refused.lock().unwrap().is_empty());

    // Another revoke, of the signer: refused and unloaded.
    *registry.revoke_marker.lock().unwrap() = Some(marker(2));
    *registry.recheck.lock().unwrap() = Some("revoked_signer");
    assert_eq!(reconciler.recheck_after_revoke().await, vec![meta.id]);
    assert!(!loaded(&reconciler));
    assert!(reconciler.loaded_packages.read().await.is_empty());
    assert!(reconciler.loaded_signatures.read().await.is_empty());
    let refused = registry.refused.lock().unwrap().clone();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, meta.id);
    assert!(refused[0].1.contains("fp-old"), "{}", refused[0].1);

    // With signatures not required, nothing is read.
    reconciler.config.require_signatures = false;
    *registry.revoke_marker.lock().unwrap() = Some(marker(3));
    assert!(reconciler.recheck_after_revoke().await.is_empty());
    assert_eq!(*registry.rechecks.lock().unwrap(), 4);
}

/// CLOACINA-T-1639: the check after a revoke also refuses an earlier version
/// that a run still uses, and drops its tasks.
#[tokio::test]
async fn the_check_after_a_revoke_refuses_an_earlier_version() {
    use crate::registry::traits::{LoadSignature, SignerRevokeMarker};

    let registry = Arc::new(DocumentRegistry::default());
    let mut reconciler = reconciler("acme", registry.clone(), Arc::new(Schedules::default()));
    let meta = metadata("pkg");
    *registry.stored.lock().unwrap() = Some(stored(document("rust", vec![task("only", &[])])));
    load(&reconciler, &meta, "rust").await.expect("loads");
    reconciler.config.require_signatures = true;
    reconciler.config.package_load_mode = crate::registry::PackageLoadMode::InProcess;
    reconciler.loaded_signatures.write().await.insert(
        meta.id,
        LoadSignature {
            package_hash: "hash-1".to_string(),
            signer_fingerprint: "fp-old".to_string(),
            trusted_by: crate::UniversalUuid::new_v4(),
        },
    );
    let tasks = reconciler.loaded_packages.read().await[&meta.id]
        .task_namespaces
        .clone();
    reconciler.keep_tasks_for_runs(&meta, &tasks).await;
    reconciler.unload_package(meta.id).await.expect("unloads");
    assert_eq!(reconciler.earlier_version_names().len(), 1);

    *registry.revoke_marker.lock().unwrap() = Some(SignerRevokeMarker {
        revoked_keys: 1,
        revoked_trust_acls: 0,
        last_revoked_at: None,
    });
    *registry.recheck.lock().unwrap() = Some("revoked_signer");
    assert_eq!(reconciler.recheck_after_revoke().await, vec![meta.id]);
    assert!(reconciler.earlier_version_names().is_empty());
    assert_eq!(registry.refused.lock().unwrap()[0].0, meta.id);
}

/// A poll row in the form that the registrar gets: trigger, workflow,
/// interval in milliseconds, allow concurrent.
type PollRow = (String, String, i32, bool);

/// A cron registrar that records each schedule.
#[derive(Default)]
struct Schedules {
    cron: Mutex<Vec<(String, String, String)>>,
    poll: Mutex<Vec<PollRow>>,
}

#[async_trait]
impl super::super::CronWorkflowRegistrar for Schedules {
    async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
    ) -> Result<String, String> {
        let mut cron = self.cron.lock().unwrap();
        cron.push((
            workflow_name.to_string(),
            cron_expression.to_string(),
            timezone.to_string(),
        ));
        Ok(format!("schedule-{}", cron.len()))
    }
    async fn unregister_cron_workflow(&self, _schedule_id: &str) -> Result<(), String> {
        Ok(())
    }
    async fn register_poll_trigger(
        &self,
        trigger_name: &str,
        workflow_name: &str,
        poll_interval_ms: i32,
        allow_concurrent: bool,
    ) -> Result<String, String> {
        let mut poll = self.poll.lock().unwrap();
        poll.push((
            trigger_name.to_string(),
            workflow_name.to_string(),
            poll_interval_ms,
            allow_concurrent,
        ));
        Ok(format!("poll-{}", poll.len()))
    }
}

fn reconciler(
    tenant: &str,
    registry: Arc<DocumentRegistry>,
    schedules: Arc<Schedules>,
) -> RegistryReconciler {
    let config = ReconcilerConfig {
        default_tenant_id: tenant.to_string(),
        package_load_mode: PackageLoadMode::MetadataOnly,
        ..ReconcilerConfig::default()
    };
    let (_tx, rx) = tokio::sync::watch::channel(false);
    let mut reconciler = RegistryReconciler::new(registry, config, rx)
        .expect("create reconciler")
        .with_runtime(Arc::new(crate::Runtime::empty()))
        .with_cron_registrar(schedules);
    reconciler.placement_check = None;
    reconciler
}

fn metadata(package_name: &str) -> WorkflowMetadata {
    WorkflowMetadata {
        id: uuid::Uuid::new_v4(),
        registry_id: uuid::Uuid::new_v4(),
        workflow_name: "wf".to_string(),
        package_name: package_name.to_string(),
        version: "1.0.0".to_string(),
        description: None,
        author: None,
        tasks: vec![],
        task_graph: vec![],
        schedules: vec![],
        created_at: Utc::now(),
        updated_at: Utc::now(),
        paused: false,
        declared_params: vec![],
        declared_surfaces: vec![],
        workflow_triggers: vec![],
    }
}

fn manifest(language: &str) -> cloacina_workflow_plugin::CloacinaMetadata {
    cloacina_workflow_plugin::CloacinaMetadata {
        workflow_name: None,
        graph_name: None,
        language: language.to_string(),
        description: None,
        author: None,
        requires_python: None,
        entry_module: None,
        reaction_mode: None,
        input_strategy: None,
        accumulators: Vec::new(),
        providers: Default::default(),
        vendored: None,
        source: None,
        build: None,
    }
}

fn task(id: &str, deps: &[&str]) -> TaskDescription {
    TaskDescription {
        index: 0,
        id: id.to_string(),
        namespaced_id_template: format!("{{tenant}}::pkg::wf::{id}"),
        dependencies: deps.iter().map(|d| d.to_string()).collect(),
        description: String::new(),
        source_location: String::new(),
        trigger_rules: serde_json::json!({ "type": "Always" }),
        requires_handle: false,
        retry_policy: RetryPolicy::default(),
        timeout_seconds: None,
        pool: None,
        cpu: None,
        memory: None,
        inline: false,
        code_fingerprint: None,
        doc_what: None,
        doc_why: None,
        priority: None,
        workflow_priority: None,
    }
}

fn trigger(name: &str, cron: Option<&str>) -> TriggerPackageMetadata {
    TriggerPackageMetadata {
        name: name.to_string(),
        workflow_name: "wf".to_string(),
        package_name: "pkg".to_string(),
        poll_interval: "60s".to_string(),
        cron_expression: cron.map(str::to_string),
        allow_concurrent: false,
        timezone: Some("Europe/Paris".to_string()),
        catchup_policy: None,
        max_active_runs: None,
        member: None,
        poll_timeout: None,
    }
}

fn document(language: &str, tasks: Vec<TaskDescription>) -> PackageDescription {
    let mut value = serde_json::json!({
        "format_version": crate::registry::PACKAGE_DESCRIPTION_VERSION,
        "language": language,
        "described_by": "test",
        "package_name": "pkg",
        "workflow_name": "wf",
    });
    value["tasks"] = serde_json::to_value(tasks).unwrap();
    serde_json::from_value(value).unwrap()
}

fn stored(document: PackageDescription) -> StoredDescription {
    StoredDescription {
        version: Some(document.format_version),
        document: Some(document),
        describe_error: None,
    }
}

async fn load(
    reconciler: &RegistryReconciler,
    metadata: &WorkflowMetadata,
    language: &str,
) -> Result<Vec<String>, RegistryError> {
    let runtime = reconciler.runtime.as_ref().expect("a runtime");
    runtime.begin_load();
    let staged = reconciler
        .load_package_from_document(metadata, &manifest(language))
        .await;
    let parts = runtime.take_load();
    let staged = StagedPackage { parts, ..staged? };
    let missing = reconciler.missing_triggers(&staged);
    if !missing.is_empty() {
        return Err(RegistryReconciler::missing_triggers_error(
            metadata, &missing,
        ));
    }
    reconciler.put_into_service(staged).await?;
    let loaded = reconciler.loaded_packages.read().await;
    Ok(loaded[&metadata.id].schedule_ids.clone())
}

/// After a load from the document alone, the tasks, the workflow and the
/// cron schedule of a package exist, with the policies of each task.
#[tokio::test]
async fn tasks_workflow_and_schedules_are_registered_from_the_document() {
    let registry = Arc::new(DocumentRegistry::default());
    let schedules = Arc::new(Schedules::default());
    let reconciler = reconciler("acme", registry.clone(), schedules.clone());
    let meta = metadata("pkg");

    let mut load_task = task("load", &["extract"]);
    load_task.retry_policy = RetryPolicy::builder().max_attempts(0).build();
    load_task.timeout_seconds = Some(600);
    load_task.pool = Some("large".to_string());
    load_task.memory = Some("8Gi".to_string());
    load_task.trigger_rules = serde_json::json!({ "type": "All", "conditions": [] });
    load_task.requires_handle = true;
    let mut doc = document("rust", vec![task("extract", &[]), load_task]);
    doc.triggers = vec![trigger("nightly", Some("0 2 * * *"))];
    *registry.stored.lock().unwrap() = Some(stored(doc));

    let ids = load(&reconciler, &meta, "rust").await.expect("loads");
    assert_eq!(ids, vec!["schedule-1".to_string()]);
    assert_eq!(
        schedules.cron.lock().unwrap().as_slice(),
        &[(
            "wf".to_string(),
            "0 2 * * *".to_string(),
            "Europe/Paris".to_string()
        )]
    );

    let runtime = reconciler.runtime.clone().unwrap();
    let ns = TaskNamespace::new("acme", "pkg", "wf", "load");
    let loaded = runtime.get_task(&ns).expect("task registered");
    assert_eq!(loaded.retry_policy().max_attempts, 0);
    assert_eq!(loaded.timeout(), Some(Duration::from_secs(600)));
    assert_eq!(loaded.placement().pool_name(), "large");
    assert_eq!(loaded.trigger_rules()["type"], "All");
    assert!(loaded.requires_handle());
    assert_eq!(
        loaded.dependencies(),
        &[TaskNamespace::new("acme", "pkg", "wf", "extract")]
    );

    let workflow = runtime.get_workflow("wf").expect("workflow registered");
    assert_eq!(workflow.topological_sort().unwrap().len(), 2);

    // A task with no code fails with where it runs.
    let err = loaded
        .execute(Context::new())
        .await
        .expect_err("no code in this process");
    assert!(err.to_string().contains("runs only on the tenant's agents"));

    let loaded_packages = reconciler.loaded_packages.read().await;
    let state = loaded_packages.get(&meta.id).expect("tracked");
    assert_eq!(state.task_namespaces.len(), 2);
    assert_eq!(state.workflow_name.as_deref(), Some("wf"));
    assert!(registry.refused.lock().unwrap().is_empty());
    drop(loaded_packages);

    // CLOACINA-T-1137: each task carries the version it was loaded from,
    // until the package is unloaded.
    assert_eq!(
        runtime.task_version(&ns),
        Some(crate::runtime::LoadedTaskVersion {
            package_id: meta.id,
            version: meta.version.clone(),
        })
    );
    reconciler.unload_package(meta.id).await.expect("unload");
    assert_eq!(runtime.task_version(&ns), None);
}

/// A package of `public` loads in the same way as a package of a named tenant.
#[tokio::test]
async fn a_package_of_public_loads_the_same_way() {
    for tenant in ["public", "acme"] {
        let registry = Arc::new(DocumentRegistry::default());
        let reconciler = reconciler(tenant, registry.clone(), Arc::default());
        let meta = metadata("pkg");
        *registry.stored.lock().unwrap() = Some(stored(document("rust", vec![task("only", &[])])));
        load(&reconciler, &meta, "rust").await.expect("loads");
        let runtime = reconciler.runtime.clone().unwrap();
        let loaded = runtime
            .get_task(&TaskNamespace::new(tenant, "pkg", "wf", "only"))
            .expect("task registered");
        assert!(
            loaded
                .execute(Context::new())
                .await
                .unwrap_err()
                .to_string()
                .contains("runs only on the tenant's agents"),
            "tenant {tenant}"
        );
    }
}

/// A package with no document, or one that its compiler could not describe,
/// does not load, and its row does not change.
#[tokio::test]
async fn a_package_with_no_document_does_not_load() {
    let registry = Arc::new(DocumentRegistry::default());
    let reconciler = reconciler("acme", registry.clone(), Arc::default());
    let meta = metadata("pkg");

    let err = load(&reconciler, &meta, "rust").await.unwrap_err();
    assert!(
        err.to_string().contains("has no metadata document yet"),
        "{err}"
    );

    *registry.stored.lock().unwrap() = Some(StoredDescription {
        document: None,
        version: Some(1),
        describe_error: Some("the library does not load".to_string()),
    });
    let err = load(&reconciler, &meta, "rust").await.unwrap_err();
    let text = err.to_string();
    assert!(text.contains("could not describe it"), "{text}");
    assert!(text.contains("the library does not load"), "{text}");

    assert!(registry.refused.lock().unwrap().is_empty());
    assert!(reconciler.loaded_packages.read().await.is_empty());
    assert!(
        reconciler
            .runtime
            .clone()
            .unwrap()
            .task_namespaces()
            .is_empty()
    );
}

/// A package with a poll trigger loads from its document (CLOACINA-T-1077).
/// The trigger is a `DispatchedTrigger` with no code. Its schedule row has
/// the interval of the document, and its poll asks the dispatcher of the
/// runner. The unload removes the trigger.
#[tokio::test]
async fn a_poll_trigger_loads_and_polls_through_the_dispatcher() {
    let registry = Arc::new(DocumentRegistry::default());
    let schedules = Arc::new(Schedules::default());
    let mut reconciler = reconciler("acme", registry.clone(), schedules.clone());
    let slot = crate::trigger::empty_poll_dispatcher_slot();
    reconciler.set_poll_dispatcher_slot(slot.clone());
    let meta = metadata("pkg");
    let mut doc = document("rust", vec![task("t", &[])]);
    let mut poll = trigger("watch_inbox", None);
    poll.poll_interval = "15s".to_string();
    poll.allow_concurrent = true;
    doc.triggers = vec![trigger("nightly", Some("0 2 * * *")), poll];
    *registry.stored.lock().unwrap() = Some(stored(doc));

    let ids = load(&reconciler, &meta, "rust").await.expect("loads");
    assert!(registry.refused.lock().unwrap().is_empty());
    assert_eq!(ids.len(), 2, "a cron row and a poll row: {ids:?}");
    assert_eq!(
        schedules.poll.lock().unwrap().as_slice(),
        &[("watch_inbox".to_string(), "wf".to_string(), 15_000, true)]
    );

    let runtime = reconciler.runtime.clone().unwrap();
    let trigger = runtime.get_trigger("watch_inbox").expect("registered");
    assert_eq!(trigger.poll_interval(), Duration::from_secs(15));
    assert!(trigger.allow_concurrent());
    assert_eq!(trigger.workflow_name(), "wf");

    // No dispatcher: the poll fails with where it runs.
    let err = trigger.poll().await.unwrap_err();
    assert!(
        err.to_string().contains("runs only on the tenant's agents"),
        "{err}"
    );

    // A dispatcher set later gets the request with the tenant and the
    // package version.
    struct Seen(Mutex<Vec<crate::trigger::PollRequest>>);
    #[async_trait]
    impl crate::trigger::PollDispatcher for Seen {
        async fn poll(
            &self,
            request: &crate::trigger::PollRequest,
        ) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
            self.0.lock().unwrap().push(request.clone());
            Ok(cloacina_workflow::TriggerResult::Fire(None))
        }
        fn wait(&self) -> Duration {
            Duration::from_secs(40)
        }
    }
    let seen = Arc::new(Seen(Mutex::new(Vec::new())));
    *slot.write().unwrap() = Some(seen.clone());
    assert!(trigger.poll().await.unwrap().should_fire());
    assert_eq!(trigger.poll_wait(), Some(Duration::from_secs(40)));
    let request = seen.0.lock().unwrap()[0].clone();
    assert_eq!(request.tenant_id, "acme");
    assert_eq!(request.package_name, "pkg");
    assert_eq!(request.package_version, "1.0.0");
    assert_eq!(request.trigger_name, "watch_inbox");
    // A trigger that sets no `poll_timeout` has no limit of its own.
    assert_eq!(request.poll_timeout, None);

    let state = reconciler
        .loaded_packages
        .read()
        .await
        .get(&meta.id)
        .cloned()
        .expect("tracked");
    assert_eq!(state.trigger_names, vec!["watch_inbox".to_string()]);
    reconciler.unload_package(meta.id).await.expect("unload");
    assert!(runtime.get_trigger("watch_inbox").is_none());
}

/// A trigger sends its poll limit with each poll. The limit of a provider
/// member is its `poll_timeout`, or 60 s (CLOACINA-T-1306). A trigger function
/// sends its `poll_timeout`, if it has one (CLOACINA-T-1495).
#[tokio::test]
async fn a_trigger_sends_its_poll_limit() {
    let registry = Arc::new(DocumentRegistry::default());
    let schedules = Arc::new(Schedules::default());
    let mut reconciler = reconciler("acme", registry.clone(), schedules.clone());
    let slot = crate::trigger::empty_poll_dispatcher_slot();
    reconciler.set_poll_dispatcher_slot(slot.clone());
    let member = cloacina_workflow_plugin::ProviderMemberRef {
        from: "cloacina-provider-sensor@0.1.0".to_string(),
        constructor: "file_present".to_string(),
        config: vec![],
        grants: vec![],
    };
    let mut plain = trigger("plain_member", None);
    plain.member = Some(member.clone());
    let mut slow = trigger("slow_member", None);
    slow.member = Some(member);
    slow.poll_timeout = Some("90000ms".to_string());
    let mut doc = document("rust", vec![task("t", &[])]);
    let mut function = trigger("slow_function", None);
    function.poll_timeout = Some("120000ms".to_string());
    doc.triggers = vec![plain, slow, function];
    *registry.stored.lock().unwrap() = Some(stored(doc));
    load(&reconciler, &metadata("pkg"), "rust")
        .await
        .expect("loads");

    struct Seen(Mutex<Vec<crate::trigger::PollRequest>>);
    #[async_trait]
    impl crate::trigger::PollDispatcher for Seen {
        async fn poll(
            &self,
            request: &crate::trigger::PollRequest,
        ) -> Result<cloacina_workflow::TriggerResult, cloacina_workflow::TriggerError> {
            self.0.lock().unwrap().push(request.clone());
            Ok(cloacina_workflow::TriggerResult::Skip)
        }
        fn wait(&self) -> Duration {
            Duration::from_secs(40)
        }
    }
    let seen = Arc::new(Seen(Mutex::new(Vec::new())));
    *slot.write().unwrap() = Some(seen.clone());
    let runtime = reconciler.runtime.clone().unwrap();
    for name in ["plain_member", "slow_member", "slow_function"] {
        runtime.get_trigger(name).unwrap().poll().await.unwrap();
    }
    let seen = seen.0.lock().unwrap();
    assert_eq!(seen[0].poll_timeout, Some(Duration::from_secs(60)));
    assert_eq!(seen[1].poll_timeout, Some(Duration::from_secs(90)));
    assert_eq!(seen[2].poll_timeout, Some(Duration::from_secs(120)));
}

/// A plain Python workflow loads from its document, and the load writes
/// its task graph.
#[tokio::test]
async fn a_plain_python_workflow_loads_from_the_document() {
    let registry = Arc::new(DocumentRegistry::default());
    let reconciler = reconciler("acme", registry.clone(), Arc::default());

    let plain = metadata("plain");
    *registry.stored.lock().unwrap() = Some(stored(document(
        "python",
        vec![task("a", &[]), task("b", &["a"])],
    )));
    load(&reconciler, &plain, "python").await.expect("loads");
    let graphs = registry.task_graphs.lock().unwrap();
    assert_eq!(graphs.len(), 1);
    assert_eq!(graphs[0].0, plain.id);
    assert_eq!(graphs[0].1[1], ("b".to_string(), vec!["a".to_string()]));
    let runtime = reconciler.runtime.clone().unwrap();
    assert!(runtime.get_workflow("wf").is_some());
}

// -----------------------------------------------------------------------
// CLOACINA-T-1078: the reactive layer from a document of format 2
// -----------------------------------------------------------------------

use crate::computation_graph::scheduler::ComputationGraphScheduler;
use crate::reactor::endpoints::EndpointRegistry;
use cloacina_workflow_plugin::GraphPackageMetadata;
use cloacina_workflow_plugin::types::AccumulatorDeclarationEntry;

fn reconciler_with_graphs(
    registry: Arc<DocumentRegistry>,
) -> (RegistryReconciler, Arc<ComputationGraphScheduler>) {
    let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
    let reconciler =
        reconciler("acme", registry, Arc::default()).with_graph_scheduler(scheduler.clone());
    (reconciler, scheduler)
}

fn accumulator(name: &str, kind: &str, config: &[(&str, &str)]) -> AccumulatorDeclarationEntry {
    AccumulatorDeclarationEntry {
        name: name.to_string(),
        accumulator_type: kind.to_string(),
        config: config
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

/// The reactor and the graph of a Python package, as the describe child
/// writes them for `demo-py-graph` and `demo-py-state`.
fn python_graph_document(accumulators: Vec<AccumulatorDeclarationEntry>) -> PackageDescription {
    let mut doc = document("python", vec![]);
    doc.workflow_name = String::new();
    doc.reactors = vec![ReactorPackageMetadata {
        name: "rx".to_string(),
        package_name: "pkg".to_string(),
        reaction_mode: "when_any".to_string(),
        accumulators: accumulators.clone(),
        criteria_accumulators: vec![],
        member: None,
    }];
    doc.graph = Some(GraphPackageMetadata {
        graph_name: "py_graph".to_string(),
        package_name: "pkg".to_string(),
        reaction_mode: "when_any".to_string(),
        input_strategy: "latest".to_string(),
        accumulators,
        trigger_reactor: Some("rx".to_string()),
        graph_data_json: None,
    });
    doc
}

/// With no graph runner (CLOACINA-A-0024), the reconciler refuses a
/// package with a reactor and a graph. It records the reason and loads
/// no part of the package.
#[tokio::test]
async fn with_no_reactor_host_a_package_with_a_reactor_is_refused() {
    let registry = Arc::new(DocumentRegistry::default());
    let (reconciler, scheduler) = reconciler_with_graphs(registry.clone());
    let meta = metadata("pkg");
    *registry.stored.lock().unwrap() = Some(stored(python_graph_document(vec![accumulator(
        "alpha",
        "passthrough",
        &[],
    )])));

    let err = load(&reconciler, &meta, "python")
        .await
        .expect_err("refused");
    assert!(err.to_string().contains("graph runner"), "{err}");
    let refused = registry.refused.lock().unwrap().clone();
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(scheduler.list_reactors().await.is_empty());
    assert!(scheduler.list_graphs().await.is_empty());
    assert!(reconciler.loaded_packages.read().await.is_empty());
}

/// Records the requests to a reactor host, in place of the host of the server.
#[derive(Default)]
struct HostCalls {
    assigned: Mutex<Vec<(String, crate::reactor::host::HostedReactorPart)>>,
    removed: Mutex<Vec<(String, String)>>,
}

#[async_trait::async_trait]
impl crate::reactor::host::ReactorHost for HostCalls {
    async fn assign(
        &self,
        tenant: &str,
        part: crate::reactor::host::HostedReactorPart,
    ) -> Result<(), String> {
        self.assigned
            .lock()
            .unwrap()
            .push((tenant.to_string(), part));
        Ok(())
    }

    async fn remove_package(&self, tenant: &str, package_name: &str) -> Result<(), String> {
        self.removed
            .lock()
            .unwrap()
            .push((tenant.to_string(), package_name.to_string()));
        Ok(())
    }
}

/// With a reactor host (CLOACINA-T-1317), the reconciler gives the reactor
/// and its graph to the host as one part, with the manifest applied. It
/// loads no part of them into the scheduler of this process. The unload
/// removes the package from the host.
#[tokio::test]
async fn with_a_reactor_host_the_reactors_go_to_the_host_and_not_to_the_scheduler() {
    let registry = Arc::new(DocumentRegistry::default());
    let (mut reconciler, scheduler) = reconciler_with_graphs(registry.clone());
    let host = Arc::new(HostCalls::default());
    reconciler.set_reactor_host(Some(host.clone()));
    let meta = metadata("pkg");
    *registry.stored.lock().unwrap() = Some(stored(python_graph_document(vec![
        accumulator("alpha", "passthrough", &[]),
        accumulator("window", "state", &[("capacity", "5")]),
    ])));

    load(&reconciler, &meta, "python").await.expect("loads");
    assert!(registry.refused.lock().unwrap().is_empty());
    assert!(scheduler.list_reactors().await.is_empty());
    assert!(scheduler.list_graphs().await.is_empty());

    let assigned = host.assigned.lock().unwrap().clone();
    assert_eq!(assigned.len(), 1, "one part: the reactor with its graph");
    let (tenant, part) = &assigned[0];
    assert_eq!(tenant, "acme");
    assert_eq!(part.reactor_name, "rx");
    assert_eq!(
        (part.package_name.as_str(), part.package_version.as_str()),
        ("pkg", "1.0.0")
    );
    assert!(part.reactor.is_some());
    let graph = part.graph.as_ref().expect("the graph bound to rx");
    assert_eq!(graph.graph_name, "py_graph");
    assert!(part.declares_reactor());

    // The package is tracked as before, so its unload finds it.
    {
        let loaded = reconciler.loaded_packages.read().await;
        let state = loaded.get(&meta.id).expect("tracked");
        assert_eq!(state.graph_name.as_deref(), Some("py_graph"));
        assert_eq!(state.reactor_names, vec!["rx"]);
    }
    reconciler.unload_package(meta.id).await.expect("unload");
    assert_eq!(
        host.removed.lock().unwrap().clone(),
        vec![("acme".to_string(), "pkg".to_string())]
    );
}

/// CLOACINA-T-1378: the reconciler does not refuse a Rust package with a
/// polling accumulator. Its reactor goes to the host with the type and the
/// interval of the accumulator, as for a Python package. The worker process
/// runs the poll function.
#[tokio::test]
async fn a_rust_package_with_a_polling_accumulator_goes_to_the_host() {
    for language in ["rust", "python"] {
        let registry = Arc::new(DocumentRegistry::default());
        let (mut reconciler, _scheduler) = reconciler_with_graphs(registry.clone());
        let host = Arc::new(HostCalls::default());
        reconciler.set_reactor_host(Some(host.clone()));
        let mut document = python_graph_document(vec![
            accumulator("alpha", "passthrough", &[]),
            accumulator("rate", "polling", &[("interval", "5s")]),
        ]);
        document.language = language.to_string();
        *registry.stored.lock().unwrap() = Some(stored(document));

        load(&reconciler, &metadata("pkg"), language)
            .await
            .unwrap_or_else(|e| panic!("a {language} polling accumulator loads: {e}"));
        assert!(registry.refused.lock().unwrap().is_empty(), "{language}");
        let assigned = host.assigned.lock().unwrap().clone();
        assert_eq!(assigned.len(), 1, "{language}");
        let reactor = assigned[0].1.reactor.as_ref().expect("the reactor");
        let rate = reactor
            .accumulators
            .iter()
            .find(|a| a.name == "rate")
            .expect("the polling accumulator");
        assert_eq!(rate.accumulator_type, "polling");
        assert_eq!(rate.config.get("interval").map(String::as_str), Some("5s"));
    }
}

/// A graph with no reactor of a different name gets a part for its own
/// reactor (CLOACINA-T-1317).
#[tokio::test]
async fn a_graph_with_its_own_reactor_is_handed_to_the_host_under_that_reactor() {
    let registry = Arc::new(DocumentRegistry::default());
    let (mut reconciler, _scheduler) = reconciler_with_graphs(registry.clone());
    let host = Arc::new(HostCalls::default());
    reconciler.set_reactor_host(Some(host.clone()));
    let mut doc = python_graph_document(vec![accumulator("alpha", "passthrough", &[])]);
    doc.reactors.clear();
    doc.graph.as_mut().unwrap().trigger_reactor = None;
    *registry.stored.lock().unwrap() = Some(stored(doc));

    load(&reconciler, &metadata("pkg"), "python")
        .await
        .expect("loads");
    let assigned = host.assigned.lock().unwrap().clone();
    assert_eq!(assigned.len(), 1);
    assert_eq!(assigned[0].1.reactor_name, "__Reactor_py_graph");
    assert!(assigned[0].1.reactor.is_none());
    assert!(assigned[0].1.declares_reactor());
}

/// A constructor-node task of a provider loads from the document. The
/// task runs on the agents of the tenant.
#[tokio::test]
async fn a_native_provider_of_a_constructor_node_alone_loads() {
    let registry = Arc::new(DocumentRegistry::default());
    let reconciler = reconciler("acme", registry.clone(), Arc::default());
    let meta = metadata("pkg");
    let mut doc = document("rust", vec![task("after", &["reader"])]);
    doc.constructors = vec![cloacina_workflow_plugin::ConstructorPackageMetadata {
        workflow: "wf".to_string(),
        id: "reader".to_string(),
        from: "cloacina-provider-fs".to_string(),
        constructor: "read_file".to_string(),
        config: vec![],
        grants: vec![],
        dependencies: vec![],
    }];
    *registry.stored.lock().unwrap() = Some(stored(doc.clone()));
    load(&reconciler, &meta, "rust").await.expect("loads");
    let runtime = reconciler.runtime.clone().unwrap();
    assert!(
        runtime
            .get_task(&TaskNamespace::new("acme", "pkg", "wf", "reader"))
            .is_some()
    );
    assert!(registry.refused.lock().unwrap().is_empty());
    // CLOACINA-T-1371: the stored task list has the node, so a dispatch
    // finds its dependencies.
    let graphs = registry.task_graphs.lock().unwrap();
    assert_eq!(graphs.len(), 1);
    assert!(
        graphs[0].1.contains(&("reader".to_string(), vec![])),
        "{:?}",
        graphs[0].1
    );
    assert!(
        graphs[0]
            .1
            .contains(&("after".to_string(), vec!["reader".to_string()])),
        "{:?}",
        graphs[0].1
    );
}

/// A Python constructor node is a task of the document and also a
/// declaration. The load registers it once.
#[tokio::test]
async fn a_python_constructor_node_is_registered_once() {
    let registry = Arc::new(DocumentRegistry::default());
    let reconciler = reconciler("acme", registry.clone(), Arc::default());
    let meta = metadata("pkg");
    let mut doc = document(
        "python",
        vec![task("reader", &[]), task("echo", &["reader"])],
    );
    doc.constructors = vec![cloacina_workflow_plugin::ConstructorPackageMetadata {
        workflow: "wf".to_string(),
        id: "reader".to_string(),
        from: "cloacina-provider-fs".to_string(),
        constructor: "read_file".to_string(),
        config: vec![],
        grants: vec![],
        dependencies: vec![],
    }];
    *registry.stored.lock().unwrap() = Some(stored(doc));
    load(&reconciler, &meta, "python").await.expect("loads");
    let loaded = reconciler.loaded_packages.read().await;
    assert_eq!(loaded.get(&meta.id).unwrap().task_namespaces.len(), 2);
}

/// A passthrough accumulator for the live reactor of the subscription
/// test.
#[cfg(feature = "sqlite")]
struct PassthroughFactory;

#[cfg(feature = "sqlite")]
impl crate::computation_graph::scheduler::AccumulatorFactory for PassthroughFactory {
    fn spawn(
        &self,
        name: String,
        boundary_tx: tokio::sync::mpsc::Sender<(
            crate::computation_graph::types::SourceName,
            Vec<u8>,
        )>,
        shutdown_rx: tokio::sync::watch::Receiver<bool>,
        config: crate::computation_graph::scheduler::AccumulatorSpawnConfig,
    ) -> (
        tokio::sync::mpsc::Sender<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        use crate::accumulator::{
            AccumulatorContext, AccumulatorRuntimeConfig, BoundarySender, accumulator_runtime,
        };
        struct Passthrough;
        #[async_trait]
        impl crate::accumulator::Accumulator for Passthrough {
            type Output = Vec<u8>;
            fn process(&mut self, event: Vec<u8>) -> Option<Vec<u8>> {
                Some(event)
            }
        }
        let (socket_tx, socket_rx) = tokio::sync::mpsc::channel(8);
        let ctx = AccumulatorContext {
            output: BoundarySender::new(
                boundary_tx,
                crate::computation_graph::types::SourceName::new(&name),
            ),
            name,
            shutdown: shutdown_rx,
            checkpoint: None,
            health: config.health_tx,
        };
        let handle = tokio::spawn(accumulator_runtime(
            Passthrough,
            ctx,
            socket_rx,
            AccumulatorRuntimeConfig::default(),
        ));
        (socket_tx, handle)
    }
}

/// CLOACINA-T-1224: a packaged workflow that declares
/// `triggers = [reactor("pricing")]` gets its subscription row at load.
/// When a live reactor fires, the workflow starts. The unload pass removes
/// the row. A row from the API (for a different workflow) stays.
#[cfg(feature = "sqlite")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_declared_reactor_subscription_is_written_at_load_fires_and_goes_at_unload() {
    use crate::computation_graph::scheduler::{AccumulatorDeclaration, ComputationGraphScheduler};
    use crate::reactor::endpoints::{EndpointRegistry, EndpointScope};
    use crate::reactor::runtime::{InputStrategy, ManualCommand, ReactionMode};
    use crate::runner::{DalReactorSubscriptionRegistrar, DefaultRunner};

    let dir = tempfile::tempdir().expect("temp dir");
    let url = format!("sqlite://{}", dir.path().join("t1224.db").display());
    let registry = Arc::new(DocumentRegistry::default());
    let reconciler = reconciler("public", registry.clone(), Arc::default());
    let runtime = reconciler.runtime.clone().expect("runtime");
    let runner = DefaultRunner::builder()
        .database_url(&url)
        .runtime_arc(runtime)
        .build()
        .await
        .expect("runner");
    let reconciler = reconciler.with_subscription_registrar(Arc::new(
        DalReactorSubscriptionRegistrar::new(runner.database().clone()),
    ));

    let endpoints = EndpointRegistry::new();
    let scheduler = Arc::new(ComputationGraphScheduler::new(endpoints.clone()));
    runner.set_graph_scheduler(scheduler.clone()).await;
    scheduler
        .load_reactor(
            "pricing".to_string(),
            vec![AccumulatorDeclaration {
                name: "quote".to_string(),
                factory: Arc::new(PassthroughFactory),
            }],
            ReactionMode::WhenAny,
            InputStrategy::Latest,
            None,
            vec![],
            None,
        )
        .await
        .expect("load reactor");

    // An operator's subscription of another workflow to the reactor.
    runner
        .subscribe_workflow_to_reactor("pricing", "other_wf", None, None)
        .await
        .expect("api subscribe");

    let meta = metadata("pkg");
    let mut doc = document("rust", vec![task("count", &[])]);
    doc.workflow_reactor_subscriptions = vec![cloacina_workflow_plugin::ReactorSubscriptionDecl {
        reactor: "pricing".to_string(),
        when: None,
    }];
    *registry.stored.lock().unwrap() = Some(stored(doc));
    let loaded = load(&reconciler, &meta, "rust").await;

    async fn rows(runner: &DefaultRunner) -> Vec<(String, String, String)> {
        let mut rows: Vec<(String, String, String)> = runner
            .list_reactor_subscriptions(None)
            .await
            .expect("list")
            .into_iter()
            .map(|r| (r.reactor_name, r.workflow_name, r.source))
            .collect();
        rows.sort();
        rows
    }
    let after_load = rows(&runner).await;

    endpoints
        .send_to_reactor("pricing", EndpointScope::of(None), ManualCommand::ForceFire)
        .await
        .expect("force fire");
    let dal = crate::dal::DAL::new(runner.database().clone());
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut started = 0usize;
    while std::time::Instant::now() < deadline {
        started = dal
            .workflow_execution()
            .list_recent(50)
            .await
            .expect("executions")
            .iter()
            .filter(|e| e.workflow_name == "wf")
            .count();
        if started > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // The package is gone from the registry: the pass unloads it.
    let pass = reconciler.reconcile().await;
    let after_unload = rows(&runner).await;

    scheduler.shutdown_all().await;
    runner.shutdown().await.expect("runner shutdown");

    loaded.expect("loads");
    assert_eq!(
        after_load,
        vec![
            (
                "pricing".to_string(),
                "other_wf".to_string(),
                "api".to_string()
            ),
            (
                "pricing".to_string(),
                "wf".to_string(),
                "package".to_string()
            ),
        ],
        "the load writes the declared subscription as a package row"
    );
    assert!(
        started >= 1,
        "a fire of the reactor starts the subscribed workflow"
    );
    assert_eq!(pass.expect("pass").packages_unloaded, vec![meta.id]);
    assert_eq!(
        after_unload,
        vec![(
            "pricing".to_string(),
            "other_wf".to_string(),
            "api".to_string()
        )],
        "the unload removes the package row and keeps the API row"
    );
}
