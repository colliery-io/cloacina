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

//! The extra CA file of the host for the `wasi:http` calls of WASM plugins
//! (CLOACINA-T-1398).
//!
//! The server, the agent and the compiler take `--extra-ca-bundle` or
//! [`EXTRA_CA_BUNDLE_ENV`]: a PEM file of CA certificates. The process reads
//! the file once at start with [`install_from_path`]. A missing or empty
//! file, or a certificate that is not valid, stops the start. The roots then
//! become a setting of the process, like the unpack limit and the provider
//! search path. Every WASM load of the constructor loader gives them to
//! fidius (`PluginHostBuilder::tls_roots`, `set_tls_roots`). Thus the HTTPS
//! calls of a plugin trust these CAs and also the public roots.
//!
//! The roots grant no egress: the `http` grant of the plugin and its egress
//! policy still decide each request. They apply to `wasi:http` only. A native
//! provider does not use them, and a guest that does its own TLS over
//! `wasi:sockets` does not use them.
//!
//! A child process that loads WASM plugins gets the path in
//! [`EXTRA_CA_BUNDLE_ENV`] and reads it with [`install_from_env`]. An agent
//! worker process and the describe child of the compiler are such children.
//!
//! [`EXTRA_CA_BUNDLE_ENV`]: <crate::registry::loader::extra_ca::EXTRA_CA_BUNDLE_ENV>
//! [`install_from_path`]: <crate::registry::loader::extra_ca::install_from_path>
//! [`install_from_env`]: <crate::registry::loader::extra_ca::install_from_env>

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use fidius_host::TlsRoots;

/// The variable that names the CA file, on the server, the agent, the
/// compiler and their child processes.
pub const EXTRA_CA_BUNDLE_ENV: &str = "CLOACINA_EXTRA_CA_BUNDLE";

/// A PEM file of extra CA certificates, after a read and a check.
#[derive(Clone)]
pub struct ExtraCaBundle {
    path: PathBuf,
    pem: String,
    roots: TlsRoots,
}

impl std::fmt::Debug for ExtraCaBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtraCaBundle")
            .field("path", &self.path)
            .field("certificates", &self.roots.len())
            .finish()
    }
}

/// Why the process cannot use a CA file. The text names the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraCaBundleError(String);

impl std::fmt::Display for ExtraCaBundleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ExtraCaBundleError {}

impl ExtraCaBundle {
    /// Read the PEM file at `path`. The result is an error when the read
    /// fails, when the file is empty, or when fidius refuses it. The fidius
    /// check refuses a file with no certificate or with a certificate that
    /// is not valid.
    ///
    /// fidius builds a rustls client config here. A process that has more
    /// than one rustls crypto provider must install its default provider
    /// first.
    pub(crate) fn read(path: &Path) -> Result<Self, ExtraCaBundleError> {
        let named = || format!("extra CA bundle {}", path.display());
        let bytes = std::fs::read(path)
            .map_err(|e| ExtraCaBundleError(format!("{}: cannot read the file: {e}", named())))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Err(ExtraCaBundleError(format!(
                "{}: the file is empty",
                named()
            )));
        }
        let roots = TlsRoots::from_pem(&bytes)
            .map_err(|e| ExtraCaBundleError(format!("{}: {e}", named())))?;
        Ok(Self {
            path: path.to_path_buf(),
            pem: String::from_utf8_lossy(&bytes).into_owned(),
            roots,
        })
    }

    /// The path of the file that this value comes from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The PEM text of the file.
    pub fn pem(&self) -> &str {
        &self.pem
    }

    /// The number of certificates in the file.
    pub fn len(&self) -> usize {
        self.roots.len()
    }

    /// Always false: `Self::read` refuses a file with no certificate.
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }
}

static INSTALLED: RwLock<Option<Arc<ExtraCaBundle>>> = RwLock::new(None);

/// Read the CA file at `path` and make it the setting of this process.
/// With `None` or an empty path, the function reads no file and keeps the
/// setting as it is (unset at start). Returns the CA file that it installs.
///
/// # Errors
///
/// Returns an [`ExtraCaBundleError`] when the file does not read, or when it
/// is empty. It also returns one when fidius refuses the file.
pub fn install_from_path(
    path: Option<&Path>,
) -> Result<Option<Arc<ExtraCaBundle>>, ExtraCaBundleError> {
    let Some(path) = path.filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(None);
    };
    let bundle = Arc::new(ExtraCaBundle::read(path)?);
    *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(bundle.clone());
    Ok(Some(bundle))
}

/// [`install_from_path`] with the path in [`EXTRA_CA_BUNDLE_ENV`]: for a child
/// process that its parent gave the path.
///
/// # Errors
///
/// Returns an [`ExtraCaBundleError`] in the cases of [`install_from_path`].
pub fn install_from_env() -> Result<Option<Arc<ExtraCaBundle>>, ExtraCaBundleError> {
    let path = std::env::var_os(EXTRA_CA_BUNDLE_ENV).map(PathBuf::from);
    install_from_path(path.as_deref())
}

/// The CA file of this process, if the process installed one.
pub fn installed() -> Option<Arc<ExtraCaBundle>> {
    INSTALLED.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The roots of the CA file of this process, if the process installed one.
/// The constructor loader gives these roots to fidius.
pub(crate) fn tls_roots() -> Option<TlsRoots> {
    installed().map(|bundle| bundle.roots.clone())
}

/// The value of [`EXTRA_CA_BUNDLE_ENV`] for a child process: the path of
/// the CA file of this process, if the process installed one.
pub fn child_env_value() -> Option<PathBuf> {
    installed().map(|bundle| bundle.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test CA, made for the agent's TLS tests (`cloacina-agent`
    /// `tls.rs`); valid until 2126.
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

    fn write(dir: &tempfile::TempDir, name: &str, contents: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn a_good_bundle_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "ca.pem", TEST_CA_PEM.as_bytes());
        let bundle = ExtraCaBundle::read(&path).expect("the bundle is read");
        assert_eq!(bundle.len(), 1);
        assert_eq!(bundle.path(), path.as_path());
        assert_eq!(bundle.pem(), TEST_CA_PEM);
    }

    #[test]
    fn two_certificates_in_one_bundle_are_both_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            &dir,
            "two.pem",
            format!("{TEST_CA_PEM}{TEST_CA_PEM}").as_bytes(),
        );
        assert_eq!(ExtraCaBundle::read(&path).unwrap().len(), 2);
    }

    #[test]
    fn an_empty_bundle_is_refused_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "empty.pem", b"\n  \n");
        let err = ExtraCaBundle::read(&path).unwrap_err().to_string();
        assert!(err.contains(&path.display().to_string()), "{err}");
        assert!(err.contains("the file is empty"), "{err}");
    }

    #[test]
    fn a_bundle_with_no_certificate_is_refused_with_the_fidius_reason() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(&dir, "garbage.pem", b"this is not a certificate\n");
        let err = ExtraCaBundle::read(&path).unwrap_err().to_string();
        assert!(err.contains(&path.display().to_string()), "{err}");
        assert!(err.contains("no certificate"), "{err}");
    }

    #[test]
    fn a_certificate_that_is_not_valid_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            &dir,
            "bad.pem",
            b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        );
        let err = ExtraCaBundle::read(&path).unwrap_err().to_string();
        assert!(err.contains(&path.display().to_string()), "{err}");
        assert!(err.contains("TLS roots:"), "{err}");
    }

    #[test]
    fn a_missing_file_is_refused_with_its_path() {
        let err = ExtraCaBundle::read(Path::new("/nonexistent/cloacina/extra-ca.pem"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("/nonexistent/cloacina/extra-ca.pem"), "{err}");
        assert!(err.contains("cannot read the file"), "{err}");
    }

    #[test]
    fn no_path_installs_nothing() {
        assert!(install_from_path(None).unwrap().is_none());
        assert!(install_from_path(Some(Path::new(""))).unwrap().is_none());
    }
}
