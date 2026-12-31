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
//! This crate gives a light test runner that runs in the test process. It
//! runs tasks in dependency order, with no database, scheduler or background
//! threads. Use it for unit tests of task logic.
//!
//! ## Quick Start
//!
//! Add it as a dev-dependency, with the same version as `cloacina`:
//!
//! ```sh
//! cargo add --dev cloacina-testing
//! cargo add --dev tokio --features rt-multi-thread,macros
//! ```
//!
//! In the cloacina repository, the crates use a `path` dependency.
//!
//! Write a test:
//!
//! ```rust,ignore
//! use cloacina_testing::TestRunner;
//! use cloacina_workflow::Context;
//!
//! #[tokio::test]
//! async fn test_my_pipeline() {
//!     let result = TestRunner::new()
//!         .register_workflow("my_pipeline")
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
//! - [`TaskMemberRunner`] and [`TriggerMemberRunner`]: run one member of a
//!   constructor provider from its config.
//! - [`BoundaryEmitter`] and [`boundary::ComputationBoundary`]: simulated
//!   detector output.
//! - [`MockDataConnection`] and [`mock::ConnectionDescriptor`]: a mock
//!   connection to an external data source.
//! - [`http_server::TestServer`]: a local HTTP server with scripted answers,
//!   for the tests of the HTTP providers.
//!
//! These types are always available. The `test-support` feature adds the
//! module `aws_emulator`, for the tests of the Cloacina crates. That feature is
//! not part of the public API, and semver does not cover it.

#![warn(missing_docs)]

pub mod assertions;
pub mod member;
pub mod result;
pub mod runner;

#[cfg(feature = "test-support")]
pub mod aws_emulator;
pub mod boundary;
pub mod http_server;
pub mod mock;

// Re-exports
pub use boundary::BoundaryEmitter;
pub use member::{MemberPoll, TaskMemberRunner, TriggerMemberRunner};
pub use mock::MockDataConnection;
pub use result::{TaskOutcome, TestResult};
pub use runner::{TestRunner, TestRunnerError};
