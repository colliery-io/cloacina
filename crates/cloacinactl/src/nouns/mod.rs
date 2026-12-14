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

//! The dispatch of the noun-verb subcommands. Each noun is a module. The
//! verbs are methods on the `Cmd` struct of the noun.

use crate::GlobalOpts;
use crate::shared::error::CliError;

pub mod accumulator;
pub mod admin;
pub mod audit;
pub mod backfill;
pub mod compiler;
pub mod config;
pub mod constructor;
pub mod daemon;
pub mod execution;
pub mod graph;
pub mod instance;
pub mod key;
pub mod package;
pub mod reactor;
pub mod secret;
pub mod server;
pub mod tenant;
pub mod tenants_file;
pub mod trigger;
pub mod trusted_key;
pub mod workflow;

/// The composite status: run the daemon, server and compiler status, and
/// print all three. It is the one exception to the strict noun-verb rule.
///
/// Each probe runs, whatever the probe before it found (CLOACINA-T-1203).
/// The result is a network error (exit code 2) when the server or the
/// compiler is not healthy. A daemon that does not run does not change the
/// result.
pub async fn top_level_status(globals: &GlobalOpts) -> Result<(), CliError> {
    println!("=== daemon ===");
    if let Err(e) = daemon::status::run(globals).await {
        println!("daemon unreachable: {e:#}");
    }

    println!();
    println!("=== server ===");
    let server_ok = server::status::probe(globals).await.unwrap_or_else(|e| {
        println!("server unreachable: {e:#}");
        false
    });

    println!();
    println!("=== compiler ===");
    let compiler_ok = compiler::status::probe(globals).await.unwrap_or_else(|e| {
        println!("compiler unreachable: {e:#}");
        false
    });

    let down: Vec<&str> = [("server", server_ok), ("compiler", compiler_ok)]
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(name, _)| name)
        .collect();
    if down.is_empty() {
        Ok(())
    } else {
        Err(CliError::Network(format!(
            "not healthy: {}",
            down.join(", ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// A compiler stub that answers one `GET /v1/status` and gives back the
    /// request line.
    fn compiler_stub() -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" || header.is_empty() {
                    break;
                }
            }
            let body = r#"{"pending":0,"building":0}"#;
            let mut stream = stream;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
            line.trim_end().to_string()
        });
        (addr, handle)
    }

    /// CLOACINA-T-1203: with no server configured, `status` still runs the
    /// compiler probe, and then reports a failure.
    #[tokio::test]
    async fn status_runs_the_compiler_probe_when_the_server_is_unconfigured() {
        let home = tempfile::TempDir::new().unwrap();
        let (addr, compiler) = compiler_stub();
        std::fs::write(
            home.path().join("config.toml"),
            format!("[compiler]\nlocal_addr = \"{addr}\"\n"),
        )
        .unwrap();
        let globals = GlobalOpts {
            verbose: false,
            home: home.path().to_path_buf(),
            profile: None,
            server: None,
            api_key: None,
            tenant: None,
            json: false,
            output: None,
            no_color: false,
        };

        let result = top_level_status(&globals).await;

        assert_eq!(compiler.join().unwrap(), "GET /v1/status HTTP/1.1");
        let err = result.expect_err("status must fail when the server is down");
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("server"), "{err}");
        assert!(!err.to_string().contains("compiler"), "{err}");
    }
}
