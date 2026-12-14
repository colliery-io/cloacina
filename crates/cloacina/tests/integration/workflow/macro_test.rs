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

use cloacina::{Context, TaskError, task, workflow};

// Define test workflows using the new #[workflow] attribute macro

// CLOACINA-T-1224: `reactor(..)` entries of `triggers`.
#[workflow(
    name = "reactor_declared_workflow",
    triggers = [reactor("pricing", when = "payload.price > 100"), reactor("orders")]
)]
pub mod reactor_declared_workflow {
    use super::*;

    #[task]
    pub async fn alert(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

/// The workflow's descriptor carries the reactors it subscribes to, as the
/// `package!()` shell reads them into the package metadata.
#[test]
fn a_workflow_descriptor_carries_its_reactor_subscriptions() {
    let descriptor = cloacina::cloacina_workflow_plugin::inventory::iter::<
        cloacina::cloacina_workflow_plugin::WorkflowDescriptorEntry,
    >
        .into_iter()
        .find(|d| d.name == "reactor_declared_workflow")
        .expect("descriptor");
    let subs: Vec<(String, Option<String>)> = (descriptor.reactor_subscriptions)()
        .into_iter()
        .map(|s| (s.reactor, s.when))
        .collect();
    assert_eq!(
        subs,
        vec![
            (
                "pricing".to_string(),
                Some("payload.price > 100".to_string())
            ),
            ("orders".to_string(), None),
        ]
    );
}

#[workflow(
    name = "document_processing",
    description = "Process documents into knowledge base"
)]
pub mod document_processing {
    use super::*;

    #[task(id = "fetch_document", dependencies = [])]
    pub async fn fetch_document(
        _context: &mut Context<serde_json::Value>,
    ) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "extract_text", dependencies = ["fetch_document"])]
    pub async fn extract_text(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "generate_embeddings", dependencies = ["extract_text"])]
    pub async fn generate_embeddings(
        _context: &mut Context<serde_json::Value>,
    ) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "store_embeddings", dependencies = ["generate_embeddings"])]
    pub async fn store_embeddings(
        _context: &mut Context<serde_json::Value>,
    ) -> Result<(), TaskError> {
        Ok(())
    }
}

#[test]
fn test_workflow_macro_basic() {
    let _ = tracing_subscriber::fmt::try_init();

    // Workflow is auto-registered by #[workflow] macro
    let runtime = cloacina::Runtime::new();
    let wf = runtime
        .get_workflow("document_processing")
        .expect("document_processing workflow should be auto-registered");
    assert_eq!(wf.name(), "document_processing");
    assert!(!wf.metadata().version.is_empty());
    assert_eq!(
        wf.metadata().description,
        Some("Process documents into knowledge base".to_string())
    );
}

// CLOACINA-T-0732 regression guard: bare `#[task]` (no id, no deps) INSIDE a
// `#[workflow]` module. The workflow macro builds the compile-time DAG by
// reading the task attrs directly, so the id-defaults-to-fn-name behavior must
// hold here too — a downstream task can depend on a bare task by its fn name.
// (This path is what broke when only the task macro applied the default.)
#[workflow(name = "bare_task_workflow")]
pub mod bare_task_workflow {
    use super::*;

    #[task]
    pub async fn produce(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(dependencies = ["produce"])]
    pub async fn consume(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

#[test]
fn test_workflow_with_bare_tasks_registers() {
    let _ = tracing_subscriber::fmt::try_init();

    let runtime = cloacina::Runtime::new();
    let wf = runtime
        .get_workflow("bare_task_workflow")
        .expect("bare_task_workflow should auto-register with id-defaulted bare tasks");
    assert_eq!(wf.name(), "bare_task_workflow");
}

#[workflow(name = "parallel_execution")]
pub mod parallel_execution {
    use super::*;

    #[task(id = "task_a", dependencies = [])]
    pub async fn task_a(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "task_b", dependencies = [])]
    pub async fn task_b(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "task_c", dependencies = ["task_a", "task_b"])]
    pub async fn task_c(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

// CLOACINA-T-0859: a workflow declaring secrets via `#[workflow(secrets(...))]`.
// The declared secrets ride alongside params as encrypted `InputSlot`s in the
// `WorkflowDescriptorEntry.params` JSON the manifest/FFI metadata carries.
#[workflow(
    name = "secret_declaring_workflow",
    params(region: String = "us-east-1".to_string()),
    secrets(db_prod, stripe_key)
)]
pub mod secret_declaring_workflow {
    use super::*;

    #[task(id = "reach_out", dependencies = [])]
    pub async fn reach_out(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

#[test]
fn test_workflow_secrets_ride_manifest_metadata_as_encrypted_slots() {
    use cloacina::input_interface::InputSlot;

    let params_json =
        inventory::iter::<cloacina::cloacina_workflow_plugin::WorkflowDescriptorEntry>
            .into_iter()
            .find(|e| e.name == "secret_declaring_workflow")
            .map(|e| (e.params)())
            .expect("descriptor entry for secret_declaring_workflow should exist");

    let slots: Vec<InputSlot> =
        serde_json::from_str(&params_json).expect("params JSON should parse into InputSlots");

    // The plaintext param is present and unmarked.
    let region = slots.iter().find(|s| s.name == "region").unwrap();
    assert!(!region.encrypted);

    // Both declared secrets are present, marked encrypted + required.
    for name in ["db_prod", "stripe_key"] {
        let s = slots
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("secret slot '{name}' missing; got {slots:?}"));
        assert!(s.encrypted, "secret '{name}' should be marked encrypted");
        assert!(s.required, "secret '{name}' should be required");
    }
}

#[test]
fn test_workflow_macro_emits_inventory_entries() {
    // Smoke test for CLOACINA-T-0505: confirm that `#[workflow]` and `#[task]` emit
    // `inventory::submit!` entries in addition to the legacy `#[ctor]`
    // registration. The runtime will read these once CLOACINA-T-0506 lands.
    let workflow_names: Vec<&'static str> = inventory::iter::<cloacina::WorkflowEntry>
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(
        workflow_names.contains(&"document_processing"),
        "WorkflowEntry for document_processing should be present in inventory; saw {:?}",
        workflow_names
    );
    assert!(
        workflow_names.contains(&"parallel_execution"),
        "WorkflowEntry for parallel_execution should be present in inventory; saw {:?}",
        workflow_names
    );

    // Each task in the two workflows should appear in inventory too.
    let task_namespaces: Vec<String> = inventory::iter::<cloacina::TaskEntry>
        .into_iter()
        .map(|entry| (entry.namespace)().to_string())
        .collect();

    let expected_ids = [
        "fetch_document",
        "extract_text",
        "generate_embeddings",
        "store_embeddings",
        "task_a",
        "task_b",
        "task_c",
    ];
    for id in expected_ids {
        assert!(
            task_namespaces.iter().any(|ns| ns.ends_with(id)),
            "TaskEntry for {} should be present in inventory; saw {:?}",
            id,
            task_namespaces
        );
    }
}

#[test]
fn test_workflow_execution_levels() {
    let _ = tracing_subscriber::fmt::try_init();

    let runtime = cloacina::Runtime::new();
    let wf = runtime
        .get_workflow("parallel_execution")
        .expect("parallel_execution workflow should be auto-registered");

    let execution_levels = wf.get_execution_levels().unwrap();

    // Level 0: task_a and task_b (can run in parallel)
    assert_eq!(execution_levels[0].len(), 2);

    // Level 1: task_c (depends on both task_a and task_b)
    assert_eq!(execution_levels[1].len(), 1);
}

// CLOACINA-T-1027: a task inside a `#[workflow]` module is wrapped by the
// workflow macro. The wrapper must pass `Task::placement()` on, for the task
// in the workflow and for the task the inventory entry builds (the one a
// package reads its metadata from).
#[workflow(name = "placement_workflow")]
pub mod placement_workflow {
    use super::*;

    #[task(id = "small", dependencies = [])]
    pub async fn small(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(
        id = "big",
        dependencies = ["small"],
        pool = "large",
        cpu = "4",
        memory = "24Gi"
    )]
    pub async fn big(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

#[test]
fn test_workflow_tasks_keep_their_placement() {
    let runtime = cloacina::Runtime::new();
    let wf = runtime
        .get_workflow("placement_workflow")
        .expect("placement_workflow should be auto-registered");
    let in_workflow = |id: &str| {
        let ns = wf
            .get_task_ids()
            .into_iter()
            .find(|ns| ns.task_id == id)
            .unwrap_or_else(|| panic!("task {id} is in the workflow"));
        wf.get_task(&ns).expect("the task is in the workflow")
    };
    let in_inventory = |id: &str| {
        inventory::iter::<cloacina::TaskEntry>
            .into_iter()
            .find(|entry| {
                let ns = (entry.namespace)();
                ns.workflow_id == "placement_workflow" && ns.task_id == id
            })
            .map(|entry| (entry.constructor)())
            .unwrap_or_else(|| panic!("task {id} is in the inventory"))
    };

    for big in [in_workflow("big"), in_inventory("big")] {
        let placement = big.placement();
        assert_eq!(placement.pool_name(), "large");
        assert_eq!(placement.cpu_millis(), Some(4000));
        assert_eq!(placement.memory_bytes(), Some(24 << 30));
    }
    for small in [in_workflow("small"), in_inventory("small")] {
        assert!(small.placement().is_default());
    }
}

// CLOACINA-T-1045: `#[workflow(priority = N)]` sets the workflow's priority,
// `#[task(priority = N)]` the task's own. A task with none declares none: it
// takes its workflow's when a run is planned.
#[workflow(name = "priority_workflow", priority = 8)]
pub mod priority_workflow {
    use super::*;

    #[task(id = "plain", dependencies = [])]
    pub async fn plain(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "urgent", dependencies = ["plain"], priority = 1)]
    pub async fn urgent(_context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        Ok(())
    }
}

#[test]
fn test_workflow_and_task_priority_from_the_macros() {
    let runtime = cloacina::Runtime::new();
    let wf = runtime
        .get_workflow("priority_workflow")
        .expect("priority_workflow should be auto-registered");
    assert_eq!(wf.priority(), Some(8));
    let task = |id: &str| {
        let ns = wf
            .get_task_ids()
            .into_iter()
            .find(|ns| ns.task_id == id)
            .unwrap_or_else(|| panic!("task {id} is in the workflow"));
        wf.get_task(&ns).expect("the task is in the workflow")
    };
    assert_eq!(task("urgent").placement().priority, Some(1));
    assert_eq!(task("plain").placement().priority, None);

    // A workflow that declares none has none: the default applies.
    let plain = runtime
        .get_workflow("placement_workflow")
        .expect("placement_workflow should be auto-registered");
    assert_eq!(plain.priority(), None);

    // What a package's metadata is built from.
    let descriptor = inventory::iter::<cloacina::cloacina_workflow_plugin::WorkflowDescriptorEntry>
        .into_iter()
        .find(|descriptor| descriptor.name == "priority_workflow")
        .expect("the workflow has a descriptor");
    assert_eq!(descriptor.priority, Some(8));
}
