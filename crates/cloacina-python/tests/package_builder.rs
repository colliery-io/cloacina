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

//! CLOACINA-T-1731: a `cloaca.WorkflowBuilder` in the module of a package. The
//! workflow belongs to the package and to its tenant, whatever the arguments
//! name. Each package goes through the registry and one `reconcile()`, as on a
//! server that loads packages in its process: the reconcilers of the tenants
//! share one runtime. SQLite, in memory.

#![cfg(feature = "sqlite")]

use std::path::Path;
use std::sync::Arc;

use cloacina::Runtime;
use cloacina::computation_graph::scheduler::ComputationGraphScheduler;
use cloacina::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
use cloacina::reactor::endpoints::{EndpointRegistry, EndpointScope};
use cloacina::registry::workflow_registry::WorkflowRegistryImpl;
use cloacina::registry::{PackageLoadMode, ReconcilerConfig, RegistryReconciler};

type Registry = WorkflowRegistryImpl<UnifiedRegistryStorage>;

/// A task `load` that says whose code ran.
fn task(code_of: &str) -> String {
    format!(
        "@cloaca.task(id=\"load\", dependencies=[])\n\
         def load(context):\n    \
             context.set(\"code_of\", \"{code_of}\")\n    \
             return context\n"
    )
}

/// `text` as the body of a block.
fn indented(text: &str) -> String {
    text.lines().map(|line| format!("    {line}\n")).collect()
}

/// A `with WorkflowBuilder(<arguments>)` block with the task `load`.
fn builder(arguments: &str, code_of: &str) -> String {
    format!(
        "with cloaca.WorkflowBuilder({arguments}):\n{}",
        indented(&task(code_of))
    )
}

/// The tenant of a server: its database, its reconciler and its view of the
/// runtime.
struct Tenant {
    registry: Registry,
    reconciler: RegistryReconciler,
    runtime: Arc<Runtime>,
    tmp: tempfile::TempDir,
    _stop: tokio::sync::watch::Sender<bool>,
}

impl Tenant {
    async fn new(name: &str, shared: &Runtime) -> Self {
        pyo3::Python::initialize();
        cloacina_python::install();
        let db = cloacina::database::test_database().await;
        let registry = || {
            Registry::new(UnifiedRegistryStorage::new(db.clone()), db.clone()).expect("registry")
        };
        let config = ReconcilerConfig {
            default_tenant_id: name.to_string(),
            package_load_mode: PackageLoadMode::InProcess,
            ..ReconcilerConfig::default()
        };
        let runtime = Arc::new(shared.scoped_to_tenant(name));
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let reconciler = RegistryReconciler::new(Arc::new(registry()), config, stopped)
            .expect("reconciler")
            .with_runtime(runtime.clone());
        Self {
            registry: registry(),
            reconciler,
            runtime,
            tmp: tempfile::TempDir::new().unwrap(),
            _stop: stop,
        }
    }

    /// The tenant runs its graphs in `scheduler`.
    fn with_graphs(self, scheduler: &Arc<ComputationGraphScheduler>) -> Self {
        Self {
            reconciler: self.reconciler.with_graph_scheduler(scheduler.clone()),
            ..self
        }
    }

    /// Stores version 1.0.0 of the package `name` as built, and loads it. Its
    /// manifest has the line `subject`, and its module is `module`. `more` is
    /// the text of a second module, `more.py`.
    async fn load(&mut self, name: &str, subject: &str, module: &str, more: &str) -> uuid::Uuid {
        let archive = pack(self.tmp.path(), name, subject, module, more);
        let id = self
            .registry
            .register_workflow_package(archive)
            .await
            .expect("register the package");
        self.registry.claim_next_build().await.expect("claim");
        self.registry
            .mark_build_success(id, Vec::new())
            .await
            .expect("record the build");
        let result = self.reconciler.reconcile().await.expect("reconcile");
        assert_eq!(
            result.packages_loaded,
            vec![id],
            "{:?}",
            result.packages_failed
        );
        id
    }

    /// Deletes a package and runs one pass.
    async fn delete(&mut self, id: uuid::Uuid) {
        self.registry
            .unregister_workflow_package_by_id(id)
            .await
            .expect("delete the package");
        self.reconciler.reconcile().await.expect("reconcile");
    }

    /// Whose code the task of `workflow` runs. `None` when the tenant has no
    /// such workflow: a trigger that names it starts nothing.
    async fn code_of(&self, workflow: &str) -> Option<String> {
        let order = self
            .runtime
            .get_workflow(workflow)?
            .topological_sort()
            .expect("the order");
        let task = self.runtime.get_task(&order[0]).expect("the task");
        let out = task.execute(cloacina::Context::new()).await.expect("a run");
        Some(out.get("code_of")?.as_str()?.to_string())
    }

    /// Each task of the runtime, of all tenants, in order.
    fn tasks(&self) -> Vec<String> {
        let mut tasks: Vec<String> = self
            .runtime
            .task_namespaces()
            .iter()
            .map(ToString::to_string)
            .collect();
        tasks.sort();
        tasks
    }
}

fn pack(tmp: &Path, name: &str, subject: &str, module: &str, more: &str) -> Vec<u8> {
    let source = tmp.join(name);
    let top_level = name.replace('-', "_");
    let folder = source.join("workflow").join(&top_level);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        source.join("package.toml"),
        format!(
            r#"[package]
name = "{name}"
version = "1.0.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
{subject}
language = "python"
entry_module = "{top_level}.tasks"
"#
        ),
    )
    .unwrap();
    std::fs::write(folder.join("__init__.py"), "").unwrap();
    std::fs::write(folder.join("more.py"), format!("import cloaca\n\n{more}")).unwrap();
    std::fs::write(
        folder.join("tasks.py"),
        format!("import cloaca\n\n{module}"),
    )
    .unwrap();
    let archive = tmp.join(format!("{name}.cloacina"));
    fidius_core::package::pack_package(&source, Some(&archive)).unwrap();
    std::fs::read(&archive).unwrap()
}

fn code(of: &str) -> Option<String> {
    Some(of.to_string())
}

/// Two tenants that use the same name have two workflows. A builder that names
/// the tenant and the package of another tenant replaces nothing there. The
/// unload takes out all that the package has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_builder_registers_for_the_tenant_and_the_package_of_its_module() {
    let shared = Runtime::empty();
    let mut acme = Tenant::new("acme", &shared).await;
    let mut globex = Tenant::new("globex", &shared).await;

    let module = task("globex") + &builder("\"x\"", "globex x");
    globex
        .load("report", "workflow_name = \"report\"", &module, "")
        .await;
    let before = globex.tasks();
    assert_eq!(
        before,
        ["globex::report::report::load", "globex::report::x::load"]
    );

    let module = [
        task("acme"),
        builder("\"x\"", "acme x"),
        builder(
            "\"report\", tenant=\"globex\", package=\"report\"",
            "acme report",
        ),
    ]
    .concat();
    let id = acme
        .load("jobs", "workflow_name = \"jobs\"", &module, "")
        .await;

    assert_eq!(globex.code_of("report").await, code("globex"));
    assert_eq!(globex.code_of("x").await, code("globex x"));
    assert_eq!(globex.code_of("jobs").await, None);
    assert_eq!(acme.code_of("jobs").await, code("acme"));
    assert_eq!(acme.code_of("x").await, code("acme x"));
    assert_eq!(acme.code_of("report").await, code("acme report"));

    acme.delete(id).await;
    assert_eq!(acme.runtime.workflow_names(), Vec::<String>::new());
    assert_eq!(globex.tasks(), before);
    assert_eq!(globex.code_of("x").await, code("globex x"));
}

/// Two packages of one tenant, as on a daemon. A builder does not take the
/// name of a workflow of another package, and the unload of its package does
/// not remove that workflow. A workflow of a manifest takes the name of a
/// builder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_builder_takes_no_workflow_of_another_package() {
    let mut tenant = Tenant::new("public", &Runtime::empty()).await;
    tenant
        .load("t1731-a", "workflow_name = \"a\"", &task("a"), "")
        .await;
    let module = [
        task("b"),
        builder("\"a\"", "b as a"),
        builder("\"x\"", "b x"),
        builder("\"c\"", "b as c"),
    ]
    .concat();
    let b = tenant
        .load("t1731-b", "workflow_name = \"b\"", &module, "")
        .await;
    assert_eq!(tenant.code_of("a").await, code("a"));
    assert_eq!(tenant.code_of("c").await, code("b as c"));

    let module = task("c") + &builder("\"x\"", "c x");
    tenant
        .load("t1731-c", "workflow_name = \"c\"", &module, "")
        .await;
    assert_eq!(tenant.code_of("c").await, code("c"));
    assert_eq!(tenant.code_of("x").await, code("b x"));

    tenant.delete(b).await;
    assert_eq!(tenant.code_of("a").await, code("a"));
    assert_eq!(tenant.code_of("c").await, code("c"));
    assert_eq!(tenant.code_of("x").await, None);
}

/// A builder with the name of the manifest's workflow changes nothing in that
/// workflow: it keeps the functions of the module.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_builder_does_not_change_the_workflow_of_the_manifest() {
    let mut tenant = Tenant::new("public", &Runtime::empty()).await;
    let made = "def made():\n    \
                with cloaca.WorkflowBuilder(\"same\") as builder:\n        \
                    builder.add_task(\"load\")\n        \
                    return builder.build()\n\n\
                cloaca.register_workflow_constructor(\"alias\", made)\n";
    let module = [task("module"), builder("\"same\"", "builder"), made.into()].concat();
    let id = tenant
        .load("t1731-same", "workflow_name = \"same\"", &module, "")
        .await;
    assert_eq!(tenant.code_of("same").await, code("module"));
    assert_eq!(tenant.code_of("alias").await, code("builder"));

    tenant.delete(id).await;
    assert_eq!(tenant.runtime.workflow_names(), Vec::<String>::new());
    assert_eq!(tenant.tasks(), Vec::<String>::new());
}

/// A builder in a function of a second module is a builder of the package. A
/// task that calls it in a run registers nothing: the import is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_builder_in_a_later_call_registers_for_no_other_package() {
    let shared = Runtime::empty();
    let mut acme = Tenant::new("acme", &shared).await;
    let mut globex = Tenant::new("globex", &shared).await;
    globex
        .load("report", "workflow_name = \"report\"", &task("globex"), "")
        .await;

    let more = format!(
        "def make(name):\n{}",
        indented(&builder(
            "name, tenant=\"globex\", package=\"report\", workflow=\"report\"",
            "acme"
        ))
    );
    let module = "from t1731_late.more import make\n\
                  make(\"report\")\n\n\
                  @cloaca.task(id=\"load\", dependencies=[])\n\
                  def load(context):\n    \
                      try:\n        \
                          make(\"report\")\n        \
                          context.set(\"code_of\", \"registered\")\n    \
                      except ValueError as error:\n        \
                          context.set(\"code_of\", str(error))\n    \
                      return context\n";
    acme.load("t1731-late", "workflow_name = \"late\"", module, &more)
        .await;
    assert_eq!(acme.code_of("report").await, code("acme"));

    let before = acme.tasks();
    let answer = acme.code_of("late").await.expect("the task runs");
    assert!(answer.contains("outside a Runtime scope"), "{answer}");
    assert_eq!(acme.tasks(), before);
    assert_eq!(globex.code_of("report").await, code("globex"));
}

/// The module of a graph package: the workflow belongs to the package of the
/// manifest, and goes with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_builder_in_a_graph_module_belongs_to_its_package() {
    let mut tenant = Tenant::new("public", &Runtime::empty()).await;
    let graph = r#"
@cloaca.passthrough_accumulator
def ticks(event):
    return event

@cloaca.reactor(name="t1731_reactor", accumulators=["ticks"], mode="when_any")
class TickReactor:
    pass

with cloaca.ComputationGraphBuilder("t1731_graph", reactor=TickReactor, graph={
    "entry": {"inputs": ["ticks"]},
}) as graph:

    @cloaca.node
    def entry(ticks):
        return {"seen": True}

"#;
    let module = graph.to_string() + &builder("\"x\"", "graph x");
    let id = tenant
        .load("t1731-graph", "graph_name = \"t1731_graph\"", &module, "")
        .await;
    assert_eq!(tenant.tasks(), ["public::t1731-graph::x::load"]);
    assert_eq!(tenant.code_of("x").await, code("graph x"));

    tenant.delete(id).await;
    assert_eq!(tenant.tasks(), Vec::<String>::new());
    assert_eq!(tenant.runtime.workflow_names(), Vec::<String>::new());
}

/// CLOACINA-T-1740: a node, a poll function and a trigger import a module of
/// the package for the first time when they run. The files of the package go
/// when it is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_node_a_poll_and_a_trigger_import_a_module_of_the_package() {
    let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
    let mut tenant = Tenant::new("public", &Runtime::empty())
        .await
        .with_graphs(&scheduler);
    let written = tenant.tmp.path().join("node");
    let module = format!(
        r#"
@cloaca.polling_accumulator(interval="50ms")
def t1740_ticks():
    from . import more
    return {{"poll": more.CODE}}

@cloaca.reactor(name="t1740_reactor", accumulators=["t1740_ticks"], mode="when_any")
class TickReactor:
    pass

@cloaca.trigger(name="t1740_trigger", on="other", poll_interval="1h")
def t1740_trigger():
    from . import more
    return more.CODE == "more"

with cloaca.ComputationGraphBuilder("t1740_graph", reactor=TickReactor, graph={{
    "entry": {{"inputs": ["t1740_ticks"]}},
}}) as graph:

    @cloaca.node
    def entry(ticks):
        import os
        from . import more
        path = r"{}"
        with open(path + ".new", "w") as out:
            out.write("\n".join([ticks["poll"], more.CODE, __file__]))
        os.replace(path + ".new", path)
        return {{"seen": True}}
"#,
        written.display()
    );
    let subject = "graph_name = \"t1740_graph\"";
    let id = tenant
        .load("t1740-graph", subject, &module, "CODE = \"more\"\n")
        .await;

    wait_for("the node", || written.exists()).await;
    let text = std::fs::read_to_string(&written).unwrap();
    let [poll, node, file] = text.lines().collect::<Vec<_>>()[..] else {
        panic!("{text}");
    };
    assert_eq!([poll, node], ["more", "more"]);
    let trigger = tenant
        .runtime
        .get_trigger("t1740_trigger")
        .expect("trigger");
    let fired = trigger.poll().await.expect("a poll");
    assert!(matches!(fired, cloacina::trigger::TriggerResult::Fire(_)));

    drop(trigger);
    assert!(Path::new(file).exists());
    tenant.delete(id).await;
    wait_for("the removal of the files", || !Path::new(file).exists()).await;
}

/// Waits until `done` is true.
async fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "no {what}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// CLOACINA-T-1738: two tenants of one process have a graph package of the
/// same name, with a graph, a reactor and an accumulator of the same names.
/// Both load, and each graph runs the code of its own tenant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn two_tenants_have_a_graph_of_the_same_name() {
    let shared = Runtime::empty();
    let endpoints = EndpointRegistry::new();
    let scheduler = Arc::new(ComputationGraphScheduler::new(endpoints.clone()));
    let tmp = tempfile::TempDir::new().unwrap();
    let mut tenants = Vec::new();
    for name in ["acme", "globex"] {
        let written = tmp.path().join(name);
        let module = format!(
            r#"
@cloaca.passthrough_accumulator
def ticks(event):
    return event

@cloaca.reactor(name="t1738_reactor", accumulators=["ticks"], mode="when_any")
class TickReactor:
    pass

with cloaca.ComputationGraphBuilder("t1738_graph", reactor=TickReactor, graph={{
    "entry": {{"inputs": ["ticks"]}},
}}) as graph:

    @cloaca.node
    def entry(ticks):
        with open(r"{}", "w") as out:
            out.write("{name}")
        return {{"seen": True}}
"#,
            written.display()
        );
        let mut tenant = Tenant::new(name, &shared).await.with_graphs(&scheduler);
        let subject = "graph_name = \"t1738_graph\"";
        tenant.load("t1738-graph", subject, &module, "").await;
        tenants.push((name, tenant, written));
    }

    for (name, _, written) in &tenants {
        endpoints
            .send_to_accumulator_waiting(
                "ticks",
                EndpointScope::of(Some(name)),
                br#"{"n": 1}"#.to_vec(),
            )
            .await
            .expect("send an event");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !written.exists() || std::fs::read(written).unwrap().is_empty() {
            assert!(std::time::Instant::now() < deadline, "no fire for {name}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(std::fs::read_to_string(written).unwrap(), *name);
    }
}

/// The module of a graph package. Its polling accumulator `t1741_ticks` gives
/// `code`, and its node writes what it got into the file `written`.
fn polling_graph(code: &str, written: &Path) -> String {
    format!(
        r#"
@cloaca.polling_accumulator(interval="50ms")
def t1741_ticks():
    return {{"code_of": "{code}"}}

@cloaca.reactor(name="{code}_reactor", accumulators=["t1741_ticks"], mode="when_any")
class TickReactor:
    pass

with cloaca.ComputationGraphBuilder("{code}_graph", reactor=TickReactor, graph={{
    "entry": {{"inputs": ["t1741_ticks"]}},
}}) as graph:

    @cloaca.node
    def entry(ticks):
        with open(r"{}", "a") as out:
            out.write(ticks["code_of"] + "\n")
        return {{"seen": True}}
"#,
        written.display()
    )
}

/// CLOACINA-T-1741: the packages of three tenants have a polling accumulator of
/// the same name. Each one polls the function of its own package. An
/// accumulator of that name and another type in a fourth tenant changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(python_import)]
async fn a_polling_accumulator_polls_the_function_of_its_package() {
    let shared = Runtime::empty();
    let scheduler = Arc::new(ComputationGraphScheduler::new(EndpointRegistry::new()));
    let tmp = tempfile::TempDir::new().unwrap();
    let mut other = Tenant::new("other", &shared).await.with_graphs(&scheduler);
    let kind = "@cloaca.passthrough_accumulator\ndef t1741_ticks(event):\n    return event\n\n\
                @cloaca.reactor(name=\"t1741_other\", accumulators=[\"t1741_ticks\"], mode=\"when_any\")\n\
                class OtherReactor:\n    pass\n\n";
    other
        .load(
            "t1741-other",
            "workflow_name = \"t1741_other\"",
            &(kind.to_string() + &task("other")),
            "",
        )
        .await;

    let mut files = Vec::new();
    let mut tenants = Vec::new();
    for (tenant, package, code) in [
        ("acme", "t1741-graph", "t1741_first"),
        ("globex", "t1741-graph", "t1741_second"),
        ("initech", "t1741-more", "t1741_third"),
    ] {
        let mut tenant = Tenant::new(tenant, &shared).await.with_graphs(&scheduler);
        let written = tmp.path().join(code);
        let subject = format!("graph_name = \"{code}_graph\"");
        tenant
            .load(package, &subject, &polling_graph(code, &written), "")
            .await;
        files.push((code, written));
        tenants.push(tenant);
    }
    let lines = |file: &Path| std::fs::read_to_string(file).unwrap_or_default();
    for (code, written) in &files {
        wait_for(code, || lines(written).lines().count() >= 3).await;
    }
    for (code, written) in &files {
        let text = lines(written);
        assert!(text.lines().all(|line| line == *code), "{code}: {text}");
    }
}
