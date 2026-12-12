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

//! Tests of the tenants file format and its check (CLOACINA-T-1512).

use cloacina_api_types::{AgentPoolSettings, AgentPoolSettingsInfo};

use super::*;

const VALID: &str = include_str!("testdata/valid.yaml");
const INVALID: &str = include_str!("testdata/invalid.yaml");
const POOL_BODY: &str = include_str!("testdata/pool-body.json");

fn check(text: &str) -> Result<TenantsFile, Vec<FileError>> {
    parse_and_validate(text, &AgentResources::default())
}

/// The errors of `text`, each as `path: message`. Panics when the file is
/// valid.
fn errors_of(text: &str) -> Vec<String> {
    match check(text) {
        Ok(file) => panic!("the file is valid: {file:?}"),
        Err(errors) => errors.iter().map(ToString::to_string).collect(),
    }
}

/// Assert that one error starts with `path` and holds `needle`.
#[track_caller]
fn assert_error(errors: &[String], path: &str, needle: &str) {
    assert!(
        errors.iter().any(|e| (e.starts_with(&format!("{path}:"))
            || e.starts_with(&format!("{path} (")))
            && e.contains(needle)),
        "no error at '{path}' with '{needle}' in {errors:#?}"
    );
}

/// A file with the head and the given tenants list (YAML text, indented by
/// two spaces).
fn file(tenants: &str) -> String {
    format!("apiVersion: cloacina.io/v1\nkind: Tenants\ntenants:\n{tenants}")
}

#[test]
fn a_valid_two_tenant_file_parses() {
    let parsed = check(VALID).expect("valid");
    assert_eq!(parsed.api_version, API_VERSION);
    assert_eq!(parsed.kind, KIND);
    assert!(!parsed.allow_empty);
    assert_eq!(parsed.tenants.len(), 2);

    let payments = &parsed.tenants[0];
    assert_eq!(payments.name, "payments");
    assert_eq!(payments.max_agents, Some(6));
    assert_eq!(payments.refuse_dirty_packages, Some(true));
    assert_eq!(
        payments.pools.keys().collect::<Vec<_>>(),
        vec!["default", "etl"]
    );
    assert_eq!(
        payments.pools["default"].secret_env,
        vec!["payments-shared"]
    );
    assert_eq!(
        payments.workflow_secrets,
        vec![WorkflowSecret {
            name: "orders-db".into(),
            secret: "orders-db-credentials".into(),
            packages: vec!["orders-etl".into()],
        }]
    );

    let analytics = &parsed.tenants[1];
    assert_eq!(analytics.name, "analytics");
    assert_eq!(analytics.max_agents, None);
    assert_eq!(
        analytics.pools.get("default"),
        Some(&AgentPoolSettings::default())
    );
    assert!(analytics.workflow_secrets.is_empty());
    assert_eq!(
        payments.members,
        vec![
            TenantMember {
                email: "robin@example.com".into(),
                role: "admin".into(),
                max_priority: None,
            },
            TenantMember {
                email: "sam@example.com".into(),
                role: "write".into(),
                max_priority: Some(2),
            },
        ]
    );
    assert!(analytics.members.is_empty());
}

/// One pool body works in the file, in `cloacinactl tenant pool set --file`
/// (which sends the JSON object of its file as it is) and in
/// `PUT .../pools/{pool}`. The answer of the pool routes gives the same JSON.
#[test]
fn a_pool_body_round_trips_between_the_file_the_cli_and_the_api() {
    let from_file = check(VALID).expect("valid").tenants[0].pools["etl"].clone();
    let cli_json: serde_json::Value = serde_json::from_str(POOL_BODY).unwrap();

    // The API body of the CLI file is the pool of the tenants file.
    let from_api: AgentPoolSettings = serde_json::from_value(cli_json.clone()).unwrap();
    assert_eq!(from_api, from_file);
    // The file's pool, sent to the API, is the CLI file field for field.
    assert_eq!(serde_json::to_value(&from_file).unwrap(), cli_json);
    // The answer of the pool routes carries the same JSON.
    let info: AgentPoolSettingsInfo = from_file.clone().into();
    assert_eq!(serde_json::to_value(&info).unwrap(), cli_json);
    // And the pool body, as YAML, parses back to the same settings.
    let yaml = serde_yaml::to_string(&from_file).unwrap();
    let back: AgentPoolSettings = serde_yaml::from_str(&yaml).unwrap();
    assert_eq!(back, from_file);
}

#[test]
fn the_typed_model_round_trips_through_yaml() {
    let parsed = check(VALID).expect("valid");
    let text = serde_yaml::to_string(&parsed).unwrap();
    assert_eq!(check(&text).expect("valid again"), parsed);
}

#[test]
fn a_yaml_syntax_error_is_refused() {
    let errors = errors_of("apiVersion: cloacina.io/v1\nkind: [Tenants\n");
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_error(&errors, "(file)", "line");
}

#[test]
fn a_file_that_is_not_a_mapping_is_refused() {
    let errors = errors_of("- name: payments\n");
    assert_error(&errors, "(file)", "");
}

#[test]
fn api_version_and_kind_are_required_and_checked() {
    let errors = errors_of("kind: Tenants\ntenants:\n  - name: a\n");
    assert_error(&errors, "apiVersion", "cloacina.io/v1");

    let errors = errors_of("apiVersion: cloacina.io/v2\nkind: Tenants\ntenants:\n  - name: a\n");
    assert_error(&errors, "apiVersion", "'cloacina.io/v2'");

    let errors = errors_of("apiVersion: cloacina.io/v1\nkind: Tenant\ntenants:\n  - name: a\n");
    assert_error(&errors, "kind", "Tenants");

    let errors = errors_of("apiVersion: cloacina.io/v1\ntenants:\n  - name: a\n");
    assert_error(&errors, "kind", "Tenants");
}

#[test]
fn unknown_fields_are_refused_at_every_level() {
    // The file.
    let errors = errors_of(&format!("{}extra: 1\n", file("  - name: a\n")));
    assert_error(&errors, "(file)", "unknown field `extra`");

    // A tenant.
    let errors = errors_of(&file("  - name: a\n    description: x\n"));
    assert_error(&errors, "tenants[0]", "unknown field `description`");

    // A pool.
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      default:\n        memry_limit: 1Gi\n",
    ));
    assert_error(
        &errors,
        "tenants[0].pools.default",
        "unknown field `memry_limit`",
    );

    // Inside a pool: an entry of secret_files and of extra_egress.
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      default:\n        secret_files:\n          - secret: s\n            mode: 0400\n",
    ));
    assert_error(&errors, "tenants[0].pools.default", "unknown field `mode`");
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      default:\n        extra_egress:\n          - cidr: 198.51.100.0/24\n            port: 1\n",
    ));
    assert_error(&errors, "tenants[0].pools.default", "unknown field `port`");

    // A member.
    let errors = errors_of(&file(
        "  - name: a\n    members:\n      - email: robin@example.com\n        role: read\n        team: x\n",
    ));
    assert_error(&errors, "tenants[0].members[0]", "unknown field `team`");

    // A workflow secret.
    let errors = errors_of(&file(
        "  - name: a\n    workflow_secrets:\n      - name: db\n        secret: db\n        packages: [p]\n        key: x\n",
    ));
    assert_error(
        &errors,
        "tenants[0].workflow_secrets[0]",
        "unknown field `key`",
    );
}

#[test]
fn tenant_names_follow_the_rules_of_tenant_create() {
    for (name, needle) in [
        ("public", "reserved"),
        ("cloacina_global", "reserved"),
        ("postgres", "reserved"),
        ("my-tenant", "invalid characters"),
        ("1abc", "start with a letter"),
        ("\"\"", "length"),
    ] {
        let errors = errors_of(&file(&format!("  - name: {name}\n")));
        assert_error(&errors, "tenants[0]", needle);
    }
}

#[test]
fn a_tenant_named_twice_is_refused() {
    let errors = errors_of(&file("  - name: acme\n  - name: zeta\n  - name: acme\n"));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_error(&errors, "tenants[2]", "tenants[0]");
}

#[test]
fn two_tenants_of_one_kubernetes_namespace_are_refused() {
    let errors = errors_of(&file("  - name: team_a\n  - name: team__a\n"));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_error(&errors, "tenants[1]", "cloacina-tenant-team-a");
}

#[test]
fn each_pool_is_checked_as_the_pool_route_checks_it() {
    // A pool other than `default` needs max_agents.
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      etl:\n        max_concurrency: 2\n",
    ));
    assert_error(&errors, "tenants[0].pools.etl", "max_agents");

    // A bad pool name.
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      Bad_Pool:\n        max_agents: 1\n",
    ));
    assert_error(&errors, "tenants[0].pools.Bad_Pool", "");

    // A reserved Secret (CLOACINA-T-1510).
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      default:\n        secret_env: [cloacina-agent-key]\n",
    ));
    assert_error(&errors, "tenants[0].pools.default", "reserved");

    // A quantity of the wrong type is a parse error of the pool.
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      default:\n        cpu_limit: 2\n",
    ));
    assert_error(&errors, "tenants[0].pools.default", "cpu_limit");
}

#[test]
fn two_pools_of_one_service_account_need_the_same_annotations() {
    let errors = errors_of(&file(concat!(
        "  - name: a\n    pools:\n",
        "      default:\n        service_account_name: sa\n",
        "        service_account_annotations: { k: one }\n",
        "      etl:\n        max_agents: 1\n        service_account_name: sa\n",
        "        service_account_annotations: { k: two }\n",
    )));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_error(&errors, "tenants[0].pools.etl", "'default'");

    // Two tenants may each have a ServiceAccount of one name: they are in
    // two namespaces.
    check(&file(concat!(
        "  - name: a\n    pools:\n      default:\n        service_account_name: sa\n",
        "        service_account_annotations: { k: one }\n",
        "  - name: b\n    pools:\n      default:\n        service_account_name: sa\n",
        "        service_account_annotations: { k: two }\n",
    )))
    .expect("valid");
}

#[test]
fn workflow_secrets_are_checked() {
    let entry = |name: &str, secret: &str, packages: &str| {
        format!("      - name: {name}\n        secret: {secret}\n        packages: {packages}\n")
    };
    let tenant = |entries: &str| file(&format!("  - name: a\n    workflow_secrets:\n{entries}"));

    let errors = errors_of(&tenant(&entry("orders_db", "db", "[p]")));
    assert_error(&errors, "tenants[0].workflow_secrets[0]", "name");

    let errors = errors_of(&tenant(&entry("db", "Not_A_Name", "[p]")));
    assert_error(&errors, "tenants[0].workflow_secrets[0]", "secret");

    let errors = errors_of(&tenant(&entry("db", "cloacina-agent-key", "[p]")));
    assert_error(&errors, "tenants[0].workflow_secrets[0]", "reserved");

    let errors = errors_of(&tenant(&entry("db", "db", "[]")));
    assert_error(&errors, "tenants[0].workflow_secrets[0]", "packages");

    let errors = errors_of(&tenant(&entry("db", "db", "[\"\"]")));
    assert_error(&errors, "tenants[0].workflow_secrets[0]", "packages");

    let errors = errors_of(&tenant(&format!(
        "{}{}",
        entry("db", "one", "[p]"),
        entry("db", "two", "[q]")
    )));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_error(&errors, "tenants[0].workflow_secrets[1]", "twice");

    // One name in two tenants is fine: a name is unique per tenant.
    check(&file(&format!(
        "  - name: a\n    workflow_secrets:\n{}  - name: b\n    workflow_secrets:\n{}",
        entry("db", "db", "[p]"),
        entry("db", "db", "[p]")
    )))
    .expect("valid");
}

#[test]
fn an_empty_tenant_list_needs_allow_empty() {
    let head = "apiVersion: cloacina.io/v1\nkind: Tenants\n";
    let errors = errors_of(&format!("{head}tenants: []\n"));
    assert_error(&errors, "tenants", "allow_empty");
    let errors = errors_of(head);
    assert_error(&errors, "tenants", "allow_empty");

    let parsed = check(&format!("{head}allow_empty: true\ntenants: []\n")).expect("valid");
    assert!(parsed.allow_empty);
    assert!(parsed.tenants.is_empty());
    check(&format!("{head}allow_empty: true\n")).expect("valid");
}

/// One error does not hide the others: the check lists every error of the
/// file, each with its place.
#[test]
fn every_error_of_the_file_is_listed() {
    let errors = errors_of(INVALID);
    assert_error(
        &errors,
        "tenants[0].pools.default",
        "unknown field `memry_request`",
    );
    assert_error(&errors, "tenants[0].pools.etl", "max_agents");
    assert_error(&errors, "tenants[1]", "tenants[0]");
    assert_error(&errors, "tenants[3]", "namespace");
    assert_error(&errors, "tenants[4]", "reserved");
    assert_error(&errors, "tenants[4].workflow_secrets[0]", "name");
    assert_error(&errors, "tenants[4].workflow_secrets[0]", "packages");
    assert_error(&errors, "tenants[0].members[1]", "twice");
    assert_error(&errors, "tenants[0].members[1]", "role");
    assert_error(&errors, "tenants[0].members[1]", "max_priority");
    assert_eq!(errors.len(), 10, "{errors:#?}");
}

#[test]
fn a_file_that_cannot_be_read_is_one_error() {
    let errors = check_file(
        std::path::Path::new("/nonexistent/tenants.yaml"),
        &AgentResources::default(),
    )
    .unwrap_err();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].path, "(file)");
    assert!(errors[0].message.contains("cannot read"));
}

/// `pools` is a map: the check refuses a pool named twice in one tenant.
#[test]
fn a_pool_named_twice_is_refused() {
    let errors = errors_of(&file(
        "  - name: a\n    pools:\n      default: {}\n      default: {}\n",
    ));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_error(&errors, "(file)", "duplicate entry with key \"default\"");
}

/// The checks of a member (design CLOACINA-D-0023, note n-3). The email has
/// a plain syntax and appears once per tenant, without case. The role and
/// the priority limit are those of an OIDC rule.
#[test]
fn members_are_checked() {
    let member = |email: &str, role: &str, limit: &str| {
        format!("      - email: {email}\n        role: {role}\n{limit}")
    };
    let tenant = |members: &str| file(&format!("  - name: a\n    members:\n{members}"));

    for role in ["read", "write", "admin"] {
        check(&tenant(&member("robin@example.com", role, ""))).expect(role);
    }
    for limit in [0, 10] {
        check(&tenant(&member(
            "robin@example.com",
            "read",
            &format!("        max_priority: {limit}\n"),
        )))
        .expect("limit in range");
    }

    for email in [
        "robin",
        "\"@example.com\"",
        "robin@",
        "robin@example",
        "robin@exa_mple.com",
        "robin@-example.com",
        "rob in@example.com",
        "robin@example..com",
        "\"robin@a@example.com\"",
    ] {
        let errors = errors_of(&tenant(&member(email, "read", "")));
        assert_error(&errors, "tenants[0].members[0]", "email");
    }

    for role in ["owner", "Admin", "agent", "\"\""] {
        let errors = errors_of(&tenant(&member("robin@example.com", role, "")));
        assert_error(&errors, "tenants[0].members[0]", "role");
    }

    for limit in ["11", "-1", "300", "high"] {
        let errors = errors_of(&tenant(&member(
            "robin@example.com",
            "read",
            &format!("        max_priority: {limit}\n"),
        )));
        assert_error(&errors, "tenants[0].members[0]", "max_priority");
    }

    // The same email twice in one tenant, in another case.
    let errors = errors_of(&tenant(&format!(
        "{}{}",
        member("robin@example.com", "read", ""),
        member("ROBIN@Example.COM", "admin", "")
    )));
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_error(&errors, "tenants[0].members[1]", "twice");

    // The same email in two tenants is fine.
    check(&file(&format!(
        "  - name: a\n    members:\n{}  - name: b\n    members:\n{}",
        member("robin@example.com", "read", ""),
        member("robin@example.com", "admin", "")
    )))
    .expect("valid");
}
