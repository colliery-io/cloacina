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

//! Host-side `Trigger` adapter that sends `poll()` through fidius FFI to a
//! packaged cdylib.
//!
//! Background: `Runtime::seed_from_inventory` sees only the `inventory::iter`
//! entries of code that links against the SAME compilation of
//! `cloacina-workflow-plugin`. Most cdylibs compile on their own: every
//! fixture under `examples/fixtures/*` and most user workflows. Each is a
//! separate Cargo project with its own build of `cloacina-workflow-plugin`.
//! So their inventory entries go into a private linker section that the host
//! cannot read.
//!
//! The reconciler does not drop the workflow triggers of those packages. It
//! builds one `FfiTriggerImpl` for each trigger that the FFI declares. On the
//! host, it is a normal `cloacina_workflow::Trigger`. But its `poll()` calls
//! method index 6 (`invoke_trigger_poll`) on the plugin handle of the cdylib.
//! That method reads the local inventory of the cdylib. It runs the `poll()`
//! body of the user on the own tokio runtime of the cdylib.

use cloacina_workflow::{Context, Trigger, TriggerError, TriggerResult};
use cloacina_workflow_plugin::{
    METHOD_INVOKE_TRIGGER_POLL, TriggerInvokeRequest, TriggerInvokeResult,
};
use std::sync::Arc;
use std::time::Duration;

/// Host-side `Trigger` impl that calls a packaged cdylib through fidius. It
/// keeps a copy of the metadata (`name`, `poll_interval`, `allow_concurrent`,
/// `cron_expression`) that the caller gives at registration. So the
/// synchronous accessors do not cross the FFI boundary; only `poll()` does.
pub struct FfiTriggerImpl {
    handle: Arc<fidius_host::PluginHandle>,
    name: String,
    poll_interval: Duration,
    allow_concurrent: bool,
    cron_expression: Option<String>,
    poll_timeout: Option<Duration>,
}

impl FfiTriggerImpl {
    /// Open the poll trigger `name` of the packaged library at `path` on an
    /// agent (CLOACINA-T-1292). A trigger that a provider member runs loads
    /// from `provider_root`, the staged providers of the package. For any
    /// other trigger, the poll goes through the library, as in `open`.
    ///
    /// # Errors
    ///
    /// Returns an error text when the library does not load, or exposes no plugin.
    /// It also returns one when the interface version does not match, or the
    /// trigger metadata call fails. A provider member trigger also fails when the
    /// package has no bundled providers, or when its load fails. Without the
    /// `constructors-wasm` feature, a provider member trigger always fails.
    pub fn open_poll_trigger(
        path: &std::path::Path,
        name: &str,
        provider_root: Option<&std::path::Path>,
    ) -> Result<Arc<dyn cloacina_workflow::Trigger>, String> {
        let loaded = crate::registry::loader::load_native_library(path)
            .map_err(|e| format!("open the library {}: {}", path.display(), e))?;
        crate::registry::loader::package_loader::bind_engine_log(&loaded, path);
        let plugin = loaded
            .plugins
            .into_iter()
            .next()
            .ok_or_else(|| format!("the library {} exposes no plugin", path.display()))?;
        crate::registry::plugin_interface::check_plugin_interface(plugin.info.interface_version)
            .map_err(|e| format!("open the library {}: {e}", path.display()))?;
        let handle = fidius_host::PluginHandle::from_loaded(plugin)
            .map(Arc::new)
            .map_err(|e| format!("open the library {}: {e}", path.display()))?;
        let declared =
            crate::computation_graph::packaging_bridge::call_get_trigger_metadata(&handle)?
                .into_iter()
                .find(|t| t.name == name);
        if let Some(meta) = declared.filter(|t| t.member.is_some()) {
            #[cfg(feature = "constructors-wasm")]
            {
                let root = provider_root.ok_or_else(|| {
                    format!(
                        "trigger '{name}' runs a provider member, but the package has no \
                         bundled providers"
                    )
                })?;
                return crate::registry::loader::load_packaged_member_trigger_in(root, &meta)
                    .map_err(|e| e.to_string());
            }
            #[cfg(not(feature = "constructors-wasm"))]
            {
                let _ = (provider_root, meta);
                return Err(format!(
                    "trigger '{name}' runs a provider member, but this host was built \
                     without the `constructors-wasm` feature"
                ));
            }
        }
        let _ = provider_root;
        Ok(Arc::new(Self::new(
            handle,
            name.to_string(),
            Duration::from_secs(60),
            false,
            None,
        )))
    }

    /// Make a trigger from an open plugin `handle` and the metadata of the
    /// caller. The function keeps each value as it is and does not cross the
    /// FFI boundary.
    pub fn new(
        handle: Arc<fidius_host::PluginHandle>,
        name: String,
        poll_interval: Duration,
        allow_concurrent: bool,
        cron_expression: Option<String>,
    ) -> Self {
        Self {
            handle,
            name,
            poll_interval,
            allow_concurrent,
            cron_expression,
            poll_timeout: None,
        }
    }

    /// Set the time limit of one poll, the `poll_timeout` of the trigger
    /// (CLOACINA-T-1495). With `None`, the scheduler uses its own limit.
    pub fn with_poll_timeout(mut self, poll_timeout: Option<Duration>) -> Self {
        self.poll_timeout = poll_timeout;
        self
    }
}

#[cfg(feature = "test-support")]
impl FfiTriggerImpl {
    /// Open the packaged library at `path` and give its poll trigger `name`
    /// (CLOACINA-T-1077). This is the path of the agent to a Rust poll
    /// trigger. The open runs the load-time code of the library in this
    /// process.
    ///
    /// The function binds the log interface of the engine, as the package
    /// loader does (CLOACINA-T-1144). So this process writes the `tracing`
    /// and `log` lines of the trigger to its own log.
    ///
    /// # Errors
    ///
    /// Returns an error text when the library does not load, or exposes no plugin.
    /// It also returns one when the interface version does not match.
    pub fn open(
        path: &std::path::Path,
        name: &str,
        poll_interval: Duration,
        allow_concurrent: bool,
    ) -> Result<Self, String> {
        let loaded = crate::registry::loader::load_native_library(path)
            .map_err(|e| format!("open the library {}: {}", path.display(), e))?;
        crate::registry::loader::package_loader::bind_engine_log(&loaded, path);
        let plugin = loaded
            .plugins
            .into_iter()
            .next()
            .ok_or_else(|| format!("the library {} exposes no plugin", path.display()))?;
        // CLOACINA-T-1209: no trigger call into a library of another interface.
        crate::registry::plugin_interface::check_plugin_interface(plugin.info.interface_version)
            .map_err(|e| format!("open the library {}: {e}", path.display()))?;
        let handle = fidius_host::PluginHandle::from_loaded(plugin)
            .map(Arc::new)
            .map_err(|e| format!("open the library {}: {e}", path.display()))?;
        Ok(Self::new(
            handle,
            name.to_string(),
            poll_interval,
            allow_concurrent,
            None,
        ))
    }
}

impl std::fmt::Debug for FfiTriggerImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FfiTriggerImpl")
            .field("name", &self.name)
            .field("poll_interval", &self.poll_interval)
            .field("allow_concurrent", &self.allow_concurrent)
            .field("cron_expression", &self.cron_expression)
            .finish()
    }
}

#[async_trait::async_trait]
impl Trigger for FfiTriggerImpl {
    fn name(&self) -> &str {
        &self.name
    }

    fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    fn allow_concurrent(&self) -> bool {
        self.allow_concurrent
    }

    fn cron_expression(&self) -> Option<String> {
        self.cron_expression.clone()
    }

    fn poll_wait(&self) -> Option<Duration> {
        self.poll_timeout
    }

    async fn poll(&self) -> Result<TriggerResult, TriggerError> {
        Ok(self.poll_with_cursor(None).await?.0)
    }

    /// Polls the packaged trigger with its last cursor and gives back the
    /// next one (CLOACINA-T-1308). The cursor crosses the library call as
    /// JSON text.
    async fn poll_with_cursor(
        &self,
        cursor: Option<serde_json::Value>,
    ) -> Result<(TriggerResult, Option<serde_json::Value>), TriggerError> {
        let handle = self.handle.clone();
        let cursor_json = cursor
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| TriggerError::PollError {
                message: format!("FFI trigger cursor serialize failed: {}", e),
            })?;
        let request = TriggerInvokeRequest {
            trigger_name: self.name.clone(),
            cursor_json,
        };
        // call_method is sync; bounce to a blocking thread so the host's
        // async runtime stays responsive while the cdylib's tokio runtime
        // drives user poll() code. The caller's span is entered there, so
        // the trigger's log lines carry the poll's ids (CLOACINA-T-1144).
        let span = tracing::Span::current();
        let result: Result<TriggerInvokeResult, fidius_host::CallError> =
            tokio::task::spawn_blocking(move || {
                let _entered = span.enter();
                handle.call_method(METHOD_INVOKE_TRIGGER_POLL, &request)
            })
            .await
            .map_err(|e| TriggerError::PollError {
                message: format!("FFI trigger poll spawn_blocking failed: {}", e),
            })?;

        let r = result.map_err(|e| TriggerError::PollError {
            message: format!("FFI trigger poll call failed: {:?}", e),
        })?;

        if let Some(err) = r.error {
            return Err(TriggerError::PollError { message: err });
        }

        let next_cursor = r
            .cursor_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| TriggerError::PollError {
                message: format!("FFI trigger cursor parse failed: {}", e),
            })?;

        let result = if r.fire {
            let ctx = match r.context_json {
                Some(json) => {
                    Some(
                        Context::from_json(json).map_err(|e| TriggerError::PollError {
                            message: format!("FFI trigger context parse failed: {}", e),
                        })?,
                    )
                }
                None => None,
            };
            TriggerResult::Fire(ctx)
        } else {
            TriggerResult::Skip
        };
        Ok((result, next_cursor))
    }
}
