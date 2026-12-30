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

//! The graphs of a package that its load drops (CLOACINA-T-1732).
//!
//! A package runs one computation graph at most: the `graph_name` of its
//! manifest. The import of a module can declare more, and the load says so.
//! The compiler stores the warnings with the version.

use cloacina_workflow_plugin::manifest::dropped_graph_warning;
use parking_lot::Mutex;

use crate::registration_scope::imported_package;

/// A graph that the import of a package declared.
struct DeclaredGraph {
    name: String,
    has_reactor: bool,
}

/// The graphs of the import that runs now. The loader clears the two lists
/// before each import.
static DECLARED: Mutex<Vec<DeclaredGraph>> = Mutex::new(Vec::new());
static WARNINGS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Takes the warnings of the last import of a package. The compiler puts them
/// into the document of the version.
pub fn take_package_warnings() -> Vec<String> {
    std::mem::take(&mut *WARNINGS.lock())
}

/// Forgets what an earlier import left.
pub(crate) fn forget() {
    DECLARED.lock().clear();
    WARNINGS.lock().clear();
}

/// Records a graph that a module declares during the import of a package.
pub(crate) fn declared(name: &str, has_reactor: bool) {
    if imported_package().is_some() {
        DECLARED.lock().push(DeclaredGraph {
            name: name.to_string(),
            has_reactor,
        });
    }
}

/// Warns of each graph that the load of this package drops. `loaded` is the
/// graph of a graph package, and `None` for a workflow package. There, a
/// graph with no reactor is not dropped: a task runs it with `invokes=`.
pub(crate) fn warn(loaded: Option<&str>) {
    let Some(package) = imported_package() else {
        return;
    };
    let mut graphs = std::mem::take(&mut *DECLARED.lock());
    match loaded {
        // The last graph with the name is the one that runs.
        Some(loaded) => {
            if let Some(runs) = graphs.iter().rposition(|graph| graph.name == loaded) {
                graphs.remove(runs);
            }
        }
        None => graphs.retain(|graph| graph.has_reactor),
    }
    for graph in graphs {
        let warning = dropped_graph_warning(&graph.name, loaded);
        tracing::warn!(
            tenant = %package.tenant_id,
            package = %package.package,
            graph = %graph.name,
            "package '{}': {warning}",
            package.package
        );
        WARNINGS.lock().push(warning);
    }
}
