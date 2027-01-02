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

//! The upload of a package: one publish in the catalog of the tenant
//! (CLOACINA-T-1780, CLOACINA-D-0029).
//!
//! The catalog of fidius checks the archive, stores its bytes and calls
//! [`UploadIndex`]. This index writes the version, its row in the build queue
//! and the end of the earlier candidate in one transaction. So a process that
//! stops at any step leaves no version without a row in the queue.
//!
//! The bytes come first. A stop between the two leaves bytes that no entry
//! names, and no user sees them.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use cloacina_workflow_plugin::unpack_limit::{unpack_options, unpack_package};
use cloacina_workflow_plugin::{BuildPolicy, CloacinaMetadata};
use diesel::prelude::*;
use fidius_catalog::{
    BlobRef, Build, Catalog, CatalogError, CatalogIndex, Digest, Entry, FileBlobStore, FileIndex,
    Listed, Name, Package, PackageId, Published, Versioning,
};
use fidius_core::package::{PackageManifest, package_digest};
use parking_lot::Mutex;
use uuid::Uuid;

use super::{WorkflowRegistryImpl, digest_of};
use crate::dal::unified::DAL;
use crate::dal::unified::models::NewUnifiedWorkflowPackage;
use crate::dal::unified::package_catalog::{CatalogFailure, CatalogRows, NAMESPACE, PackageIndex};
use crate::database::WriteTransaction;
use crate::database::schema::unified::{catalog_versions, workflow_packages};
use crate::database::universal_types::{
    UniversalBinary, UniversalBool, UniversalTimestamp, UniversalUuid,
};
use crate::registry::error::RegistryError;
use crate::registry::loader::package_loader::{PackageMetadata, api_source};
use crate::registry::traits::RegistryStorage;
use crate::security::{Author, AuthorTrust, VerificationError};

/// The signature of the author, in the folder of a package.
const PACKAGE_SIGNATURE: &str = "package.sig";

/// What an upload did.
#[derive(Debug, Clone)]
pub struct PublishedPackage {
    /// The row of the version in the registry.
    pub id: Uuid,
    /// Who signed the package. `None` for a package with no signature.
    pub author: Option<Author>,
}

/// An unpacked archive, before the checks of the catalog.
struct Unpacked {
    /// Holds the files until the checks end.
    _work: tempfile::TempDir,
    dir: PathBuf,
    manifest: PackageManifest<CloacinaMetadata>,
    /// What the author signs: the digest of the files.
    digest: [u8; 32],
    signature: Option<Vec<u8>>,
}

impl Unpacked {
    fn name(&self) -> &str {
        &self.manifest.package.name
    }

    fn version(&self) -> &str {
        &self.manifest.package.version
    }
}

fn refused(reason: impl ToString) -> RegistryError {
    RegistryError::ValidationError {
        reason: reason.to_string(),
    }
}

/// Unpacks an archive in a folder that goes away, and reads what each part of
/// the upload needs.
fn unpack(archive: &[u8]) -> Result<Unpacked, RegistryError> {
    // The magic bytes of bzip2.
    if !archive.starts_with(b"BZ") {
        return Err(refused(
            "The file is not a .cloacina archive. Pack the package folder with \
             `cloacinactl package pack`.",
        ));
    }
    let work = tempfile::tempdir()?;
    let path = work.path().join("package.cloacina");
    std::fs::write(&path, archive)?;
    let dir = unpack_package(&path, &work.path().join("source"))
        .map_err(|e| refused(format!("Failed to unpack the package archive: {e}")))?;
    let manifest = cloacina_workflow_plugin::manifest::load_resolved_manifest(&dir)
        .map_err(|e| refused(format!("Failed to load package.toml: {e}")))?;
    let digest = package_digest(&dir).map_err(refused)?;
    let signature = match std::fs::read(dir.join(PACKAGE_SIGNATURE)) {
        Ok(signature) => Some(signature),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    Ok(Unpacked {
        _work: work,
        dir,
        manifest,
        digest,
        signature,
    })
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, RegistryError> + Send + 'static,
) -> Result<T, RegistryError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| RegistryError::Internal(format!("a check of a package stopped: {e}")))?
}

/// What the author of a refused package can do about it.
fn refusal(error: CatalogError, name: &str, version: &str) -> RegistryError {
    match error {
        CatalogError::VersionScheme { .. } => RegistryError::InvalidVersion {
            package_name: name.to_string(),
            version: version.to_string(),
        },
        CatalogError::VersionExists { .. } | CatalogError::VersionRemoved { .. } => {
            RegistryError::PackageExists {
                package_name: name.to_string(),
                version: version.to_string(),
            }
        }
        CatalogError::UncoveredFile { path } => refused(format!(
            "The archive has {path:?}, and no signature can cover it. The catalog refuses a \
             link, a folder `target` or `.git`, an empty folder, a second `*.sig` file, and a \
             name that is not UTF-8 or has a backslash. Pack the package again with \
             `cloacinactl package pack` of release 0.16.0 or later."
        )),
        CatalogError::Package(e) => refused(format!("The package archive is not valid: {e}")),
        e @ (CatalogError::InvalidName { .. } | CatalogError::InvalidEntry { .. }) => refused(e),
        e => RegistryError::Internal(format!("the package catalog: {e}")),
    }
}

/// Checks a package archive as the server checks it at an upload. It needs no
/// server and no stored data. It checks the unpack limits, the files that a
/// signature cannot cover, the manifest and the version.
///
/// It does not check who signed the archive.
///
/// # Errors
///
/// Returns the error of the upload.
pub async fn check_archive(archive: Vec<u8>) -> Result<(), RegistryError> {
    let archive = Bytes::from(archive);
    let bytes = archive.clone();
    let unpacked = blocking(move || unpack(&bytes)).await?;
    let store = tempfile::tempdir()?;
    let catalog = Catalog::builder()
        .namespace(NAMESPACE)
        .index(FileIndex::new(store.path().join("index")))
        .blobs(FileBlobStore::new(store.path().join("blobs")))
        .cache(store.path().join("cache"))
        .unpack_options(unpack_options())
        .allow_unsigned()
        .build();
    let checked = match catalog {
        Ok(catalog) => catalog.publish_archive::<serde_json::Value>(archive).await,
        Err(e) => Err(e),
    };
    match checked {
        Ok(_) => Ok(()),
        // The catalog checks the signature after the files and before the
        // version. It has no key here.
        Err(CatalogError::SignatureInvalid { .. }) => {
            check_version(unpacked.name(), unpacked.version())
        }
        Err(e) => Err(refusal(e, unpacked.name(), unpacked.version())),
    }
}

fn package_id(name: &str, version: &str) -> Result<PackageId, RegistryError> {
    Ok(PackageId {
        namespace: NAMESPACE.parse().map_err(refused)?,
        name: name.parse().map_err(refused)?,
        version: version.parse().map_err(refused)?,
    })
}

/// Checks the name and the version of a package as an upload does.
///
/// # Errors
///
/// Returns [`RegistryError::InvalidVersion`] when the version is not semver, and
/// [`RegistryError::ValidationError`] for a name that the catalog refuses.
pub fn check_version(name: &str, version: &str) -> Result<(), RegistryError> {
    let id = package_id(name, version)?;
    Versioning::default()
        .check_new(&id, [], [])
        .map_err(|e| refusal(e, name, version))
}

/// The row of a version in the catalog, for an update.
macro_rules! version_row {
    ($id:expr) => {
        catalog_versions::table.find((
            $id.namespace.as_str(),
            $id.name.as_str(),
            $id.version.as_str(),
        ))
    };
}

/// The index of one upload. Its `publish` also writes what cloacina needs for
/// the new version. Each other call goes to the plain index.
struct UploadIndex {
    catalog: PackageIndex,
    dal: DAL,
    trust: AuthorTrust,
    digest: [u8; 32],
    signature: Option<Vec<u8>>,
    /// The row of the version in the registry. The transaction sets its
    /// `registry_id`.
    row: NewUnifiedWorkflowPackage,
    /// The error that a [`CatalogError`] cannot carry.
    failure: Arc<Mutex<Option<RegistryError>>>,
}

impl UploadIndex {
    fn fail(&self, error: RegistryError) -> CatalogError {
        let text = error.to_string();
        *self.failure.lock() = Some(error);
        CatalogError::storage("store the upload", std::io::Error::other(text))
    }

    /// The version, its row in the build queue and the end of the earlier
    /// candidate, in one transaction (CLOACINA-T-1018, CLOACINA-T-1780).
    ///
    /// The earlier candidates of the package (not superseded, not built) end:
    /// a newer upload replaces an upload that is not in service. One that
    /// waits for its build ends `skipped` (CLOACINA-T-1173). The version in
    /// service does not change until the build of the new one succeeds.
    async fn insert(&self, entry: &Entry) -> Result<Published, CatalogFailure> {
        let (entry, signature) = (entry.clone(), self.signature.clone());
        let mut row = self.row.clone();
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, CatalogFailure, _>(|tx| {
                if tx.publish_version(&entry)? == Published::Existing {
                    return Ok(Published::Existing);
                }
                if let Some(id) = tx.archive_row(&entry.archive.digest)? {
                    row.registry_id = id;
                }
                insert_candidate_row!(tx, &row);
                diesel::update(version_row!(entry.id))
                    .set((
                        catalog_versions::author_signature.eq(signature.map(UniversalBinary::new)),
                        catalog_versions::workflow_package_id.eq(Some(row.id)),
                    ))
                    .execute(tx)?;
                Ok(Published::New)
            })
        })
    }
}

#[async_trait]
impl CatalogIndex for UploadIndex {
    async fn publish(&self, entry: &Entry) -> Result<Published, CatalogError> {
        check_author_again(&self.trust, &self.digest, self.signature.as_deref())
            .await
            .map_err(|e| self.fail(e))?;
        self.insert(entry).await.map_err(|e| match e {
            CatalogFailure::Catalog(e) => e,
            // A row with this name and version and with no entry.
            CatalogFailure::Database(diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::UniqueViolation,
                _,
            )) => self.fail(RegistryError::PackageExists {
                package_name: entry.id.name.to_string(),
                version: entry.id.version.to_string(),
            }),
            CatalogFailure::Database(e) => CatalogError::storage("store the upload", e),
        })
    }

    async fn add_build(&self, id: &PackageId, build: &Build) -> Result<(), CatalogError> {
        self.catalog.add_build(id, build).await
    }

    async fn list(&self, namespace: &Name) -> Result<Vec<Listed>, CatalogError> {
        self.catalog.list(namespace).await
    }

    async fn resolve(
        &self,
        namespace: &Name,
        name: &Name,
        version: Option<&Name>,
    ) -> Result<Entry, CatalogError> {
        self.catalog.resolve(namespace, name, version).await
    }

    async fn activate(&self, id: &PackageId) -> Result<(), CatalogError> {
        self.catalog.activate(id).await
    }

    async fn deactivate(&self, namespace: &Name, name: &Name) -> Result<(), CatalogError> {
        self.catalog.deactivate(namespace, name).await
    }

    async fn remove(&self, id: &PackageId) -> Result<(), CatalogError> {
        self.catalog.remove(id).await
    }

    async fn package(&self, namespace: &Name, name: &Name) -> Result<Package, CatalogError> {
        self.catalog.package(namespace, name).await
    }

    async fn set_versioning(
        &self,
        namespace: &Name,
        name: &Name,
        versioning: Versioning,
    ) -> Result<(), CatalogError> {
        self.catalog
            .set_versioning(namespace, name, versioning)
            .await
    }

    async fn blobs_in_use(&self) -> Result<std::collections::BTreeSet<Digest>, CatalogError> {
        self.catalog.blobs_in_use().await
    }
}

/// Who signed a package. `None` for a package with no signature, when the trust
/// does not need one.
async fn check_author(
    trust: &AuthorTrust,
    digest: &[u8; 32],
    signature: Option<&[u8]>,
) -> Result<Option<Author>, RegistryError> {
    let error = match trust.check(digest, signature).await {
        Ok(author) => return Ok(Some(author)),
        Err(VerificationError::SignatureNotFound) if !trust.required => return Ok(None),
        Err(error) => error,
    };
    let Some(code) = error.code() else {
        return Err(RegistryError::Internal(error.to_string()));
    };
    let action = match error {
        VerificationError::SignatureNotFound => {
            "This server accepts only signed packages. Sign the package with \
             `cloacinactl package pack --sign` of release 0.16.0 or later."
        }
        VerificationError::MalformedSignature(_) => {
            "Pack and sign the package again with `cloacinactl package pack --sign`."
        }
        VerificationError::RevokedSigner { .. } => {
            "Sign the package with a different trusted key, and upload it again."
        }
        _ => {
            "Ask an administrator of the tenant to trust your public key. If a file of the \
             package changed after you signed it, sign the package again."
        }
    };
    Err(RegistryError::AuthorRefused {
        code,
        reason: format!("{error}. {action}"),
    })
}

/// The same check directly before the transaction: a revoke can come after the
/// first one. It writes an event in the audit log only for a refusal.
async fn check_author_again(
    trust: &AuthorTrust,
    digest: &[u8; 32],
    signature: Option<&[u8]>,
) -> Result<(), RegistryError> {
    match signature {
        Some(signature) if trust.author_of(digest, signature).await.is_ok() => Ok(()),
        _ => check_author(trust, digest, signature).await.map(drop),
    }
}

/// What the load check needs from an archive: the digest that the author
/// signs, and the signature.
pub(super) async fn signed_content(
    archive: Vec<u8>,
) -> Result<([u8; 32], Option<Vec<u8>>), RegistryError> {
    blocking(move || {
        let unpacked = unpack(&archive)?;
        Ok((unpacked.digest, unpacked.signature))
    })
    .await
}

/// Checks the settings of this registry against the manifest. Gives the
/// `[metadata.build]` of the package as JSON, if it has one.
fn check_settings(
    package: &Unpacked,
    refuse_dirty: bool,
    policy: Option<&BuildPolicy>,
) -> Result<Option<String>, RegistryError> {
    let metadata = &package.manifest.metadata;
    // CLOACINA-T-1372: a tenant set to refuse packages packed from a working
    // tree with changes that were not committed.
    if refuse_dirty && metadata.source.as_ref().and_then(|s| s.dirty) == Some(true) {
        return Err(RegistryError::DirtyPackage {
            package_name: package.name().to_string(),
            version: package.version().to_string(),
        });
    }
    // CLOACINA-T-1485: refuse a build section over the operator's cap. The row
    // keeps what the package declares, not the values of today: the build takes
    // the default of its day for what is not declared.
    let build_limits = metadata.build.as_ref().filter(|b| !b.is_empty());
    if let (Some(limits), Some(policy)) = (build_limits, policy) {
        policy
            .resolve(limits)
            .map_err(|reason| RegistryError::BuildLimitsRefused {
                package_name: package.name().to_string(),
                version: package.version().to_string(),
                reason,
            })?;
    }
    if metadata.language.eq_ignore_ascii_case("python") {
        // CLOACINA-T-1048: refuse a Python package that the Python of this
        // server cannot run: `requires_python`, and the version its
        // dependencies were vendored for. A process with no Python runtime has
        // no version to check against.
        if let Some(python) =
            crate::python_runtime::python_runtime().and_then(|r| r.python_version())
        {
            cloacina_workflow_plugin::python_env::check_python(
                package.name(),
                metadata.requires_python.as_deref(),
                metadata.vendored.as_ref(),
                &python,
                "this server",
            )
            .map_err(refused)?;
        }
        // CLOACINA-T-1097: refuse a Python package the compiler cannot build:
        // dependencies with no lock file and no `vendor/`, or a lock file that
        // fails the checks of the compiler. The same function as the compiler
        // and `cloacinactl package validate`, on the same unpacked folder.
        cloacina_workflow_plugin::python_vendor::vendor_plan(package.name(), &package.dir)
            .map_err(|reason| RegistryError::PythonDependenciesNotLocked { reason })?;
    }
    Ok(build_limits.map(serde_json::to_string).transpose()?)
}

/// What the registry knows of a package before its build. The build writes the
/// full metadata, with the tasks and the interfaces.
fn metadata_before_build(manifest: &PackageManifest<CloacinaMetadata>) -> PackageMetadata {
    let metadata = &manifest.metadata;
    PackageMetadata {
        package_name: manifest.package.name.clone(),
        workflow_name: metadata.workflow_name.clone().unwrap_or_default(),
        version: manifest.package.version.clone(),
        description: metadata.description.clone(),
        author: metadata.author.clone(),
        tasks: vec![],
        graph_data: None,
        architecture: std::env::consts::ARCH.to_string(),
        symbols: vec![],
        workflow_triggers: vec![],
        workflow_reactor_subscriptions: vec![],
        declared_params: vec![],
        declared_surfaces: vec![],
        task_docs: Default::default(),
        // CLOACINA-T-1048: where a Python package with native vendored
        // dependencies can run. Dispatch reads it.
        python_platforms: cloacina_workflow_plugin::python_env::runnable_platforms(
            metadata.vendored.as_ref(),
        ),
        // CLOACINA-T-1372: where the package came from, for the versions list,
        // the package detail and each run.
        source: metadata.source.as_ref().map(api_source),
    }
}

fn database_error(error: impl ToString) -> RegistryError {
    RegistryError::Database(format!("Database error: {}", error.to_string()))
}

fn catalog_failure(error: CatalogFailure) -> RegistryError {
    match error {
        CatalogFailure::Catalog(e) => e.into(),
        CatalogFailure::Database(e) => database_error(e),
    }
}

/// What the registry has for a published version.
struct StoredVersion {
    row: UniversalUuid,
    build_status: String,
    superseded: bool,
    archive: Digest,
    signature: Option<Vec<u8>>,
}

impl<S: RegistryStorage> WorkflowRegistryImpl<S> {
    /// Publishes a package archive in the catalog, and puts its version in the
    /// build queue.
    ///
    /// - The same files again change nothing, and give the row of the version.
    ///   An upload that is in service ends the candidate that waits.
    /// - The same files with a new signature replace the archive when the stored
    ///   signature does not count. Its key lost the trust, or there is none.
    ///   When a revoke refused the version, the compiler builds it again.
    /// - Different files need a new version number.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::AuthorRefused`] when the signature is missing or
    /// does not count. Returns [`RegistryError::InvalidVersion`] for a version
    /// that is not semver. Returns [`RegistryError::PackageExists`] for a
    /// version number in use. Returns [`RegistryError::ValidationError`] when the
    /// archive is not valid. Returns the errors of the settings of this registry,
    /// and the errors of the database.
    pub async fn publish_package(
        &self,
        archive: Vec<u8>,
    ) -> Result<PublishedPackage, RegistryError> {
        let archive = Bytes::from(archive);
        let bytes = archive.clone();
        let (refuse_dirty, policy) = (self.refuse_dirty, self.build_policy.clone());
        let (package, build_limits) = blocking(move || {
            let unpacked = unpack(&bytes)?;
            check_version(unpacked.name(), unpacked.version())?;
            let limits = check_settings(&unpacked, refuse_dirty, policy.as_ref())?;
            Ok((unpacked, limits))
        })
        .await?;
        let signature = package.signature.as_deref();
        let author = check_author(&self.author_trust, &package.digest, signature).await?;
        self.refuse_version_with_no_entry(&package).await?;

        let blob = BlobRef::of(&archive);
        let row = self.candidate(
            &metadata_before_build(&package.manifest),
            blob.digest.to_hex(),
            build_limits,
        )?;
        let id = row.id.0;
        let keys = self.author_trust.verifying_keys().await;
        let keys = keys.map_err(|e| RegistryError::Internal(e.to_string()))?;
        let failure = Arc::new(Mutex::new(None));
        let index = UploadIndex {
            catalog: PackageIndex::new(self.database.clone()),
            dal: DAL::new(self.database.clone()),
            trust: self.author_trust.clone(),
            digest: package.digest,
            signature: package.signature.clone(),
            row,
            failure: failure.clone(),
        };
        let catalog = Catalog::builder()
            .namespace(NAMESPACE)
            .index(index)
            .blobs(self.storage.clone())
            // An upload loads nothing, so this folder stays empty.
            .cache(package.dir.join("cache"))
            .unpack_options(unpack_options())
            .author_keys(keys)
            // The check of the author above and the one of the index refuse a
            // package with no signature when this registry requires one.
            .allow_unsigned()
            .build();
        let published = match catalog {
            Ok(catalog) => {
                let publish = catalog.publish_archive::<serde_json::Value>(archive.clone());
                publish.await
            }
            Err(e) => Err(e),
        };
        let published = published.map_err(|e| {
            let failure = failure.lock().take();
            failure.unwrap_or_else(|| refusal(e, package.name(), package.version()))
        })?;
        let id = match published.published {
            Published::New => id,
            Published::Existing => {
                let signed_by = author.as_ref().and(signature);
                self.publish_again(&published.id, archive, &package.digest, signed_by)
                    .await?
            }
        };
        Ok(PublishedPackage { id, author })
    }

    /// The row of a new version, before its build.
    pub(super) fn candidate(
        &self,
        metadata: &PackageMetadata,
        content_hash: impl ToString,
        build_limits: Option<String>,
    ) -> Result<NewUnifiedWorkflowPackage, RegistryError> {
        let now = UniversalTimestamp::now();
        Ok(NewUnifiedWorkflowPackage {
            id: UniversalUuid::new_v4(),
            registry_id: UniversalUuid::new_v4(),
            package_name: metadata.package_name.clone(),
            version: metadata.version.clone(),
            description: metadata.description.clone(),
            author: metadata.author.clone(),
            metadata: serde_json::to_string(metadata)?,
            storage_type: self.storage.storage_type().as_str().to_string(),
            created_at: now,
            updated_at: now,
            tenant_id: None,
            content_hash: content_hash.to_string(),
            superseded: UniversalBool(false),
            compiled_data: None,
            build_status: "pending".to_string(),
            build_error: None,
            build_claimed_at: None,
            compiled_at: None,
            build_limits,
        })
    }

    /// Refuses a version that a release before 0.16.0 stored: it has a row and
    /// no entry, and nobody can use its number again.
    async fn refuse_version_with_no_entry(&self, package: &Unpacked) -> Result<(), RegistryError> {
        let (name, version) = (package.name().to_string(), package.version().to_string());
        let dal = self.dal();
        let refused: bool = crate::interact_on_backend!(dal, |conn| {
            let stored = workflow_packages::table
                .filter(workflow_packages::package_name.eq(&name))
                .filter(workflow_packages::version.eq(&version));
            let entry = catalog_versions::table.find((NAMESPACE, name.as_str(), version.as_str()));
            Ok::<bool, diesel::result::Error>(
                diesel::select(diesel::dsl::exists(stored)).get_result::<bool>(conn)?
                    && !diesel::select(diesel::dsl::exists(entry)).get_result::<bool>(conn)?,
            )
        })
        .map_err(database_error)?;
        if refused {
            return Err(RegistryError::VersionBeforeCatalog {
                package_name: package.name().to_string(),
                version: package.version().to_string(),
            });
        }
        Ok(())
    }

    async fn stored_version(&self, id: &PackageId) -> Result<StoredVersion, RegistryError> {
        let id = id.clone();
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            let archive = conn.require_version(&id)?.entry()?.archive.digest;
            let (signature, row): (Option<UniversalBinary>, Option<UniversalUuid>) =
                version_row!(id)
                    .select((
                        catalog_versions::author_signature,
                        catalog_versions::workflow_package_id,
                    ))
                    .first(conn)?;
            let row = row.ok_or(diesel::result::Error::NotFound)?;
            let (build_status, superseded): (String, UniversalBool) = workflow_packages::table
                .find(row)
                .select((
                    workflow_packages::build_status,
                    workflow_packages::superseded,
                ))
                .first(conn)?;
            Ok::<_, CatalogFailure>(StoredVersion {
                row,
                build_status,
                superseded: superseded.is_true(),
                archive,
                signature: signature.map(UniversalBinary::into_inner),
            })
        })
        .map_err(catalog_failure)
    }

    /// An upload of a published version, with the same files.
    /// `signature` is the one of a trusted author.
    async fn publish_again(
        &self,
        id: &PackageId,
        archive: Bytes,
        digest: &[u8; 32],
        signature: Option<&[u8]>,
    ) -> Result<Uuid, RegistryError> {
        let mut stored = self.stored_version(id).await?;
        let in_use = || RegistryError::PackageExists {
            package_name: id.name.to_string(),
            version: id.version.to_string(),
        };
        if stored.superseded {
            return Err(in_use());
        }
        let blob = BlobRef::of(&archive);
        if let Some(signature) = signature
            && blob.digest != stored.archive
            && !self
                .still_signed(digest, stored.signature.as_deref())
                .await?
        {
            self.storage.put(&blob.digest, archive).await?;
            check_author_again(&self.author_trust, digest, Some(signature)).await?;
            self.replace_archive(id, blob, signature, stored.archive)
                .await?;
            // A different upload can be faster: its archive is there then.
            stored = self.stored_version(id).await?;
        }
        match stored.build_status.as_str() {
            "failed" => return Err(in_use()),
            // The version in service: nothing else waits for it.
            "success" => {
                self.abandon_candidates(id.name.as_str(), id.version.as_str())
                    .await?;
            }
            _ => {}
        }
        Ok(stored.row.0)
    }

    /// If a trusted key made the signature of a stored version.
    async fn still_signed(
        &self,
        digest: &[u8; 32],
        signature: Option<&[u8]>,
    ) -> Result<bool, RegistryError> {
        let Some(signature) = signature else {
            return Ok(false);
        };
        match self.author_trust.author_of(digest, signature).await {
            Ok(_) => Ok(true),
            Err(e @ VerificationError::Keys(_)) => Err(RegistryError::Internal(e.to_string())),
            Err(_) => Ok(false),
        }
    }

    /// Gives a version an archive with a new signature, when its archive is
    /// still `old`. The compiler builds a version again when its build or load
    /// failed: the check after a revoke ends a version this way.
    async fn replace_archive(
        &self,
        id: &PackageId,
        archive: BlobRef,
        signature: &[u8],
        old: Digest,
    ) -> Result<(), RegistryError> {
        let (id, signature) = (id.clone(), signature.to_vec());
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            conn.write_transaction::<_, CatalogFailure, _>(|tx| {
                tx.lock_package(&id.namespace, &id.name)?;
                if tx.require_version(&id)?.entry()?.archive.digest != old {
                    return Ok(());
                }
                tx.set_archive(&id, archive)?;
                diesel::update(version_row!(id))
                    .set(
                        catalog_versions::author_signature
                            .eq(Some(UniversalBinary::new(signature))),
                    )
                    .execute(tx)?;
                let row = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(id.name.as_str()))
                    .filter(workflow_packages::version.eq(id.version.as_str()));
                let now = UniversalTimestamp::now();
                diesel::update(row)
                    .set((
                        workflow_packages::content_hash.eq(archive.digest.to_hex()),
                        workflow_packages::updated_at.eq(now),
                    ))
                    .execute(tx)?;
                if let Some(bytes) = tx.archive_row(&archive.digest)? {
                    diesel::update(row)
                        .set(workflow_packages::registry_id.eq(bytes))
                        .execute(tx)?;
                }
                diesel::update(row.filter(workflow_packages::build_status.eq("failed")))
                    .set((
                        workflow_packages::build_status.eq("pending"),
                        workflow_packages::build_error.eq(None::<String>),
                        workflow_packages::build_claimed_at.eq(None::<UniversalTimestamp>),
                    ))
                    .execute(tx)?;
                Ok(())
            })
        })
        .map_err(catalog_failure)
    }

    /// The package digest and the signature of the stored version with the
    /// archive `content_hash`, for the check after a revoke.
    pub(super) async fn stored_signature(
        &self,
        content_hash: &str,
    ) -> Result<Option<([u8; 32], Option<Vec<u8>>)>, RegistryError> {
        let Ok(archive) = digest_of(content_hash) else {
            return Ok(None);
        };
        let key: Option<(String, String)> = {
            let (content_hash, dal) = (content_hash.to_string(), self.dal());
            crate::interact_on_backend!(dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::content_hash.eq(content_hash))
                    .select((workflow_packages::package_name, workflow_packages::version))
                    .first(conn)
                    .optional()
            })
            .map_err(database_error)?
        };
        let Some((name, version)) = key else {
            return Ok(None);
        };
        let id = package_id(&name, &version)?;
        let dal = self.dal();
        let found = crate::interact_on_backend!(dal, |conn| {
            let entry = conn.require_version(&id)?.entry()?;
            let signature: Option<UniversalBinary> = version_row!(id)
                .select(catalog_versions::author_signature)
                .first(conn)?;
            Ok::<_, CatalogFailure>((entry, signature))
        });
        match found {
            Ok((entry, signature)) if entry.archive.digest == archive => Ok(Some((
                *entry.digest.as_bytes(),
                signature.map(UniversalBinary::into_inner),
            ))),
            Ok(_)
            | Err(CatalogFailure::Catalog(
                CatalogError::PackageNotFound { .. } | CatalogError::VersionNotFound { .. },
            )) => Ok(None),
            Err(e) => Err(catalog_failure(e)),
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
