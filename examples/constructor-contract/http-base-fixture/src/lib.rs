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

//! CLOACINA-T-1334 — a WASM provider on the shared HTTP base, built for
//! `wasm32-wasip3`.
//!
//! * `call` (task, `async fn`): sends one request with
//!   `cloacina_constructor_contract::http::send` and fails on a status from
//!   400 to 599. Sets `status`, `headers`, and `body` (text) for an inline
//!   body, or `body_path` for a body in a file; `body_len` in both cases.
//! * `credential` (task, `fn`): reads the credential
//!   `<PROVIDER>_<CONNECTION>_<KEY>` and sets `value`. A test fixture only: a
//!   real provider never puts a secret in the context.
//!
//! On the host (the `emit_manifest` build) only the structs and the manifest
//! are used; the body of `call` is for the wasm build.

#![allow(dead_code)]
#![allow(unexpected_cfgs)]

use std::collections::BTreeMap;

use cloacina_constructor_contract::ConstructorError;
use cloacina_constructor_contract::credentials;
use cloacina_macros::{constructor, constructor_provider};

/// Sends one request and sets the response in the context.
#[constructor(
    kind = task,
    name = "call",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Sends one HTTP request and sets `status`, `headers` and the body.",
    author = "CLOACINA-T-1334"
)]
pub struct Call {
    #[param(required)]
    method: String,
    #[param(required)]
    url: String,
    #[param(optional)]
    headers: Option<BTreeMap<String, String>>,
    #[param(optional)]
    body: Option<String>,
    #[param(optional)]
    timeout_ms: Option<u64>,
    #[param(optional)]
    large_body_dir: Option<String>,
}

impl Call {
    #[cfg(all(target_arch = "wasm32", target_env = "p3"))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        use cloacina_constructor_contract::http::{self, Body, Request};

        let mut request = Request::new(&self.method, &self.url);
        for (name, value) in self.headers.clone().unwrap_or_default() {
            request = request.header(name, value);
        }
        if let Some(body) = &self.body {
            request = request.body(body.as_bytes().to_vec());
        }
        if let Some(ms) = self.timeout_ms {
            request = request.timeout(std::time::Duration::from_millis(ms));
        }
        if let Some(dir) = &self.large_body_dir {
            request = request.large_body_dir(dir);
        }
        let response = http::send(request).await?;
        response.error_for_status()?;

        self.set("status", response.status);
        let headers: BTreeMap<String, String> = response.headers.iter().cloned().collect();
        self.set("headers", serde_json::json!(headers));
        self.set("body_len", response.body.len());
        match &response.body {
            Body::Inline(bytes) => self.set("body", String::from_utf8_lossy(bytes).into_owned()),
            Body::File { path, .. } => self.set("body_path", path.display().to_string()),
        }
        Ok(())
    }

    #[cfg(not(all(target_arch = "wasm32", target_env = "p3")))]
    async fn execute(&self) -> Result<(), ConstructorError> {
        Err(ConstructorError::msg(
            "`call` runs in the wasm32-wasip3 build",
        ))
    }
}

/// Reads the credential `<PROVIDER>_<CONNECTION>_<KEY>` and sets `value`.
#[constructor(
    kind = task,
    name = "credential",
    version = "0.1.0",
    contract = cloacina_constructor_contract,
    description = "Reads a credential from the environment and sets `value` (test only).",
    author = "CLOACINA-T-1334"
)]
pub struct Credential {
    #[param(required)]
    provider: String,
    #[param(required)]
    connection: String,
    #[param(required)]
    key: String,
}

impl Credential {
    fn execute(&self) -> Result<(), ConstructorError> {
        let value = credentials::read(&self.provider, &self.connection, &self.key)?;
        self.set("value", value);
        Ok(())
    }
}

constructor_provider!(
    contract = cloacina_constructor_contract,
    task = [Call, Credential],
);
