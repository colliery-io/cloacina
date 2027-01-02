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

//! The autoscale step on a real database (CLOACINA-T-1444): the writes of
//! each decision of [`crate::autoscaler::step::run`]. The pure decision has
//! its own tests in `autoscaler`. These tests need Postgres, like the other
//! router tests. Each test uses a new pool of the tenant `public`, so the
//! rows of other tests do not change its result.

use super::*;

use std::collections::HashSet;
use std::time::Duration;

use cloacina::dal::DAL;
use cloacina::database::universal_types::{UniversalTimestamp, UniversalUuid};
use cloacina::models::task_execution::NewTaskExecution;
use cloacina::models::workflow_execution::NewWorkflowExecution;
use cloacina_api_types::{DEFAULT_AGENT_POOL, TaskWaitReason};
use cloacina_service_dal::FleetAgent;

use crate::autoscaler::step::{StepInputs, run};
use crate::autoscaler::{ScaleConfig, SpareTimers};
use crate::fleet_poll_dispatcher::PollFloor;
use cloacina_service_dal::ServiceDal;

const TENANT: &str = "public";

fn unique_pool(prefix: &str) -> String {
    format!(
        "{prefix}{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

/// A config with no wait: the idle time and the cooldown are over at once.
fn no_wait() -> ScaleConfig {
    ScaleConfig {
        cooldown: Duration::ZERO,
        idle: Duration::ZERO,
        floor: 0,
        interval: Duration::from_secs(30),
    }
}

/// A live agent of `pool` of the tenant, with `in_flight` tasks.
fn live_agent(id: &str, pool: &str, slots: u32, in_flight: u32) -> FleetAgent {
    FleetAgent {
        agent_id: id.to_string(),
        tenant_id: Some(TENANT.to_string()),
        target_triple: "aarch64-apple-darwin".to_string(),
        capabilities: if pool == DEFAULT_AGENT_POOL {
            vec![]
        } else {
            vec![format!("pool:{pool}")]
        },
        max_concurrency: slots,
        in_flight,
        available_capacity: slots.saturating_sub(in_flight),
        registered_at: UniversalTimestamp::now(),
        last_heartbeat_at: UniversalTimestamp::now(),
        owner_key_id: None,
        cpu_millis: None,
        memory_bytes: None,
        agent_version: None,
        protocol_version: None,
        plugin_interface_version: None,
    }
}

/// Runs one autoscale step with `live` as the roster.
async fn step(
    state: &AppState,
    live: &[FleetAgent],
    poll_tenants: &HashSet<String>,
    cfg: &ScaleConfig,
    spare: &SpareTimers,
) {
    let floor = PollFloor {
        polls: poll_tenants.clone(),
        ..Default::default()
    };
    step_with_floor(state, live, &floor, cfg, spare).await;
}

/// Runs one autoscale step with `live` as the roster, and this poll floor.
async fn step_with_floor(
    state: &AppState,
    live: &[FleetAgent],
    poll_floor: &PollFloor,
    cfg: &ScaleConfig,
    spare: &SpareTimers,
) {
    run(StepInputs {
        admin: &state.database,
        tenants: &state.tenant_databases,
        live,
        poll_floor,
        default_max_agents: state.default_max_agents,
        cfg,
        spare,
        limit: &crate::autoscaler::limit::StepLimit::default(),
    })
    .await;
}

async fn sql(state: &AppState, statement: String) {
    let conn = state
        .database
        .get_postgres_connection()
        .await
        .expect("a connection");
    conn.interact(move |conn| {
        use diesel::RunQueryDsl;
        diesel::sql_query(statement).execute(conn)
    })
    .await
    .expect("interact")
    .expect("the statement");
}

/// Stores the pool with these settings.
async fn store_pool(state: &AppState, pool: &str, settings: serde_json::Value) {
    DAL::new(state.database.clone())
        .agent_pools()
        .set(TENANT, pool, &settings.to_string())
        .await
        .expect("store the pool");
}

/// Makes `count` waiting tasks of `pool` (`None`: no pool, thus `default`).
/// Each task waits an hour before a dispatch, so the runner of the tests
/// does not take it. The autoscaler still counts it as waiting work.
async fn waiting_tasks(
    state: &AppState,
    pool: Option<&str>,
    count: usize,
) -> (UniversalUuid, Vec<UniversalUuid>) {
    let dal = DAL::new(state.database.clone());
    let wf = dal
        .workflow_execution()
        .create(NewWorkflowExecution {
            workflow_name: format!("t1444_{}", uuid::Uuid::new_v4().simple()),
            workflow_version: "1.0".into(),
            status: "Running".into(),
            context_id: None,
        })
        .await
        .expect("workflow execution")
        .id;
    let mut ids = Vec::new();
    for i in 0..count {
        let id = dal
            .task_execution()
            .create(NewTaskExecution {
                workflow_execution_id: wf,
                task_name: format!("public::embedded::t1444::task_{i}"),
                status: "Ready".into(),
                attempt: 1,
                max_attempts: 1,
                trigger_rules: r#"{"type":"Always"}"#.into(),
                task_configuration: "{}".into(),
            })
            .await
            .expect("task execution")
            .id;
        ids.push(id);
    }
    let pool = match pool {
        Some(p) => format!("'{p}'"),
        None => "NULL".to_string(),
    };
    sql(
        state,
        format!(
            "UPDATE task_executions SET pool = {pool}, retry_at = now() + interval '1 hour' \
             WHERE workflow_execution_id = '{}'",
            wf.0
        ),
    )
    .await;
    (wf, ids)
}

async fn remove_tasks(state: &AppState, wf: UniversalUuid) {
    sql(
        state,
        format!(
            "DELETE FROM task_executions WHERE workflow_execution_id = '{}'",
            wf.0
        ),
    )
    .await;
    sql(
        state,
        format!("DELETE FROM workflow_executions WHERE id = '{}'", wf.0),
    )
    .await;
}

async fn remove_pool(state: &AppState, pool: &str) {
    let dal = DAL::new(state.database.clone());
    let _ = dal.agent_pools().delete(TENANT, pool).await;
    let _ = dal.agent_pool_scale().delete_pool(TENANT, pool).await;
}

/// The stored scale row of the pool.
async fn scale_row(
    state: &AppState,
    pool: &str,
) -> Option<cloacina_service_dal::agent_pool_scale::PoolScaleState> {
    DAL::new(state.database.clone())
        .agent_pool_scale()
        .list_all()
        .await
        .expect("read the scale rows")
        .into_iter()
        .find(|s| s.tenant_id == TENANT && s.pool == pool)
}

async fn wait_code(state: &AppState, task: UniversalUuid) -> Option<String> {
    DAL::new(state.database.clone())
        .task_execution()
        .get_by_id(task)
        .await
        .expect("read the task")
        .wait_reason
}

/// Scale up: a pool with waiting work and no agent gets the agents that the
/// work needs. Nothing holds the work back, so the tasks get no held-back
/// reason. The pool is busy, so the step writes no idle time.
#[tokio::test]
#[serial]
async fn waiting_work_scales_a_pool_up() {
    let state = test_state().await;
    let pool = unique_pool("t1444up");
    store_pool(
        &state,
        &pool,
        serde_json::json!({"min_agents": 0, "max_agents": 3, "max_concurrency": 1}),
    )
    .await;
    let (wf, tasks) = waiting_tasks(&state, Some(&pool), 2).await;

    step(
        &state,
        &[],
        &HashSet::new(),
        &no_wait(),
        &SpareTimers::default(),
    )
    .await;
    let row = scale_row(&state, &pool).await;
    let first = wait_code(&state, tasks[0]).await;

    remove_tasks(&state, wf).await;
    remove_pool(&state, &pool).await;

    let row = row.expect("a scale row");
    assert_eq!(row.desired_count, Some(2), "one agent for each task");
    assert_eq!(row.idle_since, None);
    assert_eq!(first, None);
}

/// Limits: the max of a pool holds a scale-up back. The count goes to the
/// max, and the waiting tasks get `pool_at_max`. When the test raises the
/// max, the next step clears the reason and scales up again.
#[tokio::test]
#[serial]
async fn the_max_of_a_pool_holds_a_scale_up_back_and_names_it() {
    let state = test_state().await;
    let pool = unique_pool("t1444max");
    store_pool(
        &state,
        &pool,
        serde_json::json!({"min_agents": 0, "max_agents": 1, "max_concurrency": 1}),
    )
    .await;
    let (wf, tasks) = waiting_tasks(&state, Some(&pool), 3).await;
    let cfg = no_wait();

    step(&state, &[], &HashSet::new(), &cfg, &SpareTimers::default()).await;
    let at_max = scale_row(&state, &pool).await.and_then(|r| r.desired_count);
    let held = wait_code(&state, tasks[0]).await;

    store_pool(
        &state,
        &pool,
        serde_json::json!({"min_agents": 0, "max_agents": 5, "max_concurrency": 1}),
    )
    .await;
    step(&state, &[], &HashSet::new(), &cfg, &SpareTimers::default()).await;
    let raised = scale_row(&state, &pool).await.and_then(|r| r.desired_count);
    let cleared = wait_code(&state, tasks[0]).await;

    remove_tasks(&state, wf).await;
    remove_pool(&state, &pool).await;

    assert_eq!(at_max, Some(1));
    assert_eq!(held.as_deref(), Some(TaskWaitReason::POOL_AT_MAX));
    assert_eq!(raised, Some(3));
    assert_eq!(cleared, None);
}

/// Limits of `default`: the agent limit of the tenant caps the pool, and the
/// waiting tasks get `tenant_agent_limit`. The poll floor holds also over a
/// limit below it.
#[tokio::test]
#[serial]
async fn the_tenant_limit_caps_default_and_the_poll_floor_holds_over_it() {
    let state = test_state().await;
    let dal = DAL::new(state.database.clone());
    let old_limit = dal.agent_limits().get_tenant_limit(TENANT).await.unwrap();
    let old_desired = dal.agent_desired().get_desired(TENANT).await.unwrap();
    dal.agent_limits()
        .set_tenant_limit(TENANT, 1)
        .await
        .unwrap();
    dal.agent_desired().set_desired(TENANT, 0).await.unwrap();
    // Four slots on each agent of `default`: nine tasks need three agents.
    let (wf, tasks) = waiting_tasks(&state, None, 9).await;
    let cfg = no_wait();

    step(&state, &[], &HashSet::new(), &cfg, &SpareTimers::default()).await;
    let capped = dal.agent_desired().get_desired(TENANT).await.unwrap();
    let held = wait_code(&state, tasks[0]).await;
    remove_tasks(&state, wf).await;

    dal.agent_limits()
        .set_tenant_limit(TENANT, 0)
        .await
        .unwrap();
    dal.agent_desired().set_desired(TENANT, 0).await.unwrap();
    let polls: HashSet<String> = [TENANT.to_string()].into();
    step(&state, &[], &polls, &cfg, &SpareTimers::default()).await;
    let floored = dal.agent_desired().get_desired(TENANT).await.unwrap();

    match old_limit {
        Some(l) => dal
            .agent_limits()
            .set_tenant_limit(TENANT, l)
            .await
            .unwrap(),
        None => {
            dal.agent_limits().clear_tenant_limit(TENANT).await.unwrap();
        }
    }
    dal.agent_desired()
        .set_desired(TENANT, old_desired)
        .await
        .unwrap();
    let _ = dal
        .agent_pool_scale()
        .delete_pool(TENANT, DEFAULT_AGENT_POOL)
        .await;

    assert_eq!(capped, 1);
    assert_eq!(held.as_deref(), Some(TaskWaitReason::TENANT_AGENT_LIMIT));
    assert_eq!(floored, 1, "the poll floor holds over a limit of 0");
}

/// CLOACINA-T-1795: a reactor waits because the live agent of the tenant is of
/// the wrong platform. The agent does not count as the floor, so the pool gets
/// one more, up to the limit and not more than one. When an agent owns the
/// reactor, the idle agent goes and the owner stays, also when the owner sent no
/// heartbeat since.
#[tokio::test]
#[serial]
async fn an_agent_of_the_wrong_platform_is_not_the_floor() {
    let state = test_state().await;
    let dal = DAL::new(state.database.clone());
    // A tenant of its own: the waiting tasks of `public` also need agents.
    let cleanup = super::role_cleanup::Cleanup::new();
    let name = format!("t1795_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let tenant = cleanup.tenant(&name);
    let token = create_test_api_key(&state).await;
    let created = super::tenant_removal::create(&state, &token, &tenant).await;
    assert_eq!(created, StatusCode::CREATED);
    let cfg = no_wait();
    let mut wrong = live_agent("t1795-wrong", DEFAULT_AGENT_POOL, 2, 0);
    let mut owner = live_agent("t1795-owner", DEFAULT_AGENT_POOL, 2, 0);
    for agent in [&mut wrong, &mut owner] {
        agent.tenant_id = Some(tenant.clone());
    }
    owner.registered_at.0 = wrong.registered_at.0 + chrono::Duration::seconds(60);
    let waits = PollFloor {
        polls: [tenant.clone()].into(),
        wrong_platform: [tenant.clone()].into(),
        ..Default::default()
    };
    let owned = PollFloor {
        polls: [tenant.clone()].into(),
        busy_agents: [owner.agent_id.clone()].into(),
        ..Default::default()
    };

    let mut counts = Vec::new();
    for limit in [1, 5] {
        let limits = dal.agent_limits();
        limits.set_tenant_limit(&tenant, limit).await.unwrap();
        dal.agent_desired().set_desired(&tenant, 1).await.unwrap();
        let live = [wrong.clone(), owner.clone()];
        // The second step has two agents of the wrong platform.
        for live in [&live[..1], &live[..]] {
            step_with_floor(&state, live, &waits, &cfg, &SpareTimers::default()).await;
            counts.push(dal.agent_desired().get_desired(&tenant).await.unwrap());
        }
    }
    sql(
        &state,
        format!(
            "UPDATE agent_pool_scale SET idle_since = now() - interval '1 hour' \
             WHERE tenant_id = '{tenant}' AND pool = '{DEFAULT_AGENT_POOL}'"
        ),
    )
    .await;
    let live = [wrong.clone(), owner.clone()];
    step_with_floor(&state, &live, &owned, &cfg, &SpareTimers::default()).await;
    let after = dal.agent_desired().get_desired(&tenant).await.unwrap();
    let plan = crate::autoscaler::removal::pool_agents(&tenant, DEFAULT_AGENT_POOL);

    dal.agent_limits()
        .clear_tenant_limit(&tenant)
        .await
        .unwrap();
    let _ = dal
        .agent_pool_scale()
        .delete_pool(&tenant, DEFAULT_AGENT_POOL)
        .await;

    assert_eq!(counts, [1, 1, 2, 2], "one more, and only under the limit");
    assert_eq!(after, 1, "the idle agent goes");
    let plan = plan.expect("the agents of the pool");
    assert_eq!(plan.first_idle().unwrap().agent_id, wrong.agent_id);
    assert_eq!(plan.busy.len(), 1);
}

/// CLOACINA-T-1795: the poll floor finds the tenant whose reactor waits for a
/// platform. A failed read of the builds leaves the tenant alone.
#[tokio::test]
#[serial]
async fn the_poll_floor_names_a_tenant_with_agents_of_the_wrong_platform() {
    use crate::reactor_assigner::{PackageBuilds, ReactorAssigner};
    use cloacina::reactor::host::{HostedReactorPart, ReactorHost};
    use cloacina_server_fleet::package_needs::PackageNeeds;

    /// A build for `arm` only, or a failed read.
    struct Builds(std::sync::Mutex<Result<(), String>>);

    #[async_trait::async_trait]
    impl PackageBuilds for Builds {
        async fn build_for(
            &self,
            _: Option<&str>,
            _: &str,
            _: &str,
        ) -> Result<(cloacina_fleet_protocol::ArtifactRef, String), String> {
            Err("no agent gets a start here".to_string())
        }

        async fn needs_of(&self, _: Option<&str>, _: &str) -> Result<Option<PackageNeeds>, String> {
            self.0.lock().unwrap().clone()?;
            Ok(Some(PackageNeeds {
                interfaces: Vec::new(),
                platforms: Some(vec!["arm".to_string()]),
            }))
        }
    }

    let state = test_state().await;
    let tenant = format!("t1795_{}", uuid::Uuid::new_v4().simple());
    let builds = Arc::new(Builds(std::sync::Mutex::new(Ok(()))));
    let assigner = ReactorAssigner::with_builds(
        DAL::new(state.database.clone()),
        builds.clone(),
        state.agent_registry.clone(),
        cloacina::delivery::WakeHandle::new(),
    );
    let part = HostedReactorPart {
        reactor_name: "rx".into(),
        package_name: "pkg".into(),
        package_version: "1.0.0".into(),
        reactor: Some(cloacina::cloacina_workflow_plugin::ReactorPackageMetadata {
            name: "rx".into(),
            package_name: "pkg".into(),
            reaction_mode: "when_any".into(),
            accumulators: Vec::new(),
            criteria_accumulators: Vec::new(),
            member: None,
        }),
        graph: None,
        accumulator_overrides: Vec::new(),
        entry_module: None,
    };
    assigner.assign(&tenant, part).await.expect("assign");
    let limit = crate::autoscaler::limit::StepLimit::default();
    let read = async || {
        let floor = crate::fleet_poll_dispatcher::read_poll_floor(
            &state.database,
            &state.tenant_databases,
            &state.agent_registry,
            Some(&assigner),
            &limit,
        );
        let floor = floor.await.expect("the poll floor");
        assert!(floor.polls.contains(&tenant));
        (
            floor.wrong_platform.contains(&tenant),
            floor.unread.contains(&tenant),
        )
    };
    let with_no_agent = read().await;
    let agent = format!("t1795-{}", uuid::Uuid::new_v4().simple());
    state
        .agent_registry
        .register(
            cloacina_service_dal::FleetAgentRegistration {
                agent_id: agent.clone(),
                target_triple: "x86".into(),
                capabilities: vec![cloacina::fleet::REACTOR_JOB_CAPABILITY.into()],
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
                tenant_id: Some(tenant.clone()),
                is_admin: false,
            },
        )
        .await
        .expect("register")
        .expect("a free id");
    let with_the_wrong_agent = read().await;
    *builds.0.lock().unwrap() = Err("the database is away".to_string());
    let with_a_failed_read = read().await;
    for table in ["fleet_agents", "reactor_assignments"] {
        sql(
            &state,
            format!("DELETE FROM {table} WHERE tenant_id = '{tenant}'"),
        )
        .await;
    }

    assert_eq!(with_no_agent, (false, false));
    assert_eq!(with_the_wrong_agent, (true, false));
    assert_eq!(with_a_failed_read, (false, true));
}

/// Registers an agent that runs polls on `platform`.
async fn poll_agent(state: &AppState, tenant: &str, id: &str, platform: &str) {
    state
        .agent_registry
        .register(
            cloacina_service_dal::FleetAgentRegistration {
                agent_id: id.to_string(),
                target_triple: platform.to_string(),
                capabilities: vec![cloacina::fleet::POLL_JOB_CAPABILITY.into()],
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
                tenant_id: Some(tenant.to_string()),
                is_admin: false,
            },
        )
        .await
        .expect("register")
        .expect("a free id");
}

/// Reads the poll floor, runs one autoscale step with the live agents, and
/// gives the count of `default`.
async fn count_after_a_tick(state: &AppState, tenant: &str) -> u32 {
    let floor = crate::fleet_poll_dispatcher::read_poll_floor(
        &state.database,
        &state.tenant_databases,
        &state.agent_registry,
        None,
        &crate::autoscaler::limit::StepLimit::default(),
    )
    .await
    .expect("the poll floor");
    assert!(floor.polls.contains(tenant));
    let live = state.agent_registry.live_agents().await.expect("roster");
    step_with_floor(state, &live, &floor, &no_wait(), &SpareTimers::default()).await;
    let counts = DAL::new(state.database.clone());
    counts.agent_desired().get_desired(tenant).await.unwrap()
}

/// CLOACINA-T-1878: a tenant has only a poll trigger, and its one agent is of a
/// platform with no build of the package. The agent does not count as the floor,
/// so the pool gets one more, up to the limit. When an agent can run the poll,
/// the other agent goes, also when it registered first.
#[tokio::test]
#[serial]
async fn an_agent_that_cannot_run_the_polls_is_not_the_floor() {
    let state = test_state().await;
    let dal = DAL::new(state.database.clone());
    let cleanup = super::role_cleanup::Cleanup::new();
    let name = format!("t1878_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let tenant = cleanup.tenant(&name);
    let token = create_test_api_key(&state).await;
    let created = super::tenant_removal::create(&state, &token, &tenant).await;
    assert_eq!(created, StatusCode::CREATED);
    let document = serde_json::json!({
        "language": "rust",
        "target_triple": "arm",
        "triggers": [
            {"name": "watch", "package_name": "polls", "poll_interval": "5s"},
            {"name": "nightly", "package_name": "polls", "poll_interval": "",
             "cron_expression": "0 0 * * *"},
        ],
    });
    let registry = uuid::Uuid::new_v4();
    sql(
        &state,
        format!("INSERT INTO \"{tenant}\".workflow_registry (id, data) VALUES ('{registry}', '')"),
    )
    .await;
    sql(
        &state,
        format!(
            "INSERT INTO \"{tenant}\".workflow_packages \
                 (id, registry_id, package_name, version, metadata, storage_type, \
                  content_hash, superseded, compiled_data, build_status, metadata_document) \
             VALUES (gen_random_uuid(), '{registry}', 'polls', '1.0.0', '{{}}', 'database', \
                     'digest', false, 'a library', 'success', '{document}')"
        ),
    )
    .await;
    let of_tenant = state
        .tenant_databases
        .resolve(&tenant, &state.database)
        .await
        .expect("the database of the tenant");
    DAL::new(of_tenant)
        .schedule()
        .upsert_trigger(cloacina::models::schedule::NewSchedule::trigger(
            "watch",
            "wf",
            Duration::from_secs(5),
        ))
        .await
        .expect("the trigger");
    let (wrong, right) = (format!("{tenant}-x86"), format!("{tenant}-arm"));

    poll_agent(&state, &tenant, &wrong, "x86").await;
    let mut counts = Vec::new();
    for limit in [1, 5] {
        let limits = dal.agent_limits();
        limits.set_tenant_limit(&tenant, limit).await.unwrap();
        dal.agent_desired().set_desired(&tenant, 1).await.unwrap();
        for _ in 0..2 {
            counts.push(count_after_a_tick(&state, &tenant).await);
        }
    }
    poll_agent(&state, &tenant, &right, "arm").await;
    // The pool was idle for a long time.
    sql(
        &state,
        format!(
            "UPDATE agent_pool_scale SET idle_since = now() - interval '1 hour' \
             WHERE tenant_id = '{tenant}' AND pool = '{DEFAULT_AGENT_POOL}'"
        ),
    )
    .await;
    let with_the_right_agent = count_after_a_tick(&state, &tenant).await;
    let plan = crate::autoscaler::removal::pool_agents(&tenant, DEFAULT_AGENT_POOL);

    sql(
        &state,
        format!("DELETE FROM fleet_agents WHERE tenant_id = '{tenant}'"),
    )
    .await;
    let limits = dal.agent_limits();
    limits.clear_tenant_limit(&tenant).await.unwrap();
    let scales = dal.agent_pool_scale();
    let _ = scales.delete_pool(&tenant, DEFAULT_AGENT_POOL).await;

    assert_eq!(counts, [1, 1, 2, 2], "one more, and only under the limit");
    assert_eq!(with_the_right_agent, 1, "the floor goes back");
    let plan = plan.expect("the agents of the pool");
    assert_eq!(plan.first_idle().unwrap().agent_id, wrong);
}

/// Scale down and its cooldown: an idle pool above its min first gets its
/// idle time. Then it goes to its min, and the step writes the time of the
/// scale-down. A count raised again stays while the cooldown runs.
#[tokio::test]
#[serial]
async fn an_idle_pool_goes_to_its_min_once_a_cooldown() {
    let state = test_state().await;
    let dal = DAL::new(state.database.clone());
    let pool = unique_pool("t1444down");
    store_pool(
        &state,
        &pool,
        serde_json::json!({"min_agents": 0, "max_agents": 3, "max_concurrency": 1}),
    )
    .await;
    dal.agent_pool_scale()
        .set_desired(TENANT, &pool, 2)
        .await
        .unwrap();
    let cfg = no_wait();

    step(&state, &[], &HashSet::new(), &cfg, &SpareTimers::default()).await;
    let first = scale_row(&state, &pool).await.expect("a scale row");
    // The database writes the idle time with its own clock. Put it an hour
    // back, so a clock skew to this process does not change the result.
    sql(
        &state,
        format!(
            "UPDATE agent_pool_scale SET idle_since = now() - interval '1 hour' \
             WHERE tenant_id = '{TENANT}' AND pool = '{pool}'"
        ),
    )
    .await;
    step(&state, &[], &HashSet::new(), &cfg, &SpareTimers::default()).await;
    let second = scale_row(&state, &pool).await.expect("a scale row");

    dal.agent_pool_scale()
        .set_desired(TENANT, &pool, 2)
        .await
        .unwrap();
    let long_cooldown = ScaleConfig {
        cooldown: Duration::from_secs(3600),
        ..no_wait()
    };
    step(
        &state,
        &[],
        &HashSet::new(),
        &long_cooldown,
        &SpareTimers::default(),
    )
    .await;
    let third = scale_row(&state, &pool).await.expect("a scale row");

    remove_pool(&state, &pool).await;

    assert_eq!(
        first.desired_count,
        Some(2),
        "the first step only marks idle"
    );
    assert!(first.idle_since.is_some());
    assert_eq!(first.last_scaled_down_at, None);
    assert_eq!(second.desired_count, Some(0), "to its min");
    assert!(second.last_scaled_down_at.is_some());
    assert_eq!(third.desired_count, Some(2), "the cooldown holds");
}

/// Hold and step-down: a busy pool with a spare agent holds while the idle
/// time runs. After it, one idle agent goes: the count goes down by one, and
/// the plan of the actuator names the idle agent.
#[tokio::test]
#[serial]
async fn a_busy_pool_holds_then_steps_down_by_its_spare_agent() {
    let state = test_state().await;
    let dal = DAL::new(state.database.clone());
    let pool = unique_pool("t1444step");
    store_pool(
        &state,
        &pool,
        serde_json::json!({"min_agents": 0, "max_agents": 3, "max_concurrency": 2}),
    )
    .await;
    dal.agent_pool_scale()
        .set_desired(TENANT, &pool, 2)
        .await
        .unwrap();
    let busy = format!("{pool}-busy");
    let idle = format!("{pool}-idle");
    let live = vec![
        live_agent(&busy, &pool, 2, 1),
        live_agent(&idle, &pool, 2, 0),
    ];
    let long_idle = ScaleConfig {
        idle: Duration::from_secs(3600),
        ..no_wait()
    };

    step(
        &state,
        &live,
        &HashSet::new(),
        &long_idle,
        &SpareTimers::default(),
    )
    .await;
    let held = scale_row(&state, &pool).await.expect("a scale row");
    step(
        &state,
        &live,
        &HashSet::new(),
        &no_wait(),
        &SpareTimers::default(),
    )
    .await;
    let stepped = scale_row(&state, &pool).await.expect("a scale row");
    let plan = crate::autoscaler::removal::pool_agents(TENANT, &pool);

    remove_pool(&state, &pool).await;

    assert_eq!(held.desired_count, Some(2), "the idle time runs: hold");
    assert_eq!(held.idle_since, None, "a busy pool is not idle");
    assert_eq!(held.last_scaled_down_at, None);
    assert_eq!(stepped.desired_count, Some(1), "one agent goes");
    assert!(stepped.last_scaled_down_at.is_some());
    let plan = plan.expect("a plan for the actuator");
    assert_eq!(
        plan.first_idle().map(|a| a.agent_id.as_str()),
        Some(idle.as_str())
    );
}
