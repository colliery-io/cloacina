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

//! CLOACINA-T-1304: the author can write a task or trigger member body as `fn`
//! or as `async fn`. Both build with `#[constructor]`, and both run through the async
//! `TaskObject::execute` and `TriggerObject::poll`. The trigger cursor goes in
//! with `TriggerInvocation.cursor` and comes back in `PollOutcome.cursor`.

// The provider shell's native glue is gated on a `native` feature that this
// test crate does not declare.
#![allow(unexpected_cfgs)]

use cloacina_constructor_contract::__private::drive_without_runtime;
use cloacina_constructor_contract::{
    ConstructorError, PollOutcome, RetryHint, TASK_CONSTRUCTOR_INTERFACE_VERSION,
    TRIGGER_CONSTRUCTOR_INTERFACE_VERSION, TaskInvocation, TaskObject, TaskOutcome,
    TriggerInvocation, TriggerObject,
};
use cloacina_macros::{constructor, constructor_provider};

/// A future that is pending once (it wakes itself), then ready: a real await
/// point in an `async fn` body.
async fn yield_once() {
    let mut first = true;
    std::future::poll_fn(move |cx| {
        if first {
            first = false;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await
}

#[constructor(kind = task, name = "sync_prefix", version = "0.1.0")]
pub struct SyncPrefix {
    #[config]
    prefix: String,
    #[param(required)]
    name: String,
}

impl SyncPrefix {
    fn execute(&self) -> Result<(), ConstructorError> {
        self.set("result", format!("{}{}", self.prefix, self.name));
        Ok(())
    }
}

#[constructor(kind = task, name = "async_prefix", version = "0.1.0")]
pub struct AsyncPrefix {
    #[config]
    prefix: String,
    #[param(required)]
    name: String,
}

impl AsyncPrefix {
    async fn execute(&self) -> Result<(), ConstructorError> {
        yield_once().await;
        if self.name.is_empty() {
            return Err(ConstructorError::msg("empty name"));
        }
        // CLOACINA-T-1354: an error with a retry hint.
        if self.name == "busy" {
            return Err(ConstructorError::msg("busy").retry_after(7));
        }
        if self.name == "gone" {
            return Err(ConstructorError::msg("gone").never_retry());
        }
        self.set("result", format!("{}{}", self.prefix, self.name));
        Ok(())
    }
}

/// Counts from the cursor: each poll fires with the next number and returns it
/// as the new cursor. A sync body.
#[constructor(kind = trigger, name = "sync_counter", version = "0.1.0")]
pub struct SyncCounter {
    #[config]
    step: i64,
}

impl SyncCounter {
    fn poll(&self) -> Result<bool, ConstructorError> {
        let last = self.cursor().and_then(|c| c.as_i64()).unwrap_or(0);
        let next = last + self.step;
        self.set("n", next);
        self.set_cursor(next);
        Ok(true)
    }
}

/// The async form of the counter. It skips without a new cursor when the
/// cursor is at `stop`, and it fails when `step` is 0.
#[constructor(kind = trigger, name = "async_counter", version = "0.1.0")]
pub struct AsyncCounter {
    #[config]
    step: i64,
    #[config]
    stop: i64,
}

impl AsyncCounter {
    async fn poll(&self) -> Result<bool, ConstructorError> {
        yield_once().await;
        if self.step == 0 {
            return Err(ConstructorError::msg("step is 0"));
        }
        let last = self.cursor().and_then(|c| c.as_i64()).unwrap_or(0);
        if last >= self.stop {
            return Ok(false);
        }
        self.set_cursor(last + self.step);
        Ok(true)
    }
}

constructor_provider!(
    name = "member-forms",
    version = "0.1.0",
    task = [SyncPrefix, AsyncPrefix],
    trigger = [SyncCounter, AsyncCounter],
);

fn run<F: std::future::Future>(fut: F) -> F::Output {
    drive_without_runtime(fut).expect("the member future finishes")
}

fn task_invocation(name: &str) -> String {
    serde_json::to_string(&TaskInvocation {
        context_json: serde_json::json!({ "name": name }).to_string(),
        log_context: None,
    })
    .unwrap()
}

fn execute(member: &dyn TaskObject, name: &str) -> TaskOutcome {
    serde_json::from_str(&run(member.execute(task_invocation(name)))).unwrap()
}

fn poll(member: &dyn TriggerObject, cursor: Option<serde_json::Value>) -> PollOutcome {
    let inv = serde_json::to_string(&TriggerInvocation {
        context_json: None,
        cursor,
        log_context: None,
    })
    .unwrap();
    serde_json::from_str(&run(member.poll(inv))).unwrap()
}

fn result_of(outcome: &TaskOutcome) -> serde_json::Value {
    let ctx: serde_json::Value =
        serde_json::from_str(outcome.context_json.as_deref().unwrap()).unwrap();
    ctx["result"].clone()
}

#[test]
fn a_task_body_written_as_fn_runs_through_the_async_member() {
    let member = __SyncPrefixConfigured {
        cfg: __SyncPrefixConfig {
            prefix: "hi ".into(),
        },
    };
    let out = execute(&member, "world");
    assert!(out.success, "{out:?}");
    assert_eq!(result_of(&out), "hi world");
}

#[test]
fn a_task_body_written_as_async_fn_runs_and_its_error_comes_back() {
    let member = __AsyncPrefixConfigured {
        cfg: __AsyncPrefixConfig {
            prefix: "hey ".into(),
        },
    };
    let out = execute(&member, "there");
    assert!(out.success, "{out:?}");
    assert_eq!(result_of(&out), "hey there");

    let failed = execute(&member, "");
    assert!(!failed.success);
    assert_eq!(failed.error.as_deref(), Some("empty name"));
    assert_eq!(failed.retry_hint, None);
}

/// CLOACINA-T-1354: the retry hint of a member's error reaches the outcome.
#[test]
fn the_retry_hint_of_an_error_reaches_the_outcome() {
    let member = __AsyncPrefixConfigured {
        cfg: __AsyncPrefixConfig { prefix: "".into() },
    };
    let busy = execute(&member, "busy");
    assert_eq!(busy.error.as_deref(), Some("busy"));
    assert_eq!(busy.retry_hint, Some(RetryHint::After { secs: 7 }));
    let gone = execute(&member, "gone");
    assert_eq!(gone.error.as_deref(), Some("gone"));
    assert_eq!(gone.retry_hint, Some(RetryHint::Never));
}

#[test]
fn a_trigger_body_written_as_fn_reads_and_sets_the_cursor() {
    let member = __SyncCounterConfigured {
        cfg: __SyncCounterConfig { step: 5 },
    };
    // No cursor yet: it counts from 0.
    let first = poll(&member, None);
    assert!(first.fire);
    assert_eq!(first.cursor, Some(serde_json::json!(5)));
    // The next poll gets the cursor back.
    let second = poll(&member, first.cursor.clone());
    assert_eq!(second.cursor, Some(serde_json::json!(10)));
    let ctx: serde_json::Value =
        serde_json::from_str(second.context_json.as_deref().unwrap()).unwrap();
    assert_eq!(ctx["n"], 10);
}

#[test]
fn a_trigger_body_written_as_async_fn_keeps_the_cursor_it_did_not_set() {
    let member = __AsyncCounterConfigured {
        cfg: __AsyncCounterConfig { step: 1, stop: 3 },
    };
    let fired = poll(&member, Some(serde_json::json!(2)));
    assert!(fired.fire);
    assert_eq!(fired.cursor, Some(serde_json::json!(3)));

    // At the stop it skips and sets no cursor: the cursor it got comes back.
    let skipped = poll(&member, Some(serde_json::json!(3)));
    assert!(!skipped.fire);
    assert!(skipped.error.is_none());
    assert_eq!(skipped.cursor, Some(serde_json::json!(3)));
}

#[test]
fn a_failed_poll_returns_no_cursor() {
    let member = __AsyncCounterConfigured {
        cfg: __AsyncCounterConfig { step: 0, stop: 3 },
    };
    let failed = poll(&member, Some(serde_json::json!(1)));
    assert_eq!(failed.error.as_deref(), Some("step is 0"));
    assert_eq!(failed.cursor, None);
}

#[test]
fn an_old_invocation_without_a_cursor_still_polls() {
    let member = __SyncCounterConfigured {
        cfg: __SyncCounterConfig { step: 2 },
    };
    let out: PollOutcome = serde_json::from_str(&run(member.poll("{}".into()))).unwrap();
    assert!(out.fire);
    assert_eq!(out.cursor, Some(serde_json::json!(2)));
}

#[test]
fn the_member_futures_are_send_on_a_native_target() {
    fn is_send<T: Send>(_: &T) {}
    let task = __AsyncPrefixConfigured {
        cfg: __AsyncPrefixConfig { prefix: "x".into() },
    };
    is_send(&task.execute(task_invocation("y")));
    let trigger = __AsyncCounterConfigured {
        cfg: __AsyncCounterConfig { step: 1, stop: 1 },
    };
    is_send(&trigger.poll("{}".into()));
}

#[test]
fn the_manifest_gives_interface_version_2_for_task_and_trigger_members() {
    let manifest = __provider_manifest();
    assert_eq!(manifest.constructors.len(), 4);
    for member in &manifest.constructors {
        let expected = match member.primitive_kind {
            cloacina_constructor_contract::PrimitiveKind::Task => {
                TASK_CONSTRUCTOR_INTERFACE_VERSION
            }
            _ => TRIGGER_CONSTRUCTOR_INTERFACE_VERSION,
        };
        assert_eq!(member.interface_version, expected, "{}", member.name);
        assert_eq!(member.interface_version, 2, "{}", member.name);
    }
}
