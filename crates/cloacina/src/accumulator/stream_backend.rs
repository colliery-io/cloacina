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

//! The `StreamBackend` trait of the broker backends that a stream
//! accumulator can use, and the factory types that `crate::Runtime` keeps.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

/// The configuration of a connection to a stream broker.
#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub broker_url: String,
    pub topic: String,
    pub group: String,
    pub extra: HashMap<String, String>,
}

/// A raw message from a stream broker.
#[derive(Debug, Clone)]
pub struct RawMessage {
    pub payload: Vec<u8>,
    pub offset: u64,
    pub timestamp: Option<i64>,
}

/// An error of a stream backend.
#[derive(Debug, thiserror::Error)]
pub enum StreamError {
    #[error("connection failed: {0}")]
    Connection(String),
    #[error("receive failed: {0}")]
    Receive(String),
    #[error("commit failed: {0}")]
    Commit(String),
    #[error("backend not found: {0}")]
    NotFound(String),
}

/// A stream broker backend, for example Kafka, Redpanda or Iggy.
#[async_trait::async_trait]
pub trait StreamBackend: Send + 'static {
    /// Connects to the broker and subscribes to the topic.
    async fn connect(config: &StreamConfig) -> Result<Self, StreamError>
    where
        Self: Sized;

    /// Receives the next message. Waits until a message is available.
    async fn recv(&mut self) -> Result<RawMessage, StreamError>;

    /// Commits the current offset.
    async fn commit(&mut self) -> Result<(), StreamError>;

    /// Gives the current offset, which can be ahead of the committed offset.
    fn current_offset(&self) -> Option<u64>;
}

/// The future that a `StreamBackendFactory` returns. The future is in a
/// `Box`, so the factory type is a plain `Fn(...) -> StreamBackendFuture`.
pub(crate) type StreamBackendFuture =
    Pin<Box<dyn Future<Output = Result<Box<dyn StreamBackend>, StreamError>> + Send>>;

/// A function that makes a stream backend.
pub(crate) type StreamBackendFactory =
    Box<dyn Fn(StreamConfig) -> StreamBackendFuture + Send + Sync>;

// The process-global stream backend registry was removed in CLOACINA-T-0509.
// Stream backend factories are now owned by `crate::Runtime` and seeded from
// the `inventory` entries emitted by the stream-accumulator macros.
