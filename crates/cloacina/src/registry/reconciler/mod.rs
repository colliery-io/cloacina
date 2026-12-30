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

//! # Registry Reconciler
//!
//! The registry reconciler makes the in-memory task and workflow registries
//! agree with the stored workflow registry. It makes sure that:
//!
//! - it loads each package of the database into the global registries;
//! - it unloads each package that the database no longer holds;
//! - a restart loads all registered packages again;
//! - a package can load and unload while the process runs.
//!
//! ## Key Components
//!
//! - `RegistryReconciler`: the reconcile service.
//! - `ReconcilerConfig`: the configuration of the reconcile behavior.
//! - `ReconcileResult`: the result of one reconcile pass.
//! - `PackageState`: the state of one loaded package.

mod earlier_version;
mod from_document;
mod load_state;
mod loading;
mod run_versions;

pub(crate) use run_versions::ReconcilerSlot;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Interval, interval};
use tracing::{debug, error, info, warn};

use crate::computation_graph::scheduler::ComputationGraphScheduler;
use crate::registry::error::RegistryError;
use crate::registry::loader::package_loader::PackageLoader;
use crate::registry::loader::task_registrar::TaskRegistrar;
use crate::registry::traits::WorkflowRegistry;
use crate::registry::types::{WorkflowMetadata, WorkflowPackageId};
use crate::task::TaskNamespace;

/// The configuration of the registry reconciler.
#[derive(Debug, Clone)]
pub struct ReconcilerConfig {
    /// The interval between two reconcile passes.
    pub reconcile_interval: Duration,

    /// Tells if the reconciler runs a pass at start.
    pub enable_startup_reconciliation: bool,

    /// The maximum time for the load or the unload of one package.
    pub package_operation_timeout: Duration,

    /// Tells if the pass continues when the operation on one package fails.
    pub continue_on_package_error: bool,

    /// The tenant ID that the reconciler loads packages for.
    pub default_tenant_id: String,

    /// When true, the reconciler verifies the stored signature of each
    /// package before it loads it (CLOACINA-T-0571, CLOACINA-T-1062). The package
    /// needs a `package_signatures` row for the tenant or the verification org.
    /// It also needs a live trusted key of one of them, and a signature that
    /// verifies. The reconciler does not load a package that fails.
    /// The upload route does the same check. This check also covers a package
    /// from a different route, and a signer that an admin revoked after the upload.
    pub require_signatures: bool,

    /// The server-wide verification org (CLOACINA-A-0018). At load, the
    /// reconciler looks for the signer in the trusted keys of `default_tenant_id`
    /// first ([`crate::security::tenant_org_id`]). Then it looks in the keys of
    /// the verification org, if the server has one. It has the value of the
    /// `--verification-org-id` flag of `cloacina-server`.
    pub verification_org_id: Option<crate::UniversalUuid>,

    /// The database that holds the trusted keys, when it is not the
    /// database of the registry (CLOACINA-T-1062). The runner of a tenant reads
    /// packages and signature rows from the schema of the tenant. The trusted
    /// keys are in the admin schema. `None` reads them from the registry database.
    pub signature_trust_database: Option<crate::Database>,

    /// How the reconciler loads a package (CLOACINA-T-1075). The default,
    /// [`PackageLoadMode::InProcess`], opens the library of the package or
    /// imports its Python module in this process. `cloacina-server` sets
    /// [`PackageLoadMode::MetadataOnly`] unless it runs with single trust.
    pub package_load_mode: PackageLoadMode,

    /// This host runs no computation graphs (CLOACINA-T-1229). `None`, the
    /// default, loads a graph package. With no graph scheduler, the reconciler
    /// skips its graph and its reactors with a warning (CLOACINA-T-1153).
    /// `Some(reason)` refuses a package that declares a computation graph or a
    /// reactor, with the reason in the message. `cloacinactl daemon` sets it.
    pub no_computation_graphs: Option<String>,

    /// This host runs no Rust packages (CLOACINA-T-1230). `Some(reason)`
    /// refuses a package whose manifest says `language = "rust"`, with the
    /// reason in the message. The refusal comes before the search for a library.
    /// `cloacinactl daemon` sets it, because it does not build Rust packages.
    pub no_rust_packages: Option<String>,

    /// This host runs no Python packages (CLOACINA-T-1230). `Some(reason)`
    /// refuses a package whose manifest says `language = "python"`.
    /// `cloacinactl daemon` sets it when its build has no Python.
    pub no_python_packages: Option<String>,
}

impl ReconcilerConfig {
    /// Returns the ids whose trusted keys count at load, in the order of the
    /// lookup. The first id is the id of the tenant
    /// ([`crate::security::tenant_org_id`]). The second is the verification
    /// org, if the server has one and it differs from the first.
    pub fn signature_org_ids(&self) -> Vec<crate::UniversalUuid> {
        let tenant_org = crate::security::tenant_org_id(&self.default_tenant_id);
        let mut orgs = vec![tenant_org];
        if let Some(server_org) = self.verification_org_id
            && server_org != tenant_org
        {
            orgs.push(server_org);
        }
        orgs
    }
}

/// How the reconciler loads a package (CLOACINA-T-1075, CLOACINA-A-0019).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PackageLoadMode {
    /// Opens the library of the package, or imports its Python module, in this
    /// process. The code of the package runs here: its load-time code, its
    /// triggers, its graph and, with the in-process executor, its tasks. The
    /// embedded library and `cloacinactl daemon` use this mode.
    #[default]
    InProcess,
    /// Registers the package from the metadata document that its compiler
    /// stored (CLOACINA-T-1074). The reconciler opens no library and imports no
    /// module. The tasks are entries with no code, and an executor that sends
    /// work to agents runs them there. An agent runs each poll of a poll trigger
    /// (CLOACINA-T-1077). A package with no document does not load.
    ///
    /// The reconciler refuses a package with a reactor or a graph when this
    /// process has no reactor host, and records the reason.
    MetadataOnly,
}

impl Default for ReconcilerConfig {
    fn default() -> Self {
        Self {
            reconcile_interval: Duration::from_secs(5),
            enable_startup_reconciliation: true,
            package_operation_timeout: Duration::from_secs(30),
            continue_on_package_error: true,
            default_tenant_id: "public".to_string(),
            require_signatures: false,
            verification_org_id: None,
            signature_trust_database: None,
            package_load_mode: PackageLoadMode::InProcess,
            no_computation_graphs: None,
            no_rust_packages: None,
            no_python_packages: None,
        }
    }
}

/// The result of a reconcile pass.
#[derive(Debug, Clone)]
pub struct ReconcileResult {
    /// The packages that this pass loaded.
    pub packages_loaded: Vec<WorkflowPackageId>,

    /// The packages that this pass unloaded.
    pub packages_unloaded: Vec<WorkflowPackageId>,

    /// The packages that failed to load or unload, with the reason.
    pub packages_failed: Vec<(WorkflowPackageId, String)>,

    /// The number of packages that the reconciler tracks now.
    pub total_packages_tracked: usize,

    /// The duration of the pass.
    pub reconciliation_duration: Duration,
}

impl ReconcileResult {
    /// Returns true when the pass loaded or unloaded a package.
    pub fn has_changes(&self) -> bool {
        !self.packages_loaded.is_empty() || !self.packages_unloaded.is_empty()
    }

    /// Returns true when the pass had a failure.
    pub fn has_failures(&self) -> bool {
        !self.packages_failed.is_empty()
    }
}

/// What [`RegistryReconciler::reconcile_now`] did (CLOACINA-T-1312).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReconcileNow {
    /// Each package in service was already loaded here, or the pass in
    /// flight loaded it.
    NothingToLoad,
    /// A pass ran to its end.
    Ran,
    /// The pass did not end before the timeout. It continues.
    TimedOut,
    /// The pass could not run (the read of the registry failed).
    Failed,
}

/// The state of a loaded package.
#[derive(Debug, Clone)]
pub(super) struct PackageState {
    /// The package metadata.
    pub(super) metadata: WorkflowMetadata,

    /// The task namespaces that the reconciler registered for this package.
    pub(super) task_namespaces: Vec<TaskNamespace>,

    /// The workflow name that the reconciler registered for this package.
    pub(super) workflow_name: Option<String>,

    /// The workflows that a `WorkflowBuilder` in the Python module of this
    /// package made, next to the workflow of the manifest (CLOACINA-T-1731).
    /// Their tasks are in `task_namespaces`.
    pub(super) builder_workflows: Vec<String>,

    /// The trigger names that the reconciler registered for this package.
    pub(super) trigger_names: Vec<String>,

    /// The name of the computation graph that the reconciler loaded for this package, if any.
    pub(super) graph_name: Option<String>,

    /// The names of the reactors that this package owns. A `#[reactor]` declares
    /// one, and a `#[computation_graph]` declares one with its graph. The unload
    /// uses them in reverse order (CLOACINA-T-0554 Phase 2). It first unbinds the
    /// subscribers, then removes the reactors of the package with
    /// `scheduler.unload_reactor`. A graph that binds to a reactor of a
    /// different package is not in this list.
    pub(super) reactor_names: Vec<String>,

    /// The schedule ids that the reconciler got for the trigger declarations
    /// of this package, through the attached `CronWorkflowRegistrar`. These are
    /// the cron rows of `#[trigger(cron = ...)]` and the poll rows of
    /// `#[trigger(poll_interval = ...)]` (COLLIERY-I-0123 / WS-6). The list is
    /// empty when the reconciler has no registrar. The unload puts them into
    /// [`RegistryReconciler::replaced_schedules`].
    pub(super) schedule_ids: Vec<String>,

    /// The names of the trigger-less graphs that the reconciler registered
    /// through the FFI bridge for this package (CLOACINA-T-0553). `step_load_triggerless_cgs`
    /// fills it for a cdylib package. It is empty for a Python load and a load
    /// from the document. `unload_package` removes each name from the runtime.
    pub(super) triggerless_graph_names: Vec<String>,
}

/// The trait that the reconciler uses to register and unregister the cron
/// schedules of a workflow when it loads and unloads a package. The runner
/// gives the implementation: `DalCronRegistrar` of `DefaultRunner`, on its
/// database. So the cron registration follows the same `reconcile()` life
/// cycle as each other primitive.
#[async_trait::async_trait]
pub trait CronWorkflowRegistrar: Send + Sync {
    /// Makes a cron schedule for a workflow. Returns an opaque schedule ID.
    /// On unload, the reconciler gives this ID to
    /// [`unregister_cron_workflow`](Self::unregister_cron_workflow).
    async fn register_cron_workflow(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
    ) -> Result<String, String>;

    /// Makes a cron schedule with the options that its trigger declares
    /// (CLOACINA-T-1020): the catch-up policy and the limit on active runs.
    /// The reconciler calls this function.
    /// The default ignores the options, so an older registrar still compiles.
    /// `DalCronRegistrar` applies them.
    async fn register_cron_workflow_with_options(
        &self,
        workflow_name: &str,
        cron_expression: &str,
        timezone: &str,
        options: &crate::models::schedule::CronScheduleOptions,
    ) -> Result<String, String> {
        let _ = options;
        self.register_cron_workflow(workflow_name, cron_expression, timezone)
            .await
    }

    /// Gives the schedule of a cron trigger the name of the trigger
    /// (CLOACINA-T-1612). The reconciler calls it after the registration.
    /// The default does nothing, so an older registrar still compiles.
    /// `DalCronRegistrar` writes the name on the schedule row.
    async fn name_cron_schedule(
        &self,
        schedule_id: &str,
        trigger_name: &str,
    ) -> Result<(), String> {
        let _ = (schedule_id, trigger_name);
        Ok(())
    }

    /// Deletes a cron schedule by the ID that
    /// [`register_cron_workflow`](Self::register_cron_workflow) returned.
    async fn unregister_cron_workflow(&self, schedule_id: &str) -> Result<(), String>;

    /// Deletes the schedule `schedule_id` of the package `package_name`, when
    /// no version of the package uses it (CLOACINA-T-1755). The reconciler
    /// calls this function at the end of a pass, for a schedule that no
    /// package holds in this process. `loaded` has the versions of the
    /// package that this process has loaded.
    ///
    /// Returns `false`, and keeps the schedule, when the registry has a
    /// different version of the package in service. Another process can have
    /// that version loaded, with this schedule. The reconciler then asks again
    /// at the end of the next pass.
    ///
    /// The default deletes the schedule, so an older registrar still compiles.
    /// `DalCronRegistrar` reads the versions in the transaction of the delete.
    async fn unregister_replaced_schedule(
        &self,
        schedule_id: &str,
        package_name: &str,
        loaded: &[WorkflowPackageId],
    ) -> Result<bool, String> {
        let _ = (package_name, loaded);
        self.unregister_cron_workflow(schedule_id).await?;
        Ok(true)
    }

    /// The reconciler does not call this function. A load writes its schedule
    /// rows after each step that can fail, so it has no row to take back.
    #[deprecated(note = "the reconciler does not call it")]
    async fn existing_schedule_ids(&self) -> Result<std::collections::HashSet<String>, String> {
        Ok(std::collections::HashSet::new())
    }

    /// Makes the trigger names of a new version free (CLOACINA-T-1697).
    /// `replaced` has the schedules of the version before it. They exist until
    /// the end of the pass, and a trigger name is unique. The reconciler calls
    /// this function before it registers the triggers of the new version.
    ///
    /// A cron schedule of `replaced` with a name in `trigger_names` loses the
    /// name. When `cron` is true, the names are those of cron triggers. Then
    /// the function deletes a poll schedule of `replaced` with such a name,
    /// because a poll schedule cannot exist with no name.
    ///
    /// The default does nothing, so an older registrar still compiles.
    async fn release_trigger_names(
        &self,
        replaced: &[String],
        trigger_names: &[String],
        cron: bool,
    ) -> Result<(), String> {
        let _ = (replaced, trigger_names, cron);
        Ok(())
    }

    /// Gives a cron schedule that a new version took from the version before
    /// it the options of the new version (CLOACINA-T-1697). An option that the
    /// new version does not declare gets its default. The registration alone
    /// keeps the old value.
    ///
    /// The default does nothing, so an older registrar still compiles.
    async fn replace_cron_options(
        &self,
        schedule_id: &str,
        options: &crate::models::schedule::CronScheduleOptions,
    ) -> Result<(), String> {
        let _ = (schedule_id, options);
        Ok(())
    }

    /// Returns the ids of the schedules of the package triggers `trigger_names`
    /// (CLOACINA-T-1665), cron and poll. The reconciler calls this function for
    /// a version that another version replaced before a restart.
    ///
    /// The default returns none, so an older registrar still compiles.
    async fn schedule_ids_of_triggers(
        &self,
        trigger_names: &[String],
    ) -> Result<Vec<String>, String> {
        let _ = trigger_names;
        Ok(Vec::new())
    }

    /// Makes a `trigger`-type schedule row for a custom-poll (non-cron)
    /// trigger. The runtime step of the reconciler registers the in-memory
    /// `Trigger` impl on its own. This function stores the row that the trigger
    /// scheduler polls (`get_enabled_triggers`). The read API shows the row in
    /// the Triggers view (COLLIERY-I-0123 / WS-6). Returns an opaque schedule ID.
    /// On unload, [`unregister_cron_workflow`](Self::unregister_cron_workflow)
    /// deletes it by id.
    ///
    /// The default impl returns an error. So a registrar with no trigger
    /// support fails clearly, and does not drop poll triggers.
    async fn register_poll_trigger(
        &self,
        trigger_name: &str,
        workflow_name: &str,
        poll_interval_ms: i32,
        allow_concurrent: bool,
    ) -> Result<String, String> {
        let _ = (
            trigger_name,
            workflow_name,
            poll_interval_ms,
            allow_concurrent,
        );
        Err("poll-trigger scheduling not supported by this registrar".to_string())
    }
}

/// The trait that the reconciler uses to write the reactor subscriptions that
/// a workflow declares (CLOACINA-T-1224): `#[workflow(triggers = [reactor("name", when =
/// "...")])]`.
/// `DefaultRunner` attaches an implementation on its database
/// ([`crate::runner::DalReactorSubscriptionRegistrar`]). With no
/// implementation, the reconciler logs a declaration and does not write it.
#[async_trait::async_trait]
pub trait ReactorSubscriptionRegistrar: Send + Sync {
    /// Makes the package rows of `workflow` in `tenant` equal to `declared`,
    /// in one transaction. When a condition fails the check of `subscribe`,
    /// the function writes nothing and returns that error.
    async fn replace_package_subscriptions(
        &self,
        workflow: &str,
        tenant: &str,
        declared: &[cloacina_workflow_plugin::ReactorSubscriptionDecl],
    ) -> Result<(), String>;

    /// Removes the package rows of `workflow` in `tenant`. The rows from the
    /// API stay.
    async fn remove_package_subscriptions(
        &self,
        workflow: &str,
        tenant: &str,
    ) -> Result<(), String>;
}

/// The status of the reconciler.
#[derive(Debug, Clone)]
pub struct ReconcilerStatus {
    /// The number of packages that the reconciler holds loaded now.
    pub packages_loaded: usize,

    /// The details of each loaded package.
    pub package_details: Vec<PackageStatusDetail>,
}

/// The detailed status of a loaded package.
#[derive(Debug, Clone)]
pub struct PackageStatusDetail {
    /// The package name.
    pub package_name: String,

    /// The package version.
    pub version: String,

    /// The number of registered tasks.
    pub task_count: usize,

    /// Tells if the reconciler registered a workflow.
    pub has_workflow: bool,
}

/// The registry reconciler. It makes the in-memory registries agree with the database.
pub struct RegistryReconciler {
    /// The workflow registry, for the database operations.
    pub(super) registry: Arc<dyn WorkflowRegistry>,

    /// The configuration of the reconcile behavior.
    pub(super) config: ReconcilerConfig,

    /// The optional runtime handle. With a runtime, the reconciler sends each
    /// load and unload of a registration through the runtime. So an executor
    /// that looks up tasks, workflows, triggers, graphs or stream backends
    /// sees each package load.
    pub(super) runtime: Option<Arc<crate::Runtime>>,

    /// The packages that the reconciler holds loaded now.
    pub(super) loaded_packages: Arc<tokio::sync::RwLock<HashMap<WorkflowPackageId, PackageState>>>,

    /// The package loader, which reads the metadata of a package library.
    pub(super) package_loader: PackageLoader,

    /// The task registrar, which registers the tasks of a package at run time.
    pub(super) task_registrar: TaskRegistrar,

    /// The receiver of the shutdown signal.
    shutdown_rx: watch::Receiver<bool>,

    /// Each pass holds this lock while it runs. So a timer pass and a pass of
    /// [`Self::reconcile_now`] never run at the same time (CLOACINA-T-1312).
    pass_lock: tokio::sync::Mutex<()>,

    /// The packages whose last load failed (CLOACINA-T-1312), with the time of
    /// the next try (CLOACINA-T-1665). [`Self::reconcile_now`] does not run a
    /// pass for them alone. The timer pass tries them again.
    failed_loads: tokio::sync::RwLock<HashMap<WorkflowPackageId, load_state::FailedLoad>>,

    /// The optional graph scheduler for computation graph packages.
    /// It is a shared slot, so the runner can set it after construction.
    graph_scheduler: Arc<tokio::sync::RwLock<Option<Arc<ComputationGraphScheduler>>>>,

    /// The optional cron registrar. With a registrar, the reconciler
    /// registers each `#[trigger(cron = ...)]` declaration of the package at
    /// load time, and unregisters it at unload. Without it, the reconciler
    /// registers no cron trigger.
    pub(super) cron_registrar: Option<Arc<dyn CronWorkflowRegistrar>>,

    /// CLOACINA-T-1224: writes the reactor subscriptions that a workflow declares.
    /// With `None`, the reconciler logs a declaration and does not write it.
    pub(super) subscription_registrar: Option<Arc<dyn ReactorSubscriptionRegistrar>>,

    /// CLOACINA-T-1224: the workflows of the packages that this pass unloaded.
    /// At the end of the pass, the reconciler removes the package subscription
    /// rows of each workflow that no loaded package holds. An upgrade (the
    /// unload of one version and the load of the next in the same pass) keeps
    /// its rows and their watermark.
    pub(super) unloaded_subscription_workflows: tokio::sync::Mutex<Vec<String>>,

    /// CLOACINA-T-1697, CLOACINA-T-1755: the schedules of the versions that
    /// a pass unloaded. Their rows stay while the other versions of the pass
    /// load, and a trigger that a new version declares takes its row. At the
    /// end of the pass, [`Self::delete_replaced_schedules`] deletes each one
    /// that no version in service uses.
    replaced_schedules: tokio::sync::Mutex<Vec<earlier_version::ReplacedSchedule>>,

    /// CLOACINA-T-1639: the tasks of the versions that another version
    /// replaced, for the runs that started on them. It is the last lock that a
    /// thread takes, as a registry of the runtime is.
    earlier_versions: parking_lot::Mutex<run_versions::EarlierVersions>,

    /// CLOACINA-T-1027: the check of the task placements of a package (agent
    /// pool, CPU and memory requests) at load. `None` loads every package.
    /// The constructor takes it from the process-wide registration
    /// ([`crate::registry::task_placement_check`]). The server registers one at start.
    pub(super) placement_check: Option<Arc<dyn crate::registry::TaskPlacementCheck>>,

    /// CLOACINA-T-1317: the place where the reactors of a package from its
    /// metadata document run, when not in this process. With `None`, a load
    /// from the document refuses a package with a reactor or a graph.
    /// The constructor takes it from the process-wide registration
    /// ([`crate::reactor::host::reactor_host`]). A server
    /// with the graph runner registers one.
    pub(super) reactor_host: Option<Arc<dyn crate::reactor::host::ReactorHost>>,

    /// CLOACINA-T-1077: the place where a poll trigger of a package from its
    /// metadata document sends its polls. The runner shares this slot, and
    /// sets the dispatcher after it makes it.
    pub(super) poll_dispatcher: crate::trigger::PollDispatcherSlot,

    /// CLOACINA-T-1119: the signature that each loaded package passed the load
    /// check with, by package. The check after a revoke reads its hash.
    /// It is empty when the config does not require signatures.
    pub(super) loaded_signatures:
        tokio::sync::RwLock<HashMap<WorkflowPackageId, crate::registry::traits::LoadSignature>>,

    /// CLOACINA-T-1119: the revoke marker of the last pass whose check of
    /// the loaded packages ran to its end. It is `None` before the first one.
    revoke_marker: tokio::sync::Mutex<Option<crate::registry::traits::SignerRevokeMarker>>,

    /// The package versions that a setting of this host refuses, such as
    /// [`ReconcilerConfig::no_computation_graphs`] (CLOACINA-T-1229). Such a
    /// version cannot load here. So the reconciler does not try it again on
    /// each pass, and logs its refusal once. An id leaves the set when its
    /// package leaves the registry.
    pub(super) host_refused: tokio::sync::RwLock<HashSet<WorkflowPackageId>>,
}

/// The codes of a check after a revoke that refuse a loaded package
/// (CLOACINA-T-1119). Either an admin revoked the key of the signer, or no
/// id of the list trusts the key now. Each other answer keeps the package loaded.
const REVOKE_REFUSAL_CODES: [&str; 2] = ["revoked_signer", "untrusted_signer"];

/// The audit action for a package that the reconciler refuses after a revoke (CLOACINA-T-1119).
pub(crate) const ACTION_PACKAGE_SIGNER_REVOKED: &str = "package.signer_revoked";

/// The audit action for runs that the reconciler cancels after a revoke with no
/// new record of the refusal (CLOACINA-T-1745). The refusal is on record
/// already, or its write failed.
pub(crate) const ACTION_PACKAGE_REVOKED_RUNS_CANCELLED: &str = "package.revoked_runs_cancelled";

impl RegistryReconciler {
    /// Creates a registry reconciler.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Loader` when the package loader or the task
    /// registrar cannot make its temporary directory.
    pub fn new(
        registry: Arc<dyn WorkflowRegistry>,
        config: ReconcilerConfig,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Result<Self, RegistryError> {
        let package_loader = PackageLoader::new().map_err(RegistryError::Loader)?;
        let shared_cache = package_loader.handle_cache();

        let task_registrar =
            TaskRegistrar::with_handle_cache(shared_cache).map_err(RegistryError::Loader)?;

        Ok(Self {
            registry,
            config,
            runtime: None,
            loaded_packages: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            package_loader,
            task_registrar,
            shutdown_rx,
            pass_lock: tokio::sync::Mutex::new(()),
            failed_loads: tokio::sync::RwLock::new(HashMap::new()),
            graph_scheduler: Arc::new(tokio::sync::RwLock::new(None)),
            cron_registrar: None,
            subscription_registrar: None,
            unloaded_subscription_workflows: tokio::sync::Mutex::new(Vec::new()),
            replaced_schedules: tokio::sync::Mutex::new(Vec::new()),
            earlier_versions: parking_lot::Mutex::new(HashMap::new()),
            placement_check: crate::registry::task_placement_check(),
            reactor_host: crate::reactor::host::reactor_host(),
            poll_dispatcher: crate::trigger::empty_poll_dispatcher_slot(),
            loaded_signatures: tokio::sync::RwLock::new(HashMap::new()),
            revoke_marker: tokio::sync::Mutex::new(None),
            host_refused: tokio::sync::RwLock::new(HashSet::new()),
        })
    }

    /// Shares the poll dispatcher slot of the runner (CLOACINA-T-1077). So a
    /// dispatcher that the runner sets later reaches the poll triggers that
    /// this reconciler registers.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_poll_dispatcher_slot(&mut self, slot: crate::trigger::PollDispatcherSlot) {
        self.poll_dispatcher = slot;
    }

    /// Sets the check of the task placements of a package at load
    /// (CLOACINA-T-1027), in place of the process-wide registration.
    #[cfg(test)]
    pub(crate) fn with_placement_check(
        mut self,
        check: Arc<dyn crate::registry::TaskPlacementCheck>,
    ) -> Self {
        self.placement_check = Some(check);
        self
    }

    /// Returns the tenant scope of the loads and unloads of this reconciler
    /// (CLOACINA-T-0924).
    ///
    /// The runners of all tenants share one `Arc` of `ComputationGraphScheduler`.
    /// A `Runtime` handle carries a scope, but the scheduler does not. So the
    /// scheduler methods that take a name also need the tenant as an argument.
    /// A package load already sets `decl.tenant_id = config.default_tenant_id`.
    /// So this scope is the scope of the claim of the entries. An embedded
    /// runner keeps `default_tenant_id` at `"public"`, and is consistent.
    pub(super) fn tenant_scope(&self) -> crate::tenant_scope::TenantScope<'_> {
        crate::tenant_scope::TenantScope::tenant(&self.config.default_tenant_id)
    }

    /// Attaches a Runtime to this reconciler. Each package load and unload
    /// sends its registrations through the runtime. So the executors see the
    /// same view as the reconciler.
    #[doc(hidden)] // Not API. Stays `pub`: `cloacinactl daemon` calls it in a normal build.
    pub fn with_runtime(mut self, runtime: Arc<crate::Runtime>) -> Self {
        self.runtime = Some(Arc::new(runtime.for_loads()));
        self
    }

    /// Replaces the graph scheduler slot with a shared slot from the runner.
    /// So the runner can set the scheduler after construction.
    pub fn set_graph_scheduler_slot(
        &mut self,
        slot: Arc<tokio::sync::RwLock<Option<Arc<ComputationGraphScheduler>>>>,
    ) {
        self.graph_scheduler = slot;
    }

    /// Sets a cron registrar after construction, as `set_graph_scheduler_slot`
    /// does for the scheduler. `DefaultRunner` uses it, because the runner
    /// makes the reconciler before the cron registrar. The registrar holds
    /// resources of the runner.
    pub fn set_cron_registrar(&mut self, registrar: Arc<dyn CronWorkflowRegistrar>) {
        self.cron_registrar = Some(registrar);
    }

    /// Attaches the writer of the reactor subscriptions that workflows declare
    /// (CLOACINA-T-1224). This is the chained form.
    #[doc(hidden)] // Not API. Stays `pub`: `cloacinactl daemon` calls it in a normal build.
    pub fn with_subscription_registrar(
        mut self,
        registrar: Arc<dyn ReactorSubscriptionRegistrar>,
    ) -> Self {
        self.subscription_registrar = Some(registrar);
        self
    }

    /// Attaches the writer of the reactor subscriptions that workflows declare
    /// (CLOACINA-T-1224), after construction.
    pub fn set_subscription_registrar(&mut self, registrar: Arc<dyn ReactorSubscriptionRegistrar>) {
        self.subscription_registrar = Some(registrar);
    }

    /// Runs the background reconcile loop of a shared reconciler: a pass at
    /// start, then one pass each `reconcile_interval`. A holder of a different
    /// `Arc` can ask for a pass between them with [`Self::reconcile_now`].
    ///
    /// # Errors
    ///
    /// Returns the error of a failed pass when `continue_on_package_error` is
    /// false. With `continue_on_package_error` true, the loop logs the error and
    /// goes on.
    // Cognitive complexity 99 (limit 25), 15 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    pub async fn run_reconciliation_loop(self: Arc<Self>) -> Result<(), RegistryError> {
        let mut timer: Interval = interval(self.config.reconcile_interval);
        let mut shutdown_rx = self.shutdown_rx.clone();
        info!(
            "Starting Registry Reconciler with interval {:?}",
            self.config.reconcile_interval
        );

        // Perform startup reconciliation if enabled
        if self.config.enable_startup_reconciliation {
            info!("Performing startup reconciliation");
            match self.reconcile().await {
                Ok(result) => {
                    info!(
                        "Startup reconciliation completed: {} loaded, {} unloaded, {} failed",
                        result.packages_loaded.len(),
                        result.packages_unloaded.len(),
                        result.packages_failed.len()
                    );
                }
                Err(e) => {
                    error!("Startup reconciliation failed: {}", e);
                    if !self.config.continue_on_package_error {
                        return Err(e);
                    }
                }
            }
        }

        // Main reconciliation loop
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    debug!("Running periodic reconciliation");
                    match self.reconcile().await {
                        Ok(result) => {
                            if result.has_changes() {
                                info!(
                                    "Reconciliation completed: {} loaded, {} unloaded",
                                    result.packages_loaded.len(),
                                    result.packages_unloaded.len()
                                );
                            } else {
                                debug!("Reconciliation completed with no changes");
                            }

                            // Each failure has its own line in the log: see
                            // `record_failed_load`.
                            if result.has_failures() {
                                debug!("Reconciliation had {} failures", result.packages_failed.len());
                            }
                        }
                        Err(e) => {
                            error!("Reconciliation failed: {}", e);
                            if !self.config.continue_on_package_error {
                                return Err(e);
                            }
                        }
                    }
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        info!("Registry Reconciler shutdown requested");
                        break;
                    }
                }
            }
        }

        // Perform cleanup on shutdown
        info!("Registry Reconciler shutting down");
        self.shutdown_cleanup().await?;

        Ok(())
    }

    /// Runs one reconcile pass. If a pass runs now, it waits for that pass
    /// to end first.
    ///
    /// # Errors
    ///
    /// Returns a [`RegistryError`] when the list of the registry fails. It also
    /// returns the error of a failed load or unload when
    /// `continue_on_package_error` is false.
    pub async fn reconcile(&self) -> Result<ReconcileResult, RegistryError> {
        let _pass = self.pass_lock.lock().await;
        self.reconcile_pass().await
    }

    /// Loads now the packages that the registry has and this reconciler has
    /// not loaded. It is for a caller that did not find a workflow
    /// (CLOACINA-T-1312). A replica learns of a new build only at its next
    /// timer pass. A request that comes before that pass asks for this pass.
    ///
    /// Only one pass runs at a time. A caller waits for the pass in flight,
    /// then looks again. It runs a pass only when a package in service is
    /// still not loaded here, and its load did not fail in the last pass. So
    /// many callers that miss at the same time share one pass. A name that no
    /// package holds costs one read of the registry, not a pass.
    ///
    /// The pass runs on its own task. When `timeout` ends first, the caller
    /// stops its wait and the pass runs to its end. The pass loads from the
    /// data that the registry stores, as the timer pass does. On a server,
    /// that is the metadata document only (CLOACINA-A-0019).
    pub async fn reconcile_now(self: &Arc<Self>, timeout: Duration) -> ReconcileNow {
        let this = self.clone();
        let pass = tokio::spawn(async move {
            let _pass = this.pass_lock.lock().await;
            match this.packages_not_loaded().await {
                Ok(0) => Ok(ReconcileNow::NothingToLoad),
                Ok(_) => this.reconcile_pass().await.map(|result| {
                    if result.has_changes() {
                        info!(
                            loaded = result.packages_loaded.len(),
                            unloaded = result.packages_unloaded.len(),
                            "reconcile pass asked for by a request: done"
                        );
                    }
                    ReconcileNow::Ran
                }),
                Err(e) => Err(e),
            }
        });
        match tokio::time::timeout(timeout, pass).await {
            Ok(Ok(Ok(outcome))) => outcome,
            Ok(Ok(Err(e))) => {
                warn!("reconcile pass asked for by a request failed: {e}");
                ReconcileNow::Failed
            }
            Ok(Err(e)) => {
                warn!("reconcile pass asked for by a request stopped: {e}");
                ReconcileNow::Failed
            }
            Err(_) => {
                warn!(
                    "reconcile pass asked for by a request did not end within {:?}; it goes on",
                    timeout
                );
                ReconcileNow::TimedOut
            }
        }
    }

    /// Returns the number of packages in service in the registry that this
    /// reconciler has not loaded. The count does not include the packages that
    /// this host refused, or whose last load failed.
    async fn packages_not_loaded(&self) -> Result<usize, RegistryError> {
        let db_packages = self.registry.list_workflows().await?;
        let loaded = self.loaded_packages.read().await;
        let refused = self.host_refused.read().await;
        let failed = self.failed_loads.read().await;
        Ok(db_packages
            .iter()
            .filter(|p| {
                !loaded.contains_key(&p.id)
                    && !refused.contains(&p.id)
                    && !failed.contains_key(&p.id)
            })
            .count())
    }

    /// Runs one pass. The caller holds `pass_lock`.
    async fn reconcile_pass(&self) -> Result<ReconcileResult, RegistryError> {
        let result = self.reconcile_inner().await;
        // CLOACINA-T-1697: also after an error, so no schedule stays for a
        // version that this pass did not load.
        self.delete_replaced_schedules().await;
        self.drop_finished_versions().await;
        result
    }

    // Cognitive complexity 109 (limit 25), 18 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn reconcile_inner(&self) -> Result<ReconcileResult, RegistryError> {
        let start_time = std::time::Instant::now();

        // CLOACINA-T-1119: a key revoked since the last pass. Before the
        // list, so a package refused here is not in it.
        let refused_after_revoke = self.recheck_after_revoke().await;

        // Get all packages from the database
        let db_packages = self.registry.list_workflows().await?;
        let db_package_ids: HashSet<WorkflowPackageId> = db_packages.iter().map(|p| p.id).collect();

        // Get currently loaded packages
        let loaded_packages = self.loaded_packages.read().await;
        let loaded_package_ids: HashSet<WorkflowPackageId> =
            loaded_packages.keys().cloned().collect();
        drop(loaded_packages);

        // Determine what needs to be loaded and unloaded.
        //
        // CLOACINA-T-0553 follow-up: sort `packages_to_load` by registration
        // timestamp (`created_at`) so cross-package binding order is
        // deterministic. The HashSet difference produces an arbitrary
        // iteration order, which broke cross-package fan-out (subscriber
        // loading before publisher → "no such reactor is loaded"). For
        // unloads, sort REVERSE by created_at so dependents tear down
        // before publishers — this complements the per-package reverse
        // step pipeline (workflows → CGs → reactors → triggers → tasks)
        // by also reversing across packages.
        // CLOACINA-T-1229: a version this host refused is not tried again.
        // A package that left the registry is forgotten, so a new copy of it
        // is tried once more.
        let host_refused = {
            let mut refused = self.host_refused.write().await;
            refused.retain(|id| db_package_ids.contains(id));
            refused.clone()
        };
        let mut packages_to_load: Vec<_> = db_package_ids
            .difference(&loaded_package_ids)
            .filter(|id| !host_refused.contains(id))
            .cloned()
            .collect();
        self.keep_due_loads(&mut packages_to_load, &db_package_ids)
            .await;
        packages_to_load.sort_by_key(|id| {
            db_packages
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.created_at)
                .unwrap_or_else(chrono::Utc::now)
        });

        let mut packages_to_unload: Vec<_> = loaded_package_ids
            .difference(&db_package_ids)
            .cloned()
            .collect();
        // Best-effort reverse-creation-order unload using whatever metadata
        // the loaded_packages map still holds; fall back to package_id as
        // a stable tiebreaker.
        {
            let snapshot = self.loaded_packages.read().await;
            packages_to_unload.sort_by(|a, b| {
                let a_t = snapshot.get(a).map(|s| s.metadata.created_at);
                let b_t = snapshot.get(b).map(|s| s.metadata.created_at);
                b_t.cmp(&a_t).then_with(|| b.cmp(a))
            });
        }

        // CLOACINA-T-1664: the package names that get another version in
        // this pass. The version that is unloaded for one of them is the
        // version to go back to when the load of the new one fails.
        let names_to_load: HashSet<&str> = packages_to_load
            .iter()
            .filter_map(|id| db_packages.iter().find(|p| p.id == *id))
            .map(|p| p.package_name.as_str())
            .collect();
        let mut replaced: HashMap<String, WorkflowMetadata> = HashMap::new();

        debug!(
            "Reconciliation: {} packages to load, {} to unload",
            packages_to_load.len(),
            packages_to_unload.len()
        );

        let mut result = ReconcileResult {
            packages_loaded: Vec::new(),
            packages_unloaded: refused_after_revoke,
            packages_failed: Vec::new(),
            total_packages_tracked: 0,
            reconciliation_duration: Duration::ZERO,
        };

        // Unload packages that are no longer in the database
        for package_id in packages_to_unload {
            let earlier = self.replace_version(package_id, &names_to_load).await;
            match self.unload_package(package_id).await {
                Ok(()) => {
                    result.packages_unloaded.push(package_id);
                    info!("Unloaded package: {}", package_id);
                    if let Some(earlier) = earlier {
                        replaced.insert(earlier.package_name.clone(), earlier);
                    }
                }
                Err(e) => {
                    let error_msg = format!("Failed to unload package {}: {}", package_id, e);
                    error!("{}", error_msg);
                    result.packages_failed.push((package_id, error_msg));

                    if !self.config.continue_on_package_error {
                        return Err(e);
                    }
                }
            }
        }

        // Load packages that are new in the database
        info!(
            "Reconciler: {} package(s) to load: {:?}",
            packages_to_load.len(),
            packages_to_load
        );
        for (pkg_idx, package_id) in packages_to_load.iter().enumerate() {
            info!(
                "Reconciler: starting package {}/{} (id={})",
                pkg_idx + 1,
                packages_to_load.len(),
                package_id
            );
            // Find the package metadata in db_packages
            if let Some(package_metadata) = db_packages.iter().find(|p| p.id == *package_id) {
                info!(
                    "Reconciler: loading {} v{} (id={})",
                    package_metadata.package_name, package_metadata.version, package_id
                );
                if !replaced.contains_key(&package_metadata.package_name)
                    && let Some(earlier) = self.version_before_restart(package_metadata).await
                {
                    replaced.insert(earlier.package_name.clone(), earlier);
                }
                match self.load_package(package_metadata.clone()).await {
                    Ok(()) => {
                        self.record_loaded(package_metadata).await;
                        result.packages_loaded.push(*package_id);
                        info!(
                            "Loaded package: {} v{}",
                            package_metadata.package_name, package_metadata.version
                        );
                    }
                    Err(e) => {
                        let error_msg = format!(
                            "Failed to load package {} ({}:{}): {}",
                            package_id, package_metadata.package_name, package_metadata.version, e
                        );

                        // CLOACINA-T-1664: another version of this package was
                        // in service before this one. That version goes back
                        // into service.
                        let went_back = match replaced.remove(&package_metadata.package_name) {
                            Some(earlier) => {
                                self.return_to_earlier_version(
                                    package_metadata,
                                    earlier,
                                    &e,
                                    &mut result,
                                )
                                .await
                            }
                            None => false,
                        };

                        // CLOACINA-T-0835, CLOACINA-T-1085: a library built for
                        // another plugin interface or fidius ABI may be fixed
                        // by a rebuild from kept source. One rebuild per
                        // package per interface version, recorded on the row:
                        // after it, the row is marked as needing a new
                        // publish and no rebuild is asked for again, in this
                        // process or another.
                        if !went_back && is_stale_artifact_error(&error_msg) {
                            let built_for =
                                crate::registry::plugin_interface::built_for_of_error(&error_msg);
                            let reason = crate::registry::plugin_interface::needs_new_build_reason(
                                built_for,
                                &format!("the rebuilt library still fails to load: {e}"),
                            );
                            use crate::registry::workflow_registry::InterfaceRebuild;
                            match self
                                .registry
                                .request_interface_rebuild(*package_id, built_for, &reason)
                                .await
                            {
                                Ok(InterfaceRebuild::Requested) => warn!(
                                    "Package {} v{} was built for another plugin interface or \
                                     fidius ABI; asked for one rebuild from its kept source",
                                    package_metadata.package_name, package_metadata.version
                                ),
                                Ok(InterfaceRebuild::Marked) => warn!(
                                    "Package {} v{} needs a new publish: {}",
                                    package_metadata.package_name, package_metadata.version, reason
                                ),
                                Ok(InterfaceRebuild::Unchanged) => debug!(
                                    "Stale artifact for {} v{}, but this registry cannot \
                                     schedule a rebuild",
                                    package_metadata.package_name, package_metadata.version
                                ),
                                Err(req_err) => warn!(
                                    "Failed to record the interface check of {} v{}: {}",
                                    package_metadata.package_name,
                                    package_metadata.version,
                                    req_err
                                ),
                            }
                        }

                        if went_back {
                            error!("{}", error_msg);
                        } else {
                            self.record_failed_load(package_metadata, &e.to_string())
                                .await;
                        }
                        result.packages_failed.push((*package_id, error_msg));

                        if !self.config.continue_on_package_error {
                            return Err(e);
                        }
                    }
                }
            } else {
                let error_msg = format!("Package {} not found in database during load", package_id);
                error!("{}", error_msg);
                result.packages_failed.push((*package_id, error_msg));
            }
        }

        // CLOACINA-T-1224: after the loads, so a workflow that a new version
        // loaded in this pass keeps its subscription rows.
        self.remove_subscriptions_of_unloaded_workflows().await;

        // Update total packages tracked
        let loaded_packages = self.loaded_packages.read().await;
        result.total_packages_tracked = loaded_packages.len();
        drop(loaded_packages);

        result.reconciliation_duration = start_time.elapsed();

        Ok(result)
    }

    /// Removes the package subscription rows of each workflow that an unload
    /// marked and that no loaded package holds now (CLOACINA-T-1224). After a
    /// failure, the workflow stays marked, so the next pass tries again.
    pub(super) async fn remove_subscriptions_of_unloaded_workflows(&self) {
        let pending: Vec<String> =
            std::mem::take(&mut *self.unloaded_subscription_workflows.lock().await);
        if pending.is_empty() {
            return;
        }
        let Some(registrar) = self.subscription_registrar.as_ref() else {
            return;
        };
        let held: HashSet<String> = self
            .loaded_packages
            .read()
            .await
            .values()
            .filter_map(|state| state.workflow_name.clone())
            .collect();
        let mut keep: Vec<String> = Vec::new();
        for workflow in pending {
            if held.contains(&workflow) || keep.contains(&workflow) {
                continue;
            }
            match registrar
                .remove_package_subscriptions(&workflow, &self.config.default_tenant_id)
                .await
            {
                Ok(()) => debug!(
                    "Removed the package reactor subscriptions of unloaded workflow '{}'",
                    workflow
                ),
                Err(e) => {
                    warn!(
                        "Could not remove the reactor subscriptions of unloaded workflow '{}': {}; \
                         tried again at the next pass",
                        workflow, e
                    );
                    keep.push(workflow);
                }
            }
        }
        if !keep.is_empty() {
            self.unloaded_subscription_workflows
                .lock()
                .await
                .extend(keep);
        }
    }

    /// Checks the loaded packages again after an admin revokes a trusted key
    /// (CLOACINA-T-1119). Returns the packages that it refused and unloaded.
    ///
    /// With signatures required, each pass reads the revoke marker of the
    /// tenant and of the verification org. On the first pass, and
    /// when the marker differs from the marker of the last full check, the pass
    /// checks each loaded package again. It uses the hash that the load check
    /// computed. For a refusal with one of [`REVOKE_REFUSAL_CODES`],
    /// [`Self::refuse_after_revoke`] refuses the package for good. Then the
    /// pass does the same for the versions that this process did not load
    /// ([`Self::recheck_stored_versions`]).
    ///
    /// A check that cannot run refuses nothing. It keeps the marker unread, so
    /// the next pass checks again. A refusal with a step that failed does the
    /// same (CLOACINA-T-1745).
    // Cognitive complexity 33 (limit 25), 12 with no tracing macro calls. Clippy
    // counts the branches in each macro expansion; a split only hides the count.
    #[allow(clippy::cognitive_complexity)]
    async fn recheck_after_revoke(&self) -> Vec<WorkflowPackageId> {
        if !self.config.require_signatures {
            return Vec::new();
        }
        let org_ids = self.config.signature_org_ids();
        let trust = self.config.signature_trust_database.as_ref();
        let marker = match self.registry.signer_revoke_marker(&org_ids, trust).await {
            Ok(Some(marker)) => marker,
            Ok(None) => return Vec::new(),
            Err(e) => {
                warn!(
                    tenant_id = %self.config.default_tenant_id,
                    "could not read the revoke marker of the trusted keys; the loaded \
                     packages are checked at the next pass: {e}"
                );
                return Vec::new();
            }
        };
        let mut last = self.revoke_marker.lock().await;
        if last.as_ref() == Some(&marker) {
            return Vec::new();
        }

        let in_use = |metadata: &WorkflowMetadata,
                      workflow_name: Option<String>,
                      signature: &crate::registry::traits::LoadSignature| {
            crate::registry::traits::VersionInUse {
                id: metadata.id,
                package_name: metadata.package_name.clone(),
                version: metadata.version.clone(),
                workflow_name,
                package_hash: signature.package_hash.clone(),
            }
        };
        let to_check: Vec<(
            crate::registry::traits::VersionInUse,
            crate::registry::traits::LoadSignature,
        )> = {
            let signatures = self.loaded_signatures.read().await;
            let loaded = self.loaded_packages.read().await;
            // CLOACINA-T-1639: also the earlier versions that a run still
            // uses. Their entry has no workflow name: a run of the workflow
            // with no pin is not theirs.
            let earlier: Vec<_> = self
                .earlier_versions
                .lock()
                .values()
                .filter_map(|version| {
                    let signature = version.signature.clone()?;
                    Some((in_use(&version.metadata, None, &signature), signature))
                })
                .collect();
            loaded
                .iter()
                .filter_map(|(id, state)| {
                    signatures.get(id).map(|sig| {
                        (
                            in_use(&state.metadata, state.workflow_name.clone(), sig),
                            sig.clone(),
                        )
                    })
                })
                .chain(earlier)
                .collect()
        };

        let mut refused = Vec::new();
        let mut complete = true;
        let mut checked = HashSet::new();
        for (version, signature) in to_check {
            checked.insert(version.id);
            match self
                .registry
                .recheck_package_signature(&version.package_hash, &org_ids, trust)
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(refusal)) if REVOKE_REFUSAL_CODES.contains(&refusal.code) => {
                    complete &= self
                        .refuse_after_revoke(&version, &signature, &refusal)
                        .await;
                    refused.push(version.id);
                }
                Ok(Err(refusal)) => warn!(
                    package_name = %version.package_name,
                    package_version = %version.version,
                    code = refusal.code,
                    "the check after a revoke did not pass, with a code that does not \
                     refuse a loaded package; it stays loaded: {}",
                    refusal.reason
                ),
                Err(e) => {
                    complete = false;
                    warn!(
                        package_name = %version.package_name,
                        package_version = %version.version,
                        "the check after a revoke could not run; it runs again at the \
                         next pass: {e}"
                    );
                }
            }
        }
        complete &= self
            .recheck_stored_versions(&checked, &org_ids, trust)
            .await;
        if complete {
            *last = Some(marker);
        }
        refused
    }

    /// The part of the check after a revoke for the versions that this process
    /// has not loaded (CLOACINA-T-1745). `checked` has the loaded ones. Returns
    /// `false` when a check or a refusal did not finish.
    ///
    /// A server that stopped between a revoke and the cancel leaves such a
    /// version with runs that have not ended. So does a refusal with a step that
    /// failed, because the unload comes first. A server that loads no package
    /// code keeps no replaced version, and a run can still use one.
    ///
    /// Only a revoke refuses a version here. For a key that never had the trust,
    /// the load check refuses the load, and a person can still trust the key.
    async fn recheck_stored_versions(
        &self,
        checked: &HashSet<WorkflowPackageId>,
        org_ids: &[crate::UniversalUuid],
        trust: Option<&crate::Database>,
    ) -> bool {
        let versions = match self.registry.versions_in_use().await {
            Ok(versions) => versions,
            Err(e) => {
                warn!(
                    tenant_id = %self.config.default_tenant_id,
                    "could not read the package versions for the check after a revoke; it \
                     runs again at the next pass: {e}"
                );
                return false;
            }
        };
        let mut complete = true;
        for version in versions.iter().filter(|v| !checked.contains(&v.id)) {
            match self
                .refusal_of_stored_version(version, org_ids, trust)
                .await
            {
                Ok(None) => {}
                Ok(Some((signature, refusal))) => {
                    complete &= self
                        .refuse_after_revoke(version, &signature, &refusal)
                        .await;
                }
                Err(e) => {
                    complete = false;
                    warn!(
                        package_name = %version.package_name,
                        package_version = %version.version,
                        "the check after a revoke could not run; it runs again at the \
                         next pass: {e}"
                    );
                }
            }
        }
        complete
    }

    /// The signature and the refusal of a version whose trust a revoke took.
    /// `None` when no revoke did.
    async fn refusal_of_stored_version(
        &self,
        version: &crate::registry::traits::VersionInUse,
        org_ids: &[crate::UniversalUuid],
        trust: Option<&crate::Database>,
    ) -> Result<
        Option<(
            crate::registry::traits::LoadSignature,
            crate::registry::traits::LoadSignatureRefusal,
        )>,
        RegistryError,
    > {
        let hash = &version.package_hash;
        let refusal = match self
            .registry
            .recheck_package_signature(hash, org_ids, trust)
            .await?
        {
            Err(refusal) if REVOKE_REFUSAL_CODES.contains(&refusal.code) => refusal,
            _ => return Ok(None),
        };
        let signer = self
            .registry
            .revoked_signer_of(hash, org_ids, trust)
            .await?;
        Ok(signer.map(|signer_fingerprint| {
            let signature = crate::registry::traits::LoadSignature {
                package_hash: hash.clone(),
                signer_fingerprint,
                trusted_by: org_ids[0],
            };
            (signature, refusal)
        }))
    }

    /// Refuses a package version whose signer is no longer trusted
    /// (CLOACINA-T-1119). The steps, in order:
    /// 1. The function unloads the package here, with its schedules. So this
    ///    process starts no new run of it after step 3.
    /// 2. The row goes from `success` to `failed` with the reason. So no
    ///    replica lists it, and agents stop the fetch of its code.
    /// 3. The function cancels the runs of the version that have not ended.
    ///
    /// A failure of one step does not stop the others. Returns `false` when
    /// step 2 or 3 failed (CLOACINA-T-1745). The next pass then finds the
    /// version in the registry and does the steps again. Each step changes
    /// nothing the second time.
    ///
    /// The replica whose update changed the row writes the warn line and the
    /// audit row of the refusal, so there is one of each. Each other call
    /// writes an audit row only when it cancelled runs.
    // Cognitive complexity over the limit (25) through the tracing macro calls.
    // Clippy counts the branches in each macro expansion; a split only hides
    // the count.
    #[allow(clippy::cognitive_complexity)]
    async fn refuse_after_revoke(
        &self,
        version: &crate::registry::traits::VersionInUse,
        signature: &crate::registry::traits::LoadSignature,
        refusal: &crate::registry::traits::LoadSignatureRefusal,
    ) -> bool {
        let id = version.id;
        let (package_name, package_version) = (&version.package_name, &version.version);
        // `PackageNotFound`: this process has not loaded the version.
        if !self.drop_earlier_version(id)
            && let Err(e) = self.unload_package(id).await
            && !matches!(e, RegistryError::PackageNotFound { .. })
        {
            warn!(
                package_name = %package_name,
                package_version = %package_version,
                "the unload after a revoke did not finish; it is tried again at the next \
                 pass: {e}"
            );
        }

        let fingerprint = signature.signer_fingerprint.as_str();
        let reason = format!(
            "package {} v{} is refused: the key {} that signed it is no longer trusted ({}): \
             {}. The server cancels its runs that have not ended and removes its schedules; \
             publish a new version signed by a live trusted key",
            package_name, package_version, fingerprint, refusal.code, refusal.reason
        );
        let refused = self.registry.refuse_package(id, &reason).await;
        if let Err(e) = &refused {
            warn!(
                package_name = %package_name,
                package_version = %package_version,
                "could not record the refusal of the package after a revoke; it is tried \
                 again at the next pass: {e}"
            );
        }

        let cancel_reason = format!(
            "cancelled: the key {} that signed package {} v{} is no longer trusted ({})",
            fingerprint, package_name, package_version, refusal.code
        );
        let cancelled = self
            .registry
            .cancel_package_runs(
                package_name,
                package_version,
                version.workflow_name.as_deref(),
                &cancel_reason,
            )
            .await;
        if let Err(e) = &cancelled {
            warn!(
                package_name = %package_name,
                package_version = %package_version,
                "could not cancel the runs of the package after a revoke; they are not \
                 cancelled, and it is tried again at the next pass: {e}"
            );
        }

        let complete = refused.is_ok() && cancelled.is_ok();
        // `None`: the cancel failed, so the number is not known.
        let cancelled = cancelled.ok();
        let (action, outcome) = if refused.unwrap_or(false) {
            warn!(
                package_name = %package_name,
                package_version = %package_version,
                tenant_id = %self.config.default_tenant_id,
                fingerprint = %fingerprint,
                code = refusal.code,
                cancelled_runs = ?cancelled,
                "{}",
                reason
            );
            crate::security::audit::log_package_load_failure(
                signature.trusted_by,
                &format!("{} v{}", package_name, package_version),
                &reason,
                refusal.code,
            );
            (
                ACTION_PACKAGE_SIGNER_REVOKED,
                crate::dal::unified::audit_events::OUTCOME_DENIED,
            )
        } else {
            info!(
                package_name = %package_name,
                package_version = %package_version,
                fingerprint = %fingerprint,
                cancelled_runs = ?cancelled,
                "checked a package again after a revoke; this pass did not record its refusal"
            );
            if cancelled.is_none_or(|runs| runs == 0) {
                return complete;
            }
            (
                ACTION_PACKAGE_REVOKED_RUNS_CANCELLED,
                crate::dal::unified::audit_events::OUTCOME_OK,
            )
        };
        let event = crate::dal::unified::audit_events::NewAuditEvent {
            tenant_id: Some(self.config.default_tenant_id.clone()),
            actor_key_id: "server".to_string(),
            actor_key_name: "server".to_string(),
            actor_identity: None,
            action: action.to_string(),
            target_kind: "package".to_string(),
            target: Some(id.to_string()),
            outcome: outcome.to_string(),
            detail: serde_json::json!({
                "package": package_name,
                "version": package_version,
                "fingerprint": fingerprint,
                "code": refusal.code,
                "cancelled_runs": cancelled,
            }),
        };
        if let Err(e) = self
            .registry
            .write_audit_event(event, self.config.signature_trust_database.as_ref())
            .await
        {
            warn!(
                package_name = %package_name,
                action,
                "could not write the audit row after a revoke: {e}"
            );
        }
        complete
    }

    /// Runs the cleanup operations at shutdown.
    async fn shutdown_cleanup(&self) -> Result<(), RegistryError> {
        info!("Performing Registry Reconciler shutdown cleanup");

        // Optionally unload all packages during shutdown
        // For now, we'll just log the current state
        let loaded_packages = self.loaded_packages.read().await;
        if !loaded_packages.is_empty() {
            info!(
                "Shutdown with {} packages still loaded",
                loaded_packages.len()
            );
            for (package_id, state) in loaded_packages.iter() {
                debug!(
                    "Loaded package on shutdown: {} - {} v{}",
                    package_id, state.metadata.package_name, state.metadata.version
                );
            }
        }

        Ok(())
    }

    /// Returns the current status of the reconciler.
    pub async fn get_status(&self) -> ReconcilerStatus {
        let loaded_packages = self.loaded_packages.read().await;

        ReconcilerStatus {
            packages_loaded: loaded_packages.len(),
            package_details: loaded_packages
                .values()
                .map(|state| PackageStatusDetail {
                    package_name: state.metadata.package_name.clone(),
                    version: state.metadata.version.clone(),
                    task_count: state.task_namespaces.len(),
                    has_workflow: state.workflow_name.is_some(),
                })
                .collect(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl RegistryReconciler {
    /// Sets the place where the reactors of packages from their metadata
    /// document run (CLOACINA-T-1317), in place of the process-wide host.
    pub fn set_reactor_host(&mut self, host: Option<Arc<dyn crate::reactor::host::ReactorHost>>) {
        self.reactor_host = host;
    }

    /// Sets the graph scheduler for computation graph packages.
    pub fn with_graph_scheduler(self, scheduler: Arc<ComputationGraphScheduler>) -> Self {
        // Use try_write since this is called during initialization (not async)
        if let Ok(mut lock) = self.graph_scheduler.try_write() {
            *lock = Some(scheduler);
        }
        self
    }

    /// Attaches a cron registrar. The reconciler uses it to make a cron
    /// schedule for each `#[trigger(cron = ...)]` declaration of a loaded
    /// package, and to delete it on unload. This is the chained form, for a
    /// caller that sets up the reconciler in one expression.
    pub fn with_cron_registrar(mut self, registrar: Arc<dyn CronWorkflowRegistrar>) -> Self {
        self.cron_registrar = Some(registrar);
        self
    }
}

/// CLOACINA-T-0835: tells if this load failure means that the compiled artifact
/// is STALE. The rule is [`crate::registry::plugin_interface::is_stale_artifact_error`]
/// (CLOACINA-T-1085: this includes a library of a different plugin interface version).
fn is_stale_artifact_error(message: &str) -> bool {
    crate::registry::plugin_interface::is_stale_artifact_error(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_artifact_classifier_matches_abi_and_interface_hash() {
        assert!(is_stale_artifact_error(
            "Failed to load library at /tmp/x.so: incompatible ABI version: got 200, expected 500"
        ));
        assert!(is_stale_artifact_error(
            "interface hash mismatch: got 0xdead, expected 0xbeef"
        ));
        assert!(is_stale_artifact_error(
            &crate::registry::plugin_interface::interface_mismatch(7, 8)
        ));
        // Ordinary failures must NOT trigger a rebuild.
        assert!(!is_stale_artifact_error("No space left on device"));
        assert!(!is_stale_artifact_error(
            "declares 1 constructor node(s) but has NO bundled providers"
        ));
    }
    use std::time::Duration;
    use uuid::Uuid;

    #[test]
    fn test_reconciler_config_default() {
        let config = ReconcilerConfig::default();
        assert_eq!(config.reconcile_interval, Duration::from_secs(5));
        assert!(config.enable_startup_reconciliation);
        assert_eq!(config.package_operation_timeout, Duration::from_secs(30));
        assert!(config.continue_on_package_error);
        assert_eq!(config.default_tenant_id, "public");
    }

    #[test]
    fn test_reconcile_result_methods() {
        let result = ReconcileResult {
            packages_loaded: vec![Uuid::new_v4()],
            packages_unloaded: vec![],
            packages_failed: vec![],
            total_packages_tracked: 1,
            reconciliation_duration: Duration::from_millis(100),
        };

        assert!(result.has_changes());
        assert!(!result.has_failures());

        let result_no_changes = ReconcileResult {
            packages_loaded: vec![],
            packages_unloaded: vec![],
            packages_failed: vec![(Uuid::new_v4(), "error".to_string())],
            total_packages_tracked: 0,
            reconciliation_duration: Duration::from_millis(50),
        };

        assert!(!result_no_changes.has_changes());
        assert!(result_no_changes.has_failures());
    }

    #[test]
    fn test_reconciler_status() {
        let status = ReconcilerStatus {
            packages_loaded: 2,
            package_details: vec![
                PackageStatusDetail {
                    package_name: "pkg1".to_string(),
                    version: "1.0.0".to_string(),
                    task_count: 3,
                    has_workflow: true,
                },
                PackageStatusDetail {
                    package_name: "pkg2".to_string(),
                    version: "2.0.0".to_string(),
                    task_count: 1,
                    has_workflow: false,
                },
            ],
        };

        assert_eq!(status.packages_loaded, 2);
        assert_eq!(status.package_details.len(), 2);
        assert_eq!(status.package_details[0].package_name, "pkg1");
        assert!(status.package_details[0].has_workflow);
        assert!(!status.package_details[1].has_workflow);
    }

    #[test]
    fn test_reconciler_config_custom_values() {
        let config = ReconcilerConfig {
            reconcile_interval: Duration::from_secs(60),
            enable_startup_reconciliation: false,
            package_operation_timeout: Duration::from_secs(120),
            continue_on_package_error: false,
            default_tenant_id: "tenant-42".to_string(),
            require_signatures: false,
            verification_org_id: None,
            signature_trust_database: None,
            package_load_mode: PackageLoadMode::MetadataOnly,
            no_computation_graphs: None,
            no_rust_packages: None,
            no_python_packages: None,
        };

        // CLOACINA-T-1062: the tenant's org is asked first, then the server
        // org if one is set; the same org is not asked twice.
        let tenant_org = crate::security::tenant_org_id("tenant-42");
        assert_eq!(config.signature_org_ids(), vec![tenant_org]);
        let server_org = crate::UniversalUuid::new_v4();
        let with_server_org = ReconcilerConfig {
            verification_org_id: Some(server_org),
            ..config.clone()
        };
        assert_eq!(
            with_server_org.signature_org_ids(),
            vec![tenant_org, server_org]
        );
        let same_org = ReconcilerConfig {
            verification_org_id: Some(tenant_org),
            ..config.clone()
        };
        assert_eq!(same_org.signature_org_ids(), vec![tenant_org]);

        assert_eq!(config.reconcile_interval, Duration::from_secs(60));
        assert!(!config.enable_startup_reconciliation);
        assert_eq!(config.package_operation_timeout, Duration::from_secs(120));
        assert!(!config.continue_on_package_error);
        assert_eq!(config.default_tenant_id, "tenant-42");
    }

    #[test]
    fn test_reconcile_result_no_changes_no_failures() {
        let result = ReconcileResult {
            packages_loaded: vec![],
            packages_unloaded: vec![],
            packages_failed: vec![],
            total_packages_tracked: 5,
            reconciliation_duration: Duration::from_millis(10),
        };

        assert!(!result.has_changes());
        assert!(!result.has_failures());
        assert_eq!(result.total_packages_tracked, 5);
    }

    #[test]
    fn test_reconcile_result_unloaded_counts_as_change() {
        let result = ReconcileResult {
            packages_loaded: vec![],
            packages_unloaded: vec![Uuid::new_v4()],
            packages_failed: vec![],
            total_packages_tracked: 0,
            reconciliation_duration: Duration::from_millis(20),
        };

        assert!(result.has_changes());
        assert!(!result.has_failures());
    }

    #[test]
    fn test_reconcile_result_both_loaded_and_unloaded() {
        let result = ReconcileResult {
            packages_loaded: vec![Uuid::new_v4(), Uuid::new_v4()],
            packages_unloaded: vec![Uuid::new_v4()],
            packages_failed: vec![(Uuid::new_v4(), "timeout".to_string())],
            total_packages_tracked: 3,
            reconciliation_duration: Duration::from_secs(2),
        };

        assert!(result.has_changes());
        assert!(result.has_failures());
        assert_eq!(result.packages_loaded.len(), 2);
        assert_eq!(result.packages_unloaded.len(), 1);
        assert_eq!(result.packages_failed.len(), 1);
    }

    #[test]
    fn test_package_status_detail_fields() {
        let detail = PackageStatusDetail {
            package_name: "my-workflow".to_string(),
            version: "2.3.1".to_string(),
            task_count: 7,
            has_workflow: true,
        };

        assert_eq!(detail.package_name, "my-workflow");
        assert_eq!(detail.version, "2.3.1");
        assert_eq!(detail.task_count, 7);
        assert!(detail.has_workflow);
    }

    #[test]
    fn test_reconciler_status_empty() {
        let status = ReconcilerStatus {
            packages_loaded: 0,
            package_details: vec![],
        };

        assert_eq!(status.packages_loaded, 0);
        assert!(status.package_details.is_empty());
    }

    #[test]
    fn test_reconciler_config_clone() {
        let config = ReconcilerConfig::default();
        let cloned = config.clone();
        assert_eq!(config.reconcile_interval, cloned.reconcile_interval);
        assert_eq!(
            config.enable_startup_reconciliation,
            cloned.enable_startup_reconciliation
        );
        assert_eq!(config.default_tenant_id, cloned.default_tenant_id);
    }

    #[test]
    fn test_reconcile_result_clone() {
        let id = Uuid::new_v4();
        let result = ReconcileResult {
            packages_loaded: vec![id],
            packages_unloaded: vec![],
            packages_failed: vec![],
            total_packages_tracked: 1,
            reconciliation_duration: Duration::from_millis(50),
        };

        let cloned = result.clone();
        assert_eq!(cloned.packages_loaded, vec![id]);
        assert_eq!(cloned.reconciliation_duration, Duration::from_millis(50));
    }
}
