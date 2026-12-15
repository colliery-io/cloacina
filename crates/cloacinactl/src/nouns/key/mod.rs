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

//! `cloacinactl key <verb>`: create, list and revoke API keys, and set the
//! highest priority that a key can set. It uses the key routes of the
//! server.

use clap::{Args, Subcommand, ValueEnum};

use crate::nouns::config::CloacinaConfig;
use crate::shared::client::CliClient;
use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;
use crate::shared::render;
use crate::{GlobalOpts, OutputFormat};

mod tenant_key;

#[derive(Args)]
pub(crate) struct KeyCmd {
    #[command(subcommand)]
    verb: KeyVerb,
}

#[derive(Copy, Clone, Debug, ValueEnum)]
pub(crate) enum Role {
    Admin,
    Write,
    Read,
    /// Act as an execution agent, and nothing else.
    Agent,
}

#[derive(Subcommand)]
enum KeyVerb {
    /// Create an API key. With `--tenant <name>`, a key of that tenant
    /// (`POST /v1/tenants/{name}/keys`); without it, a key of `public`
    /// (`POST /v1/auth/keys`).
    Create {
        /// Human-readable name/label for the key.
        name: String,
        #[arg(long, value_enum, default_value_t = Role::Read)]
        role: Role,
        /// Make a platform admin key: no tenant, role `admin` and the platform
        /// admin flag. Needs a platform admin key.
        #[arg(long, conflicts_with = "role")]
        platform_admin: bool,
        /// When the key expires: an RFC 3339 timestamp in the future, for
        /// example `2027-01-31T00:00:00Z`. Not set: the key does not expire.
        #[arg(long)]
        expires_at: Option<String>,
        /// The highest priority the key may set, 0 (the highest) to 10. Not
        /// set: the default of its role. Not on a `read` or `agent` key.
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=10))]
        max_priority: Option<u8>,
    },
    /// Set the highest priority a key of the tenant may set (`PATCH
    /// /v1/tenants/{tenant}/keys/{id}`). Applies to the key's next request and
    /// to the next run of each package and schedule it set a priority for.
    SetPriority {
        id: String,
        /// 0 (the highest) to 10.
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=10), required_unless_present = "clear")]
        max_priority: Option<u8>,
        /// Clear the key's own limit: the default of its role again.
        #[arg(long, conflicts_with = "max_priority")]
        clear: bool,
    },
    /// List API keys. With `--tenant <name>`, the keys of that tenant
    /// (`GET /v1/tenants/{name}/keys`); without it, every key
    /// (`GET /v1/auth/keys`, a platform admin route).
    List,
    /// Revoke an API key. With `--tenant <name>`, a key of that tenant
    /// (`DELETE /v1/tenants/{name}/keys/{id}`); without it,
    /// `DELETE /v1/auth/keys/{id}`, a platform admin route.
    Revoke {
        id: String,
        #[arg(long)]
        force: bool,
    },
}

impl KeyVerb {
    fn role_str(r: Role) -> &'static str {
        match r {
            Role::Admin => "admin",
            Role::Write => "write",
            Role::Read => "read",
            Role::Agent => "agent",
        }
    }

    /// The body of `POST /v1/auth/keys`. A platform admin key has role
    /// `admin`.
    fn create_body(name: &str, role: Role, platform_admin: bool) -> serde_json::Value {
        if platform_admin {
            serde_json::json!({ "name": name, "role": "admin", "platform_admin": true })
        } else {
            serde_json::json!({ "name": name, "role": KeyVerb::role_str(role) })
        }
    }
}

/// The key routes of `key list` and `key revoke`: the routes of the tenant
/// with `--tenant <name>`, else the platform routes (CLOACINA-T-1199).
fn keys_path(tenant: Option<&str>) -> String {
    match tenant {
        Some(tenant) => tenant_key::tenant_keys_path(tenant),
        None => "/v1/auth/keys".to_string(),
    }
}

/// The refusal of `key create --platform-admin --tenant <name>`.
fn platform_admin_with_tenant(tenant: &str) -> CliError {
    CliError::UserError(format!(
        "--platform-admin makes a key with no tenant; it cannot be combined with --tenant \
         {tenant}"
    ))
}

impl KeyCmd {
    pub(crate) async fn run(self, globals: &GlobalOpts) -> Result<(), CliError> {
        let config = CloacinaConfig::load(&globals.home.join("config.toml"))?;
        let ctx = ClientContext::resolve(globals, &config).map_err(CliError::Other)?;
        let output = ctx.output;
        let tenant = ctx.tenant.clone();
        let client = CliClient::new(ctx)?;
        // CLOACINA-T-1140: `--tenant <name>` makes a key of that tenant.
        if let (
            KeyVerb::Create {
                name,
                role,
                platform_admin,
                expires_at,
                max_priority,
            },
            Some(tenant),
        ) = (&self.verb, tenant.as_deref())
        {
            // A platform admin key has no tenant (CLOACINA-T-1065). `--tenant`
            // is a global flag, so clap cannot refuse the pair.
            if *platform_admin {
                return Err(platform_admin_with_tenant(tenant));
            }
            return tenant_key::create(
                &client,
                tenant,
                name,
                KeyVerb::role_str(*role),
                expires_at.as_deref(),
                *max_priority,
                output,
            )
            .await;
        }

        match self.verb {
            KeyVerb::SetPriority {
                id,
                max_priority,
                clear,
            } => {
                let tenant = tenant.as_deref().unwrap_or("public");
                let limit = if clear { None } else { max_priority };
                let resp: serde_json::Value = client
                    .patch(
                        &format!("{}/{id}", tenant_key::tenant_keys_path(tenant)),
                        &serde_json::json!({ "max_priority": limit }),
                    )
                    .await?;
                render::object(&resp, output)
            }
            KeyVerb::Create {
                name,
                role,
                platform_admin,
                expires_at,
                max_priority,
            } => {
                let mut body = KeyVerb::create_body(&name, role, platform_admin);
                if let Some(at) = &expires_at {
                    body["expires_at"] = serde_json::Value::String(at.clone());
                }
                if let Some(limit) = max_priority {
                    body["max_priority"] = limit.into();
                }
                let resp: serde_json::Value = client.post("/v1/auth/keys", &body).await?;

                // One-time-only warning for human output.
                if matches!(output, OutputFormat::Table) {
                    let id = resp.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                    let plaintext = resp
                        .get("key")
                        .or_else(|| resp.get("secret"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("<none>");
                    println!("created key: {plaintext}");
                    println!("ID:          {id}");
                    let role = resp
                        .get("permissions")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?");
                    println!("role:        {role}");
                    if platform_admin {
                        println!("platform admin: yes");
                    }
                    if let Some(at) = resp.get("expires_at").and_then(|v| v.as_str()) {
                        println!("expires at:  {at}");
                    }
                    println!("NOTE: this is the only time the secret will be shown. Save it now.");
                    Ok(())
                } else {
                    render::object(&resp, output)
                }
            }
            KeyVerb::List => {
                // CLOACINA-T-1199: `--tenant <name>` lists the keys of that
                // tenant, a route a tenant admin may call.
                let path = keys_path(tenant.as_deref());
                let body: serde_json::Value = client.get(&path).await?;
                // CLOACINA-T-0594 unified `{items,total}` envelope — render::list reads
                // `items` (the old `.get("keys").unwrap_or(body)` swallow is gone).
                render::list(&body, output)
            }
            KeyVerb::Revoke { id, force } => {
                if !force {
                    crate::shared::client::confirm_destructive(&format!("revoke key {id}"))?;
                }
                client
                    .delete(&format!("{}/{id}", keys_path(tenant.as_deref())))
                    .await?;
                println!("revoked {id}");
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        key: KeyCmd,
    }

    /// CLOACINA-T-1065: `--platform-admin` asks for a platform admin key with
    /// role `admin`. Clap refuses it with `--role`.
    #[test]
    fn platform_admin_flag_sends_the_field_and_role_admin() {
        let cli = Cli::try_parse_from(["key", "create", "ops", "--platform-admin"]).unwrap();
        let KeyVerb::Create {
            name,
            role,
            platform_admin,
            ..
        } = cli.key.verb
        else {
            panic!("not a create");
        };
        assert!(platform_admin);
        assert_eq!(
            KeyVerb::create_body(&name, role, platform_admin),
            serde_json::json!({ "name": "ops", "role": "admin", "platform_admin": true })
        );

        assert!(
            Cli::try_parse_from(["key", "create", "ops", "--platform-admin", "--role", "read"])
                .is_err()
        );

        let cli = Cli::try_parse_from(["key", "create", "ci", "--role", "write"]).unwrap();
        let KeyVerb::Create {
            name,
            role,
            platform_admin,
            ..
        } = cli.key.verb
        else {
            panic!("not a create");
        };
        assert_eq!(
            KeyVerb::create_body(&name, role, platform_admin),
            serde_json::json!({ "name": "ci", "role": "write" })
        );
    }
}
