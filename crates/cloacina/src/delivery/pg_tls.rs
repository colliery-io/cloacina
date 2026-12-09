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

//! TLS for the Postgres `LISTEN` connections (CLOACINA-T-1481).
//!
//! The main pool connects through libpq, which reads `sslmode` from the
//! database URL. The `LISTEN` connections use tokio-postgres, which knows
//! only `disable`, `prefer` and `require` and refuses the other libpq TLS
//! parameters. This module reads them from the URL the same way libpq does,
//! takes them out, and gives tokio-postgres a rustls connector:
//!
//! | `sslmode` | TLS | certificate check |
//! |---|---|---|
//! | `disable` | no | — |
//! | `allow`, `prefer`, none | if the server offers it | no |
//! | `require` | yes | no; yes when `sslrootcert` names a file |
//! | `verify-ca`, `verify-full` | yes | chain and host name |
//!
//! As in libpq, `PGSSLMODE` and `PGSSLROOTCERT` stand in for a parameter
//! that the URL does not give. A checked certificate must chain to the native
//! roots of the host, the process's extra CA file
//! (`CLOACINA_EXTRA_CA_BUNDLE`), or the file that `sslrootcert` names.
//! `verify-ca` checks the host name too, like `verify-full`.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use percent_encoding::percent_decode_str;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect};

/// The libpq TLS parameters that tokio-postgres refuses. [`listen_target`]
/// takes them out of the URL before tokio-postgres reads it.
const LIBPQ_ONLY: &[&str] = &[
    "sslrootcert",
    "sslcert",
    "sslkey",
    "sslpassword",
    "sslcrl",
    "sslcrldir",
    "sslsni",
    "sslcompression",
    "sslcertmode",
    "ssl_min_protocol_version",
    "ssl_max_protocol_version",
    "requiressl",
    "gssencmode",
];

/// How a `LISTEN` connection uses TLS, from `sslmode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListenTls {
    /// `disable`: no TLS.
    Disable,
    /// `allow`, `prefer` or none: TLS when the server offers it, no check.
    Prefer,
    /// `require`: TLS, no check.
    Require,
    /// `verify-ca`, `verify-full`, or `require` with an `sslrootcert` file:
    /// TLS, chain and host name checked.
    Verify,
}

/// The URL for tokio-postgres, and how it uses TLS.
#[derive(Debug)]
struct ListenTarget {
    conn_str: String,
    tls: ListenTls,
    /// A file of CA certificates from `sslrootcert` (not `system`).
    root_cert: Option<String>,
}

/// Read the TLS parameters of a database URL, the way libpq does.
fn listen_target(conn_str: &str) -> Result<ListenTarget, String> {
    listen_target_with(conn_str, |name| std::env::var(name).ok())
}

/// [`listen_target`], with the environment given.
fn listen_target_with(
    conn_str: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Result<ListenTarget, String> {
    let (base, query) = match conn_str.split_once('?') {
        Some((base, query)) => (base, query),
        None => (conn_str, ""),
    };
    let mut sslmode: Option<String> = None;
    let mut root_cert: Option<String> = None;
    let mut kept: Vec<&str> = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = || percent_decode_str(value).decode_utf8_lossy().into_owned();
        match key {
            "sslmode" => sslmode = Some(value()),
            "sslrootcert" => root_cert = Some(value()),
            k if LIBPQ_ONLY.contains(&k) => {}
            _ => kept.push(pair),
        }
    }
    let sslmode = sslmode.or_else(|| env("PGSSLMODE"));
    let root_cert = root_cert
        .or_else(|| env("PGSSLROOTCERT"))
        .filter(|r| !r.is_empty());
    // libpq: `sslrootcert=system` (the native roots, which a check always
    // trusts) needs a checked certificate.
    let system = root_cert.as_deref() == Some("system");
    let root_cert = root_cert.filter(|_| !system);
    let tls = match sslmode.as_deref() {
        Some("disable") if system => {
            return Err("sslrootcert=system needs sslmode=verify-full".to_string());
        }
        _ if system => ListenTls::Verify,
        None | Some("allow") | Some("prefer") => ListenTls::Prefer,
        Some("disable") => ListenTls::Disable,
        Some("require") if root_cert.is_some() => ListenTls::Verify,
        Some("require") => ListenTls::Require,
        Some("verify-ca") | Some("verify-full") => ListenTls::Verify,
        Some(other) => return Err(format!("sslmode={other} is not a libpq sslmode")),
    };
    kept.push(match tls {
        ListenTls::Disable => "sslmode=disable",
        ListenTls::Prefer => "sslmode=prefer",
        ListenTls::Require | ListenTls::Verify => "sslmode=require",
    });
    Ok(ListenTarget {
        conn_str: format!("{base}?{}", kept.join("&")),
        tls,
        root_cert,
    })
}

/// A `LISTEN` session: the client, the task that drives the connection, and
/// one unit on the channel per notification. The channel closes when the
/// connection ends.
pub(crate) type Session = (
    tokio_postgres::Client,
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::UnboundedReceiver<()>,
);

/// Open a `LISTEN` connection with the TLS that the URL asks for.
pub(crate) async fn connect(conn_str: &str) -> Result<Session, String> {
    connect_with(conn_str, extra_ca_pem().as_deref()).await
}

/// The PEM of the process's extra CA file (`CLOACINA_EXTRA_CA_BUNDLE`), if
/// it has one. The file is a setting of builds with WASM constructors (the
/// server).
fn extra_ca_pem() -> Option<String> {
    #[cfg(feature = "constructors-wasm")]
    if let Some(bundle) = crate::registry::loader::extra_ca::installed() {
        return Some(bundle.pem().to_string());
    }
    None
}

/// [`connect`], with the extra CA file given.
async fn connect_with(conn_str: &str, extra_ca: Option<&str>) -> Result<Session, String> {
    let target = listen_target(conn_str)?;
    let config: tokio_postgres::Config = target
        .conn_str
        .parse()
        .map_err(|e| format!("database URL: {e}"))?;
    if target.tls == ListenTls::Disable {
        let (client, connection) = config
            .connect(tokio_postgres::NoTls)
            .await
            .map_err(|e| describe(&e))?;
        let (driver, rx) = drive(connection);
        return Ok((client, driver, rx));
    }
    let tls = MakeRustls(Arc::new(client_config(&target, extra_ca)?));
    let (client, connection) = config.connect(tls).await.map_err(|e| describe(&e))?;
    let (driver, rx) = drive(connection);
    Ok((client, driver, rx))
}

/// The error with its cause: tokio-postgres shows only "db error" for an
/// answer of the server, such as a refusal of a connection without TLS.
fn describe(e: &tokio_postgres::Error) -> String {
    match std::error::Error::source(e) {
        Some(cause) => format!("{e}: {cause}"),
        None => e.to_string(),
    }
}

/// Drive `connection` on a task and send a unit for each notification.
fn drive<S, T>(
    mut connection: tokio_postgres::Connection<S, T>,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::UnboundedReceiver<()>,
)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    use futures::StreamExt;

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let driver = tokio::spawn(async move {
        let mut stream =
            futures::stream::poll_fn(move |cx| Pin::new(&mut connection).poll_message(cx));
        while let Some(msg) = stream.next().await {
            match msg {
                Ok(tokio_postgres::AsyncMessage::Notification(_)) => {
                    if tx.send(()).is_err() {
                        break;
                    }
                }
                Ok(_) => {}      // notices, etc. — ignored
                Err(_) => break, // connection error → the caller reconnects
            }
        }
    });
    (driver, rx)
}

/// The rustls config for a `LISTEN` connection. It uses the process's default
/// crypto provider, which the server installs at start. A program that
/// embeds the crate may install none: then ring, without installing it.
fn client_config(target: &ListenTarget, extra_ca: Option<&str>) -> Result<ClientConfig, String> {
    let provider = CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?;
    let config = if target.tls == ListenTls::Verify {
        builder
            .with_root_certificates(root_store(target.root_cert.as_deref(), extra_ca)?)
            .with_no_client_auth()
    } else {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertCheck(provider)))
            .with_no_client_auth()
    };
    Ok(config)
}

/// The native roots, the extra CA file and the `sslrootcert` file.
fn root_store(root_cert: Option<&str>, extra_ca: Option<&str>) -> Result<RootCertStore, String> {
    let mut store = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = store.add(cert);
    }
    if let Some(pem) = extra_ca {
        add_pem(&mut store, pem.as_bytes(), "the extra CA bundle")?;
    }
    if let Some(path) = root_cert {
        let pem = std::fs::read(path).map_err(|e| format!("sslrootcert {path}: {e}"))?;
        add_pem(&mut store, &pem, &format!("sslrootcert {path}"))?;
    }
    if store.is_empty() {
        return Err("no CA certificate to check the database's certificate".to_string());
    }
    Ok(store)
}

fn add_pem(store: &mut RootCertStore, pem: &[u8], what: &str) -> Result<(), String> {
    for cert in CertificateDer::pem_slice_iter(pem) {
        let cert = cert.map_err(|e| format!("{what}: {e}"))?;
        store.add(cert).map_err(|e| format!("{what}: {e}"))?;
    }
    Ok(())
}

/// `prefer` and `require`: libpq checks no certificate. The handshake
/// signatures are still checked, so the session key belongs to the peer.
#[derive(Debug)]
struct NoCertCheck(Arc<CryptoProvider>);

impl ServerCertVerifier for NoCertCheck {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// tokio-postgres's TLS hook, over tokio-rustls.
#[derive(Clone)]
struct MakeRustls(Arc<ClientConfig>);

impl<S> MakeTlsConnect<S> for MakeRustls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type TlsConnect = RustlsConnect;
    type Error = io::Error;

    fn make_tls_connect(&mut self, domain: &str) -> io::Result<RustlsConnect> {
        let name = ServerName::try_from(domain.to_string())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        Ok(RustlsConnect {
            name,
            connector: tokio_rustls::TlsConnector::from(self.0.clone()),
        })
    }
}

struct RustlsConnect {
    name: ServerName<'static>,
    connector: tokio_rustls::TlsConnector,
}

impl<S> TlsConnect<S> for RustlsConnect
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsStream<S>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<RustlsStream<S>>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            let stream = self.connector.connect(self.name, stream).await?;
            Ok(RustlsStream(stream))
        })
    }
}

struct RustlsStream<S>(tokio_rustls::client::TlsStream<S>);

impl<S> tokio_postgres::tls::TlsStream for RustlsStream<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for RustlsStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for RustlsStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_postgres::config::SslMode;

    fn target(url: &str) -> ListenTarget {
        listen_target_with(url, |_| None).expect("the URL is read")
    }

    #[test]
    fn no_sslmode_is_prefer_like_libpq() {
        let t = target("postgresql://u:p@db:5432/app");
        assert_eq!(t.tls, ListenTls::Prefer);
        assert_eq!(t.conn_str, "postgresql://u:p@db:5432/app?sslmode=prefer");
    }

    #[test]
    fn each_sslmode_maps_to_a_tls_rule() {
        for (mode, tls) in [
            ("disable", ListenTls::Disable),
            ("allow", ListenTls::Prefer),
            ("prefer", ListenTls::Prefer),
            ("require", ListenTls::Require),
            ("verify-ca", ListenTls::Verify),
            ("verify-full", ListenTls::Verify),
        ] {
            let t = target(&format!("postgresql://db/app?sslmode={mode}"));
            assert_eq!(t.tls, tls, "sslmode={mode}");
            let parsed: tokio_postgres::Config =
                t.conn_str.parse().expect("tokio-postgres reads it");
            let expected = match tls {
                ListenTls::Disable => SslMode::Disable,
                ListenTls::Prefer => SslMode::Prefer,
                _ => SslMode::Require,
            };
            assert_eq!(parsed.get_ssl_mode(), expected, "sslmode={mode}");
        }
    }

    #[test]
    fn the_libpq_environment_stands_in_for_missing_parameters() {
        let env = |name: &str| match name {
            "PGSSLMODE" => Some("verify-full".to_string()),
            "PGSSLROOTCERT" => Some("/etc/ca.pem".to_string()),
            _ => None,
        };
        let t = listen_target_with("postgresql://db/app", env).unwrap();
        assert_eq!(t.tls, ListenTls::Verify);
        assert_eq!(t.root_cert.as_deref(), Some("/etc/ca.pem"));
        // The URL wins.
        let t = listen_target_with("postgresql://db/app?sslmode=disable", env).unwrap();
        assert_eq!(t.tls, ListenTls::Disable);
    }

    #[test]
    fn an_unknown_sslmode_is_refused() {
        let err = listen_target_with("postgresql://db/app?sslmode=on", |_| None).unwrap_err();
        assert!(err.contains("sslmode=on"), "{err}");
    }

    #[test]
    fn libpq_only_parameters_are_taken_out_and_others_kept() {
        let t = target(
            "postgresql://u:p%40x@db:5432/app?application_name=srv&sslmode=verify-full\
             &sslrootcert=%2Fetc%2Fca.pem&gssencmode=disable&connect_timeout=5",
        );
        assert_eq!(t.tls, ListenTls::Verify);
        assert_eq!(t.root_cert.as_deref(), Some("/etc/ca.pem"));
        assert_eq!(
            t.conn_str,
            "postgresql://u:p%40x@db:5432/app?application_name=srv&connect_timeout=5&sslmode=require"
        );
        let parsed: tokio_postgres::Config = t.conn_str.parse().expect("tokio-postgres reads it");
        assert_eq!(parsed.get_password(), Some(&b"p@x"[..]));
    }

    #[test]
    fn a_root_cert_turns_on_the_check_like_libpq() {
        let t = target("postgresql://db/app?sslmode=require&sslrootcert=/etc/ca.pem");
        assert_eq!(t.tls, ListenTls::Verify);
        let t = target("postgresql://db/app?sslrootcert=system");
        assert_eq!(t.tls, ListenTls::Verify);
        assert_eq!(t.root_cert, None);
        assert!(
            listen_target_with(
                "postgresql://db/app?sslmode=disable&sslrootcert=system",
                |_| None
            )
            .is_err()
        );
    }

    // ---- Against a Postgres that requires TLS --------------------------------

    use base64::Engine as _;
    use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// A test CA, for these tests only; valid until 2126. The same CA as the
    /// agent's TLS tests.
    const TEST_CA_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBnjCCAUOgAwIBAgIUfkN4aMUrFO/E3cPa88tW88sGLOowCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTAgFw0yNjExMjcyMjE0NTJaGA8y
MTI2MTEwMzIyMTQ1MlowGzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTBZMBMG
ByqGSM49AgEGCCqGSM49AwEHA0IABHHbKpLz77G7Cjfz7F1sBYKpuCOPB/5fNK7C
bVQqSW6+g1Ouo2wGounO4qQEq/rqOgNZrag/e0nwHgjeBO7nOSWjYzBhMB0GA1Ud
DgQWBBQPVObDqyll4COcSgfZmwPmdwW1CTAfBgNVHSMEGDAWgBQPVObDqyll4COc
SgfZmwPmdwW1CTAPBgNVHRMBAf8EBTADAQH/MA4GA1UdDwEB/wQEAwIBBjAKBggq
hkjOPQQDAgNJADBGAiEA4lKn+iviOItlhJz8LxsxoJQIbtikQP40kSpjCiaUu28C
IQC0jrq7JYgeR4eO19kvpDf+Yo4jlOqxrdgy91fR5Z/v1w==
-----END CERTIFICATE-----
";

    /// A certificate for `localhost` that the test CA signed.
    const TEST_SERVER_PEM: &str = "-----BEGIN CERTIFICATE-----
MIIBrzCCAVSgAwIBAgIUf3+oqTLa5aTqg/KWojfIxzeZ90AwCgYIKoZIzj0EAwIw
GzEZMBcGA1UEAwwQY2xvYWNpbmEgdGVzdCBDQTAgFw0yNjExMjcyMjE0NTlaGA8y
MTI2MTEwMzIyMTQ1OVowFDESMBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0C
AQYIKoZIzj0DAQcDQgAE/wv8AY1EZ0On5rrvn9UuOuzUS75+Afe367vEQdXTqFUu
Byd0krwmJtRVLhhcd9EYoMtUqdnxiJjTj6f1cYLz9KN7MHkwFAYDVR0RBA0wC4IJ
bG9jYWxob3N0MAwGA1UdEwEB/wQCMAAwEwYDVR0lBAwwCgYIKwYBBQUHAwEwHQYD
VR0OBBYEFHQJ9hfZQdy9wDZ1jenIV8ZkhGvBMB8GA1UdIwQYMBaAFA9U5sOrKWXg
I5xKB9mbA+Z3BbUJMAoGCCqGSM49BAMCA0kAMEYCIQCcXkOh2e4AQg5urOwOix0v
1PG4iuAs6sefQdP2zntnuAIhAIYbgvVsGegbyBNtmg7tPGCzWKk7Q1+x5pTvBvOY
WKZK
-----END CERTIFICATE-----
";

    /// The PKCS#8 key of the test server certificate, as base64 of its DER
    /// bytes. It is for these tests only and protects nothing.
    const TEST_SERVER_KEY_PKCS8_B64: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgDp1V/MdBStrbxHDE\
mR9BjiliUHKUXy1Sb0J30JGnr7KhRANCAAT/C/wBjURnQ6fmuu+f1S467NRLvn4B\
97fru8RB1dOoVS4HJ3SSvCYm1FUuGFx30Rigy1Sp2fGImNOPp/VxgvP0";

    const SSL_REQUEST: i32 = 80_877_103;

    fn provider() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }

    /// A message of the backend: tag, length, body.
    fn message(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut m = vec![tag];
        m.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
        m.extend_from_slice(body);
        m
    }

    /// Read one length-prefixed frontend message (startup: no tag).
    async fn read_untagged<S: AsyncRead + Unpin>(s: &mut S) -> Vec<u8> {
        let len = s.read_i32().await.unwrap() as usize;
        let mut body = vec![0; len - 4];
        s.read_exact(&mut body).await.unwrap();
        body
    }

    /// After the startup: trust the user, answer one `LISTEN`, send one
    /// notification on its channel, then hold the connection open.
    async fn serve_session<S: AsyncRead + AsyncWrite + Unpin>(mut s: S) {
        read_untagged(&mut s).await; // startup
        let mut out = message(b'R', &0i32.to_be_bytes()); // AuthenticationOk
        out.extend(message(b'Z', b"I")); // ReadyForQuery
        s.write_all(&out).await.unwrap();
        let tag = s.read_u8().await.unwrap();
        assert_eq!(tag, b'Q');
        let query = read_untagged(&mut s).await;
        let query = String::from_utf8_lossy(&query);
        let channel = query
            .trim_end_matches('\0')
            .strip_prefix("LISTEN ")
            .expect("a LISTEN")
            .to_string();
        let mut out = message(b'C', b"LISTEN\0");
        out.extend(message(b'Z', b"I"));
        let mut notify = 42i32.to_be_bytes().to_vec();
        notify.extend_from_slice(channel.as_bytes());
        notify.extend_from_slice(b"\0\0");
        out.extend(message(b'A', &notify));
        s.write_all(&out).await.unwrap();
        let mut rest = [0u8; 64];
        while s.read(&mut rest).await.map(|n| n > 0).unwrap_or(false) {}
    }

    /// A Postgres on 127.0.0.1 that requires TLS, like Aurora with
    /// `rds.force_ssl=1`: a startup without TLS gets the FATAL that Postgres
    /// sends. Returns the port.
    async fn tls_required_postgres() -> u16 {
        let cert = CertificateDer::from_pem_slice(TEST_SERVER_PEM.as_bytes()).unwrap();
        let key_der = base64::engine::general_purpose::STANDARD
            .decode(TEST_SERVER_KEY_PKCS8_B64)
            .unwrap();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der));
        let config = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let len = socket.read_i32().await.unwrap();
                    let code = socket.read_i32().await.unwrap();
                    if len == 8 && code == SSL_REQUEST {
                        socket.write_all(b"S").await.unwrap();
                        if let Ok(tls) = acceptor.accept(socket).await {
                            serve_session(tls).await;
                        }
                    } else {
                        let mut rest = vec![0; len as usize - 8];
                        socket.read_exact(&mut rest).await.unwrap();
                        let fatal = message(
                            b'E',
                            b"SFATAL\0C28000\0Mno pg_hba.conf entry for host \"127.0.0.1\", \
                              user \"u\", database \"app\", no encryption\0\0",
                        );
                        let _ = socket.write_all(&fatal).await;
                    }
                });
            }
        });
        port
    }

    /// A Postgres with no TLS: it answers `N` to the TLS request.
    async fn plain_postgres() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = [0u8; 8];
                    socket.read_exact(&mut request).await.unwrap();
                    socket.write_all(b"N").await.unwrap();
                    serve_session(socket).await;
                });
            }
        });
        port
    }

    /// Connect, LISTEN and wait for the server's notification.
    async fn listen_and_get_notified(url: &str) -> Result<(), String> {
        listen_with(url, None).await
    }

    async fn listen_with(url: &str, extra_ca: Option<&str>) -> Result<(), String> {
        let (client, driver, mut rx) = connect_with(url, extra_ca).await?;
        client
            .batch_execute("LISTEN delivery_outbox")
            .await
            .map_err(|e| e.to_string())?;
        let got = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .map_err(|_| "no notification".to_string())?;
        driver.abort();
        got.ok_or_else(|| "the connection closed".to_string())
    }

    fn ca_file() -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), TEST_CA_PEM).unwrap();
        file
    }

    #[tokio::test]
    async fn a_tls_required_postgres_refuses_a_connection_without_tls() {
        provider();
        let port = tls_required_postgres().await;
        let err = listen_and_get_notified(&format!(
            "postgresql://u@localhost:{port}/app?sslmode=disable"
        ))
        .await
        .unwrap_err();
        assert!(err.contains("no encryption"), "the cause is shown: {err}");
    }

    #[tokio::test]
    async fn require_listens_over_tls_without_a_certificate_check() {
        provider();
        let port = tls_required_postgres().await;
        listen_and_get_notified(&format!(
            "postgresql://u@localhost:{port}/app?sslmode=require"
        ))
        .await
        .expect("LISTEN over TLS");
    }

    #[tokio::test]
    async fn prefer_and_no_sslmode_use_tls_when_the_server_requires_it() {
        provider();
        let port = tls_required_postgres().await;
        for query in ["?sslmode=prefer", ""] {
            listen_and_get_notified(&format!("postgresql://u@localhost:{port}/app{query}"))
                .await
                .unwrap_or_else(|e| panic!("LISTEN over TLS with {query:?}: {e}"));
        }
    }

    #[tokio::test]
    async fn prefer_connects_without_tls_to_a_server_without_it() {
        provider();
        let port = plain_postgres().await;
        listen_and_get_notified(&format!(
            "postgresql://u@localhost:{port}/app?sslmode=prefer"
        ))
        .await
        .expect("LISTEN without TLS");
    }

    #[tokio::test]
    async fn verify_full_and_verify_ca_check_against_sslrootcert() {
        provider();
        let port = tls_required_postgres().await;
        let ca = ca_file();
        let ca = ca.path().display();
        for mode in ["verify-full", "verify-ca"] {
            listen_and_get_notified(&format!(
                "postgresql://u@localhost:{port}/app?sslmode={mode}&sslrootcert={ca}"
            ))
            .await
            .unwrap_or_else(|e| panic!("LISTEN with {mode}: {e}"));
        }
    }

    #[tokio::test]
    async fn verify_full_refuses_a_certificate_of_an_unknown_ca() {
        provider();
        let port = tls_required_postgres().await;
        let err = listen_and_get_notified(&format!(
            "postgresql://u@localhost:{port}/app?sslmode=verify-full"
        ))
        .await
        .unwrap_err();
        assert!(err.to_lowercase().contains("certificate"), "{err}");
    }

    #[tokio::test]
    async fn verify_full_checks_the_host_name() {
        provider();
        let port = tls_required_postgres().await;
        let ca = ca_file();
        // The certificate names `localhost`, not 127.0.0.1.
        let err = listen_and_get_notified(&format!(
            "postgresql://u@127.0.0.1:{port}/app?sslmode=verify-full&sslrootcert={}",
            ca.path().display()
        ))
        .await
        .unwrap_err();
        assert!(err.to_lowercase().contains("certificate"), "{err}");
    }

    /// The server's `CLOACINA_EXTRA_CA_BUNDLE` (chart `extraCaBundle`) serves
    /// the check too.
    #[tokio::test]
    async fn verify_full_trusts_the_extra_ca_bundle() {
        provider();
        let port = tls_required_postgres().await;
        listen_with(
            &format!("postgresql://u@localhost:{port}/app?sslmode=verify-full"),
            Some(TEST_CA_PEM),
        )
        .await
        .expect("LISTEN with the bundle's CA");
    }
}
