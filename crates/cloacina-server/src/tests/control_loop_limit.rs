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

//! CLOACINA-T-1701: a tick of the fleet control loop ends when a call gets no
//! answer, and the fleet lock is free after it. CLOACINA-T-1726: a tick that
//! cannot read a tenant changes no agent of it. A tick ends when some tenants
//! in a row give no answer.

use super::support::{dal, make_state_tenant, sql};
use super::*;

use std::sync::Mutex;
use std::time::Duration;

use crate::actuator::{ActuatorError, FleetActuator, ReconcileOutcome};
use crate::autoscaler::leader::{
    fleet_lock_holder, with_fleet_leadership, with_fleet_lock_waiting,
};
use crate::autoscaler::limit::StepLimit;
use crate::boot::control_loop::{ControlLoop, Limits, control_tick};

/// An actuator that never answers for the tenants `stuck`, and records each
/// call.
#[derive(Default)]
struct NeverAnswers {
    stuck: Vec<String>,
    calls: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl FleetActuator for NeverAnswers {
    async fn reconcile(
        &self,
        tenant_id: &str,
        _desired: u32,
    ) -> Result<ReconcileOutcome, ActuatorError> {
        self.calls.lock().unwrap().push(tenant_id.to_string());
        if self.stuck.iter().any(|t| t == tenant_id) {
            std::future::pending::<()>().await;
        }
        Ok(ReconcileOutcome::default())
    }

    fn kind(&self) -> &'static str {
        "never-answers"
    }
}

impl NeverAnswers {
    /// The calls since the last read, for the tenants of the test.
    fn take_calls(&self, tenants: &[String]) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
            .into_iter()
            .filter(|t| tenants.contains(t))
            .collect()
    }
}

/// What a tick reads, with a limit of 2 seconds for the reconcile.
fn control_loop(state: &AppState, actuator: Arc<NeverAnswers>, poll_floor: bool) -> ControlLoop {
    ControlLoop {
        actuator,
        dal: dal(state),
        db: state.database.clone(),
        registry: state.agent_registry.clone(),
        builds: crate::actuator::builds::BuildPass::new(Arc::new(
            crate::actuator::builds::DalBuildRows::new(
                state.database.clone(),
                state.tenant_databases.clone(),
            ),
        )),
        poll_floor,
        tenant_databases: state.tenant_databases.clone(),
        scale_cfg: crate::autoscaler::ScaleConfig::from_env(),
        autoscale_enabled: false,
        default_max_agents: 4,
        limits: Limits {
            reconcile: StepLimit::new(Duration::from_secs(2)),
            ..Default::default()
        },
    }
}

/// Runs one tick under the fleet lock. `Ok(Some(()))`: the tick ran and ended.
async fn tick(ctx: &ControlLoop) -> Result<Option<()>, tokio::time::error::Elapsed> {
    let timers = crate::autoscaler::SpareTimers::default();
    let tick = with_fleet_leadership(&ctx.db, || control_tick(ctx, &timers));
    tokio::time::timeout(Duration::from_secs(60), tick).await
}

/// A database with a pool of its own, thus with other sessions than the shared
/// test runner.
fn own_pool() -> cloacina::Database {
    cloacina::Database::new(TEST_DB_URL, "cloacina", 4)
}

#[tokio::test]
#[serial]
async fn a_tick_goes_on_after_an_actuator_that_never_answers() {
    let state = test_state().await;
    let dal = dal(&state);
    let id = uuid::Uuid::new_v4().simple().to_string();
    // The stuck tenant is the first one in the order of the names.
    let stuck = format!("a_{}", &id[..12]);
    let other = format!("b_{}", &id[..12]);
    for tenant in [&stuck, &other] {
        dal.agent_desired().set_desired(tenant, 1).await.unwrap();
    }
    let actuator = Arc::new(NeverAnswers {
        stuck: vec![stuck.clone()],
        ..Default::default()
    });
    let ctx = control_loop(&state, actuator.clone(), false);

    let mut ticks = Vec::new();
    for _ in 0..2 {
        let led = tick(&ctx).await;
        ticks.push((led, actuator.take_calls(&[stuck.clone(), other.clone()])));
    }
    for tenant in [&stuck, &other] {
        dal.agent_desired().set_desired(tenant, 0).await.unwrap();
    }

    let [(first, first_calls), (second, second_calls)] = &ticks[..] else {
        unreachable!("two ticks");
    };
    assert_eq!(*first, Ok(Some(())), "the first tick ends");
    assert_eq!(
        *second,
        Ok(Some(())),
        "the lock is free, the next tick runs"
    );
    let mut called = first_calls.clone();
    called.sort();
    assert_eq!(
        called,
        [stuck.clone(), other.clone()],
        "each tenant had its turn"
    );
    assert_eq!(
        *second_calls,
        [other, stuck],
        "the tenant with no answer goes last"
    );
}

/// CLOACINA-T-1726: no tenant answers, for example because the Kubernetes API
/// is down. The tick ends after three of them, and the next tick takes others.
#[tokio::test]
#[serial]
async fn a_tick_ends_when_tenants_in_a_row_do_not_answer() {
    let state = test_state().await;
    let dal = dal(&state);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let tenants: Vec<String> = (1..=5).map(|n| format!("a_{}_{n}", &id[..12])).collect();
    for tenant in &tenants {
        dal.agent_desired().set_desired(tenant, 1).await.unwrap();
    }
    let actuator = Arc::new(NeverAnswers {
        stuck: tenants.clone(),
        ..Default::default()
    });
    let ctx = control_loop(&state, actuator.clone(), false);

    let mut ticks = Vec::new();
    for _ in 0..2 {
        let led = tick(&ctx).await;
        ticks.push((led, actuator.take_calls(&tenants)));
    }
    for tenant in &tenants {
        dal.agent_desired().set_desired(tenant, 0).await.unwrap();
    }

    let [t1, t2, t3, t4, t5] = &tenants[..] else {
        unreachable!("five tenants");
    };
    let called = |names: [&String; 3]| (Ok(Some(())), names.map(String::clone).to_vec());
    assert_eq!(ticks[0], called([t1, t2, t3]), "the first tick");
    assert_eq!(ticks[1], called([t4, t5, t1]), "the second tick");
}

/// CLOACINA-T-1726: a tenant can keep its agent only for its poll triggers.
/// While the loop cannot read its schedules, the tick changes no agent of it.
#[tokio::test]
#[serial]
async fn a_tenant_that_cannot_be_read_keeps_its_agents() {
    let state = test_state().await;
    let cleanup = role_cleanup::Cleanup::new();
    let broken = make_state_tenant(&cleanup, &state, "t1726", "broken").await;
    let whole = make_state_tenant(&cleanup, &state, "t1726", "whole").await;
    let dal = dal(&state);
    for tenant in [&broken, &whole] {
        dal.agent_desired().set_desired(tenant, 0).await.unwrap();
    }
    sql(&state, format!("DROP TABLE {broken}.schedules CASCADE")).await;
    let actuator = Arc::new(NeverAnswers::default());
    let ctx = control_loop(&state, actuator.clone(), true);

    assert_eq!(tick(&ctx).await, Ok(Some(())));

    assert_eq!(
        actuator.take_calls(&[broken, whole.clone()]),
        [whole],
        "only the tenant that the tick could read goes to its count of 0"
    );
}

/// CLOACINA-T-1726: the tick cannot read which tenants have polls. It changes
/// no agent.
#[tokio::test]
#[serial]
async fn a_tick_that_cannot_read_the_tenants_changes_no_agent() {
    let state = test_state().await;
    let dal = dal(&state);
    let id = uuid::Uuid::new_v4().simple().to_string();
    let tenant = format!("a_{}", &id[..12]);
    dal.agent_desired().set_desired(&tenant, 0).await.unwrap();
    let actuator = Arc::new(NeverAnswers::default());
    let mut ctx = control_loop(&state, actuator.clone(), true);
    // Nothing listens on this port.
    let down = "postgres://cloacina:cloacina@127.0.0.1:1/cloacina";
    ctx.db = cloacina::Database::new(down, "", 1);
    let timers = crate::autoscaler::SpareTimers::default();

    control_tick(&ctx, &timers).await;

    assert_eq!(actuator.take_calls(&[tenant]), [""; 0]);
}

/// A panic of the work leaves no lock on a pooled connection.
#[tokio::test]
#[serial]
async fn a_tick_that_panics_frees_the_fleet_lock() {
    let db = own_pool();
    let leader = db.clone();
    let tick = tokio::spawn(async move {
        with_fleet_leadership(&leader, || async { panic!("the tick stops here") }).await
    });
    assert!(tick.await.is_err(), "the panic goes up");

    let replica = own_pool();
    let after = with_fleet_lock_waiting(&replica, Duration::from_secs(20), || async { 7 }).await;
    replica.close();
    db.close();
    assert_eq!(after, Some(7), "a different session gets the lock");
}

#[tokio::test]
#[serial]
async fn the_holder_of_the_fleet_lock_has_a_name_for_the_log() {
    let db = own_pool();
    let reader = own_pool();
    let held = with_fleet_leadership(&db, || fleet_lock_holder(&reader)).await;
    let free = fleet_lock_holder(&reader).await;
    db.close();
    reader.close();
    let held = held.expect("the lock").expect("a holder");
    assert!(held.starts_with("pid "), "{held}");
    assert_eq!(free, None);
}
