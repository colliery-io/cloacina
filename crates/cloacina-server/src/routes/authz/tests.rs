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

//! The unit tests of `authz`.

use super::*;

fn principal(role: &str, tenant: Option<&str>, platform_admin: bool) -> Principal {
    Principal::from_key(&AuthenticatedKey {
        key_id: uuid::Uuid::nil(),
        name: "k".into(),
        permissions: role.into(),
        tenant_id: tenant.map(str::to_string),
        is_admin: platform_admin,
        max_priority: None,
        expires_at: None,
        renewed_from: None,
    })
}

/// CLOACINA-T-1123: the own limit of a key replaces the limit of its role, on
/// a role that can set a priority. A `read` or `agent` key sets none.
#[test]
fn a_key_may_carry_its_own_priority_limit() {
    let key = |role: &str, own: Option<u8>| AuthenticatedKey {
        key_id: uuid::Uuid::nil(),
        name: "k".into(),
        permissions: role.into(),
        tenant_id: Some("acme".into()),
        is_admin: false,
        max_priority: own,
        expires_at: None,
        renewed_from: None,
    };
    let limit = |k: &AuthenticatedKey| Principal::from_key(k).limits.max_priority;
    assert_eq!(limit(&key("write", None)), Some(5));
    assert_eq!(limit(&key("write", Some(2))), Some(2));
    assert_eq!(limit(&key("write", Some(8))), Some(8));
    assert_eq!(limit(&key("admin", Some(3))), Some(3));
    assert_eq!(limit(&key("read", Some(2))), None);
    assert_eq!(limit(&key("agent", Some(2))), None);
}

/// The scope of a row for a request whose path names the tenant `acme`.
fn resolved(scope: Scope) -> ResolvedScope {
    match scope {
        Scope::Platform => ResolvedScope::Platform,
        Scope::TenantPath => ResolvedScope::Tenant("acme".into()),
        Scope::Caller => ResolvedScope::Caller,
        Scope::Public => panic!("a public row is not matched"),
    }
}

// ----- roles -----

#[test]
fn roles_build_on_each_other_and_agent_stands_apart() {
    for p in Role::Read.permissions() {
        assert!(Role::Write.grants(*p), "write lacks {}", p.name());
    }
    for p in Role::Write.permissions() {
        assert!(Role::Admin.grants(*p), "admin lacks {}", p.name());
    }
    assert_eq!(
        Role::Agent.permissions(),
        &[Permission::AgentAct, Permission::WsTicket]
    );
    // A person's key is not an agent.
    for role in [Role::Read, Role::Write, Role::Admin] {
        assert!(!role.grants(Permission::AgentAct));
    }
    // What the platform sets, no role holds.
    for p in [
        Permission::TenantsManage,
        Permission::CompilerRead,
        Permission::LimitsManage,
        Permission::PoolsManage,
    ] {
        for role in Role::ALL {
            assert!(!role.grants(p), "{} holds {}", role.as_str(), p.name());
        }
    }
}

#[test]
fn read_cannot_change_a_reactor_or_an_accumulator_and_write_can() {
    for p in [Permission::ReactorsOperate, Permission::AccumulatorsInject] {
        assert!(!Role::Read.grants(p));
        assert!(Role::Write.grants(p));
        assert!(Role::Admin.grants(p));
        assert!(!Role::Agent.grants(p));
    }
}

#[test]
fn role_strings_parse_and_an_unknown_one_is_no_role() {
    for role in Role::ALL {
        assert_eq!(Role::parse(role.as_str()), Some(role));
    }
    for unknown in ["", "Read", "ADMIN", "owner", "read ", "superuser"] {
        assert_eq!(Role::parse(unknown), None, "{unknown:?}");
    }
    assert!(Role::Read.is_for_people());
    assert!(!Role::Agent.is_for_people());
}

#[test]
fn an_unknown_role_grants_nothing() {
    let table = build_authz_table();
    for tenant in [None, Some("acme")] {
        let p = principal("owner", tenant, false);
        assert_eq!(p.role, None);
        for permission in Permission::ALL {
            assert!(!p.holds(permission), "{}", permission.name());
        }
        for r in table.rows() {
            let Need::Permission(need) = r.row.need else {
                continue;
            };
            assert!(
                !evaluate(&p, &resolved(r.row.scope), need).is_permit(),
                "an unknown role passed {} {}",
                r.method,
                r.path
            );
        }
    }
}

// ----- the platform admin flag -----

#[test]
fn the_platform_flag_grants_every_permission_but_agent_act() {
    assert_eq!(NOT_GRANTED_BY_PLATFORM_FLAG, &[Permission::AgentAct]);
    // The bootstrap key: no tenant, role `admin`, the flag.
    let bootstrap = principal("admin", None, true);
    for permission in Permission::ALL {
        let expected = permission != Permission::AgentAct;
        assert_eq!(
            bootstrap.holds(permission),
            expected,
            "{}",
            permission.name()
        );
        for scope in [
            ResolvedScope::Platform,
            ResolvedScope::Tenant("acme".into()),
            ResolvedScope::Caller,
        ] {
            assert_eq!(
                evaluate(&bootstrap, &scope, permission).is_permit(),
                expected,
                "{} in {scope:?}",
                permission.name()
            );
        }
    }
    // The flag does not make a key an agent, whatever its role string...
    for role in ["read", "write", "admin", "owner"] {
        assert_eq!(
            evaluate(
                &principal(role, None, true),
                &ResolvedScope::Caller,
                Permission::AgentAct
            ),
            Decision::Deny(DENY_ROLE)
        );
    }
    // ...and only the role `agent` does.
    assert!(
        evaluate(
            &principal("agent", Some("acme"), false),
            &ResolvedScope::Caller,
            Permission::AgentAct
        )
        .is_permit()
    );
}

#[test]
fn deny_reasons_are_stable() {
    let reader = principal("read", Some("acme"), false);
    assert_eq!(
        evaluate(&reader, &ResolvedScope::Platform, Permission::TenantsManage),
        Decision::Deny(DENY_PLATFORM)
    );
    assert_eq!(
        evaluate(
            &reader,
            &ResolvedScope::Tenant("beta".into()),
            Permission::WorkflowsRead
        ),
        Decision::Deny(DENY_TENANT)
    );
    assert_eq!(
        evaluate(
            &reader,
            &ResolvedScope::Tenant("acme".into()),
            Permission::WorkflowsRun
        ),
        Decision::Deny(DENY_ROLE)
    );
    // The tenant is tested before the role.
    assert_eq!(
        evaluate(
            &principal("admin", Some("acme"), false),
            &ResolvedScope::Tenant("beta".into()),
            Permission::KeysManage
        ),
        Decision::Deny(DENY_TENANT)
    );
    // A key with no tenant and no flag reaches no tenant.
    assert_eq!(
        evaluate(
            &principal("admin", None, false),
            &ResolvedScope::Tenant("public".into()),
            Permission::WorkflowsRead
        ),
        Decision::Deny(DENY_TENANT)
    );
}

// ----- parity with the ordered levels this model replaced -----

/// The route table before CLOACINA-T-1055. Each entry has the path without
/// `/v1` and the scope (P platform, T tenant in the path, A any key). It also
/// has the lowest level (R read, W write, A admin).
const OLD_TABLE: &[(&str, &str, char, char)] = &[
    ("POST", "/tenants", 'P', 'A'),
    ("GET", "/tenants", 'P', 'A'),
    ("DELETE", "/tenants/{schema_name}", 'P', 'A'),
    ("GET", "/compiler/status", 'P', 'A'),
    ("GET", "/agents", 'A', 'A'),
    ("POST", "/tenants/{tenant_id}/keys", 'T', 'A'),
    ("GET", "/tenants/{tenant_id}/keys", 'T', 'A'),
    ("DELETE", "/tenants/{tenant_id}/keys/{key_id}", 'T', 'A'),
    ("POST", "/tenants/{tenant_id}/accounts", 'T', 'A'),
    ("GET", "/tenants/{tenant_id}/accounts", 'T', 'A'),
    (
        "DELETE",
        "/tenants/{tenant_id}/accounts/{account_id}",
        'T',
        'A',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/accounts/{account_id}/password",
        'T',
        'A',
    ),
    ("POST", "/tenants/{tenant_id}/secrets", 'T', 'A'),
    ("GET", "/tenants/{tenant_id}/secrets", 'T', 'A'),
    ("GET", "/tenants/{tenant_id}/secrets/{name}", 'T', 'A'),
    ("PUT", "/tenants/{tenant_id}/secrets/{name}", 'T', 'A'),
    ("DELETE", "/tenants/{tenant_id}/secrets/{name}", 'T', 'A'),
    ("POST", "/tenants/{tenant_id}/limits", 'P', 'A'),
    ("DELETE", "/tenants/{tenant_id}/limits", 'P', 'A'),
    ("GET", "/tenants/{tenant_id}/limits", 'T', 'R'),
    ("GET", "/tenants/{tenant_id}/pools", 'T', 'R'),
    ("GET", "/tenants/{tenant_id}/pools/{pool}", 'T', 'R'),
    ("PUT", "/tenants/{tenant_id}/pools/{pool}", 'P', 'A'),
    ("DELETE", "/tenants/{tenant_id}/pools/{pool}", 'P', 'A'),
    ("POST", "/tenants/{tenant_id}/fleet/provision", 'T', 'A'),
    ("POST", "/tenants/{tenant_id}/fleet/deprovision", 'T', 'A'),
    ("GET", "/tenants/{tenant_id}/fleet", 'T', 'R'),
    ("POST", "/auth/keys", 'P', 'A'),
    ("GET", "/auth/keys", 'P', 'A'),
    ("DELETE", "/auth/keys/{key_id}", 'P', 'A'),
    ("GET", "/tenants/{tenant_id}/audit", 'T', 'A'),
    ("GET", "/audit", 'P', 'A'),
    ("GET", "/tenants/{tenant_id}/workflows", 'T', 'R'),
    ("GET", "/tenants/{tenant_id}/workflows/{name}", 'T', 'R'),
    (
        "GET",
        "/tenants/{tenant_id}/workflows/{name}/source",
        'T',
        'R',
    ),
    (
        "GET",
        "/tenants/{tenant_id}/workflows/{name}/versions",
        'T',
        'R',
    ),
    (
        "GET",
        "/tenants/{tenant_id}/workflows/{name}/instances",
        'T',
        'R',
    ),
    (
        "GET",
        "/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
        'T',
        'R',
    ),
    ("GET", "/tenants/{tenant_id}/triggers", 'T', 'R'),
    ("GET", "/tenants/{tenant_id}/triggers/{name}", 'T', 'R'),
    (
        "GET",
        "/tenants/{tenant_id}/triggers/{name}/interface",
        'T',
        'R',
    ),
    ("GET", "/tenants/{tenant_id}/executions", 'T', 'R'),
    ("GET", "/tenants/{tenant_id}/executions/{exec_id}", 'T', 'R'),
    (
        "GET",
        "/tenants/{tenant_id}/executions/{exec_id}/events",
        'T',
        'R',
    ),
    (
        "GET",
        "/tenants/{tenant_id}/executions/{exec_id}/tasks",
        'T',
        'R',
    ),
    ("POST", "/tenants/{tenant_id}/workflows", 'T', 'W'),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/pause",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/resume",
        'T',
        'W',
    ),
    (
        "DELETE",
        "/tenants/{tenant_id}/workflows/{name}/{version}",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/versions/{version}/activate",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/execute",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/instances",
        'T',
        'W',
    ),
    (
        "DELETE",
        "/tenants/{tenant_id}/workflows/{name}/instances/{instance}",
        'T',
        'W',
    ),
    // Backfills (CLOACINA-T-1020), as main had them in the old table.
    (
        "GET",
        "/tenants/{tenant_id}/workflows/{name}/backfills",
        'T',
        'R',
    ),
    (
        "GET",
        "/tenants/{tenant_id}/workflows/{name}/backfills/{id}",
        'T',
        'R',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/backfills",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/backfills/{id}/cancel",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/workflows/{name}/backfills/{id}/retry",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/triggers/{name}/pause",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/triggers/{name}/resume",
        'T',
        'W',
    ),
    (
        "POST",
        "/tenants/{tenant_id}/triggers/{name}/fire",
        'T',
        'W',
    ),
    ("POST", "/auth/ws-ticket", 'A', 'R'),
    ("POST", "/auth/refresh", 'A', 'R'),
    ("POST", "/auth/logout", 'A', 'R'),
    ("GET", "/auth/whoami", 'A', 'R'),
    ("POST", "/agent/register", 'A', 'R'),
    ("POST", "/agent/heartbeat", 'A', 'R'),
    ("POST", "/agent/result", 'A', 'R'),
    ("GET", "/agent/artifact/{digest}", 'A', 'R'),
    ("GET", "/agent/source/{digest}", 'A', 'R'),
    ("GET", "/agent/providers/{digest}", 'A', 'R'),
    ("GET", "/health/accumulators", 'A', 'R'),
    ("GET", "/health/reactors", 'A', 'R'),
    ("POST", "/health/reactors/{name}/fire", 'A', 'R'),
    ("GET", "/health/reactors/{name}/fires", 'A', 'R'),
    ("GET", "/health/reactors/{name}/fires/timeseries", 'A', 'R'),
    ("POST", "/health/accumulators/{name}/inject", 'A', 'R'),
    ("GET", "/health/reactors/{name}/interface", 'A', 'R'),
    ("GET", "/health/accumulators/{name}/interface", 'A', 'R'),
    ("GET", "/health/graphs", 'A', 'R'),
    ("GET", "/health/graphs/{name}", 'A', 'R'),
];

fn old_decision(role: &str, tenant: Option<&str>, flag: bool, scope: char, level: char) -> bool {
    let level_ok = match level {
        'R' => true,
        'W' => flag || role == "admin" || role == "write",
        'A' => flag || role == "admin",
        _ => unreachable!(),
    };
    match scope {
        'P' => flag,
        'T' => (flag || tenant == Some("acme")) && level_ok,
        'A' => level_ok,
        _ => unreachable!(),
    }
}

/// `read`, `write` and `admin` grant what they granted before, on each route of
/// the old table and for each shape of key. The exceptions:
/// - the agent routes, which the key of a person no longer passes;
/// - reactor fire and accumulator inject, which `read` no longer passes.
#[test]
fn parity_with_the_ordered_levels_minus_the_listed_exceptions() {
    let table = build_authz_table();
    assert_eq!(OLD_TABLE.len(), 81);
    let mut exceptions = 0;
    for (method, path, scope, level) in OLD_TABLE {
        let method = Method::from_bytes(method.as_bytes()).unwrap();
        let full = format!("/v1{path}");
        let row = table
            .get(&method, &full)
            .unwrap_or_else(|| panic!("{method} {full} lost its row"));
        let Need::Permission(need) = row.need else {
            panic!("{method} {full} names no permission");
        };
        assert_eq!(row.credential, Credential::Bearer, "{method} {full}");
        let agent_route = path.starts_with("/agent/");
        let now_write = matches!(
            *path,
            "/health/reactors/{name}/fire" | "/health/accumulators/{name}/inject"
        );
        for flag in [false, true] {
            for role in ["read", "write", "admin"] {
                for tenant in [None, Some("acme"), Some("public")] {
                    let old = old_decision(role, tenant, flag, *scope, *level);
                    let expected = if agent_route {
                        false
                    } else if now_write {
                        old && (flag || role != "read")
                    } else {
                        old
                    };
                    if expected != old {
                        exceptions += 1;
                    }
                    let new = evaluate(&principal(role, tenant, flag), &resolved(row.scope), need)
                        .is_permit();
                    assert_eq!(
                        new, expected,
                        "{method} {full}: role {role}, tenant {tenant:?}, flag {flag}"
                    );
                }
            }
        }
    }
    // 6 agent routes x 18 keys, and 2 routes x the 3 `read` keys with no flag.
    assert_eq!(exceptions, 6 * 18 + 2 * 3);
}

// ----- the agent role -----

#[test]
fn an_agent_key_passes_the_agent_set_and_nothing_else() {
    let table = build_authz_table();
    let agent = principal("agent", Some("acme"), false);
    let mut passed: Vec<String> = Vec::new();
    for r in table.rows() {
        let need = match r.row.need {
            Need::Permission(p) => p,
            // The delivery stream: checked by recipient below.
            Need::ByRecipient | Need::Nothing => continue,
        };
        if evaluate(&agent, &resolved(r.row.scope), need).is_permit() {
            passed.push(format!("{} {}", r.method, r.path));
        }
    }
    passed.sort();
    assert_eq!(
        passed,
        vec![
            "GET /v1/agent/artifact/{digest}",
            "GET /v1/agent/providers/{digest}",
            "GET /v1/agent/python-vendor/{digest}",
            "GET /v1/agent/source/{digest}",
            "POST /v1/agent/heartbeat",
            "POST /v1/agent/key",
            "POST /v1/agent/keys",
            "POST /v1/agent/register",
            "POST /v1/agent/result",
            "POST /v1/agent/undecodable",
            "POST /v1/auth/ws-ticket",
        ]
    );
}

#[test]
fn a_delivery_stream_asks_for_the_permission_of_its_recipient() {
    assert_eq!(
        permission_for_recipient("agent:6f1c"),
        Some(Permission::AgentAct)
    );
    assert_eq!(
        permission_for_recipient("exec_events:42"),
        Some(Permission::ExecutionsRead)
    );
    assert_eq!(
        permission_for_recipient("ops_metrics:global"),
        Some(Permission::OpsRead)
    );
    for unknown in ["", "agent", "other:1", ":x", "Agent:1"] {
        assert_eq!(permission_for_recipient(unknown), None, "{unknown:?}");
    }
    // An agent takes an agent stream and no other; a reader the reverse.
    let agent = AuthenticatedKey {
        key_id: uuid::Uuid::nil(),
        name: "a".into(),
        permissions: "agent".into(),
        tenant_id: Some("acme".into()),
        is_admin: false,
        max_priority: None,
        expires_at: None,
        renewed_from: None,
    };
    let reader = AuthenticatedKey {
        permissions: "read".into(),
        ..agent.clone()
    };
    let bootstrap = AuthenticatedKey {
        permissions: "admin".into(),
        tenant_id: None,
        is_admin: true,
        ..agent.clone()
    };
    assert!(authorize_caller(&agent, Permission::AgentAct).is_permit());
    assert!(!authorize_caller(&agent, Permission::ExecutionsRead).is_permit());
    assert!(!authorize_caller(&agent, Permission::OpsRead).is_permit());
    assert!(!authorize_caller(&reader, Permission::AgentAct).is_permit());
    assert!(authorize_caller(&reader, Permission::ExecutionsRead).is_permit());
    assert!(!authorize_caller(&bootstrap, Permission::AgentAct).is_permit());
    assert!(authorize_caller(&bootstrap, Permission::OpsRead).is_permit());
}

// ----- limits -----

#[test]
fn a_principal_carries_the_limits_of_its_role() {
    assert_eq!(
        principal("read", Some("acme"), false).limits.max_priority,
        None
    );
    assert_eq!(
        principal("agent", Some("acme"), false).limits.max_priority,
        None
    );
    assert_eq!(
        principal("write", Some("acme"), false).limits.max_priority,
        Some(5)
    );
    assert_eq!(
        principal("admin", Some("acme"), false).limits.max_priority,
        Some(0)
    );
    assert_eq!(
        principal("owner", Some("acme"), false).limits,
        Limits::default()
    );
    assert_eq!(principal("read", None, true).limits.max_priority, Some(0));
    assert_eq!(
        principal("write", None, false)
            .limits
            .get(LimitKind::MaxPriority),
        Some(5)
    );
    // A row can ask for a limit; the handler reads it from the `Grant`.
    let row = Row::tenant(Permission::WorkflowsRun).limit(LimitKind::MaxPriority);
    assert_eq!(row.limit, Some(LimitKind::MaxPriority));
    assert_eq!(Row::tenant(Permission::WorkflowsRun).limit, None);
}

// ----- the table -----

#[test]
fn the_table_is_sound_and_every_permission_has_a_route() {
    let table = build_authz_table();
    assert_eq!(table.faults(), Vec::<String>::new());
    // 81 rows before CLOACINA-T-1055 (76, and the five backfill routes of
    // CLOACINA-T-1020), `POST /v1/agent/keys`, three WebSockets and seven
    // public routes; the three trusted key routes of CLOACINA-T-1061;
    // `POST /v1/agent/undecodable` of CLOACINA-T-1058;
    // `GET /v1/agent/python-vendor/{digest}` of CLOACINA-T-1073;
    // `GET /v1/packages/needs-new-build` of CLOACINA-T-1085;
    // `PATCH /v1/tenants/{tenant_id}/keys/{key_id}` of CLOACINA-T-1123;
    // the task output route of CLOACINA-T-1091; the run cancel of
    // CLOACINA-T-1166; the two settings routes of CLOACINA-T-1372; the
    // three package source routes of CLOACINA-T-1483; the run context
    // route of CLOACINA-T-1507; `GET /v1/tenants-file` of
    // CLOACINA-T-1515; the public sign-in methods route of
    // CLOACINA-T-1522; the version detail of CLOACINA-T-1576; the
    // memberships route of CLOACINA-T-1598; `POST /v1/agent/key` of
    // CLOACINA-T-1488; the three priority limit routes of CLOACINA-T-1813.
    assert_eq!(table.len(), 115);
    for permission in Permission::ALL {
        let by_row = table
            .rows()
            .iter()
            .any(|r| r.row.need == Need::Permission(permission));
        let by_recipient = ["agent:1", "exec_events:1", "ops_metrics:global"]
            .iter()
            .any(|r| permission_for_recipient(r) == Some(permission));
        assert!(by_row || by_recipient, "{} has no route", permission.name());
    }
    let names: std::collections::HashSet<_> = Permission::ALL.iter().map(|p| p.name()).collect();
    assert_eq!(names.len(), Permission::ALL.len());
}

#[test]
fn the_table_names_the_rows_this_task_changed() {
    let table = build_authz_table();
    let row = |m: Method, p: &str| *table.get(&m, p).unwrap_or_else(|| panic!("{m} {p}"));
    // CLOACINA-T-1040: the key top-up has a row.
    assert_eq!(
        row(Method::POST, "/v1/agent/keys").need,
        Need::Permission(Permission::AgentAct)
    );
    // The WebSockets have rows and take a ticket.
    for path in [
        "/v1/ws/accumulator/{name}",
        "/v1/ws/reactor/{name}",
        "/v1/ws/delivery/{recipient}",
    ] {
        assert_eq!(
            row(Method::GET, path).credential,
            Credential::BearerOrTicket
        );
    }
    assert_eq!(
        row(Method::GET, "/v1/ws/accumulator/{name}").need,
        Need::Permission(Permission::AccumulatorsInject)
    );
    assert_eq!(
        row(Method::GET, "/v1/ws/delivery/{recipient}").need,
        Need::ByRecipient
    );
    // No REST route takes a ticket.
    for r in table.rows() {
        if !r.path.starts_with("/v1/ws/") {
            assert_ne!(r.row.credential, Credential::BearerOrTicket, "{}", r.path);
        }
    }
    assert_eq!(
        row(Method::POST, "/v1/health/reactors/{name}/fire").need,
        Need::Permission(Permission::ReactorsOperate)
    );
    assert_eq!(
        row(Method::POST, "/v1/health/accumulators/{name}/inject").need,
        Need::Permission(Permission::AccumulatorsInject)
    );
    assert_eq!(table.get(&Method::GET, "/v1/totally/unknown"), None);
}

/// CLOACINA-A-0018: the tenant admin manages the trusted keys of its tenant,
/// and a platform admin manages those of each tenant. No other role does.
#[test]
fn trusted_keys_are_for_the_tenant_admin_and_the_platform_admin() {
    let p = Permission::TrustedKeysManage;
    assert_eq!(p.name(), "trusted_keys.manage");
    assert!(Role::Admin.grants(p));
    for role in [Role::Read, Role::Write, Role::Agent] {
        assert!(!role.grants(p), "{} holds {}", role.as_str(), p.name());
    }

    let table = build_authz_table();
    for (method, path, audit) in [
        (
            Method::POST,
            "/v1/tenants/{tenant_id}/trusted-keys",
            Some(actions::TRUSTED_KEY_ADD),
        ),
        (Method::GET, "/v1/tenants/{tenant_id}/trusted-keys", None),
        (
            Method::DELETE,
            "/v1/tenants/{tenant_id}/trusted-keys/{key_id}",
            Some(actions::TRUSTED_KEY_REVOKE),
        ),
    ] {
        let row = table
            .get(&method, path)
            .unwrap_or_else(|| panic!("{method} {path} has no row"));
        assert_eq!(row.scope, Scope::TenantPath, "{method} {path}");
        assert_eq!(row.need, Need::Permission(p), "{method} {path}");
        assert_eq!(row.credential, Credential::Bearer, "{method} {path}");
        match (row.audit, audit) {
            (Audit::Action { action, .. }, Some(want)) => assert_eq!(action, want),
            (Audit::Read, None) => {}
            (got, _) => panic!("{method} {path}: audit {got:?}"),
        }
    }

    // The path names the tenant `acme`.
    let scope = ResolvedScope::Tenant("acme".into());
    let permit = |role: &str, tenant: Option<&str>, flag: bool| {
        evaluate(&principal(role, tenant, flag), &scope, p).is_permit()
    };
    assert!(permit("admin", Some("acme"), false));
    // A platform admin, for any tenant, whatever its role string.
    assert!(permit("admin", None, true));
    assert!(permit("read", Some("other"), true));
    // The admin of another tenant, and a key with no tenant.
    assert!(!permit("admin", Some("other"), false));
    assert!(!permit("admin", None, false));
    for role in ["read", "write", "agent", "owner"] {
        assert!(!permit(role, Some("acme"), false), "{role}");
    }
}

/// CLOACINA-T-1372: the settings of a tenant are for its tenant admin and a
/// platform admin. No other role, and no other tenant, reads or sets them.
#[test]
fn tenant_settings_are_for_the_tenant_admin_and_the_platform_admin() {
    let p = Permission::SettingsManage;
    assert_eq!(p.name(), "settings.manage");
    assert!(Role::Admin.grants(p));
    for role in [Role::Read, Role::Write, Role::Agent] {
        assert!(!role.grants(p), "{} holds {}", role.as_str(), p.name());
    }

    let table = build_authz_table();
    for (method, path, audit) in [
        (Method::GET, "/v1/tenants/{tenant_id}/settings", None),
        (
            Method::PATCH,
            "/v1/tenants/{tenant_id}/settings",
            Some(actions::SETTINGS_SET),
        ),
        // CLOACINA-T-1483: the package sources.
        (Method::GET, "/v1/tenants/{tenant_id}/package-sources", None),
        (
            Method::PUT,
            "/v1/tenants/{tenant_id}/package-sources/{name}",
            Some(actions::PACKAGE_SOURCE_SET),
        ),
        (
            Method::DELETE,
            "/v1/tenants/{tenant_id}/package-sources/{name}",
            Some(actions::PACKAGE_SOURCE_DELETE),
        ),
    ] {
        let row = table
            .get(&method, path)
            .unwrap_or_else(|| panic!("{method} {path} has no row"));
        assert_eq!(row.scope, Scope::TenantPath, "{method} {path}");
        assert_eq!(row.need, Need::Permission(p), "{method} {path}");
        assert_eq!(row.credential, Credential::Bearer, "{method} {path}");
        match (row.audit, audit) {
            (Audit::Action { action, .. }, Some(want)) => assert_eq!(action, want),
            (Audit::Read, None) => {}
            (got, _) => panic!("{method} {path}: audit {got:?}"),
        }
    }

    let scope = ResolvedScope::Tenant("acme".into());
    let permit = |role: &str, tenant: Option<&str>, flag: bool| {
        evaluate(&principal(role, tenant, flag), &scope, p).is_permit()
    };
    assert!(permit("admin", Some("acme"), false));
    assert!(permit("admin", None, true));
    assert!(!permit("admin", Some("other"), false));
    for role in ["read", "write", "agent"] {
        assert!(!permit(role, Some("acme"), false), "{role}");
    }
}

#[test]
fn every_route_that_changes_state_names_its_audit_row() {
    let table = build_authz_table();
    let mut audited = 0;
    let mut unaudited = Vec::new();
    for r in table.rows() {
        match r.row.audit {
            Audit::Action { .. } => audited += 1,
            Audit::NoRow(why) => {
                assert!(!why.is_empty());
                unaudited.push(format!("{} {}", r.method, r.path));
            }
            Audit::Read => assert_eq!(r.method, Method::GET, "{}", r.path),
        }
    }
    // 32 before CLOACINA-T-1055 (29, and backfill create, cancel and
    // retry); plus reactor fire, accumulator inject,
    // the accumulator connect, agent register, agent key top-up, the two
    // logins and logout; the add and the revoke of a trusted key
    // (CLOACINA-T-1061); the key update (CLOACINA-T-1123); the run cancel
    // (CLOACINA-T-1166); the settings of a tenant (CLOACINA-T-1372); the
    // set and the removal of a package source (CLOACINA-T-1483); the
    // memberships of a login (CLOACINA-T-1598); the renewal of an agent key
    // (CLOACINA-T-1488); the set and the clear of a priority limit
    // (CLOACINA-T-1813).
    assert_eq!(audited, 51);
    unaudited.sort();
    assert_eq!(
        unaudited,
        vec![
            "POST /v1/agent/heartbeat",
            "POST /v1/agent/result",
            "POST /v1/agent/undecodable",
            "POST /v1/auth/refresh",
            "POST /v1/auth/ws-ticket",
        ]
    );
    // A row that forgets is a fault, so the server does not start.
    let mut bad = AuthzTable::default();
    bad.add(
        Method::POST,
        "/v1/tenants/{tenant_id}/things",
        Row::tenant(Permission::WorkflowsOperate),
    );
    assert_eq!(bad.faults().len(), 1);
    assert!(bad.faults()[0].contains("audit"));
}

/// CLOACINA-T-1789: a new route that administers something and leaves out
/// `audit_refusals` is a fault, so the server does not start.
#[test]
fn a_route_that_administers_audits_its_refusals() {
    assert_eq!(build_authz_table().faults(), Vec::<String>::new());
    for permission in Permission::ALL {
        let row = Row::tenant(permission).audit(actions::SECRET_CREATE, None);
        let mut table = AuthzTable::default();
        table.add(Method::POST, "/v1/tenants/{tenant_id}/things", row);
        assert_eq!(
            table.faults().iter().any(|f| f.contains("refusals")),
            permission.administers(),
            "{}",
            permission.name()
        );
        let mut table = AuthzTable::default();
        let row = row.audit_refusals();
        table.add(Method::POST, "/v1/tenants/{tenant_id}/things", row);
        assert_eq!(table.faults(), Vec::<String>::new());
    }
}

#[test]
fn a_row_that_contradicts_itself_is_a_fault() {
    let mut t = AuthzTable::default();
    t.add(Method::GET, "/v1/a", Row::tenant(Permission::WorkflowsRead));
    t.add(Method::GET, "/v1/b/{name}", Row::by_recipient());
    t.add(
        Method::DELETE,
        "/v1/c/{name}",
        Row::caller(Permission::WorkflowsOperate).audit(actions::KEY_REVOKE, Some("key_id")),
    );
    t.add(Method::GET, "/v1/d", Row::public().ticket());
    t.add(Method::GET, "/v1/d", Row::public());
    let faults = t.faults();
    assert_eq!(faults.len(), 5, "{faults:?}");
}

// ----- the start-up check -----

async fn nothing() {}

/// The table for a router of two routes.
fn small_table() -> AuthzTable {
    let mut t = AuthzTable::default();
    t.add(Method::GET, "/health", Row::public());
    t.add(
        Method::GET,
        "/v1/tenants/{tenant_id}/workflows",
        Row::tenant(Permission::WorkflowsRead),
    );
    t
}

#[test]
fn a_route_with_no_row_fails_the_start_up_check() {
    let table = small_table();
    let top = RouteSet::<()>::new("").get("/health", nothing);
    let v1 = RouteSet::<()>::new("/v1").get("/tenants/{tenant_id}/workflows", nothing);
    let mut registered = top.registered().to_vec();
    registered.extend_from_slice(v1.registered());
    assert_eq!(check_coverage(&registered, &table), Ok(()));

    // A new route, and nobody gave it a row.
    let v1 = v1.post("/tenants/{tenant_id}/things", nothing);
    let mut registered = top.registered().to_vec();
    registered.extend_from_slice(v1.registered());
    let err = check_coverage(&registered, &table).unwrap_err();
    assert_eq!(
        err.routes_without_row,
        vec!["POST /v1/tenants/{tenant_id}/things"]
    );
    assert!(err.rows_without_route.is_empty());
    assert!(
        err.to_string()
            .contains("route with no row: POST /v1/tenants/{tenant_id}/things")
    );

    // The same path with another method is another route.
    let v1 = RouteSet::<()>::new("/v1").delete("/tenants/{tenant_id}/workflows", nothing);
    let err = check_coverage(v1.registered(), &table).unwrap_err();
    assert_eq!(
        err.routes_without_row,
        vec!["DELETE /v1/tenants/{tenant_id}/workflows"]
    );
}

#[test]
fn a_row_with_no_route_fails_the_start_up_check() {
    let table = small_table();
    let top = RouteSet::<()>::new("").get("/health", nothing);
    let err = check_coverage(top.registered(), &table).unwrap_err();
    assert!(err.routes_without_row.is_empty());
    assert_eq!(
        err.rows_without_route,
        vec!["GET /v1/tenants/{tenant_id}/workflows"]
    );
}

#[test]
fn the_start_up_check_refuses_a_bad_row() {
    let mut table = small_table();
    table.add(
        Method::PUT,
        "/v1/tenants/{tenant_id}/things",
        Row::tenant(Permission::WorkflowsOperate),
    );
    let set = RouteSet::<()>::new("")
        .get("/health", nothing)
        .get("/v1/tenants/{tenant_id}/workflows", nothing)
        .put("/v1/tenants/{tenant_id}/things", nothing);
    let err = check_coverage(set.registered(), &table).unwrap_err();
    assert!(err.routes_without_row.is_empty() && err.rows_without_route.is_empty());
    assert_eq!(err.faults.len(), 1);
}

/// The handlers' own annotations make the OpenAPI document. This test is a
/// second net under the start-up check.
#[test]
fn every_documented_route_has_a_row() {
    use utoipa::OpenApi;

    let table = build_authz_table();
    let doc = crate::openapi::ApiDoc::openapi();
    let mut missing = Vec::new();
    for (path, item) in doc.paths.paths.iter() {
        for (method, op) in [
            (Method::GET, &item.get),
            (Method::POST, &item.post),
            (Method::PUT, &item.put),
            (Method::DELETE, &item.delete),
            (Method::PATCH, &item.patch),
        ] {
            if op.is_some() && table.get(&method, path).is_none() {
                missing.push(format!("{method} {path}"));
            }
        }
    }
    missing.sort();
    assert!(
        missing.is_empty(),
        "documented routes with no row:\n  {}",
        missing.join("\n  ")
    );
}

// ----- the docs -----

const DOC_START: &str = "<!-- authz-table:start (generated from crates/cloacina-server/src/routes/authz.rs; do not edit) -->";
const DOC_END: &str = "<!-- authz-table:end -->";

/// The tables of the authorization reference page are the tables that this
/// file renders. To write the page again after a change to the table, run:
/// `CLOACINA_UPDATE_AUTHZ_DOC=1 cargo test -p cloacina-server --lib the_authorization_reference_page`
#[test]
fn the_authorization_reference_page_holds_the_generated_tables() {
    let page_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/src/content/docs/reference/authorization.md");
    let page = std::fs::read_to_string(&page_path).expect("the authorization reference page");
    let start = page.find(DOC_START).expect("the start marker") + DOC_START.len();
    let end = page.find(DOC_END).expect("the end marker");
    let want = format!("\n\n{}\n", render_markdown(&build_authz_table()));
    if page[start..end] == want {
        return;
    }
    if std::env::var("CLOACINA_UPDATE_AUTHZ_DOC").is_ok() {
        let new = format!("{}{}{}", &page[..start], want, &page[end..]);
        std::fs::write(&page_path, new).expect("write the page");
        return;
    }
    panic!(
        "the tables of {} differ from the authorization table. Run:\n  \
         CLOACINA_UPDATE_AUTHZ_DOC=1 cargo test -p cloacina-server --lib the_authorization_reference_page",
        page_path.display()
    );
}

#[test]
fn the_rendered_tables_name_every_permission_and_route() {
    let table = build_authz_table();
    let text = render_markdown(&table);
    for p in Permission::ALL {
        assert!(text.contains(&format!("| `{}` |", p.name())));
    }
    for r in table.rows() {
        assert!(text.contains(&format!("| {} | `{}` |", r.method, r.path)));
    }
    assert!(text.contains("| `agent.act` |"));
    assert!(text.contains("| POST | `/v1/agent/heartbeat` | caller's key | `agent.act` | none: "));
}

/// The role that the actuator mints is the one role that can act as an agent.
#[test]
fn minted_keys_have_the_agent_role() {
    let role = Role::parse(crate::actuator::docker::AGENT_KEY_ROLE).expect("a known role");
    assert_eq!(role, Role::Agent);
    assert!(role.grants(Permission::AgentAct));
    assert!(!role.grants(Permission::WorkflowsRead));
}
