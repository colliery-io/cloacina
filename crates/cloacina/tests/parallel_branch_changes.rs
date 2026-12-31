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

//! CLOACINA-T-1723: a task changes a context key, and a parallel branch only
//! passes the key on. The task that joins the branches reads the change,
//! whatever order it lists its dependencies in.

#![cfg(feature = "sqlite")]
#![allow(unexpected_cfgs)]

use std::sync::Arc;

use cloacina::executor::WorkflowExecutor;
use cloacina::runner::{DefaultRunner, DefaultRunnerConfig};
use cloacina::{Context, TaskError, task, workflow};
use serde_json::{Value, json};

#[workflow(name = "diamond", description = "One parent changes the key")]
pub mod diamond {
    use super::*;

    #[task(id = "split", dependencies = [])]
    pub async fn split(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert("status", json!("new"))?;
        Ok(())
    }

    #[task(id = "extract", dependencies = ["split"])]
    pub async fn extract(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("status", json!("done"))?;
        Ok(())
    }

    #[task(id = "enrich", dependencies = ["split"])]
    pub async fn enrich(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "last", dependencies = ["extract", "enrich"])]
    pub async fn last(context: &mut Context<Value>) -> Result<(), TaskError> {
        let read = context.get("status").cloned().unwrap_or(Value::Null);
        context.insert("last_read", read)?;
        Ok(())
    }
}

#[workflow(name = "long_branch", description = "The change is one task before the parent")]
pub mod long_branch {
    use super::*;

    #[task(id = "split", dependencies = [])]
    pub async fn split(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.insert("status", json!("new"))?;
        Ok(())
    }

    #[task(id = "b", dependencies = ["split"])]
    pub async fn b(context: &mut Context<Value>) -> Result<(), TaskError> {
        context.update("status", json!("done"))?;
        Ok(())
    }

    #[task(id = "d", dependencies = ["b"])]
    pub async fn d(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "c", dependencies = ["split"])]
    pub async fn c(_context: &mut Context<Value>) -> Result<(), TaskError> {
        Ok(())
    }

    #[task(id = "last", dependencies = ["d", "c"])]
    pub async fn last(context: &mut Context<Value>) -> Result<(), TaskError> {
        let read = context.get("status").cloned().unwrap_or(Value::Null);
        context.insert("last_read", read)?;
        Ok(())
    }
}

/// What the task `last` of `workflow` read under `status`.
async fn last_read(workflow: &str) -> Option<Value> {
    let dir = tempfile::tempdir().expect("temp dir");
    let url = format!("sqlite://{}", dir.path().join("branches.db").display());
    let config = DefaultRunnerConfig::builder()
        .enable_cron_scheduling(false)
        .enable_registry_reconciler(false)
        .build()
        .expect("runner config");
    let runner = DefaultRunner::builder()
        .database_url(&url)
        .with_config(config)
        .runtime_arc(Arc::new(cloacina::Runtime::new()))
        .build()
        .await
        .expect("runner");
    let result = runner
        .execute(workflow, Context::new())
        .await
        .expect("the run ends");
    runner.shutdown().await.expect("shutdown");
    result.final_context.get("last_read").cloned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_of_one_parent_stays_when_the_other_passed_the_key_on() {
    assert_eq!(last_read("diamond").await, Some(json!("done")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_further_up_a_branch_stays_when_the_other_branch_passed_the_key_on() {
    assert_eq!(last_read("long_branch").await, Some(json!("done")));
}

/// A float that each task only passes on is saved and loaded one time for each
/// task. It must keep its value, or it looks like a change.
#[test]
fn a_float_keeps_its_value_through_saves_and_loads() {
    let (mut seed, mut moved, mut most) = (0x9E37_79B9_7F4A_7C15_u64, 0, 0);
    for _ in 0..100_000 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        #[allow(clippy::cast_precision_loss)]
        let first = (seed >> 11) as f64 / (1_u64 << 40) as f64;
        let mut value = first;
        for _ in 0..5 {
            let mut context = Context::<Value>::new();
            context.insert("rate", json!(value)).unwrap();
            let text = context.to_json().unwrap();
            let loaded = Context::<Value>::from_json(text).unwrap();
            value = loaded.get("rate").and_then(Value::as_f64).unwrap();
        }
        let steps = value.to_bits().abs_diff(first.to_bits());
        moved += u32::from(steps != 0);
        most = most.max(steps);
    }
    assert_eq!(moved, 0, "{moved} of 100000 floats moved, by {most} steps at most");
}
