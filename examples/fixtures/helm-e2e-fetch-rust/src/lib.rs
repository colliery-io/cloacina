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

// Helm e2e fixture (CLOACINA-T-1250): one trivial task. The lane checks that
// the chart's compiler fetches the crates and builds the package.

use cloacina_workflow::{Context, TaskError, task, workflow};

cloacina_workflow_plugin::package!();

#[workflow(
    name = "helm_e2e_fetch_rust",
    description = "helm e2e fixture: a Rust package built online by the chart's compiler",
    author = "helm-e2e"
)]
pub mod helm_e2e_fetch_rust {
    use super::*;

    #[task(retry_attempts = 0)]
    pub async fn noop(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        context.insert("helm_e2e_fetch_ran", serde_json::json!(true))?;
        Ok(())
    }
}
