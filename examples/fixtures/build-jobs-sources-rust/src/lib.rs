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

// Build Jobs e2e fixture (CLOACINA-T-1487): one task that uses the crate of
// the git source and the crate of the registry source, so the build needs
// both.

use cloacina_workflow::{Context, TaskError, task, workflow};

cloacina_workflow_plugin::package!();

#[workflow(
    name = "build_jobs_sources_rust",
    description = "build jobs e2e fixture: a git dependency behind a token and a registry crate",
    author = "build-jobs-e2e"
)]
pub mod build_jobs_sources_rust {
    use super::*;

    #[task(retry_attempts = 0)]
    pub async fn sum(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let total = e2e_git_dep::git_value() + e2e_registry_dep::registry_value();
        context.insert("sources_total", serde_json::json!(total))?;
        Ok(())
    }
}
