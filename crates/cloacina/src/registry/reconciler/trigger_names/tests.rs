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

//! CLOACINA-T-1632: one trigger name has one package in a tenant. Each version
//! goes through the registry, and the reconciler loads it from its metadata
//! document. SQLite, in memory.

use serde_json::{Value, json};

use super::super::pass_loads::tests::Server;
use crate::dal::DAL;
use crate::database::universal_types::UniversalUuid;
use crate::models::schedule::NewSchedule;

const CRON: &str = "0 0 1 1 *";

/// The trigger `nightly` of the package `package`, for the workflow of the
/// package.
fn nightly(package: &str, kind: &str) -> Value {
    json!({
        "name": "nightly",
        "workflow_name": package,
        "package_name": package,
        "poll_interval": "60s",
        "cron_expression": (kind == "cron").then_some(CRON),
    })
}

async fn publish(server: &Server, name: &str, version: &str, triggers: Value) -> uuid::Uuid {
    let id = server.upload(name, version).await;
    server.build(id, name, &[], triggers).await;
    id
}

/// The schedules with a trigger name, as `(name, workflow, type)`.
async fn named_rows(server: &Server) -> Vec<(String, String, String)> {
    DAL::new(server.db.clone())
        .schedule()
        .list(None, false, i64::MAX, 0)
        .await
        .expect("schedules")
        .into_iter()
        .filter_map(|s| Some((s.trigger_name?, s.workflow_name, s.schedule_type)))
        .collect()
}

fn row(workflow: &str, kind: &str) -> Vec<(String, String, String)> {
    let schedule_type = if kind == "cron" { "cron" } else { "trigger" };
    vec![("nightly".into(), workflow.into(), schedule_type.into())]
}

async fn load_error(server: &Server, id: uuid::Uuid) -> Option<String> {
    let states = Server::registry(&server.db).load_states().await.unwrap();
    states[&id].load_error.clone()
}

/// The reconciler refuses the second package, in each order of the kinds, in one pass and
/// in two. The error names the two triggers and their packages.
#[tokio::test]
async fn a_second_package_with_the_trigger_name_is_refused() {
    for (first, second) in [
        ("cron", "poll"),
        ("poll", "cron"),
        ("cron", "cron"),
        ("poll", "poll"),
    ] {
        for one_pass in [false, true] {
            let case = format!("{first}, {second}, one pass: {one_pass}");
            let server = Server::start().await;
            publish(&server, "first", "1.0.0", json!([nightly("first", first)])).await;
            if !one_pass {
                server.pass().await;
            }
            let id = publish(
                &server,
                "second",
                "1.0.0",
                json!([nightly("second", second)]),
            )
            .await;
            let result = server.pass().await;
            assert_eq!(result.packages_failed.len(), 1, "{case}");
            assert_eq!(server.in_service().await, ["first 1.0.0"], "{case}");
            assert_eq!(named_rows(&server).await, row("first", first), "{case}");
            let reason = load_error(&server, id).await.expect("a load error");
            let expected = format!(
                "the trigger 'nightly' of package second v1.0.0 (a {second} trigger for the \
                 workflow 'second') has the same name as a trigger of package first v1.0.0 (a \
                 {first} trigger for the workflow 'first')"
            );
            assert!(reason.contains(&expected), "{case}: {reason}");
        }
    }
}

#[tokio::test]
async fn two_triggers_with_one_name_in_a_package_are_refused() {
    let server = Server::start().await;
    let id = publish(
        &server,
        "both",
        "1.0.0",
        json!([nightly("both", "cron"), nightly("both", "poll")]),
    )
    .await;
    assert_eq!(server.pass().await.packages_failed.len(), 1);
    assert!(server.in_service().await.is_empty());
    let reason = load_error(&server, id).await.expect("a load error");
    assert!(
        reason.contains("package both v1.0.0 has two triggers with the name 'nightly'"),
        "{reason}"
    );
}

/// A new version keeps the name, also when the kind of the trigger changes and
/// when a refused package waits for the name.
#[tokio::test]
async fn a_new_version_keeps_the_trigger_name() {
    let server = Server::start().await;
    publish(&server, "first", "1.0.0", json!([nightly("first", "cron")])).await;
    publish(
        &server,
        "second",
        "1.0.0",
        json!([nightly("second", "poll")]),
    )
    .await;
    server.pass().await;
    for (version, kind) in [("2.0.0", "cron"), ("3.0.0", "poll"), ("4.0.0", "cron")] {
        publish(&server, "first", version, json!([nightly("first", kind)])).await;
        server.pass().await;
        assert_eq!(server.in_service().await, [format!("first {version}")]);
        assert_eq!(named_rows(&server).await, row("first", kind), "{version}");
    }
}

/// A trigger moves to a different package when one pass gets the two new
/// versions, in each order.
#[tokio::test]
async fn a_trigger_moves_to_another_package_in_one_pass() {
    for from_first in [true, false] {
        for (old, new) in [
            ("cron", "poll"),
            ("poll", "cron"),
            ("poll", "poll"),
            ("cron", "cron"),
        ] {
            let server = Server::start().await;
            publish(&server, "from", "1.0.0", json!([nightly("from", old)])).await;
            publish(&server, "to", "1.0.0", json!([])).await;
            server.pass().await;

            if from_first {
                publish(&server, "from", "2.0.0", json!([])).await;
            }
            publish(&server, "to", "2.0.0", json!([nightly("to", new)])).await;
            if !from_first {
                publish(&server, "from", "2.0.0", json!([])).await;
            }
            let result = server.pass().await;
            assert_eq!(result.packages_failed, vec![], "{old} to {new}");
            assert_eq!(server.in_service().await, ["from 2.0.0", "to 2.0.0"]);
            assert_eq!(named_rows(&server).await, row("to", new));
        }
    }
}

/// A new version that takes the name of another package does not load, and
/// its package goes back to the version before.
#[tokio::test]
async fn a_new_version_that_takes_a_name_goes_back() {
    let server = Server::start().await;
    publish(&server, "first", "1.0.0", json!([nightly("first", "cron")])).await;
    publish(&server, "second", "1.0.0", json!([])).await;
    server.pass().await;
    publish(
        &server,
        "second",
        "2.0.0",
        json!([nightly("second", "poll")]),
    )
    .await;
    assert_eq!(server.pass().await.packages_failed.len(), 1);
    assert_eq!(server.in_service().await, ["first 1.0.0", "second 1.0.0"]);
    assert_eq!(named_rows(&server).await, row("first", "cron"));
}

/// The refused package loads after the delete of the package that has the name.
#[tokio::test]
async fn an_unloaded_package_frees_the_trigger_name() {
    let server = Server::start().await;
    publish(&server, "first", "1.0.0", json!([nightly("first", "cron")])).await;
    let id = publish(
        &server,
        "second",
        "1.0.0",
        json!([nightly("second", "poll")]),
    )
    .await;
    server.pass().await;
    assert_eq!(server.in_service().await, ["first 1.0.0"]);

    Server::registry(&server.db)
        .unregister_workflow_package_by_name("first", "1.0.0")
        .await
        .expect("delete");
    server.pass().await;
    server.pass().await;
    assert_eq!(server.in_service().await, ["second 1.0.0"]);
    assert_eq!(named_rows(&server).await, row("second", "poll"));
    assert_eq!(load_error(&server, id).await, None);
}

/// Two replicas load the two packages at the same time, each one a different
/// package first. The passes after that end with the same package in the two.
#[tokio::test]
async fn two_replicas_end_with_the_same_package() {
    for (first, second) in [("cron", "poll"), ("poll", "poll"), ("cron", "cron")] {
        let one = Server::start().await;
        let two = Server::on(one.db.clone());
        // The upload of `first` is the older one, and its build is late.
        let first_id = one.upload("first", "1.0.0").await;
        let second_id = one.upload("second", "1.0.0").await;
        let claimed = Server::registry(&one.db);
        claimed
            .claim_next_build()
            .await
            .expect("claim")
            .expect("a build");
        one.build(second_id, "second", &[], json!([nightly("second", second)]))
            .await;
        two.pass().await;
        assert_eq!(two.in_service().await, ["second 1.0.0"]);
        one.build(first_id, "first", &[], json!([nightly("first", first)]))
            .await;
        // The first replica reads the schedules before the second one writes
        // the name.
        DAL::new(one.db.clone())
            .schedule()
            .release_trigger_names(row_ids(&one).await, vec!["nightly".into()], true)
            .await
            .unwrap();
        one.pass().await;
        assert_eq!(one.in_service().await, ["first 1.0.0"]);

        for _ in 0..2 {
            two.pass().await;
            one.pass().await;
            for replica in [&one, &two] {
                assert_eq!(
                    replica.in_service().await,
                    ["first 1.0.0"],
                    "{first}, {second}"
                );
            }
            assert_eq!(named_rows(&one).await, row("first", first));
        }
        assert!(load_error(&one, second_id).await.is_some());
        assert_eq!(load_error(&one, first_id).await, None);
    }
}

async fn row_ids(server: &Server) -> Vec<UniversalUuid> {
    DAL::new(server.db.clone())
        .schedule()
        .list(None, false, i64::MAX, 0)
        .await
        .expect("schedules")
        .into_iter()
        .map(|s| s.id)
        .collect()
}

/// A server of the release before has loaded the two packages. This release
/// starts, keeps the package whose trigger has the row with the name, and
/// records why the other one does not load. Each other package loads.
#[tokio::test]
async fn a_server_starts_with_two_packages_that_have_one_trigger_name() {
    let mut server = Server::start().await;
    let cron = publish(
        &server,
        "cron_one",
        "1.0.0",
        json!([nightly("cron_one", "cron")]),
    )
    .await;
    let poll = publish(
        &server,
        "poll_one",
        "1.0.0",
        json!([nightly("poll_one", "poll")]),
    )
    .await;
    publish(&server, "other", "1.0.0", json!([])).await;
    let registry = Server::registry(&server.db);
    for id in [cron, poll] {
        registry.record_package_load(id, None).await.unwrap();
    }
    let dal = DAL::new(server.db.clone());
    let schedules = dal.schedule();
    schedules
        .create(NewSchedule::cron(
            "cron_one",
            CRON,
            crate::database::universal_types::UniversalTimestamp::now(),
        ))
        .await
        .unwrap();
    schedules
        .upsert_trigger(NewSchedule::trigger(
            "nightly",
            "poll_one",
            std::time::Duration::from_secs(60),
        ))
        .await
        .unwrap();

    for _ in 0..2 {
        let result = server.pass().await;
        assert_eq!(result.packages_failed.len(), 1);
        assert_eq!(server.in_service().await, ["other 1.0.0", "poll_one 1.0.0"]);
        let reason = load_error(&server, cron).await.expect("a load error");
        assert!(
            reason.contains("package cron_one v1.0.0")
                && reason.contains("package poll_one v1.0.0")
                && reason.contains("Change the name in one of the two packages"),
            "{reason}"
        );
        assert_eq!(load_error(&server, poll).await, None);
        server.restart();
    }
}
