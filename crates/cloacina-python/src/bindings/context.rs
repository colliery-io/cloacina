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

//! `DefaultRunnerConfig`: the Python class for the settings of a
//! `DefaultRunner`, such as concurrency, timeouts, pool size, recovery and
//! cron scheduling. It wraps `cloacina::runner::DefaultRunnerConfig`.

// PyContext has moved to crate::context.
// Re-export for internal crate compatibility.
pub use crate::context::PyContext;

use pyo3::prelude::*;

/// `PyDefaultRunnerConfig`: the Python wrapper of the Rust
/// `DefaultRunnerConfig`.
#[pyclass(name = "DefaultRunnerConfig", from_py_object)]
#[derive(Debug, Clone)]
pub struct PyDefaultRunnerConfig {
    inner: cloacina::runner::DefaultRunnerConfig,
}

#[pymethods]
impl PyDefaultRunnerConfig {
    /// Creates a `DefaultRunnerConfig`. Each parameter that you do not give
    /// keeps its default.
    ///
    /// # Errors
    ///
    /// Returns a `ValueError` when the configuration is not valid.
    #[new]
    #[pyo3(signature = (
        max_concurrent_tasks = None,
        scheduler_poll_interval_ms = None,
        task_timeout_seconds = None,
        workflow_timeout_seconds = None,
        db_pool_size = None,
        enable_recovery = None,
        enable_cron_scheduling = None,
        cron_poll_interval_seconds = None,
        cron_max_catchup_executions = None,
        cron_enable_recovery = None,
        cron_recovery_interval_seconds = None,
        cron_lost_threshold_minutes = None,
        cron_max_recovery_age_seconds = None,
        cron_max_recovery_attempts = None
    ))]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        max_concurrent_tasks: Option<usize>,
        scheduler_poll_interval_ms: Option<u64>,
        task_timeout_seconds: Option<u64>,
        workflow_timeout_seconds: Option<u64>,
        db_pool_size: Option<u32>,
        enable_recovery: Option<bool>,
        enable_cron_scheduling: Option<bool>,
        cron_poll_interval_seconds: Option<u64>,
        cron_max_catchup_executions: Option<usize>,
        cron_enable_recovery: Option<bool>,
        cron_recovery_interval_seconds: Option<u64>,
        cron_lost_threshold_minutes: Option<i32>,
        cron_max_recovery_age_seconds: Option<u64>,
        cron_max_recovery_attempts: Option<usize>,
    ) -> pyo3::PyResult<Self> {
        use std::time::Duration;

        let mut builder = cloacina::runner::DefaultRunnerConfig::builder();

        if let Some(val) = max_concurrent_tasks {
            builder = builder.max_concurrent_tasks(val);
        }
        if let Some(val) = scheduler_poll_interval_ms {
            builder = builder.scheduler_poll_interval(Duration::from_millis(val));
        }
        if let Some(val) = task_timeout_seconds {
            builder = builder.task_timeout(Duration::from_secs(val));
        }
        if let Some(val) = workflow_timeout_seconds {
            builder = builder.workflow_timeout(Some(Duration::from_secs(val)));
        }
        if let Some(val) = db_pool_size {
            builder = builder.db_pool_size(val);
        }
        if let Some(val) = enable_recovery {
            builder = builder.enable_recovery(val);
        }
        if let Some(val) = enable_cron_scheduling {
            builder = builder.enable_cron_scheduling(val);
        }
        if let Some(val) = cron_poll_interval_seconds {
            builder = builder.cron_poll_interval(Duration::from_secs(val));
        }
        if let Some(val) = cron_max_catchup_executions {
            builder = builder.cron_max_catchup_executions(val);
        }
        if let Some(val) = cron_enable_recovery {
            builder = builder.cron_enable_recovery(val);
        }
        if let Some(val) = cron_recovery_interval_seconds {
            builder = builder.cron_recovery_interval(Duration::from_secs(val));
        }
        if let Some(val) = cron_lost_threshold_minutes {
            builder = builder.cron_lost_threshold_minutes(val);
        }
        if let Some(val) = cron_max_recovery_age_seconds {
            builder = builder.cron_max_recovery_age(Duration::from_secs(val));
        }
        if let Some(val) = cron_max_recovery_attempts {
            builder = builder.cron_max_recovery_attempts(val);
        }

        Ok(PyDefaultRunnerConfig {
            inner: builder.build().map_err(|e| {
                pyo3::exceptions::PyValueError::new_err(format!("Invalid configuration: {}", e))
            })?,
        })
    }

    /// Creates a `DefaultRunnerConfig` with all default values.
    #[staticmethod]
    #[allow(clippy::should_implement_trait)]
    pub fn default() -> Self {
        PyDefaultRunnerConfig {
            inner: cloacina::runner::DefaultRunnerConfig::default(),
        }
    }

    /// The maximum number of tasks that run at the same time.
    #[getter]
    pub fn max_concurrent_tasks(&self) -> usize {
        self.inner.max_concurrent_tasks()
    }

    /// The interval of the scheduler poll, in milliseconds.
    #[getter]
    pub fn scheduler_poll_interval_ms(&self) -> u64 {
        self.inner.scheduler_poll_interval().as_millis() as u64
    }

    /// The timeout of one task, in seconds.
    #[getter]
    pub fn task_timeout_seconds(&self) -> u64 {
        self.inner.task_timeout().as_secs()
    }

    /// The timeout of one workflow execution, in seconds. `None` means no timeout.
    #[getter]
    pub fn workflow_timeout_seconds(&self) -> Option<u64> {
        self.inner.workflow_timeout().map(|d| d.as_secs())
    }

    /// The size of the database connection pool.
    #[getter]
    pub fn db_pool_size(&self) -> u32 {
        self.inner.db_pool_size()
    }

    /// True when automatic recovery is on.
    #[getter]
    pub fn enable_recovery(&self) -> bool {
        self.inner.enable_recovery()
    }

    /// True when cron scheduling is on.
    #[getter]
    pub fn enable_cron_scheduling(&self) -> bool {
        self.inner.enable_cron_scheduling()
    }

    /// The interval of the cron poll, in seconds.
    #[getter]
    pub fn cron_poll_interval_seconds(&self) -> u64 {
        self.inner.cron_poll_interval().as_secs()
    }

    /// The maximum number of catch-up executions for missed cron fire times.
    #[getter]
    pub fn cron_max_catchup_executions(&self) -> usize {
        self.inner.cron_max_catchup_executions()
    }

    /// True when cron recovery is on.
    #[getter]
    pub fn cron_enable_recovery(&self) -> bool {
        self.inner.cron_enable_recovery()
    }

    /// The interval of the cron recovery check, in seconds.
    #[getter]
    pub fn cron_recovery_interval_seconds(&self) -> u64 {
        self.inner.cron_recovery_interval().as_secs()
    }

    /// The number of minutes before the runner treats an execution as lost.
    #[getter]
    pub fn cron_lost_threshold_minutes(&self) -> i32 {
        self.inner.cron_lost_threshold_minutes()
    }

    /// The maximum age of the executions to recover, in seconds.
    #[getter]
    pub fn cron_max_recovery_age_seconds(&self) -> u64 {
        self.inner.cron_max_recovery_age().as_secs()
    }

    /// The maximum number of cron recovery attempts.
    #[getter]
    pub fn cron_max_recovery_attempts(&self) -> usize {
        self.inner.cron_max_recovery_attempts()
    }

    /// Sets the maximum number of tasks that run at the same time.
    #[setter]
    pub fn set_max_concurrent_tasks(&mut self, value: usize) {
        self.inner = self.rebuild(|b| b.max_concurrent_tasks(value));
    }

    /// Sets the interval of the scheduler poll, in milliseconds.
    #[setter]
    pub fn set_scheduler_poll_interval_ms(&mut self, value: u64) {
        self.inner =
            self.rebuild(|b| b.scheduler_poll_interval(std::time::Duration::from_millis(value)));
    }

    /// Sets the timeout of one task, in seconds.
    #[setter]
    pub fn set_task_timeout_seconds(&mut self, value: u64) {
        self.inner = self.rebuild(|b| b.task_timeout(std::time::Duration::from_secs(value)));
    }

    /// Sets the timeout of one workflow execution, in seconds. `None` removes the timeout.
    #[setter]
    pub fn set_workflow_timeout_seconds(&mut self, value: Option<u64>) {
        self.inner =
            self.rebuild(|b| b.workflow_timeout(value.map(std::time::Duration::from_secs)));
    }

    /// Sets the size of the database connection pool.
    #[setter]
    pub fn set_db_pool_size(&mut self, value: u32) {
        self.inner = self.rebuild(|b| b.db_pool_size(value));
    }

    /// Turns automatic recovery on or off.
    #[setter]
    pub fn set_enable_recovery(&mut self, value: bool) {
        self.inner = self.rebuild(|b| b.enable_recovery(value));
    }

    /// Turns cron scheduling on or off.
    #[setter]
    pub fn set_enable_cron_scheduling(&mut self, value: bool) {
        self.inner = self.rebuild(|b| b.enable_cron_scheduling(value));
    }

    /// Sets the interval of the cron poll, in seconds.
    #[setter]
    pub fn set_cron_poll_interval_seconds(&mut self, value: u64) {
        self.inner = self.rebuild(|b| b.cron_poll_interval(std::time::Duration::from_secs(value)));
    }

    /// Sets the maximum number of catch-up executions for missed cron fire times.
    #[setter]
    pub fn set_cron_max_catchup_executions(&mut self, value: usize) {
        self.inner = self.rebuild(|b| b.cron_max_catchup_executions(value));
    }

    /// Turns cron recovery on or off.
    #[setter]
    pub fn set_cron_enable_recovery(&mut self, value: bool) {
        self.inner = self.rebuild(|b| b.cron_enable_recovery(value));
    }

    /// Sets the interval of the cron recovery check, in seconds.
    #[setter]
    pub fn set_cron_recovery_interval_seconds(&mut self, value: u64) {
        self.inner =
            self.rebuild(|b| b.cron_recovery_interval(std::time::Duration::from_secs(value)));
    }

    /// Sets the number of minutes before the runner treats an execution as lost.
    #[setter]
    pub fn set_cron_lost_threshold_minutes(&mut self, value: i32) {
        self.inner = self.rebuild(|b| b.cron_lost_threshold_minutes(value));
    }

    /// Sets the maximum age of the executions to recover, in seconds.
    #[setter]
    pub fn set_cron_max_recovery_age_seconds(&mut self, value: u64) {
        self.inner =
            self.rebuild(|b| b.cron_max_recovery_age(std::time::Duration::from_secs(value)));
    }

    /// Sets the maximum number of cron recovery attempts.
    #[setter]
    pub fn set_cron_max_recovery_attempts(&mut self, value: usize) {
        self.inner = self.rebuild(|b| b.cron_max_recovery_attempts(value));
    }

    /// Gives the configuration as a dict.
    ///
    /// # Errors
    ///
    /// Returns an error when Python cannot set an item of the dict.
    pub fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let dict = pyo3::types::PyDict::new(py);

        dict.set_item("max_concurrent_tasks", self.inner.max_concurrent_tasks())?;
        dict.set_item(
            "scheduler_poll_interval_ms",
            self.inner.scheduler_poll_interval().as_millis() as u64,
        )?;
        dict.set_item("task_timeout_seconds", self.inner.task_timeout().as_secs())?;
        dict.set_item(
            "workflow_timeout_seconds",
            self.inner.workflow_timeout().map(|d| d.as_secs()),
        )?;
        dict.set_item("db_pool_size", self.inner.db_pool_size())?;
        dict.set_item("enable_recovery", self.inner.enable_recovery())?;
        dict.set_item(
            "enable_cron_scheduling",
            self.inner.enable_cron_scheduling(),
        )?;
        dict.set_item(
            "cron_poll_interval_seconds",
            self.inner.cron_poll_interval().as_secs(),
        )?;
        dict.set_item(
            "cron_max_catchup_executions",
            self.inner.cron_max_catchup_executions(),
        )?;
        dict.set_item("cron_enable_recovery", self.inner.cron_enable_recovery())?;
        dict.set_item(
            "cron_recovery_interval_seconds",
            self.inner.cron_recovery_interval().as_secs(),
        )?;
        dict.set_item(
            "cron_lost_threshold_minutes",
            self.inner.cron_lost_threshold_minutes(),
        )?;
        dict.set_item(
            "cron_max_recovery_age_seconds",
            self.inner.cron_max_recovery_age().as_secs(),
        )?;
        dict.set_item(
            "cron_max_recovery_attempts",
            self.inner.cron_max_recovery_attempts(),
        )?;

        Ok(dict.into())
    }

    /// Gives the string form of the configuration.
    pub fn __repr__(&self) -> String {
        format!(
            "DefaultRunnerConfig(max_concurrent_tasks={}, enable_cron_scheduling={}, db_pool_size={})",
            self.inner.max_concurrent_tasks(),
            self.inner.enable_cron_scheduling(),
            self.inner.db_pool_size()
        )
    }
}

impl PyDefaultRunnerConfig {
    /// Gives the inner Rust configuration. For internal use.
    pub(crate) fn to_rust_config(&self) -> cloacina::runner::DefaultRunnerConfig {
        self.inner.clone()
    }

    fn rebuild(
        &self,
        apply: impl FnOnce(
            cloacina::runner::DefaultRunnerConfigBuilder,
        ) -> cloacina::runner::DefaultRunnerConfigBuilder,
    ) -> cloacina::runner::DefaultRunnerConfig {
        let c = &self.inner;
        let builder = cloacina::runner::DefaultRunnerConfig::builder()
            .max_concurrent_tasks(c.max_concurrent_tasks())
            .scheduler_poll_interval(c.scheduler_poll_interval())
            .task_timeout(c.task_timeout())
            .workflow_timeout(c.workflow_timeout())
            .db_pool_size(c.db_pool_size())
            .enable_recovery(c.enable_recovery())
            .enable_cron_scheduling(c.enable_cron_scheduling())
            .cron_poll_interval(c.cron_poll_interval())
            .cron_max_catchup_executions(c.cron_max_catchup_executions())
            .cron_enable_recovery(c.cron_enable_recovery())
            .cron_recovery_interval(c.cron_recovery_interval())
            .cron_lost_threshold_minutes(c.cron_lost_threshold_minutes())
            .cron_max_recovery_age(c.cron_max_recovery_age())
            .cron_max_recovery_attempts(c.cron_max_recovery_attempts());
        apply(builder)
            .build()
            .expect("rebuild from valid config must succeed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_construction() {
        Python::initialize();
        let config = PyDefaultRunnerConfig::default();
        // Should have reasonable defaults
        assert!(config.max_concurrent_tasks() > 0);
        assert!(config.task_timeout_seconds() > 0);
        assert!(config.db_pool_size() > 0);
    }

    #[test]
    fn test_new_with_defaults() {
        Python::initialize();
        let config = PyDefaultRunnerConfig::new(
            None, None, None, None, None, None, None, None, None, None, None, None, None, None,
        )
        .unwrap();
        // Should match ::default()
        let default = PyDefaultRunnerConfig::default();
        assert_eq!(
            config.max_concurrent_tasks(),
            default.max_concurrent_tasks()
        );
        assert_eq!(
            config.task_timeout_seconds(),
            default.task_timeout_seconds()
        );
    }

    #[test]
    fn test_new_with_custom_params() {
        Python::initialize();
        let config = PyDefaultRunnerConfig::new(
            Some(16),
            Some(500),
            Some(120),
            Some(3600),
            Some(10),
            Some(true),
            Some(true),
            Some(30),
            Some(5),
            Some(true),
            Some(60),
            Some(15),
            Some(7200),
            Some(3),
        )
        .unwrap();
        assert_eq!(config.max_concurrent_tasks(), 16);
        assert_eq!(config.scheduler_poll_interval_ms(), 500);
        assert_eq!(config.task_timeout_seconds(), 120);
        assert_eq!(config.workflow_timeout_seconds(), Some(3600));
        assert_eq!(config.db_pool_size(), 10);
        assert!(config.enable_recovery());
        assert!(config.enable_cron_scheduling());
        assert_eq!(config.cron_poll_interval_seconds(), 30);
        assert_eq!(config.cron_max_catchup_executions(), 5);
        assert!(config.cron_enable_recovery());
        assert_eq!(config.cron_recovery_interval_seconds(), 60);
        assert_eq!(config.cron_lost_threshold_minutes(), 15);
        assert_eq!(config.cron_max_recovery_age_seconds(), 7200);
        assert_eq!(config.cron_max_recovery_attempts(), 3);
    }

    #[test]
    fn test_repr() {
        Python::initialize();
        let config = PyDefaultRunnerConfig::default();
        let repr = config.__repr__();
        assert!(repr.starts_with("DefaultRunnerConfig("));
        assert!(repr.contains("max_concurrent_tasks="));
        assert!(repr.contains("db_pool_size="));
    }

    #[test]
    fn test_setters() {
        Python::initialize();
        let mut config = PyDefaultRunnerConfig::default();

        config.set_max_concurrent_tasks(32);
        assert_eq!(config.max_concurrent_tasks(), 32);

        config.set_task_timeout_seconds(999);
        assert_eq!(config.task_timeout_seconds(), 999);

        config.set_db_pool_size(20);
        assert_eq!(config.db_pool_size(), 20);

        config.set_enable_cron_scheduling(true);
        assert!(config.enable_cron_scheduling());
    }

    #[test]
    fn test_to_dict() {
        Python::initialize();
        Python::attach(|py| {
            let config = PyDefaultRunnerConfig::default();
            let dict_obj = config.to_dict(py).unwrap();
            let dict = dict_obj.cast_bound::<pyo3::types::PyDict>(py).unwrap();
            assert!(dict.contains("max_concurrent_tasks").unwrap());
            assert!(dict.contains("db_pool_size").unwrap());
            assert!(dict.contains("enable_cron_scheduling").unwrap());
        });
    }
}
