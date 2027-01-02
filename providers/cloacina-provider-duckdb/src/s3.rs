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

//! Objects in S3 (CLOACINA-T-1362, COLLIERY-I-0696 decisions 34 and 35).
//!
//! A call whose SQL or output path names `s3://` gets DuckDB's `httpfs`
//! extension and an S3 secret first:
//!
//! - `httpfs` is installed and loaded at run time. DuckDB installs it from its
//!   extension site, or from the mirror in `DUCKDB_EXTENSION_REPOSITORY`. An
//!   operator who pre-installs it in the agent image sets
//!   `DUCKDB_EXTENSION_DIRECTORY` to that folder.
//! - The credentials come from the AWS SDK credential chain (environment,
//!   profile, workload identity). The SDK caches and refreshes them; the
//!   member gives the current ones to DuckDB as a secret before each call.
//! - `SSL_CERT_FILE`, when set, is DuckDB's CA certificate file too, as it is
//!   for the AWS SDK.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use aws_credential_types::provider::ProvideCredentials;
use cloacina_constructor_contract::ConstructorError;
use duckdb::Connection;

/// The name of the S3 secret that the provider makes in each database.
const SECRET_NAME: &str = "cloacina_s3";

/// True when `text` names an S3 object.
pub fn names_s3(text: &str) -> bool {
    text.contains("s3://")
}

/// Where a member reaches S3: its config.
#[derive(Clone, Debug, Default)]
pub struct S3Place {
    /// Empty: the region of the SDK chain (`AWS_REGION`, the profile).
    pub region: String,
    /// Empty: AWS, or `AWS_ENDPOINT_URL` when it is set.
    pub endpoint: String,
}

/// The settings that one call gives to DuckDB.
#[derive(Clone)]
pub struct S3Setup {
    key_id: String,
    secret: String,
    session_token: Option<String>,
    region: Option<String>,
    /// `host:port` and TLS, for an S3-compatible endpoint.
    endpoint: Option<(String, bool)>,
}

// No `Debug` derive: the secret must not reach a log line.
impl std::fmt::Debug for S3Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Setup")
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

/// The SDK config of a place, made once for each tokio runtime of the provider
/// load. Its credential chain can keep connections that live on the runtime that
/// opened them (CLOACINA-T-1407).
async fn sdk_config(place: &S3Place) -> Arc<aws_config::SdkConfig> {
    type Key = (tokio::runtime::Id, String, String);
    static CONFIGS: OnceLock<tokio::sync::Mutex<HashMap<Key, Arc<aws_config::SdkConfig>>>> =
        OnceLock::new();
    let map = CONFIGS.get_or_init(Default::default);
    let runtime = tokio::runtime::Handle::current().id();
    let key = (runtime, place.region.clone(), place.endpoint.clone());
    let mut map = map.lock().await;
    if let Some(c) = map.get(&key) {
        return c.clone();
    }
    let mut loader = aws_config::defaults(aws_config::BehaviorVersion::latest());
    if !place.region.is_empty() {
        loader = loader.region(aws_config::Region::new(place.region.clone()));
    }
    if !place.endpoint.is_empty() {
        loader = loader.endpoint_url(&place.endpoint);
    }
    let c = Arc::new(loader.load().await);
    map.insert(key, c.clone());
    c
}

/// Splits an endpoint URL into `host:port` and whether it uses TLS.
fn endpoint_parts(url: &str) -> Result<(String, bool), ConstructorError> {
    let (tls, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(ConstructorError::msg(format!(
            "S3 endpoint `{url}` must start with https:// or http://"
        )));
    };
    let host = rest.trim_end_matches('/');
    if host.is_empty() || host.contains('/') {
        return Err(ConstructorError::msg(format!(
            "S3 endpoint `{url}` must be a scheme, a host and a port only"
        )));
    }
    Ok((host.to_string(), tls))
}

/// Resolves the credentials and the endpoint of `place`.
pub async fn setup(place: &S3Place) -> Result<S3Setup, ConstructorError> {
    let sdk = sdk_config(place).await;
    let provider = sdk
        .credentials_provider()
        .ok_or_else(|| ConstructorError::msg("S3: the AWS SDK found no credential provider"))?;
    let creds = provider.provide_credentials().await.map_err(|e| {
        ConstructorError::msg(format!(
            "S3: the AWS SDK credential chain gave no credentials: {e}"
        ))
    })?;
    let endpoint = match sdk.endpoint_url() {
        Some(url) => Some(endpoint_parts(url)?),
        None => None,
    };
    Ok(S3Setup {
        key_id: creds.access_key_id().to_string(),
        secret: creds.secret_access_key().to_string(),
        session_token: creds.session_token().map(str::to_string),
        region: sdk.region().map(|r| r.to_string()),
        endpoint,
    })
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// What each database has: `httpfs` loaded, and a fingerprint of the secret
/// last set (so an unchanged secret is not set again).
#[derive(Default)]
struct DbState {
    loaded: bool,
    secret: Option<u64>,
}

fn states() -> &'static Mutex<HashMap<String, std::sync::Arc<Mutex<DbState>>>> {
    static STATES: OnceLock<Mutex<HashMap<String, std::sync::Arc<Mutex<DbState>>>>> =
        OnceLock::new();
    STATES.get_or_init(Default::default)
}

fn fingerprint(s: &S3Setup) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        &s.key_id,
        &s.secret,
        &s.session_token,
        &s.region,
        &s.endpoint,
    )
        .hash(&mut h);
    h.finish()
}

/// Loads `httpfs` on the database of `c` and sets the S3 secret, when the
/// credentials or the place changed. Runs on the blocking thread of the call.
///
/// One lock per database: two calls that create the secret at the same time
/// make DuckDB fail with a catalog write-write conflict.
pub fn apply(c: &Connection, database: &str, s: &S3Setup) -> Result<(), ConstructorError> {
    let state = states()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(database.to_string())
        .or_default()
        .clone();
    let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
    let run = |sql: &str, what: &str| {
        c.execute_batch(sql)
            .map_err(|e| ConstructorError::msg(format!("S3: {what}: {e}")))
    };
    // These settings belong to the connection: set them on each one.
    if let Some(dir) = env_var("DUCKDB_EXTENSION_DIRECTORY") {
        run(
            &format!("SET extension_directory = {};", quote(&dir)),
            "set the extension directory",
        )?;
    }
    if let Some(repo) = env_var("DUCKDB_EXTENSION_REPOSITORY") {
        run(
            &format!("SET custom_extension_repository = {};", quote(&repo)),
            "set the extension repository",
        )?;
    }
    // Install and load once per database.
    if !state.loaded {
        run(
            "INSTALL httpfs; LOAD httpfs;",
            "install and load the httpfs extension",
        )?;
        state.loaded = true;
    }
    if let Some(ca) = env_var("SSL_CERT_FILE") {
        run(
            &format!("SET ca_cert_file = {};", quote(&ca)),
            "set the CA certificate file",
        )?;
    }

    let print = fingerprint(s);
    if state.secret == Some(print) {
        return Ok(());
    }
    let mut opts = vec![
        "TYPE s3".to_string(),
        format!("KEY_ID {}", quote(&s.key_id)),
        format!("SECRET {}", quote(&s.secret)),
    ];
    if let Some(t) = &s.session_token {
        opts.push(format!("SESSION_TOKEN {}", quote(t)));
    }
    if let Some(r) = &s.region {
        opts.push(format!("REGION {}", quote(r)));
    }
    if let Some((host, tls)) = &s.endpoint {
        opts.push(format!("ENDPOINT {}", quote(host)));
        opts.push("URL_STYLE 'path'".to_string());
        opts.push(format!("USE_SSL {tls}"));
    }
    c.execute_batch(&format!(
        "CREATE OR REPLACE SECRET {SECRET_NAME} ({});",
        opts.join(", ")
    ))
    .map_err(|e| {
        // DuckDB's message can quote the statement: take the values out.
        let mut text = e.to_string();
        for v in [Some(&s.key_id), Some(&s.secret), s.session_token.as_ref()]
            .into_iter()
            .flatten()
            .filter(|v| !v.is_empty())
        {
            text = text.replace(v.as_str(), "***");
        }
        ConstructorError::msg(format!("S3: DuckDB refused the S3 secret: {text}"))
    })?;
    state.secret = Some(print);
    Ok(())
}

/// Records the S3 place of each database. A DuckDB database has one secret
/// of this provider, so the members that use S3 on one `database` must share
/// a region and an endpoint. A member with another place fails, and the
/// message says to use another `database`.
pub fn claim(database: &str, place: &S3Place) -> Result<(), ConstructorError> {
    static PLACES: OnceLock<Mutex<HashMap<String, (String, String)>>> = OnceLock::new();
    let mut map = PLACES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let want = (place.region.clone(), place.endpoint.clone());
    match map.get(database) {
        Some(have) if *have != want => Err(ConstructorError::msg(format!(
            "database `{database}` already reaches S3 with region `{}` and endpoint `{}`; \
             a member with region `{}` and endpoint `{}` needs another `database`",
            have.0, have.1, want.0, want.1
        ))),
        Some(_) => Ok(()),
        None => {
            map.insert(database.to_string(), want);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_split_into_host_and_tls() {
        assert_eq!(
            endpoint_parts("https://127.0.0.1:9297").unwrap(),
            ("127.0.0.1:9297".into(), true)
        );
        assert_eq!(
            endpoint_parts("http://minio:9000/").unwrap(),
            ("minio:9000".into(), false)
        );
        assert!(endpoint_parts("minio:9000").is_err());
        assert!(endpoint_parts("https://host/path").is_err());
    }

    #[test]
    fn s3_paths_are_seen() {
        assert!(names_s3("SELECT * FROM read_parquet('s3://b/k.parquet')"));
        assert!(!names_s3("SELECT 1"));
    }

    #[test]
    fn one_database_keeps_one_s3_place() {
        let a = S3Place {
            region: "eu-west-1".into(),
            endpoint: String::new(),
        };
        let b = S3Place {
            region: "us-east-1".into(),
            endpoint: String::new(),
        };
        claim("t1362_claim", &a).unwrap();
        claim("t1362_claim", &a).unwrap();
        let err = claim("t1362_claim", &b).unwrap_err().to_string();
        assert!(err.contains("another `database`"), "{err}");
        claim("t1362_claim_other", &b).unwrap();
    }

    #[test]
    fn a_quote_in_a_value_is_doubled() {
        assert_eq!(quote("a'b"), "'a''b'");
    }

    #[test]
    fn debug_does_not_show_the_secret() {
        let s = S3Setup {
            key_id: "AKIDEXAMPLE".into(),
            secret: "very-secret".into(),
            session_token: Some("tok".into()),
            region: Some("us-east-1".into()),
            endpoint: None,
        };
        let d = format!("{s:?}");
        assert!(!d.contains("very-secret") && !d.contains("AKIDEXAMPLE") && !d.contains("tok"));
    }

    /// CLOACINA-T-1407: each runtime gets its own config.
    #[test]
    fn each_runtime_gets_its_own_config() {
        fn on_a_new_runtime() -> (Arc<aws_config::SdkConfig>, Arc<aws_config::SdkConfig>) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            // Makes configs only: no call goes to this endpoint.
            let place = S3Place {
                region: "us-east-1".into(),
                endpoint: "https://192.0.2.10:1407".into(),
            };
            rt.block_on(async { (sdk_config(&place).await, sdk_config(&place).await) })
        }
        let (a1, a2) = on_a_new_runtime();
        assert!(Arc::ptr_eq(&a1, &a2), "one config for one runtime");
        let (b1, _) = on_a_new_runtime();
        assert!(!Arc::ptr_eq(&a1, &b1), "a new runtime gets a new config");
    }
}
