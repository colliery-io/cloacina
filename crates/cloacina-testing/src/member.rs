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

//! Run one member of a constructor provider in a unit test (CLOACINA-T-1608).
//!
//! A test gives the config as JSON, keyed by field name, as a workflow gives
//! `config = { … }`. The member runs in the test process, not in the WASM
//! sandbox: no grant limits what it reaches.
//!
//! ```rust
//! use cloacina_constructor_contract::ConstructorError;
//! use cloacina_macros::constructor;
//! use cloacina_testing::TaskMemberRunner;
//! use serde_json::json;
//!
//! #[constructor(kind = task, name = "greet", version = "0.1.0")]
//! pub struct Greet {
//!     #[config(default = "Hello")]
//!     greeting: String,
//!     #[param(required)]
//!     name: String,
//! }
//!
//! impl Greet {
//!     fn execute(&self) -> Result<(), ConstructorError> {
//!         self.set("text", format!("{}, {}", self.greeting, self.name));
//!         Ok(())
//!     }
//! }
//!
//! # #[tokio::main]
//! # async fn main() {
//! let greet = TaskMemberRunner::new::<Greet>(json!({}));
//! let context = greet.run(json!({ "name": "Robin" })).await.unwrap();
//! assert_eq!(context["text"], "Hello, Robin");
//! # }
//! ```
//!
//! The helpers cover the task and the trigger members. Accumulator and reactor
//! members have no helper.

use cloacina_constructor_contract::{
    ConstructorError, ConstructorManifest, PollOutcome, TaskInvocation, TaskMember, TaskObject,
    TaskOutcome, TriggerInvocation, TriggerMember, TriggerObject,
};
use serde_json::{Map, Value};

/// The types of a `#[config]` field that the host can give a value to.
const CONFIG_TYPES: &[&str] = &[
    "String", "str", "bool", "i8", "i16", "i32", "i64", "isize", "u8", "u16", "u32", "u64",
    "usize", "f32", "f64",
];

/// One task member of a provider, with its config.
pub struct TaskMemberRunner {
    member: Box<dyn TaskObject>,
}

impl TaskMemberRunner {
    /// Makes the task member `M` with `config`: a JSON object with one key for
    /// each `#[config]` field. A field that you leave out gets its default.
    ///
    /// # Panics
    ///
    /// Panics when the host refuses the config too. The message names the
    /// field:
    ///
    /// - A key of `config` is not a field of the member.
    /// - A field with no default has no value.
    /// - A value has a different type.
    /// - The type of a field is not a string, a boolean, an integer or a float.
    #[track_caller]
    pub fn new<M: TaskMember>(config: Value) -> Self {
        let manifest = M::manifest();
        let member = bound_config(&manifest, config)
            .and_then(|config| M::from_config(config).map_err(|e| e.to_string()));
        match member {
            Ok(member) => Self { member },
            Err(e) => panic!("member '{}': {e}", manifest.name),
        }
    }

    /// Runs the member one time with `context`, a JSON object. Gives the
    /// context that the member returns: the incoming keys and the keys that
    /// the member set.
    ///
    /// # Errors
    ///
    /// Returns the error of the member, with its retry hint.
    /// Returns an error when `context` has no value for a required `#[param]` field.
    pub async fn run(&self, context: Value) -> Result<Value, ConstructorError> {
        let invocation = TaskInvocation {
            context_json: context.to_string(),
            log_context: None,
        };
        let outcome: TaskOutcome = decode(&self.member.execute(encode(&invocation)).await);
        if outcome.success {
            Ok(context_of(outcome.context_json))
        } else {
            let message = outcome.error.unwrap_or_default();
            Err(ConstructorError::msg(message).with_retry_hint(outcome.retry_hint))
        }
    }
}

/// One trigger member of a provider, with its config.
pub struct TriggerMemberRunner {
    member: Box<dyn TriggerObject>,
}

/// The result of one poll of a trigger member.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MemberPoll {
    /// True when the poll fires the workflow.
    pub fired: bool,
    /// The context of the fire: the keys that the member set. An empty object
    /// when the poll does not fire.
    pub context: Value,
    /// The cursor that the next poll gets.
    pub cursor: Option<Value>,
}

impl TriggerMemberRunner {
    /// Makes the trigger member `M` with `config`, as
    /// [`TaskMemberRunner::new`] does.
    ///
    /// # Panics
    ///
    /// Panics when the host refuses the config too, as [`TaskMemberRunner::new`] does.
    #[track_caller]
    pub fn new<M: TriggerMember>(config: Value) -> Self {
        let manifest = M::manifest();
        let member = bound_config(&manifest, config)
            .and_then(|config| M::from_config(config).map_err(|e| e.to_string()));
        match member {
            Ok(member) => Self { member },
            Err(e) => panic!("member '{}': {e}", manifest.name),
        }
    }

    /// Polls the member one time. `cursor` is the cursor of the last poll:
    /// `None` for the first one.
    ///
    /// # Errors
    ///
    /// Returns the error of the member. The host keeps the old cursor then.
    pub async fn poll(&self, cursor: Option<Value>) -> Result<MemberPoll, ConstructorError> {
        let invocation = TriggerInvocation {
            context_json: None,
            cursor,
            log_context: None,
        };
        let outcome: PollOutcome = decode(&self.member.poll(encode(&invocation)).await);
        match outcome.error {
            Some(message) => Err(ConstructorError::msg(message)),
            None => Ok(MemberPoll {
                fired: outcome.fire,
                context: context_of(outcome.context_json),
                cursor: outcome.cursor,
            }),
        }
    }
}

/// `config` with the defaults of the manifest. An error text when the host
/// refuses the config before it looks at the values.
fn bound_config(manifest: &ConstructorManifest, config: Value) -> Result<Value, String> {
    let Value::Object(mut given) = config else {
        return Err(format!("the config must be a JSON object, not {config}"));
    };
    let mut bound = Map::new();
    for field in &manifest.config_fields {
        if !CONFIG_TYPES.contains(&field.ty.as_str()) {
            return Err(format!(
                "config field '{}' has the type `{}`. A config field can be a string, a \
                 boolean, an integer or a float",
                field.name, field.ty
            ));
        }
        let value = match (given.remove(&field.name), &field.default) {
            (Some(value), _) => value,
            (None, Some(default)) => serde_json::from_str(default)
                .map_err(|e| format!("the default of config field '{}': {e}", field.name))?,
            (None, None) => {
                return Err(format!("config field '{}' has no value", field.name));
            }
        };
        bound.insert(field.name.clone(), value);
    }
    match given.keys().next() {
        Some(key) => Err(format!("'{key}' is not a #[config] field")),
        None => Ok(Value::Object(bound)),
    }
}

fn encode(invocation: &impl serde::Serialize) -> String {
    serde_json::to_string(invocation).expect("an invocation is JSON")
}

fn decode<T: serde::de::DeserializeOwned>(outcome: &str) -> T {
    serde_json::from_str(outcome).expect("a member returns its outcome as JSON")
}

fn context_of(context_json: Option<String>) -> Value {
    match context_json {
        Some(text) => serde_json::from_str(&text).expect("a member returns its context as JSON"),
        None => Value::Object(Map::new()),
    }
}

#[cfg(test)]
mod tests {
    // The members of the tests are in a crate with no `native` feature.
    #![allow(unexpected_cfgs)]

    use super::*;
    use cloacina_constructor_contract::RetryHint;
    use cloacina_macros::constructor;
    use serde_json::json;

    #[constructor(kind = task, name = "shout", version = "0.1.0")]
    pub struct Shout {
        #[config(default = "!")]
        mark: String,
        #[config]
        times: u32,
        #[param(required)]
        word: String,
    }

    impl Shout {
        async fn execute(&self) -> Result<(), ConstructorError> {
            tokio::task::yield_now().await;
            if self.word == "gone" {
                return Err(ConstructorError::msg("gone").never_retry());
            }
            let marks = self.mark.repeat(self.times as usize);
            self.set("shout", format!("{}{marks}", self.word));
            Ok(())
        }
    }

    #[constructor(kind = trigger, name = "count_to", version = "0.1.0")]
    pub struct CountTo {
        #[config]
        last: i64,
    }

    impl CountTo {
        fn poll(&self) -> Result<bool, ConstructorError> {
            let n = self.cursor().and_then(|c| c.as_i64()).unwrap_or(0) + 1;
            if self.last < 0 {
                return Err(ConstructorError::msg("nothing to count"));
            }
            if n > self.last {
                return Ok(false);
            }
            self.set("n", n);
            self.set_cursor(n);
            Ok(true)
        }
    }

    #[constructor(kind = task, name = "listed", version = "0.1.0")]
    pub struct Listed {
        #[config]
        names: Vec<String>,
    }

    impl Listed {
        fn execute(&self) -> Result<(), ConstructorError> {
            self.set("count", self.names.len() as i64);
            Ok(())
        }
    }

    /// The text of the panic of `make`.
    fn refusal<T>(make: impl FnOnce() -> T + std::panic::UnwindSafe) -> String {
        match std::panic::catch_unwind(make) {
            Ok(_) => panic!("the config must be refused"),
            Err(cause) => *cause.downcast::<String>().expect("a panic text"),
        }
    }

    #[tokio::test]
    async fn a_task_member_runs_with_its_config_and_the_context() {
        let shout = TaskMemberRunner::new::<Shout>(json!({ "times": 2 }));
        let context = shout
            .run(json!({ "word": "hey", "keep": true }))
            .await
            .unwrap();
        assert_eq!(
            context,
            json!({ "word": "hey", "keep": true, "shout": "hey!!" })
        );
    }

    #[tokio::test]
    async fn the_error_of_a_task_member_comes_back_with_its_hint() {
        let shout = TaskMemberRunner::new::<Shout>(json!({ "times": 1, "mark": "?" }));
        let error = shout.run(json!({ "word": "gone" })).await.unwrap_err();
        assert_eq!(error.message, "gone");
        assert_eq!(error.retry_hint, Some(RetryHint::Never));
        let error = shout.run(json!({})).await.unwrap_err();
        assert_eq!(error.message, "context missing required param `word`");
    }

    #[tokio::test]
    async fn a_trigger_member_polls_with_a_cursor() {
        let count = TriggerMemberRunner::new::<CountTo>(json!({ "last": 1 }));
        let first = count.poll(None).await.unwrap();
        assert!(first.fired);
        assert_eq!(first.context, json!({ "n": 1 }));
        assert_eq!(first.cursor, Some(json!(1)));
        let second = count.poll(first.cursor).await.unwrap();
        assert!(!second.fired);
        assert_eq!(second.context, json!({}));

        let none = TriggerMemberRunner::new::<CountTo>(json!({ "last": -1 }));
        assert_eq!(
            none.poll(None).await.unwrap_err().message,
            "nothing to count"
        );
    }

    #[test]
    fn a_config_that_the_host_refuses_is_a_panic_that_names_the_field() {
        let shout = |config| refusal(move || TaskMemberRunner::new::<Shout>(config));
        assert_eq!(
            shout(json!({})),
            "member 'shout': config field 'times' has no value"
        );
        assert_eq!(
            shout(json!({ "times": 1, "colour": "red" })),
            "member 'shout': 'colour' is not a #[config] field"
        );
        assert!(shout(json!({ "times": "two" })).contains("expected u32"));
        assert!(shout(json!([1])).contains("must be a JSON object"));
        assert!(
            refusal(|| TaskMemberRunner::new::<Listed>(json!({ "names": ["Sam"] })))
                .contains("config field 'names' has the type `Vec`")
        );
    }
}
