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

//! CLOACINA-T-1360: `SSLMODE=require` against a Postgres that serves TLS
//! with a certificate from a test CA.
//!
//! The test makes the CA and the server certificate, and starts a
//! `postgres:16` container with them (Docker). With no Docker, it passes with
//! a SKIP line; with `CLOACINA_TLS_TESTS_REQUIRED` set (CI), it fails.

use super::*;
use crate::tests::rt;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};

/// A test CA and a server certificate for 127.0.0.1, written to a folder.
struct Certs {
    dir: tempfile::TempDir,
}

impl Certs {
    fn new() -> Self {
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        ca.distinguished_name
            .push(DnType::CommonName, "cloacina TLS test CA");
        let ca_key = KeyPair::generate().unwrap();
        let ca_cert = ca.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca, ca_key);

        let mut server = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
        server
            .distinguished_name
            .push(DnType::CommonName, "127.0.0.1");
        let server_key = KeyPair::generate().unwrap();
        let server_cert = server.signed_by(&server_key, &issuer).unwrap();

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ca.pem"), ca_cert.pem()).unwrap();
        std::fs::write(dir.path().join("server.crt"), server_cert.pem()).unwrap();
        std::fs::write(dir.path().join("server.key"), server_key.serialize_pem()).unwrap();
        // The container copies the files as root: let it read them.
        for f in ["ca.pem", "server.crt", "server.key"] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path().join(f), std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        Certs { dir }
    }

    fn ca(&self) -> String {
        self.dir.path().join("ca.pem").display().to_string()
    }
}

/// A container that the test removes when it ends.
struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &self.0])
            .output();
    }
}

fn docker_ok() -> bool {
    std::process::Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn skip(why: &str) -> bool {
    if std::env::var_os("CLOACINA_TLS_TESTS_REQUIRED").is_some() {
        panic!("the TLS tests are required: {why}");
    }
    eprintln!("SKIP postgres TLS test: {why}");
    true
}

/// Starts `postgres:16`, with TLS from `certs` when given. Gives the
/// container and its port on 127.0.0.1.
fn start(name: &str, certs: Option<&Certs>) -> (Container, u16) {
    let name = format!("cloacina-tls-{name}-{}", std::process::id());
    let mut args: Vec<String> = [
        "run",
        "-d",
        "--name",
        &name,
        "-p",
        "127.0.0.1::5432",
        "-e",
        "POSTGRES_USER=cloacina",
        "-e",
        "POSTGRES_PASSWORD=cloacina",
        "-e",
        "POSTGRES_DB=cloacina",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(c) = certs {
        args.extend([
            "-v".into(),
            format!("{}:/certs:ro", c.dir.path().display()),
            "--entrypoint".into(),
            "bash".into(),
            "postgres:16".into(),
            "-c".into(),
            // Postgres wants its key owned by it and not readable by others.
            "cp /certs/server.crt /certs/server.key /var/lib/postgresql/ \
             && chown postgres /var/lib/postgresql/server.* \
             && chmod 600 /var/lib/postgresql/server.key \
             && exec docker-entrypoint.sh postgres -c ssl=on \
             -c ssl_cert_file=/var/lib/postgresql/server.crt \
             -c ssl_key_file=/var/lib/postgresql/server.key"
                .into(),
        ]);
    } else {
        args.push("postgres:16".into());
    }
    let out = std::process::Command::new("docker")
        .args(&args)
        .output()
        .expect("run docker");
    assert!(
        out.status.success(),
        "docker run: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let container = Container(name.clone());
    let out = std::process::Command::new("docker")
        .args(["port", &name, "5432/tcp"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let port = text
        .lines()
        .next()
        .and_then(|l| l.rsplit(':').next())
        .and_then(|p| p.trim().parse().ok())
        .unwrap_or_else(|| panic!("no port for {name}: {text}"));
    (container, port)
}

/// Sets the variables of `conn` for a server on `port`.
fn connection(conn: &str, port: u16, sslmode: &str, rootcert: Option<&str>) {
    let p = conn::prefix(conn).unwrap();
    conn::test_env::set(&format!("{p}HOST"), "127.0.0.1");
    conn::test_env::set(&format!("{p}PORT"), &port.to_string());
    conn::test_env::set(&format!("{p}USER"), "cloacina");
    conn::test_env::set(&format!("{p}PASSWORD"), "cloacina");
    conn::test_env::set(&format!("{p}DATABASE"), "cloacina");
    conn::test_env::set(&format!("{p}SSLMODE"), sslmode);
    if let Some(r) = rootcert {
        conn::test_env::set(&format!("{p}SSLROOTCERT"), r);
    }
}

/// Polls until `conn` answers (the container is starting), or 90 s pass.
async fn wait_for(conn: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
    loop {
        match run_query(conn, "SELECT 1 AS one", &[], 1).await {
            Ok(_) => return,
            Err(e) if std::time::Instant::now() > deadline => {
                panic!("{conn} did not answer in 90 s: {e}")
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
        }
    }
}

#[test]
fn tls_require_trusts_only_the_given_root_and_refuses_a_plain_server() {
    if !docker_ok() && skip("no Docker") {
        return;
    }
    rt().block_on(async {
        let certs = Certs::new();
        let (_tls, tls_port) = start("pg-tls", Some(&certs));
        let (_plain, plain_port) = start("pg-plain", None);

        // 1. `require` with the test CA in SSLROOTCERT: connects over TLS.
        connection("tls_trusted", tls_port, "require", Some(&certs.ca()));
        wait_for("tls_trusted").await;
        let rows = run_query(
            "tls_trusted",
            "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
            &[],
            1,
        )
        .await
        .unwrap();
        assert_eq!(rows[0]["ssl"], true, "the connection uses TLS");

        // 2. `require` with no SSLROOTCERT: the test CA is not a system root.
        connection("tls_untrusted", tls_port, "require", None);
        let err = run_query("tls_untrusted", "SELECT 1", &[], 1)
            .await
            .unwrap_err()
            .to_string();
        eprintln!("untrusted: {err}");
        assert!(
            err.contains("certificate") && err.contains("not trusted"),
            "{err}"
        );

        // 3. A server with no TLS: `require` fails, `disable` connects.
        connection("tls_plain_disable", plain_port, "disable", None);
        wait_for("tls_plain_disable").await;
        connection("tls_plain_require", plain_port, "require", None);
        let err = run_query("tls_plain_require", "SELECT 1", &[], 1)
            .await
            .unwrap_err()
            .to_string();
        eprintln!("plain with require: {err}");
        assert!(err.contains("TLS"), "{err}");
    });
}
