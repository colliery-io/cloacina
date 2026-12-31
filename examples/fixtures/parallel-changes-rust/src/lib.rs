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

//! Parallel branches that change, remove and drop context keys
//! (CLOACINA-T-1723). `last` fails when its input is wrong, so a run that
//! completes is the proof.

use cloacina_workflow::{Context, TaskError, task, workflow};
use serde_json::{Value, json};

cloacina_workflow_plugin::package!();

#[workflow(
    name = "parallel_changes_rust",
    description = "Parallel branches that change and remove context keys",
    author = "fleet-e2e"
)]
pub mod parallel_changes_rust {
    use super::*;

    #[task(id = "split", dependencies = [], retry_attempts = 0)]
    pub async fn split(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert("status", json!("new"))?;
        context.insert("draft", json!(true))?;
        context.insert("rate", json!(0.1))?;
        Ok(())
    }

    #[task(id = "change", dependencies = ["split"], retry_attempts = 0)]
    pub async fn change(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("status", json!("done"))?;
        context.remove("draft");
        Ok(())
    }

    /// The change is one task before the dependency of `last`.
    #[task(id = "after_change", dependencies = ["change"], retry_attempts = 0)]
    pub async fn after_change(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "keep", dependencies = ["split"], retry_attempts = 0)]
    pub async fn keep(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    /// Returns a new context with only its own key. That removes no key.
    #[task(id = "fresh", dependencies = ["split"], retry_attempts = 0)]
    pub async fn fresh(context: &mut Context<Value>) -> Result<(), TaskError> {
        *context = Context::new();
        context.insert("fresh", json!(1))?;
        Ok(())
    }

    #[task(id = "last", dependencies = ["after_change", "fresh", "keep"], retry_attempts = 0)]
    pub async fn last(context: &mut Context<Value>) -> Result<(), TaskError> {
        for (key, expected) in [
            ("status", Some(json!("done"))),
            ("draft", None),
            ("rate", Some(json!(0.1))),
            ("fresh", Some(json!(1))),
        ] {
            let got = context.get(key);
            if got != expected.as_ref() {
                return Err(TaskError::ValidationFailed {
                    message: format!("{key}: got {got:?}, expected {expected:?}"),
                });
            }
        }
        Ok(())
    }
}
