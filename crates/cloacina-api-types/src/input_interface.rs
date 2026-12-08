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

//! Injectable input interface: the shared contract for the declared inputs of
//! each injectable surface. The surfaces are the workflow execute context, the
//! accumulator ingest and the reactor fire. COLLIERY-I-0127 / spec CLOACINA-D-0013
//! / ADR CLOACINA-A-0007.

use serde::{Deserialize, Serialize};

/// One declared input slot of an injectable surface: a named, typed value that
/// the surface accepts. `schema` is a JSON Schema fragment: the type
/// descriptor. Rust derives it with `schemars`; Python derives it from type
/// hints. The UI makes a form from it, and the server validates an injection
/// against it.
///
/// An injection must supply each `required` slot. When an injection omits a
/// slot, the surface uses its `default`, if it has one. A surface with no
/// declared interface has an empty slot list (the "undeclared" state). It
/// accepts free-form input.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct InputSlot {
    /// Slot name: the context key (workflows) or the source or event name
    /// (accumulators and reactors).
    pub name: String,

    /// JSON Schema fragment that gives the type of the accepted value.
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub schema: serde_json::Value,

    /// Whether the surface accepts an injection only when it supplies this
    /// slot.
    pub required: bool,

    /// Optional default that the surface uses when an injection omits the
    /// slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Object, nullable))]
    pub default: Option<serde_json::Value>,

    /// Marks this slot as an **encrypted secret**, not a plaintext param. A
    /// secret slot binds through a `{"$secret": name}` reference, never a
    /// literal value. The server resolves it, encrypted, at fire time. Its
    /// resolved value never enters the durable `Context` (NFR-001). Defaults
    /// to `false`, so that an older serialized slot (with no such field)
    /// deserializes as an ordinary param.
    #[serde(default)]
    pub encrypted: bool,
}

impl InputSlot {
    /// Construct a required (plaintext) slot with no default.
    pub fn required(name: impl Into<String>, schema: serde_json::Value) -> Self {
        Self {
            name: name.into(),
            schema,
            required: true,
            default: None,
            encrypted: false,
        }
    }

    /// Construct an optional (plaintext) slot with an optional default.
    pub fn optional(
        name: impl Into<String>,
        schema: serde_json::Value,
        default: Option<serde_json::Value>,
    ) -> Self {
        Self {
            name: name.into(),
            schema,
            required: false,
            default,
            encrypted: false,
        }
    }

    /// Construct a required **encrypted secret** slot.
    ///
    /// A secret is an opaque `{field: value}` map that a workflow declares by
    /// name. Its schema is permissive (`{}`): the server resolves the fields at
    /// fire time and never validates them as a plaintext param. It is
    /// `required`, because a declared secret with no binding is an error at
    /// register time. It has no default.
    pub fn secret(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            schema: serde_json::json!({}),
            required: true,
            default: None,
            encrypted: true,
        }
    }
}

/// A declared injectable surface other than the workflow itself: a
/// computation graph, a reactor or an accumulator. It carries the declared
/// input slots of the surface. The server validates operator injections
/// (reactor fire / accumulator inject) with them. The UI makes typed forms
/// from them.
///
/// The server reads it from the `get_input_interface` FFI entrypoint of the
/// package after a successful build. It stores it with the package metadata.
/// An undeclared or untyped surface has `slots` with permissive schemas (`{}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DeclaredSurface {
    /// Surface kind: `"graph"`, `"reactor"`, or `"accumulator"`.
    pub kind: String,
    /// Surface name (graph name / reactor name / accumulator name).
    pub name: String,
    /// The declared input slots of the surface.
    pub slots: Vec<InputSlot>,
}
