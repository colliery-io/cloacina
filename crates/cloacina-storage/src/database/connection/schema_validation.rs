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

//! PostgreSQL identifier validation that stops SQL injection.
//!
//! This module validates PostgreSQL identifiers (schema names and usernames).
//! A valid identifier cannot carry SQL injection. It also escapes passwords.

use thiserror::Error;

// =============================================================================
// Schema Validation
// =============================================================================

/// The maximum length of a PostgreSQL schema name (NAMEDATALEN - 1).
const MAX_SCHEMA_NAME_LENGTH: usize = 63;

/// The reserved PostgreSQL schema names. A tenant cannot use them.
const RESERVED_SCHEMA_NAMES: &[&str] = &["public", "pg_catalog", "information_schema", "pg_temp"];

/// The errors of schema name validation.
///
/// The validation returns one of these errors when a schema name fails a
/// check. The checks stop SQL injection.
#[derive(Debug, Error)]
pub enum SchemaError {
    /// The schema name is empty or longer than the maximum length.
    #[error("Schema name length invalid: '{name}' (must be 1-{max} characters)")]
    InvalidLength {
        /// The schema name that failed the check.
        name: String,
        /// The maximum length of the name.
        max: usize,
    },

    /// The schema name does not start with a letter or an underscore.
    #[error("Schema name must start with a letter or underscore: '{0}'")]
    InvalidStart(String),

    /// The schema name holds a character that is not an ASCII letter, a digit or an underscore.
    #[error(
        "Schema name contains invalid characters (only alphanumeric and underscore allowed): '{0}'"
    )]
    InvalidCharacters(String),

    /// The schema name is a reserved PostgreSQL name.
    #[error("Schema name is reserved: '{0}'")]
    ReservedName(String),
}

/// Validates a PostgreSQL schema name. This check stops SQL injection.
///
/// The name must agree with these rules:
/// - The length is 1 to 63 characters.
/// - The first character is a letter (a-z, A-Z) or an underscore.
/// - Each other character is an ASCII letter, a digit or an underscore.
/// - The name is not a reserved PostgreSQL schema name (any case).
///
/// # Arguments
/// * `name` - The schema name to validate
///
/// # Returns
/// * `Ok(&str)` - The validated schema name (no copy)
/// * `Err(SchemaError)` - The validation failure
///
/// # Example
/// ```
/// # use cloacina_storage as cloacina;
/// use cloacina::database::connection::validate_schema_name;
///
/// assert!(validate_schema_name("my_schema").is_ok());
/// assert!(validate_schema_name("tenant_123").is_ok());
/// assert!(validate_schema_name("public").is_err()); // Reserved
/// assert!(validate_schema_name("123abc").is_err()); // Starts with number
/// assert!(validate_schema_name("my-schema").is_err()); // Contains hyphen
/// ```
///
/// # Errors
///
/// Returns `SchemaError::InvalidLength` when the name is empty or longer than 63 bytes.
/// Returns `SchemaError::InvalidStart` when the first character is not a letter or an underscore.
/// Returns `SchemaError::InvalidCharacters` when a character is not an ASCII letter, a digit or an underscore.
/// Returns `SchemaError::ReservedName` when the name is a reserved schema name, in any case.
pub fn validate_schema_name(name: &str) -> Result<&str, SchemaError> {
    // Check length
    if name.is_empty() || name.len() > MAX_SCHEMA_NAME_LENGTH {
        return Err(SchemaError::InvalidLength {
            name: name.to_string(),
            max: MAX_SCHEMA_NAME_LENGTH,
        });
    }

    // Must start with letter or underscore
    let first_char = name.chars().next().unwrap(); // Safe: we checked non-empty above
    if !first_char.is_ascii_alphabetic() && first_char != '_' {
        return Err(SchemaError::InvalidStart(name.to_string()));
    }

    // Only allow alphanumeric and underscore
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(SchemaError::InvalidCharacters(name.to_string()));
    }

    // Reject reserved names (case-insensitive)
    let lower_name = name.to_lowercase();
    if RESERVED_SCHEMA_NAMES.contains(&lower_name.as_str()) {
        return Err(SchemaError::ReservedName(name.to_string()));
    }

    Ok(name)
}

// =============================================================================
// Username Validation
// =============================================================================

/// The reserved PostgreSQL role names. A tenant user cannot have one of them.
const RESERVED_USERNAMES: &[&str] = &[
    "postgres",
    "pg_database_owner",
    "pg_read_all_data",
    "pg_write_all_data",
    "pg_read_all_settings",
    "pg_read_all_stats",
    "pg_stat_scan_tables",
    "pg_monitor",
    "pg_read_server_files",
    "pg_write_server_files",
    "pg_execute_server_program",
    "pg_signal_backend",
    "pg_checkpoint",
];

/// The errors of username validation.
///
/// The validation returns one of these errors when a username fails a
/// check. The checks stop SQL injection.
#[derive(Debug, Error)]
pub enum UsernameError {
    /// The username is empty or longer than the maximum length.
    #[error("Username length invalid: '{name}' (must be 1-{max} characters)")]
    InvalidLength {
        /// The username that failed the check.
        name: String,
        /// The maximum length of the name.
        max: usize,
    },

    /// The username does not start with a letter or an underscore.
    #[error("Username must start with a letter or underscore: '{0}'")]
    InvalidStart(String),

    /// The username holds a character that is not an ASCII letter, a digit or an underscore.
    #[error(
        "Username contains invalid characters (only alphanumeric and underscore allowed): '{0}'"
    )]
    InvalidCharacters(String),

    /// The username is a reserved PostgreSQL role name.
    #[error("Username is reserved: '{0}'")]
    ReservedName(String),
}

/// Validates a PostgreSQL username. This check stops SQL injection.
///
/// The name must agree with these rules:
/// - The length is 1 to 63 characters.
/// - The first character is a letter (a-z, A-Z) or an underscore.
/// - Each other character is an ASCII letter, a digit or an underscore.
/// - The name is not a reserved PostgreSQL role name (any case).
///
/// # Arguments
/// * `name` - The username to validate
///
/// # Returns
/// * `Ok(&str)` - The validated username (no copy)
/// * `Err(UsernameError)` - The validation failure
///
/// # Example
/// ```
/// # use cloacina_storage as cloacina;
/// use cloacina::database::connection::validate_username;
///
/// assert!(validate_username("tenant_user").is_ok());
/// assert!(validate_username("acme_admin").is_ok());
/// assert!(validate_username("postgres").is_err()); // Reserved
/// assert!(validate_username("123user").is_err()); // Starts with number
/// assert!(validate_username("user; DROP TABLE users; --").is_err()); // SQL injection
/// ```
///
/// # Errors
///
/// Returns `UsernameError::InvalidLength` when the name is empty or longer than 63 bytes.
/// Returns `UsernameError::InvalidStart` when the first character is not a letter or an underscore.
/// Returns `UsernameError::InvalidCharacters` when a character is not an ASCII letter, a digit or an underscore.
/// Returns `UsernameError::ReservedName` when the name is a reserved role name, in any case.
pub fn validate_username(name: &str) -> Result<&str, UsernameError> {
    // Check length (same as schema names - PostgreSQL NAMEDATALEN)
    if name.is_empty() || name.len() > MAX_SCHEMA_NAME_LENGTH {
        return Err(UsernameError::InvalidLength {
            name: name.to_string(),
            max: MAX_SCHEMA_NAME_LENGTH,
        });
    }

    // Must start with letter or underscore
    let first_char = name.chars().next().unwrap(); // Safe: we checked non-empty above
    if !first_char.is_ascii_alphabetic() && first_char != '_' {
        return Err(UsernameError::InvalidStart(name.to_string()));
    }

    // Only allow alphanumeric and underscore
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(UsernameError::InvalidCharacters(name.to_string()));
    }

    // Reject reserved names (case-insensitive)
    let lower_name = name.to_lowercase();
    if RESERVED_USERNAMES.contains(&lower_name.as_str()) {
        return Err(UsernameError::ReservedName(name.to_string()));
    }

    Ok(name)
}

// =============================================================================
// Password Escaping
// =============================================================================

/// Escapes a password for safe use in a PostgreSQL string literal.
///
/// This function writes each single quote two times. That is the standard
/// PostgreSQL escape for a string literal.
///
/// # Arguments
/// * `password` - The password to escape
///
/// # Returns
/// A new String in which each single quote is two single quotes
///
/// # Example
/// ```
/// # use cloacina_storage as cloacina;
/// use cloacina::database::connection::escape_password;
///
/// assert_eq!(escape_password("simple"), "simple");
/// assert_eq!(escape_password("pass'word"), "pass''word");
/// assert_eq!(escape_password("it's a test"), "it''s a test");
/// ```
pub fn escape_password(password: &str) -> String {
    password.replace('\'', "''")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_schema_names() {
        // Simple valid names
        assert!(validate_schema_name("my_schema").is_ok());
        assert!(validate_schema_name("tenant_123").is_ok());
        assert!(validate_schema_name("MySchema").is_ok());

        // Starting with underscore
        assert!(validate_schema_name("_private").is_ok());
        assert!(validate_schema_name("_123").is_ok());

        // Single character
        assert!(validate_schema_name("a").is_ok());
        assert!(validate_schema_name("_").is_ok());

        // Maximum length (63 characters)
        let max_name = "a".repeat(63);
        assert!(validate_schema_name(&max_name).is_ok());
    }

    #[test]
    fn test_sql_injection_attempts_rejected() {
        // Command injection with semicolon
        assert!(matches!(
            validate_schema_name("test; DROP TABLE users; --"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Quote injection
        assert!(matches!(
            validate_schema_name("test' OR '1'='1"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Comment injection
        assert!(matches!(
            validate_schema_name("test/*comment*/"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Double dash comment
        assert!(matches!(
            validate_schema_name("test--comment"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Parentheses
        assert!(matches!(
            validate_schema_name("test()"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Equals sign
        assert!(matches!(
            validate_schema_name("test=1"),
            Err(SchemaError::InvalidCharacters(_))
        ));
    }

    #[test]
    fn test_invalid_length() {
        // Empty string
        assert!(matches!(
            validate_schema_name(""),
            Err(SchemaError::InvalidLength { .. })
        ));

        // Too long (64 characters)
        let too_long = "a".repeat(64);
        assert!(matches!(
            validate_schema_name(&too_long),
            Err(SchemaError::InvalidLength { .. })
        ));

        // Way too long
        let way_too_long = "a".repeat(1000);
        assert!(matches!(
            validate_schema_name(&way_too_long),
            Err(SchemaError::InvalidLength { .. })
        ));
    }

    #[test]
    fn test_invalid_start_character() {
        // Starting with number
        assert!(matches!(
            validate_schema_name("123abc"),
            Err(SchemaError::InvalidStart(_))
        ));

        // Starting with hyphen
        assert!(matches!(
            validate_schema_name("-schema"),
            Err(SchemaError::InvalidStart(_))
        ));

        // Starting with dot
        assert!(matches!(
            validate_schema_name(".schema"),
            Err(SchemaError::InvalidStart(_))
        ));

        // Starting with space
        assert!(matches!(
            validate_schema_name(" schema"),
            Err(SchemaError::InvalidStart(_))
        ));
    }

    #[test]
    fn test_invalid_characters() {
        // Hyphen
        assert!(matches!(
            validate_schema_name("my-schema"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Dot
        assert!(matches!(
            validate_schema_name("my.schema"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Space
        assert!(matches!(
            validate_schema_name("my schema"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Special characters
        assert!(matches!(
            validate_schema_name("schema@test"),
            Err(SchemaError::InvalidCharacters(_))
        ));
        assert!(matches!(
            validate_schema_name("schema#1"),
            Err(SchemaError::InvalidCharacters(_))
        ));
        assert!(matches!(
            validate_schema_name("schema$"),
            Err(SchemaError::InvalidCharacters(_))
        ));
    }

    #[test]
    fn test_reserved_names() {
        // Reserved names (case-insensitive)
        assert!(matches!(
            validate_schema_name("public"),
            Err(SchemaError::ReservedName(_))
        ));
        assert!(matches!(
            validate_schema_name("PUBLIC"),
            Err(SchemaError::ReservedName(_))
        ));
        assert!(matches!(
            validate_schema_name("Public"),
            Err(SchemaError::ReservedName(_))
        ));

        assert!(matches!(
            validate_schema_name("pg_catalog"),
            Err(SchemaError::ReservedName(_))
        ));
        assert!(matches!(
            validate_schema_name("PG_CATALOG"),
            Err(SchemaError::ReservedName(_))
        ));

        assert!(matches!(
            validate_schema_name("information_schema"),
            Err(SchemaError::ReservedName(_))
        ));
        assert!(matches!(
            validate_schema_name("INFORMATION_SCHEMA"),
            Err(SchemaError::ReservedName(_))
        ));

        assert!(matches!(
            validate_schema_name("pg_temp"),
            Err(SchemaError::ReservedName(_))
        ));
    }

    #[test]
    fn test_schema_error_display() {
        // Verify error messages are informative
        let err = validate_schema_name("").unwrap_err();
        assert!(err.to_string().contains("length"));

        let err = validate_schema_name("123abc").unwrap_err();
        assert!(err.to_string().contains("start"));

        let err = validate_schema_name("my-schema").unwrap_err();
        assert!(err.to_string().contains("invalid characters"));

        let err = validate_schema_name("public").unwrap_err();
        assert!(err.to_string().contains("reserved"));
    }

    #[test]
    fn test_unicode_characters_rejected() {
        // Unicode Greek letter alpha
        assert!(matches!(
            validate_schema_name("schema_\u{03B1}"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Unicode snowman emoji
        assert!(matches!(
            validate_schema_name("schema_\u{2603}"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Non-ASCII e with acute accent (cafe with accented e)
        assert!(matches!(
            validate_schema_name("caf\u{00E9}"),
            Err(SchemaError::InvalidCharacters(_))
        ));

        // Chinese character
        assert!(matches!(
            validate_schema_name("schema_\u{4E2D}"),
            Err(SchemaError::InvalidCharacters(_))
        ));
    }

    // =========================================================================
    // Username Validation Tests
    // =========================================================================

    #[test]
    fn test_valid_usernames() {
        assert!(validate_username("tenant_user").is_ok());
        assert!(validate_username("acme_admin").is_ok());
        assert!(validate_username("user123").is_ok());
        assert!(validate_username("_private_user").is_ok());
        assert!(validate_username("a").is_ok());
    }

    #[test]
    fn test_username_sql_injection_rejected() {
        // Command injection with semicolon
        assert!(matches!(
            validate_username("admin'; DROP TABLE users; --"),
            Err(UsernameError::InvalidCharacters(_))
        ));

        // Quote injection
        assert!(matches!(
            validate_username("user' OR '1'='1"),
            Err(UsernameError::InvalidCharacters(_))
        ));

        // Comment injection
        assert!(matches!(
            validate_username("admin--"),
            Err(UsernameError::InvalidCharacters(_))
        ));

        // Parentheses
        assert!(matches!(
            validate_username("user()"),
            Err(UsernameError::InvalidCharacters(_))
        ));

        // Space
        assert!(matches!(
            validate_username("admin user"),
            Err(UsernameError::InvalidCharacters(_))
        ));
    }

    #[test]
    fn test_reserved_usernames() {
        assert!(matches!(
            validate_username("postgres"),
            Err(UsernameError::ReservedName(_))
        ));
        assert!(matches!(
            validate_username("POSTGRES"),
            Err(UsernameError::ReservedName(_))
        ));
        assert!(matches!(
            validate_username("pg_read_all_data"),
            Err(UsernameError::ReservedName(_))
        ));
        assert!(matches!(
            validate_username("pg_monitor"),
            Err(UsernameError::ReservedName(_))
        ));
    }

    #[test]
    fn test_username_invalid_length() {
        assert!(matches!(
            validate_username(""),
            Err(UsernameError::InvalidLength { .. })
        ));

        let too_long = "a".repeat(64);
        assert!(matches!(
            validate_username(&too_long),
            Err(UsernameError::InvalidLength { .. })
        ));
    }

    #[test]
    fn test_username_invalid_start() {
        assert!(matches!(
            validate_username("123user"),
            Err(UsernameError::InvalidStart(_))
        ));
        assert!(matches!(
            validate_username("-user"),
            Err(UsernameError::InvalidStart(_))
        ));
    }

    // =========================================================================
    // Password Escaping Tests
    // =========================================================================

    #[test]
    fn test_escape_password_no_quotes() {
        assert_eq!(escape_password("simple"), "simple");
        assert_eq!(escape_password("Password123"), "Password123");
        assert_eq!(escape_password(""), "");
    }

    #[test]
    fn test_escape_password_with_quotes() {
        assert_eq!(escape_password("pass'word"), "pass''word");
        assert_eq!(escape_password("it's a test"), "it''s a test");
        assert_eq!(escape_password("'quoted'"), "''quoted''");
        assert_eq!(escape_password("'''"), "''''''");
    }

    #[test]
    fn test_escape_password_sql_injection_safe() {
        // These would be dangerous without escaping
        let dangerous = "'; DROP TABLE users; --";
        let escaped = escape_password(dangerous);
        assert_eq!(escaped, "''; DROP TABLE users; --");
        // The doubled quote prevents the injection from working
    }
}
