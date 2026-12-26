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

//! Error types of the workflow registry.
//!
//! Each type names one error condition of a registry operation. The variants
//! carry the details that a user or a log needs.

use thiserror::Error;

/// The main error type of the registry operations.
///
/// It covers each error of the workflow registry, from a validation failure
/// to a storage error.
#[derive(Debug, Error)]
pub enum RegistryError {
    /// A workflow package with the same name and version already exists.
    /// The version is `[package].version` of the `package.toml` of the
    /// package (CLOACINA-T-1506).
    #[error(
        "Package already exists: {package_name} v{version} (the version in package.toml). \
         Raise the version to upload a new one."
    )]
    PackageExists {
        /// The name of the existing package
        package_name: String,
        /// The version that conflicts
        version: String,
    },

    /// The registry has no workflow package with this name and version.
    #[error("Package not found: {package_name} v{version}")]
    PackageNotFound {
        /// The name of the missing package
        package_name: String,
        /// The version that the caller asked for
        version: String,
    },

    /// The registry cannot unregister the workflow package because executions use it.
    #[error("Package is in use: {package_name} v{version} has {active_count} active executions")]
    PackageInUse {
        /// The name of the package
        package_name: String,
        /// The version of the package
        version: String,
        /// The number of active executions
        active_count: usize,
    },

    /// The package validation failed.
    #[error("Package validation failed: {reason}")]
    ValidationError {
        /// Why the validation failed
        reason: String,
    },

    /// A Python package declares dependencies that no valid lock file pins,
    /// and it has no `vendor/` folder. The compiler cannot build it
    /// (CLOACINA-T-1097). The reason is the text of the compiler's own check.
    #[error("{reason}")]
    PythonDependenciesNotLocked {
        /// The error of the check: it names the missing lock file or the bad line
        reason: String,
    },

    /// The package comes from a working tree with uncommitted changes
    /// (`[metadata] source` with `dirty = true`). The tenant refuses such
    /// packages through its setting `refuse_dirty_packages` (CLOACINA-T-1372).
    #[error(
        "package {package_name} v{version} was packed from a working tree with changes that \
         were not committed (source.dirty = true), and this tenant refuses such packages \
         (setting refuse_dirty_packages): commit the changes and pack again"
    )]
    DirtyPackage {
        /// The name of the package
        package_name: String,
        /// The version of the package
        version: String,
    },

    /// The `[metadata.build]` of the package asks for more than the cap of the
    /// server, or its build request is above its limit (CLOACINA-T-1485).
    #[error("package {package_name} v{version}: {reason}")]
    BuildLimitsRefused {
        /// The name of the package
        package_name: String,
        /// The version of the package
        version: String,
        /// Names the value and the cap.
        reason: String,
    },

    /// The registry could not extract the metadata from the package.
    #[error("Failed to extract metadata from package: {reason}")]
    MetadataExtractionError {
        /// Why the extraction failed
        reason: String,
    },

    /// The registry could not register the tasks.
    #[error("Failed to register tasks: {reason}")]
    TaskRegistrationError {
        /// Why the registration failed
        reason: String,
    },

    /// A registry operation failed.
    #[error("Registration failed: {message}")]
    RegistrationFailed {
        /// Why the registration failed
        message: String,
    },

    /// A storage operation failed.
    #[error("Storage error: {0}")]
    Storage(#[from] StorageError),

    /// A database operation failed.
    #[error("Database error: {0}")]
    Database(String),

    /// An input or output (I/O) operation failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Serialization or deserialization failed.
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    /// UUID parsing failed.
    #[error("Invalid UUID: {0}")]
    InvalidUuid(#[from] uuid::Error),

    /// Package loading failed.
    #[error("Package loader error: {0}")]
    Loader(#[from] LoaderError),

    /// Any other internal error.
    #[error("Internal error: {0}")]
    Internal(String),
}

/// The error type of the storage backend operations.
///
/// It covers the errors of the binary storage layer. The backends are the
/// database (PostgreSQL or SQLite) and the filesystem.
#[derive(Debug, Error)]
pub enum StorageError {
    /// The connection to the storage backend failed.
    #[error("Storage connection failed: {reason}")]
    ConnectionFailed {
        /// The connection error
        reason: String,
    },

    /// The storage operation took longer than its time limit.
    #[error("Storage operation timed out after {seconds} seconds")]
    Timeout {
        /// The time limit in seconds
        seconds: u64,
    },

    /// The storage backend is full.
    #[error("Storage quota exceeded: {used_bytes} / {quota_bytes} bytes used")]
    QuotaExceeded {
        /// The bytes in use
        used_bytes: u64,
        /// The maximum quota in bytes
        quota_bytes: u64,
    },

    /// The backend found corrupt data.
    #[error("Data corruption detected for ID {id}: {reason}")]
    DataCorruption {
        /// The ID of the corrupt data
        id: String,
        /// What is wrong with the data
        reason: String,
    },

    /// The storage identifier is not valid.
    #[error("Invalid storage ID: {id}")]
    InvalidId {
        /// The ID that is not valid
        id: String,
    },

    /// Any other storage backend error.
    #[error("Storage backend error: {0}")]
    Backend(String),

    /// A Diesel database operation failed.
    #[error("Database error: {0}")]
    Database(#[from] diesel::result::Error),
}

impl From<String> for RegistryError {
    fn from(s: String) -> Self {
        RegistryError::Internal(s)
    }
}

impl From<String> for StorageError {
    fn from(s: String) -> Self {
        StorageError::Backend(s)
    }
}

/// The error type of package loading and metadata extraction.
///
/// It covers the errors of dynamic library loads, metadata extraction and
/// package integrity checks.
#[derive(Debug, Error)]
pub enum LoaderError {
    /// The loader could not create or open a temporary directory.
    #[error("Temporary directory error: {error}")]
    TempDirectory {
        /// What went wrong
        error: String,
    },

    /// The loader could not load a dynamic library.
    #[error("Failed to load library at {path}: {error}")]
    LibraryLoad {
        /// The path of the library file
        path: String,
        /// What went wrong
        error: String,
    },

    /// The library does not have a required symbol.
    #[error("Symbol '{symbol}' not found: {error}")]
    SymbolNotFound {
        /// The name of the missing symbol
        symbol: String,
        /// What went wrong
        error: String,
    },

    /// The metadata extraction failed.
    #[error("Metadata extraction failed: {reason}")]
    MetadataExtraction {
        /// Why the extraction failed
        reason: String,
    },

    /// A filesystem operation failed.
    #[error("File system error at {path}: {error}")]
    FileSystem {
        /// The path of the error
        path: String,
        /// What went wrong
        error: String,
    },

    /// The package validation failed.
    #[error("Package validation failed: {reason}")]
    Validation {
        /// Why the validation failed
        reason: String,
    },

    /// The task registration failed.
    #[error("Task registration failed: {reason}")]
    TaskRegistration {
        /// Why the registration failed
        reason: String,
    },

    /// The package language does not match the loader.
    #[error("Wrong package language: expected {expected}, got {actual}")]
    WrongLanguage {
        /// The expected language
        expected: String,
        /// The language of the package
        actual: String,
    },

    /// The manifest has no Python configuration.
    #[error("Missing python configuration in manifest")]
    MissingPythonConfig,

    /// The loader could not parse the manifest.
    #[error("Failed to parse manifest: {reason}")]
    ManifestParse {
        /// What went wrong
        reason: String,
    },

    /// The extracted Python package has no workflow source directory.
    #[error("Missing workflow source directory in Python package")]
    MissingSourceDir,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CLOACINA-T-1506: the "already exists" error says that the version is
    /// the one of `package.toml`.
    #[test]
    fn package_exists_names_the_source_of_the_version() {
        let e = RegistryError::PackageExists {
            package_name: "smp-probe".to_string(),
            version: "0.1.0".to_string(),
        };
        let text = e.to_string();
        assert!(text.contains("smp-probe"), "{text}");
        assert!(text.contains("0.1.0"), "{text}");
        assert!(text.contains("package.toml"), "{text}");
    }
}
