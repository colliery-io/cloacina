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

//! The check of the whole tenants file (CLOACINA-T-1512, design
//! CLOACINA-D-0023, section 3.2).
//!
//! One error refuses the whole file. The check does not stop at the first
//! error. It parses each tenant, pool, workflow secret and member on its
//! own, and lists every error with its place. In one pool, it gives the
//! first error only: the pool check of `PUT .../pools/{pool}` stops there.
//!
//! The checks are those of the API, so a file and the API accept the same
//! things:
//!
//! - a tenant name: [`cloacina::database::validate_tenant_name`], the check
//!   of `POST /v1/tenants`;
//! - two tenants of one Kubernetes namespace:
//!   [`namespace_holder`],
//!   over the other tenants of the file;
//! - a pool: [`settings::validate`] and
//!   `service_account_conflict`,
//!   the checks of `PUT .../pools/{pool}`.
//!
//! The check needs no database and no cluster. The loader checks the
//! tenants of the database too (CLOACINA-T-1515).

use std::collections::BTreeMap;

use cloacina_api_types::AgentPoolSettings;
use cloacina_api_types::resources::is_dns_label;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_yaml::Value;

use crate::actuator::kubernetes::{AgentResources, namespace_holder};
use crate::actuator::settings;
use crate::routes::pools::service_account_conflict;

use super::format::{API_VERSION, KIND, TenantEntry, TenantMember, TenantsFile, WorkflowSecret};

/// The longest name of a workflow secret: a DNS-1123 label.
const MAX_WORKFLOW_SECRET_NAME: usize = 63;

/// One error of a tenants file, with its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileError {
    /// The place: `(file)`, `apiVersion`, or a path such as
    /// `tenants[1].pools.etl`.
    pub path: String,
    /// The name of the tenant of the place, when the file gives it.
    pub tenant: Option<String>,
    /// What is wrong.
    pub message: String,
}

impl FileError {
    /// An error at `path`.
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            tenant: None,
            message: message.into(),
        }
    }

    fn of_tenant(
        path: impl Into<String>,
        tenant: Option<&str>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            tenant: tenant.map(str::to_string),
            ..Self::new(path, message)
        }
    }
}

impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.tenant {
            Some(tenant) => write!(f, "{} (tenant '{tenant}'): {}", self.path, self.message),
            None => write!(f, "{}: {}", self.path, self.message),
        }
    }
}

/// The file, with each tenant still as YAML. The check parses each tenant
/// on its own.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(rename = "apiVersion", default)]
    api_version: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    allow_empty: bool,
    #[serde(default)]
    tenants: Vec<Value>,
}

/// One tenant, with each pool and each workflow secret still as YAML.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTenant {
    name: String,
    #[serde(default)]
    max_agents: Option<u32>,
    #[serde(default)]
    refuse_dirty_packages: Option<bool>,
    #[serde(default)]
    max_priority: Option<u8>,
    #[serde(default)]
    pools: BTreeMap<String, Value>,
    #[serde(default)]
    workflow_secrets: Vec<Value>,
    #[serde(default)]
    members: Vec<Value>,
}

/// Parse `value` as `T`. The error names the field below `value` where the
/// parse failed, if any.
fn parse<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_path_to_error::deserialize(value).map_err(|e| {
        let path = e.path().to_string();
        if path == "." {
            e.into_inner().to_string()
        } else {
            format!("{path}: {}", e.into_inner())
        }
    })
}

/// Parse and check a tenants file. `defaults` are the server-wide agent
/// resources, as for `PUT .../pools/{pool}`.
///
/// Returns the file, or every error of it.
///
/// # Errors
///
/// Returns one `FileError` when the text is not YAML or not a mapping.
/// Otherwise returns each error that the checks find.
pub fn parse_and_validate(
    text: &str,
    defaults: &AgentResources,
) -> Result<TenantsFile, Vec<FileError>> {
    let value: Value = serde_yaml::from_str(text)
        .map_err(|e| vec![FileError::new("(file)", format!("not valid YAML: {e}"))])?;
    if !value.is_mapping() {
        return Err(vec![FileError::new(
            "(file)",
            "the file must be a YAML mapping with apiVersion, kind and tenants",
        )]);
    }
    let raw: RawFile = parse(value).map_err(|e| vec![FileError::new("(file)", e)])?;

    let mut errors = Vec::new();
    match raw.api_version.as_deref() {
        Some(API_VERSION) => {}
        Some(other) => errors.push(FileError::new(
            "apiVersion",
            format!("'{other}' is not a version this server reads; it reads '{API_VERSION}'"),
        )),
        None => errors.push(FileError::new(
            "apiVersion",
            format!("missing; set it to '{API_VERSION}'"),
        )),
    }
    match raw.kind.as_deref() {
        Some(KIND) => {}
        Some(other) => errors.push(FileError::new("kind", format!("'{other}' is not '{KIND}'"))),
        None => errors.push(FileError::new(
            "kind",
            format!("missing; set it to '{KIND}'"),
        )),
    }
    if raw.tenants.is_empty() && !raw.allow_empty {
        errors.push(FileError::new(
            "tenants",
            "the file declares no tenant; set allow_empty: true to declare none",
        ));
    }

    let mut tenants = Vec::with_capacity(raw.tenants.len());
    // The valid names of the tenants so far, with their place.
    let mut names: Vec<(String, String)> = Vec::new();
    for (i, value) in raw.tenants.into_iter().enumerate() {
        let path = format!("tenants[{i}]");
        let given_name = value
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string);
        match parse::<RawTenant>(value) {
            Err(e) => errors.push(FileError::of_tenant(&path, given_name.as_deref(), e)),
            Ok(raw) => {
                check_tenant_name(&path, &raw.name, &mut names, &mut errors);
                tenants.push(check_tenant(&path, raw, defaults, &mut errors));
            }
        }
    }

    if errors.is_empty() {
        Ok(TenantsFile {
            api_version: API_VERSION.to_string(),
            kind: KIND.to_string(),
            allow_empty: raw.allow_empty,
            tenants,
        })
    } else {
        Err(errors)
    }
}

/// Check the name of the tenant at `path`. The rules of `POST /v1/tenants`
/// apply. The name appears once in the file, and no other tenant of the
/// file has its Kubernetes namespace. `names` are the valid names before
/// it; the function adds a valid name.
fn check_tenant_name(
    path: &str,
    name: &str,
    names: &mut Vec<(String, String)>,
    errors: &mut Vec<FileError>,
) {
    let error = |message: String| FileError::of_tenant(path, Some(name), message);
    if let Err(e) = cloacina::database::validate_tenant_name(name) {
        errors.push(error(e.to_string()));
        return;
    }
    if let Some((first, _)) = names.iter().find(|(_, other)| other == name) {
        errors.push(error(format!(
            "the tenant '{name}' is named twice; it is first at {first}"
        )));
        return;
    }
    if let Some(other) = namespace_holder(name, names.iter().map(|(_, n)| n.as_str())) {
        let refusal = crate::routes::tenants::namespace_taken(name, other);
        errors.push(error(refusal.message));
        return;
    }
    names.push((path.to_string(), name.to_string()));
}

/// The pool fields that hold a Kubernetes quantity.
const QUANTITY_FIELDS: [&str; 4] = ["cpu_request", "memory_request", "cpu_limit", "memory_limit"];

/// A pool body with each quantity that the file gives as a YAML number
/// (`cpu_limit: 2`) as a string (`"2"`), the type of the API
/// (CLOACINA-T-1515). A person writes the file by hand, and YAML reads `2`
/// as a number. The pool check then checks the string, as for the API.
fn quantities_as_strings(mut value: Value) -> Value {
    if let Value::Mapping(map) = &mut value {
        for field in QUANTITY_FIELDS {
            if let Some(slot) = map.get_mut(field)
                && let Value::Number(n) = slot
            {
                *slot = Value::String(n.to_string());
            }
        }
    }
    value
}

/// Check the fields, the pools and the workflow secrets of one tenant, and
/// return it.
fn check_tenant(
    path: &str,
    raw: RawTenant,
    defaults: &AgentResources,
    errors: &mut Vec<FileError>,
) -> TenantEntry {
    let name = raw.name.as_str();
    if let Some(limit) = raw.max_priority
        && let Err(e) = cloacina_api_types::validate_priority(i64::from(limit))
    {
        errors.push(FileError::of_tenant(
            path,
            Some(name),
            format!("max_priority: {e}"),
        ));
    }
    let mut pools: Vec<(String, AgentPoolSettings)> = Vec::with_capacity(raw.pools.len());
    for (pool, value) in raw.pools {
        let pool_path = format!("{path}.pools.{pool}");
        let error = |message: String| FileError::of_tenant(&pool_path, Some(name), message);
        // `default:` with no body is a pool with no settings.
        let value = if value.is_null() {
            Value::Mapping(Default::default())
        } else {
            quantities_as_strings(value)
        };
        let body = match parse::<AgentPoolSettings>(value) {
            Ok(body) => body,
            Err(e) => {
                errors.push(error(e));
                continue;
            }
        };
        if let Err(e) = settings::validate(&pool, &body, defaults) {
            errors.push(error(e));
        } else if let Some(conflict) = service_account_conflict(&pools, &pool, &body) {
            errors.push(error(conflict));
        }
        pools.push((pool, body));
    }

    let mut secrets: Vec<WorkflowSecret> = Vec::with_capacity(raw.workflow_secrets.len());
    for (k, value) in raw.workflow_secrets.into_iter().enumerate() {
        let secret_path = format!("{path}.workflow_secrets[{k}]");
        match parse::<WorkflowSecret>(value) {
            Err(e) => errors.push(FileError::of_tenant(&secret_path, Some(name), e)),
            Ok(secret) => {
                for problem in workflow_secret_problems(&secret, &secrets) {
                    errors.push(FileError::of_tenant(&secret_path, Some(name), problem));
                }
                secrets.push(secret);
            }
        }
    }

    let mut members: Vec<TenantMember> = Vec::with_capacity(raw.members.len());
    for (k, value) in raw.members.into_iter().enumerate() {
        let member_path = format!("{path}.members[{k}]");
        match parse::<TenantMember>(value) {
            Err(e) => errors.push(FileError::of_tenant(&member_path, Some(name), e)),
            Ok(member) => {
                for problem in member_problems(&member, &members) {
                    errors.push(FileError::of_tenant(&member_path, Some(name), problem));
                }
                members.push(member);
            }
        }
    }

    TenantEntry {
        name: raw.name,
        max_agents: raw.max_agents,
        refuse_dirty_packages: raw.refuse_dirty_packages,
        max_priority: raw.max_priority,
        pools: pools.into_iter().collect(),
        workflow_secrets: secrets,
        members,
    }
}

/// The longest email address (RFC 5321: a path of 256 octets, less the
/// angle brackets).
const MAX_EMAIL: usize = 254;

/// A plain check of an email address, not the whole of RFC 5322. The rules:
///
/// - one `@`;
/// - before it, 1 to 64 characters, with no space, control character, `@`,
///   `<`, `>`, `,`, `;` or `"`;
/// - after it, DNS labels and at least one `.`;
/// - a label has letters, digits and `-`, 63 characters at most, and no `-`
///   at an end;
/// - [`MAX_EMAIL`] characters at most.
///
/// The IdP sends the address. This check finds a typing error in the file.
fn email_problem(email: &str) -> Option<&'static str> {
    if email.len() > MAX_EMAIL {
        return Some("is longer than 254 characters");
    }
    let Some((local, domain)) = email.split_once('@') else {
        return Some("has no '@'");
    };
    if local.is_empty() || local.len() > 64 {
        return Some("has a part before '@' that is empty or longer than 64 characters");
    }
    if local
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "@<>,;\"".contains(c))
    {
        return Some("has a space or a character that an address cannot have before '@'");
    }
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    if !domain.contains('.') || !domain.split('.').all(label_ok) {
        return Some("has a domain that is not a DNS name with a '.'");
    }
    None
}

/// What is wrong with one member. `before` are the members of the tenant
/// before it.
fn member_problems(member: &TenantMember, before: &[TenantMember]) -> Vec<String> {
    let mut problems = Vec::new();
    let email = &member.email;
    if let Some(why) = email_problem(email) {
        problems.push(format!("email: '{email}' {why}"));
    } else if let Some(k) = before
        .iter()
        .position(|b| b.email.eq_ignore_ascii_case(email))
    {
        problems.push(format!(
            "email: '{email}' is given twice in the tenant; it is first at members[{k}]"
        ));
    }
    // The roles of an OIDC rule (`oidc.rs`, `MappingPolicy::check`).
    if !crate::routes::authz::Role::parse(&member.role).is_some_and(|r| r.is_for_people()) {
        problems.push(format!(
            "role: '{}' is not read, write or admin",
            member.role
        ));
    }
    // The priority limit of an OIDC rule (`oidc.rs`, `parse_rule_limit`).
    if let Some(limit) = member.max_priority
        && let Err(e) = cloacina_api_types::validate_priority(i64::from(limit))
    {
        problems.push(format!("max_priority: {e}"));
    }
    problems
}

/// What is wrong with one workflow secret. `before` are the entries of the
/// tenant before it.
fn workflow_secret_problems(secret: &WorkflowSecret, before: &[WorkflowSecret]) -> Vec<String> {
    let mut problems = Vec::new();
    let name = &secret.name;
    if !is_dns_label(name) || name.len() > MAX_WORKFLOW_SECRET_NAME {
        problems.push(format!(
            "name: '{name}' is not a DNS-1123 label (lowercase letters, digits and '-', \
             {MAX_WORKFLOW_SECRET_NAME} characters at most, a letter or a digit at each end)"
        ));
    } else if let Some(k) = before.iter().position(|b| &b.name == name) {
        problems.push(format!(
            "name: '{name}' is given twice in the tenant; it is first at workflow_secrets[{k}]"
        ));
    }
    if let Err(e) = settings::validate_secret_name("secret", &secret.secret) {
        problems.push(e);
    }
    if secret.packages.is_empty() {
        problems.push("packages: name at least one package".to_string());
    }
    for (p, package) in secret.packages.iter().enumerate() {
        if package.trim().is_empty() {
            problems.push(format!("packages[{p}]: the package name is empty"));
        }
    }
    problems
}
