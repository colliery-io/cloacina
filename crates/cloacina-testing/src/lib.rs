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

//! # cloacina-testing
//!
//! Test utilities for Cloacina workflows — no database required.
//!
//! This crate provides a lightweight, in-process test runner that executes
//! tasks in dependency order without any database, scheduler, or background
//! threads. It is designed for unit testing task logic.
//!
//! ## Quick Start
//!
//! Add it as a dev-dependency, with the same version as `cloacina`:
//!
//! ```toml
//! [dev-dependencies]
//! cloacina-testing = "0.12"
//! tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
//! ```
//!
//! In the cloacina repository, the workspace members use a `path`
//! dependency.
//!
//! Write a test:
//!
//! ```rust,ignore
//! use cloacina_testing::{TestRunner, TestResult};
//! use cloacina_workflow::Context;
//! use std::sync::Arc;
//!
//! #[tokio::test]
//! async fn test_my_pipeline() {
//!     let result = TestRunner::new()
//!         .register(Arc::new(NormalizeTask))
//!         .register(Arc::new(ValidateTask))
//!         .run(Context::new())
//!         .await
//!         .unwrap();
//!
//!     result.assert_all_completed();
//! }
//! ```
//!
//! ## Contents
//!
//! - [`TestRunner`]: runs tasks in dependency order.
//! - [`TestResult`] and [`TaskOutcome`]: the result of a run, with
//!   assertion helpers.
//! - [`BoundaryEmitter`] and [`boundary::ComputationBoundary`]: simulated
//!   detector output.
//! - [`MockDataConnection`] and [`mock::ConnectionDescriptor`]: a mock
//!   connection to an external data source.
//! - [`http_server::TestServer`]: a local HTTP server with scripted answers,
//!   for the tests of the HTTP providers.
//!
//! The crate has no cargo features: all these types are always available.
pub mod assertions;
pub mod result;
pub mod runner;

pub mod boundary;
pub mod http_server;
pub mod mock;

// Re-exports
pub use boundary::BoundaryEmitter;
pub use mock::MockDataConnection;
pub use result::{TaskOutcome, TestResult};
pub use runner::{TestRunner, TestRunnerError};
