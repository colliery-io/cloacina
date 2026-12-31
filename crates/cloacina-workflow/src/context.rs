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

//! # Minimal Context for Workflow Authoring
//!
//! This module gives a minimal `Context` type that tasks use to share data.
//! It has only the core data operations. It has no runtime features, such as
//! database persistence or dependency loading.

use crate::error::ContextError;
use crate::secret::{SecretAccessError, SecretResolver, SecretResolverError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Debug;
use std::sync::Arc;
use tracing::{debug, warn};

/// Context key of the attempt number of the task that runs (CLOACINA-T-1174):
/// 1 for the first run, 2 for the first retry, and so on.
///
/// The executor writes it into the input context of each attempt, in process
/// and on an agent. It removes the key from the context that the task returns.
/// Thus a later task never sees the attempt of an earlier one. The executor
/// also drops a value that a task writes under this key. Read it with
/// [`Context::attempt`].
pub const TASK_ATTEMPT_KEY: &str = "task_attempt";

/// A context that holds the data of an execution.
///
/// The context is a type-safe, serializable container that moves through your
/// workflow. Tasks use it to share data. It has JSON serialization, key-value
/// access, and full error handling.
///
/// ## Type Parameter
///
/// - `T`: The type of the values in the context. It must implement `Serialize`, `Deserialize`, and `Debug`.
///
/// ## Examples
///
/// ```rust
/// use cloacina_workflow::Context;
/// use serde_json::Value;
///
/// // Create a context for JSON values
/// let mut context = Context::<Value>::new();
///
/// // Insert and retrieve data
/// context.insert("user_id", serde_json::json!(123)).unwrap();
/// let user_id = context.get("user_id").unwrap();
/// ```
pub struct Context<T = serde_json::Value>
where
    T: Serialize + for<'de> Deserialize<'de> + Debug,
{
    data: HashMap<String, T>,

    /// Secret resolution side channel (COLLIERY-I-0132 / CLOACINA-T-0858, design D-1).
    ///
    /// A runtime-only handle that [`Context::secret`] uses. Cloacina **never**
    /// serializes it: [`Context::to_json`] writes only `data`, and this field has
    /// no `Serialize`/`Deserialize`. This has the same effect as `#[serde(skip)]`.
    /// This structural exclusion keeps a resolved secret out of the durable
    /// context, `schedules.params` and the fires log (NFR-001). The [`Debug`]
    /// impl below also redacts it, so it cannot leak through logs.
    secrets: Option<Arc<dyn SecretResolver>>,

    /// The keys that [`Context::remove`] took out and that are still absent
    /// (CLOACINA-T-1723). Like `secrets`, it exists only at run time. The
    /// engine reads it when the task ends: a key that is only missing in the
    /// result of a task is not a removal.
    removed: BTreeSet<String>,
}

// Manual `Debug` (the struct can no longer derive it because
// `Arc<dyn SecretResolver>` is not `Debug`). The resolver handle is redacted so
// neither its address nor any backend state can leak through a `{:?}` render.
impl<T> Debug for Context<T>
where
    T: Serialize + for<'de> Deserialize<'de> + Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("data", &self.data)
            .field(
                "secrets",
                &self.secrets.as_ref().map(|_| "<redacted resolver>"),
            )
            .finish()
    }
}

impl<T> Context<T>
where
    T: Serialize + for<'de> Deserialize<'de> + Debug,
{
    /// Creates a new empty context.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::Context;
    ///
    /// let context = Context::<i32>::new();
    /// assert!(context.get("any_key").is_none());
    /// ```
    pub fn new() -> Self {
        debug!("Creating new empty context");
        Self {
            data: HashMap::new(),
            secrets: None,
            removed: BTreeSet::new(),
        }
    }

    /// Creates a clone of the data of this context. The clone also keeps the
    /// secret resolver handle.
    ///
    /// # Performance
    ///
    /// - Time complexity: O(n) where n is the number of key-value pairs
    /// - Space complexity: O(n) for the cloned data
    pub fn clone_data(&self) -> Self
    where
        T: Clone,
    {
        debug!("Cloning context data");
        Self {
            data: self.data.clone(),
            // Carry the resolver handle (cheap Arc clone) so a cloned execution
            // scope can still resolve secrets.
            secrets: self.secrets.clone(),
            removed: self.removed.clone(),
        }
    }

    /// Inserts a value into the context.
    ///
    /// # Arguments
    ///
    /// * `key` - The key to insert (can be any type that converts to String)
    /// * `value` - The value to store
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the insertion succeeds
    /// * `Err(ContextError::KeyExists)` - If the key already exists
    ///
    /// # Errors
    ///
    /// Returns [`ContextError::KeyExists`] when the context already holds
    /// `key`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::{Context, ContextError};
    ///
    /// let mut context = Context::<i32>::new();
    ///
    /// // First insertion succeeds
    /// assert!(context.insert("count", 42).is_ok());
    ///
    /// // Duplicate insertion fails
    /// assert!(matches!(context.insert("count", 43), Err(ContextError::KeyExists(_))));
    /// ```
    pub fn insert(&mut self, key: impl Into<String>, value: T) -> Result<(), ContextError> {
        let key = key.into();
        if self.data.contains_key(&key) {
            warn!("Attempted to insert duplicate key: {}", key);
            return Err(ContextError::KeyExists(key));
        }
        debug!("Inserting value for key: {}", key);
        self.removed.remove(&key);
        self.data.insert(key, value);
        Ok(())
    }

    /// Updates an existing value in the context.
    ///
    /// # Arguments
    ///
    /// * `key` - The key to update
    /// * `value` - The new value
    ///
    /// # Returns
    ///
    /// * `Ok(())` - If the update succeeds
    /// * `Err(ContextError::KeyNotFound)` - If the key doesn't exist
    ///
    /// # Errors
    ///
    /// Returns [`ContextError::KeyNotFound`] when the context does not hold
    /// `key`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::{Context, ContextError};
    ///
    /// let mut context = Context::<i32>::new();
    /// context.insert("count", 42).unwrap();
    ///
    /// // Update existing key
    /// assert!(context.update("count", 100).is_ok());
    /// assert_eq!(context.get("count"), Some(&100));
    ///
    /// // Update non-existent key fails
    /// assert!(matches!(context.update("missing", 1), Err(ContextError::KeyNotFound(_))));
    /// ```
    pub fn update(&mut self, key: impl Into<String>, value: T) -> Result<(), ContextError> {
        let key = key.into();
        if !self.data.contains_key(&key) {
            warn!("Attempted to update non-existent key: {}", key);
            return Err(ContextError::KeyNotFound(key));
        }
        debug!("Updating value for key: {}", key);
        self.data.insert(key, value);
        Ok(())
    }

    /// Gets a reference to a value from the context.
    ///
    /// # Arguments
    ///
    /// * `key` - The key to look up
    ///
    /// # Returns
    ///
    /// * `Some(&T)` - If the key exists
    /// * `None` - If the key doesn't exist
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::Context;
    ///
    /// let mut context = Context::<String>::new();
    /// context.insert("message", "Hello".to_string()).unwrap();
    ///
    /// assert_eq!(context.get("message"), Some(&"Hello".to_string()));
    /// assert_eq!(context.get("missing"), None);
    /// ```
    pub fn get(&self, key: &str) -> Option<&T> {
        debug!("Getting value for key: {}", key);
        self.data.get(key)
    }

    /// Removes and returns a value from the context.
    ///
    /// # Arguments
    ///
    /// * `key` - The key to remove
    ///
    /// # Returns
    ///
    /// * `Some(T)` - If the key exists: the method removes it
    /// * `None` - If the key doesn't exist
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::Context;
    ///
    /// let mut context = Context::<i32>::new();
    /// context.insert("temp", 42).unwrap();
    ///
    /// assert_eq!(context.remove("temp"), Some(42));
    /// assert_eq!(context.get("temp"), None);
    /// assert_eq!(context.remove("missing"), None);
    /// ```
    pub fn remove(&mut self, key: &str) -> Option<T> {
        debug!("Removing value for key: {}", key);
        let value = self.data.remove(key);
        if value.is_some() {
            self.removed.insert(key.to_string());
        }
        value
    }

    /// The keys that [`Context::remove`] took out of this context and that are
    /// still absent (CLOACINA-T-1723).
    #[doc(hidden)] // Not API: the engine uses it.
    pub fn removed_keys(&self) -> impl Iterator<Item = &str> {
        self.removed.iter().map(String::as_str)
    }

    /// Takes over the removed keys of the context that a task returned in a
    /// different process or library. A key that is present here is taken out.
    #[doc(hidden)] // Not API: the engine uses it.
    pub fn take_out(&mut self, removed_keys: impl IntoIterator<Item = String>) {
        for key in removed_keys {
            self.data.remove(&key);
            self.removed.insert(key);
        }
    }

    /// Gets a reference to the underlying data HashMap.
    ///
    /// This method gives direct access to the internal data structure. Use it
    /// for advanced cases that iterate over all key-value pairs.
    ///
    /// # Returns
    ///
    /// A reference to the HashMap containing all context data
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::Context;
    ///
    /// let mut context = Context::<i32>::new();
    /// context.insert("a", 1).unwrap();
    /// context.insert("b", 2).unwrap();
    ///
    /// for (key, value) in context.data() {
    ///     println!("{}: {}", key, value);
    /// }
    /// ```
    pub fn data(&self) -> &HashMap<String, T> {
        &self.data
    }

    /// Consumes the context and returns the underlying data HashMap.
    ///
    /// # Returns
    ///
    /// The HashMap containing all context data
    pub fn into_data(self) -> HashMap<String, T> {
        self.data
    }

    /// Creates a Context from a HashMap.
    ///
    /// # Arguments
    ///
    /// * `data` - The HashMap to use as context data
    ///
    /// # Returns
    ///
    /// A new Context with the provided data
    pub fn from_data(data: HashMap<String, T>) -> Self {
        Self {
            data,
            secrets: None,
            removed: BTreeSet::new(),
        }
    }

    /// Serializes the context to a JSON string.
    ///
    /// # Returns
    ///
    /// * `Ok(String)` - The JSON representation of the context
    /// * `Err(ContextError)` - If serialization fails
    ///
    /// # Errors
    ///
    /// Returns a [`ContextError`] when a value does not serialize to JSON.
    pub fn to_json(&self) -> Result<String, ContextError> {
        debug!("Serializing context to JSON");
        let json = serde_json::to_string(&self.data)?;
        debug!("Context serialized successfully");
        Ok(json)
    }

    /// Deserializes a context from a JSON string.
    ///
    /// # Arguments
    ///
    /// * `json` - The JSON string to deserialize
    ///
    /// # Returns
    ///
    /// * `Ok(Context<T>)` - The deserialized context
    /// * `Err(ContextError)` - If deserialization fails
    ///
    /// # Errors
    ///
    /// Returns a [`ContextError`] when `json` is not a JSON object of values of
    /// type `T`.
    pub fn from_json(json: String) -> Result<Self, ContextError> {
        debug!("Deserializing context from JSON");
        let data = serde_json::from_str(&json)?;
        debug!("Context deserialized successfully");
        // A deserialized context is a durable snapshot: it never carries a
        // resolver. The runtime re-attaches one at fire time if needed.
        Ok(Self {
            data,
            secrets: None,
            removed: BTreeSet::new(),
        })
    }

    // ── Secret resolution side channel (COLLIERY-I-0132 / CLOACINA-T-0858, D-1) ─────────

    /// Attach a secret resolver, and return the context.
    ///
    /// The resolver is a runtime-only side channel. Cloacina NEVER serializes it
    /// (see [`Context::to_json`], which writes only `data`). Thus a resolved secret
    /// stays structurally out of the durable context.
    pub fn with_secret_resolver(mut self, resolver: Arc<dyn SecretResolver>) -> Self {
        self.secrets = Some(resolver);
        self
    }

    /// Attach (or replace) the secret resolver on this scope.
    pub fn set_secret_resolver(&mut self, resolver: Arc<dyn SecretResolver>) {
        self.secrets = Some(resolver);
    }

    /// Whether this execution scope has a secret resolver.
    pub fn has_secret_resolver(&self) -> bool {
        self.secrets.is_some()
    }

    /// Resolve a named secret into its decrypted `{field: value}` map.
    ///
    /// `name` can be the concrete secret name. It can also be a **declared local
    /// binding name** that an instance maps to a secret with a
    /// `{"$secret": "..."}` reference (COLLIERY-I-0132 / CLOACINA-T-0859). The context can
    /// carry a `{"$secret"}` alias map, under
    /// [`secret::SECRET_REFS_KEY`](crate::secret::SECRET_REFS_KEY). When `name`
    /// is a local binding in that map, the method resolves the mapped secret name.
    /// Thus a task can read the declared name of its code, or the concrete secret
    /// that the instance chose.
    ///
    /// The method gives the map to the task. It NEVER puts the map into the
    /// serialized `data` of the context. It returns an error when the scope has
    /// no resolver ([`SecretAccessError::NotConfigured`]) or the name is absent
    /// ([`SecretAccessError::NotFound`]).
    ///
    /// # Errors
    ///
    /// - [`SecretAccessError::NotConfigured`]: the context has no secret resolver.
    /// - [`SecretAccessError::NotFound`]: the secret does not exist.
    /// - [`SecretAccessError::NotGranted`]: the grant of the scope does not name
    ///   the secret.
    /// - [`SecretAccessError::Backend`]: the secret backend failed.
    pub async fn secret(&self, name: &str) -> Result<BTreeMap<String, String>, SecretAccessError> {
        let resolver = self
            .secrets
            .as_ref()
            .ok_or(SecretAccessError::NotConfigured)?;
        let effective = self.resolve_secret_alias(name);
        resolver.resolve(&effective).await.map_err(|e| match e {
            SecretResolverError::NotFound(n) => SecretAccessError::NotFound(n),
            SecretResolverError::NotGranted(n) => SecretAccessError::NotGranted(n),
            SecretResolverError::Backend(m) => SecretAccessError::Backend(m),
        })
    }

    /// Map a secret name from a task through the `{"$secret"}` alias map of the
    /// instance, if there is one. Returns the concrete secret name to resolve.
    ///
    /// The alias map is under [`secret::SECRET_REFS_KEY`], as a NAME→NAME
    /// object of `local_binding_name -> secret_name`. It carries no secret
    /// values, so this read cannot leak plaintext. When the name is not in the
    /// map, or there is no map, the method returns the name unchanged.
    fn resolve_secret_alias(&self, name: &str) -> String {
        if let Some(v) = self.data.get(crate::secret::SECRET_REFS_KEY) {
            // `T: Serialize`, so any backing value can be viewed as JSON; the map
            // is a plain `{local: secret}` object of strings.
            if let Ok(serde_json::Value::Object(map)) = serde_json::to_value(v)
                && let Some(serde_json::Value::String(target)) = map.get(name)
            {
                return target.clone();
            }
        }
        name.to_string()
    }

    /// Resolve one field of a named secret.
    ///
    /// A short form of [`Context::secret`]. It returns
    /// [`SecretAccessError::FieldNotFound`] when the secret exists but does not
    /// have the field.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Context::secret`], and
    /// [`SecretAccessError::FieldNotFound`] when the secret has no field
    /// `field`.
    pub async fn secret_field(&self, name: &str, field: &str) -> Result<String, SecretAccessError> {
        let fields = self.secret(name).await?;
        fields
            .get(field)
            .cloned()
            .ok_or_else(|| SecretAccessError::FieldNotFound {
                secret: name.to_string(),
                field: field.to_string(),
            })
    }
}

/// Typed accessors for the task context (`Context<serde_json::Value>`).
///
/// Task bodies operate on a `Context<serde_json::Value>`. Without these helpers,
/// a read of an input needs `get(...).and_then(|v| v.as_*()).ok_or_else(...)?`
/// and a `serde_json::from_value` round-trip. A write needs
/// `serde_json::json!(...)` around each value. These helpers remove that
/// boilerplate. They return a [`TaskError`], so `?` works with them in a task
/// body (CLOACINA-T-0733).
///
/// Python authors get the same ease of use from
/// `context.get(key, default)` / `context.set(key, value)`.
///
/// [`TaskError`]: <crate::TaskError>
impl Context<serde_json::Value> {
    /// The attempt number of the task that runs (CLOACINA-T-1174): 1 for the
    /// first run, 2 for the first retry. `None` when no executor wrote it, for
    /// example in a context a test builds. See [`TASK_ATTEMPT_KEY`].
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::{Context, context::TASK_ATTEMPT_KEY};
    ///
    /// let mut ctx = Context::new();
    /// assert_eq!(ctx.attempt(), None);
    /// ctx.insert(TASK_ATTEMPT_KEY, serde_json::json!(2)).unwrap();
    /// assert_eq!(ctx.attempt(), Some(2));
    /// ```
    pub fn attempt(&self) -> Option<u32> {
        self.data
            .get(TASK_ATTEMPT_KEY)
            .and_then(|value| value.as_u64())
            .and_then(|n| u32::try_from(n).ok())
    }

    /// Get a value by key and deserialize it into `V`.
    ///
    /// Returns `Ok(None)` when the key is absent. Returns `Ok(Some(value))` when
    /// the key is present and the value deserializes without error. Returns
    /// `Err(TaskError::ValidationFailed)` when the stored JSON does not match `V`.
    /// The message names the key and the target type.
    ///
    /// # Errors
    ///
    /// Returns
    /// [`TaskError::ValidationFailed`](crate::TaskError::ValidationFailed) when
    /// the stored value does not deserialize into `V`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::Context;
    ///
    /// let mut ctx = Context::new();
    /// ctx.insert("count", serde_json::json!(7)).unwrap();
    /// let n: Option<i64> = ctx.get_as("count").unwrap();
    /// assert_eq!(n, Some(7));
    /// assert_eq!(ctx.get_as::<i64>("missing").unwrap(), None);
    /// ```
    pub fn get_as<V>(&self, key: &str) -> Result<Option<V>, crate::error::TaskError>
    where
        V: serde::de::DeserializeOwned,
    {
        match self.data.get(key) {
            None => Ok(None),
            Some(value) => serde_json::from_value(value.clone())
                .map(Some)
                .map_err(|e| crate::error::TaskError::ValidationFailed {
                    message: format!(
                        "context key '{}' could not be read as {}: {}",
                        key,
                        std::any::type_name::<V>(),
                        e
                    ),
                }),
        }
    }

    /// Get a value by key, deserialize it into `V`, and error if the key is
    /// missing.
    ///
    /// Returns `Err(TaskError::ValidationFailed)` when the key is absent or the
    /// stored JSON does not match `V`.
    ///
    /// # Errors
    ///
    /// Returns
    /// [`TaskError::ValidationFailed`](crate::TaskError::ValidationFailed) when
    /// the key is absent, or when the stored value does not deserialize into
    /// `V`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::Context;
    ///
    /// let mut ctx = Context::new();
    /// ctx.insert("name", serde_json::json!("ada")).unwrap();
    /// let name: String = ctx.get_required("name").unwrap();
    /// assert_eq!(name, "ada");
    /// assert!(ctx.get_required::<String>("missing").is_err());
    /// ```
    pub fn get_required<V>(&self, key: &str) -> Result<V, crate::error::TaskError>
    where
        V: serde::de::DeserializeOwned,
    {
        match self.get_as(key)? {
            Some(value) => Ok(value),
            None => Err(crate::error::TaskError::ValidationFailed {
                message: format!(
                    "required context key '{}' is missing (expected {})",
                    key,
                    std::any::type_name::<V>()
                ),
            }),
        }
    }

    /// Serialize a value and write it under `key`, **upserting** (insert or
    /// overwrite).
    ///
    /// It removes the `serde_json::json!(...)` / `to_value` wrap and the
    /// "exists? update : insert" logic of each context write. The upsert
    /// semantics are the same as Python's `context.set(key, value)`. The
    /// lower-level [`Context::insert`] returns an error on an existing key. This
    /// method returns `TaskError::ValidationFailed` only if the value does not
    /// serialize.
    ///
    /// # Errors
    ///
    /// Returns
    /// [`TaskError::ValidationFailed`](crate::TaskError::ValidationFailed) when
    /// `value` does not serialize to JSON.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use cloacina_workflow::Context;
    ///
    /// let mut ctx = Context::new();
    /// ctx.insert_as("total", 42u32).unwrap();
    /// assert_eq!(ctx.get_as::<u32>("total").unwrap(), Some(42));
    /// // Upserts — overwriting an existing key is fine.
    /// ctx.insert_as("total", 100u32).unwrap();
    /// assert_eq!(ctx.get_as::<u32>("total").unwrap(), Some(100));
    /// ```
    pub fn insert_as<V>(
        &mut self,
        key: impl Into<String>,
        value: V,
    ) -> Result<(), crate::error::TaskError>
    where
        V: serde::Serialize,
    {
        let key = key.into();
        let json =
            serde_json::to_value(value).map_err(|e| crate::error::TaskError::ValidationFailed {
                message: format!("context key '{}' could not be serialized: {}", key, e),
            })?;
        // Upsert: overwrite if present, insert otherwise.
        self.removed.remove(&key);
        self.data.insert(key, json);
        Ok(())
    }
}

impl<T> Default for Context<T>
where
    T: Serialize + for<'de> Deserialize<'de> + Debug,
{
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_test_context() -> Context<i32> {
        Context::new()
    }

    #[test]
    fn test_context_operations() {
        let mut context = setup_test_context();

        // Test empty context
        assert!(context.data.is_empty());

        // Test insert and get
        context.insert("test", 42).unwrap();
        assert_eq!(context.get("test"), Some(&42));

        // Test duplicate insert fails
        assert!(matches!(
            context.insert("test", 43),
            Err(ContextError::KeyExists(_))
        ));

        // Test update
        context.update("test", 43).unwrap();
        assert_eq!(context.get("test"), Some(&43));

        // Test update nonexistent key fails
        assert!(matches!(
            context.update("nonexistent", 42),
            Err(ContextError::KeyNotFound(_))
        ));
    }

    #[test]
    fn test_context_serialization() {
        let mut context = setup_test_context();
        context.insert("test", 42).unwrap();

        let json = context.to_json().unwrap();
        let deserialized = Context::<i32>::from_json(json).unwrap();

        assert_eq!(deserialized.get("test"), Some(&42));
    }

    #[test]
    fn test_context_clone_data() {
        let mut context = Context::<i32>::new();
        context.insert("a", 1).unwrap();
        context.insert("b", 2).unwrap();

        let cloned = context.clone_data();
        assert_eq!(cloned.get("a"), Some(&1));
        assert_eq!(cloned.get("b"), Some(&2));
    }

    /// CLOACINA-T-1723: only a call of `remove` counts as a removal.
    #[test]
    fn test_context_knows_the_keys_that_remove_took_out() {
        let removed = |context: &Context<i32>| -> Vec<String> {
            context.removed_keys().map(String::from).collect()
        };
        let mut context = Context::from_data(HashMap::from([
            ("a".to_string(), 1),
            ("b".to_string(), 2),
            ("c".to_string(), 3),
        ]));
        context.remove("absent");
        assert!(removed(&context).is_empty());
        context.remove("a");
        context.remove("b");
        assert_eq!(removed(&context.clone_data()), ["a", "b"]);
        // A key that comes back is not removed.
        context.insert("a", 4).unwrap();
        assert_eq!(removed(&context), ["b"]);
        assert!(removed(&Context::new()).is_empty());
        assert!(!context.to_json().unwrap().contains(""b""));

        context.take_out(["c".to_string(), "never".to_string()]);
        assert_eq!(context.get("c"), None);
        assert_eq!(removed(&context), ["b", "c", "never"]);
    }

    /// CLOACINA-T-1723: each task saves and loads the context one time. A
    /// float that moves looks like a change.
    #[test]
    fn test_a_float_keeps_its_value_through_saves_and_loads() {
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..100_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            #[allow(clippy::cast_precision_loss)]
            let value = (seed >> 11) as f64 / (1_u64 << 40) as f64;
            let context = Context::from_data(HashMap::from([("rate".to_string(), value)]));
            let loaded = Context::<f64>::from_json(context.to_json().unwrap()).unwrap();
            assert_eq!(loaded.get("rate"), Some(&value));
        }
    }

    #[test]
    fn test_context_from_data() {
        let mut data = HashMap::new();
        data.insert("key".to_string(), 42);

        let context = Context::from_data(data);
        assert_eq!(context.get("key"), Some(&42));
    }

    #[test]
    fn test_context_into_data() {
        let mut context = Context::<i32>::new();
        context.insert("key", 42).unwrap();

        let data = context.into_data();
        assert_eq!(data.get("key"), Some(&42));
    }

    // CLOACINA-T-0733: typed accessors on Context<serde_json::Value>.
    #[test]
    fn test_typed_accessors_roundtrip() {
        let mut ctx = Context::new();
        ctx.insert_as("count", 7u32).unwrap();
        ctx.insert_as("name", "ada").unwrap();

        // get_as: present + absent
        assert_eq!(ctx.get_as::<u32>("count").unwrap(), Some(7));
        assert_eq!(ctx.get_as::<String>("missing").unwrap(), None);

        // get_required: present
        let name: String = ctx.get_required("name").unwrap();
        assert_eq!(name, "ada");

        // insert_as upserts (overwrites) without erroring
        ctx.insert_as("count", 100u32).unwrap();
        assert_eq!(ctx.get_as::<u32>("count").unwrap(), Some(100));
    }

    // CLOACINA-T-0858: secret resolution side channel.
    // (`SecretResolver`, `SecretResolverError`, `SecretAccessError`, `Arc`,
    // `BTreeMap`, `HashMap` all come in via `use super::*`.)
    use async_trait::async_trait;

    /// A stub resolver holding an in-memory `{name -> {field: value}}` map.
    struct StubResolver {
        secrets: HashMap<String, BTreeMap<String, String>>,
    }

    #[async_trait]
    impl SecretResolver for StubResolver {
        async fn resolve(
            &self,
            name: &str,
        ) -> Result<BTreeMap<String, String>, SecretResolverError> {
            self.secrets
                .get(name)
                .cloned()
                .ok_or_else(|| SecretResolverError::NotFound(name.to_string()))
        }
    }

    fn stub_resolver() -> Arc<dyn SecretResolver> {
        let mut db = BTreeMap::new();
        db.insert("host".to_string(), "db.internal".to_string());
        db.insert("password".to_string(), "s3cr3t-p@ss".to_string());
        let mut secrets = HashMap::new();
        secrets.insert("db_prod".to_string(), db);
        Arc::new(StubResolver { secrets })
    }

    #[test]
    fn test_secret_resolver_field_is_not_serialized() {
        // A Context carrying a resolver must serialize to exactly the same JSON
        // as one without: the resolver is structurally outside `data`.
        let mut ctx = Context::<serde_json::Value>::new();
        ctx.insert("visible", serde_json::json!("in-context"))
            .unwrap();
        ctx.set_secret_resolver(stub_resolver());
        assert!(ctx.has_secret_resolver());

        let json = ctx.to_json().unwrap();
        // The serialized form is just the data map — no resolver, no plaintext.
        assert!(json.contains("visible"));
        assert!(
            !json.contains("s3cr3t-p@ss"),
            "secret leaked into serialized Context: {json}"
        );
        assert!(!json.contains("secrets"));
        assert!(!json.contains("resolver"));

        // Round-tripping drops the resolver (a durable snapshot never carries one).
        let restored = Context::<serde_json::Value>::from_json(json).unwrap();
        assert!(!restored.has_secret_resolver());
    }

    #[test]
    fn test_debug_redacts_resolver_and_never_prints_plaintext() {
        let mut ctx = Context::<serde_json::Value>::new();
        ctx.set_secret_resolver(stub_resolver());
        let dbg = format!("{:?}", ctx);
        assert!(dbg.contains("<redacted resolver>"), "debug: {dbg}");
        assert!(
            !dbg.contains("s3cr3t-p@ss"),
            "secret leaked into Debug: {dbg}"
        );
    }

    #[tokio::test]
    async fn test_secret_accessor_not_configured_errors_clearly() {
        let ctx = Context::<serde_json::Value>::new();
        let err = ctx.secret("db_prod").await.unwrap_err();
        assert!(matches!(err, SecretAccessError::NotConfigured));
    }

    #[tokio::test]
    async fn test_secret_accessor_happy_path() {
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(stub_resolver());
        let fields = ctx.secret("db_prod").await.unwrap();
        assert_eq!(fields.get("password").unwrap(), "s3cr3t-p@ss");
        assert_eq!(
            ctx.secret_field("db_prod", "host").await.unwrap(),
            "db.internal"
        );
    }

    // CLOACINA-T-0859: the `{"$secret"}` alias map redirects a task's declared
    // local binding name to the concrete secret the instance chose.
    #[tokio::test]
    async fn test_secret_accessor_resolves_through_alias_map() {
        let mut ctx = Context::<serde_json::Value>::new().with_secret_resolver(stub_resolver());
        // The instance mapped the declared name `dst` → concrete secret `db_prod`.
        ctx.insert(
            crate::secret::SECRET_REFS_KEY,
            serde_json::json!({"dst": "db_prod"}),
        )
        .unwrap();

        // Reading via the DECLARED local binding name resolves the mapped secret.
        let fields = ctx.secret("dst").await.unwrap();
        assert_eq!(fields.get("password").unwrap(), "s3cr3t-p@ss");
        assert_eq!(
            ctx.secret_field("dst", "host").await.unwrap(),
            "db.internal"
        );

        // Reading via the concrete secret name still works (no alias → passthrough).
        assert_eq!(
            ctx.secret("db_prod")
                .await
                .unwrap()
                .get("password")
                .unwrap(),
            "s3cr3t-p@ss"
        );

        // A name with no alias and no matching secret is NotFound.
        assert!(matches!(
            ctx.secret("unmapped").await.unwrap_err(),
            SecretAccessError::NotFound(_)
        ));

        // The resolved plaintext never entered the serialized context.
        let json = ctx.to_json().unwrap();
        assert!(!json.contains("s3cr3t-p@ss"), "secret leaked: {json}");
    }

    #[tokio::test]
    async fn test_secret_accessor_missing_name_and_field() {
        let ctx = Context::<serde_json::Value>::new().with_secret_resolver(stub_resolver());
        let err = ctx.secret("absent").await.unwrap_err();
        assert!(matches!(err, SecretAccessError::NotFound(_)));
        // CLOACINA-T-1035: the message names the secret and shows the
        // reference that binds a declared secret.
        let message = err.to_string();
        assert!(message.starts_with("secret not found: absent"), "{message}");
        assert!(
            message.contains(r#"{"absent": {"$secret": "<name of a stored secret>"}}"#),
            "{message}"
        );
        assert!(matches!(
            ctx.secret_field("db_prod", "absent_field")
                .await
                .unwrap_err(),
            SecretAccessError::FieldNotFound { .. }
        ));
    }

    #[test]
    fn test_typed_accessor_errors_are_actionable() {
        let mut ctx = Context::new();
        ctx.insert("count", serde_json::json!("not-a-number"))
            .unwrap();

        // Type mismatch names the key and target type.
        let err = ctx.get_as::<u32>("count").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("count"), "msg should name the key: {msg}");

        // Missing required key errors and names the key.
        let err = ctx.get_required::<u32>("absent").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("absent"), "msg should name the key: {msg}");
    }
}
