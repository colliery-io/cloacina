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

//! CLOACINA-T-1614: a healthy runner writes no warning, no error and no line
//! that comes back at each pass.
//!
//! The subscriber is the default of the thread, and `#[tokio::test]` runs each
//! task of the runner on that thread. So a test sees the lines of the
//! background services too.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{DefaultRunner, DefaultRunnerConfig};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    /// Writes each line of level INFO and higher of this thread to the
    /// capture, until the guard drops.
    fn start() -> (Self, tracing::subscriber::DefaultGuard) {
        let capture = Self::default();
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        (capture, tracing::subscriber::set_default(subscriber))
    }

    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn lines_with(&self, part: &str) -> Vec<String> {
        self.text()
            .lines()
            .filter(|line| line.contains(part))
            .map(str::to_string)
            .collect()
    }
}

async fn runner() -> DefaultRunner {
    let config = DefaultRunnerConfig::builder()
        .registry_reconcile_interval(Duration::from_millis(20))
        .build()
        .expect("config");
    DefaultRunner::with_config("sqlite://:memory:", config)
        .await
        .expect("runner")
}

#[tokio::test]
async fn an_idle_runner_and_its_shutdown_write_no_needless_line() {
    let (log, _guard) = Capture::start();
    let runner = runner().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    runner.shutdown().await.expect("shutdown");
    drop(runner);

    let text = log.text();
    assert!(
        text.contains("Registry reconciler shutdown requested"),
        "{text}"
    );
    for part in [
        " WARN ",
        "ERROR ",
        "package(s) to load",
        "calling shutdown()",
    ] {
        assert_eq!(log.lines_with(part), Vec::<String>::new());
    }
}

#[tokio::test]
async fn a_runner_with_no_shutdown_writes_the_advice_and_its_clones_do_not() {
    let (log, _guard) = Capture::start();
    let runner = runner().await;
    drop(runner.clone());
    assert_eq!(log.lines_with("calling shutdown()"), Vec::<String>::new());
    drop(runner);
    assert_eq!(log.lines_with("calling shutdown()").len(), 1);
}

#[tokio::test]
async fn the_services_of_a_runner_do_not_log_under_the_request_that_made_it() {
    let (log, _guard) = Capture::start();
    let runner = {
        use tracing::Instrument;
        let request = tracing::info_span!("request", path = "/v1/tenants");
        runner().instrument(request).await
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    runner.shutdown().await.expect("shutdown");

    let lines = log.lines_with("Registry reconciler shutdown requested");
    assert_eq!(lines.len(), 1, "{}", log.text());
    assert!(lines[0].contains("runner_task"), "{}", lines[0]);
    assert!(!lines[0].contains("/v1/tenants"), "{}", lines[0]);
}

#[test]
fn the_keys_of_a_cron_run_and_its_params_write_no_warning() {
    let (log, _guard) = Capture::start();
    let mut context = crate::Context::new();
    crate::workflow_instance::merge_instance_params(
        &mut context,
        r#"{"source": "/a", "password": {"$secret": "warehouse"}}"#,
    )
    .unwrap();
    for value in ["first", "second"] {
        crate::workflow_instance::set_context_key(&mut context, "schedule_id", value.into())
            .unwrap();
    }
    assert_eq!(context.get("schedule_id"), Some(&"second".into()));
    assert_eq!(log.text(), "");
}

#[tokio::test]
async fn an_empty_context_writes_no_warning() {
    let (log, _guard) = Capture::start();
    let dal = crate::dal::DAL::new(crate::database::test_database().await);
    let before = log.text();
    let id = dal
        .context()
        .create(&crate::Context::<serde_json::Value>::new())
        .await
        .unwrap();
    assert!(id.is_none());
    assert_eq!(log.text(), before);
}
