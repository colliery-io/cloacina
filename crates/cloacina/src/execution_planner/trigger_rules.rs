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

//! Trigger rules for conditional task execution.
//!
//! This module defines the trigger rule types and operators. The scheduler uses them
//! to decide from conditions when a task executes.

use serde::{Deserialize, Serialize};

use crate::task::TaskNamespace;

/// Trigger rule definitions for conditional task execution.
///
/// A trigger rule decides from conditions when a task executes.
/// A rule can combine conditions into complex execution logic.
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::execution_planner::{TriggerRule, TriggerCondition, ValueOperator};
/// use serde_json::json;
///
/// // Always execute
/// let always = TriggerRule::Always;
///
/// // Execute if all conditions are met
/// let all_conditions = TriggerRule::All {
///     conditions: vec![
///         TriggerCondition::TaskSuccess { task_name: "task1".to_string() },
///         TriggerCondition::ContextValue {
///             key: "status".to_string(),
///             operator: ValueOperator::Equals,
///             value: json!("ready")
///         }
///     ]
/// };
///
/// // Execute if any condition is met
/// let any_condition = TriggerRule::Any {
///     conditions: vec![
///         TriggerCondition::TaskFailed { task_name: "task1".to_string() },
///         TriggerCondition::TaskSkipped { task_name: "task2".to_string() }
///     ]
/// };
///
/// // Execute if no conditions are met
/// let none_condition = TriggerRule::None {
///     conditions: vec![
///         TriggerCondition::ContextValue {
///             key: "skip".to_string(),
///             operator: ValueOperator::Exists,
///             value: json!(true)
///         }
///     ]
/// };
/// ```
///
/// # Performance
///
/// The scheduler evaluates a rule as follows:
/// - It reads task states from the status map of the execution, and queries
///   the database only for a task that the map does not have.
/// - It loads the context of the task from the database for each context condition.
/// - It stops early for All/Any/None rules when one condition gives the result.
/// - It does not cache context values.
///
/// # Thread Safety
///
/// Trigger rules:
/// - do not change after creation
/// - are safe to share across threads
/// - have no side effects
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum TriggerRule {
    /// Always execute the task (default behavior).
    Always,
    /// Execute only if all conditions are true.
    All {
        /// The conditions to check.
        conditions: Vec<TriggerCondition>,
    },
    /// Execute if any condition is true.
    Any {
        /// The conditions to check.
        conditions: Vec<TriggerCondition>,
    },
    /// Execute only if no condition is true.
    None {
        /// The conditions to check.
        conditions: Vec<TriggerCondition>,
    },
}

/// One condition of a trigger rule.
///
/// Conditions are the building blocks of trigger rules. With them, a task can
/// execute or not from the state of other tasks or from context values.
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::execution_planner::{TriggerCondition, ValueOperator};
/// use serde_json::json;
///
/// // Task state conditions
/// let task_success = TriggerCondition::TaskSuccess { task_name: "task1".to_string() };
/// let task_failed = TriggerCondition::TaskFailed { task_name: "task2".to_string() };
/// let task_skipped = TriggerCondition::TaskSkipped { task_name: "task3".to_string() };
///
/// // Context value conditions
/// let context_equals = TriggerCondition::ContextValue {
///     key: "status".to_string(),
///     operator: ValueOperator::Equals,
///     value: json!("ready")
/// };
///
/// let context_exists = TriggerCondition::ContextValue {
///     key: "flag".to_string(),
///     operator: ValueOperator::Exists,
///     value: json!(true)
/// };
/// ```
///
/// # Performance
///
/// The scheduler evaluates a condition as follows:
/// - A task state condition reads the status map of the execution. It queries
///   the database only for a task that the map does not have.
/// - A context value condition loads the context from the database, then
///   compares in memory.
/// - The scheduler does not cache results.
///
/// # Thread Safety
///
/// Conditions:
/// - do not change after creation
/// - are safe to share across threads
/// - have no side effects
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum TriggerCondition {
    /// A condition on the successful completion of a task.
    TaskSuccess {
        /// The name of the task.
        task_name: String,
    },
    /// A condition on the failure of a task.
    TaskFailed {
        /// The name of the task.
        task_name: String,
    },
    /// A condition on a skip of a task.
    TaskSkipped {
        /// The name of the task.
        task_name: String,
    },
    /// A condition on a context value.
    ContextValue {
        /// The context key to read.
        key: String,
        /// The operator that compares the context value with `value`.
        operator: ValueOperator,
        /// The value to compare with.
        value: serde_json::Value,
    },
}

impl TriggerRule {
    /// The conditions of the rule; none for `Always`.
    pub fn conditions(&self) -> &[TriggerCondition] {
        match self {
            TriggerRule::Always => &[],
            TriggerRule::All { conditions }
            | TriggerRule::Any { conditions }
            | TriggerRule::None { conditions } => conditions,
        }
    }
}

impl TriggerCondition {
    /// The task a `TaskSuccess`, `TaskFailed` or `TaskSkipped` condition
    /// names, as written; `None` for `ContextValue`.
    pub fn task_name(&self) -> Option<&str> {
        match self {
            TriggerCondition::TaskSuccess { task_name }
            | TriggerCondition::TaskFailed { task_name }
            | TriggerCondition::TaskSkipped { task_name } => Some(task_name),
            TriggerCondition::ContextValue { .. } => None,
        }
    }

    /// The task that `name`, in a condition of the rule of `gated`, names
    /// (CLOACINA-T-1246).
    ///
    /// - A short name (`"plan"`) is the task of that name in the workflow of
    ///   `gated`.
    /// - A full name of the same package and workflow as `gated` is that task
    ///   under the tenant of `gated`. The `#[workflow]` macro writes its build
    ///   tenant into the rules of a package, and a server loads the package
    ///   under the tenant of a team.
    /// - The function takes another full name as given.
    ///
    /// `None`: the name is neither a short name nor a full name.
    pub fn resolve_task(gated: &TaskNamespace, name: &str) -> Option<TaskNamespace> {
        if !name.contains("::") {
            return Some(TaskNamespace::new(
                &gated.tenant_id,
                &gated.package_name,
                &gated.workflow_id,
                name,
            ));
        }
        let named = TaskNamespace::from_string(name).ok()?;
        if named.package_name == gated.package_name && named.workflow_id == gated.workflow_id {
            return Some(TaskNamespace::new(
                &gated.tenant_id,
                &gated.package_name,
                &gated.workflow_id,
                &named.task_id,
            ));
        }
        Some(named)
    }
}

/// The operators that compare context values in trigger conditions.
///
/// These operators define how a trigger condition compares and evaluates
/// a context value.
///
/// # Examples
///
/// ```rust,ignore
/// use cloacina::execution_planner::ValueOperator;
/// use serde_json::json;
///
/// // Basic comparisons
/// let equals = ValueOperator::Equals;      // ==
/// let not_equals = ValueOperator::NotEquals; // !=
/// let greater = ValueOperator::GreaterThan;  // >
/// let less = ValueOperator::LessThan;       // <
///
/// // String operations
/// let contains = ValueOperator::Contains;     // "hello".contains("ell")
/// let not_contains = ValueOperator::NotContains; // !"hello".contains("xyz")
///
/// // Existence checks
/// let exists = ValueOperator::Exists;       // key exists
/// let not_exists = ValueOperator::NotExists; // key doesn't exist
/// ```
///
/// # Performance
///
/// The scheduler evaluates an operator as follows:
/// - It compares by type: numbers for `GreaterThan` and `LessThan`, strings
///   or arrays for `Contains`.
/// - It does not convert types. For `GreaterThan`, `LessThan` and `Contains`,
///   a value of another type gives `false`.
/// - It does not cache results.
///
/// # Thread Safety
///
/// Operators:
/// - do not change
/// - are safe to share across threads
/// - have no side effects
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ValueOperator {
    /// An exact equality comparison.
    Equals,
    /// An inequality comparison.
    NotEquals,
    /// A greater-than comparison (for numbers).
    GreaterThan,
    /// A less-than comparison (for numbers).
    LessThan,
    /// A check that the value contains the expected value (for strings and arrays).
    Contains,
    /// A check that the value does not contain the expected value.
    NotContains,
    /// The key exists in the context.
    Exists,
    /// The key does not exist in the context.
    NotExists,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ── TriggerRule serialization ────────────────────────────────────

    #[test]
    fn trigger_rule_always_roundtrip() {
        let rule = TriggerRule::Always;
        let json = serde_json::to_string(&rule).unwrap();
        let deserialized: TriggerRule = serde_json::from_str(&json).unwrap();
        assert!(matches!(deserialized, TriggerRule::Always));
    }

    #[test]
    fn trigger_rule_all_roundtrip() {
        let rule = TriggerRule::All {
            conditions: vec![
                TriggerCondition::TaskSuccess {
                    task_name: "task1".to_string(),
                },
                TriggerCondition::ContextValue {
                    key: "status".to_string(),
                    operator: ValueOperator::Equals,
                    value: json!("ready"),
                },
            ],
        };
        let json = serde_json::to_string(&rule).unwrap();
        let deserialized: TriggerRule = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerRule::All { conditions } => assert_eq!(conditions.len(), 2),
            _ => panic!("Expected TriggerRule::All"),
        }
    }

    #[test]
    fn trigger_rule_any_roundtrip() {
        let rule = TriggerRule::Any {
            conditions: vec![TriggerCondition::TaskFailed {
                task_name: "task2".to_string(),
            }],
        };
        let json = serde_json::to_string(&rule).unwrap();
        let deserialized: TriggerRule = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerRule::Any { conditions } => assert_eq!(conditions.len(), 1),
            _ => panic!("Expected TriggerRule::Any"),
        }
    }

    #[test]
    fn trigger_rule_none_roundtrip() {
        let rule = TriggerRule::None {
            conditions: vec![TriggerCondition::TaskSkipped {
                task_name: "task3".to_string(),
            }],
        };
        let json = serde_json::to_string(&rule).unwrap();
        let deserialized: TriggerRule = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerRule::None { conditions } => assert_eq!(conditions.len(), 1),
            _ => panic!("Expected TriggerRule::None"),
        }
    }

    #[test]
    fn trigger_rule_all_empty_conditions() {
        let rule = TriggerRule::All { conditions: vec![] };
        let json = serde_json::to_string(&rule).unwrap();
        let deserialized: TriggerRule = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerRule::All { conditions } => assert!(conditions.is_empty()),
            _ => panic!("Expected TriggerRule::All"),
        }
    }

    // ── TriggerCondition serialization ───────────────────────────────

    #[test]
    fn condition_task_success_roundtrip() {
        let cond = TriggerCondition::TaskSuccess {
            task_name: "my_task".to_string(),
        };
        let json = serde_json::to_string(&cond).unwrap();
        assert!(json.contains("TaskSuccess"));
        let deserialized: TriggerCondition = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerCondition::TaskSuccess { task_name } => assert_eq!(task_name, "my_task"),
            _ => panic!("Expected TaskSuccess"),
        }
    }

    #[test]
    fn condition_task_failed_roundtrip() {
        let cond = TriggerCondition::TaskFailed {
            task_name: "fail_task".to_string(),
        };
        let json = serde_json::to_string(&cond).unwrap();
        let deserialized: TriggerCondition = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerCondition::TaskFailed { task_name } => assert_eq!(task_name, "fail_task"),
            _ => panic!("Expected TaskFailed"),
        }
    }

    #[test]
    fn condition_task_skipped_roundtrip() {
        let cond = TriggerCondition::TaskSkipped {
            task_name: "skip_task".to_string(),
        };
        let json = serde_json::to_string(&cond).unwrap();
        let deserialized: TriggerCondition = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerCondition::TaskSkipped { task_name } => assert_eq!(task_name, "skip_task"),
            _ => panic!("Expected TaskSkipped"),
        }
    }

    #[test]
    fn condition_context_value_roundtrip() {
        let cond = TriggerCondition::ContextValue {
            key: "count".to_string(),
            operator: ValueOperator::GreaterThan,
            value: json!(10),
        };
        let json = serde_json::to_string(&cond).unwrap();
        let deserialized: TriggerCondition = serde_json::from_str(&json).unwrap();
        match deserialized {
            TriggerCondition::ContextValue {
                key,
                operator,
                value,
            } => {
                assert_eq!(key, "count");
                assert!(matches!(operator, ValueOperator::GreaterThan));
                assert_eq!(value, json!(10));
            }
            _ => panic!("Expected ContextValue"),
        }
    }

    // ── ValueOperator serialization ─────────────────────────────────

    #[test]
    fn all_value_operators_roundtrip() {
        let operators = vec![
            ValueOperator::Equals,
            ValueOperator::NotEquals,
            ValueOperator::GreaterThan,
            ValueOperator::LessThan,
            ValueOperator::Contains,
            ValueOperator::NotContains,
            ValueOperator::Exists,
            ValueOperator::NotExists,
        ];
        for op in operators {
            let json = serde_json::to_string(&op).unwrap();
            let deserialized: ValueOperator = serde_json::from_str(&json).unwrap();
            // Verify the format string matches (Debug impl)
            assert_eq!(format!("{:?}", op), format!("{:?}", deserialized));
        }
    }

    // ── Deserialization from JSON literals ───────────────────────────

    #[test]
    fn trigger_rule_from_json_literal() {
        let json = r#"{"type":"Always"}"#;
        let rule: TriggerRule = serde_json::from_str(json).unwrap();
        assert!(matches!(rule, TriggerRule::Always));
    }

    #[test]
    fn trigger_rule_all_from_json_literal() {
        let json = r#"{
            "type": "All",
            "conditions": [
                {"type": "TaskSuccess", "task_name": "extract"},
                {"type": "ContextValue", "key": "ready", "operator": "Equals", "value": true}
            ]
        }"#;
        let rule: TriggerRule = serde_json::from_str(json).unwrap();
        match rule {
            TriggerRule::All { conditions } => {
                assert_eq!(conditions.len(), 2);
                assert!(matches!(
                    &conditions[0],
                    TriggerCondition::TaskSuccess { .. }
                ));
                assert!(matches!(
                    &conditions[1],
                    TriggerCondition::ContextValue { .. }
                ));
            }
            _ => panic!("Expected All"),
        }
    }
}
