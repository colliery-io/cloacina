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

//! The unit tests of `fleet_executor`.

use super::*;
#[allow(unused_imports)]
use cloacina_fleet_protocol::host_target_triple;

// ── CLOACINA-T-1014: time limits ─────────────────────────────────────────

/// CLOACINA-T-1028: the cancel of a dispatch is a push of its own kind to
/// the agent, and names the dispatch.
#[test]
fn a_cancel_is_a_push_of_its_own_kind_that_names_the_dispatch() {
    let row = cancel_row(
        "agent:agent-a".to_string(),
        Some("acme".to_string()),
        "00000000-0000-0000-0000-000000001028",
        "dispatch-1",
        "the server's wait for the result ended",
    )
    .unwrap();
    assert_eq!(row.recipient, "agent:agent-a");
    assert_eq!(row.kind, "agent_cancel");
    assert_ne!(row.kind, WORK_PACKET_KIND);
    assert_eq!(row.tenant_id.as_deref(), Some("acme"));
    let packet: CancelPacket = serde_json::from_slice(&row.payload).unwrap();
    assert_eq!(packet.dispatch_id, "dispatch-1");
    assert_eq!(
        packet.task_execution_id,
        "00000000-0000-0000-0000-000000001028"
    );
    assert_eq!(packet.protocol_version, AGENT_PROTOCOL_VERSION);
}

#[test]
fn a_task_with_a_ten_minute_limit_gets_ten_minutes_in_the_packet_and_the_wait() {
    let limits = FleetTaskTimeLimits::default();
    let limit = limits.limit_for(Some(Duration::from_secs(600)));
    assert_eq!(limit.seconds, 600, "the packet carries the task's limit");
    assert_eq!(limit.capped_from, None);
    assert_eq!(
        limit.result_wait(),
        Duration::from_secs(600) + RESULT_WAIT_GRACE,
        "the server waits the limit plus the grace, not a fixed 300 s"
    );
}

// ── CLOACINA-T-1518: the grant of workflow secrets at dispatch ─────────

fn workflow_secret(name: &str, packages: &[&str]) -> WorkflowSecretRef {
    WorkflowSecretRef {
        name: name.into(),
        k8s_secret: format!("{name}-k8s"),
        packages: packages.iter().map(|p| p.to_string()).collect(),
        declared: true,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    }
}

fn grant_of(package: &str, declared: &[&str], bindings: &[(&str, &str)]) -> SecretGrant {
    let declared: Vec<String> = declared.iter().map(|d| d.to_string()).collect();
    let bindings = bindings
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    SecretGrant::from_declaration(package, Some("1.0.0"), Some(&declared), &bindings)
}

/// Package A, named in the file, gets the workflow secret it declares as
/// a name in the packet, with no binding and nothing to wrap.
#[test]
fn a_package_of_the_list_gets_the_workflow_secret_by_name() {
    let grant = grant_of("orders_etl", &["orders-db"], &[]);
    let split = split_workflow_secrets(
        "orders_etl",
        &[],
        &grant,
        &[workflow_secret("orders-db", &["orders_etl"])],
    );
    assert_eq!(split, Ok((Vec::new(), vec!["orders-db".to_string()])));
}

/// Package B declares the name too, but the file does not name B. The
/// server refuses the dispatch with a text that names the secret and B.
#[test]
fn a_package_outside_the_list_is_refused() {
    let grant = grant_of("billing", &["orders-db"], &[]);
    let split = split_workflow_secrets(
        "billing",
        &[],
        &grant,
        &[workflow_secret("orders-db", &["orders_etl"])],
    );
    let (name, message) = split.unwrap_err();
    assert_eq!(name, "orders-db");
    assert!(message.contains("`billing`"), "{message}");
    assert!(message.contains("orders-db"), "{message}");
}

/// A run binding `db -> orders-db` reaches the workflow secret, and the
/// package check applies to it. The server wraps a stored secret beside
/// it as before.
#[test]
fn a_run_binding_to_a_workflow_secret_is_checked_by_package() {
    let names = vec!["orders-db".to_string(), "stored-one".to_string()];
    let permitted = grant_of(
        "orders_etl",
        &["db", "api"],
        &[("db", "orders-db"), ("api", "stored-one")],
    );
    assert_eq!(
        split_workflow_secrets(
            "orders_etl",
            &names,
            &permitted,
            &[workflow_secret("orders-db", &["orders_etl"])],
        ),
        Ok((
            vec!["stored-one".to_string()],
            vec!["orders-db".to_string()]
        ))
    );
    let other = grant_of(
        "billing",
        &["db", "api"],
        &[("db", "orders-db"), ("api", "stored-one")],
    );
    assert_eq!(
        split_workflow_secrets(
            "billing",
            &names,
            &other,
            &[workflow_secret("orders-db", &["orders_etl"])],
        )
        .map_err(|(name, _)| name),
        Err("orders-db".to_string())
    );
}

/// With no workflow secret, the stored secrets are as before.
#[test]
fn stored_secrets_keep_their_rule() {
    let names = vec!["s3_prod".to_string()];
    let grant = grant_of("orders_etl", &["db"], &[("db", "s3_prod")]);
    assert_eq!(
        split_workflow_secrets("orders_etl", &names, &grant, &[]),
        Ok((names.clone(), Vec::new()))
    );
}

#[test]
fn a_task_with_no_limit_gets_the_server_default() {
    let limits = FleetTaskTimeLimits::from_seconds(120, 3600).unwrap();
    let limit = limits.limit_for(None);
    assert_eq!(limit.seconds, 120);
    assert_eq!(limit.capped_from, None);
    assert_eq!(FleetTaskTimeLimits::default().limit_for(None).seconds, 300);
}

#[test]
fn a_task_limit_above_the_maximum_gets_the_maximum() {
    let limits = FleetTaskTimeLimits::from_seconds(300, 900).unwrap();
    let limit = limits.limit_for(Some(Duration::from_secs(7200)));
    assert_eq!(limit.seconds, 900);
    assert_eq!(limit.capped_from, Some(Duration::from_secs(7200)));
}

#[test]
fn a_part_of_a_second_counts_as_one_second() {
    let limits = FleetTaskTimeLimits::default();
    assert_eq!(
        limits.limit_for(Some(Duration::from_millis(200))).seconds,
        1
    );
    assert_eq!(
        limits.limit_for(Some(Duration::from_millis(1500))).seconds,
        2
    );
}

#[test]
fn bad_time_limit_settings_are_refused() {
    assert!(FleetTaskTimeLimits::from_seconds(0, 10).is_err());
    assert!(FleetTaskTimeLimits::from_seconds(10, 0).is_err());
    assert!(FleetTaskTimeLimits::from_seconds(600, 300).is_err());
    assert!(FleetTaskTimeLimits::from_seconds(300, u32::MAX as u64 + 1).is_err());
    assert_eq!(
        FleetTaskTimeLimits::from_seconds(
            FleetTaskTimeLimits::DEFAULT_SECONDS,
            FleetTaskTimeLimits::DEFAULT_MAX_SECONDS
        )
        .unwrap(),
        FleetTaskTimeLimits::default()
    );
}

// ── CLOACINA-T-1014: the agent's error reaches the retry conditions ─────

/// What the agent reports for a failed task: `TaskError::to_string()`.
fn agent_message(task_text: &str) -> String {
    TaskError::ExecutionFailed {
        message: task_text.to_string(),
        task_id: "t".to_string(),
        timestamp: chrono::Utc::now(),
    }
    .to_string()
}

fn policy(max_attempts: i32, condition: cloacina::retry::RetryCondition) -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(max_attempts)
        .retry_condition(condition)
        .build()
}

#[test]
fn an_error_pattern_matches_the_task_text_of_an_agent_failure() {
    use cloacina::retry::RetryCondition;
    let error = agent_failure_error(
        "public::pkg::wf::t",
        &agent_message("upstream said: Rate Limit exceeded"),
        FailureClassification::TaskError,
        None,
    );
    assert!(
        error.to_string().contains("Rate Limit exceeded"),
        "the task's own text is in the error: {error}"
    );
    let matching = policy(
        3,
        RetryCondition::ErrorPattern {
            patterns: vec!["rate limit".to_string()],
        },
    );
    assert!(TaskResultHandler::retry_allowed(&matching, 1, &error));
    let other = policy(
        3,
        RetryCondition::ErrorPattern {
            patterns: vec!["disk full".to_string()],
        },
    );
    assert!(!TaskResultHandler::retry_allowed(&other, 1, &error));
}

#[test]
fn transient_only_reads_the_task_text_of_an_agent_failure() {
    use cloacina::retry::RetryCondition;
    let transient = agent_failure_error(
        "public::pkg::wf::t",
        &agent_message("connection reset by peer"),
        FailureClassification::TaskError,
        None,
    );
    let permanent = agent_failure_error(
        "public::pkg::wf::t",
        &agent_message("invalid input row 7"),
        FailureClassification::TaskError,
        None,
    );
    let p = policy(3, RetryCondition::TransientOnly);
    assert!(TaskResultHandler::retry_allowed(&p, 1, &transient));
    assert!(!TaskResultHandler::retry_allowed(&p, 1, &permanent));
}

/// CLOACINA-T-1354: the retry hint of an agent's report reaches the
/// retry check and the retry delay, as on the in-process executor.
#[test]
fn the_retry_hint_of_an_agent_failure_reaches_the_retry_decision() {
    use cloacina::retry::RetryCondition;
    let p = policy(3, RetryCondition::AllErrors);
    let failure = |hint| {
        agent_failure_error(
            "public::pkg::wf::t",
            &agent_message("rate limited (HTTP 429)"),
            FailureClassification::TaskError,
            hint,
        )
    };
    let never = failure(Some(RetryHint::Never));
    assert!(never.to_string().contains("HTTP 429"), "{never}");
    assert!(!TaskResultHandler::retry_allowed(&p, 1, &never));

    let after = failure(Some(RetryHint::After { secs: 120 }));
    assert!(TaskResultHandler::retry_allowed(&p, 1, &after));
    assert_eq!(
        TaskResultHandler::retry_delay(&p, 1, &after),
        Duration::from_secs(120)
    );

    // An old agent sends no hint: the policy alone decides.
    let plain = failure(None);
    assert!(TaskResultHandler::retry_allowed(&p, 1, &plain));
    assert!(TaskResultHandler::retry_delay(&p, 1, &plain) < Duration::from_secs(120));
}

#[test]
fn a_timeout_on_the_agent_is_a_task_timeout() {
    use cloacina::retry::RetryCondition;
    let error = agent_failure_error(
        "public::pkg::wf::t",
        "task exceeded timeout of 600s",
        FailureClassification::Timeout,
        None,
    );
    assert!(matches!(error, ExecutorError::TaskTimeout));
    assert!(TaskResultHandler::retry_allowed(
        &policy(3, RetryCondition::TransientOnly),
        1,
        &error
    ));
}

// ── CLOACINA-T-1014: the task's retry policy decides, not the default ───

#[test]
fn retry_attempts_zero_gives_one_attempt() {
    use cloacina::retry::RetryCondition;
    let error = agent_failure_error(
        "public::pkg::wf::t",
        &agent_message("boom"),
        FailureClassification::TaskError,
        None,
    );
    // The first run of a task is attempt 1.
    assert!(!TaskResultHandler::retry_allowed(
        &policy(0, RetryCondition::AllErrors),
        1,
        &error
    ));
    assert!(!TaskResultHandler::retry_allowed(
        &policy(3, RetryCondition::Never),
        1,
        &error
    ));
    // The default policy, which the fleet used for every task before,
    // retries the same failure.
    assert!(TaskResultHandler::retry_allowed(
        &RetryPolicy::default(),
        1,
        &error
    ));
}

#[test]
fn an_input_context_over_the_size_limit_is_not_retried() {
    // CLOACINA-T-1047: the executor passes this error from the context
    // build to the shared handler as itself. No retry policy allows a
    // retry of it, so the task fails once and no work packet is built.
    use cloacina::retry::RetryCondition;
    let error = ExecutorError::ContextTooLarge {
        kind: "input",
        task: "public::pkg::wf::t".to_string(),
        size_bytes: 20_000_000,
        limit_bytes: 16_777_216,
        largest_keys: "rows (19999000 bytes)".to_string(),
    };
    for condition in [
        RetryCondition::AllErrors,
        RetryCondition::TransientOnly,
        RetryCondition::ErrorPattern {
            patterns: vec!["context too large".to_string()],
        },
    ] {
        assert!(
            !TaskResultHandler::retry_allowed(&policy(3, condition.clone()), 1, &error),
            "retried under {condition:?}"
        );
    }
    // The same text wrapped as a task error, which is what the other
    // context build failures become, would be retried.
    let wrapped = ExecutorError::TaskExecution(TaskError::ExecutionFailed {
        message: format!("dependency context build failed: {error}"),
        task_id: "public::pkg::wf::t".to_string(),
        timestamp: chrono::Utc::now(),
    });
    assert!(TaskResultHandler::retry_allowed(
        &policy(3, RetryCondition::AllErrors),
        1,
        &wrapped
    ));
}

#[test]
fn value_to_context_round_trips_an_object() {
    let v = serde_json::json!({"a": 1, "b": "two"});
    let ctx = value_to_context(v.clone()).unwrap();
    assert_eq!(ctx.get("a"), Some(&serde_json::json!(1)));
    assert_eq!(ctx.get("b"), Some(&serde_json::json!("two")));
}

#[test]
fn value_to_context_accepts_null_as_empty() {
    let ctx = value_to_context(serde_json::Value::Null).unwrap();
    assert!(ctx.data().is_empty());
}

#[test]
fn value_to_context_rejects_array() {
    let v = serde_json::json!([1, 2, 3]);
    assert!(value_to_context(v).is_err());
}

#[test]
fn context_to_json_round_trips_through_value_to_context() {
    let v = serde_json::json!({"a": 1, "b": "two"});
    let ctx = value_to_context(v.clone()).unwrap();
    assert_eq!(context_to_json(&ctx), v);
}

// ── D-5 one-time key pool: registry consume → wrap → agent unwrap ────────

/// End to end at the SERVER boundary. The server takes a one-time pooled key
/// from the agent's local pool on the replica, and HPKE-wraps a secret to it.
/// The agent unwraps the secret into `Context::secret` with the matching pooled
/// private key. Only ciphertext and key_id cross the wire. Each pool key is for
/// one use: a second dispatch uses a different key. When the pool is empty,
/// the dispatch fails cleanly.
#[tokio::test]
async fn fleet_pool_wrap_unwrap_end_to_end_and_exhaustion() {
    use cloacina::security::{AgentKeyPool, InMemorySecretResolver, resolve_and_wrap_secrets};
    use std::collections::BTreeMap;

    // Agent mints a 1-key pool; the server holds the public entries. The
    // server's pool is the shared table (CLOACINA-T-1172, tested in
    // `fleet_agent_keys` and `tests::fleet_key_pool`); here the in-memory
    // `ServerKeyPool` stands in for it, to test the wrap and the unwrap.
    let mut agent_pool = AgentKeyPool::new();
    let mut server_pool = cloacina::security::ServerKeyPool::from_entries(agent_pool.mint(1));

    // The "gated resolver" the factory would return — here an in-memory one
    // holding the resolved plaintext (stands in for SecretStoreResolver).
    let mut fields = BTreeMap::new();
    fields.insert("password".to_string(), "hunter2".to_string());
    let resolver = InMemorySecretResolver::new(std::collections::HashMap::from([(
        "db".to_string(),
        fields,
    )]));

    // Server side: consume ONE pooled key, wrap to it.
    let key = server_pool.consume().expect("a pooled key to consume");
    let pubkey = cloacina::security::decode_pool_public_key(&key).unwrap();
    let wrapped = resolve_and_wrap_secrets(&resolver, &["db".to_string()], "exec-7", &pubkey)
        .await
        .unwrap();
    assert!(!wrapped[0].ciphertext_b64.contains("hunter2"));

    // Agent side: take the matching one-time private key, unwrap, serve.
    let priv_key = agent_pool.take(&key.key_id).expect("agent holds the key");
    let agent_resolver =
        InMemorySecretResolver::from_wrapped(&priv_key, &wrapped, "exec-7").unwrap();
    let ctx = Context::<serde_json::Value>::new().with_secret_resolver(agent_resolver.into_arc());
    assert_eq!(
        ctx.secret("db").await.unwrap().get("password").unwrap(),
        "hunter2"
    );

    // One-time: the pool is now exhausted — a second dispatch gets no key
    // (the executor makes the task wait, never reuse/plaintext).
    assert!(server_pool.consume().is_none());
}

// ── CLOACINA-T-1043: what an agent's refusal does to the task row ────────
//
// A whole executor on SQLite. The test plays the agent: it reads
// the work packet from the outbox and sends the report to the coordinator,
// as the result route does.

#[cfg(feature = "sqlite")]
mod refusals {
    use super::*;
    use cloacina::dal::DAL;
    use cloacina::database::Database;
    use cloacina::database::universal_types::UniversalTimestamp;
    use cloacina::models::task_execution::{NewTaskExecution, TaskExecution};
    use cloacina::models::workflow_execution::NewWorkflowExecution;
    use cloacina::retry::RetryCondition;
    use cloacina_fleet_protocol::RefusalReason;
    use cloacina_service_dal::fleet_agents::FleetAgentRegistration;

    const AGENT: &str = "agent-1";
    const TASK: &str = "public::full_pkg::full_wf::long_task";
    /// How long the task has waited when the test dispatches it.
    const WAITED_SECONDS: i64 = 90;

    struct LongTask {
        retry_policy: RetryPolicy,
    }

    #[async_trait]
    impl cloacina::Task for LongTask {
        async fn execute(
            &self,
            context: Context<serde_json::Value>,
        ) -> Result<Context<serde_json::Value>, TaskError> {
            Ok(context)
        }
        fn id(&self) -> &str {
            "long_task"
        }
        fn dependencies(&self) -> &[TaskNamespace] {
            &[]
        }
        fn retry_policy(&self) -> RetryPolicy {
            self.retry_policy.clone()
        }
    }

    struct Stack {
        dal: DAL,
        coordinator: Arc<FleetCoordinator>,
        executor: Arc<FleetExecutor>,
        /// CLOACINA-T-1084: what another replica on the same database
        /// needs ([`another_replica`]).
        db: Database,
        runtime: Arc<cloacina::Runtime>,
    }

    /// CLOACINA-T-1084: a second server replica on the database of `stack`. It has
    /// its own coordinator and executor, with its own runner id. It has the same
    /// roster and the same loaded task.
    fn another_replica(stack: &Stack) -> Stack {
        another_replica_with(stack, FleetTaskTimeLimits::default())
    }

    /// [`another_replica`] with the server's fleet task time limits.
    fn another_replica_with(stack: &Stack, time_limits: FleetTaskTimeLimits) -> Stack {
        another_replica_with_hold(stack, time_limits, TAKEOVER_STALE_AFTER)
    }

    /// [`another_replica_with`] whose takeover holds `takeover_hold`
    /// after a database outage (CLOACINA-T-1349).
    fn another_replica_with_hold(
        stack: &Stack,
        time_limits: FleetTaskTimeLimits,
        takeover_hold: Duration,
    ) -> Stack {
        let coordinator = Arc::new(FleetCoordinator::new());
        let executor = Arc::new(
            FleetExecutor::new(
                stack.dal.clone(),
                stack.dal.clone(),
                Arc::new(AgentRegistry::new(
                    stack.db.clone(),
                    Duration::from_secs(60),
                )),
                coordinator.clone(),
                cloacina::delivery::WakeHandle::default(),
                TaskResultHandler::new(
                    stack.dal.clone(),
                    Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    None,
                ),
                stack.runtime.clone(),
            )
            .with_task_time_limits(time_limits)
            .with_takeover_hold(takeover_hold),
        );
        Stack {
            dal: stack.dal.clone(),
            coordinator,
            executor,
            db: stack.db.clone(),
            runtime: stack.runtime.clone(),
        }
    }

    /// A server with one live agent of capacity 1 in tenant `public`, and
    /// a built package that holds [`TASK`]. The package has no cdylib, so
    /// it runs on an agent of any architecture.
    async fn stack(retry_policy: RetryPolicy) -> Stack {
        stack_with_fetch_wait(
            retry_policy,
            Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
        )
        .await
    }

    /// [`stack`] with the server's `--fleet-artifact-fetch-wait-s`.
    async fn stack_with_fetch_wait(retry_policy: RetryPolicy, fetch_wait: Duration) -> Stack {
        stack_with(
            retry_policy,
            fetch_wait,
            FleetTaskTimeLimits::default(),
            host_target_triple(),
        )
        .await
    }

    /// [`stack_with_fetch_wait`] with the server's fleet task time limits
    /// and the agent of `agent_triple`.
    async fn stack_with(
        retry_policy: RetryPolicy,
        fetch_wait: Duration,
        time_limits: FleetTaskTimeLimits,
        agent_triple: String,
    ) -> Stack {
        use cloacina::database::schema::unified::workflow_packages;
        use diesel::prelude::*;

        let db = cloacina::database::test_database().await;
        let dal = DAL::new(db.clone());

        let metadata = serde_json::from_value(serde_json::json!({
            "package_name": "full_pkg",
            "workflow_name": "full_wf",
            "version": "1.0.0",
            "description": null,
            "author": null,
            "tasks": [],
            "graph_data": null,
            "architecture": "any",
            "symbols": [],
        }))
        .unwrap();
        let package_id = dal
            .workflow_packages()
            .store_package_metadata(
                &uuid::Uuid::new_v4().to_string(),
                &metadata,
                cloacina::models::workflow_packages::StorageType::Database,
                None,
            )
            .await
            .unwrap();
        let built: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(dal, |conn| {
                diesel::update(workflow_packages::table.find(UniversalUuid(package_id)))
                    .set((
                        workflow_packages::build_status.eq("success"),
                        workflow_packages::content_hash.eq("digest-1"),
                    ))
                    .execute(conn)
            });
        assert_eq!(built.unwrap(), 1);

        let registry = Arc::new(AgentRegistry::new(db.clone(), Duration::from_secs(60)));
        registry
            .register(
                FleetAgentRegistration {
                    agent_id: AGENT.to_string(),
                    target_triple: agent_triple,
                    capabilities: vec![],
                    max_concurrency: 1,
                    cpu_millis: None,
                    memory_bytes: None,
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version: Some(cloacina::fleet::PLUGIN_INTERFACE_VERSION),
                },
                Vec::new(),
                // CLOACINA-T-1050: the agent's tenant is its key's.
                &cloacina::security::ownership::Principal {
                    key_id: uuid::Uuid::new_v4(),
                    tenant_id: Some("public".to_string()),
                    is_admin: false,
                },
            )
            .await
            .unwrap()
            .expect("a new agent id is free");

        let runtime = Arc::new(cloacina::Runtime::empty());
        runtime.register_task(cloacina::parse_namespace(TASK).unwrap(), move || {
            Arc::new(LongTask {
                retry_policy: retry_policy.clone(),
            })
        });

        let coordinator = Arc::new(FleetCoordinator::new());
        let executor = Arc::new(
            FleetExecutor::new(
                dal.clone(),
                dal.clone(),
                registry,
                coordinator.clone(),
                cloacina::delivery::WakeHandle::default(),
                TaskResultHandler::new(
                    dal.clone(),
                    Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    None,
                ),
                runtime.clone(),
            )
            .with_artifact_fetch_wait(fetch_wait)
            .with_task_time_limits(time_limits),
        );
        Stack {
            dal,
            coordinator,
            executor,
            db,
            runtime,
        }
    }

    /// A `Ready` task on attempt 1 that has waited [`WAITED_SECONDS`].
    async fn waiting_task(dal: &DAL) -> TaskReadyEvent {
        use cloacina::database::schema::unified::task_executions;
        use diesel::prelude::*;

        let workflow_id = dal
            .workflow_execution()
            .create(NewWorkflowExecution {
                workflow_name: "full_wf".into(),
                workflow_version: "1.0.0".into(),
                status: "Pending".into(),
                context_id: None,
            })
            .await
            .unwrap()
            .id;
        let task_id = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: workflow_id,
                task_name: TASK.into(),
                status: "Ready".into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap()
            .id;
        let since =
            UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(WAITED_SECONDS));
        let aged: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(dal, |conn| {
                diesel::update(task_executions::table.find(task_id))
                    .set(task_executions::waiting_since.eq(Some(since)))
                    .execute(conn)
            });
        assert_eq!(aged.unwrap(), 1);
        TaskReadyEvent::new(task_id, workflow_id, TASK.to_string(), 1)
    }

    async fn row(dal: &DAL, event: &TaskReadyEvent) -> TaskExecution {
        dal.task_execution()
            .get_by_id(event.task_execution_id)
            .await
            .unwrap()
    }

    /// The agent side of one dispatch. It waits for the work packet of this task
    /// in the outbox (a row newer than `after`). It waits until the server
    /// stamps the start. Then it reports `outcome` for the `dispatch_id` of the
    /// packet. Returns the id of the outbox row.
    async fn agent_reports(
        stack: &Stack,
        event: &TaskReadyEvent,
        after: i64,
        outcome: AgentOutcome,
    ) -> i64 {
        agent_reports_with_output(stack, event, after, outcome, None).await
    }

    /// [`agent_reports`] with the output of the attempt (CLOACINA-T-1091).
    async fn agent_reports_with_output(
        stack: &Stack,
        event: &TaskReadyEvent,
        after: i64,
        outcome: AgentOutcome,
        output: Option<cloacina_fleet_protocol::AttemptOutput>,
    ) -> i64 {
        agent_reports_on_attempt(stack, event, after, outcome, output, 1)
            .await
            .0
    }

    /// [`agent_reports_with_output`] for a packet of `attempt`. Returns
    /// the id of the outbox row and the packet (CLOACINA-T-1174).
    async fn agent_reports_on_attempt(
        stack: &Stack,
        event: &TaskReadyEvent,
        after: i64,
        outcome: AgentOutcome,
        output: Option<cloacina_fleet_protocol::AttemptOutput>,
        attempt: i32,
    ) -> (i64, WorkPacket) {
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
        let mut found = None;
        for _ in 0..400 {
            let open = stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 10)
                .await
                .unwrap();
            if let Some(push) = open.into_iter().find(|push| push.id > after) {
                found = Some(push);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let push = found.expect("the executor enqueues a work packet for the agent");
        let packet: WorkPacket = serde_json::from_slice(&push.payload).unwrap();
        assert_eq!(
            packet.task_execution_id,
            event.task_execution_id.0.to_string()
        );
        assert_eq!(
            packet.attempt, attempt,
            "the dispatch is of attempt {attempt}"
        );
        // CLOACINA-T-1091: the packet tells the agent how much output to
        // keep.
        assert_eq!(
            packet.output_max_bytes,
            Some(crate::task_output::max_bytes())
        );

        // The start is stamped at dispatch (the timeline reads it).
        let mut started = false;
        for _ in 0..400 {
            if row(&stack.dal, event).await.started_at.is_some() {
                started = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(started, "the task has a start time while the agent has it");

        let report = AgentResultRequest {
            protocol_version: AGENT_PROTOCOL_VERSION,
            agent_id: AGENT.to_string(),
            task_execution_id: packet.task_execution_id.clone(),
            attempt: packet.attempt,
            dispatch_id: packet.dispatch_id.clone(),
            duration_ms: 0,
            outcome,
            output,
        };
        // CLOACINA-T-1050: a report carries the tenant of its agent.
        let report = crate::fleet_coordinator::CheckedReport {
            agent_tenant: Some("public".to_string()),
            report,
        };
        assert_eq!(
            stack
                .coordinator
                .accept(&stack.dal, event.task_execution_id, report)
                .await,
            Ok(crate::fleet_coordinator::Accepted::Local),
            "the executor waits for this report"
        );
        (push.id, packet)
    }

    fn refused(reason: RefusalReason) -> AgentOutcome {
        AgentOutcome::Refused {
            reason,
            message: "agent at max_concurrency".to_string(),
        }
    }

    /// One dispatch try that the agent answers with `outcome`. Returns the
    /// outbox row id of the packet.
    async fn dispatch(
        stack: &Stack,
        event: &TaskReadyEvent,
        after: i64,
        outcome: AgentOutcome,
    ) -> i64 {
        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let push_id = agent_reports(stack, event, after, outcome).await;
        run.await.unwrap().expect("the dispatch returns a result");
        push_id
    }

    /// CLOACINA-T-1091: the server stores the output that an agent sends with a
    /// failure for that attempt. The failure is the task's failure, as before.
    #[tokio::test]
    async fn the_output_of_a_reported_attempt_is_stored_with_its_attempt() {
        let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
        let event = waiting_task(&stack.dal).await;
        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        agent_reports_with_output(
            &stack,
            &event,
            0,
            AgentOutcome::Failure {
                message: "boom".into(),
                classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                retry_hint: None,
            },
            Some(cloacina_fleet_protocol::AttemptOutput {
                text: "loading rows\nTraceback: boom\n".into(),
                total_bytes: 30,
                cut: false,
            }),
        )
        .await;
        run.await.unwrap().expect("the dispatch returns a result");

        assert_eq!(row(&stack.dal, &event).await.status, "Failed");
        let outputs = stack
            .dal
            .task_execution()
            .attempt_outputs(event.task_execution_id, None)
            .await
            .unwrap();
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].attempt, 1);
        assert_eq!(outputs[0].output, "loading rows\nTraceback: boom\n");
        assert_eq!(outputs[0].total_bytes, 30);
        assert!(!bool::from(outputs[0].cut));
    }

    /// CLOACINA-T-1091: a report with no output stores no row.
    #[tokio::test]
    async fn a_report_with_no_output_stores_no_row() {
        let stack = stack(RetryPolicy::default()).await;
        let event = waiting_task(&stack.dal).await;
        dispatch(
            &stack,
            &event,
            0,
            AgentOutcome::Success {
                context: serde_json::json!({}),
                removed_keys: Vec::new(),
            },
        )
        .await;
        assert!(
            stack
                .dal
                .task_execution()
                .attempt_outputs(event.task_execution_id, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// CLOACINA-T-1474: the agent reports two tasks 100 ms and 300 ms
    /// after their dispatch. The mean is 200 ms, plus the time of the
    /// hand-off and the state writes. 0 before the first task finishes.
    /// Then a third task fails: the counters show two completed and one
    /// failed.
    #[tokio::test]
    async fn metrics_report_the_finished_tasks() {
        let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
        let metrics = stack.executor.metrics();
        assert_eq!(metrics.avg_duration_ms, 0);
        assert_eq!(metrics.total_executed, 0);
        assert_eq!(metrics.total_failed, 0);

        let mut after = 0;
        for delay_ms in [100, 300] {
            let event = waiting_task(&stack.dal).await;
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            after = agent_reports(
                &stack,
                &event,
                after,
                AgentOutcome::Success {
                    context: serde_json::json!({}),
                    removed_keys: Vec::new(),
                },
            )
            .await;
            run.await.unwrap().expect("the dispatch returns a result");
            assert_eq!(row(&stack.dal, &event).await.status, "Completed");
        }

        let avg = stack.executor.metrics().avg_duration_ms;
        assert!((200..500).contains(&avg), "avg_duration_ms = {avg}");

        let event = waiting_task(&stack.dal).await;
        dispatch(
            &stack,
            &event,
            after,
            AgentOutcome::Failure {
                message: "boom".into(),
                classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                retry_hint: None,
            },
        )
        .await;
        assert_eq!(row(&stack.dal, &event).await.status, "Failed");
        let metrics = stack.executor.metrics();
        assert_eq!(metrics.total_executed, 2);
        assert_eq!(metrics.total_failed, 1);
    }

    /// CLOACINA-T-1251: the agent finished the task, but the server could
    /// not take its report (the database was away) until after the result
    /// wait. The agent still holds the packet: its heartbeat renews the
    /// lease. The server waits on, takes the report of its own dispatch,
    /// and the task completes on its one attempt.
    #[tokio::test]
    async fn a_report_late_past_the_result_wait_of_a_packet_the_agent_holds_completes_the_task() {
        let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
        let stack = stack_with(
            RetryPolicy::builder().max_attempts(1).build(),
            Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
            limits,
            host_target_triple(),
        )
        .await;
        let event = waiting_task(&stack.dal).await;
        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });

        // The agent takes the packet.
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
        let mut found = None;
        for _ in 0..400 {
            let open = stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 10)
                .await
                .unwrap();
            if let Some(push) = open.into_iter().next() {
                found = Some(push);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let push = found.expect("the executor enqueues a work packet for the agent");
        let packet: WorkPacket = serde_json::from_slice(&push.payload).unwrap();
        stack
            .dal
            .delivery_outbox()
            .mark_delivered(push.id)
            .await
            .unwrap();

        // The report cannot reach the server until after the result wait
        // (the limit plus the grace); the agent's heartbeat keeps the
        // lease of the packet meanwhile.
        let late = limits.limit_for(None).result_wait() + Duration::from_secs(4);
        let until = Instant::now() + late;
        while Instant::now() < until {
            stack
                .dal
                .delivery_outbox()
                .renew_delivered(&recipient, &[push.id])
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert!(!run.is_finished(), "the server still waits for the report");
        // The cancel went at the limit plus the grace; it does not stop
        // the delivery of a finished result.
        assert_eq!(
            cancels_sent(&stack).await.len(),
            1,
            "the cancel went at the end of the result wait"
        );

        let report = crate::fleet_coordinator::CheckedReport {
            agent_tenant: Some("public".to_string()),
            report: AgentResultRequest {
                protocol_version: AGENT_PROTOCOL_VERSION,
                agent_id: AGENT.to_string(),
                task_execution_id: packet.task_execution_id.clone(),
                attempt: packet.attempt,
                dispatch_id: packet.dispatch_id.clone(),
                duration_ms: 500,
                outcome: AgentOutcome::Success {
                    context: serde_json::json!({}),
                    removed_keys: Vec::new(),
                },
                output: None,
            },
        };
        assert_eq!(
            stack
                .coordinator
                .accept(&stack.dal, event.task_execution_id, report)
                .await,
            Ok(crate::fleet_coordinator::Accepted::Local),
            "the late report of the dispatch is taken"
        );
        run.await.unwrap().expect("the dispatch returns a result");
        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Completed");
        assert_eq!(after.attempt, 1, "the task ran one time");
    }

    /// CLOACINA-T-1251: the agent no longer holds the packet: the packet has
    /// its ack, or its lease has no renewal. The wait ends at the time limit
    /// plus the
    /// grace, as before.
    #[tokio::test]
    async fn the_result_wait_ends_at_its_time_when_the_agent_no_longer_holds_the_packet() {
        let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
        let stack = stack_with(
            RetryPolicy::builder().max_attempts(1).build(),
            Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
            limits,
            host_target_triple(),
        )
        .await;
        let event = waiting_task(&stack.dal).await;
        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let started = Instant::now();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
        let mut found = None;
        for _ in 0..400 {
            let open = stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 10)
                .await
                .unwrap();
            if let Some(push) = open.into_iter().next() {
                found = Some(push);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let push = found.expect("the executor enqueues a work packet for the agent");
        stack
            .dal
            .delivery_outbox()
            .mark_delivered(push.id)
            .await
            .unwrap();
        stack
            .dal
            .delivery_outbox()
            .mark_acked(push.id)
            .await
            .unwrap();

        run.await.unwrap().expect("the dispatch returns a result");
        let waited = started.elapsed();
        let wait = limits.limit_for(None).result_wait();
        assert!(waited >= wait, "waited {waited:?}");
        assert!(
            waited < wait + Duration::from_secs(15),
            "an acked packet is not waited for: {waited:?}"
        );
        assert_eq!(row(&stack.dal, &event).await.status, "Failed");
    }

    /// The cancel rows the server has sent to the agent of the tests.
    async fn cancels_sent(stack: &Stack) -> Vec<i64> {
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
        stack
            .dal
            .delivery_outbox()
            .list_open_for_recipient(&recipient, 50)
            .await
            .unwrap()
            .into_iter()
            .filter(|push| push.kind == CANCEL_PACKET_KIND)
            .map(|push| push.id)
            .collect()
    }

    /// CLOACINA-T-1028 with CLOACINA-T-1251: a task that still runs on a live
    /// agent at its time limit also holds its packet. The heartbeat renews the
    /// lease. The server still gives up at the limit plus the grace and sends the
    /// cancel. It does not wait until the agent lets the packet go. The agent
    /// stops the task and acks the packet. The task fails with the timeout.
    #[tokio::test]
    async fn a_task_still_running_at_its_time_limit_gets_its_cancel_at_the_limit() {
        let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
        let stack = stack_with(
            RetryPolicy::builder().max_attempts(1).build(),
            Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
            limits,
            host_target_triple(),
        )
        .await;
        let event = waiting_task(&stack.dal).await;
        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let started = Instant::now();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
        let mut found = None;
        for _ in 0..400 {
            let open = stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 10)
                .await
                .unwrap();
            if let Some(push) = open.into_iter().next() {
                found = Some(push);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let push = found.expect("the executor enqueues a work packet for the agent");
        stack
            .dal
            .delivery_outbox()
            .mark_delivered(push.id)
            .await
            .unwrap();

        // The task runs on: the agent's heartbeat renews the lease, until
        // the cancel comes.
        let wait = limits.limit_for(None).result_wait();
        let deadline = Instant::now() + wait + Duration::from_secs(10);
        let mut cancelled_after = None;
        while Instant::now() < deadline {
            stack
                .dal
                .delivery_outbox()
                .renew_delivered(&recipient, &[push.id])
                .await
                .unwrap();
            if !cancels_sent(&stack).await.is_empty() {
                cancelled_after = Some(started.elapsed());
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let cancelled_after =
            cancelled_after.expect("the server sends the cancel at the limit plus the grace");
        assert!(
            cancelled_after >= wait,
            "the cancel came before the limit: {cancelled_after:?}"
        );
        assert!(!run.is_finished(), "a late report can still come");

        // The agent stops the task, reports nothing and acks the packet.
        stack
            .dal
            .delivery_outbox()
            .mark_acked(push.id)
            .await
            .unwrap();
        run.await.unwrap().expect("the dispatch returns a result");
        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Failed");
        assert_eq!(cancels_sent(&stack).await.len(), 1, "one cancel");
    }

    /// CLOACINA-T-1704: the start of a task shows a `Pending` execution as
    /// `Running`. A pause, a cancel or an end that came after the scheduler
    /// chose the task stays.
    #[tokio::test]
    async fn the_start_of_a_task_keeps_a_pause_a_cancel_and_an_end() {
        for (before, after) in [
            ("Pending", "Running"),
            ("Paused", "Paused"),
            ("Cancelled", "Cancelled"),
            ("Completed", "Completed"),
        ] {
            let stack = stack(RetryPolicy::default()).await;
            let event = waiting_task(&stack.dal).await;
            let executions = stack.dal.workflow_execution();
            executions
                .update_status(event.workflow_execution_id, before)
                .await
                .unwrap();

            dispatch(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;

            let execution = executions
                .get_by_id(event.workflow_execution_id)
                .await
                .unwrap();
            assert_eq!(execution.status, after, "from {before}");
        }
    }

    #[tokio::test]
    async fn a_task_refused_by_a_full_agent_is_ready_again_with_its_attempt_and_its_wait() {
        let stack = stack(RetryPolicy::default()).await;
        let event = waiting_task(&stack.dal).await;
        let before = row(&stack.dal, &event).await;
        assert!(before.waiting_since.is_some());

        let dispatched_at = chrono::Utc::now();
        dispatch(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Ready", "the task waits; it did not run");
        assert_eq!(after.attempt, 1, "a refusal for capacity uses no attempt");
        assert_eq!(after.started_at, None, "the task did not start");
        assert_eq!(
            after.waiting_since, before.waiting_since,
            "a refusal does not reset how long the task has waited"
        );
        assert_eq!(after.claimed_by, None, "the claim is released");
        assert_first_delay(&after, dispatched_at);
        assert_eq!(after.last_error, None, "a wait is not an error");
    }

    #[tokio::test]
    async fn a_task_refused_by_a_full_agent_is_counted_as_waiting() {
        // `cloacina_waiting_tasks` and
        // `cloacina_oldest_waiting_task_age_seconds` are set from
        // `waiting_task_stats` (CLOACINA-T-1036).
        let stack = stack(RetryPolicy::default()).await;
        let event = waiting_task(&stack.dal).await;

        dispatch(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;

        let stats = stack
            .dal
            .task_execution()
            .waiting_task_stats()
            .await
            .unwrap();
        assert_eq!(stats.count, 1);
        assert!(
            stats.oldest_age_seconds(chrono::Utc::now()) >= WAITED_SECONDS as f64,
            "the age counts from before the refused dispatch"
        );
    }

    #[tokio::test]
    async fn a_task_refused_by_a_full_agent_is_dispatched_again_and_completes_on_attempt_1() {
        let stack = stack(RetryPolicy::default()).await;
        let event = waiting_task(&stack.dal).await;
        let ready_ids = |tasks: Vec<TaskExecution>| -> Vec<UniversalUuid> {
            tasks.into_iter().map(|task| task.id).collect()
        };

        let first = dispatch(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;

        // Not before the delay, then again in the scheduler's read.
        let ready = stack
            .dal
            .task_execution()
            .get_ready_for_retry()
            .await
            .unwrap();
        assert!(!ready_ids(ready).contains(&event.task_execution_id));
        tokio::time::sleep(NO_CAPACITY_RETRY_DELAY + Duration::from_millis(250)).await;
        let ready = stack
            .dal
            .task_execution()
            .get_ready_for_retry()
            .await
            .unwrap();
        assert!(ready_ids(ready).contains(&event.task_execution_id));

        // The second try: the agent has a free slot and runs the task.
        let done = AgentOutcome::Success {
            context: serde_json::json!({"done": true}),
            removed_keys: Vec::new(),
        };
        let second = dispatch(&stack, &event, first, done).await;
        assert!(second > first, "the second try is a new packet");

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Completed");
        assert_eq!(after.attempt, 1);
        assert!(after.started_at.is_some());
        assert_eq!(after.waiting_since, None);
    }

    // CLOACINA-T-1064: a refusal because the agent could not fetch the
    // package artifact is a wait, up to a limit.

    const FETCH_MESSAGE: &str = "GET /v1/agent/artifact/digest-1: connection refused";

    fn fetch_refused() -> AgentOutcome {
        AgentOutcome::Refused {
            reason: RefusalReason::ArtifactFetchFailed,
            message: FETCH_MESSAGE.to_string(),
        }
    }

    /// Make the task's wait for its artifact `seconds` old.
    async fn fetch_wait_started(dal: &DAL, event: &TaskReadyEvent, seconds: i64) {
        use cloacina::database::schema::unified::task_executions;
        use diesel::prelude::*;

        let task_id = event.task_execution_id;
        let since = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(seconds));
        let aged: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(dal, |conn| {
                diesel::update(task_executions::table.find(task_id))
                    .set(task_executions::artifact_fetch_wait_since.eq(Some(since)))
                    .execute(conn)
            });
        assert_eq!(aged.unwrap(), 1);
    }

    /// The next dispatch try comes `delay` after the put-off.
    /// `dispatched_at` is a time before the dispatch. So the check does not
    /// depend on how long the test took to get here.
    fn assert_delay(
        task: &TaskExecution,
        dispatched_at: chrono::DateTime<chrono::Utc>,
        delay: Duration,
    ) {
        let at = task.retry_at.expect("the next dispatch try has a time").0;
        let put_off_at = at - chrono::Duration::from_std(delay).unwrap();
        assert!(
            (dispatched_at..=chrono::Utc::now()).contains(&put_off_at),
            "the delay is {delay:?}: dispatched at {dispatched_at}, next try at {at}"
        );
    }

    /// The first delay is [`NO_CAPACITY_RETRY_DELAY`].
    fn assert_first_delay(task: &TaskExecution, dispatched_at: chrono::DateTime<chrono::Utc>) {
        assert_delay(task, dispatched_at, NO_CAPACITY_RETRY_DELAY);
    }

    #[tokio::test]
    async fn a_fetch_refusal_leaves_a_task_with_no_retries_ready_on_attempt_1() {
        let stack = stack(policy(1, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;
        let before = row(&stack.dal, &event).await;
        assert_eq!(before.artifact_fetch_wait_since, None);

        let dispatched_at = chrono::Utc::now();
        dispatch(&stack, &event, 0, fetch_refused()).await;

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Ready", "the task waits; it did not fail");
        assert_eq!(after.attempt, 1, "a fetch refusal uses no attempt");
        assert_eq!(after.started_at, None, "the task did not start");
        assert_eq!(
            after.waiting_since, before.waiting_since,
            "a refusal does not reset how long the task has waited"
        );
        assert_eq!(after.claimed_by, None, "the claim is released");
        assert_first_delay(&after, dispatched_at);
        assert_eq!(after.last_error, None, "a wait is not an error");
        assert!(
            after
                .artifact_fetch_wait_since
                .is_some_and(|at| (chrono::Utc::now() - at.0).num_seconds() < 5),
            "the row records from when the task waits for its artifact"
        );
    }

    #[tokio::test]
    async fn a_task_that_waits_for_its_artifact_is_counted_as_waiting() {
        let stack = stack(RetryPolicy::default()).await;
        let event = waiting_task(&stack.dal).await;

        dispatch(&stack, &event, 0, fetch_refused()).await;

        let stats = stack
            .dal
            .task_execution()
            .waiting_task_stats()
            .await
            .unwrap();
        assert_eq!(stats.count, 1);
        assert!(stats.oldest_age_seconds(chrono::Utc::now()) >= WAITED_SECONDS as f64);
    }

    #[tokio::test]
    async fn a_task_that_waits_for_its_artifact_completes_on_attempt_1_when_the_fetch_works() {
        let stack = stack(policy(1, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;

        let first = dispatch(&stack, &event, 0, fetch_refused()).await;
        let second = dispatch(&stack, &event, first, fetch_refused()).await;
        let waiting = row(&stack.dal, &event).await;
        assert_eq!(waiting.status, "Ready");
        assert_eq!(waiting.attempt, 1);

        let done = AgentOutcome::Success {
            context: serde_json::json!({"done": true}),
            removed_keys: Vec::new(),
        };
        let third = dispatch(&stack, &event, second, done).await;
        assert!(third > second, "each try is a new packet");

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Completed");
        assert_eq!(after.attempt, 1);
        assert!(after.started_at.is_some());
        assert_eq!(after.waiting_since, None);
    }

    #[tokio::test]
    async fn fetch_refusals_do_not_use_up_retry_attempts() {
        let stack = stack(policy(3, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;

        // More refusals than the policy has attempts.
        let mut last = 0;
        let mut stamped = None;
        for refusal in 1..=5 {
            last = dispatch(&stack, &event, last, fetch_refused()).await;
            let task = row(&stack.dal, &event).await;
            assert_eq!(task.status, "Ready", "refusal {refusal}");
            assert_eq!(task.attempt, 1, "refusal {refusal} used an attempt");
            assert!(task.artifact_fetch_wait_since.is_some());
            if refusal > 1 {
                assert_eq!(
                    task.artifact_fetch_wait_since, stamped,
                    "the wait counts from the first refusal"
                );
            }
            stamped = task.artifact_fetch_wait_since;
        }

        // Past the limit, the refusal is one failed attempt: the policy
        // schedules attempt 2, which gets the full wait again.
        fetch_wait_started(
            &stack.dal,
            &event,
            DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS as i64 + 1,
        )
        .await;
        dispatch(&stack, &event, last, fetch_refused()).await;

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Ready", "the policy retries");
        assert_eq!(after.attempt, 2, "the limit uses one attempt");
        assert_eq!(after.artifact_fetch_wait_since, None);
    }

    #[tokio::test]
    async fn a_task_whose_artifact_stays_out_of_reach_fails_at_the_limit() {
        let stack = stack(policy(1, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;

        // Under the limit the task waits, with a delay that grows to 30 s.
        let first = dispatch(&stack, &event, 0, fetch_refused()).await;
        fetch_wait_started(&stack.dal, &event, 100).await;
        let dispatched_at = chrono::Utc::now();
        let second = dispatch(&stack, &event, first, fetch_refused()).await;
        let waiting = row(&stack.dal, &event).await;
        assert_eq!(waiting.status, "Ready");
        assert_delay(&waiting, dispatched_at, ARTIFACT_FETCH_RETRY_DELAY_MAX);

        // When less than the longest delay is left of the limit, the last
        // try comes at the limit.
        fetch_wait_started(
            &stack.dal,
            &event,
            DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS as i64 - 29,
        )
        .await;
        let dispatched_at = chrono::Utc::now();
        let third = dispatch(&stack, &event, second, fetch_refused()).await;
        let waiting = row(&stack.dal, &event).await;
        assert_eq!(waiting.status, "Ready");
        let since = waiting.artifact_fetch_wait_since.expect("the wait").0;
        let limit_at =
            since + chrono::Duration::seconds(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS as i64);
        let after_limit = waiting.retry_at.expect("the last try has a time").0 - limit_at;
        assert!(
            after_limit >= chrono::Duration::zero()
                && after_limit <= chrono::Utc::now() - dispatched_at,
            "the last try comes at the limit {limit_at}, and not {after_limit} after it"
        );

        // Past the limit the attempt fails, and the task has no retries.
        fetch_wait_started(
            &stack.dal,
            &event,
            DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS as i64 + 1,
        )
        .await;
        dispatch(&stack, &event, third, fetch_refused()).await;

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Failed");
        assert_eq!(after.attempt, 1);
        let error = after.last_error.expect("a failed task has its error");
        assert!(
            error.contains("could not fetch the package artifact")
                && error.contains("ArtifactFetchFailed")
                && error.contains(FETCH_MESSAGE)
                && error.contains("gave up after 30")
                && error.contains("(limit 300 s)"),
            "the error names the artifact fetch and the limit: {error}"
        );
    }

    #[tokio::test]
    async fn with_a_fetch_wait_of_zero_the_first_fetch_refusal_fails_the_attempt() {
        let stack =
            stack_with_fetch_wait(policy(1, RetryCondition::AllErrors), Duration::ZERO).await;
        let event = waiting_task(&stack.dal).await;

        dispatch(&stack, &event, 0, fetch_refused()).await;

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Failed");
        assert_eq!(after.attempt, 1);
        assert!(
            after
                .last_error
                .is_some_and(|e| e.contains("could not fetch the package artifact"))
        );
    }

    #[test]
    fn the_fetch_retry_delay_grows_from_2_s_to_30_s_and_ends_at_the_limit() {
        let limit = Duration::from_secs(300);
        let delay = |waited_s: u64| {
            artifact_fetch_retry_delay(Duration::from_secs(waited_s), limit).as_secs()
        };
        assert_eq!(delay(0), 2);
        assert_eq!(delay(2), 2);
        assert_eq!(delay(6), 6);
        assert_eq!(delay(14), 14);
        assert_eq!(delay(30), 30);
        assert_eq!(delay(200), 30);
        assert_eq!(delay(290), 10, "the last try comes at the limit");
        assert_eq!(delay(299), 2, "never under 2 s");
        // A limit under the first delay still waits 2 s between tries.
        assert_eq!(
            artifact_fetch_retry_delay(Duration::ZERO, Duration::from_secs(1)),
            Duration::from_secs(2)
        );
    }

    // The other refusals are failed attempts under the task's own retry
    // policy (CLOACINA-T-1014). These two tests record that, they do not
    // judge it.

    #[tokio::test]
    async fn a_runtime_load_refusal_uses_a_retry_attempt() {
        let stack = stack(policy(3, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;

        dispatch(&stack, &event, 0, refused(RefusalReason::RuntimeLoadFailed)).await;

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Ready");
        assert_eq!(after.attempt, 2);
        assert_eq!(after.artifact_fetch_wait_since, None);
    }

    #[tokio::test]
    async fn a_runtime_load_refusal_fails_a_task_with_no_retries() {
        let stack = stack(policy(1, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;

        dispatch(&stack, &event, 0, refused(RefusalReason::RuntimeLoadFailed)).await;

        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Failed");
        assert_eq!(after.attempt, 1);
        assert!(
            after
                .last_error
                .is_some_and(|e| e.contains("agent refused (RuntimeLoadFailed)"))
        );
    }

    // ── CLOACINA-T-1174: the attempt number in the work packet ───────────

    /// The packet of attempt 1 has 1 in the context, and the packet of the retry
    /// has 2. The saved result has no attempt number, also when the agent's
    /// context returns one.
    #[tokio::test]
    async fn the_work_packet_carries_the_attempt_and_the_saved_result_does_not() {
        use cloacina::TASK_ATTEMPT_KEY;

        let stack = stack(policy(3, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;

        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let (first, packet) = agent_reports_on_attempt(
            &stack,
            &event,
            0,
            AgentOutcome::Failure {
                message: "planned failure of attempt 1".into(),
                classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                retry_hint: None,
            },
            None,
            1,
        )
        .await;
        run.await.unwrap().expect("the dispatch returns a result");
        assert_eq!(packet.context[TASK_ATTEMPT_KEY], serde_json::json!(1));
        let after = row(&stack.dal, &event).await;
        assert_eq!(after.status, "Ready");
        assert_eq!(after.attempt, 2);

        let retry = TaskReadyEvent::new(
            event.task_execution_id,
            event.workflow_execution_id,
            TASK.to_string(),
            after.attempt,
        );
        let executor = stack.executor.clone();
        let dispatched = retry.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let (_, packet) = agent_reports_on_attempt(
            &stack,
            &retry,
            first,
            AgentOutcome::Success {
                context: serde_json::json!({"done": true, TASK_ATTEMPT_KEY: 2}),
                removed_keys: Vec::new(),
            },
            None,
            2,
        )
        .await;
        run.await.unwrap().expect("the dispatch returns a result");
        assert_eq!(packet.context[TASK_ATTEMPT_KEY], serde_json::json!(2));
        assert_eq!(row(&stack.dal, &event).await.status, "Completed");

        let metadata = stack
            .dal
            .task_execution_metadata()
            .get_by_task_execution(event.task_execution_id)
            .await
            .unwrap();
        let saved = stack
            .dal
            .context()
            .read::<serde_json::Value>(metadata.context_id.expect("a saved context"))
            .await
            .unwrap();
        assert_eq!(saved.get("done"), Some(&serde_json::json!(true)));
        assert!(saved.get(TASK_ATTEMPT_KEY).is_none(), "{:?}", saved.data());
    }

    // ── CLOACINA-T-1201: the target of the primary build ────────────────

    /// A target that is not this server's.
    fn compiler_target() -> String {
        if host_target_triple() == "riscv64-linux" {
            "s390x-linux".to_string()
        } else {
            "riscv64-linux".to_string()
        }
    }

    /// The package of the stack becomes a Rust build (a library) whose
    /// metadata document records the compiler's target.
    async fn rust_build_of(dal: &DAL, target: &str) {
        use cloacina::database::schema::unified::workflow_packages;
        use cloacina::database::universal_types::UniversalBinary;
        use diesel::prelude::*;

        let document = serde_json::json!({
            "format_version": cloacina::registry::PACKAGE_DESCRIPTION_VERSION,
            "language": "rust",
            "described_by": "test",
            "package_name": "full_pkg",
            "workflow_name": "full_wf",
            "target_triple": target,
        })
        .to_string();
        let built: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(dal, |conn| {
                diesel::update(
                    workflow_packages::table.filter(workflow_packages::package_name.eq("full_pkg")),
                )
                .set((
                    workflow_packages::compiled_data
                        .eq(Some(UniversalBinary::new(b"a library".to_vec()))),
                    workflow_packages::metadata_document.eq(Some(document)),
                ))
                .execute(conn)
            });
        assert_eq!(built.unwrap(), 1);
    }

    /// CLOACINA-T-1201: the compiler built the primary for a target that is not
    /// the server's. There are two agents: one of the server's target and one of
    /// the compiler's target. The task goes to the agent of the compiler's target,
    /// and the packet names that target.
    #[tokio::test]
    async fn a_primary_build_of_another_target_goes_to_an_agent_of_that_target() {
        let target = compiler_target();
        let stack = stack_with(
            policy(1, RetryCondition::AllErrors),
            Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
            FleetTaskTimeLimits::default(),
            target.clone(),
        )
        .await;
        rust_build_of(&stack.dal, &target).await;
        // An agent of the server's own target, with room.
        AgentRegistry::new(stack.db.clone(), Duration::from_secs(60))
            .register(
                FleetAgentRegistration {
                    agent_id: "agent-of-the-server-target".to_string(),
                    target_triple: host_target_triple(),
                    capabilities: vec![],
                    max_concurrency: 4,
                    cpu_millis: None,
                    memory_bytes: None,
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version: None,
                },
                Vec::new(),
                &cloacina::security::ownership::Principal {
                    key_id: uuid::Uuid::new_v4(),
                    tenant_id: Some("public".to_string()),
                    is_admin: false,
                },
            )
            .await
            .unwrap()
            .expect("a new agent id is free");
        let event = waiting_task(&stack.dal).await;

        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let (_, packet) = agent_reports_on_attempt(
            &stack,
            &event,
            0,
            AgentOutcome::Success {
                context: serde_json::json!({}),
                removed_keys: Vec::new(),
            },
            None,
            1,
        )
        .await;
        run.await.unwrap().expect("the dispatch returns a result");
        assert_eq!(packet.artifact.build_target_triple, target);
        assert_eq!(packet.language.as_deref(), Some("rust"));
        assert_eq!(row(&stack.dal, &event).await.status, "Completed");
    }

    // ── CLOACINA-T-1137: the dependency context of the pinned version ───

    /// The execution's version (1.0.0) has `long_task` depend on
    /// `extract`. Version 2.0.0 is active and loaded, and its `long_task`
    /// depends on nothing. The work packet carries the output of
    /// `extract`, as version 1.0.0 says.
    #[tokio::test]
    async fn the_dependency_context_comes_from_the_pinned_version() {
        use cloacina::database::schema::unified::workflow_packages;
        use cloacina::models::task_execution_metadata::NewTaskExecutionMetadata;
        use diesel::prelude::*;

        let stack = stack(RetryPolicy::default()).await;
        let event = waiting_task(&stack.dal).await;

        // Version 1.0.0 (the row of `stack`) lists the edge.
        let v1_metadata = serde_json::json!({
            "package_name": "full_pkg",
            "workflow_name": "full_wf",
            "version": "1.0.0",
            "description": null,
            "author": null,
            "tasks": [
                {"index": 0, "local_id": "extract",
                 "namespaced_id_template": "{tenant}::full_pkg::full_wf::extract",
                 "dependencies": [], "description": "", "source_location": ""},
                {"index": 1, "local_id": "long_task",
                 "namespaced_id_template": "{tenant}::full_pkg::full_wf::long_task",
                 "dependencies": ["extract"], "description": "", "source_location": ""},
            ],
            "graph_data": null,
            "architecture": "any",
            "symbols": [],
        })
        .to_string();
        let set: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(stack.dal, |conn| {
                diesel::update(
                    workflow_packages::table.filter(workflow_packages::package_name.eq("full_pkg")),
                )
                .set(workflow_packages::metadata.eq(v1_metadata))
                .execute(conn)
            });
        assert_eq!(set.unwrap(), 1);

        // The execution starts on version 1.0.0: its first task pinned it.
        let v1 = stack
            .dal
            .workflow_packages()
            .resolve_dispatch_for_execution(event.workflow_execution_id, "full_pkg", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(v1.version, "1.0.0");

        // `extract` completed with an output.
        let extract = "public::full_pkg::full_wf::extract";
        let extract_row = stack
            .dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: event.workflow_execution_id,
                task_name: extract.into(),
                status: "Completed".into(),
                attempt: 1,
                max_attempts: 3,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .unwrap();
        let mut output = Context::new();
        output.insert("rows", serde_json::json!(42)).unwrap();
        let context_id = stack.dal.context().create(&output).await.unwrap();
        stack
            .dal
            .task_execution_metadata()
            .create(NewTaskExecutionMetadata {
                task_execution_id: extract_row.id,
                workflow_execution_id: event.workflow_execution_id,
                task_name: extract.into(),
                context_id,
                context_size_bytes: None,
            })
            .await
            .unwrap();

        // Version 2.0.0 becomes active; the loaded `long_task` (of
        // `stack`) has no dependency.
        let v2_metadata = serde_json::from_value(serde_json::json!({
            "package_name": "full_pkg",
            "workflow_name": "full_wf",
            "version": "2.0.0",
            "description": null,
            "author": null,
            "tasks": [],
            "graph_data": null,
            "architecture": "any",
            "symbols": [],
        }))
        .unwrap();
        let v1_id = UniversalUuid(v1.package_id);
        let retired: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(stack.dal, |conn| {
                diesel::update(workflow_packages::table.find(v1_id))
                    .set(
                        workflow_packages::superseded
                            .eq(cloacina::database::universal_types::UniversalBool(true)),
                    )
                    .execute(conn)
            });
        assert_eq!(retired.unwrap(), 1);
        let v2_id = stack
            .dal
            .workflow_packages()
            .store_package_metadata(
                &uuid::Uuid::new_v4().to_string(),
                &v2_metadata,
                cloacina::models::workflow_packages::StorageType::Database,
                None,
            )
            .await
            .unwrap();
        let built: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(stack.dal, |conn| {
                diesel::update(workflow_packages::table.find(UniversalUuid(v2_id)))
                    .set((
                        workflow_packages::build_status.eq("success"),
                        workflow_packages::content_hash.eq("digest-2"),
                    ))
                    .execute(conn)
            });
        assert_eq!(built.unwrap(), 1);

        // Dispatch `long_task` and read its packet.
        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
        let mut packet = None;
        for _ in 0..400 {
            let open = stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 10)
                .await
                .unwrap();
            if let Some(push) = open.into_iter().next() {
                packet = Some(serde_json::from_slice::<WorkPacket>(&push.payload).unwrap());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let packet = packet.expect("the executor enqueues a work packet");
        agent_reports(&stack, &event, 0, refused(RefusalReason::Shutdown)).await;
        run.await.unwrap().expect("the dispatch returns a result");

        assert_eq!(packet.artifact.digest, "digest-1", "the pinned build");
        assert_eq!(
            packet.context.get("rows"),
            Some(&serde_json::json!(42)),
            "the packet carries the output of `extract`, a dependency in the \
             pinned version: {}",
            packet.context
        );
    }

    // ── CLOACINA-T-1146: retry policy, time limit and placement ─────────

    /// The execution's version (1.0.0) gives `long_task` three attempts, a 600 s
    /// limit, the pool `large` and the inline mark. Version 2.0.0 is active. The
    /// loaded `long_task` has one attempt, no limit of its own and no placement.
    /// The dispatch follows version 1.0.0. The packet goes to the agent of pool
    /// `large` with 600 s and the inline mark. A failure leaves the task `Ready`
    /// for attempt 2.
    #[tokio::test]
    async fn retry_policy_time_limit_and_placement_come_from_the_pinned_version() {
        use cloacina::database::schema::unified::workflow_packages;
        use diesel::prelude::*;

        const LARGE_AGENT: &str = "agent-large";
        let stack = stack(policy(1, RetryCondition::AllErrors)).await;
        let event = waiting_task(&stack.dal).await;
        AgentRegistry::new(stack.db.clone(), Duration::from_secs(60))
            .register(
                FleetAgentRegistration {
                    agent_id: LARGE_AGENT.to_string(),
                    target_triple: host_target_triple(),
                    capabilities: vec!["pool:large".to_string()],
                    max_concurrency: 1,
                    cpu_millis: None,
                    memory_bytes: None,
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version: None,
                },
                Vec::new(),
                &cloacina::security::ownership::Principal {
                    key_id: uuid::Uuid::new_v4(),
                    tenant_id: Some("public".to_string()),
                    is_admin: false,
                },
            )
            .await
            .unwrap()
            .expect("a new agent id is free");

        // Version 1.0.0 (the row of `stack`) stores its document.
        let document = serde_json::json!({
            "format_version": 2,
            "language": "python",
            "described_by": "test",
            "package_name": "full_pkg",
            "workflow_name": "full_wf",
            "tasks": [{
                "index": 0,
                "id": "long_task",
                "namespaced_id_template": "{tenant}::full_pkg::full_wf::long_task",
                "dependencies": [],
                "trigger_rules": {"type": "Always"},
                "retry_policy": policy(3, RetryCondition::AllErrors),
                "timeout_seconds": 600,
                "pool": "large",
                "inline": true,
            }],
        })
        .to_string();
        let set: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(stack.dal, |conn| {
                diesel::update(
                    workflow_packages::table.filter(workflow_packages::package_name.eq("full_pkg")),
                )
                .set(workflow_packages::metadata_document.eq(Some(document)))
                .execute(conn)
            });
        assert_eq!(set.unwrap(), 1);

        // The execution starts on version 1.0.0.
        let v1 = stack
            .dal
            .workflow_packages()
            .resolve_dispatch_for_execution(event.workflow_execution_id, "full_pkg", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(v1.version, "1.0.0");

        // Version 2.0.0 becomes active, with no document.
        let v1_id = UniversalUuid(v1.package_id);
        let retired: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(stack.dal, |conn| {
                diesel::update(workflow_packages::table.find(v1_id))
                    .set(
                        workflow_packages::superseded
                            .eq(cloacina::database::universal_types::UniversalBool(true)),
                    )
                    .execute(conn)
            });
        assert_eq!(retired.unwrap(), 1);
        let v2_metadata = serde_json::from_value(serde_json::json!({
            "package_name": "full_pkg",
            "workflow_name": "full_wf",
            "version": "2.0.0",
            "description": null,
            "author": null,
            "tasks": [],
            "graph_data": null,
            "architecture": "any",
            "symbols": [],
        }))
        .unwrap();
        let v2_id = stack
            .dal
            .workflow_packages()
            .store_package_metadata(
                &uuid::Uuid::new_v4().to_string(),
                &v2_metadata,
                cloacina::models::workflow_packages::StorageType::Database,
                None,
            )
            .await
            .unwrap();
        let built: Result<usize, diesel::result::Error> =
            cloacina::interact_on_backend!(stack.dal, |conn| {
                diesel::update(workflow_packages::table.find(UniversalUuid(v2_id)))
                    .set((
                        workflow_packages::build_status.eq("success"),
                        workflow_packages::content_hash.eq("digest-2"),
                    ))
                    .execute(conn)
            });
        assert_eq!(built.unwrap(), 1);

        // Dispatch; the packet goes to one of the two agents.
        let executor = stack.executor.clone();
        let dispatched = event.clone();
        let run = tokio::spawn(async move { executor.execute(dispatched).await });
        let mut found = None;
        for _ in 0..400 {
            for agent in [AGENT, LARGE_AGENT] {
                let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, agent);
                let open = stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap();
                if let Some(push) = open.into_iter().next() {
                    found = Some((
                        agent,
                        serde_json::from_slice::<WorkPacket>(&push.payload).unwrap(),
                    ));
                }
            }
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let (agent, packet) = found.expect("the executor enqueues a work packet");
        for _ in 0..400 {
            if row(&stack.dal, &event).await.started_at.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let report = crate::fleet_coordinator::CheckedReport {
            agent_tenant: Some("public".to_string()),
            report: AgentResultRequest {
                protocol_version: AGENT_PROTOCOL_VERSION,
                agent_id: agent.to_string(),
                task_execution_id: packet.task_execution_id.clone(),
                attempt: packet.attempt,
                dispatch_id: packet.dispatch_id.clone(),
                duration_ms: 0,
                outcome: AgentOutcome::Failure {
                    message: "boom".into(),
                    classification: cloacina_fleet_protocol::FailureClassification::TaskError,
                    retry_hint: None,
                },
                output: None,
            },
        };
        stack
            .coordinator
            .accept(&stack.dal, event.task_execution_id, report)
            .await
            .expect("the executor waits for this report");
        run.await.unwrap().expect("the dispatch returns a result");
        let after = row(&stack.dal, &event).await;

        assert_eq!(packet.artifact.digest, "digest-1", "the pinned build");
        assert_eq!(
            (agent, packet.pool.as_deref(), packet.inline),
            (LARGE_AGENT, Some("large"), true),
            "the placement of the pinned version"
        );
        assert_eq!(
            packet.timeout_seconds, 600,
            "the time limit of the pinned version"
        );
        assert_eq!(
            (after.status.as_str(), after.attempt),
            ("Ready", 2),
            "the retry policy of the pinned version gives three attempts"
        );
    }

    // ── CLOACINA-T-1084: the replica that sent a task stops ─────────────
    //
    // Two replicas are two stacks over one database. Replica A dispatches
    // and stops: its `execute` future is dropped and its claim heartbeat
    // is made two minutes old. Replica B runs the stale claim sweeper and
    // the scheduler, as every replica does, and the agent's report of
    // the first dispatch reaches B.
    mod takeover {
        use super::*;
        use cloacina::execution_planner::stale_claim_sweeper::{
            StaleClaimSweeper, StaleClaimSweeperConfig,
        };

        /// The open work packets of the task, oldest first.
        async fn packets(stack: &Stack, event: &TaskReadyEvent) -> Vec<(i64, WorkPacket)> {
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            let mut found = Vec::new();
            for push in stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 100)
                .await
                .unwrap()
            {
                let packet: WorkPacket = serde_json::from_slice(&push.payload).unwrap();
                if packet.task_execution_id == event.task_execution_id.0.to_string() {
                    found.push((push.id, packet));
                }
            }
            found.sort_by_key(|(id, _)| *id);
            found
        }

        /// Replica A dispatches the task. The agent has the packet, and the start has
        /// its stamp. Then A stops. Returns the row of the packet and the packet.
        async fn dispatched_then_replica_stops(
            a: &Stack,
            event: &TaskReadyEvent,
        ) -> (i64, WorkPacket) {
            let executor = a.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let mut sent = None;
            for _ in 0..400 {
                if let Some(first) = packets(a, event).await.into_iter().next()
                    && row(&a.dal, event).await.started_at.is_some()
                {
                    sent = Some(first);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let sent = sent.expect("replica A sends the packet and stamps the start");
            // Replica A stops: its wait and its claim heartbeat end.
            run.abort();
            let _ = run.await;
            age_claim(&a.dal, event, 120).await;
            sent
        }

        /// Make the claim's heartbeat `seconds` old.
        async fn age_claim(dal: &DAL, event: &TaskReadyEvent, seconds: i64) {
            use cloacina::database::schema::unified::task_executions;
            use diesel::prelude::*;

            let task_id = event.task_execution_id;
            let at = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(seconds));
            let aged: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(task_executions::table.find(task_id))
                        .set(task_executions::heartbeat_at.eq(Some(at)))
                        .execute(conn)
                });
            assert_eq!(aged.unwrap(), 1);
        }

        /// One pass of the stale claim sweeper of a runner whose default
        /// executor is the fleet, past its start grace.
        async fn sweep(dal: &DAL) {
            let (_tx, rx) = tokio::sync::watch::channel(false);
            let sweeper = StaleClaimSweeper::new(
                Arc::new(dal.clone()),
                StaleClaimSweeperConfig {
                    stale_threshold: Duration::from_millis(50),
                    leave_fleet_dispatches: true,
                    ..StaleClaimSweeperConfig::default()
                },
                rx,
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
            sweeper.sweep().await;
        }

        /// One scheduler tick of `replica`: it dispatches the task if the
        /// task is in its read of ready tasks.
        async fn scheduler_tick(replica: &Stack, event: &TaskReadyEvent) {
            let ready = replica
                .dal
                .task_execution()
                .get_ready_for_retry()
                .await
                .unwrap();
            if ready.iter().any(|task| task.id == event.task_execution_id) {
                let executor = replica.executor.clone();
                let dispatched = event.clone();
                tokio::spawn(async move { executor.execute(dispatched).await });
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }

        /// The agent's report of `packet`, as the result route hands it in.
        fn report(
            packet: &WorkPacket,
            outcome: AgentOutcome,
        ) -> crate::fleet_coordinator::CheckedReport {
            crate::fleet_coordinator::CheckedReport {
                agent_tenant: Some("public".to_string()),
                report: AgentResultRequest {
                    protocol_version: AGENT_PROTOCOL_VERSION,
                    agent_id: AGENT.to_string(),
                    task_execution_id: packet.task_execution_id.clone(),
                    attempt: packet.attempt,
                    dispatch_id: packet.dispatch_id.clone(),
                    duration_ms: 0,
                    outcome,
                    output: None,
                },
            }
        }

        fn done() -> AgentOutcome {
            AgentOutcome::Success {
                context: serde_json::json!({"done": true}),
                removed_keys: Vec::new(),
            }
        }

        /// CLOACINA-T-1723: gives the run of `event` a first context.
        async fn first_context(dal: &DAL, event: &TaskReadyEvent, value: serde_json::Value) {
            use cloacina::database::schema::unified::workflow_executions;
            use diesel::prelude::*;
            let context = value_to_context(value).unwrap();
            let id = dal.context().create(&context).await.unwrap();
            let run = event.workflow_execution_id;
            let set: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(workflow_executions::table.find(run))
                        .set(workflow_executions::context_id.eq(id))
                        .execute(conn)
                });
            assert_eq!(set.unwrap(), 1);
        }

        /// The record of the changes of the task, without its first fields.
        async fn record(dal: &DAL, event: &TaskReadyEvent) -> serde_json::Value {
            let row = row(dal, event).await;
            let mut configuration: serde_json::Value =
                serde_json::from_str(&row.task_configuration).unwrap();
            let mut record = configuration["context_writes"].take();
            assert_eq!(record["version"], 1);
            let fields = record.as_object_mut().unwrap();
            fields.remove("version");
            fields.remove("context_id");
            record
        }

        /// CLOACINA-T-1723: the server records what the task changed, from the
        /// report of the agent. A key that is only missing is not a removal.
        /// A task that returns a new context, or an agent of 0.15.0, sends no
        /// removed keys. The replica that takes over a dispatch records the
        /// same.
        #[tokio::test]
        async fn the_changes_of_a_reported_task_are_recorded() {
            for (removed, expected) in [
                (
                    vec!["draft"],
                    serde_json::json!({"wrote": ["/n"], "removed": {"draft": "long_task"}}),
                ),
                (
                    vec![],
                    serde_json::json!({"wrote": ["/n"], "dropped": ["/draft"]}),
                ),
            ] {
                let outcome = || AgentOutcome::Success {
                    context: serde_json::json!({"id": 7, "n": 1}),
                    removed_keys: removed.iter().map(|key| (*key).to_string()).collect(),
                };
                let first = serde_json::json!({"id": 7, "draft": 1});

                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let event = waiting_task(&a.dal).await;
                first_context(&a.dal, &event, first.clone()).await;
                let (executor, dispatched) = (a.executor.clone(), event.clone());
                let run = tokio::spawn(async move { executor.execute(dispatched).await });
                agent_reports(&a, &event, 0, outcome()).await;
                run.await.unwrap().unwrap();
                assert_eq!(record(&a.dal, &event).await, expected);

                let a = stack(policy(3, RetryCondition::AllErrors)).await;
                let b = another_replica(&a);
                let event = waiting_task(&a.dal).await;
                first_context(&a.dal, &event, first).await;
                let (_, packet) = dispatched_then_replica_stops(&a, &event).await;
                b.executor.take_over_stale_dispatches().await;
                b.coordinator
                    .accept(&b.dal, event.task_execution_id, report(&packet, outcome()))
                    .await
                    .unwrap();
                b.coordinator.collect_stored(&b.dal).await.unwrap();
                until_status(&b.dal, &event, "Completed").await;
                assert_eq!(record(&b.dal, &event).await, expected);
            }
        }

        /// Waits until the task row has `status` and has no claim.
        async fn until_status(dal: &DAL, event: &TaskReadyEvent, status: &str) -> TaskExecution {
            for _ in 0..500 {
                let task = row(dal, event).await;
                if task.status == status && task.claimed_by.is_none() {
                    return task;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            row(dal, event).await
        }

        #[tokio::test]
        async fn a_task_whose_replica_stopped_is_sent_once_and_finishes_once() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let b = another_replica(&a);
            let event = waiting_task(&a.dal).await;

            let (_, first) = dispatched_then_replica_stops(&a, &event).await;

            // What every replica runs.
            sweep(&b.dal).await;
            assert_eq!(
                b.executor.take_over_stale_dispatches().await,
                vec![(event.task_execution_id, Takeover::Waiting)]
            );
            scheduler_tick(&b, &event).await;

            let sent = packets(&b, &event).await;
            assert_eq!(
                sent.len(),
                1,
                "the task was sent again while its agent still runs it: dispatch ids {:?}",
                sent.iter()
                    .map(|(_, p)| p.dispatch_id.clone())
                    .collect::<Vec<_>>()
            );

            // The agent finishes the first dispatch and reports to B.
            b.coordinator
                .accept(&b.dal, event.task_execution_id, report(&first, done()))
                .await
                .unwrap();
            b.coordinator.collect_stored(&b.dal).await.unwrap();

            let after = until_status(&b.dal, &event, "Completed").await;
            assert_eq!(
                after.status, "Completed",
                "the report of the first dispatch resolves the task"
            );
            assert_eq!(after.attempt, 1);
            assert_eq!(after.recovery_attempts, 0, "not recovered: taken over");
            assert_eq!(after.claimed_by, None);
            assert_eq!(after.fleet_dispatch_id, None);
            assert_eq!(packets(&b, &event).await.len(), 1);
        }

        #[tokio::test]
        async fn the_sweeper_of_a_fleet_runner_leaves_the_dispatch_in_flight() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let event = waiting_task(&a.dal).await;
            let (row_id, first) = dispatched_then_replica_stops(&a, &event).await;

            let before = row(&a.dal, &event).await;
            assert_eq!(before.fleet_dispatch_id, first.dispatch_id);
            assert_eq!(before.fleet_packet_row_id, Some(row_id));

            sweep(&a.dal).await;
            let after = row(&a.dal, &event).await;
            assert_eq!(after.status, "Running");
            assert_eq!(after.claimed_by, before.claimed_by);
            assert_eq!(after.recovery_attempts, 0);
        }

        /// A runner whose default executor is not the fleet has no
        /// takeover: its sweeper recovers the row as before.
        #[tokio::test]
        async fn the_sweeper_of_another_runner_still_recovers_a_stale_fleet_dispatch() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let event = waiting_task(&a.dal).await;
            dispatched_then_replica_stops(&a, &event).await;

            let (_tx, rx) = tokio::sync::watch::channel(false);
            let sweeper = StaleClaimSweeper::new(
                Arc::new(a.dal.clone()),
                StaleClaimSweeperConfig {
                    stale_threshold: Duration::from_millis(50),
                    ..StaleClaimSweeperConfig::default()
                },
                rx,
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
            sweeper.sweep().await;

            let after = row(&a.dal, &event).await;
            assert_eq!(after.status, "Ready");
            assert_eq!(after.recovery_attempts, 1);
            assert_eq!(after.fleet_dispatch_id, None);
        }

        /// The agent finished while no replica waited: its report reached
        /// a third replica, which stored it, and the agent acked the
        /// packet. The replica that takes over takes the report.
        #[tokio::test]
        async fn a_report_stored_while_nobody_waited_resolves_the_task_on_takeover() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let b = another_replica(&a);
            let c = another_replica(&a);
            let event = waiting_task(&a.dal).await;
            let (row_id, first) = dispatched_then_replica_stops(&a, &event).await;

            assert_eq!(
                c.coordinator
                    .accept(&c.dal, event.task_execution_id, report(&first, done()))
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Stored)
            );
            assert!(
                a.dal
                    .delivery_outbox()
                    .mark_acked_for(
                        row_id,
                        &format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT),
                        Some("public")
                    )
                    .await
                    .unwrap()
            );

            sweep(&b.dal).await;
            assert_eq!(
                b.executor.take_over_stale_dispatches().await,
                vec![(event.task_execution_id, Takeover::StoredReport)]
            );
            scheduler_tick(&b, &event).await;

            let after = until_status(&b.dal, &event, "Completed").await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1);
            assert_eq!(after.recovery_attempts, 0);
            assert!(packets(&b, &event).await.is_empty(), "no second packet");
        }

        /// The agent died during the restart and the dead-agent reclaim
        /// moved its packet to another agent. The wait taken over takes
        /// the report of that agent.
        #[tokio::test]
        async fn a_packet_moved_to_another_agent_is_reported_by_it_and_finishes_once() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let b = another_replica(&a);
            let event = waiting_task(&a.dal).await;
            let (_, first) = dispatched_then_replica_stops(&a, &event).await;
            let moved = a
                .dal
                .delivery_outbox()
                .reassign_open_rows(
                    &format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT),
                    &format!("{}agent-2", AGENT_RECIPIENT_PREFIX),
                )
                .await
                .unwrap();
            assert_eq!(moved, 1);

            sweep(&b.dal).await;
            assert_eq!(
                b.executor.take_over_stale_dispatches().await,
                vec![(event.task_execution_id, Takeover::Waiting)]
            );
            scheduler_tick(&b, &event).await;

            let mut from_agent_2 = report(&first, done());
            from_agent_2.report.agent_id = "agent-2".to_string();
            assert_eq!(
                b.coordinator
                    .accept(&b.dal, event.task_execution_id, from_agent_2)
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Local)
            );
            let after = until_status(&b.dal, &event, "Completed").await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1);
        }

        /// No report comes: the packet has its ack and the database holds
        /// nothing. The row goes back to the sweeper, and the sweeper sends the
        /// task again, once.
        #[tokio::test]
        async fn a_lost_dispatch_is_sent_again_once() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let b = another_replica(&a);
            let event = waiting_task(&a.dal).await;
            let (row_id, _) = dispatched_then_replica_stops(&a, &event).await;
            assert!(
                a.dal
                    .delivery_outbox()
                    .mark_acked_for(
                        row_id,
                        &format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT),
                        Some("public")
                    )
                    .await
                    .unwrap()
            );

            assert_eq!(
                b.executor.take_over_stale_dispatches().await,
                vec![(event.task_execution_id, Takeover::Lost)]
            );
            sweep(&b.dal).await;
            let swept = row(&b.dal, &event).await;
            assert_eq!(swept.status, "Ready");
            assert_eq!(swept.recovery_attempts, 1);

            scheduler_tick(&b, &event).await;
            let sent = packets(&b, &event).await;
            assert_eq!(sent.len(), 1, "one new dispatch");
            assert_ne!(sent[0].0, row_id);
            // A second pass finds nothing to take over: the new dispatch
            // is live.
            assert!(b.executor.take_over_stale_dispatches().await.is_empty());

            let (_, second) = &sent[0];
            b.coordinator
                .accept(&b.dal, event.task_execution_id, report(second, done()))
                .await
                .unwrap();
            let after = until_status(&b.dal, &event, "Completed").await;
            assert_eq!(after.status, "Completed");
        }

        /// A runner of the previous release takes the claim of the row
        /// and sends the task as its own dispatch, then stops too. Its
        /// code does not know the dispatch columns: it leaves them as
        /// they are, and its heartbeat goes stale (CLOACINA-T-1136).
        async fn claimed_by_a_previous_release_runner(dal: &DAL, event: &TaskReadyEvent) {
            use cloacina::database::schema::unified::task_executions;
            use diesel::prelude::*;

            let task_id = event.task_execution_id;
            let runner = UniversalUuid::new_v4();
            let at = UniversalTimestamp(chrono::Utc::now() - chrono::Duration::seconds(120));
            let claimed: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(task_executions::table.find(task_id))
                        .set((
                            task_executions::claimed_by.eq(Some(runner)),
                            task_executions::heartbeat_at.eq(Some(at)),
                        ))
                        .execute(conn)
                });
            assert_eq!(claimed.unwrap(), 1);
        }

        /// The row names replica A's dispatch, but its claim is a
        /// previous-release runner's, whose dispatch the row does not
        /// name. No replica waits for A's dispatch in its place: the
        /// sweeper sends the task again, once, and the report of that
        /// dispatch resolves it (CLOACINA-T-1136).
        #[tokio::test]
        async fn a_dispatch_recorded_under_another_claim_is_not_taken_over() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let b = another_replica(&a);
            let event = waiting_task(&a.dal).await;
            let (first_row, first) = dispatched_then_replica_stops(&a, &event).await;
            claimed_by_a_previous_release_runner(&a.dal, &event).await;
            assert_eq!(
                row(&a.dal, &event).await.fleet_dispatch_id,
                first.dispatch_id
            );

            // What every replica runs.
            sweep(&b.dal).await;
            assert_eq!(
                b.executor.take_over_stale_dispatches().await,
                vec![],
                "a replica took over the wait of a dispatch that is not its claim's"
            );
            let swept = row(&b.dal, &event).await;
            assert_eq!(swept.status, "Ready");
            assert_eq!(swept.recovery_attempts, 1);
            assert_eq!(swept.fleet_dispatch_id, None);
            scheduler_tick(&b, &event).await;

            let sent: Vec<_> = packets(&b, &event)
                .await
                .into_iter()
                .filter(|(id, _)| *id != first_row)
                .collect();
            assert_eq!(sent.len(), 1, "sent again once");
            let (_, again) = &sent[0];
            assert_eq!(
                b.coordinator
                    .accept(&b.dal, event.task_execution_id, report(again, done()))
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Local)
            );
            let after = until_status(&b.dal, &event, "Completed").await;
            assert_eq!(after.status, "Completed");
            assert!(b.executor.take_over_stale_dispatches().await.is_empty());
        }

        #[tokio::test]
        async fn of_two_replicas_one_takes_over_the_dispatch() {
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let b = another_replica(&a);
            let c = another_replica(&a);
            let event = waiting_task(&a.dal).await;
            let (_, first) = dispatched_then_replica_stops(&a, &event).await;

            let (by_b, by_c) = tokio::join!(
                b.executor.take_over_stale_dispatches(),
                c.executor.take_over_stale_dispatches()
            );
            assert_eq!(by_b.len() + by_c.len(), 1, "{by_b:?} {by_c:?}");
            let (winner, other) = if by_b.is_empty() { (&c, &b) } else { (&b, &c) };
            assert_eq!(winner.coordinator.pending_count(), 1);
            assert_eq!(other.coordinator.pending_count(), 0);

            // The report reaches the other replica: stored, then taken by
            // the winner's wait.
            assert_eq!(
                other
                    .coordinator
                    .accept(&other.dal, event.task_execution_id, report(&first, done()))
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Stored)
            );
            // The winner's taken-over wait also calls `collect_stored` at
            // its start, so either call can take the report.
            winner
                .coordinator
                .collect_stored(&winner.dal)
                .await
                .unwrap();
            let after = until_status(&a.dal, &event, "Completed").await;
            assert_eq!(after.status, "Completed");
            assert_eq!(packets(&a, &event).await.len(), 1);
        }

        // ── CLOACINA-T-1349: the database goes away during a dispatch ──

        /// Rename the task table away (`away = true`) or back. While it is
        /// away every read and write of a task row fails, as while the
        /// database is away.
        async fn tasks_away(db: &Database, away: bool) {
            use diesel::RunQueryDsl;
            let sql = if away {
                "ALTER TABLE task_executions RENAME TO task_executions_away"
            } else {
                "ALTER TABLE task_executions_away RENAME TO task_executions"
            };
            let conn = db.get_sqlite_connection().await.expect("connection");
            conn.interact(move |c| diesel::sql_query(sql).execute(c))
                .await
                .expect("interact")
                .expect("rename");
        }

        /// Replica A dispatches the task, the agent takes the packet, and A waits for
        /// the report. Then the database goes away. A takeover pass of `during`
        /// fails, and A writes no claim heartbeat. The database comes back with A's
        /// heartbeat older than [`TAKEOVER_STALE_AFTER`]. A still waits. Returns A's
        /// dispatch, the row of the packet and the packet.
        async fn dispatched_then_database_away(
            a: &Stack,
            event: &TaskReadyEvent,
            during: &Stack,
        ) -> (
            tokio::task::JoinHandle<Result<ExecutionResult, DispatchError>>,
            i64,
            WorkPacket,
        ) {
            let executor = a.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let mut sent = None;
            for _ in 0..400 {
                if let Some(first) = packets(a, event).await.into_iter().next()
                    && row(&a.dal, event).await.started_at.is_some()
                {
                    sent = Some(first);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let (row_id, packet) = sent.expect("replica A sends the packet and stamps the start");
            a.dal
                .delivery_outbox()
                .mark_delivered(row_id)
                .await
                .unwrap();

            tasks_away(&a.db, true).await;
            assert!(
                during
                    .executor
                    .take_over_stale_dispatches()
                    .await
                    .is_empty(),
                "no takeover while the database is away"
            );
            tasks_away(&a.db, false).await;
            // The heartbeats that the outage stopped.
            age_claim(&a.dal, event, 120).await;
            assert!(!run.is_finished(), "replica A still waits for the report");
            (run, row_id, packet)
        }

        /// CLOACINA-T-1349, run 0b6a4fba of the standing deployment. After the outage,
        /// replica B takes over the wait of A's dispatch, while A still waits. The
        /// agent's report gets to A. The task must end, or the server must send it
        /// again. The task must not stay `Running` with no claim, where no sweep and
        /// no takeover finds it.
        #[tokio::test]
        async fn a_dispatch_taken_over_after_an_outage_ends_when_the_report_reaches_the_first_replica()
         {
            let limits = FleetTaskTimeLimits::from_seconds(1, 60).unwrap();
            let a = stack_with(
                RetryPolicy::builder().max_attempts(1).build(),
                Duration::from_secs(DEFAULT_ARTIFACT_FETCH_WAIT_SECONDS),
                limits,
                host_target_triple(),
            )
            .await;
            let b = another_replica_with(&a, limits);
            let event = waiting_task(&a.dal).await;
            let (run, row_id, packet) = dispatched_then_database_away(&a, &event, &b).await;

            // The database is back: B's next takeover pass.
            let taken = b.executor.take_over_stale_dispatches().await;

            // The agent's report goes through the Service and reaches A.
            // Then the agent acks its packet.
            let accepted = a
                .coordinator
                .accept(&a.dal, event.task_execution_id, report(&packet, done()))
                .await;
            a.dal.delivery_outbox().mark_acked(row_id).await.unwrap();
            let _ = run.await;

            // Each wait of the task ends: a wait on B at the time limit
            // plus the grace, then one poll of the late wait.
            let ends = Instant::now()
                + limits.limit_for(None).result_wait()
                + LATE_REPORT_POLL
                + Duration::from_secs(10);
            while b.coordinator.pending_count() > 0 && Instant::now() < ends {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;

            // What every replica runs.
            sweep(&b.dal).await;
            let again = b.executor.take_over_stale_dispatches().await;

            let after = row(&a.dal, &event).await;
            assert!(
                matches!(after.status.as_str(), "Completed" | "Failed" | "Ready"),
                "the task is left {} with claim {:?} and dispatch {:?}: nothing ends it \
                 (takeover after the outage {taken:?}, report to A {accepted:?}, \
                 takeover at the end {again:?})",
                after.status,
                after.claimed_by,
                after.fleet_dispatch_id
            );
        }

        /// CLOACINA-T-1349, run 67f7fccd of the standing deployment. After the outage,
        /// the takeover pass of replica A finds the claim heartbeat of its own
        /// dispatch old. A still waits for the report. The agent ran the task, and its
        /// report completes it.
        #[tokio::test]
        async fn after_an_outage_the_report_to_the_replica_that_still_waits_completes_the_task() {
            let a = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event = waiting_task(&a.dal).await;
            let (mut run, row_id, packet) = dispatched_then_database_away(&a, &event, &a).await;

            // The database is back: A's own next takeover pass.
            let taken = a.executor.take_over_stale_dispatches().await;
            let first_wait = tokio::time::timeout(Duration::from_secs(2), &mut run).await;
            let first_wait_ended = first_wait.is_ok();

            // The agent's report reaches A; then the agent acks its packet.
            let accepted = a
                .coordinator
                .accept(&a.dal, event.task_execution_id, report(&packet, done()))
                .await;
            a.dal.delivery_outbox().mark_acked(row_id).await.unwrap();
            if !first_wait_ended {
                let _ = run.await;
            }

            let after = until_status(&a.dal, &event, "Completed").await;
            assert_eq!(
                after.status, "Completed",
                "the agent's success report does not complete the task: last error {:?} \
                 (takeover after the outage {taken:?}, first wait ended before the report: \
                 {first_wait_ended}, report {accepted:?})",
                after.last_error
            );
            assert_eq!(after.attempt, 1);
        }

        /// CLOACINA-T-1349: a replica does not take over a dispatch that it still
        /// waits for. There is no outage, but the claim heartbeat of A's own dispatch
        /// is old (a stall). A's takeover pass renews it. The report completes the
        /// task through A's first wait.
        #[tokio::test]
        async fn a_replica_does_not_take_over_a_dispatch_it_still_waits_for() {
            let a = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event = waiting_task(&a.dal).await;
            let executor = a.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let mut sent = None;
            for _ in 0..400 {
                if let Some(first) = packets(&a, &event).await.into_iter().next()
                    && row(&a.dal, &event).await.started_at.is_some()
                {
                    sent = Some(first);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let (row_id, packet) = sent.expect("replica A sends the packet and stamps the start");
            let claim = row(&a.dal, &event).await.claimed_by;
            age_claim(&a.dal, &event, 120).await;

            assert_eq!(
                a.executor.take_over_stale_dispatches().await,
                vec![],
                "A took over its own dispatch"
            );
            let renewed = row(&a.dal, &event).await;
            assert_eq!(renewed.claimed_by, claim, "the claim stays A's");
            let age = chrono::Utc::now() - renewed.heartbeat_at.expect("a claim heartbeat").0;
            assert!(
                age < chrono::Duration::seconds(10),
                "the claim heartbeat is renewed: {age}"
            );
            assert!(!run.is_finished(), "A's first wait goes on");

            assert_eq!(
                a.coordinator
                    .accept(&a.dal, event.task_execution_id, report(&packet, done()))
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Local)
            );
            a.dal.delivery_outbox().mark_acked(row_id).await.unwrap();
            let _ = run.await;
            let after = until_status(&a.dal, &event, "Completed").await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1);
        }

        /// CLOACINA-T-1349: after a database outage, no takeover occurs until the hold
        /// ends. Then the dispatch of a replica that really stopped gets a takeover,
        /// and its report completes the task. The hold is short here; the server's
        /// hold is [`TAKEOVER_STALE_AFTER`].
        #[tokio::test]
        async fn after_an_outage_the_takeover_holds_then_takes_over_a_stopped_replica() {
            let hold = Duration::from_secs(1);
            let a = stack(policy(3, RetryCondition::AllErrors)).await;
            let b = another_replica_with_hold(&a, FleetTaskTimeLimits::default(), hold);
            let event = waiting_task(&a.dal).await;
            let (_, first) = dispatched_then_replica_stops(&a, &event).await;

            tasks_away(&a.db, true).await;
            assert!(b.executor.take_over_stale_dispatches().await.is_empty());
            tasks_away(&a.db, false).await;

            // The database is back: the hold starts, nothing is taken.
            let first_hold = Instant::now();
            assert!(
                b.executor.take_over_stale_dispatches().await.is_empty(),
                "taken over at once after the outage"
            );
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert!(
                b.executor.take_over_stale_dispatches().await.is_empty(),
                "taken over during the hold"
            );
            let held = row(&a.dal, &event).await;
            assert_eq!(held.status, "Running");
            assert_eq!(held.fleet_dispatch_id, first.dispatch_id);

            // A failure during the hold starts it again: past the end of
            // the first hold, nothing is taken yet.
            tasks_away(&a.db, true).await;
            assert!(b.executor.take_over_stale_dispatches().await.is_empty());
            tasks_away(&a.db, false).await;
            let second_hold = Instant::now();
            assert!(b.executor.take_over_stale_dispatches().await.is_empty());
            tokio::time::sleep(Duration::from_millis(700)).await;
            if first_hold.elapsed() > hold && second_hold.elapsed() < hold {
                assert!(
                    b.executor.take_over_stale_dispatches().await.is_empty(),
                    "the failure during the hold did not start it again"
                );
            }

            // After the hold: A stopped, so B takes over its wait.
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(second_hold.elapsed() > hold);
            assert_eq!(
                b.executor.take_over_stale_dispatches().await,
                vec![(event.task_execution_id, Takeover::Waiting)]
            );
            assert_eq!(
                b.coordinator
                    .accept(&b.dal, event.task_execution_id, report(&first, done()))
                    .await,
                Ok(crate::fleet_coordinator::Accepted::Local)
            );
            let after = until_status(&b.dal, &event, "Completed").await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1);
            assert_eq!(after.recovery_attempts, 0);
        }
    }

    // ── CLOACINA-T-1172: the one-time secret keys of the agent ──────────

    mod secret_keys {
        use super::*;
        use cloacina::security::{AgentKeyPool, InMemorySecretResolver};
        use std::collections::{BTreeMap, BTreeSet, HashMap};

        /// Resolves the one secret `db` for any scope that may read it.
        struct OneSecret;

        #[async_trait]
        impl FleetSecretResolverFactory for OneSecret {
            async fn resolver_for(
                &self,
                _tenant: &str,
                _package: &str,
                allowed: &BTreeSet<String>,
            ) -> Option<Arc<dyn cloacina::SecretResolver>> {
                if !allowed.contains("db") {
                    return None;
                }
                let mut fields = BTreeMap::new();
                fields.insert("password".to_string(), "pw-1".to_string());
                Some(Arc::new(InMemorySecretResolver::new(HashMap::from([(
                    "db".to_string(),
                    fields,
                )]))))
            }
        }

        /// [`stack`] whose package declares the secret `db`, with an
        /// executor that resolves it. The task has no retry: a failed
        /// attempt fails the run. The agent's pool is empty.
        async fn secret_stack() -> Stack {
            use cloacina::database::schema::unified::workflow_packages;
            use diesel::prelude::*;

            let base = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let document = serde_json::json!({
                "format_version": 1,
                "declared_secrets": ["db"],
            })
            .to_string();
            let declared: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(base.dal, |conn| {
                    diesel::update(
                        workflow_packages::table
                            .filter(workflow_packages::package_name.eq("full_pkg")),
                    )
                    .set(workflow_packages::metadata_document.eq(Some(document)))
                    .execute(conn)
                });
            assert_eq!(declared.unwrap(), 1);

            let executor = Arc::new(
                FleetExecutor::new(
                    base.dal.clone(),
                    base.dal.clone(),
                    Arc::new(AgentRegistry::new(base.db.clone(), Duration::from_secs(60))),
                    base.coordinator.clone(),
                    cloacina::delivery::WakeHandle::default(),
                    TaskResultHandler::new(
                        base.dal.clone(),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        Arc::new(std::sync::atomic::AtomicU64::new(0)),
                        None,
                    ),
                    base.runtime.clone(),
                )
                .with_secret_resolver_factory(Arc::new(OneSecret)),
            );
            Stack {
                dal: base.dal,
                coordinator: base.coordinator,
                executor,
                db: base.db,
                runtime: base.runtime,
            }
        }

        /// A `Ready` task on attempt 1 whose run binds the secret `db`.
        async fn secret_task(dal: &DAL) -> TaskReadyEvent {
            let mut initial = Context::<serde_json::Value>::new();
            initial
                .insert("__cloacina_secret_refs__", serde_json::json!({"db": "db"}))
                .unwrap();
            let context_id = dal.context().create(&initial).await.unwrap();
            let workflow_id = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "full_wf".into(),
                    workflow_version: "1.0.0".into(),
                    status: "Pending".into(),
                    context_id,
                })
                .await
                .unwrap()
                .id;
            let task_id = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: workflow_id,
                    task_name: TASK.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap()
                .id;
            TaskReadyEvent::new(task_id, workflow_id, TASK.to_string(), 1)
        }

        /// The agent has no key: the task waits with its attempt kept and the
        /// reason `secret_keys`, and the server sends nothing. Before this fix, the
        /// attempt failed (the error said that the pool was empty), and the run
        /// failed too.
        #[tokio::test]
        async fn a_task_whose_agent_has_no_key_waits_with_its_attempt() {
            let stack = secret_stack().await;
            let event = secret_task(&stack.dal).await;

            let dispatched_at = chrono::Utc::now();
            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready", "the task waits; it did not fail");
            assert_eq!(after.attempt, 1, "a wait for a key uses no attempt");
            assert_eq!(after.last_error, None, "a wait is not an error");
            assert_eq!(after.claimed_by, None, "the claim is released");
            assert_eq!(after.started_at, None);
            assert_eq!(
                after.wait_reason.as_deref(),
                Some(TaskWaitReason::SECRET_KEYS)
            );
            assert!(
                after
                    .wait_message
                    .as_deref()
                    .is_some_and(|m| m.contains(AGENT)),
                "{:?}",
                after.wait_message
            );
            assert_first_delay(&after, dispatched_at);
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            assert!(
                stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap()
                    .is_empty(),
                "no work packet is sent without its secrets"
            );
            // The placement is taken back: the agent's slot is free.
            assert!(
                stack
                    .dal
                    .task_execution()
                    .fleet_placements()
                    .await
                    .unwrap()
                    .is_empty()
            );
        }

        /// The agent posts keys through another replica. The next try takes one key,
        /// wraps the secret to it, and the task completes on attempt 1. The key is no
        /// longer in the pool.
        #[tokio::test]
        async fn a_key_posted_through_another_replica_serves_the_next_try() {
            let stack = secret_stack().await;
            let event = secret_task(&stack.dal).await;
            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");
            assert_eq!(row(&stack.dal, &event).await.status, "Ready");

            let mut agent_pool = AgentKeyPool::new();
            let other_replica = AgentRegistry::new(stack.db.clone(), Duration::from_secs(60));
            assert_eq!(
                other_replica
                    .replenish_secret_keys(AGENT, agent_pool.mint(1))
                    .await
                    .unwrap(),
                1
            );

            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            let mut packet = None;
            for _ in 0..400 {
                let open = stack
                    .dal
                    .delivery_outbox()
                    .list_open_for_recipient(&recipient, 10)
                    .await
                    .unwrap();
                if let Some(push) = open.into_iter().next() {
                    packet = Some(serde_json::from_slice::<WorkPacket>(&push.payload).unwrap());
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let packet = packet.expect("the work packet is sent");
            let key_id = packet.secret_key_id.clone().expect("a key is named");
            assert_eq!(packet.wrapped_secrets.len(), 1);
            assert!(!packet.wrapped_secrets[0].ciphertext_b64.contains("pw-1"));
            assert!(
                agent_pool.take(&key_id).is_some(),
                "the secret is wrapped to the agent's key"
            );
            assert_eq!(
                stack.dal.fleet_agent_keys().count(AGENT).await.unwrap(),
                0,
                "the key is used once"
            );

            agent_reports(
                &stack,
                &event,
                0,
                AgentOutcome::Success {
                    context: serde_json::json!({}),
                    removed_keys: Vec::new(),
                },
            )
            .await;
            run.await.unwrap().expect("the dispatch returns a result");
            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Completed");
            assert_eq!(after.attempt, 1);
        }
    }

    // ── CLOACINA-T-1793: the builds of a package cannot be read ──────────

    mod unread_builds {
        use super::*;
        use crate::fleet_poll_dispatcher::FleetPollDispatcher;
        use crate::reactor_assigner::ReactorAssigner;
        use cloacina::cloacina_workflow_plugin::ReactorPackageMetadata;
        use cloacina::fleet::{POLL_JOB_CAPABILITY, REACTOR_JOB_CAPABILITY, ReactorStartPacket};
        use cloacina::reactor::host::{HostedReactorPart, ReactorHost};
        use cloacina::trigger::{PollDispatcher, PollRequest};

        /// The digest of the build for the platform of the agent.
        const OF_THE_AGENT: &str = "digest-of-the-agent";

        /// The server makes its answer before this time. A dispatch that sent a
        /// packet waits longer for the agent.
        const SOON: Duration = Duration::from_secs(5);

        /// Writes a library of the package for the platform of the agents, as the
        /// registry does after a per-target build.
        async fn build_for_the_agents(dal: &DAL) {
            use cloacina::dal::unified::models::NewPackageArtifact;
            use cloacina::database::schema::unified::package_artifacts;
            use cloacina::database::universal_types::{
                UniversalBinary, UniversalTimestamp, UniversalUuid,
            };
            use diesel::prelude::*;

            let row = NewPackageArtifact {
                id: UniversalUuid::new_v4(),
                package_name: "full_pkg".to_string(),
                version: "1.0.0".to_string(),
                tenant_id: None,
                target_triple: host_target_triple(),
                content_hash: OF_THE_AGENT.to_string(),
                compiled_data: UniversalBinary::new(b"a library".to_vec()),
                created_at: UniversalTimestamp::now(),
            };
            let stored: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::insert_into(package_artifacts::table)
                        .values(&row)
                        .execute(conn)
                });
            assert_eq!(stored.unwrap(), 1);
        }

        /// A Rust package with its primary build for a different platform, and
        /// a build for the platform of the agents. The tasks get no retry.
        async fn two_builds() -> Stack {
            let stack = stack(policy(1, RetryCondition::AllErrors)).await;
            rust_build_of(&stack.dal, &compiler_target()).await;
            build_for_the_agents(&stack.dal).await;
            stack
        }

        /// What of the builds the server cannot read.
        #[derive(Clone, Copy, Debug)]
        enum Away {
            /// The full table.
            Builds,
            /// The digests only: the list of the platforms still reads.
            Digests,
        }

        impl Away {
            async fn set(self, stack: &Stack, away: bool) {
                use diesel::RunQueryDsl;
                let sql = match (self, away) {
                    (Self::Builds, true) => "ALTER TABLE package_artifacts RENAME TO away",
                    (Self::Builds, false) => "ALTER TABLE away RENAME TO package_artifacts",
                    (Self::Digests, true) => {
                        "ALTER TABLE package_artifacts RENAME COLUMN content_hash TO away"
                    }
                    (Self::Digests, false) => {
                        "ALTER TABLE package_artifacts RENAME COLUMN away TO content_hash"
                    }
                };
                let conn = stack.db.get_sqlite_connection().await.unwrap();
                conn.interact(move |c| diesel::sql_query(sql).execute(c))
                    .await
                    .unwrap()
                    .unwrap();
            }
        }

        async fn packets(
            stack: &Stack,
            agent: &str,
        ) -> Vec<cloacina::models::delivery_outbox::DeliveryOutbox> {
            stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&format!("agent:{agent}"), 100)
                .await
                .unwrap()
        }

        /// The task waits with its attempt kept and the reason `dispatch_retry`,
        /// and the agent gets nothing. When the builds read again, the agent gets
        /// its own build.
        async fn the_task_waits(away: Away) {
            let stack = two_builds().await;
            let event = waiting_task(&stack.dal).await;
            away.set(&stack, true).await;
            let run = stack.executor.execute(event.clone());
            let in_time = tokio::time::timeout(SOON, run).await;
            away.set(&stack, false).await;
            assert!(packets(&stack, AGENT).await.is_empty(), "{away:?}");
            in_time.expect("no wait for an agent").expect("a result");

            let after = row(&stack.dal, &event).await;
            assert_eq!((after.status.as_str(), after.attempt), ("Ready", 1));
            assert_eq!(
                after.wait_reason.as_deref(),
                Some(TaskWaitReason::DISPATCH_RETRY),
                "{away:?}: {:?}",
                after.wait_message
            );
            assert_eq!(after.claimed_by, None);
            let placed = stack.dal.task_execution().fleet_placements().await;
            assert!(placed.unwrap().is_empty(), "the agent has its room back");

            let executor = stack.executor.clone();
            let again = event.clone();
            let run = tokio::spawn(async move { executor.execute(again).await });
            let success = AgentOutcome::Success {
                context: serde_json::json!({}),
                removed_keys: Vec::new(),
            };
            let (_, packet) = agent_reports_on_attempt(&stack, &event, 0, success, None, 1).await;
            run.await.unwrap().expect("the dispatch returns a result");
            assert_eq!(packet.artifact.digest, OF_THE_AGENT);
            assert_eq!(row(&stack.dal, &event).await.status, "Completed");
        }

        #[tokio::test]
        async fn a_task_waits_when_the_platforms_cannot_be_read() {
            the_task_waits(Away::Builds).await;
        }

        #[tokio::test]
        async fn a_task_waits_when_the_build_for_its_agent_cannot_be_read() {
            the_task_waits(Away::Digests).await;
        }

        /// An agent of the tenant `public` with one capability.
        async fn agent_with(stack: &Stack, id: &str, capability: &str) -> Arc<AgentRegistry> {
            let registry = Arc::new(AgentRegistry::new(
                stack.db.clone(),
                Duration::from_secs(60),
            ));
            registry
                .register(
                    FleetAgentRegistration {
                        agent_id: id.to_string(),
                        target_triple: host_target_triple(),
                        capabilities: vec![capability.to_string()],
                        max_concurrency: 1,
                        cpu_millis: None,
                        memory_bytes: None,
                        agent_version: None,
                        protocol_version: None,
                        plugin_interface_version: Some(cloacina::fleet::PLUGIN_INTERFACE_VERSION),
                    },
                    Vec::new(),
                    &cloacina::security::ownership::Principal {
                        key_id: uuid::Uuid::new_v4(),
                        tenant_id: Some("public".to_string()),
                        is_admin: false,
                    },
                )
                .await
                .unwrap()
                .expect("a new agent id is free");
            registry
        }

        /// The poll says that the server could not read the builds. It does not
        /// blame the agents, and no agent gets a build of a different platform.
        #[tokio::test]
        async fn a_poll_names_the_failed_read_and_sends_nothing() {
            let stack = two_builds().await;
            let registry = agent_with(&stack, "poller", POLL_JOB_CAPABILITY).await;
            let dispatcher = FleetPollDispatcher::new(
                stack.dal.clone(),
                stack.dal.clone(),
                registry,
                stack.coordinator.clone(),
                cloacina::delivery::WakeHandle::default(),
                Duration::from_secs(30),
            );
            let request = PollRequest {
                tenant_id: "public".into(),
                package_name: "full_pkg".into(),
                package_version: "1.0.0".into(),
                trigger_name: "watch".into(),
                workflow_name: "full_wf".into(),
                poll_timeout: None,
            };
            for away in [Away::Builds, Away::Digests] {
                away.set(&stack, true).await;
                let answer = tokio::time::timeout(SOON, dispatcher.poll(&request)).await;
                away.set(&stack, false).await;
                assert!(packets(&stack, "poller").await.is_empty(), "{away:?}");
                let missed = answer
                    .expect("no wait for an agent")
                    .unwrap_err()
                    .to_string();
                assert!(missed.contains("could not be read"), "{away:?}: {missed}");
            }
        }

        struct OneSchema(DAL);

        #[async_trait]
        impl cloacina::computation_graph::scheduler::TenantDals for OneSchema {
            async fn dal_for(&self, _tenant: &str) -> Result<DAL, String> {
                Ok(self.0.clone())
            }
        }

        fn reactor_part() -> HostedReactorPart {
            HostedReactorPart {
                reactor_name: "rx".into(),
                package_name: "full_pkg".into(),
                package_version: "1.0.0".into(),
                reactor: Some(ReactorPackageMetadata {
                    name: "rx".into(),
                    package_name: "full_pkg".into(),
                    reaction_mode: "when_any".into(),
                    accumulators: Vec::new(),
                    criteria_accumulators: Vec::new(),
                    member: None,
                }),
                graph: None,
                accumulator_overrides: Vec::new(),
                entry_module: None,
            }
        }

        /// The reactor gets no owner while the server cannot read the build for
        /// the agent. The next tick after the read works starts it.
        #[tokio::test]
        async fn a_reactor_start_waits_for_the_build_of_its_agent() {
            let stack = two_builds().await;
            let registry = agent_with(&stack, "reactors", REACTOR_JOB_CAPABILITY).await;
            let assigner = ReactorAssigner::new(
                stack.dal.clone(),
                Arc::new(OneSchema(stack.dal.clone())),
                registry,
                cloacina::delivery::WakeHandle::new(),
            );
            Away::Digests.set(&stack, true).await;
            assigner.assign("public", reactor_part()).await.unwrap();
            let placed = assigner.tick().await;
            Away::Digests.set(&stack, false).await;
            assert!(packets(&stack, "reactors").await.is_empty());
            assert_eq!(placed, 0);

            assert_eq!(assigner.tick().await, 1);
            let sent = packets(&stack, "reactors").await;
            let start: ReactorStartPacket = serde_json::from_slice(&sent[0].payload).unwrap();
            assert_eq!(start.packages[0].artifact.digest, OF_THE_AGENT);
        }

        /// CLOACINA-T-1795: a package with only its primary build, for a
        /// different platform. The agent does not get the reactor. It gets it
        /// when the package has a build for its platform.
        #[tokio::test]
        async fn a_reactor_waits_for_a_build_for_the_platform_of_its_agent() {
            let stack = stack(policy(1, RetryCondition::AllErrors)).await;
            rust_build_of(&stack.dal, &compiler_target()).await;
            let registry = agent_with(&stack, "reactors", REACTOR_JOB_CAPABILITY).await;
            let assigner = ReactorAssigner::new(
                stack.dal.clone(),
                Arc::new(OneSchema(stack.dal.clone())),
                registry,
                cloacina::delivery::WakeHandle::new(),
            );
            assigner.assign("public", reactor_part()).await.unwrap();
            assert_eq!(assigner.tick().await, 0);
            assert!(packets(&stack, "reactors").await.is_empty());
            let mut listed = assigner.reactors().await.unwrap();
            assigner.explain_waits(&mut listed).await;
            let why = listed[0].wait_reason.as_ref().expect("a reason");
            assert_eq!(why.code, TaskWaitReason::PLATFORM, "{}", why.message);
            assert!(why.message.contains(&compiler_target()), "{}", why.message);

            build_for_the_agents(&stack.dal).await;
            assert_eq!(assigner.tick().await, 1);
            let sent = packets(&stack, "reactors").await;
            let start: ReactorStartPacket = serde_json::from_slice(&sent[0].payload).unwrap();
            assert_eq!(start.packages[0].artifact.digest, OF_THE_AGENT);
        }
    }

    // ── CLOACINA-T-1440: the exits of a dispatch before the packet ───────
    //
    // Each exit of `execute` before the enqueue sends no work packet and
    // releases the claim of the executor.

    mod early_exits {
        use super::*;

        /// A `Ready` task on attempt 1 named `task_name`, with the
        /// initial context `context` when it is `Some`.
        async fn task_named(
            dal: &DAL,
            task_name: &str,
            context: Option<Context<serde_json::Value>>,
        ) -> TaskReadyEvent {
            let context_id = match context {
                Some(context) => dal.context().create(&context).await.unwrap(),
                None => None,
            };
            let workflow_id = dal
                .workflow_execution()
                .create(NewWorkflowExecution {
                    workflow_name: "full_wf".into(),
                    workflow_version: "1.0.0".into(),
                    status: "Pending".into(),
                    context_id,
                })
                .await
                .unwrap()
                .id;
            let task_id = dal
                .task_execution()
                .create(NewTaskExecution {
                    workflow_execution_id: workflow_id,
                    task_name: task_name.into(),
                    status: "Ready".into(),
                    attempt: 1,
                    max_attempts: 1,
                    trigger_rules: r#"{"type":"Always"}"#.into(),
                    task_configuration: "{}".into(),
                })
                .await
                .unwrap()
                .id;
            TaskReadyEvent::new(task_id, workflow_id, task_name.to_string(), 1)
        }

        async fn packets_sent(stack: &Stack) -> usize {
            let recipient = format!("{}{}", AGENT_RECIPIENT_PREFIX, AGENT);
            stack
                .dal
                .delivery_outbox()
                .list_open_for_recipient(&recipient, 10)
                .await
                .unwrap()
                .len()
        }

        /// The executor skips a task that another runner claimed. The claim
        /// stays with that runner, and the executor sends nothing.
        #[tokio::test]
        async fn a_task_claimed_by_another_runner_is_not_sent() {
            use cloacina::dal::unified::task_execution::RunnerClaimResult;
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event = waiting_task(&stack.dal).await;
            let other_runner = UniversalUuid::new_v4();
            assert!(matches!(
                stack
                    .dal
                    .task_execution()
                    .claim_for_runner(event.task_execution_id, other_runner)
                    .await
                    .unwrap(),
                RunnerClaimResult::Claimed
            ));

            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready");
            assert_eq!(after.attempt, 1);
            assert_eq!(after.claimed_by, Some(other_runner));
            assert_eq!(after.started_at, None);
            assert_eq!(packets_sent(&stack).await, 0);
        }

        /// A task that no loaded task names fails its attempt with the
        /// default retry policy. The attempt counts, and the task is
        /// `Ready` for its retry. The executor sends nothing and releases
        /// the claim.
        async fn assert_attempt_failed_with_a_retry(stack: &Stack, event: &TaskReadyEvent) {
            let after = row(&stack.dal, event).await;
            assert_eq!(after.status, "Ready");
            assert_eq!(after.attempt, 2, "the failed attempt counts");
            assert!(after.retry_at.is_some(), "the retry has a time");
            assert_eq!(after.started_at, None);
            assert_eq!(after.wait_reason, None, "a failure is not a wait");
            assert_eq!(after.claimed_by, None, "the claim is released");
            assert_eq!(packets_sent(stack).await, 0);
        }

        /// A task name that does not parse fails its attempt.
        #[tokio::test]
        async fn a_task_name_that_does_not_parse_fails_the_attempt() {
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event = task_named(&stack.dal, "not a namespace", None).await;

            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");

            assert_attempt_failed_with_a_retry(&stack, &event).await;
        }

        /// A task of a package with no built artifact fails its attempt.
        #[tokio::test]
        async fn a_task_of_a_package_with_no_artifact_fails_the_attempt() {
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event =
                task_named(&stack.dal, "public::missing_pkg::full_wf::long_task", None).await;

            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");

            assert_attempt_failed_with_a_retry(&stack, &event).await;
        }

        /// A task of a tenant with no agent waits with its attempt kept and
        /// a recorded reason. The executor sends nothing, and no placement
        /// stays.
        #[tokio::test]
        async fn a_task_with_no_eligible_agent_waits_with_its_attempt() {
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event = task_named(&stack.dal, "other::full_pkg::full_wf::long_task", None).await;

            let dispatched_at = chrono::Utc::now();
            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready", "the task waits; it did not fail");
            assert_eq!(after.attempt, 1, "a wait uses no attempt");
            assert_eq!(after.last_error, None, "a wait is not an error");
            assert!(after.wait_reason.is_some(), "the task row records why");
            assert_ne!(
                after.wait_reason.as_deref(),
                Some(TaskWaitReason::PLUGIN_INTERFACE)
            );
            assert_first_delay(&after, dispatched_at);
            assert_eq!(after.claimed_by, None, "the claim is released");
            assert_eq!(packets_sent(&stack).await, 0);
            assert!(
                stack
                    .dal
                    .task_execution()
                    .fleet_placements()
                    .await
                    .unwrap()
                    .is_empty()
            );
        }

        /// The interface state of the stored build of `full_pkg`.
        async fn set_interface(dal: &DAL, built_for: u32, checked_for: Option<u32>) {
            use cloacina::database::schema::unified::workflow_packages;
            use diesel::prelude::*;
            let set: Result<usize, diesel::result::Error> =
                cloacina::interact_on_backend!(dal, |conn| {
                    diesel::update(
                        workflow_packages::table
                            .filter(workflow_packages::package_name.eq("full_pkg")),
                    )
                    .set((
                        workflow_packages::plugin_interface_version.eq(Some(built_for as i32)),
                        workflow_packages::interface_checked_for.eq(checked_for.map(|v| v as i32)),
                    ))
                    .execute(conn)
                });
            assert_eq!(set.unwrap(), 1);
        }

        /// CLOACINA-T-1774: after an upgrade, only new agents are live and the
        /// compiler has not built the package again. The task waits with its
        /// attempt, and it runs after the build.
        #[tokio::test]
        async fn a_task_waits_for_the_new_build_of_its_package_and_then_runs() {
            let server = cloacina::fleet::PLUGIN_INTERFACE_VERSION;
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let event = waiting_task(&stack.dal).await;
            set_interface(&stack.dal, server - 1, Some(server - 1)).await;

            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");
            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Ready", "the task waits; it did not fail");
            assert_eq!(after.attempt, 1, "a wait uses no attempt");
            assert_eq!(after.last_error, None, "a wait is not an error");
            assert_eq!(
                after.wait_reason.as_deref(),
                Some(TaskWaitReason::PLUGIN_INTERFACE)
            );
            assert_eq!(packets_sent(&stack).await, 0);

            // The compiler built it again, in place.
            set_interface(&stack.dal, server, Some(server)).await;
            let executor = stack.executor.clone();
            let dispatched = event.clone();
            let run = tokio::spawn(async move { executor.execute(dispatched).await });
            agent_reports_on_attempt(
                &stack,
                &event,
                0,
                AgentOutcome::Success {
                    context: serde_json::json!({}),
                    removed_keys: Vec::new(),
                },
                None,
                1,
            )
            .await;
            run.await.unwrap().expect("the dispatch returns a result");
            assert_eq!(row(&stack.dal, &event).await.status, "Completed");
        }

        /// CLOACINA-T-1085: the compiler checked the package and it still has
        /// the old interface. No build comes, so the task fails at once.
        #[tokio::test]
        async fn a_task_fails_when_the_compiler_could_not_build_its_package_again() {
            let server = cloacina::fleet::PLUGIN_INTERFACE_VERSION;
            let stack = stack(RetryPolicy::builder().max_attempts(3).build()).await;
            let event = waiting_task(&stack.dal).await;
            set_interface(&stack.dal, server - 1, Some(server)).await;

            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");
            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Failed", "no retry can help");
            let error = after.last_error.expect("the task has an error");
            assert!(error.contains("publish the package again"), "{error}");
        }

        /// A run that binds a secret that the package does not declare
        /// fails the attempt. The executor sends nothing, and no placement
        /// stays.
        #[tokio::test]
        async fn a_secret_outside_the_grant_fails_the_attempt() {
            let stack = stack(RetryPolicy::builder().max_attempts(1).build()).await;
            let mut initial = Context::<serde_json::Value>::new();
            initial
                .insert("__cloacina_secret_refs__", serde_json::json!({"db": "db"}))
                .unwrap();
            let event = task_named(&stack.dal, TASK, Some(initial)).await;

            stack
                .executor
                .execute(event.clone())
                .await
                .expect("the dispatch returns");

            let after = row(&stack.dal, &event).await;
            assert_eq!(after.status, "Failed");
            assert!(
                after
                    .last_error
                    .as_deref()
                    .is_some_and(|e| e.contains("secret not granted")),
                "{:?}",
                after.last_error
            );
            assert_eq!(after.claimed_by, None, "the claim is released");
            assert_eq!(packets_sent(&stack).await, 0);
        }
    }
}

// Agent selection / tenant isolation tests (CLOACINA-T-0817) moved to
// `crate::agent_registry` alongside `select_fleet_agent` (CLOACINA-T-0916).
