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

//! The Docker daemon of the Docker actuator (CLOACINA-T-1760).
//!
//! [`DockerEndpoint::from_env`] is the only reader of `DOCKER_HOST`. The start
//! check calls it one time, and the client connects to its result. Thus the
//! check and the client cannot read the value in two ways. A value that does
//! not work is an error: it never gives the default socket.

use std::ffi::OsString;
use std::net::Ipv6Addr;
use std::path::Path;

use bollard::{API_DEFAULT_VERSION, Docker};

/// The Unix socket of the Docker daemon with no `DOCKER_HOST`.
const DEFAULT_SOCKET: &str = "/var/run/docker.sock";

/// The seconds that a call to the daemon can take: the default of `bollard`.
const TIMEOUT_SECONDS: u64 = 120;

/// The values of `DOCKER_HOST` that work, for the errors.
const VALUES: &str = "The values that work are unix:///<path> and tcp://<host>:<port>. With no \
                      DOCKER_HOST, the server uses /var/run/docker.sock.";

/// The address of the Docker daemon that the actuator uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerEndpoint {
    /// The path of a Unix socket.
    Socket(String),
    /// `<host>:<port>` of a daemon that listens on TCP with no TLS.
    Tcp(String),
}

impl std::fmt::Display for DockerEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DockerEndpoint::Socket(path) => write!(f, "unix://{path}"),
            DockerEndpoint::Tcp(address) => write!(f, "tcp://{address}"),
        }
    }
}

impl DockerEndpoint {
    /// Reads `DOCKER_HOST` and `DOCKER_TLS_VERIFY` from the process
    /// environment. With no `DOCKER_HOST`, the result is the default socket.
    ///
    /// # Errors
    ///
    /// Returns the cause when the value has a form that does not work, or when
    /// the Unix socket does not exist. Returns it also when `DOCKER_TLS_VERIFY`
    /// asks for TLS on a `tcp://` address.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var_os(key))
    }

    /// [`Self::from_env`] over any lookup, so tests need no process
    /// environment.
    fn from_lookup(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let Some(raw) = lookup("DOCKER_HOST") else {
            return Self::socket(DEFAULT_SOCKET).map_err(|_| {
                format!("DOCKER_HOST is not set, and the socket {DEFAULT_SOCKET} does not exist")
            });
        };
        let value = raw
            .into_string()
            .map_err(|_| format!("DOCKER_HOST is not UTF-8 text. {VALUES}"))?;
        if value.trim().is_empty() {
            return Err(format!("DOCKER_HOST is set and empty. {VALUES}"));
        }
        if let Some(path) = value.strip_prefix("unix://") {
            return Self::socket(path).map_err(|e| format!("DOCKER_HOST={value:?}: {e}"));
        }
        let Some(address) = value.strip_prefix("tcp://").and_then(tcp_address) else {
            return Err(format!("DOCKER_HOST={value:?} does not work. {VALUES}"));
        };
        if lookup("DOCKER_TLS_VERIFY").is_some_and(|v| !v.is_empty()) {
            return Err(format!(
                "DOCKER_HOST={value:?} with DOCKER_TLS_VERIFY: the Docker actuator does not \
                 support TLS to the daemon. Use a unix:// socket, or remove DOCKER_TLS_VERIFY \
                 for a daemon that listens with no TLS"
            ));
        }
        Ok(Self::Tcp(address))
    }

    fn socket(path: &str) -> Result<Self, String> {
        if !path.starts_with('/') {
            return Err(format!("the path of the socket is not absolute. {VALUES}"));
        }
        if !Path::new(path).exists() {
            return Err(format!("the socket {path} does not exist"));
        }
        Ok(Self::Socket(path.to_string()))
    }

    /// Makes the client of this daemon. The client connects at its first call.
    ///
    /// # Errors
    ///
    /// Returns the error of `bollard`, for example when the socket no longer
    /// exists.
    pub fn connect(&self) -> Result<Docker, bollard::errors::Error> {
        match self {
            DockerEndpoint::Socket(path) => {
                Docker::connect_with_socket(path, TIMEOUT_SECONDS, API_DEFAULT_VERSION)
            }
            DockerEndpoint::Tcp(address) => {
                Docker::connect_with_http(address, TIMEOUT_SECONDS, API_DEFAULT_VERSION)
            }
        }
    }
}

/// `<host>:<port>` from the part of a value after `tcp://`. `None` when a part
/// is missing or has a character that it cannot have.
fn tcp_address(rest: &str) -> Option<String> {
    let (host, port) = rest.strip_suffix('/').unwrap_or(rest).rsplit_once(':')?;
    let host_ok = match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(ip) => ip.parse::<Ipv6Addr>().is_ok(),
        None => {
            !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_'))
        }
    };
    let port = port.parse::<u16>().ok().filter(|p| *p != 0)?;
    host_ok.then(|| format!("{host}:{port}"))
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::super::compiler::CompilerContainerOps;
    use super::super::docker::{BollardOps, ContainerOps};
    use super::*;

    fn read(host: Option<&str>, tls_verify: Option<&str>) -> Result<DockerEndpoint, String> {
        DockerEndpoint::from_lookup(|key| {
            match key {
                "DOCKER_HOST" => host,
                "DOCKER_TLS_VERIFY" => tls_verify,
                _ => None,
            }
            .map(OsString::from)
        })
    }

    #[test]
    fn a_tcp_value_names_that_daemon() {
        for (value, address) in [
            ("tcp://192.0.2.10:2375", "192.0.2.10:2375"),
            ("tcp://docker-host:2375/", "docker-host:2375"),
            ("tcp://[2001:db8::1]:2375", "[2001:db8::1]:2375"),
        ] {
            assert_eq!(
                read(Some(value), None),
                Ok(DockerEndpoint::Tcp(address.to_string())),
                "{value}"
            );
        }
    }

    /// No value that does not work gives the default socket.
    #[test]
    fn each_other_value_is_refused_with_the_values_that_work() {
        for value in [
            "",
            "  ",
            "ssh://robin@192.0.2.10",
            "npipe:////./pipe/docker_engine",
            "http://192.0.2.10:2375",
            "https://192.0.2.10:2376",
            "fd://",
            "TCP://192.0.2.10:2375",
            "tcp:/192.0.2.10:2375",
            "tpc://192.0.2.10:2375",
            "192.0.2.10:2375",
            "/var/run/docker.sock",
            "unix:/var/run/docker.sock",
            "unix://",
            "unix://docker.sock",
            " unix:///var/run/docker.sock",
            "tcp://",
            "tcp://192.0.2.10",
            "tcp://:2375",
            "tcp://192.0.2.10:0",
            "tcp://192.0.2.10:99999",
            "tcp://192.0.2.10:2375 ",
            "tcp://192.0.2.10:2375/path",
            "tcp://robin@192.0.2.10:2375",
            "tcp://2001:db8::1:2375",
        ] {
            let error = read(Some(value), None).expect_err(value);
            assert!(
                error.contains("unix:///<path> and tcp://<host>:<port>"),
                "{value}: {error}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_text_is_refused() {
        use std::os::unix::ffi::OsStringExt;
        let raw = || OsString::from_vec(vec![b't', 0xff]);
        let error =
            DockerEndpoint::from_lookup(|key| (key == "DOCKER_HOST").then(raw)).unwrap_err();
        assert!(error.contains("not UTF-8"), "{error}");
    }

    #[test]
    fn a_unix_value_names_a_socket_that_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("docker.sock");
        let value = format!("unix://{}", path.display());

        let error = read(Some(&value), None).unwrap_err();
        assert!(error.contains("does not exist"), "{error}");

        std::fs::write(&path, "").unwrap();
        let endpoint = read(Some(&value), Some("1")).unwrap();
        assert_eq!(endpoint, DockerEndpoint::Socket(path.display().to_string()));
        assert_eq!(endpoint.to_string(), value);
    }

    /// The client has no TLS. It must not send the agent keys in plain text to a
    /// daemon that the operator wants to reach with TLS.
    #[test]
    fn tcp_with_tls_is_refused() {
        let error = read(Some("tcp://192.0.2.10:2376"), Some("1")).unwrap_err();
        assert!(error.contains("does not support TLS"), "{error}");
        // An empty DOCKER_TLS_VERIFY is off, as for the docker command.
        assert!(read(Some("tcp://192.0.2.10:2375"), Some("")).is_ok());
    }

    /// The two sides of the actuator call the daemon that the value names. The
    /// daemon here is a listener of the test.
    #[tokio::test]
    async fn the_client_calls_the_daemon_of_a_tcp_value() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let daemon = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let mut buffer = [0u8; 1024];
                    let n = stream.read(&mut buffer).await.unwrap();
                    assert_ne!(n, 0, "the request ended early");
                    request.extend_from_slice(&buffer[..n]);
                }
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                          Content-Length: 2\r\nConnection: close\r\n\r\n[]",
                    )
                    .await
                    .unwrap();
                requests.push(String::from_utf8(request).unwrap());
            }
            requests
        });

        let endpoint = read(Some(&format!("tcp://127.0.0.1:{port}")), None).unwrap();
        let ops = BollardOps::new(endpoint.connect().unwrap());
        assert!(ops.list_managed("acme").await.unwrap().is_empty());
        assert!(ops.list_containers().await.unwrap().is_empty());

        for request in daemon.await.unwrap() {
            assert!(request.starts_with("GET /"), "{request}");
            assert!(request.contains("/containers/json"), "{request}");
        }
    }
}
