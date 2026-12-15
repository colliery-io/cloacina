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

//! The CLI wrapper over the published `cloacina-client` crate (CLOACINA-T-0646).
//!
//! The HTTP client is in `crates/cloacina-client`, so other users get the same
//! API as the CLI. This wrapper keeps the parts that only the CLI needs: the
//! `ClientContext` resolution and the map from `CliError` to exit codes. It
//! sends all other calls to the crate.

use std::sync::Arc;

use serde::de::DeserializeOwned;

use crate::shared::client_ctx::ClientContext;
use crate::shared::error::CliError;

/// The shared HTTP client of all verb handlers.
pub(crate) struct CliClient {
    ctx: ClientContext,
    inner: cloacina_client::Client,
}

/// Ask the user to confirm a destructive operation. When stdin is not a
/// TTY, return an error: a script, for example in CI, must pass `--force`.
pub(crate) fn confirm_destructive(action: &str) -> Result<(), CliError> {
    use std::io::{self, BufRead, IsTerminal, Write};
    if !io::stdin().is_terminal() {
        return Err(CliError::UserError(format!(
            "refusing to {action} without --force (stdin is not a TTY)"
        )));
    }
    print!("{action}? [y/N] ");
    io::stdout().flush().ok();
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(CliError::Io)?;
    if line.trim().eq_ignore_ascii_case("y") {
        Ok(())
    } else {
        Err(CliError::UserError("cancelled".into()))
    }
}

impl CliClient {
    pub(crate) fn new(ctx: ClientContext) -> Result<Arc<Self>, CliError> {
        // CLOACINA-T-1086: a user agent with this release, and one warning on
        // stderr when the server is of another minor. The call goes on.
        let mut builder = cloacina_client::ClientBuilder::new(&ctx.server)
            .api_key(&ctx.api_key)
            .user_agent(format!("cloacinactl/{}", env!("CARGO_PKG_VERSION")))
            .on_server_version(Arc::new(|server: &str| {
                if let Some(warning) =
                    cloacina_client::version::client_skew_warning(env!("CARGO_PKG_VERSION"), server)
                {
                    eprintln!("{warning}");
                }
            }));
        if let Some(tenant) = &ctx.tenant {
            builder = builder.tenant(tenant);
        }
        let inner = builder.build().map_err(CliError::from)?;
        Ok(Arc::new(Self { ctx, inner }))
    }

    pub(crate) fn ctx(&self) -> &ClientContext {
        &self.ctx
    }

    /// The published client under this wrapper, for typed and WebSocket
    /// calls.
    pub(crate) fn inner(&self) -> &cloacina_client::Client {
        &self.inner
    }

    /// Typed GET.
    pub(crate) async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, CliError> {
        self.inner.get_json(path).await.map_err(CliError::from)
    }

    /// Typed POST, with a JSON body.
    pub(crate) async fn post<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, CliError> {
        self.inner
            .post_json(path, body)
            .await
            .map_err(CliError::from)
    }

    /// Typed PUT, with a JSON body.
    pub(crate) async fn put<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, CliError> {
        self.inner
            .put_json(path, body)
            .await
            .map_err(CliError::from)
    }

    pub(crate) async fn patch<B: serde::Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, CliError> {
        self.inner
            .patch_json(path, body)
            .await
            .map_err(CliError::from)
    }

    /// DELETE with no response body.
    pub(crate) async fn delete(&self, path: &str) -> Result<(), CliError> {
        self.inner.delete_path(path).await.map_err(CliError::from)
    }
}
