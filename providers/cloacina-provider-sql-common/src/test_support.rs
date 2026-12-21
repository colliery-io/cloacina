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

//! Test code for the tests of the SQL providers (feature `test-support`).
//!
//! - [`test_env`]: a map of variables that [`crate::settings`] reads before
//!   the process environment.
//! - The TLS test harness of CLOACINA-T-1360: a test CA and a server
//!   certificate ([`Certs`]), and a database container ([`start`]) with TLS
//!   from them, or with TLS off. The container needs Docker.

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};

use crate::settings::{Driver, prefix};

/// Variables for the tests, so that they do not change the process
/// environment.
pub mod test_env {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};

    fn map() -> &'static Mutex<HashMap<String, String>> {
        static MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
        MAP.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// The value of `name` in the map.
    pub fn get(name: &str) -> Option<String> {
        map().lock().unwrap().get(name).cloned()
    }

    /// Sets `name` to `value` in the map.
    pub fn set(name: &str, value: &str) {
        map()
            .lock()
            .unwrap()
            .insert(name.to_string(), value.to_string());
    }
}

/// A test CA and a server certificate for 127.0.0.1, written to a folder.
pub struct Certs {
    dir: tempfile::TempDir,
}

impl Certs {
    /// Makes the CA and the server certificate, and writes `ca.pem`,
    /// `server.crt` and `server.key`.
    pub fn new() -> Self {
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
            std::fs::set_permissions(dir.path().join(f), std::fs::Permissions::from_mode(0o644))
                .unwrap();
        }
        Certs { dir }
    }

    /// The path of the CA certificate.
    pub fn ca(&self) -> String {
        self.dir.path().join("ca.pem").display().to_string()
    }
}

impl Default for Certs {
    fn default() -> Self {
        Self::new()
    }
}

/// A container that the test removes when it ends.
pub struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &self.0])
            .output();
    }
}

/// True when Docker answers.
pub fn docker_ok() -> bool {
    std::process::Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Skips a TLS test of `database`: prints a SKIP line and gives true. With
/// `CLOACINA_TLS_TESTS_REQUIRED` set (CI), it panics.
pub fn skip(database: &str, why: &str) -> bool {
    if std::env::var_os("CLOACINA_TLS_TESTS_REQUIRED").is_some() {
        panic!("the TLS tests are required: {why}");
    }
    eprintln!("SKIP {database} TLS test: {why}");
    true
}

/// A database image for [`start`].
pub struct Server {
    /// The image, for example `mysql:8.4`.
    pub image: &'static str,
    /// The port of the database in the container.
    pub port: u16,
    /// The `-e` values: the user, the password and the database.
    pub env: &'static [&'static str],
    /// The `bash -c` script that starts the server with TLS from `/certs`.
    pub tls_script: &'static str,
    /// The arguments after the image for a server with no TLS.
    pub plain_args: &'static [&'static str],
}

/// Starts `server`, with TLS from `certs`, or with TLS off. Gives the
/// container and its port on 127.0.0.1.
pub fn start(server: &Server, name: &str, certs: Option<&Certs>) -> (Container, u16) {
    let name = format!("cloacina-tls-{name}-{}", std::process::id());
    let mut args: Vec<String> = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        name.clone(),
        "-p".into(),
        format!("127.0.0.1::{}", server.port),
    ];
    for e in server.env {
        args.extend(["-e".into(), e.to_string()]);
    }
    if let Some(c) = certs {
        args.extend([
            "-v".into(),
            format!("{}:/certs:ro", c.dir.path().display()),
            "--entrypoint".into(),
            "bash".into(),
            server.image.into(),
            "-c".into(),
            server.tls_script.into(),
        ]);
    } else {
        args.push(server.image.into());
        args.extend(server.plain_args.iter().map(|a| a.to_string()));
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
        .args(["port", &name, &format!("{}/tcp", server.port)])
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

/// Sets the variables of `conn` in [`test_env`] for a server on `port`, with
/// user, password and database `cloacina`.
pub fn connection<D: Driver>(conn: &str, port: u16, sslmode: &str, rootcert: Option<&str>) {
    let p = prefix::<D>(conn).unwrap();
    test_env::set(&format!("{p}HOST"), "127.0.0.1");
    test_env::set(&format!("{p}PORT"), &port.to_string());
    test_env::set(&format!("{p}USER"), "cloacina");
    test_env::set(&format!("{p}PASSWORD"), "cloacina");
    test_env::set(&format!("{p}DATABASE"), "cloacina");
    test_env::set(&format!("{p}SSLMODE"), sslmode);
    if let Some(r) = rootcert {
        test_env::set(&format!("{p}SSLROOTCERT"), r);
    }
}

/// Calls `ping` until it succeeds (the container is starting), or `secs`
/// seconds pass.
///
/// # Panics
///
/// `ping` still fails after `secs` seconds.
pub async fn wait_for<F, Fut, T, E>(conn: &str, secs: u64, mut ping: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    E: std::fmt::Display,
{
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        match ping().await {
            Ok(_) => return,
            Err(e) if Instant::now() > deadline => {
                panic!("{conn} did not answer in {secs} s: {e}")
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
}
