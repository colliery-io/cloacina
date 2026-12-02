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

//! Host-side `Trigger` adapter that dispatches `poll()` through a
//! packaged cdylib via fidius FFI.
//!
//! Background: `Runtime::seed_from_inventory` only sees `inventory::iter`
//! entries that were submitted by code linked against the SAME
//! compilation of `cloacina-workflow-plugin`. Independently-compiled
//! cdylibs (every fixture under `examples/fixtures/*` and most user
//! workflows) are separate workspaces with their own `cloacina-workflow-
//! plugin` build, so their inventory submissions land in a private
//! linker section the host can't enumerate. Instead of giving up on
//! workflow-trigger subscriptions for those packages, the reconciler
//! builds an `FfiTriggerImpl` per FFI-declared trigger: the host-side
//! impl looks like a normal `cloacina_workflow::Trigger`, but its
//! `poll()` calls method index 6 (`invoke_trigger_poll`) on the
//! cdylib's plugin handle, which walks the cdylib's local inventory
//! and runs the user's `poll()` body on the cdylib's own tokio
//! runtime.

use cloacina_workflow::{Context, Trigger, TriggerError, TriggerResult};
use cloacina_workflow_plugin::{
    METHOD_INVOKE_TRIGGER_POLL, TriggerInvokeRequest, TriggerInvokeResult,
};
use std::sync::Arc;
use std::time::Duration;

/// Host-side `Trigger` impl that proxies to a packaged cdylib through
/// fidius. Cached metadata (`name`, `poll_interval`, `allow_concurrent`,
/// `cron_expression`) comes from `get_trigger_metadata` at registration
/// time, so the synchronous accessors don't cross the FFI boundary —
/// only `poll()` does.
pub struct FfiTriggerImpl {
    handle: Arc<fidius_host::PluginHandle>,
    name: String,
    poll_interval: Duration,
    allow_concurrent: bool,
    cron_expression: Option<String>,
}

impl FfiTriggerImpl {
    /// Open the packaged library at `path` and give the poll trigger `name`
    /// of it (CLOACINA-T-1077): the agent's path to a Rust poll trigger.
    /// Opening the library runs its load-time code in this process.
    ///
    /// The engine's log interface is bound, as the package loader binds it
    /// (CLOACINA-T-1144), so the trigger's `tracing` and `log` lines are
    /// written in this process's log.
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
        let handle = Arc::new(fidius_host::PluginHandle::from_loaded(plugin));
        Ok(Self::new(
            handle,
            name.to_string(),
            poll_interval,
            allow_concurrent,
            None,
        ))
    }

    /// Open the poll trigger `name` of the packaged library at `path` on an
    /// agent (CLOACINA-T-1292). A trigger that a provider member runs loads
    /// from `provider_root`, the package's staged providers; any other trigger
    /// is polled through the library, as [`Self::open`] does.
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
        let handle = Arc::new(fidius_host::PluginHandle::from_loaded(plugin));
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
        }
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
