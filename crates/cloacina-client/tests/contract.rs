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

//! Live-server contract suite for the Rust client (COLLIERY-I-0112 / REQ-007).
//!
//! The client and the server share the DTOs, so the schema cannot drift.
//! That does not prove that the handlers do what the contract says: this
//! suite proves it. It calls each documented endpoint. Some endpoints need
//! a compiled `.cloacina` package for success. For them, the suite checks
//! the documented error contract. `angreal test sdk-contract` runs the full
//! execute-to-push flow (CLOACINA-T-0648).
//!
//! The tests skip when one of these env vars is missing:
//!   CLOACINA_SERVER_URL  e.g. http://localhost:8080
//!   CLOACINA_API_KEY     a bootstrap key, with all rights

use cloacina_client::{Client, ClientBuilder, ClientError, types};

const RANDOM_UUID: &str = "00000000-0000-4000-8000-000000000000";

fn live_client() -> Option<(Client, String)> {
    let server = std::env::var("CLOACINA_SERVER_URL").ok()?;
    let key = std::env::var("CLOACINA_API_KEY").ok()?;
    let tenant = format!(
        "sdk_rs_contract_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    let client = ClientBuilder::new(server)
        .api_key(key)
        .tenant(&tenant)
        .build()
        .expect("client builds");
    Some((client, tenant))
}

macro_rules! require_live {
    () => {
        match live_client() {
            Some(v) => v,
            None => {
                eprintln!("skipping: CLOACINA_SERVER_URL / CLOACINA_API_KEY not set");
                return;
            }
        }
    };
}

#[tokio::test]
async fn full_rest_surface_contract() {
    let (client, tenant) = require_live!();

    // ---- operational ----
    let health = client.health().await.expect("health");
    assert_eq!(health.get("status").and_then(|s| s.as_str()), Some("ok"));
    let (ready_status, _) = client.ready().await.expect("ready");
    assert!(ready_status == 200 || ready_status == 503);

    // ---- tenants: create / list ----
    client
        .create_tenant(&types::CreateTenantRequest {
            name: tenant.clone(),
            description: Some("rust sdk contract".into()),
            password: None,
        })
        .await
        .expect("create_tenant");
    let tenants = client.list_tenants().await.expect("list_tenants");
    assert!(tenants.items.iter().any(|t| t.name == tenant));

    // ---- audit record (CLOACINA-T-1024) ----
    let created_rows = client
        .list_tenant_audit(
            &types::ListAuditQuery {
                action: Some("tenant.create".into()),
                ..Default::default()
            },
            Some(&tenant),
        )
        .await
        .expect("list_tenant_audit");
    assert_eq!(created_rows.total, created_rows.items.len());
    let row = created_rows
        .items
        .iter()
        .find(|r| r.target.as_deref() == Some(tenant.as_str()))
        .expect("the tenant create is in the tenant's audit record");
    assert_eq!(row.tenant_id.as_deref(), Some(tenant.as_str()));
    assert_eq!(row.outcome, "ok");

    let audit_page = client
        .list_audit(&types::ListAuditQuery {
            tenant: Some(tenant.clone()),
            limit: Some(1),
            ..Default::default()
        })
        .await
        .expect("list_audit");
    assert_eq!(audit_page.items.len(), 1);
    assert_eq!(audit_page.next_cursor, Some(audit_page.items[0].id));
    let bad_limit = client
        .list_audit(&types::ListAuditQuery {
            limit: Some(0),
            ..Default::default()
        })
        .await;
    assert!(matches!(bad_limit, Err(ClientError::InvalidRequest(_))));

    // ---- keys ----
    let created = client
        .create_key(&format!("rs-contract-{tenant}"), types::KeyRole::Read)
        .await
        .expect("create_key");
    assert!(!created.key.is_empty(), "plaintext returned exactly once");
    assert_eq!(created.permissions, "read");

    let keys = client.list_keys().await.expect("list_keys");
    assert!(keys.total > 0);
    let mine = keys
        .items
        .iter()
        .find(|k| k.id == created.id)
        .expect("listed");
    assert_eq!(mine.permissions, "read");

    let revoked = client.revoke_key(&created.id).await.expect("revoke_key");
    assert_eq!(revoked.status, "revoked");

    let tenant_key = client
        .create_tenant_key(
            &format!("rs-contract-t-{tenant}"),
            types::KeyRole::Write,
            None,
        )
        .await
        .expect("create_tenant_key");
    assert_eq!(tenant_key.tenant_id.as_deref(), Some(tenant.as_str()));
    client
        .revoke_key(&tenant_key.id)
        .await
        .expect("revoke tenant key");

    let ticket = client.create_ws_ticket().await.expect("ws ticket");
    assert!(!ticket.ticket.is_empty());
    assert!(ticket.expires_in_seconds > 0);

    // ---- workflows ----
    let upload_err = client
        .upload_workflow(b"not a real package".to_vec(), None)
        .await
        .expect_err("garbage package must be rejected");
    assert!(matches!(upload_err, ClientError::InvalidRequest(_)));

    // The signature of a signed upload reaches the server and is checked
    // (CLOACINA-T-1062). A text that is no signature: 400
    // `malformed_signature`. A signature made for other bytes: 403
    // `package_tampered`, before any key is looked up.
    let malformed = client
        .upload_workflow_signed(b"not a real package".to_vec(), "not a signature", None)
        .await
        .expect_err("a field that is no signature must be rejected");
    assert!(
        matches!(malformed, ClientError::InvalidRequest(_)),
        "expected the 400 of a malformed signature, got {malformed:?}"
    );
    let for_other_bytes = serde_json::json!({
        "version": 1,
        "algorithm": "ed25519",
        "package_hash": "0".repeat(64),
        "key_fingerprint": "0".repeat(64),
        "signature": "AAAA",
        "signed_at": "2026-01-01T00:00:00Z",
    })
    .to_string();
    let tampered = client
        .upload_workflow_signed(b"not a real package".to_vec(), &for_other_bytes, None)
        .await
        .expect_err("a signature for other bytes must be rejected");
    assert!(
        matches!(tampered, ClientError::Auth(_)),
        "expected the 403 of the signature check, got {tampered:?}"
    );

    let workflows = client.list_workflows(None).await.expect("list_workflows");
    assert_eq!(workflows.tenant_id, tenant);
    assert_eq!(workflows.total, workflows.items.len());

    let missing = client.get_workflow("does-not-exist", None).await;
    assert!(matches!(missing, Err(ClientError::NotFound(_))));

    // CLOACINA-T-1122: a delete of a package that does not exist is a 404
    // (it was an idempotent 200 under CLOACINA-T-0645).
    let deleted = client
        .delete_workflow("does-not-exist", "0.0.0", None)
        .await;
    assert!(matches!(deleted, Err(ClientError::NotFound(_))));

    // CLOACINA-T-1018: a package with no version is a 404 on both routes.
    let no_versions = client.list_workflow_versions("does-not-exist", None).await;
    assert!(matches!(no_versions, Err(ClientError::NotFound(_))));

    let no_version = client
        .activate_workflow_version("does-not-exist", "0.0.0", None)
        .await;
    assert!(matches!(no_version, Err(ClientError::NotFound(_))));

    // CLOACINA-T-1576: the detail of a version that does not exist is a 404.
    let no_detail = client
        .get_workflow_version("does-not-exist", "0.0.0", None)
        .await;
    assert!(matches!(no_detail, Err(ClientError::NotFound(_))));

    // ---- triggers ----
    let triggers = client
        .list_triggers(Some(10), Some(0), None)
        .await
        .expect("list_triggers");
    assert_eq!(triggers.tenant_id, tenant);

    let bad_page = client.list_triggers(Some(100_000), None, None).await;
    assert!(matches!(bad_page, Err(ClientError::InvalidRequest(_))));

    let no_trigger = client.get_trigger("does-not-exist", None).await;
    assert!(matches!(no_trigger, Err(ClientError::NotFound(_))));

    // ---- executions ----
    // COLLIERY-I-0137 cross-tenant gate: a workflow not registered for THIS tenant
    // fails closed with 404 (the `public` tenant is exempt).
    let exec_err = client
        .execute_workflow("does-not-exist", serde_json::json!({"k": "v"}))
        .await
        .expect_err("unknown workflow rejected");
    assert!(matches!(exec_err, ClientError::NotFound(_)));

    let executions = client
        .list_executions(
            &types::ListExecutionsQuery {
                status: Some("Completed".into()),
                limit: Some(5),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("list_executions");
    assert_eq!(executions.tenant_id, tenant);

    let bad_id = client.get_execution("not-a-uuid", None).await;
    assert!(matches!(bad_id, Err(ClientError::InvalidRequest(_))));

    let missing_exec = client.get_execution(RANDOM_UUID, None).await;
    assert!(matches!(missing_exec, Err(ClientError::NotFound(_))));

    // Events endpoint returns an empty envelope (not 404) for a valid
    // unknown UUID — documented contract.
    let events = client
        .get_execution_events(RANDOM_UUID, None)
        .await
        .expect("events envelope");
    assert_eq!(events.execution_id, RANDOM_UUID);
    assert!(events.events.is_empty());

    // ---- secrets (COLLIERY-I-0132 / CLOACINA-T-0862) ----
    // Lifecycle: create → list → get → rotate → delete. Every read is
    // metadata-only — the contract forbids values in any response.
    let secret_name = format!("rs-contract-secret-{tenant}");
    let created_secret = client
        .create_secret(
            &types::CreateSecretRequest {
                name: secret_name.clone(),
                fields: [("token".to_string(), "s3cr3t".to_string())].into(),
            },
            None,
        )
        .await
        .expect("create_secret");
    assert_eq!(created_secret.name, secret_name);
    assert_eq!(created_secret.field_names, vec!["token".to_string()]);

    let secrets = client.list_secrets(None).await.expect("list_secrets");
    assert!(secrets.items.iter().any(|s| s.name == secret_name));

    let fetched = client
        .get_secret(&secret_name, None)
        .await
        .expect("get_secret");
    assert_eq!(fetched.id, created_secret.id);

    let rotated = client
        .rotate_secret(
            &secret_name,
            &types::RotateSecretRequest {
                fields: [
                    ("token".to_string(), "rotated".to_string()),
                    ("extra".to_string(), "field".to_string()),
                ]
                .into(),
            },
            None,
        )
        .await
        .expect("rotate_secret");
    assert_eq!(rotated.field_names.len(), 2);

    let missing_secret = client.get_secret("does-not-exist", None).await;
    assert!(matches!(missing_secret, Err(ClientError::NotFound(_))));

    let deleted_secret = client
        .delete_secret(&secret_name, None)
        .await
        .expect("delete_secret");
    assert_eq!(deleted_secret.status, "deleted");
    assert_eq!(deleted_secret.name, secret_name);

    // ---- trusted keys of package signing (CLOACINA-T-1061) ----
    // 32 bytes no other run has, as 64 hexadecimal characters.
    let public_key = format!(
        "{:064x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let added_key = client
        .add_trusted_key(
            &types::AddTrustedKeyRequest {
                name: Some("rs-contract-key".to_string()),
                public_key: Some(public_key.clone()),
                public_key_pem: None,
            },
            None,
        )
        .await
        .expect("add_trusted_key");
    assert_eq!(added_key.name.as_deref(), Some("rs-contract-key"));
    assert_eq!(added_key.fingerprint.len(), 64);
    assert!(!added_key.revoked);

    let trusted = client
        .list_trusted_keys(None)
        .await
        .expect("list_trusted_keys");
    assert!(trusted.items.iter().any(|k| k.id == added_key.id));

    let revoked_key = client
        .revoke_trusted_key(&added_key.id, None)
        .await
        .expect("revoke_trusted_key");
    assert_eq!(revoked_key.status, "revoked");
    assert_eq!(revoked_key.id, added_key.id);

    let trusted = client
        .list_trusted_keys(None)
        .await
        .expect("list_trusted_keys");
    assert!(
        trusted
            .items
            .iter()
            .any(|k| k.id == added_key.id && k.revoked)
    );

    let missing_key = client.revoke_trusted_key(RANDOM_UUID, None).await;
    assert!(matches!(missing_key, Err(ClientError::NotFound(_))));

    // ---- agent pools (CLOACINA-T-1021) ----
    let pool_name = "rs-contract".to_string();
    // Every tenant has the pool `default`.
    let pools_before = client.list_pools(None).await.expect("list_pools");
    assert!(pools_before.items.iter().any(|p| p.pool == "default"));

    let created_pool = client
        .put_pool(
            &pool_name,
            &types::AgentPoolSettings {
                memory_limit: Some("2Gi".to_string()),
                max_concurrency: Some(1),
                pod_labels: [("team".to_string(), "data".to_string())].into(),
                max_agents: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("put_pool");
    assert_eq!(created_pool.pool, pool_name);
    assert_eq!(created_pool.settings.memory_limit.as_deref(), Some("2Gi"));
    assert_eq!(created_pool.desired_agents, 0);

    let fetched_pool = client.get_pool(&pool_name, None).await.expect("get_pool");
    assert_eq!(fetched_pool.settings.max_concurrency, Some(1));

    let pools = client.list_pools(None).await.expect("list_pools");
    assert!(pools.items.iter().any(|p| p.pool == pool_name));
    assert_eq!(pools.total, pools.items.len());

    // PUT replaces the settings as a whole.
    let replaced_pool = client
        .put_pool(
            &pool_name,
            &types::AgentPoolSettings {
                max_agents: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("put_pool replace");
    assert_eq!(replaced_pool.settings.memory_limit, None);

    // A malformed quantity is a 400 at the API.
    let bad_pool = client
        .put_pool(
            &pool_name,
            &types::AgentPoolSettings {
                memory_limit: Some("2GB".to_string()),
                max_agents: Some(0),
                ..Default::default()
            },
            None,
        )
        .await;
    assert!(matches!(bad_pool, Err(ClientError::InvalidRequest(_))));

    client
        .delete_pool(&pool_name, None)
        .await
        .expect("delete_pool");
    let gone_pool = client.get_pool(&pool_name, None).await;
    assert!(matches!(gone_pool, Err(ClientError::NotFound(_))));

    // ---- tenant fleet size and agent limit (CLOACINA-T-1287) ----
    let limit = client
        .set_tenant_limit(1, None)
        .await
        .expect("set_tenant_limit");
    assert_eq!(limit.tenant_id, tenant);
    assert_eq!(limit.tenant_override, Some(1));
    assert_eq!(limit.effective_limit, 1);
    let read_limit = client
        .get_tenant_limit(None)
        .await
        .expect("get_tenant_limit");
    assert_eq!(read_limit.effective_limit, 1);

    let fleet = client.get_fleet(None).await.expect("get_fleet");
    assert_eq!(fleet.tenant_id, tenant);
    assert_eq!(fleet.effective_limit, 1);
    // Down to zero, one step at a time; the count does not go below zero.
    let mut desired = fleet.desired_count;
    for _ in 0..=fleet.desired_count {
        let deprovisioned = client
            .deprovision_agent(None)
            .await
            .expect("deprovision_agent");
        assert_eq!(deprovisioned.desired_count, desired.saturating_sub(1));
        desired = deprovisioned.desired_count;
    }
    assert_eq!(desired, 0);
    let provisioned = client.provision_agent(None).await.expect("provision_agent");
    assert_eq!(provisioned.desired_count, 1);
    // At the limit: 409 `at_capacity`.
    let full = client.provision_agent(None).await;
    match full {
        Err(ref e @ ClientError::Server { status: 409, .. }) => {
            assert_eq!(e.code(), Some("at_capacity"))
        }
        other => panic!("expected 409 at_capacity, got {other:?}"),
    }

    let cleared = client
        .clear_tenant_limit(None)
        .await
        .expect("clear_tenant_limit");
    assert_eq!(cleared.tenant_override, None);
    assert_eq!(cleared.effective_limit, cleared.default_max_agents);

    // ---- priority limit of the tenant (CLOACINA-T-1813) ----
    let limit = client
        .set_tenant_priority_limit(4, None)
        .await
        .expect("set_tenant_priority_limit");
    assert_eq!(limit.tenant_id, tenant);
    assert_eq!(limit.max_priority, 4);
    let read_limit = client
        .get_tenant_priority_limit(None)
        .await
        .expect("get_tenant_priority_limit");
    assert_eq!(read_limit, limit);
    let refused = client.set_tenant_priority_limit(11, None).await;
    assert!(
        matches!(&refused, Err(e) if e.code() == Some("invalid_priority")),
        "{refused:?}"
    );
    let cleared = client
        .clear_tenant_priority_limit(None)
        .await
        .expect("clear_tenant_priority_limit");
    assert_eq!(cleared.max_priority, 0);

    // ---- backfills (CLOACINA-T-1020) ----
    // A range in the future: the scheduler takes none of its intervals, so
    // the progress is the same on each read.
    let backfill_workflow = "rs_contract_backfill";
    let backfill = client
        .create_backfill(
            backfill_workflow,
            &types::CreateBackfillRequest {
                cron: Some("0 * * * *".to_string()),
                start: "2099-01-01T00:00:00Z".to_string(),
                end: "2099-01-01T04:00:00Z".to_string(),
                max_active_runs: Some(2),
                params: Some(serde_json::json!({ "region": "eu" })),
                ..Default::default()
            },
            None,
        )
        .await
        .expect("create_backfill");
    assert_eq!(backfill.workflow_name, backfill_workflow);
    assert_eq!(backfill.status, "running");
    assert_eq!(backfill.max_active_runs, 2);
    assert_eq!(backfill.progress.total, 5);
    assert_eq!(backfill.progress.remaining, 5);

    let backfills = client
        .list_backfills(backfill_workflow, Some(10), Some(0), None)
        .await
        .expect("list_backfills");
    assert!(backfills.items.iter().any(|b| b.id == backfill.id));

    let detail = client
        .get_backfill(backfill_workflow, &backfill.id, None)
        .await
        .expect("get_backfill");
    assert_eq!(detail.backfill.id, backfill.id);
    assert!(detail.failed_intervals.is_empty());
    assert!(!detail.failed_intervals_truncated);

    // A retry needs a failed interval: 409.
    let no_retry = client
        .retry_backfill(
            backfill_workflow,
            &backfill.id,
            &types::RetryBackfillRequest::default(),
            None,
        )
        .await;
    assert!(matches!(
        no_retry,
        Err(ClientError::Server { status: 409, .. })
    ));

    let cancelled = client
        .cancel_backfill(backfill_workflow, &backfill.id, None)
        .await
        .expect("cancel_backfill");
    assert_eq!(cancelled.status, "cancelled");

    let bad_backfill = client
        .create_backfill(
            backfill_workflow,
            &types::CreateBackfillRequest {
                cron: Some("0 * * * *".to_string()),
                start: "2099-01-02T00:00:00Z".to_string(),
                end: "2099-01-01T00:00:00Z".to_string(),
                ..Default::default()
            },
            None,
        )
        .await;
    assert!(matches!(bad_backfill, Err(ClientError::InvalidRequest(_))));
    let no_backfill = client
        .get_backfill(backfill_workflow, RANDOM_UUID, None)
        .await;
    assert!(matches!(no_backfill, Err(ClientError::NotFound(_))));

    // ---- computation-graph health ----
    let accs = client.list_accumulators().await.expect("accumulators");
    assert_eq!(accs.total, accs.items.len());
    let graphs = client.list_graphs().await.expect("graphs");
    assert_eq!(graphs.total, graphs.items.len());
    let no_graph = client.get_graph("does-not-exist").await;
    assert!(matches!(no_graph, Err(ClientError::NotFound(_))));

    // ---- cleanup ----
    let removed = client.remove_tenant(&tenant).await.expect("remove_tenant");
    assert_eq!(removed.status, "removed");
}

#[tokio::test]
async fn ws_subscription_lifecycle() {
    use futures_util::StreamExt;

    let (client, _tenant) = require_live!();

    // Subscribing to a quiet recipient: connection must establish (welcome
    // + hello round-trip inside the stream) and then sit idle — no error
    // within the probe window proves the lifecycle.
    let options = cloacina_client::SubscribeOptions {
        reconnect: false,
        ..Default::default()
    };
    let stream = client.subscribe_delivery(&format!("exec_events:{RANDOM_UUID}"), options);
    let mut stream = std::pin::pin!(stream);

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next()).await;
    match outcome {
        // Quiet recipient: no frame within the window — connected and idle.
        Err(_elapsed) => {}
        // A frame somehow arrived — it must at least be well-formed.
        Ok(Some(Ok(_push))) => {}
        Ok(Some(Err(e))) => panic!("WS lifecycle failed: {e}"),
        Ok(None) => panic!("WS stream ended unexpectedly"),
    }
}

/// NFR-002: the client adds less than 5ms to raw reqwest for a localhost
/// round-trip. The test compares the medians of 20 calls to /health.
#[tokio::test]
async fn overhead_under_5ms_vs_raw_reqwest() {
    let (client, _tenant) = require_live!();
    let server = std::env::var("CLOACINA_SERVER_URL").unwrap();

    let raw = reqwest::Client::new();
    let median = |mut samples: Vec<u128>| {
        samples.sort_unstable();
        samples[samples.len() / 2]
    };

    // Warm up both paths (connection pools).
    let _ = client.health().await.unwrap();
    let _ = raw.get(format!("{server}/health")).send().await.unwrap();

    let mut raw_samples = Vec::new();
    for _ in 0..20 {
        let t = std::time::Instant::now();
        let r = raw.get(format!("{server}/health")).send().await.unwrap();
        let _ = r.bytes().await.unwrap();
        raw_samples.push(t.elapsed().as_micros());
    }

    let mut client_samples = Vec::new();
    for _ in 0..20 {
        let t = std::time::Instant::now();
        let _ = client.health().await.unwrap();
        client_samples.push(t.elapsed().as_micros());
    }

    let raw_median = median(raw_samples);
    let client_median = median(client_samples);
    let overhead_us = client_median.saturating_sub(raw_median);
    eprintln!("median raw={raw_median}us client={client_median}us overhead={overhead_us}us");
    assert!(
        overhead_us < 5_000,
        "client overhead {overhead_us}us exceeds 5ms (NFR-002)"
    );
}
