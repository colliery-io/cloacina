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

//! Unified Context DAL with runtime backend selection
//!
//! This module gives CRUD operations for Context entities on PostgreSQL and
//! SQLite. It picks the backend at runtime from the database connection type.

use super::DAL;
use crate::context::Context;
use crate::database::universal_types::UniversalUuid;
use crate::error::ContextError;
use diesel::prelude::*;
use tracing::debug;

/// Data access layer for context operations with runtime backend selection.
#[derive(Clone)]
pub struct ContextDAL<'a> {
    dal: &'a DAL,
}

impl<'a> ContextDAL<'a> {
    /// Creates a new ContextDAL instance.
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Create a new context in the database.
    ///
    /// This method serializes the context data to JSON and stores it in the database.
    /// It does not store an empty context: JSON that is `{}` when you remove the whitespace.
    ///
    /// # Arguments
    ///
    /// * `context` - The context to store in the database
    ///
    /// # Returns
    ///
    /// * `Result<Option<UniversalUuid>, ContextError>` - The UUID of the new context,
    ///   or None if the context is empty and the method skips it
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot serialize the context to JSON.
    /// Also returns an error when it cannot get a database connection, or when the insert fails.
    pub async fn create<T>(
        &self,
        context: &Context<T>,
    ) -> Result<Option<UniversalUuid>, ContextError>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de> + std::fmt::Debug + Send + 'static,
    {
        use crate::database::schema::unified::contexts;

        let Some(new_context) = self.new_row(context)? else {
            return Ok(None);
        };
        let id = new_context.id;
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(contexts::table)
                .values(&new_context)
                .execute(conn)
        })?;

        Ok(Some(id))
    }

    /// The row of a new context, for a transaction that also writes the link to
    /// it (CLOACINA-T-1788). `None` for an empty context, which has no row.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot serialize the context to JSON.
    #[doc(hidden)] // Not API: the engine uses it.
    pub fn new_row<T>(
        &self,
        context: &Context<T>,
    ) -> Result<Option<super::models::NewUnifiedDbContext>, ContextError>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de> + std::fmt::Debug + Send + 'static,
    {
        use crate::database::universal_types::UniversalTimestamp;

        // Serialize the context data
        let value = context.to_json()?;

        // Skip insertion if context is empty or whitespace-only
        let trimmed_value = value
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect::<String>();
        if trimmed_value == "{}" {
            debug!("Skipping insertion of empty context");
            return Ok(None);
        }

        let now = UniversalTimestamp::now();
        Ok(Some(super::models::NewUnifiedDbContext {
            id: UniversalUuid::new_v4(),
            value,
            created_at: now,
            updated_at: now,
        }))
    }

    /// Read a context from the database.
    ///
    /// Gets a context by its UUID and deserializes it into the specified type.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no context has this id.
    /// Also returns an error when it cannot deserialize the stored JSON into `Context<T>`.
    pub async fn read<T>(&self, id: UniversalUuid) -> Result<Context<T>, ContextError>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de> + std::fmt::Debug + Send + 'static,
    {
        use super::models::UnifiedDbContext;
        use crate::database::schema::unified::contexts;

        let db_context: UnifiedDbContext =
            crate::interact_on_backend!(self.dal, |conn| contexts::table.find(id).first(conn))?;

        Ok(Context::<T>::from_json(db_context.value)?)
    }

    /// The stored JSON text of a context, as it is in the database
    /// (CLOACINA-T-1507). The execution context route measures and reads it.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when no context has this id.
    pub async fn read_text(&self, id: UniversalUuid) -> Result<String, ContextError> {
        use crate::database::schema::unified::contexts;

        let value: String = crate::interact_on_backend!(self.dal, |conn| {
            contexts::table.find(id).select(contexts::value).first(conn)
        })?;
        Ok(value)
    }

    /// Delete a context from the database.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the delete fails.
    pub async fn delete(&self, id: UniversalUuid) -> Result<(), ContextError> {
        use crate::database::schema::unified::contexts;

        crate::interact_on_backend!(self.dal, |conn| diesel::delete(contexts::table.find(id))
            .execute(conn))?;

        Ok(())
    }

    /// List contexts with pagination.
    ///
    /// Gets one page of contexts from the database, newest `created_at` first.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot get a database connection, or when the query fails.
    /// Also returns an error when it cannot deserialize the JSON of a context.
    pub async fn list<T>(&self, limit: i64, offset: i64) -> Result<Vec<Context<T>>, ContextError>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de> + std::fmt::Debug + Send + 'static,
    {
        use super::models::UnifiedDbContext;
        use crate::database::schema::unified::contexts;

        let db_contexts: Vec<UnifiedDbContext> = crate::interact_on_backend!(self.dal, |conn| {
            contexts::table
                .limit(limit)
                .offset(offset)
                .order(contexts::created_at.desc())
                .load(conn)
        })?;

        let mut results = Vec::new();
        for db_context in db_contexts {
            let context = Context::<T>::from_json(db_context.value)?;
            results.push(context);
        }

        Ok(results)
    }
}

#[cfg(feature = "test-support")]
impl<'a> ContextDAL<'a> {
    /// Update an existing context in the database.
    ///
    /// # Errors
    ///
    /// Returns an error when it cannot serialize the context to JSON.
    /// Also returns an error when it cannot get a database connection, or when the update fails.
    pub async fn update<T>(
        &self,
        id: UniversalUuid,
        context: &Context<T>,
    ) -> Result<(), ContextError>
    where
        T: serde::Serialize + for<'de> serde::Deserialize<'de> + std::fmt::Debug + Send + 'static,
    {
        use crate::database::schema::unified::contexts;
        use crate::database::universal_types::UniversalTimestamp;

        let value = context.to_json()?;
        let now = UniversalTimestamp::now();

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(contexts::table.find(id))
                .set((contexts::value.eq(value), contexts::updated_at.eq(now)))
                .execute(conn)
        })?;

        Ok(())
    }
}
