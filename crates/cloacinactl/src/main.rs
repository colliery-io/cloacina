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

//! cloacinactl: the command-line interface of the Cloacina task
//! orchestration engine.
//!
//! The commands are strict noun-verb (`<noun> <verb>`). The runtime services
//! (`daemon`, `server`, `compiler`) have `start`, `stop`, `status` and
//! `health`. The other nouns (`package`, `workflow` and more) are client
//! commands. The top-level `status` is the one exception: it shows the daemon
//! and the server side by side.

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use std::path::PathBuf;
use std::process::ExitCode;

mod commands;
mod nouns;
mod shared;

use shared::error::CliError;

use nouns::{
    accumulator, audit, backfill, compiler, constructor, daemon, execution, graph, instance, key,
    package, reactor, secret, server, tenant, tenants_file, trigger, trusted_key, workflow,
};

/// cloacinactl — Cloacina task orchestration engine
#[derive(Parser)]
#[command(name = "cloacinactl")]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[command(flatten)]
    globals: GlobalOpts,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Args, Clone)]
pub struct GlobalOpts {
    /// Enable verbose logging
    #[arg(short, long, global = true)]
    pub verbose: bool,

    /// Cloacina home directory. Read from `CLOACINA_HOME` when the flag is not
    /// given.
    #[arg(long, global = true, env = "CLOACINA_HOME", default_value_os_t = default_home())]
    pub home: PathBuf,

    /// Named profile from `~/.cloacina/config.toml`.
    #[arg(long, global = true)]
    pub profile: Option<String>,

    /// Override the profile's server URL.
    #[arg(long, global = true)]
    pub server: Option<String>,

    /// Override the profile's API key (accepts `env:VAR` or `file:PATH`).
    #[arg(long, global = true)]
    pub api_key: Option<String>,

    /// Tenant of the commands that act on a tenant. Replaces the tenant of
    /// the profile; without both, `public`. With `config profile set`, the
    /// tenant to store in the profile.
    #[arg(long, global = true)]
    pub tenant: Option<String>,

    /// Shortcut for `-o json`.
    #[arg(long, global = true)]
    pub json: bool,

    /// Output format (default table).
    #[arg(short = 'o', long = "output", global = true, value_enum)]
    pub output: Option<OutputFormat>,

    /// Disable ANSI colors.
    #[arg(long, global = true)]
    pub no_color: bool,
}

#[derive(Copy, Clone, Debug, Default, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Table,
    Json,
    Yaml,
    /// One ID per line — useful for piping.
    Id,
}

impl GlobalOpts {
    pub fn effective_output(&self) -> OutputFormat {
        if self.json {
            OutputFormat::Json
        } else {
            self.output.unwrap_or_default()
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Daemon — lightweight local scheduler
    Daemon(daemon::DaemonCmd),

    /// Server — cloacina-server HTTP API
    Server(server::ServerCmd),

    /// Compiler — cloacina-compiler build service (start/stop/status/health)
    Compiler(compiler::CompilerCmd),

    /// Package — build, pack, upload, and inspect .cloacina archives
    Package(package::PackageCmd),

    /// Constructor — package a #[constructor] crate into a signed provider archive
    Constructor(constructor::ConstructorCmd),

    /// Workflow — named task DAGs registered in packages
    Workflow(workflow::WorkflowCmd),

    /// Graph — computation graphs loaded in the server (health + pause state)
    Graph(graph::GraphCmd),

    /// Reactor — operator manual fire (force-fire / fire-with typed input)
    Reactor(reactor::ReactorCmd),

    /// Accumulator — operator manual event inject (typed JSON)
    Accumulator(accumulator::AccumulatorCmd),

    /// Execution — runtime instances of a workflow
    Execution(execution::ExecutionCmd),

    /// Audit — who did what, when, in which tenant (admin key)
    Audit(audit::AuditCmd),

    /// Tenant — create/list/delete tenants (admin key)
    Tenant(tenant::TenantCmd),

    /// Tenants file — the state of the server's tenants file (admin key)
    TenantsFile(tenants_file::TenantsFileCmd),

    /// Key — API key lifecycle
    Key(key::KeyCmd),

    /// Secret — tenant secrets (encrypted; metadata-only reads)
    Secret(secret::SecretCmd),

    /// Trusted key — the keys a tenant trusts for package signing
    TrustedKey(trusted_key::TrustedKeyCmd),

    /// Instance — named, param-bound workflow instances
    Instance(instance::InstanceCmd),
    /// Backfill — load history: one run for each interval of a range
    Backfill(backfill::BackfillCmd),

    /// Trigger — registered event triggers
    Trigger(trigger::TriggerCmd),

    /// Composite status: daemon + server side by side.
    Status,

    /// Manage configuration (get/set/list values in ~/.cloacina/config.toml)
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },

    /// Administrative commands for managing the Cloacina system
    Admin {
        #[command(subcommand)]
        command: AdminCommands,
    },

    /// Emit a shell completion script (bash, zsh, fish, powershell).
    Completions {
        /// Target shell.
        shell: Shell,
    },

    /// Print the flag reference of this command as JSON and exit. `angreal
    /// docs flags` writes the reference pages of the docs from it.
    #[command(hide = true)]
    EmitFlags,
}

#[derive(Subcommand)]
enum ConfigCommands {
    /// Get a configuration value
    Get {
        /// Config key (e.g., "database_url", "daemon.poll_interval_ms")
        key: String,
    },

    /// Set a configuration value
    Set { key: String, value: String },

    /// List all configuration values
    List,

    /// Manage server-targeting profiles.
    Profile {
        #[command(subcommand)]
        command: ProfileCommands,
    },
}

#[derive(Subcommand)]
enum ProfileCommands {
    /// Upsert a profile by name. The global `--tenant` stores a tenant in
    /// the profile.
    Set {
        /// Profile name.
        name: String,
        /// Server URL.
        server: String,
        /// API key (raw, `env:VAR`, or `file:PATH`).
        #[arg(long)]
        api_key: String,
        /// Also set this profile as the default.
        #[arg(long)]
        default: bool,
    },
    /// List profiles; default marked with `*`.
    List,
    /// Set the default profile.
    Use { name: String },
    /// Remove a profile; clears default_profile if it was the default.
    Delete { name: String },
}

#[derive(Subcommand)]
enum AdminCommands {
    /// Clean up old execution events from the database. With `--tenant`,
    /// the events of that tenant's schema.
    CleanupEvents {
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,

        #[arg(long, default_value = "90d")]
        older_than: String,

        #[arg(long)]
        dry_run: bool,
    },
}

/// The home folder of the user. This function replaces the `dirs` crate
/// (CLOACINA-T-0942): cloacinactl used that crate only to find the home folder. It is
/// `pub(crate)`, because `commands::config` uses it too.
pub(crate) fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let var = "USERPROFILE";
    #[cfg(not(windows))]
    let var = "HOME";
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn default_home() -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cloacina")
}

/// Install the default rustls crypto provider of the process (aws-lc-rs).
///
/// CLOACINA-T-1030: a build of all the crates of the repository compiles
/// both ring and aws-lc-rs into rustls. With no process default, a `wss://`
/// connect panics when rustls must pick one. A second call does nothing.
fn install_default_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

#[tokio::main]
async fn main() -> ExitCode {
    // CLOACINA-T-1030: before any TLS client is built.
    install_default_crypto_provider();
    match run().await {
        Ok(()) => ExitCode::from(0),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

async fn run() -> std::result::Result<(), CliError> {
    let cli = Cli::parse();
    let config_path = cli.globals.home.join("config.toml");

    (match cli.command {
        Commands::Daemon(cmd) => cmd.run(&cli.globals).await,
        Commands::Server(cmd) => cmd.run(&cli.globals).await,
        Commands::Compiler(cmd) => cmd.run(&cli.globals).await,
        Commands::Graph(cmd) => return cmd.run(&cli.globals).await,
        Commands::Reactor(cmd) => return cmd.run(&cli.globals).await,
        Commands::Accumulator(cmd) => return cmd.run(&cli.globals).await,
        Commands::Package(cmd) => return cmd.run(&cli.globals).await,
        Commands::Constructor(cmd) => return cmd.run(&cli.globals).await,
        Commands::Workflow(cmd) => return cmd.run(&cli.globals).await,
        Commands::Execution(cmd) => return cmd.run(&cli.globals).await,
        Commands::Audit(cmd) => return cmd.run(&cli.globals).await,
        Commands::TenantsFile(cmd) => return cmd.run(&cli.globals).await,
        Commands::Tenant(cmd) => return cmd.run(&cli.globals).await,
        Commands::Key(cmd) => return cmd.run(&cli.globals).await,
        Commands::Secret(cmd) => return cmd.run(&cli.globals).await,
        Commands::TrustedKey(cmd) => return cmd.run(&cli.globals).await,
        Commands::Instance(cmd) => return cmd.run(&cli.globals).await,
        Commands::Backfill(cmd) => return cmd.run(&cli.globals).await,
        Commands::Trigger(cmd) => return cmd.run(&cli.globals).await,
        Commands::Status => return nouns::top_level_status(&cli.globals).await,

        Commands::Config { command } => match command {
            ConfigCommands::Get { key } => commands::config::run_get(&config_path, &key),
            ConfigCommands::Set { key, value } => {
                commands::config::run_set(&config_path, &key, &value)
            }
            ConfigCommands::List => commands::config::run_list(&config_path),
            ConfigCommands::Profile { command } => match command {
                ProfileCommands::Set {
                    name,
                    server,
                    api_key,
                    default,
                } => commands::config::run_profile_set(
                    &config_path,
                    &name,
                    &server,
                    &api_key,
                    // CLOACINA-T-1243: the global `--tenant`, so the
                    // subcommand defines no second `--tenant`.
                    cli.globals.tenant.as_deref(),
                    default,
                ),
                ProfileCommands::List => commands::config::run_profile_list(&config_path),
                ProfileCommands::Use { name } => {
                    commands::config::run_profile_use(&config_path, &name)
                }
                ProfileCommands::Delete { name } => {
                    commands::config::run_profile_delete(&config_path, &name)
                }
            },
        },

        Commands::EmitFlags => {
            cloacina::flag_reference::print_flag_reference(&Cli::command());
            Ok(())
        }

        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            let name = cmd.get_name().to_string();
            clap_complete::generate(shell, &mut cmd, name, &mut std::io::stdout());
            Ok(())
        }

        Commands::Admin { command } => {
            use tracing_subscriber::{EnvFilter, fmt, prelude::*};
            let filter = if cli.globals.verbose {
                EnvFilter::new("debug")
            } else {
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
            };
            tracing_subscriber::registry()
                .with(fmt::layer())
                .with(filter)
                .init();

            match command {
                AdminCommands::CleanupEvents {
                    database_url,
                    older_than,
                    dry_run,
                } => {
                    let db_url = commands::config::resolve_database_url(
                        database_url.as_deref(),
                        &config_path,
                    )?;
                    // CLOACINA-T-1223: the global `--tenant` names the schema.
                    commands::cleanup_events::run(
                        &db_url,
                        &older_than,
                        dry_run,
                        cli.globals.tenant.as_deref(),
                    )
                    .await
                }
            }
        }
    })
    .map_err(CliError::from)
}

#[cfg(test)]
mod profile_set_tests {
    use super::*;

    /// CLOACINA-T-1243: `config profile set ... --tenant <T>` parses, and
    /// the tenant is in the global options that `run` passes on.
    #[test]
    fn profile_set_takes_tenant() {
        let cli = Cli::try_parse_from([
            "cloacinactl",
            "config",
            "profile",
            "set",
            "acme",
            "http://192.0.2.10:8080",
            "--api-key",
            "env:ACME_KEY",
            "--tenant",
            "acme",
        ])
        .unwrap();
        assert_eq!(cli.globals.tenant.as_deref(), Some("acme"));
    }
}

#[cfg(test)]
mod profile_set_api_key_tests {
    use super::*;

    /// clap checks the whole command tree, and finds a duplicate argument name
    /// (CLOACINA-T-1239).
    #[test]
    fn command_tree_is_valid() {
        Cli::command().debug_assert();
    }

    /// CLOACINA-T-1239: `config profile set NAME URL --api-key KEY` stores
    /// the key in the profile.
    #[test]
    fn profile_set_stores_the_api_key() {
        let home = tempfile::TempDir::new().unwrap();
        let home_arg = home.path().to_str().unwrap().to_string();
        let cli = Cli::try_parse_from([
            "cloacinactl",
            "--home",
            &home_arg,
            "config",
            "profile",
            "set",
            "prod",
            "http://192.0.2.10:8080",
            "--api-key",
            "env:PROD_KEY",
        ])
        .unwrap();
        let config_path = cli.globals.home.join("config.toml");
        let Commands::Config {
            command:
                ConfigCommands::Profile {
                    command:
                        ProfileCommands::Set {
                            name,
                            server,
                            api_key,
                            default,
                        },
                },
        } = cli.command
        else {
            panic!("not a profile set command");
        };
        commands::config::run_profile_set(&config_path, &name, &server, &api_key, None, default)
            .unwrap();

        let config = commands::config::CloacinaConfig::load(&config_path).unwrap();
        let profile = &config.profiles["prod"];
        assert_eq!(profile.server, "http://192.0.2.10:8080");
        assert_eq!(profile.api_key, "env:PROD_KEY");
    }
}

#[cfg(test)]
mod crypto_provider_tests {
    /// CLOACINA-T-1030: after the first call of `main`, rustls has a default
    /// provider for the process, for any set of compiled backends. The WebSocket
    /// client calls `ClientConfig::builder()`. It panics with two backends and no
    /// default.
    #[test]
    fn rustls_has_a_default_provider_after_install() {
        super::install_default_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
        let _ = rustls::ClientConfig::builder();
    }
}
