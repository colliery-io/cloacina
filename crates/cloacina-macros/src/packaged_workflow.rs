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

//! The helpers that the `#[workflow]` macro uses for its checks:
//! - The rule that skips the checks.
//! - Cycle detection.
//! - Suggestions of similar task names.
//! - The graph data for the `graph_data_json` field of the manifest.
//!
//! This file once also held a separate `#[packaged_workflow]` attribute macro.
//! That code path came before COLLIERY-I-0101 and emitted its own `_ffi` plugin shell
//! for each macro. The unified `cloacina::package!()` shell macro replaced it.
//! CLOACINA-T-0555 removed the old parts, about 800 lines: the `#[packaged_workflow]`
//! attribute, the `generate_packaged_workflow_impl` emitter, the emitted
//! helpers `TaskMetadata` and `TaskMetadataCollection`, and the
//! `PackagedWorkflowAttributes` parser. `workflow_attr.rs` uses the helpers
//! that stay in this file.

use std::collections::{HashMap, HashSet};

/// True if the workflow macros skip their dependency and cycle checks for the
/// package that the compiler builds now (`CARGO_PKG_NAME`).
pub fn compile_checks_skipped() -> bool {
    skips_compile_checks(std::env::var("CARGO_PKG_NAME").ok().as_deref())
}

/// The rule of [`compile_checks_skipped`], for a package name.
///
/// CLOACINA-T-1198: the rule is an exact match. Only the package `cloacina`
/// skips the checks, because its own tests define tasks across modules.
/// Before, each crate with "test" in its name skipped them too.
pub fn skips_compile_checks(package_name: Option<&str>) -> bool {
    package_name == Some("cloacina")
}

/// Find cycles in the task dependencies of one package.
///
/// The function looks for cycles in one workflow only. It does not use the
/// global registry. It does a depth-first search of the local dependency graph.
///
/// # Arguments
///
/// * `task_dependencies` - The map of task IDs to their dependency lists.
///
/// # Returns
///
/// * `Ok(())` if the graph has no cycle.
/// * `Err(String)` with a description of the cycle if the graph has one.
pub fn detect_package_cycles(
    task_dependencies: &HashMap<String, Vec<String>>,
) -> Result<(), String> {
    let mut visited = HashSet::new();
    let mut rec_stack = HashSet::new();
    let mut path = Vec::new();

    for task_id in task_dependencies.keys() {
        if !visited.contains(task_id) {
            dfs_package_cycle_detection(
                task_id,
                task_dependencies,
                &mut visited,
                &mut rec_stack,
                &mut path,
            )?;
        }
    }

    Ok(())
}

fn dfs_package_cycle_detection(
    task_id: &str,
    task_dependencies: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
    rec_stack: &mut HashSet<String>,
    path: &mut Vec<String>,
) -> Result<(), String> {
    visited.insert(task_id.to_string());
    rec_stack.insert(task_id.to_string());
    path.push(task_id.to_string());

    if let Some(dependencies) = task_dependencies.get(task_id) {
        for dependency in dependencies {
            // Only check dependencies that are defined within this package
            if task_dependencies.contains_key(dependency) {
                if !visited.contains(dependency) {
                    dfs_package_cycle_detection(
                        dependency,
                        task_dependencies,
                        visited,
                        rec_stack,
                        path,
                    )?;
                } else if rec_stack.contains(dependency) {
                    // Found cycle - build cycle description
                    let cycle_start = path.iter().position(|x| x == dependency).unwrap_or(0);
                    let mut cycle: Vec<String> = path[cycle_start..].to_vec();
                    cycle.push(dependency.to_string()); // Complete the cycle

                    return Err(format!("{} -> {}", cycle.join(" -> "), dependency));
                }
            }
        }
    }

    rec_stack.remove(task_id);
    path.pop();
    Ok(())
}

/// The Levenshtein distance between two strings. The macro uses it to suggest
/// similar task names when a `dependencies = ["..."]` entry matches no task
/// of the package.
// Allow direct indexing in this classic DP algorithm — indices have
// mathematical meaning and `enumerate()` would obscure intent.
#[allow(clippy::needless_range_loop)]
pub fn calculate_levenshtein_distance(a: &str, b: &str) -> usize {
    let a_len = a.len();
    let b_len = b.len();

    if a_len == 0 {
        return b_len;
    }
    if b_len == 0 {
        return a_len;
    }

    let mut matrix = vec![vec![0; b_len + 1]; a_len + 1];

    for (i, row) in matrix.iter_mut().enumerate().take(a_len + 1) {
        row[0] = i;
    }
    for j in 0..=b_len {
        matrix[0][j] = j;
    }

    for i in 1..=a_len {
        for j in 1..=b_len {
            let cost = if a.chars().nth(i - 1) == b.chars().nth(j - 1) {
                0
            } else {
                1
            };
            matrix[i][j] = std::cmp::min(
                std::cmp::min(matrix[i - 1][j] + 1, matrix[i][j - 1] + 1),
                matrix[i - 1][j - 1] + cost,
            );
        }
    }

    matrix[a_len][b_len]
}

/// Find up to 3 task names near the target. A name is near when its
/// Levenshtein distance is 2 or less and less than half the target length.
/// The `#[workflow]` macro uses them to suggest fixes for typos in
/// `dependencies = [...]` entries.
pub fn find_similar_package_task_names(target: &str, available: &[String]) -> Vec<String> {
    available
        .iter()
        .filter_map(|name| {
            let distance = calculate_levenshtein_distance(target, name);
            if distance <= 2 && distance < target.len() / 2 {
                Some(name.clone())
            } else {
                None
            }
        })
        .take(3)
        .collect()
}

/// Build the JSON `graph_data` that the package manifest keeps. It holds the
/// nodes, the edges and the metadata. Thus a consumer can draw the DAG
/// without the task dependencies.
pub fn build_package_graph_data(
    detected_tasks: &HashMap<String, syn::Ident>,
    task_dependencies: &HashMap<String, Vec<String>>,
    package_name: &str,
) -> String {
    // Create nodes for each task
    let mut nodes = Vec::new();
    for task_id in detected_tasks.keys() {
        nodes.push(serde_json::json!({
            "id": task_id,
            "data": {
                "id": task_id,
                "name": task_id,
                "description": format!("Task: {}", task_id),
                "source_location": format!("src/{}.rs", package_name),
                "metadata": {}
            }
        }));
    }

    // Create edges for dependencies
    let mut edges = Vec::new();
    for (task_id, dependencies) in task_dependencies {
        for dependency in dependencies {
            // Only include edges for tasks within this package
            if detected_tasks.contains_key(dependency) {
                edges.push(serde_json::json!({
                    "from": dependency,
                    "to": task_id,
                    "data": {
                        "dependency_type": "data",
                        "weight": null,
                        "metadata": {}
                    }
                }));
            }
        }
    }

    // Calculate graph metadata
    let task_count = detected_tasks.len();
    let edge_count = edges.len();
    let root_tasks: Vec<&String> = detected_tasks
        .keys()
        .filter(|task_id| {
            task_dependencies
                .get(*task_id)
                .map(|deps| deps.is_empty())
                .unwrap_or(true)
        })
        .collect();
    let leaf_tasks: Vec<&String> = detected_tasks
        .keys()
        .filter(|task_id| {
            // A task is a leaf if no other task depends on it
            !task_dependencies
                .values()
                .any(|deps| deps.contains(task_id))
        })
        .collect();

    // Build the complete graph data structure
    let graph_data = serde_json::json!({
        "nodes": nodes,
        "edges": edges,
        "metadata": {
            "task_count": task_count,
            "edge_count": edge_count,
            "has_cycles": false, // We already validated no cycles exist
            "depth_levels": calculate_max_depth(task_dependencies),
            "root_tasks": root_tasks,
            "leaf_tasks": leaf_tasks
        }
    });

    graph_data.to_string()
}

fn calculate_max_depth(task_dependencies: &HashMap<String, Vec<String>>) -> usize {
    let mut max_depth = 0;

    for task_id in task_dependencies.keys() {
        let depth = calculate_task_depth(task_id, task_dependencies, &mut HashSet::new());
        max_depth = max_depth.max(depth);
    }

    max_depth + 1 // Convert to number of levels
}

fn calculate_task_depth(
    task_id: &str,
    task_dependencies: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
) -> usize {
    if visited.contains(task_id) {
        return 0; // Prevent infinite recursion
    }

    visited.insert(task_id.to_string());

    let dependencies = task_dependencies.get(task_id);
    match dependencies {
        None => 0,
        Some(deps) if deps.is_empty() => 0,
        Some(deps) => {
            let max_dep_depth = deps
                .iter()
                .filter(|dep| task_dependencies.contains_key(*dep)) // Only count local dependencies
                .map(|dep| calculate_task_depth(dep, task_dependencies, visited))
                .max()
                .unwrap_or(0);
            max_dep_depth + 1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // CLOACINA-T-1198: a crate whose name only contains "test" gets the
    // dependency and cycle checks; only the package `cloacina` skips them.
    #[test]
    fn only_the_package_cloacina_skips_the_compile_checks() {
        assert!(skips_compile_checks(Some("cloacina")));
        for name in [
            "contest",
            "latest-prices",
            "cloacina-testing",
            "test",
            "my_tests",
            "cloacina-macros",
        ] {
            assert!(!skips_compile_checks(Some(name)), "`{name}` must not skip");
        }
        assert!(!skips_compile_checks(None));
    }

    #[test]
    fn a_cycle_is_refused() {
        let deps: HashMap<String, Vec<String>> = [
            ("a".to_string(), vec!["b".to_string()]),
            ("b".to_string(), vec!["a".to_string()]),
        ]
        .into_iter()
        .collect();
        let err = detect_package_cycles(&deps).expect_err("a cycle is refused");
        assert!(err.contains("a") && err.contains("b"), "{err}");
    }
}
