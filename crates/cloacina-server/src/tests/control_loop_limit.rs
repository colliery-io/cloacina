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
//! answer, and the fleet lock is free after it.

use super::*;

use std::sync::Mutex;
use std::time::Duration;

use crate::actuator::{ActuatorError, FleetActuator, ReconcileOutcome};
use crate::autoscaler::leader::{
    fleet_lock_holder, with_fleet_leadership, with_fleet_lock_waiting,
};
use crate::autoscaler::limit::StepLimit;
use crate::boot::control_loop::{ControlLoop, Limits, control_tick};

/// An actuator that never answers for the tenant `stuck`, and records each
/// call.
struct NeverAnswers {
    stuck: String,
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
        if tenant_id == self.stuck {
            std::future::pending::<()>().await;
        }
        Ok(ReconcileOutcome::default())
    }

    fn kind(&self) -> &'static str {
        "never-answers"
    }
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
    let dal = cloacina::dal::unified::DAL::new(state.database.clone());
    let id = uuid::Uuid::new_v4().simple().to_string();
    // The stuck tenant is the first one in the order of the names.
    let stuck = format!("a_{}", &id[..12]);
    let other = format!("b_{}", &id[..12]);
    for tenant in [&stuck, &other] {
        dal.agent_desired().set_desired(tenant, 1).await.unwrap();
    }
    let actuator = Arc::new(NeverAnswers {
        stuck: stuck.clone(),
        calls: Mutex::default(),
    });
    let ctx = ControlLoop {
        actuator: actuator.clone(),
        dal: dal.clone(),
        db: state.database.clone(),
        registry: state.agent_registry.clone(),
        builds: crate::actuator::builds::BuildPass::new(Arc::new(
            crate::actuator::builds::DalBuildRows::new(
                state.database.clone(),
                state.tenant_databases.clone(),
            ),
        )),
        poll_floor: false,
        tenant_databases: state.tenant_databases.clone(),
        scale_cfg: crate::autoscaler::ScaleConfig::from_env(),
        autoscale_enabled: false,
        default_max_agents: 4,
        limits: Limits {
            reconcile: StepLimit::new(Duration::from_secs(2)),
            ..Default::default()
        },
    };
    let timers = crate::autoscaler::SpareTimers::default();

    let mut ticks = Vec::new();
    for _ in 0..2 {
        let tick = with_fleet_leadership(&ctx.db, || control_tick(&ctx, &timers));
        let led = tokio::time::timeout(Duration::from_secs(60), tick).await;
        let calls: Vec<String> = std::mem::take(&mut *actuator.calls.lock().unwrap())
            .into_iter()
            .filter(|t| *t == stuck || *t == other)
            .collect();
        ticks.push((led, calls));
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
