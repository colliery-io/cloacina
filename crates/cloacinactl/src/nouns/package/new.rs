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

//! `cloacinactl package new <name>`: make the source tree of a standard
//! `.cloacina` package (CLOACINA-T-0678 / CLOACINA-T-0680, COLLIERY-I-0118).
//!
//! It writes the layout that the server accepts. So `package pack` and the
//! upload work with no manual steps. `--kind` selects the package shape:
//! - `workflow`: `@cloaca.task` or `#[workflow]` tasks.
//! - `graph`: a computation graph (`ComputationGraphBuilder` or
//!   `#[computation_graph]`).
//! - `cron`: a workflow that a cron trigger fires (`#[trigger(on, cron)]` or
//!   `@cloaca.trigger(on=..., cron=...)`). The cron scheduler fires the `on`
//!   workflow on the schedule.
//!
//! Python packages use bare decorators. The loader makes the workflow or
//! graph context from `workflow_name` or `graph_name`. Rust packages depend
//! on the published `cloacina-*` crates, not on path dependencies in the
//! repository.

use std::fs;
use std::path::{Path, PathBuf};

use clap::ValueEnum;

use crate::shared::error::CliError;

/// The version pin of the `cloacina-*` dependencies of the new Rust
/// package.
const CLOACINA_CRATE_VERSION: &str = "0.15";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ScaffoldLang {
    Python,
    Rust,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ScaffoldKind {
    Workflow,
    Graph,
    Cron,
}

pub(crate) fn run(
    name: &str,
    lang: ScaffoldLang,
    kind: ScaffoldKind,
    path: Option<&Path>,
) -> Result<(), CliError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(CliError::UserError(
            "package name must not be empty".to_string(),
        ));
    }
    // The Python module / Rust workflow identifier derived from the package
    // name: hyphens aren't valid identifiers, so map them to underscores.
    let module = name.replace('-', "_");

    let dir = path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(name));

    if dir.exists()
        && fs::read_dir(&dir)
            .map(|mut d| d.next().is_some())
            .unwrap_or(false)
    {
        return Err(CliError::UserError(format!(
            "{} already exists and is not empty",
            dir.display()
        )));
    }

    match lang {
        ScaffoldLang::Python => scaffold_python(&dir, name, &module, kind)?,
        ScaffoldLang::Rust => scaffold_rust(&dir, name, &module, kind)?,
    }

    println!(
        "created {} {} package at {}",
        lang_label(lang),
        kind_label(kind),
        dir.display()
    );
    println!("next: cloacinactl package validate {}", dir.display());
    Ok(())
}

fn lang_label(lang: ScaffoldLang) -> &'static str {
    match lang {
        ScaffoldLang::Python => "python",
        ScaffoldLang::Rust => "rust",
    }
}

fn kind_label(kind: ScaffoldKind) -> &'static str {
    match kind {
        ScaffoldKind::Workflow => "workflow",
        ScaffoldKind::Graph => "graph",
        ScaffoldKind::Cron => "cron",
    }
}

/// Turn `my_graph` into `MyGraph`, for the class or type name of a
/// reactor.
fn pascal_case(module: &str) -> String {
    module
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut c = s.chars();
            match c.next() {
                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn write(path: &Path, contents: &str) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(CliError::Io)?;
    }
    fs::write(path, contents).map_err(CliError::Io)
}

// ---------------------------------------------------------------------------
// Python
// ---------------------------------------------------------------------------

fn scaffold_python(
    dir: &Path,
    name: &str,
    module: &str,
    kind: ScaffoldKind,
) -> Result<(), CliError> {
    match kind {
        ScaffoldKind::Workflow => scaffold_python_workflow(dir, name, module),
        ScaffoldKind::Graph => scaffold_python_graph(dir, name, module),
        ScaffoldKind::Cron => scaffold_python_cron(dir, name, module),
    }
}

fn scaffold_python_workflow(dir: &Path, name: &str, module: &str) -> Result<(), CliError> {
    let package_toml = format!(
        // CLOACINA-T-0735: the shared resolver defaults the fidius header
        // triple and infers language/entry_module from the layout — scaffold
        // the MINIMAL manifest so authors learn the real contract.
        r#"[package]
name = "{name}"
version = "0.1.0"

[metadata]
workflow_name = "{module}"
description = "{name} workflow"
"#
    );

    // Bare @cloaca.task decorators — the packaged loader builds the workflow
    // context from workflow_name before importing this module, so do NOT wrap
    // these in a WorkflowBuilder (that is for in-process runs only).
    let tasks_py = r#"import cloaca


@cloaca.task(id="hello", dependencies=[])
def hello(context):
    context.set("hello", "world")
    return context


@cloaca.task(id="goodbye", dependencies=["hello"])
def goodbye(context):
    context.set("done", True)
    return context
"#;

    write(&dir.join("package.toml"), &package_toml)?;
    write(&dir.join(format!("workflow/{module}/__init__.py")), "")?;
    write(&dir.join(format!("workflow/{module}/tasks.py")), tasks_py)?;
    Ok(())
}

fn scaffold_python_cron(dir: &Path, name: &str, module: &str) -> Result<(), CliError> {
    // Mirrors examples/features/workflows/python-cron: bare @cloaca.task
    // decorators plus a `@cloaca.trigger(on=..., cron=...)` declaration. The
    // cron scheduler fires the `on` workflow directly on the schedule — the
    // trigger function body is unused; its presence at import IS the
    // declaration (there is no triggers section in package.toml).
    let package_toml = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"

[metadata]
workflow_name = "{module}"
description = "{name} cron workflow"
"#
    );

    let tasks_py = format!(
        r#"import cloaca


@cloaca.task(id="beat", dependencies=[])
def beat(context):
    context.set("beat", True)
    return context


# Fires `{module}` on the schedule (5-field cron, optional leading seconds
# field; add `timezone="..."` for non-UTC). The cron scheduler fires the `on`
# workflow directly — this function body is unused.
@cloaca.trigger(on="{module}", cron="* * * * *")
def {module}_cron():
    pass
"#
    );

    write(&dir.join("package.toml"), &package_toml)?;
    write(&dir.join(format!("workflow/{module}/__init__.py")), "")?;
    write(&dir.join(format!("workflow/{module}/tasks.py")), &tasks_py)?;
    Ok(())
}

fn scaffold_python_graph(dir: &Path, name: &str, module: &str) -> Result<(), CliError> {
    let package_toml = format!(
        // CLOACINA-T-0735: minimal manifest — the resolver defaults the header
        // triple + language. `entry_module` stays explicit here because the
        // graph convention (`.graph`) differs from the resolver's `.tasks`
        // default.
        r#"[package]
name = "{name}"
version = "0.1.0"

[metadata]
graph_name = "{module}"
entry_module = "{module}.graph"
description = "{name} computation graph"
reaction_mode = "when_any"
input_strategy = "latest"
"#
    );

    let reactor_cls = format!("{}Reactor", pascal_case(module));
    let graph_py = format!(
        r#"import cloaca


# Accumulators receive boundary events and feed the graph's input nodes.
@cloaca.passthrough_accumulator
def input_stream(event):
    return event


# The reactor names the graph's accumulators and the firing criteria.
@cloaca.reactor(
    name="{module}",
    accumulators=["input_stream"],
    mode="when_any",
)
class {reactor_cls}:
    pass


# Bare ComputationGraphBuilder context — the loader binds the graph to
# graph_name from package.toml. @cloaca.node functions register at import.
with cloaca.ComputationGraphBuilder(
    "{module}",
    reactor={reactor_cls},
    graph={{
        "decide": {{
            "inputs": ["input_stream"],
            "routes": {{"Go": "act", "Stop": "halt"}},
        }},
        "act": {{}},
        "halt": {{}},
    }},
) as builder:

    @cloaca.node
    def decide(input_stream):
        if input_stream and input_stream.get("value", 0) > 0:
            return ("Go", {{"value": input_stream["value"]}})
        return ("Stop", {{"reason": "no positive value"}})

    @cloaca.node
    def act(signal):
        return {{"acted": True, "value": signal["value"]}}

    @cloaca.node
    def halt(reason):
        return {{"halted": True, "reason": reason["reason"]}}
"#
    );

    write(&dir.join("package.toml"), &package_toml)?;
    write(&dir.join(format!("workflow/{module}/__init__.py")), "")?;
    write(&dir.join(format!("workflow/{module}/graph.py")), &graph_py)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Rust
// ---------------------------------------------------------------------------

fn scaffold_rust(dir: &Path, name: &str, module: &str, kind: ScaffoldKind) -> Result<(), CliError> {
    write(
        &dir.join("Cargo.toml"),
        &rust_cargo_toml(name, kind == ScaffoldKind::Graph),
    )?;
    match kind {
        ScaffoldKind::Workflow => {
            write(
                &dir.join("package.toml"),
                &rust_package_toml(name, module, false),
            )?;
            write(&dir.join("src/lib.rs"), &rust_workflow_lib(name, module))?;
        }
        ScaffoldKind::Cron => {
            write(
                &dir.join("package.toml"),
                &rust_package_toml(name, module, false),
            )?;
            write(&dir.join("src/lib.rs"), &rust_cron_lib(name, module))?;
        }
        ScaffoldKind::Graph => {
            write(
                &dir.join("package.toml"),
                &rust_graph_package_toml(name, module),
            )?;
            write(&dir.join("src/lib.rs"), &rust_graph_lib(module))?;
        }
    }
    Ok(())
}

fn rust_cargo_toml(name: &str, graph: bool) -> String {
    // The graph template invokes `#[cloacina_macros::reactor]` /
    // `#[cloacina_macros::computation_graph]` directly (cloacina-workflow
    // re-exports only task/trigger/workflow) and the expansion references
    // computation-graph runtime types, so the graph kind carries the same
    // two extra deps the CI-built packaged-graph example does.
    let graph_deps = if graph {
        format!(
            "cloacina-computation-graph = \"{ver}\"\ncloacina-macros = \"{ver}\"\n",
            ver = CLOACINA_CRATE_VERSION
        )
    } else {
        String::new()
    };
    format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"

# `#[workflow]` makes the code of a package only with this feature. The default
# lets `cargo build` and `cargo test` compile the package as the server does.
[features]
default = ["packaged"]
packaged = []

# These are all the dependencies that a package needs. The compiler adds the
# cdylib crate type at build. The package needs no build.rs.
[dependencies]
{graph_deps}cloacina-workflow = {{ version = "{ver}", features = ["packaged", "macros"] }}
cloacina-workflow-plugin = "{ver}"
serde = {{ version = "1.0", features = ["derive"] }}
serde_json = "1.0"
"#,
        ver = CLOACINA_CRATE_VERSION
    )
}

fn rust_package_toml(name: &str, module: &str, _graph: bool) -> String {
    format!(
        // CLOACINA-T-0735: minimal manifest — the resolver defaults the header
        // triple and infers language from the crate layout.
        r#"[package]
name = "{name}"
version = "0.1.0"

[metadata]
workflow_name = "{module}"
description = "{name} workflow"
"#
    )
}

fn rust_graph_package_toml(name: &str, module: &str) -> String {
    format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
interface = "cloacina-workflow-plugin"
interface_version = 1
extension = "cloacina"

[metadata]
language = "rust"
graph_name = "{module}"
description = "{name} computation graph"
reaction_mode = "when_any"
input_strategy = "latest"
"#
    )
}

fn rust_workflow_lib(name: &str, module: &str) -> String {
    format!(
        r#"use cloacina_workflow::{{task, workflow}};
use cloacina_workflow::{{Context, TaskError}};

cloacina_workflow_plugin::package!();

#[workflow(name = "{module}", description = "{name} workflow")]
pub mod {module}_wf {{
    use super::*;

    #[task(id = "hello", dependencies = [])]
    pub async fn hello(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {{
        context.insert("hello", serde_json::json!("world"))?;
        Ok(())
    }}

    #[task(id = "goodbye", dependencies = ["hello"])]
    pub async fn goodbye(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {{
        context.insert("done", serde_json::json!(true))?;
        Ok(())
    }}
}}
"#
    )
}

fn rust_cron_lib(name: &str, module: &str) -> String {
    // A cron trigger binds to its workflow via `on` and is driven by the cron
    // scheduler — it is NOT listed in `#[workflow(triggers = [...])]` (that list
    // is for poll-trigger subscriptions). `package validate` enforces this.
    format!(
        r#"use cloacina_workflow::{{task, trigger, workflow}};
use cloacina_workflow::{{Context, TaskError}};

cloacina_workflow_plugin::package!();

// Fires `{module}` every 5 minutes (6-field cron, leading seconds).
#[trigger(on = "{module}", cron = "0 */5 * * * *")]
pub async fn {module}_cron() {{}}

#[workflow(name = "{module}", description = "{name} workflow")]
pub mod {module}_wf {{
    use super::*;

    #[task(id = "step", dependencies = [])]
    pub async fn step(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {{
        context.insert("ran", serde_json::json!(true))?;
        Ok(())
    }}
}}
"#
    )
}

fn rust_graph_lib(module: &str) -> String {
    let reactor = format!("{}Reactor", pascal_case(module));
    format!(
        r#"use serde::{{Deserialize, Serialize}};

cloacina_workflow_plugin::package!();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Input {{
    pub value: f64,
}}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoSignal {{
    pub value: f64,
}}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopReason {{
    pub reason: String,
}}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActResult {{
    pub acted: bool,
}}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HaltResult {{
    pub halted: bool,
}}

#[cloacina_macros::reactor(
    name = "{module}_reactor",
    accumulators = [input_stream],
    criteria = when_any(input_stream),
)]
pub struct {reactor};

#[cloacina_macros::computation_graph(
    trigger = reactor("{module}_reactor"),
    graph = {{
        decide(input_stream) => {{
            Go -> act,
            Stop -> halt,
        }},
    }}
)]
pub mod {module} {{
    use super::*;

    #[derive(Debug, Clone)]
    pub enum Decision {{
        Go(GoSignal),
        Stop(StopReason),
    }}

    pub async fn decide(input_stream: Option<&Input>) -> Decision {{
        match input_stream {{
            Some(i) if i.value > 0.0 => Decision::Go(GoSignal {{ value: i.value }}),
            _ => Decision::Stop(StopReason {{
                reason: "no positive value".to_string(),
            }}),
        }}
    }}

    pub async fn act(signal: &GoSignal) -> ActResult {{
        ActResult {{ acted: signal.value > 0.0 }}
    }}

    pub async fn halt(_reason: &StopReason) -> HaltResult {{
        HaltResult {{ halted: true }}
    }}
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn python_workflow_scaffold_canonical_layout() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("data-pipeline");
        run(
            "data-pipeline",
            ScaffoldLang::Python,
            ScaffoldKind::Workflow,
            Some(&dir),
        )
        .unwrap();

        assert!(dir.join("workflow/data_pipeline/__init__.py").exists());
        let tasks = fs::read_to_string(dir.join("workflow/data_pipeline/tasks.py")).unwrap();
        assert!(tasks.contains("@cloaca.task"));
        assert!(!tasks.contains("WorkflowBuilder"));

        let manifest = fs::read_to_string(dir.join("package.toml")).unwrap();
        assert!(manifest.contains("workflow_name = \"data_pipeline\""));
        // CLOACINA-T-0735 minimal manifest: entry_module is INFERRED from the layout for
        // python workflows (graphs keep it explicit — see the graph test).
        assert!(!manifest.contains("entry_module"));
    }

    #[test]
    fn python_graph_scaffold_canonical_layout() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("my-graph");
        run(
            "my-graph",
            ScaffoldLang::Python,
            ScaffoldKind::Graph,
            Some(&dir),
        )
        .unwrap();

        let graph = fs::read_to_string(dir.join("workflow/my_graph/graph.py")).unwrap();
        assert!(graph.contains("ComputationGraphBuilder"));
        assert!(graph.contains("@cloaca.reactor"));
        assert!(graph.contains("class MyGraphReactor"));

        let manifest = fs::read_to_string(dir.join("package.toml")).unwrap();
        assert!(manifest.contains("graph_name = \"my_graph\""));
        assert!(manifest.contains("entry_module = \"my_graph.graph\""));
        assert!(!manifest.contains("workflow_name"));
    }

    #[test]
    fn rust_workflow_scaffold_canonical_layout() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("my-workflow");
        run(
            "my-workflow",
            ScaffoldLang::Rust,
            ScaffoldKind::Workflow,
            Some(&dir),
        )
        .unwrap();

        let cargo = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        // Assert against the const, not a literal — a hardcoded "0.7" here
        // silently rotted three minors before being caught (0.10.0 release prep).
        assert!(cargo.contains(&format!(
            "cloacina-workflow = {{ version = \"{CLOACINA_CRATE_VERSION}\""
        )));
        assert!(!cargo.contains("__WORKSPACE__"));
        assert!(!cargo.contains("path ="));
        // CLOACINA-T-1607: a plain `cargo test` compiles the code of a package.
        let manifest: toml::Value = toml::from_str(&cargo).unwrap();
        assert_eq!(
            manifest["features"]["default"],
            toml::Value::Array(vec!["packaged".into()])
        );

        let lib = fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(lib.contains("cloacina_workflow_plugin::package!()"));
        assert!(lib.contains("pub mod my_workflow_wf"));
    }

    /// Each file of each scaffold, as `(path, text)`.
    fn scaffold_files(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scaffold_files(&path, out);
            } else {
                let text = fs::read_to_string(&path).unwrap();
                out.push((path, text));
            }
        }
    }

    /// CLOACINA-T-1611: no file of a new package carries a work code of
    /// this project (`CLOACINA-T-0737`, `CLOACI-T-0737`, `COLLIERY-I-0118`).
    #[test]
    fn no_scaffold_carries_a_work_code() {
        let tmp = TempDir::new().unwrap();
        for (l, lang) in [ScaffoldLang::Python, ScaffoldLang::Rust]
            .into_iter()
            .enumerate()
        {
            for (k, kind) in [
                ScaffoldKind::Workflow,
                ScaffoldKind::Graph,
                ScaffoldKind::Cron,
            ]
            .into_iter()
            .enumerate()
            {
                run(
                    "jobs",
                    lang,
                    kind,
                    Some(&tmp.path().join(format!("{l}-{k}"))),
                )
                .unwrap();
            }
        }
        let mut files = Vec::new();
        scaffold_files(tmp.path(), &mut files);
        assert!(files.len() >= 15, "{} files", files.len());
        for (path, text) in files {
            let code = text.as_bytes().windows(7).find(|w| {
                w[0] == b'-'
                    && w[1].is_ascii_uppercase()
                    && w[2] == b'-'
                    && w[3..].iter().all(u8::is_ascii_digit)
            });
            assert!(
                code.is_none(),
                "{} carries a work code: {}",
                path.display(),
                String::from_utf8_lossy(code.unwrap_or_default())
            );
        }
    }

    /// CLOACINA-T-1611: the Python scaffolds write no `language`. The
    /// workflow and cron scaffolds write no `entry_module` either. Each one
    /// validates, because the resolver reads both from the layout.
    #[tokio::test]
    async fn each_python_scaffold_validates_with_its_inferred_keys() {
        let tmp = TempDir::new().unwrap();
        for (k, kind) in [
            ScaffoldKind::Workflow,
            ScaffoldKind::Graph,
            ScaffoldKind::Cron,
        ]
        .into_iter()
        .enumerate()
        {
            let dir = tmp.path().join(format!("jobs-{k}"));
            run("data-pipeline", ScaffoldLang::Python, kind, Some(&dir)).unwrap();
            let written = fs::read_to_string(dir.join("package.toml")).unwrap();
            assert!(!written.contains("language"), "{written}");
            assert_eq!(
                written.contains("entry_module"),
                kind == ScaffoldKind::Graph,
                "{written}"
            );

            let meta = crate::nouns::package::manifest::read_metadata(&dir).unwrap();
            assert_eq!(meta.language, "python");
            let entry = if kind == ScaffoldKind::Graph {
                "data_pipeline.graph"
            } else {
                "data_pipeline.tasks"
            };
            assert_eq!(meta.entry_module.as_deref(), Some(entry));
            crate::nouns::package::validate::run(&dir, None)
                .await
                .unwrap();
        }
    }

    #[test]
    fn rust_cron_scaffold_binds_via_on_not_triggers_list() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("nightly");
        run(
            "nightly",
            ScaffoldLang::Rust,
            ScaffoldKind::Cron,
            Some(&dir),
        )
        .unwrap();

        let lib = fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(lib.contains("#[trigger(on = \"nightly\", cron ="));
        // The cron trigger must NOT be in the workflow's triggers list.
        assert!(!lib.contains("triggers = ["));
    }

    #[test]
    fn rust_graph_scaffold_sets_graph_name_and_macros() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("my-graph");
        run(
            "my-graph",
            ScaffoldLang::Rust,
            ScaffoldKind::Graph,
            Some(&dir),
        )
        .unwrap();

        let manifest = fs::read_to_string(dir.join("package.toml")).unwrap();
        assert!(manifest.contains("graph_name = \"my_graph\""));
        assert!(!manifest.contains("workflow_name"));

        let lib = fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(lib.contains("cloacina_macros::reactor"));
        assert!(lib.contains("cloacina_macros::computation_graph"));
        assert!(lib.contains("pub struct MyGraphReactor"));

        // The lib invokes cloacina_macros directly and its expansion needs the
        // computation-graph runtime — both must be real deps or the scaffold
        // doesn't compile as generated (CLOACINA-T-0912).
        let cargo = fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(cargo.contains("cloacina-macros = "));
        assert!(cargo.contains("cloacina-computation-graph = "));
    }

    #[test]
    fn python_cron_scaffold_binds_via_on_with_cron_schedule() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("nightly-py");
        run(
            "nightly-py",
            ScaffoldLang::Python,
            ScaffoldKind::Cron,
            Some(&dir),
        )
        .unwrap();

        let manifest = fs::read_to_string(dir.join("package.toml")).unwrap();
        assert!(manifest.contains("workflow_name = \"nightly_py\""));

        let tasks = fs::read_to_string(dir.join("workflow/nightly_py/tasks.py")).unwrap();
        // Cron binds the workflow via `on` + `cron` on the trigger decorator;
        // mutually exclusive with poll_interval (crates/cloacina-python
        // trigger.rs), so the scaffold must emit neither poll_interval nor a
        // WorkflowBuilder (packaged loaders use bare decorators).
        assert!(tasks.contains("@cloaca.trigger(on=\"nightly_py\", cron="));
        assert!(!tasks.contains("poll_interval"));
        assert!(!tasks.contains("WorkflowBuilder"));
        assert!(dir.join("workflow/nightly_py/__init__.py").exists());
    }

    #[test]
    fn refuses_non_empty_existing_dir() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("taken");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("something"), b"x").unwrap();

        let err = run(
            "taken",
            ScaffoldLang::Python,
            ScaffoldKind::Workflow,
            Some(&dir),
        )
        .unwrap_err();
        assert!(format!("{err:?}").contains("not empty"));
    }

    #[test]
    fn rejects_empty_name() {
        let tmp = TempDir::new().unwrap();
        let err = run(
            "  ",
            ScaffoldLang::Python,
            ScaffoldKind::Workflow,
            Some(tmp.path()),
        )
        .unwrap_err();
        assert!(format!("{err:?}").contains("must not be empty"));
    }
}
