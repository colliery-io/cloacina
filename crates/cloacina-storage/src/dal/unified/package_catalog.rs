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

//! The storage of the package catalog of fidius in the tables of Cloacina
//! (CLOACINA-T-1777, CLOACINA-D-0029), on PostgreSQL and on SQLite.
//!
//! - [`PackageIndex`] keeps the versions and their builds in
//!   `catalog_packages` and `catalog_versions`.
//! - [`PackageBlobStore`] keeps the bytes in `workflow_registry`.
//! - [`CatalogRows`] has the steps that change the catalog, on an open
//!   transaction. A caller that must change a row of `workflow_packages` in
//!   the same transaction uses it in a [`CatalogIndex`] of its own.
//!
//! PostgreSQL has one catalog for each tenant schema: the `search_path` of the
//! database selects the tables. A row of `workflow_registry` with no digest is
//! an archive that the catalog did not store. The catalog does not see it.

use std::collections::BTreeSet;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use diesel::prelude::*;
use diesel::sql_types::Nullable;
use fidius_catalog::{
    BlobRef, BlobStore, Build, CatalogError, CatalogIndex, Digest, Entry, Listed, Name, Package,
    PackageId, Published, Versioning,
};

use super::DAL;
use crate::database::schema::unified::{
    catalog_packages, catalog_versions, workflow_packages, workflow_registry,
};
use crate::database::universal_types::{
    DbTimestamp, UniversalBinary, UniversalBool, UniversalTimestamp, UniversalUuid,
};
use crate::database::{BackendType, Database, WriteTransaction};

/// The namespace of each package of cloacina. A tenant has its own tables, so
/// the namespace separates nothing.
pub const NAMESPACE: &str = "cloacina";

/// The condition that a row of `workflow_packages` has an entry in the
/// catalog. A row without one is from a release before 0.16.0, and does not
/// run (CLOACINA-T-1782).
#[diesel::dsl::auto_type(no_type_alias)]
pub fn in_catalog() -> _ {
    let namespace: &'static str = NAMESPACE;
    diesel::dsl::exists(
        catalog_versions::table
            .filter(catalog_versions::namespace.eq(namespace))
            .filter(catalog_versions::name.eq(workflow_packages::package_name))
            .filter(catalog_versions::version.eq(workflow_packages::version)),
    )
}

/// Why a step of the catalog failed.
#[derive(Debug, thiserror::Error)]
pub enum CatalogFailure {
    /// The catalog refuses the step.
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    /// The database failed.
    #[error(transparent)]
    Database(#[from] diesel::result::Error),
}

impl CatalogFailure {
    /// The error for the catalog. `action` says what the step tried to do.
    fn into_error(self, action: &str) -> CatalogError {
        match self {
            Self::Catalog(e) => e,
            Self::Database(e) => CatalogError::storage(action, e),
        }
    }
}

/// A row of `catalog_versions`, as [`CatalogRows`] reads it.
#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = catalog_versions)]
pub struct CatalogVersion {
    namespace: String,
    name: String,
    version: String,
    entry: String,
    active: UniversalBool,
}

impl CatalogVersion {
    fn read(&self) -> Result<Entry, String> {
        let name = |name: &str| Name::new(name).map_err(|e| e.to_string());
        let id = PackageId {
            namespace: name(&self.namespace)?,
            name: name(&self.name)?,
            version: name(&self.version)?,
        };
        let stored = serde_json::from_str(&self.entry).map_err(|e| e.to_string())?;
        Entry::from_stored(stored, &id)
    }

    /// The entry of the version.
    ///
    /// # Errors
    ///
    /// Returns `CatalogError::BrokenEntry` when nobody can read the entry.
    pub fn entry(&self) -> Result<Entry, CatalogError> {
        self.read().map_err(|reason| CatalogError::BrokenEntry {
            namespace: self.namespace.clone(),
            name: format!("{}@{}", self.name, self.version),
            reason,
        })
    }

    fn listed(self) -> Listed {
        Listed {
            entry: self.read(),
            name: self.name,
            version: Some(self.version),
            active: self.active.into(),
        }
    }
}

fn to_text(entry: &Entry) -> Result<String, CatalogError> {
    serde_json::to_string(entry).map_err(|e| CatalogError::storage("write an entry", e))
}

fn read_versioning(
    namespace: &Name,
    name: &Name,
    scheme: String,
    strict: UniversalBool,
) -> Result<Versioning, CatalogError> {
    let scheme = serde_json::from_value(scheme.into()).map_err(|e| CatalogError::BrokenEntry {
        namespace: namespace.to_string(),
        name: name.to_string(),
        reason: format!("its version scheme: {e}"),
    })?;
    Ok(Versioning {
        scheme,
        strict: strict.into(),
    })
}

/// The steps of the catalog on the connection of an open transaction
/// ([`WriteTransaction`]). The caller must roll back after an error.
///
/// Each step that changes a package locks its row in `catalog_packages` until
/// the transaction ends. So two changes of one package run one after the other.
pub trait CatalogRows {
    /// Locks a package, and gives its version rules. A package with no row
    /// gets one, with the default rules.
    ///
    /// # Errors
    ///
    /// Returns an error when nobody can read the rules, or when the database fails.
    fn lock_package(&mut self, namespace: &Name, name: &Name)
    -> Result<Versioning, CatalogFailure>;

    /// Fails when the package has no version. A removed version does not count.
    ///
    /// # Errors
    ///
    /// Returns `CatalogError::PackageNotFound`, or an error when the database fails.
    fn require_package(&mut self, namespace: &Name, name: &Name) -> Result<(), CatalogFailure>;

    /// The row of a version. A removed version does not count.
    ///
    /// # Errors
    ///
    /// Returns `CatalogError::VersionNotFound`, `CatalogError::PackageNotFound`,
    /// or an error when the database fails.
    fn require_version(&mut self, id: &PackageId) -> Result<CatalogVersion, CatalogFailure>;

    /// Adds a version, by the rules of [`CatalogIndex::publish`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`CatalogIndex::publish`].
    fn publish_version(&mut self, entry: &Entry) -> Result<Published, CatalogFailure>;

    /// Adds a build to a version, by the rules of [`Entry::add_build`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`CatalogIndex::add_build`].
    fn add_version_build(&mut self, id: &PackageId, build: &Build) -> Result<(), CatalogFailure>;

    /// Adds a build to a version, in the place of its build for the same
    /// platform and ABI version. With `only`, it is the only build of the version
    /// after this. The bytes of a replaced build stay until a prune.
    ///
    /// The index of the catalog refuses a second build ([`Entry::add_build`]).
    /// A rebuild from the same source does not always give the same bytes, and it
    /// must replace the build in one step.
    ///
    /// # Errors
    ///
    /// Returns an error when the version does not exist, when nobody can read its
    /// entry, or when the database fails.
    fn replace_version_build(
        &mut self,
        id: &PackageId,
        build: &Build,
        only: bool,
    ) -> Result<(), CatalogFailure>;

    /// Sets the active version of a package. `None`: the package has none.
    ///
    /// # Errors
    ///
    /// Returns an error when the package or the version does not exist, when
    /// nobody can read the entry, or when the database fails.
    fn set_active_version(
        &mut self,
        namespace: &Name,
        name: &Name,
        version: Option<&Name>,
    ) -> Result<(), CatalogFailure>;

    /// Removes a version, by the rules of [`CatalogIndex::remove`].
    ///
    /// # Errors
    ///
    /// Returns the errors of [`CatalogIndex::remove`].
    fn remove_version(&mut self, id: &PackageId) -> Result<(), CatalogFailure>;

    /// Gives a version a different archive of the same files. The author signs
    /// the files, and the signature is in the archive. So a new signature gives
    /// a new archive.
    ///
    /// # Errors
    ///
    /// Returns an error when the version does not exist, when nobody can read its
    /// entry, or when the database fails.
    fn set_archive(&mut self, id: &PackageId, archive: BlobRef) -> Result<(), CatalogFailure>;

    /// Locks a package of the [`NAMESPACE`] of cloacina, when the catalog has it.
    /// A transaction that changes rows of `workflow_packages` and then calls
    /// [`Self::copy_active_version`] calls it first: an upload and a build lock in
    /// this order.
    ///
    /// # Errors
    ///
    /// Returns an error when the database fails.
    fn lock_published(&mut self, name: &str) -> QueryResult<()>;

    /// Makes the version in service the active version of the catalog. That is
    /// the row of `workflow_packages` with a build and no newer version in its
    /// place. With no such row, or with no entry for it, the package has no
    /// active version.
    ///
    /// # Errors
    ///
    /// Returns an error when the database fails.
    fn copy_active_version(&mut self, name: &str) -> QueryResult<()>;

    /// The row of `workflow_registry` with the bytes of `digest`, if the
    /// database has them.
    ///
    /// # Errors
    ///
    /// Returns an error when the database fails.
    fn archive_row(&mut self, digest: &Digest) -> QueryResult<Option<UniversalUuid>>;

    /// Deletes what the catalog knows of a package version in the
    /// [`NAMESPACE`] of cloacina, so that its number is free again. It also
    /// deletes the rows of `archives` that the catalog did not store. The
    /// bytes of a stored digest stay for [`BlobStore::delete_older`].
    ///
    /// # Errors
    ///
    /// Returns an error when the database fails.
    fn delete_version(
        &mut self,
        name: &str,
        version: &str,
        archives: &[UniversalUuid],
    ) -> QueryResult<()>;
}

/// The rows of a package, without the removed versions.
macro_rules! versions_of {
    ($namespace:expr_2021, $name:expr_2021) => {
        catalog_versions::table
            .filter(catalog_versions::namespace.eq($namespace.as_str()))
            .filter(catalog_versions::name.eq($name.as_str()))
            .filter(catalog_versions::removed.eq(UniversalBool(false)))
    };
}

/// The write of a changed entry, for the steps of [`CatalogRows`].
trait WriteEntry {
    fn write_entry(&mut self, entry: &Entry) -> Result<(), CatalogFailure>;
}

macro_rules! impl_catalog_rows {
    ($connection:ty) => {
        impl WriteEntry for $connection {
            fn write_entry(&mut self, entry: &Entry) -> Result<(), CatalogFailure> {
                let id = &entry.id;
                diesel::update(
                    versions_of!(id.namespace, id.name)
                        .filter(catalog_versions::version.eq(id.version.as_str())),
                )
                .set(catalog_versions::entry.eq(to_text(entry)?))
                .execute(self)?;
                Ok(())
            }
        }

        impl CatalogRows for $connection {
            fn lock_package(
                &mut self,
                namespace: &Name,
                name: &Name,
            ) -> Result<Versioning, CatalogFailure> {
                let default = Versioning::default();
                let (scheme, strict) = diesel::insert_into(catalog_packages::table)
                    .values((
                        catalog_packages::namespace.eq(namespace.as_str()),
                        catalog_packages::name.eq(name.as_str()),
                        catalog_packages::scheme.eq(default.scheme.to_string()),
                        catalog_packages::strict.eq(UniversalBool(default.strict)),
                    ))
                    .on_conflict((catalog_packages::namespace, catalog_packages::name))
                    .do_update()
                    // No change. On PostgreSQL it locks the row, and it gives
                    // the rules that the other client committed.
                    .set(catalog_packages::scheme.eq(catalog_packages::scheme))
                    .returning((catalog_packages::scheme, catalog_packages::strict))
                    .get_result(self)?;
                Ok(read_versioning(namespace, name, scheme, strict)?)
            }

            fn require_package(
                &mut self,
                namespace: &Name,
                name: &Name,
            ) -> Result<(), CatalogFailure> {
                let versions = versions_of!(namespace, name);
                if diesel::select(diesel::dsl::exists(versions)).get_result(self)? {
                    return Ok(());
                }
                Err(CatalogError::PackageNotFound {
                    name: name.to_string(),
                }
                .into())
            }

            fn require_version(
                &mut self,
                id: &PackageId,
            ) -> Result<CatalogVersion, CatalogFailure> {
                let found = versions_of!(id.namespace, id.name)
                    .filter(catalog_versions::version.eq(id.version.as_str()))
                    .select(CatalogVersion::as_select())
                    .first(self)
                    .optional()?;
                if let Some(version) = found {
                    return Ok(version);
                }
                self.require_package(&id.namespace, &id.name)?;
                Err(CatalogError::VersionNotFound {
                    name: id.name.to_string(),
                    version: id.version.to_string(),
                }
                .into())
            }

            fn publish_version(&mut self, entry: &Entry) -> Result<Published, CatalogFailure> {
                entry.check()?;
                let id = &entry.id;
                let versioning = self.lock_package(&id.namespace, &id.name)?;
                let versions: Vec<(String, UniversalBool)> = catalog_versions::table
                    .filter(catalog_versions::namespace.eq(id.namespace.as_str()))
                    .filter(catalog_versions::name.eq(id.name.as_str()))
                    .select((catalog_versions::version, catalog_versions::removed))
                    .load(self)?;
                let with_removed = |removed: bool| {
                    let versions = versions.iter().filter(move |v| v.1.is_true() == removed);
                    versions.map(|v| v.0.as_str())
                };
                if with_removed(false).any(|v| v == id.version.as_str()) {
                    let existing = self.require_version(id)?.entry()?;
                    if existing.digest == entry.digest {
                        return Ok(Published::Existing);
                    }
                    return Err(CatalogError::VersionExists {
                        id: Box::new(id.clone()),
                        published: existing.digest,
                        offered: entry.digest,
                    }
                    .into());
                }
                versioning.check_new(id, with_removed(false), with_removed(true))?;
                diesel::insert_into(catalog_versions::table)
                    .values((
                        catalog_versions::namespace.eq(id.namespace.as_str()),
                        catalog_versions::name.eq(id.name.as_str()),
                        catalog_versions::version.eq(id.version.as_str()),
                        catalog_versions::entry.eq(to_text(entry)?),
                    ))
                    .execute(self)?;
                Ok(Published::New)
            }

            fn add_version_build(
                &mut self,
                id: &PackageId,
                build: &Build,
            ) -> Result<(), CatalogFailure> {
                self.lock_package(&id.namespace, &id.name)?;
                let mut entry = self.require_version(id)?.entry()?;
                if entry.add_build(build)? {
                    self.write_entry(&entry)?;
                }
                Ok(())
            }

            fn replace_version_build(
                &mut self,
                id: &PackageId,
                build: &Build,
                only: bool,
            ) -> Result<(), CatalogFailure> {
                self.lock_package(&id.namespace, &id.name)?;
                let mut entry = self.require_version(id)?.entry()?;
                entry.builds.retain(|old| {
                    !only
                        && (old.platform != build.platform || old.abi_version != build.abi_version)
                });
                entry.builds.push(build.clone());
                self.write_entry(&entry)
            }

            fn set_active_version(
                &mut self,
                namespace: &Name,
                name: &Name,
                version: Option<&Name>,
            ) -> Result<(), CatalogFailure> {
                self.lock_package(namespace, name)?;
                match version {
                    Some(version) => {
                        let id = PackageId {
                            namespace: namespace.clone(),
                            name: name.clone(),
                            version: version.clone(),
                        };
                        self.require_version(&id)?.entry()?;
                    }
                    None => self.require_package(namespace, name)?,
                }
                diesel::update(
                    versions_of!(namespace, name)
                        .filter(catalog_versions::active.eq(UniversalBool(true))),
                )
                .set(catalog_versions::active.eq(UniversalBool(false)))
                .execute(self)?;
                if let Some(version) = version {
                    diesel::update(
                        versions_of!(namespace, name)
                            .filter(catalog_versions::version.eq(version.as_str())),
                    )
                    .set(catalog_versions::active.eq(UniversalBool(true)))
                    .execute(self)?;
                }
                Ok(())
            }

            fn remove_version(&mut self, id: &PackageId) -> Result<(), CatalogFailure> {
                self.lock_package(&id.namespace, &id.name)?;
                if self.require_version(id)?.active.is_true() {
                    return Err(CatalogError::VersionActive {
                        id: Box::new(id.clone()),
                    }
                    .into());
                }
                diesel::update(
                    versions_of!(id.namespace, id.name)
                        .filter(catalog_versions::version.eq(id.version.as_str())),
                )
                .set(catalog_versions::removed.eq(UniversalBool(true)))
                .execute(self)?;
                Ok(())
            }

            fn set_archive(
                &mut self,
                id: &PackageId,
                archive: BlobRef,
            ) -> Result<(), CatalogFailure> {
                self.lock_package(&id.namespace, &id.name)?;
                let mut entry = self.require_version(id)?.entry()?;
                entry.archive = archive;
                self.write_entry(&entry)
            }

            fn lock_published(&mut self, name: &str) -> QueryResult<()> {
                diesel::update(catalog_packages::table.find((NAMESPACE, name)))
                    .set(catalog_packages::scheme.eq(catalog_packages::scheme))
                    .execute(self)?;
                Ok(())
            }

            fn copy_active_version(&mut self, name: &str) -> QueryResult<()> {
                let in_service: Option<String> = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(name))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .select(workflow_packages::version)
                    .first(self)
                    .optional()?;
                let versions = catalog_versions::table
                    .filter(catalog_versions::namespace.eq(NAMESPACE))
                    .filter(catalog_versions::name.eq(name));
                // First: the unique index allows one active version of a package.
                diesel::update(versions.filter(catalog_versions::active.eq(UniversalBool(true))))
                    .set(catalog_versions::active.eq(UniversalBool(false)))
                    .execute(self)?;
                if let Some(version) = in_service {
                    diesel::update(
                        versions
                            .filter(catalog_versions::version.eq(version))
                            .filter(catalog_versions::removed.eq(UniversalBool(false))),
                    )
                    .set(catalog_versions::active.eq(UniversalBool(true)))
                    .execute(self)?;
                }
                Ok(())
            }

            fn archive_row(&mut self, digest: &Digest) -> QueryResult<Option<UniversalUuid>> {
                workflow_registry::table
                    .filter(workflow_registry::digest.eq(digest.to_string()))
                    .select(workflow_registry::id)
                    .first(self)
                    .optional()
            }

            fn delete_version(
                &mut self,
                name: &str,
                version: &str,
                archives: &[UniversalUuid],
            ) -> QueryResult<()> {
                diesel::delete(
                    catalog_versions::table
                        .filter(catalog_versions::namespace.eq(NAMESPACE))
                        .filter(catalog_versions::name.eq(name))
                        .filter(catalog_versions::version.eq(version)),
                )
                .execute(self)?;
                diesel::delete(
                    workflow_registry::table
                        .filter(workflow_registry::id.eq_any(archives))
                        .filter(workflow_registry::digest.is_null()),
                )
                .execute(self)?;
                Ok(())
            }
        }
    };
}

#[cfg(feature = "postgres")]
impl_catalog_rows!(diesel::PgConnection);
#[cfg(feature = "sqlite")]
impl_catalog_rows!(diesel::SqliteConnection);

/// The index of the catalog: which packages and versions exist.
#[derive(Debug, Clone)]
pub struct PackageIndex {
    dal: DAL,
}

impl PackageIndex {
    /// The index in the schema of `database`.
    pub fn new(database: Database) -> Self {
        Self {
            dal: DAL::new(database),
        }
    }
}

/// Runs `$body` on a connection of `$self`, and gives its error to the catalog.
macro_rules! run {
    ($self:ident, $action:literal, |$conn:ident| $body:expr_2021) => {{
        let result: Result<_, CatalogFailure> =
            crate::interact_on_backend!($self.dal, |$conn| $body);
        result.map_err(|e| e.into_error($action))
    }};
}

#[async_trait]
impl CatalogIndex for PackageIndex {
    async fn publish(&self, entry: &Entry) -> Result<Published, CatalogError> {
        let entry = entry.clone();
        run!(self, "publish a version", |conn| conn
            .write_transaction(|tx| tx.publish_version(&entry)))
    }

    async fn add_build(&self, id: &PackageId, build: &Build) -> Result<(), CatalogError> {
        let (id, build) = (id.clone(), build.clone());
        run!(self, "add a build", |conn| conn
            .write_transaction(|tx| tx.add_version_build(&id, &build)))
    }

    async fn list(&self, namespace: &Name) -> Result<Vec<Listed>, CatalogError> {
        let namespace = namespace.to_string();
        let versions: Vec<CatalogVersion> = run!(self, "list the versions", |conn| {
            Ok(catalog_versions::table
                .filter(catalog_versions::namespace.eq(namespace))
                .filter(catalog_versions::removed.eq(UniversalBool(false)))
                .order((catalog_versions::name, catalog_versions::version))
                .select(CatalogVersion::as_select())
                .load(conn)?)
        })?;
        Ok(versions.into_iter().map(CatalogVersion::listed).collect())
    }

    async fn resolve(
        &self,
        namespace: &Name,
        name: &Name,
        version: Option<&Name>,
    ) -> Result<Entry, CatalogError> {
        let (namespace, name, version) = (namespace.clone(), name.clone(), version.cloned());
        run!(self, "resolve a version", |conn| {
            if let Some(version) = version {
                let id = PackageId {
                    namespace,
                    name,
                    version,
                };
                return Ok(conn.require_version(&id)?.entry()?);
            }
            let active = versions_of!(namespace, name)
                .filter(catalog_versions::active.eq(UniversalBool(true)))
                .select(CatalogVersion::as_select())
                .first(conn)
                .optional()?;
            if let Some(active) = active {
                return Ok(active.entry()?);
            }
            conn.require_package(&namespace, &name)?;
            Err(CatalogError::NoActiveVersion {
                name: name.to_string(),
            }
            .into())
        })
    }

    async fn activate(&self, id: &PackageId) -> Result<(), CatalogError> {
        let id = id.clone();
        run!(self, "activate a version", |conn| conn.write_transaction(
            |tx| tx.set_active_version(&id.namespace, &id.name, Some(&id.version))
        ))
    }

    async fn deactivate(&self, namespace: &Name, name: &Name) -> Result<(), CatalogError> {
        let (namespace, name) = (namespace.clone(), name.clone());
        run!(self, "deactivate a package", |conn| conn.write_transaction(
            |tx| tx.set_active_version(&namespace, &name, None)
        ))
    }

    async fn remove(&self, id: &PackageId) -> Result<(), CatalogError> {
        let id = id.clone();
        run!(self, "remove a version", |conn| conn
            .write_transaction(|tx| tx.remove_version(&id)))
    }

    async fn package(&self, namespace: &Name, name: &Name) -> Result<Package, CatalogError> {
        let (namespace, name) = (namespace.clone(), name.clone());
        run!(self, "read a package", |conn| {
            // One query, so the rules and the versions are of one moment.
            let rows: Vec<(String, UniversalBool, Option<CatalogVersion>)> =
                catalog_packages::table
                    .left_join(
                        catalog_versions::table.on(catalog_versions::namespace
                            .eq(catalog_packages::namespace)
                            .and(catalog_versions::name.eq(catalog_packages::name))
                            .and(catalog_versions::removed.eq(UniversalBool(false)))),
                    )
                    .filter(catalog_packages::namespace.eq(namespace.as_str()))
                    .filter(catalog_packages::name.eq(name.as_str()))
                    .order(catalog_versions::version)
                    .select((
                        catalog_packages::scheme,
                        catalog_packages::strict,
                        Option::<CatalogVersion>::as_select(),
                    ))
                    .load(conn)?;
            let versioning = match rows.first() {
                Some((scheme, strict, _)) => {
                    read_versioning(&namespace, &name, scheme.clone(), *strict)?
                }
                None => Versioning::default(),
            };
            let versions = rows.into_iter().filter_map(|(_, _, version)| version);
            Ok(Package {
                versioning,
                versions: versions.map(CatalogVersion::listed).collect(),
            })
        })
    }

    async fn set_versioning(
        &self,
        namespace: &Name,
        name: &Name,
        versioning: Versioning,
    ) -> Result<(), CatalogError> {
        let (namespace, name) = (namespace.clone(), name.clone());
        run!(self, "set the version rules", |conn| conn
            .write_transaction(|tx| {
                tx.lock_package(&namespace, &name)?;
                let versions: Vec<String> = versions_of!(namespace, name)
                    .select(catalog_versions::version)
                    .load(tx)?;
                versioning.check_published(&name, versions.iter().map(String::as_str))?;
                diesel::update(catalog_packages::table.find((namespace.as_str(), name.as_str())))
                    .set((
                        catalog_packages::scheme.eq(versioning.scheme.to_string()),
                        catalog_packages::strict.eq(UniversalBool(versioning.strict)),
                    ))
                    .execute(tx)?;
                Ok(())
            }))
    }

    /// Also each blob that a row of `workflow_packages` names, with or without
    /// an entry: a prune never deletes the archive of a package.
    async fn blobs_in_use(&self) -> Result<BTreeSet<Digest>, CatalogError> {
        run!(self, "read the blobs in use", |conn| {
            let archives: Vec<Option<String>> = workflow_registry::table
                .filter(
                    workflow_registry::id
                        .eq_any(workflow_packages::table.select(workflow_packages::registry_id)),
                )
                .filter(workflow_registry::digest.is_not_null())
                .select(workflow_registry::digest)
                .load(conn)?;
            let mut blobs = BTreeSet::new();
            for digest in archives.into_iter().flatten() {
                blobs.insert(digest.parse()?);
            }
            let versions: Vec<CatalogVersion> = catalog_versions::table
                .filter(catalog_versions::removed.eq(UniversalBool(false)))
                .select(CatalogVersion::as_select())
                .load(conn)?;
            for version in versions {
                blobs.extend(version.entry()?.blobs());
            }
            Ok(blobs)
        })
    }
}

/// The bytes of the catalog, by digest, in the rows of `workflow_registry`.
///
/// PostgreSQL keeps at most 1 GB in one value, and the process holds a blob in
/// memory.
#[derive(Debug, Clone)]
pub struct PackageBlobStore {
    dal: DAL,
}

impl PackageBlobStore {
    /// The blobs in the schema of `database`.
    pub fn new(database: Database) -> Self {
        Self {
            dal: DAL::new(database),
        }
    }

    /// The time `ago` before now, by the clock of the database, as SQL.
    fn time(&self, ago: Duration) -> String {
        let seconds = ago.as_secs_f64();
        match self.dal.backend() {
            #[cfg(feature = "postgres")]
            BackendType::Postgres => {
                format!("(clock_timestamp() AT TIME ZONE 'UTC') - interval '{seconds:.3} seconds'")
            }
            #[cfg(feature = "sqlite")]
            BackendType::Sqlite => {
                format!("strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now', '-{seconds:.3} seconds')")
            }
        }
    }
}

#[async_trait]
impl BlobStore for PackageBlobStore {
    /// A second put of the same bytes changes `stored_at` only. The build role
    /// of a tenant has no right to change the bytes of a row.
    async fn put(&self, digest: &Digest, bytes: Bytes) -> Result<(), CatalogError> {
        let digest = *digest;
        let now = self.time(Duration::ZERO);
        run!(self, "store a blob", |conn| {
            digest.check(&bytes)?;
            let size = bytes.len() as i64;
            let now = diesel::dsl::sql::<Nullable<DbTimestamp>>(&now);
            diesel::insert_into(workflow_registry::table)
                .values((
                    workflow_registry::id.eq(UniversalUuid::new_v4()),
                    workflow_registry::created_at.eq(UniversalTimestamp::now()),
                    workflow_registry::data.eq(UniversalBinary::new(bytes.into())),
                    workflow_registry::digest.eq(digest.to_string()),
                    workflow_registry::size.eq(size),
                    workflow_registry::stored_at.eq(now.clone()),
                ))
                .on_conflict(workflow_registry::digest)
                .do_update()
                .set(workflow_registry::stored_at.eq(now))
                .execute(conn)?;
            Ok(())
        })
    }

    async fn get(&self, digest: &Digest) -> Result<Bytes, CatalogError> {
        let digest = *digest;
        run!(self, "read a blob", |conn| {
            let data: Option<UniversalBinary> = workflow_registry::table
                .filter(workflow_registry::digest.eq(digest.to_string()))
                .select(workflow_registry::data)
                .first(conn)
                .optional()?;
            let bytes = data.ok_or(CatalogError::BlobNotFound(digest))?.into_inner();
            digest.check(&bytes)?;
            Ok(bytes.into())
        })
    }

    async fn contains(&self, digest: &Digest) -> Result<bool, CatalogError> {
        let digest = digest.to_string();
        run!(self, "look for a blob", |conn| {
            let rows = workflow_registry::table.filter(workflow_registry::digest.eq(digest));
            Ok(diesel::select(diesel::dsl::exists(rows)).get_result(conn)?)
        })
    }

    async fn delete(&self, digest: &Digest) -> Result<(), CatalogError> {
        let digest = digest.to_string();
        run!(self, "delete a blob", |conn| {
            diesel::delete(workflow_registry::table.filter(workflow_registry::digest.eq(digest)))
                .execute(conn)?;
            Ok(())
        })
    }

    async fn delete_older(&self, digest: &Digest, min_age: Duration) -> Result<bool, CatalogError> {
        let digest = digest.to_string();
        let latest = self.time(min_age);
        run!(self, "delete an old blob", |conn| {
            // One statement: when a put gives the row a new time first,
            // PostgreSQL checks the condition again.
            let deleted = diesel::delete(
                workflow_registry::table
                    .filter(workflow_registry::digest.eq(digest))
                    .filter(
                        workflow_registry::stored_at
                            .le(diesel::dsl::sql::<Nullable<DbTimestamp>>(&latest)),
                    ),
            )
            .execute(conn)?;
            Ok(deleted > 0)
        })
    }

    async fn list(&self) -> Result<Vec<BlobRef>, CatalogError> {
        run!(self, "list the blobs", |conn| {
            let rows: Vec<(Option<String>, Option<i64>)> = workflow_registry::table
                .filter(workflow_registry::digest.is_not_null())
                .select((workflow_registry::digest, workflow_registry::size))
                .load(conn)?;
            let mut blobs = Vec::new();
            for (digest, size) in rows {
                blobs.push(BlobRef {
                    digest: digest.unwrap_or_default().parse()?,
                    size: size.unwrap_or_default() as u64,
                });
            }
            Ok(blobs)
        })
    }
}
