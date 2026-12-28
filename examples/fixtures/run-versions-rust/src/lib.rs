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

// Fixture for a run that is in flight when a new version of its package loads
// (CLOACINA-T-1639). The test `crates/cloacina/tests/integration/
// sqlite_runner_run_versions.rs` builds it one time for each version. The
// environment variable `FIXTURE_VERSION` at the build is the version that the
// tasks write.
//
// - `first` waits until the file `gate` of the context exists.
// - `second` fails its first attempt, and passes its retry.

use std::path::Path;
use std::time::Duration;

use cloacina_workflow::{Context, TaskError, task, workflow};

cloacina_workflow_plugin::package!();

const VERSION: &str = match option_env!("FIXTURE_VERSION") {
    Some(version) => version,
    None => "none",
};

fn failed(task: &str, message: String) -> TaskError {
    TaskError::ExecutionFailed {
        message,
        task_id: task.to_string(),
        timestamp: cloacina_workflow::__private::chrono::Utc::now(),
    }
}

fn gate(context: &Context<serde_json::Value>) -> String {
    context
        .get("gate")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

#[workflow(
    name = "run_versions_workflow",
    description = "each task writes the version of its code",
    author = "run-versions"
)]
pub mod run_versions_workflow {
    use super::*;

    #[task(id = "first", retry_attempts = 0)]
    pub async fn first(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let gate = gate(context);
        while !Path::new(&gate).exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        context.insert("first", serde_json::json!(VERSION))?;
        Ok(())
    }

    #[task(id = "second", dependencies = ["first"], retry_attempts = 2, retry_delay_ms = 10)]
    pub async fn second(context: &mut Context<serde_json::Value>) -> Result<(), TaskError> {
        let attempt = format!("{}.second", gate(context));
        if !Path::new(&attempt).exists() {
            std::fs::write(&attempt, "one attempt")
                .map_err(|e| failed("second", format!("write {attempt}: {e}")))?;
            return Err(failed("second", "the first attempt fails".to_string()));
        }
        context.insert("second", serde_json::json!(VERSION))?;
        Ok(())
    }
}
