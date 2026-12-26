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

//! Domain types for stored context data.
//!
//! These are API-level types for business logic. The DAL model
//! `UnifiedDbContext` does the database storage on both backends.

use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
use serde::{Deserialize, Serialize};

/// Represents a context record (domain type).
///
/// The API boundary and the business logic use this type. The DAL model
/// `UnifiedDbContext` does the database storage on both backends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbContext {
    /// The id of the context row.
    pub id: UniversalUuid,
    /// The context data as JSON text.
    pub value: String,
    /// The time of the creation of the row.
    pub created_at: UniversalTimestamp,
    /// The time of the last update of the row.
    pub updated_at: UniversalTimestamp,
}

/// Structure for creating new context records (domain type).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewDbContext {
    /// The context data as JSON text.
    pub value: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::universal_types::current_timestamp;

    #[test]
    fn test_db_context_creation() {
        let now = current_timestamp();
        let context = DbContext {
            id: UniversalUuid::new_v4(),
            value: "{\"test\":42}".to_string(),
            created_at: now,
            updated_at: now,
        };

        assert_eq!(context.value, "{\"test\":42}");
        assert_eq!(context.created_at, now);
        assert_eq!(context.updated_at, now);
    }

    #[test]
    fn test_new_db_context_creation() {
        let new_context = NewDbContext {
            value: "{\"test\":42}".to_string(),
        };

        assert_eq!(new_context.value, "{\"test\":42}");
    }
}
