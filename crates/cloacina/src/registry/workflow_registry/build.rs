/*
 *  Copyright 2027 Colliery Software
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

//! The build of a package: the source with its author checked, and the store of
//! the signed result (CLOACINA-T-1781, CLOACINA-D-0029).
//!
//! The compiler runs code of the author. So it gets the source only from
//! [`WorkflowRegistryImpl::fetch_source`], which checks the author first.
//!
//! [`WorkflowRegistryImpl::store_build`] gives the library to the catalog of
//! fidius, which signs it with the builder key and stores the bytes. Then the
//! catalog calls [`BuildSteps`]. They write the row of the version, its
//! document, the build of the entry and the active version in one transaction.
//! A process that stops before it leaves bytes that no entry names. The row
//! stays `building`, so the queue gives the package to a compiler again.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use diesel::prelude::*;
use ed25519_dalek::VerifyingKey;
use fidius_catalog::{
    Build, Catalog, CatalogBuilder, CatalogError, Entry, Name, NewBuild, PLATFORM, PackageId,
    Signer,
};
use uuid::Uuid;

use super::WorkflowRegistryImpl;
use super::database::{BUILD_SKIPPED, SKIPPED_WHILE_BUILDING};
use super::index::{Failure, IndexSteps, StepIndex};
use super::upload::{catalog_failure, check_author, check_author_again, database_error};
use crate::dal::unified::DAL;
use crate::dal::unified::models::NewPackageArtifact;
use crate::dal::unified::package_catalog::{CatalogFailure, CatalogRows, NAMESPACE, PackageIndex};
use crate::database::WriteTransaction;
use crate::database::schema::unified::{package_artifacts, package_providers, workflow_packages};
use crate::database::universal_types::{
    UniversalBinary, UniversalBool, UniversalTimestamp, UniversalUuid,
};
use crate::registry::error::RegistryError;
use crate::registry::traits::RegistryStorage;
use crate::registry::types::WorkflowMetadata;
use crate::security::AuthorTrust;

/// The source of a package version, with its author checked.
#[derive(Debug, Clone)]
pub struct FetchedSource {
    /// The metadata of the version in the registry.
    pub metadata: WorkflowMetadata,
    /// The folder with the files.
    pub dir: PathBuf,
}

/// What a build writes to the row of its version.
pub(super) struct BuiltRow {
    /// The library. Empty for a Python package.
    pub compiled: UniversalBinary,
    /// The `metadata` JSON. `None`: the row keeps its own.
    pub metadata: Option<String>,
    /// The metadata document and its format version.
    pub document: Option<(String, i32)>,
    pub plugin_interface: Option<i32>,
}

/// What [`WorkflowRegistryImpl::store_build`] does with a build.
pub(super) enum StoreBuild {
    /// The build of a claimed row. The version goes into service.
    Finish(BuiltRow),
    /// The rebuild of a version in service, for a new plugin interface. It
    /// takes the place of each build of the version.
    Replace(BuiltRow),
    /// A build for one more target of a version in service.
    Target(NewPackageArtifact),
}

impl StoreBuild {
    fn library(&self) -> &UniversalBinary {
        match self {
            Self::Finish(row) | Self::Replace(row) => &row.compiled,
            Self::Target(artifact) => &artifact.compiled_data,
        }
    }
}

/// The rows of a build, on the connection of an open transaction. Each step gives
/// `false`, and the version does not change, when the row is not in the state for
/// it.
trait BuildRows {
    fn finish_row(
        &mut self,
        id: UniversalUuid,
        row: &BuiltRow,
        now: UniversalTimestamp,
    ) -> QueryResult<bool>;

    fn replace_row(
        &mut self,
        id: UniversalUuid,
        row: &BuiltRow,
        now: UniversalTimestamp,
    ) -> QueryResult<bool>;

    fn store_target(
        &mut self,
        id: UniversalUuid,
        artifact: &NewPackageArtifact,
    ) -> QueryResult<bool>;
}

/// The columns that each build of a version writes.
macro_rules! built_columns {
    ($row:expr, $now:expr) => {{
        let row: &BuiltRow = $row;
        // A build with no document leaves the row "not described": a document
        // of an earlier build of the row does not describe the new bytes.
        let document = row.document.as_ref();
        (
            workflow_packages::compiled_data.eq(Some(&row.compiled)),
            workflow_packages::compiled_at.eq(Some($now)),
            row.metadata
                .as_ref()
                .map(|json| workflow_packages::metadata.eq(json)),
            workflow_packages::metadata_document.eq(document.map(|(json, _)| json)),
            workflow_packages::metadata_document_version.eq(document.map(|(_, v)| *v)),
            workflow_packages::describe_error.eq(None::<String>),
            workflow_packages::plugin_interface_version.eq(row.plugin_interface),
            // CLOACINA-T-1085: a finished build needs nothing.
            workflow_packages::needs_new_build.eq(None::<String>),
        )
    }};
}

macro_rules! impl_build_rows {
    ($connection:ty) => {
        impl BuildRows for $connection {
            /// CLOACINA-T-1018: the swap. The row becomes `success`, and the
            /// version in service retires. Until here the old version was in
            /// service and loaded. A failed build never gets here.
            fn finish_row(
                &mut self,
                id: UniversalUuid,
                row: &BuiltRow,
                now: UniversalTimestamp,
            ) -> QueryResult<bool> {
                let stored = workflow_packages::table.find(id);
                // A no-change write first: on PostgreSQL it locks the row before
                // the read, so a resume cannot come in between (CLOACINA-T-1698),
                // and a second compiler cannot end the same build.
                diesel::update(stored)
                    .set(workflow_packages::updated_at.eq(workflow_packages::updated_at))
                    .execute(self)?;
                let building = workflow_packages::table
                    .filter(workflow_packages::id.eq(id))
                    .filter(workflow_packages::build_status.eq("building"));
                // Only a live claim may swap: `building` and not superseded.
                // A candidate that a newer upload or an activation replaced
                // is superseded, so its late build cannot become active.
                let name: Option<String> = building
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .select(workflow_packages::package_name)
                    .first(self)
                    .optional()?;
                let Some(name) = name else {
                    // CLOACINA-T-1173: a build that a newer version
                    // superseded while it ran ends `skipped`, not `building`
                    // (which the stale sweeper would put back to `pending`).
                    diesel::update(building)
                        .set((
                            workflow_packages::build_status.eq(BUILD_SKIPPED),
                            workflow_packages::build_error.eq(Some(SKIPPED_WHILE_BUILDING)),
                            workflow_packages::build_claimed_at.eq(None::<UniversalTimestamp>),
                            workflow_packages::updated_at.eq(now),
                        ))
                        .execute(self)?;
                    return Ok(false);
                };
                // Retire the active row first: the unique index allows one
                // active row per name.
                let active = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&name))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .filter(workflow_packages::id.ne(id));
                let replaced: Option<UniversalUuid> = active
                    .select(workflow_packages::id)
                    .first(self)
                    .optional()?;
                diesel::update(active)
                    .set((
                        workflow_packages::superseded.eq(UniversalBool(true)),
                        workflow_packages::updated_at.eq(now),
                    ))
                    .execute(self)?;
                diesel::update(stored)
                    .set((
                        built_columns!(row, now),
                        workflow_packages::build_status.eq("success"),
                        workflow_packages::build_error.eq(None::<String>),
                        // CLOACINA-T-1665: no server has tried this build.
                        workflow_packages::load_error.eq(None::<String>),
                    ))
                    .execute(self)?;
                if let Some(replaced) = replaced {
                    copy_pause!(self, replaced, id);
                }
                Ok(true)
            }

            /// CLOACINA-T-1085: the version stays in service. Its builds for
            /// other targets go, because they have the old interface. The
            /// compiler of each target builds them again.
            fn replace_row(
                &mut self,
                id: UniversalUuid,
                row: &BuiltRow,
                now: UniversalTimestamp,
            ) -> QueryResult<bool> {
                let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
                let in_service = workflow_packages::table
                    .filter(workflow_packages::id.eq(id))
                    .filter(workflow_packages::build_status.eq("success"))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)));
                let version: Option<(String, String)> = diesel::update(in_service)
                    .set((
                        built_columns!(row, now),
                        workflow_packages::updated_at.eq(now),
                        workflow_packages::interface_checked_for.eq(Some(current)),
                        workflow_packages::fetch_failures.eq(0),
                        workflow_packages::fetch_retry_at.eq(None::<UniversalTimestamp>),
                    ))
                    .returning((workflow_packages::package_name, workflow_packages::version))
                    .get_result(self)
                    .optional()?;
                let Some((name, version)) = version else {
                    return Ok(false);
                };
                diesel::delete(
                    package_artifacts::table
                        .filter(package_artifacts::package_name.eq(&name))
                        .filter(package_artifacts::version.eq(&version)),
                )
                .execute(self)?;
                diesel::delete(
                    package_providers::table
                        .filter(package_providers::package_name.eq(&name))
                        .filter(package_providers::version.eq(&version))
                        .filter(package_providers::target_triple.is_not_null()),
                )
                .execute(self)?;
                Ok(true)
            }

            /// CLOACINA-T-0780: the build takes the place of an earlier one for
            /// the same target.
            fn store_target(
                &mut self,
                id: UniversalUuid,
                artifact: &NewPackageArtifact,
            ) -> QueryResult<bool> {
                // A version that went away during its build gets nothing.
                let built = workflow_packages::table
                    .filter(workflow_packages::id.eq(id))
                    .filter(workflow_packages::build_status.eq("success"));
                if !diesel::select(diesel::dsl::exists(built)).get_result::<bool>(self)? {
                    return Ok(false);
                }
                diesel::delete(
                    package_artifacts::table
                        .filter(package_artifacts::package_name.eq(&artifact.package_name))
                        .filter(package_artifacts::version.eq(&artifact.version))
                        .filter(package_artifacts::target_triple.eq(&artifact.target_triple))
                        .filter(package_artifacts::tenant_id.is_null()),
                )
                .execute(self)?;
                diesel::insert_into(package_artifacts::table)
                    .values(artifact)
                    .execute(self)?;
                Ok(true)
            }
        }
    };
}

#[cfg(feature = "postgres")]
impl_build_rows!(diesel::PgConnection);
#[cfg(feature = "sqlite")]
impl_build_rows!(diesel::SqliteConnection);

/// What the index does for the store of a build.
///
/// The catalog refuses a second build for the same platform and ABI version. A
/// rebuild from the same source can give different bytes, and it must take the
/// place of the first one. So `resolve` hides the builds from the catalog, and
/// `add_build` replaces.
#[derive(Clone)]
struct BuildSteps {
    dal: DAL,
    trust: AuthorTrust,
    row: UniversalUuid,
    digest: [u8; 32],
    signature: Option<Vec<u8>>,
    store: Arc<StoreBuild>,
    stored: Arc<AtomicBool>,
    failure: Failure,
}

impl BuildSteps {
    /// Everything that a build changes, in one transaction. `build` is `None` for
    /// a package with no library.
    async fn write(&self, id: &PackageId, build: Option<&Build>) -> Result<(), RegistryError> {
        // A revoke can come during the build.
        check_author_again(&self.trust, &self.digest, self.signature.as_deref()).await?;
        let (id, build) = (id.clone(), build.cloned());
        let (row, store, dal) = (self.row, self.store.clone(), &self.dal);
        let now = UniversalTimestamp::now();
        let stored: Result<bool, CatalogFailure> = crate::interact_on_backend!(dal, |conn| {
            conn.write_transaction::<_, CatalogFailure, _>(|tx| {
                // First: an upload locks the package before its rows.
                tx.lock_package(&id.namespace, &id.name)?;
                let stored = match &*store {
                    StoreBuild::Finish(built) => tx.finish_row(row, built, now)?,
                    StoreBuild::Replace(built) => tx.replace_row(row, built, now)?,
                    StoreBuild::Target(artifact) => tx.store_target(row, artifact)?,
                };
                if stored {
                    if let Some(build) = &build {
                        let only = matches!(&*store, StoreBuild::Replace(_));
                        tx.replace_version_build(&id, build, only)?;
                    }
                    tx.copy_active_version(id.name.as_str())?;
                }
                Ok(stored)
            })
        });
        self.stored
            .store(stored.map_err(catalog_failure)?, Ordering::Relaxed);
        Ok(())
    }
}

#[async_trait]
impl IndexSteps for BuildSteps {
    async fn resolve(
        &self,
        plain: &PackageIndex,
        namespace: &Name,
        name: &Name,
        version: Option<&Name>,
    ) -> Result<Entry, CatalogError> {
        use fidius_catalog::CatalogIndex;
        let mut entry = plain.resolve(namespace, name, version).await?;
        entry.builds.clear();
        Ok(entry)
    }

    async fn add_build(
        &self,
        _: &PackageIndex,
        id: &PackageId,
        build: &Build,
    ) -> Result<(), CatalogError> {
        self.write(id, Some(build))
            .await
            .map_err(|e| self.failure.set(e))
    }
}

/// A version in the registry and in the catalog.
struct Version {
    metadata: WorkflowMetadata,
    entry: Entry,
    signature: Option<Vec<u8>>,
}

impl<S: RegistryStorage> WorkflowRegistryImpl<S> {
    /// The version of a row. A replaced row has none.
    async fn version(&self, package_id: Uuid) -> Result<Version, RegistryError> {
        let row = self.inspect_package_by_id(package_id).await?;
        let metadata = row
            .ok_or_else(|| {
                RegistryError::Internal(format!(
                    "package {package_id} is not in the registry, or a newer version replaced it"
                ))
            })?
            .metadata;
        let stored = self
            .stored_entry(&metadata.package_name, &metadata.version)
            .await?;
        let (entry, signature) = stored.ok_or_else(|| RegistryError::VersionBeforeCatalog {
            package_name: metadata.package_name.clone(),
            version: metadata.version.clone(),
        })?;
        Ok(Version {
            metadata,
            entry,
            signature,
        })
    }

    /// The version, when its author has the trust now.
    async fn authored_version(&self, package_id: Uuid) -> Result<Version, RegistryError> {
        let version = self.version(package_id).await?;
        check_author(
            &self.author_trust,
            version.entry.digest.as_bytes(),
            version.signature.as_deref(),
        )
        .await?;
        Ok(version)
    }

    /// A catalog with the blobs of this registry. `cache` stays empty: it loads
    /// nothing.
    fn catalog(&self, cache: PathBuf) -> CatalogBuilder {
        Catalog::builder()
            .namespace(NAMESPACE)
            .blobs(self.storage.clone())
            .cache(cache)
            .unpack_options(cloacina_workflow_plugin::unpack_limit::unpack_options())
    }

    /// Checks who signed a package, before code of the package runs.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::AuthorRefused`] when the signature is missing or
    /// does not count. Returns [`RegistryError::VersionBeforeCatalog`] for a
    /// version that a release before 0.16.0 stored. Returns an error when the
    /// package is not in the registry, and when a read fails.
    pub async fn check_package_author(&self, package_id: Uuid) -> Result<(), RegistryError> {
        self.authored_version(package_id).await.map(drop)
    }

    /// Gets the source of a package for a build, in a new folder in `dest`.
    ///
    /// It checks the author first. Then the catalog checks the files against the
    /// digest that the author signed, before the folder has its name.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::check_package_author`]. Returns
    /// [`RegistryError::Storage`] when the archive is missing or has other files.
    pub async fn fetch_source(
        &self,
        package_id: Uuid,
        dest: &Path,
    ) -> Result<FetchedSource, RegistryError> {
        let version = self.authored_version(package_id).await?;
        let keys = self.author_trust.verifying_keys().await;
        let catalog = self
            .catalog(dest.join("cache"))
            .index(PackageIndex::new(self.database.clone()))
            .author_keys(keys.map_err(|e| RegistryError::Internal(e.to_string()))?)
            // The check above refuses a package with no signature when this
            // registry requires one.
            .allow_unsigned()
            .build()?;
        let id = &version.entry.id;
        let source = catalog.fetch(id.name.as_str(), id.version.as_str(), dest);
        Ok(FetchedSource {
            dir: source.await?.dir,
            metadata: version.metadata,
        })
    }

    /// Signs a build and stores it, see [`StoreBuild`]. Gives `false`, and the
    /// version does not change, when its row is not in the state for the build.
    pub(super) async fn store_build(
        &self,
        package_id: Uuid,
        platform: &str,
        store: StoreBuild,
    ) -> Result<bool, RegistryError> {
        let (entry, signature) = self.entry_of_row(package_id).await?;
        let library = store.library().as_slice().to_vec();
        let steps = BuildSteps {
            dal: self.dal(),
            trust: self.author_trust.clone(),
            row: UniversalUuid(package_id),
            digest: *entry.digest.as_bytes(),
            signature,
            store: Arc::new(store),
            stored: Arc::default(),
            failure: Failure::default(),
        };
        if library.is_empty() {
            steps.write(&entry.id, None).await?;
            return Ok(steps.stored.load(Ordering::Relaxed));
        }
        let signer = self.builder_key.as_ref().map(|key| key.signing_key());
        let mut catalog = self
            .catalog(std::env::temp_dir())
            .index(StepIndex::new(&self.database, steps.clone()))
            // The catalog checks the signature that it made.
            .builder_keys(signer.map(|key| -> VerifyingKey { key.verifying_key() }));
        if !self.author_trust.required {
            catalog = catalog.allow_unsigned();
        }
        let build = NewBuild {
            library: library.into(),
            source_digest: entry.digest,
            platform: platform.to_string(),
            abi_version: fidius_core::descriptor::ABI_VERSION,
        };
        let added = match catalog.build() {
            Ok(catalog) => {
                let (name, version) = (entry.id.name.as_str(), entry.id.version.as_str());
                let signer = signer.map(|key| key as &dyn Signer);
                catalog.add_build(name, version, build, signer).await
            }
            Err(e) => Err(e),
        };
        added.map_err(|e| match (steps.failure.take(), e) {
            (Some(error), _) => error,
            (None, CatalogError::NoKeys) => RegistryError::Internal(
                "this registry requires signatures, and it has no builder key to sign the build"
                    .to_string(),
            ),
            (None, e) => e.into(),
        })?;
        Ok(steps.stored.load(Ordering::Relaxed))
    }

    /// The entry of a row in each state, and the signature of its author.
    async fn entry_of_row(
        &self,
        package_id: Uuid,
    ) -> Result<(Entry, Option<Vec<u8>>), RegistryError> {
        let (row, dal) = (UniversalUuid(package_id), self.dal());
        let (name, version): (String, String) = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .find(row)
                .select((workflow_packages::package_name, workflow_packages::version))
                .first(conn)
        })
        .map_err(database_error)?;
        self.stored_entry(&name, &version)
            .await?
            .ok_or(RegistryError::VersionBeforeCatalog {
                package_name: name,
                version,
            })
    }

    /// Stores the build of a version in service for one more target
    /// (CLOACINA-T-0780). This process must run on that target. It takes the
    /// place of an earlier build for the same target. Gives `false` when the
    /// version has no build in service.
    ///
    /// # Errors
    ///
    /// Returns [`RegistryError::AuthorRefused`] when a revoke took the trust from
    /// the author. Returns an error when the signature or a write fails.
    pub async fn store_target_build(
        &self,
        package_id: Uuid,
        target: &str,
        library: Vec<u8>,
    ) -> Result<bool, RegistryError> {
        let (entry, _) = self.entry_of_row(package_id).await?;
        let artifact = NewPackageArtifact {
            id: UniversalUuid::new_v4(),
            package_name: entry.id.name.to_string(),
            version: entry.id.version.to_string(),
            tenant_id: None,
            target_triple: target.to_string(),
            content_hash: crate::crypto::compute_package_hash(&library),
            compiled_data: UniversalBinary::new(library),
            created_at: UniversalTimestamp::now(),
        };
        self.store_build(package_id, PLATFORM, StoreBuild::Target(artifact))
            .await
    }
}

#[cfg(test)]
mod tests;
