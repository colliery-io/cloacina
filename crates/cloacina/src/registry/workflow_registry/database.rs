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

//! The database operations that store the metadata of the workflow registry.

use crate::database::WriteTransaction;
use diesel::prelude::*;
use uuid::Uuid;

use super::WorkflowRegistryImpl;
use crate::registry::error::RegistryError;
use crate::registry::traits::RegistryStorage;
use crate::registry::types::{WorkflowMetadata, WorkflowTaskNode};

/// The result of a package inspection: the full metadata and the raw build
/// state.
#[derive(Debug, Clone)]
pub struct InspectedPackage {
    /// The full metadata of the package.
    pub metadata: WorkflowMetadata,
    /// The build state of the row, for example `pending`, `building`, `success`
    /// or `failed`.
    pub build_status: String,
    /// Why the build failed, or why the load refused the package. `None` when the
    /// row records no error.
    pub build_error: Option<String>,
    /// CLOACINA-T-1604: a newer version replaced this row. No compiler builds
    /// a superseded row.
    pub superseded: bool,
    /// CLOACINA-T-1074: why the compiler could not write the metadata
    /// document of the package. `None` when it could, or has not tried yet.
    pub describe_error: Option<String>,
    /// CLOACINA-T-1665: what the last load of the package gave.
    pub load: LoadState,
    /// CLOACINA-T-1372: where the package came from.
    pub source: Option<cloacina_api_types::PackageSource>,
}

/// One stored version of a package, for the versions list (CLOACINA-T-1018).
#[derive(Debug, Clone)]
pub struct PackageVersion {
    pub id: Uuid,
    pub package_name: String,
    pub version: String,
    /// The version is in service: not superseded, and built.
    pub active: bool,
    pub superseded: bool,
    pub build_status: String,
    pub build_error: Option<String>,
    /// CLOACINA-T-1074: why the compiler could not write the metadata
    /// document of this version.
    pub describe_error: Option<String>,
    pub content_hash: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub compiled_at: Option<chrono::DateTime<chrono::Utc>>,
    /// CLOACINA-T-1665: what the last load of this version gave.
    pub load: LoadState,
    /// CLOACINA-T-1732: what the build found and did not refuse.
    pub warnings: Vec<String>,
    /// CLOACINA-T-1372: where this version came from.
    pub source: Option<cloacina_api_types::PackageSource>,
}

/// What the servers wrote about the load of a package version
/// (CLOACINA-T-1665). Each server loads the package for itself. The state is
/// that of the last try of a server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadState {
    /// When a server last loaded the version. `None` when no server did, or
    /// only a server from before this record.
    pub loaded_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Why the last load failed. `None` when it passed.
    pub load_error: Option<String>,
}

impl LoadState {
    /// The state in one word: `failed`, `loaded` or `waiting`. `in_service`
    /// tells if the version has a good build and no `superseded` flag. `None` for another
    /// version with no failed load: no server loads it.
    pub fn status(&self, in_service: bool) -> Option<&'static str> {
        if self.load_error.is_some() {
            return Some("failed");
        }
        in_service.then_some(if self.loaded_at.is_some() {
            "loaded"
        } else {
            "waiting"
        })
    }
}

/// One package version that an execution runs on (CLOACINA-T-1372). It holds
/// the version pin, and the source of the version when the row still exists.
#[derive(Debug, Clone)]
pub struct PinnedPackage {
    /// The ID of the pinned package row.
    pub package_id: Uuid,
    /// The name of the pinned package.
    pub package_name: String,
    /// The pinned version.
    pub version: String,
    /// Where the version came from. `None` when the row no longer exists, or
    /// records no source.
    pub source: Option<cloacina_api_types::PackageSource>,
}

/// What a delete of one package name and version did (CLOACINA-T-1122).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageVersionDelete {
    /// The delete removed the rows and their stored archives.
    Removed {
        /// The IDs of the removed package rows.
        package_ids: Vec<Uuid>,
        /// The `registry_id` of each removed row: the storage key of its archive.
        registry_ids: Vec<Uuid>,
    },
    /// No row of the name and version is in service or waits for a build.
    NotFound,
    /// The compiler builds a row of the name and version. The delete removed
    /// nothing.
    Building,
}

/// A package in service that has no metadata document of the current format
/// (CLOACINA-T-1074). See
/// [`WorkflowRegistryImpl::list_undescribed_packages`].
#[derive(Debug, Clone)]
pub struct UndescribedPackage {
    /// The ID of the package row.
    pub id: Uuid,
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub version: String,
}

/// What a package row holds about its metadata document (CLOACINA-T-1074).
#[derive(Debug, Clone)]
pub struct StoredDescription {
    /// The document. `None`: not described, or the describe failed.
    pub document: Option<crate::registry::package_description::PackageDescription>,
    /// The format version of the last describe. It is also set when the
    /// describe failed.
    pub version: Option<u32>,
    /// Why the last describe failed.
    pub describe_error: Option<String>,
}

/// A package in service whose plugin interface a compiler of this build must
/// check (CLOACINA-T-1085). See
/// [`WorkflowRegistryImpl::list_packages_to_check_interface`].
#[derive(Debug, Clone)]
pub struct InterfaceCheck {
    /// The ID of the package row.
    pub id: Uuid,
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub version: String,
    /// The interface version that the row records. `None`: the row records
    /// none.
    pub plugin_interface_version: Option<u32>,
    /// The failed maintenance fetches for the row since its last interface
    /// check (CLOACINA-T-1499).
    pub fetch_failures: u32,
}

/// What a row says about the plugin interface of its build
/// (CLOACINA-T-1085), for the package list and detail.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InterfaceStatus {
    /// The plugin interface version of the build. `None`: a Python package,
    /// or the version is unknown.
    pub plugin_interface_version: Option<u32>,
    /// Why the package needs a new publish, with the step to take. `None`: it
    /// needs nothing.
    pub needs_new_build: Option<String>,
}

/// A package in service that needs a new publish (CLOACINA-T-1085).
#[derive(Debug, Clone)]
pub struct PackageNeedingNewBuild {
    /// The ID of the package row.
    pub id: Uuid,
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub version: String,
    /// The interface version of its build. `None`: the library does not give
    /// it, and `reason` says so.
    pub built_for: Option<u32>,
    /// The reason and the step to take.
    pub reason: String,
}

/// What the in-process path did with a library of another interface
/// (CLOACINA-T-1085).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterfaceRebuild {
    /// The path asked for the one rebuild for this interface version. The
    /// row is `pending` again.
    Requested,
    /// The rebuild for this interface version happened already. The row gets
    /// the mark "needs a new publish", and the path asks for no rebuild.
    Marked,
    /// The row does not exist, or a build holds it.
    Unchanged,
}

/// The `workflow_name` of the `metadata` JSON of a row, or of its metadata
/// document. `None` when there is no name.
fn workflow_name_of_json(json: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Named {
        #[serde(default)]
        workflow_name: String,
    }
    serde_json::from_str::<Named>(json)
        .ok()
        .map(|named| named.workflow_name)
        .filter(|name| !name.is_empty())
}

/// The end of a long reason, at most 64 KiB, on a character boundary.
fn truncate_reason(reason: &str) -> String {
    const MAX_ERR: usize = 64 * 1024;
    if reason.len() <= MAX_ERR {
        return reason.to_string();
    }
    let mut start = reason.len() - MAX_ERR;
    while !reason.is_char_boundary(start) {
        start += 1;
    }
    reason[start..].to_string()
}

/// The build status of a version that a newer version superseded before its
/// build (CLOACINA-T-1173). It is final: the compiler never builds the row,
/// and `build_error` says why.
pub(super) const BUILD_SKIPPED: &str = "skipped";

/// The reason for a version that a newer version superseded during its build
/// (CLOACINA-T-1173).
const SKIPPED_WHILE_BUILDING: &str =
    "superseded by a newer version while it was building; this build was not made active";

/// The reason for a version that a newer version superseded before its build
/// (CLOACINA-T-1173). `made_active`: the newer version became active (an
/// activation, or a new publish of the active version). It is not a new
/// candidate.
fn skipped_before_build(newer_version: &str, made_active: bool) -> String {
    if made_active {
        format!("superseded by version {newer_version} (made active) before it was built")
    } else {
        format!("superseded by version {newer_version} before it was built")
    }
}

/// Marks the live `pending` rows of a package name as superseded and
/// `skipped`, with `reason` (CLOACINA-T-1173). It runs on the connection of a
/// transaction of either backend. It gives the number of changed rows.
macro_rules! skip_pending {
    ($conn:expr, $name:expr, $reason:expr, $now:expr) => {{
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalBool;
        diesel::update(
            workflow_packages::table
                .filter(workflow_packages::package_name.eq($name))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::build_status.eq("pending")),
        )
        .set((
            workflow_packages::superseded.eq(UniversalBool(true)),
            workflow_packages::build_status.eq(BUILD_SKIPPED),
            workflow_packages::build_error.eq(Some($reason.to_string())),
            workflow_packages::updated_at.eq($now),
        ))
        .execute($conn)
    }};
}

/// Gives the row `$to` the paused flag of the row `$from`, which it replaces:
/// an operator pauses a workflow, not one version of it (CLOACINA-T-1698). It
/// runs on the connection of a transaction of either backend.
///
/// The transaction must first retire `$from`. That write locks the row, so
/// the read here has each pause and resume that came before. One that comes
/// later finds the row retired, and goes to the new one.
macro_rules! copy_pause {
    ($conn:expr, $from:expr, $to:expr) => {{
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp};
        let (paused, paused_at): (UniversalBool, Option<UniversalTimestamp>) =
            workflow_packages::table
                .find($from)
                .select((workflow_packages::paused, workflow_packages::paused_at))
                .first($conn)?;
        diesel::update(workflow_packages::table.find($to))
            .set((
                workflow_packages::paused.eq(paused),
                workflow_packages::paused_at.eq(paused_at),
            ))
            .execute($conn)?;
    }};
}

/// Builds the task dependency graph from the task list of the stored package
/// metadata (CLOACINA-T-0663). The graph has one node for each task, with its
/// upstream dependencies. The API and the UI show the full DAG from it.
pub(super) fn build_task_graph(
    package_metadata: &crate::registry::loader::package_loader::PackageMetadata,
) -> Vec<WorkflowTaskNode> {
    package_metadata
        .tasks
        .iter()
        .map(|t| WorkflowTaskNode {
            id: t.local_id.clone(),
            dependencies: t.dependencies.clone(),
            description: if t.description.trim().is_empty() {
                None
            } else {
                Some(t.description.clone())
            },
            doc_what: t.doc_what.clone(),
            doc_why: t.doc_why.clone(),
        })
        .collect()
}

/// The inspection of one stored package row: its metadata, build state and
/// source.
fn inspected(
    record: crate::dal::unified::models::UnifiedWorkflowPackage,
) -> Result<InspectedPackage, RegistryError> {
    let package_metadata: crate::registry::loader::package_loader::PackageMetadata =
        serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;

    Ok(InspectedPackage {
        metadata: WorkflowMetadata {
            id: record.id.0,
            registry_id: record.registry_id.0,
            workflow_name: if package_metadata.workflow_name.is_empty() {
                record.package_name.clone()
            } else {
                package_metadata.workflow_name.clone()
            },
            package_name: record.package_name,
            version: record.version,
            description: record.description,
            author: record.author,
            tasks: package_metadata
                .tasks
                .iter()
                .map(|t| t.local_id.clone())
                .collect(),
            task_graph: build_task_graph(&package_metadata),
            schedules: Vec::new(),
            created_at: record.created_at.0,
            updated_at: record.updated_at.0,
            paused: record.paused.is_true(),
            declared_params: package_metadata.declared_params.clone(),
            declared_surfaces: package_metadata.declared_surfaces.clone(),
            workflow_triggers: package_metadata.workflow_triggers.clone(),
        },
        build_status: record.build_status,
        build_error: record.build_error,
        superseded: record.superseded.is_true(),
        describe_error: record.describe_error,
        load: LoadState {
            loaded_at: record.loaded_at.map(|t| t.0),
            load_error: record.load_error,
        },
        source: package_metadata.source.clone(),
    })
}

impl<S: RegistryStorage> WorkflowRegistryImpl<S> {
    /// Wraps the `Database` handle of this registry in a lightweight `DAL`.
    /// The `interact_on_backend!` macro (COLLIERY-I-0134) then takes a pooled
    /// connection of the live backend. `DAL::new` only clones the `Database`
    /// (a pool handle on an `Arc`), so each call is cheap.
    fn dal(&self) -> crate::dal::unified::DAL {
        crate::dal::unified::DAL::new(self.database.clone())
    }

    /// Stores package metadata in the database. Only tests use this helper.
    /// The production write path is `insert_candidate`. That method does the
    /// correct changes between candidate, active and superseded.
    #[cfg(test)]
    pub(super) async fn store_package_metadata(
        &self,
        registry_id: &str,
        package_metadata: &crate::registry::loader::package_loader::PackageMetadata,
    ) -> Result<Uuid, RegistryError> {
        use crate::dal::unified::models::NewUnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

        let registry_uuid = Uuid::parse_str(registry_id).map_err(RegistryError::InvalidUuid)?;
        let metadata =
            serde_json::to_string(package_metadata).map_err(RegistryError::Serialization)?;
        let storage_type = self.storage.storage_type();

        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();
        let new_package = NewUnifiedWorkflowPackage {
            id,
            registry_id: UniversalUuid(registry_uuid),
            package_name: package_metadata.package_name.clone(),
            version: package_metadata.version.clone(),
            description: package_metadata.description.clone(),
            author: package_metadata.author.clone(),
            metadata,
            storage_type: storage_type.as_str().to_string(),
            created_at: now,
            updated_at: now,
            tenant_id: None,
            content_hash: String::new(),
            superseded: crate::database::universal_types::UniversalBool(false),
            compiled_data: None,
            build_status: "pending".to_string(),
            build_error: None,
            build_claimed_at: None,
            compiled_at: None,
            build_limits: None,
        };

        let package_name_for_error = package_metadata.package_name.clone();
        let version_for_error = package_metadata.version.clone();

        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            diesel::insert_into(workflow_packages::table)
                .values(&new_package)
                .execute(conn)
        })
        .map_err(|e| match e {
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::UniqueViolation,
                _info,
            ) => RegistryError::PackageExists {
                package_name: package_name_for_error.clone(),
                version: version_for_error.clone(),
            },
            _ => RegistryError::Database(format!("Database error: {}", e)),
        })?;

        Ok(id.0)
    }

    /// Gets the package metadata and the compiled artifact of a built package.
    ///
    /// It reads only rows with `superseded = false AND build_status = 'success'`.
    /// Thus the reconciler does not see pending, building or failed rows.
    /// Returns the `registry_id` (the key of the source archive), the decoded
    /// package metadata and the compiled cdylib bytes. The bytes are `None`
    /// for a package that is only Python.
    pub(super) async fn get_package_metadata(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<
        Option<(
            String,
            crate::registry::loader::package_loader::PackageMetadata,
            Option<Vec<u8>>,
        )>,
        RegistryError,
    > {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;

        let package_name = package_name.to_string();
        let version = version.to_string();

        let dal = self.dal();
        let package_record: Option<UnifiedWorkflowPackage> =
            crate::interact_on_backend!(dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&package_name))
                    .filter(workflow_packages::version.eq(&version))
                    .filter(
                        workflow_packages::superseded
                            .eq(crate::database::universal_types::UniversalBool(false)),
                    )
                    .filter(workflow_packages::build_status.eq("success"))
                    .first::<UnifiedWorkflowPackage>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        if let Some(record) = package_record {
            let metadata: crate::registry::loader::package_loader::PackageMetadata =
                serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;
            let compiled = record.compiled_data.map(|b| b.into_inner());
            Ok(Some((record.registry_id.0.to_string(), metadata, compiled)))
        } else {
            Ok(None)
        }
    }

    /// Lists the packages in service: the rows with a successful build
    /// (`build_status = 'success'`) and no `superseded` flag. The order is by
    /// package name. With no order, Postgres reads the unique index on the
    /// name at first. When the table has statistics, it reads the table, and
    /// the rows come in the order of their last write (CLOACINA-T-1660).
    pub(super) async fn list_all_packages(&self) -> Result<Vec<WorkflowMetadata>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;

        let dal = self.dal();
        let package_records: Vec<UnifiedWorkflowPackage> =
            crate::interact_on_backend!(dal, |conn| {
                workflow_packages::table
                    .filter(
                        workflow_packages::superseded
                            .eq(crate::database::universal_types::UniversalBool(false)),
                    )
                    .filter(workflow_packages::build_status.eq("success"))
                    .order((
                        workflow_packages::package_name.asc(),
                        workflow_packages::id.asc(),
                    ))
                    .load::<UnifiedWorkflowPackage>(conn)
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        let mut workflows = Vec::new();
        for record in package_records {
            let package_metadata: crate::registry::loader::package_loader::PackageMetadata =
                serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;

            workflows.push(WorkflowMetadata {
                id: record.id.0,
                registry_id: record.registry_id.0,
                workflow_name: if package_metadata.workflow_name.is_empty() {
                    record.package_name.clone()
                } else {
                    package_metadata.workflow_name.clone()
                },
                package_name: record.package_name,
                version: record.version,
                description: record.description,
                author: record.author,
                tasks: package_metadata
                    .tasks
                    .iter()
                    .map(|t| t.local_id.clone())
                    .collect(),
                task_graph: build_task_graph(&package_metadata),
                schedules: Vec::new(),
                created_at: record.created_at.0,
                updated_at: record.updated_at.0,
                paused: record.paused.is_true(),
                declared_params: package_metadata.declared_params.clone(),
                declared_surfaces: package_metadata.declared_surfaces.clone(),
                workflow_triggers: package_metadata.workflow_triggers.clone(),
            });
        }

        Ok(workflows)
    }

    /// Deletes a package version: its row, its `package_artifacts` rows and
    /// its `package_providers` rows, in one transaction. While an unfinished
    /// execution has a pin on the version, the delete fails with
    /// `PackageInUse` (CLOACINA-T-1098).
    pub(super) async fn delete_package_metadata(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError> {
        let dal = self.dal();
        dal.workflow_packages()
            .delete_package_metadata(package_name, version)
            .await
    }

    /// Deletes every row of a package name and version, in any build state,
    /// in one transaction (CLOACINA-T-1122).
    ///
    /// - No row of the name and version is live (not superseded): `NotFound`.
    ///   The method removes nothing.
    /// - One of the live rows is `building`: `Building`. The method removes
    ///   nothing, because the compiler holds that row.
    /// - Else the method deletes every row of the name and version, also the
    ///   superseded ones. `Removed` names them. The caller deletes their
    ///   archives.
    ///
    /// On Postgres the method reads the rows `FOR UPDATE`. Thus the claim of
    /// the compiler (`FOR UPDATE SKIP LOCKED`) cannot take a `pending` row
    /// between the check and the delete. SQLite has one writer.
    pub(super) async fn delete_version_rows(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<PackageVersionDelete, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        type Row = (UniversalUuid, UniversalUuid, String, UniversalBool);

        fn decide(rows: &[Row]) -> Option<PackageVersionDelete> {
            let live: Vec<&Row> = rows.iter().filter(|r| !r.3.is_true()).collect();
            if live.is_empty() {
                return Some(PackageVersionDelete::NotFound);
            }
            if live.iter().any(|r| r.2 == "building") {
                return Some(PackageVersionDelete::Building);
            }
            None
        }

        fn removed(rows: Vec<Row>) -> PackageVersionDelete {
            PackageVersionDelete::Removed {
                package_ids: rows.iter().map(|r| r.0.0).collect(),
                registry_ids: rows.iter().map(|r| r.1.0).collect(),
            }
        }

        // CLOACINA-T-1098, after the lookup of CLOACINA-T-1122: refused while
        // an execution that has not finished is pinned to the version (the
        // count is returned as `Err`); else the version's `package_artifacts`
        // and `package_providers` rows go with its package rows, in the same
        // transaction.
        macro_rules! pin_check_and_remove {
            ($tx:expr, $rows:expr, $package_name:expr, $version:expr) => {{
                use crate::dal::unified::workflow_execution::TERMINAL_EXECUTION_STATUSES;
                use crate::database::schema::unified::{
                    package_artifacts, package_providers, workflow_execution_package_pins as pins,
                    workflow_executions,
                };
                let pinned: Vec<UniversalUuid> = pins::table
                    .filter(pins::package_name.eq($package_name))
                    .filter(pins::version.eq($version))
                    .select(pins::workflow_execution_id)
                    .load($tx)?;
                let mut in_use: i64 = 0;
                for chunk in pinned.chunks(500) {
                    in_use += workflow_executions::table
                        .filter(workflow_executions::id.eq_any(chunk.to_vec()))
                        .filter(
                            workflow_executions::status
                                .ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                        )
                        .count()
                        .get_result::<i64>($tx)?;
                }
                if in_use > 0 {
                    return Ok(Err(in_use));
                }
                diesel::delete(
                    package_artifacts::table
                        .filter(package_artifacts::package_name.eq($package_name))
                        .filter(package_artifacts::version.eq($version)),
                )
                .execute($tx)?;
                diesel::delete(
                    package_providers::table
                        .filter(package_providers::package_name.eq($package_name))
                        .filter(package_providers::version.eq($version)),
                )
                .execute($tx)?;
                diesel::delete(
                    workflow_packages::table
                        .filter(workflow_packages::package_name.eq($package_name))
                        .filter(workflow_packages::version.eq($version)),
                )
                .execute($tx)?;
                Ok(Ok(removed($rows)))
            }};
        }

        let package_name = package_name.to_string();
        let version = version.to_string();
        let (pn_out, ver_out) = (package_name.clone(), version.clone());
        // Explicit twins: the Postgres read takes `FOR UPDATE`, which SQLite
        // has not.
        let outcome: Result<Result<PackageVersionDelete, i64>, diesel::result::Error> = crate::dispatch_backend!(
            self.database.backend(),
            {
                let conn = self
                    .database
                    .get_postgres_connection()
                    .await
                    .map_err(|e| RegistryError::Database(e.to_string()))?;
                conn.interact(move |conn| {
                    conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                        let rows: Vec<Row> = workflow_packages::table
                            .filter(workflow_packages::package_name.eq(&package_name))
                            .filter(workflow_packages::version.eq(&version))
                            .select((
                                workflow_packages::id,
                                workflow_packages::registry_id,
                                workflow_packages::build_status,
                                workflow_packages::superseded,
                            ))
                            .for_update()
                            .load(tx)?;
                        if let Some(outcome) = decide(&rows) {
                            return Ok(Ok(outcome));
                        }
                        pin_check_and_remove!(tx, rows, &package_name, &version)
                    })
                })
                .await
                .map_err(|e| RegistryError::Database(e.to_string()))?
            },
            {
                let conn = self
                    .database
                    .get_sqlite_connection()
                    .await
                    .map_err(|e| RegistryError::Database(e.to_string()))?;
                conn.interact(move |conn| {
                    conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                        let rows: Vec<Row> = workflow_packages::table
                            .filter(workflow_packages::package_name.eq(&package_name))
                            .filter(workflow_packages::version.eq(&version))
                            .select((
                                workflow_packages::id,
                                workflow_packages::registry_id,
                                workflow_packages::build_status,
                                workflow_packages::superseded,
                            ))
                            .load(tx)?;
                        if let Some(outcome) = decide(&rows) {
                            return Ok(Ok(outcome));
                        }
                        pin_check_and_remove!(tx, rows, &package_name, &version)
                    })
                })
                .await
                .map_err(|e| RegistryError::Database(e.to_string()))?
            }
        );
        match outcome.map_err(|e| RegistryError::Database(format!("Database error: {}", e)))? {
            Ok(outcome) => Ok(outcome),
            Err(in_use) => Err(RegistryError::PackageInUse {
                package_name: pn_out,
                version: ver_out,
                active_count: in_use as usize,
            }),
        }
    }

    /// Gets the package metadata and the compiled artifact of a built
    /// package, by ID.
    ///
    /// It reads only rows with `superseded = false AND build_status = 'success'`.
    /// Returns the `registry_id` (the key of the source archive), the decoded
    /// metadata and the compiled cdylib bytes (`None` for a package that is
    /// only Python).
    pub(super) async fn get_package_metadata_by_id(
        &self,
        package_id: Uuid,
    ) -> Result<Option<(String, WorkflowMetadata, Option<Vec<u8>>)>, RegistryError> {
        self.get_built_version(package_id, false).await
    }

    /// Does the same as `get_package_metadata_by_id`. With `replaced` true, it
    /// also reads a row that another version replaced (CLOACINA-T-1639).
    pub(super) async fn get_built_version(
        &self,
        package_id: Uuid,
        replaced: bool,
    ) -> Result<Option<(String, WorkflowMetadata, Option<Vec<u8>>)>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pkg_id = UniversalUuid(package_id);
        let dal = self.dal();
        let package_record: Option<UnifiedWorkflowPackage> =
            crate::interact_on_backend!(dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pkg_id))
                    .filter(workflow_packages::build_status.eq("success"))
                    .first::<UnifiedWorkflowPackage>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?
            .filter(|row: &UnifiedWorkflowPackage| replaced || !row.superseded.is_true());

        if let Some(record) = package_record {
            let package_metadata: crate::registry::loader::package_loader::PackageMetadata =
                serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;

            let compiled = record.compiled_data.map(|b| b.into_inner());
            let workflow_metadata = WorkflowMetadata {
                id: record.id.0,
                registry_id: record.registry_id.0,
                workflow_name: if package_metadata.workflow_name.is_empty() {
                    record.package_name.clone()
                } else {
                    package_metadata.workflow_name.clone()
                },
                package_name: record.package_name,
                version: record.version,
                description: record.description,
                author: record.author,
                tasks: package_metadata
                    .tasks
                    .iter()
                    .map(|t| t.local_id.clone())
                    .collect(),
                task_graph: build_task_graph(&package_metadata),
                schedules: Vec::new(),
                created_at: record.created_at.0,
                updated_at: record.updated_at.0,
                paused: record.paused.is_true(),
                declared_params: package_metadata.declared_params.clone(),
                declared_surfaces: package_metadata.declared_surfaces.clone(),
                workflow_triggers: package_metadata.workflow_triggers.clone(),
            };

            Ok(Some((
                record.registry_id.0.to_string(),
                workflow_metadata,
                compiled,
            )))
        } else {
            Ok(None)
        }
    }

    /// The live rows of `name` (not superseded): the active row
    /// (`build_status = 'success'`) and the candidates (pending, building or
    /// failed). Returns `(id, content_hash, build_status)` for each row
    /// (CLOACINA-T-1018).
    pub(super) async fn get_live_rows_by_name(
        &self,
        package_name: &str,
    ) -> Result<Vec<(Uuid, String, String)>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        let name = package_name.to_string();
        let dal = self.dal();
        let rows: Vec<(UniversalUuid, String, String)> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::package_name.eq(&name))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .select((
                    workflow_packages::id,
                    workflow_packages::content_hash,
                    workflow_packages::build_status,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(rows.into_iter().map(|(id, h, st)| (id.0, h, st)).collect())
    }

    /// Marks the candidates of `name` (not superseded, not built) as
    /// superseded. The active row does not change. Returns the number of
    /// changed rows (CLOACINA-T-1018). A candidate that waits for its build
    /// ends `skipped`. Its reason names `active_version`, the version that
    /// the caller published again (CLOACINA-T-1173).
    pub(super) async fn abandon_candidates(
        &self,
        package_name: &str,
        active_version: &str,
    ) -> Result<usize, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp};

        let name = package_name.to_string();
        let now = UniversalTimestamp::now();
        let reason = skipped_before_build(active_version, true);
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                let skipped = skip_pending!(tx, &name, &reason, now)?;
                let rest = diesel::update(
                    workflow_packages::table
                        .filter(workflow_packages::package_name.eq(&name))
                        .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                        .filter(workflow_packages::build_status.ne("success")),
                )
                .set((
                    workflow_packages::superseded.eq(UniversalBool(true)),
                    workflow_packages::updated_at.eq(now),
                ))
                .execute(tx)?;
                Ok(skipped + rest)
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// Inserts an uploaded package as a candidate. Returns the UUID of the new
    /// package.
    ///
    /// One transaction (CLOACINA-T-1018):
    /// - The method marks the earlier candidates of the name (not superseded,
    ///   not built) as superseded. A newer upload replaces an upload that is
    ///   not in service. A candidate that waits for its build (`pending`) ends
    ///   `skipped`, with this version in `build_error` (CLOACINA-T-1173).
    /// - The method inserts the new row as `pending`. The active row does NOT
    ///   change. It stays in service until
    ///   [`Self::mark_build_success_with_docs`] swaps the two. When the build
    ///   fails, it stays in service.
    ///
    /// The new row takes the paused flag of the active row. The swap takes it
    /// again: an operator can resume the workflow during the build
    /// (CLOACINA-T-1698).
    ///
    /// With `prebuilt` (reuse of an artifact by content hash, CLOACINA-T-0523), the
    /// new row starts as `success`. The swap then happens here: the method
    /// marks the active row as superseded in the same transaction.
    ///
    /// The partial unique index `(package_name) WHERE NOT superseded AND
    /// build_status = 'success'` keeps at most one active row for each name.
    ///
    /// `build_limits`: the `[metadata.build]` of the package as JSON
    /// (CLOACINA-T-1485), or `None`.
    pub(super) async fn insert_candidate(
        &self,
        registry_id: &str,
        package_metadata: &crate::registry::loader::package_loader::PackageMetadata,
        content_hash: &str,
        prebuilt: Option<Vec<u8>>,
        build_limits: Option<String>,
    ) -> Result<Uuid, RegistryError> {
        use crate::dal::unified::models::NewUnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{
            UniversalBinary, UniversalBool, UniversalTimestamp, UniversalUuid,
        };

        let registry_uuid = Uuid::parse_str(registry_id).map_err(RegistryError::InvalidUuid)?;
        let metadata =
            serde_json::to_string(package_metadata).map_err(RegistryError::Serialization)?;
        let storage_type = self.storage.storage_type();
        let new_id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();

        let born_active = prebuilt.is_some();
        let (build_status, compiled_data, compiled_at) = match prebuilt {
            Some(bytes) => (
                "success".to_string(),
                Some(UniversalBinary::new(bytes)),
                Some(now),
            ),
            None => ("pending".to_string(), None, None),
        };

        let new_row = NewUnifiedWorkflowPackage {
            id: new_id,
            registry_id: UniversalUuid(registry_uuid),
            package_name: package_metadata.package_name.clone(),
            version: package_metadata.version.clone(),
            description: package_metadata.description.clone(),
            author: package_metadata.author.clone(),
            metadata,
            storage_type: storage_type.as_str().to_string(),
            created_at: now,
            updated_at: now,
            tenant_id: None,
            content_hash: content_hash.to_string(),
            superseded: UniversalBool(false),
            compiled_data,
            build_status,
            build_error: None,
            build_claimed_at: None,
            compiled_at,
            build_limits,
        };

        let pkg_name = package_metadata.package_name.clone();
        let pkg_version = package_metadata.version.clone();
        let name_in_tx = pkg_name.clone();
        let skip_reason = skipped_before_build(&pkg_version, false);

        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                let live = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&name_in_tx))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)));
                // A no-change write first: it locks the rows before the read.
                diesel::update(live)
                    .set(workflow_packages::updated_at.eq(workflow_packages::updated_at))
                    .execute(tx)?;
                // The row whose pause the new version takes: the active one. A
                // package that is built again for a new plugin interface has
                // none for that time, but its row can be paused.
                let live_rows: Vec<(UniversalUuid, String, UniversalBool)> = live
                    .select((
                        workflow_packages::id,
                        workflow_packages::build_status,
                        workflow_packages::paused,
                    ))
                    .load(tx)?;
                let replaced = live_rows
                    .iter()
                    .find(|(_, status, _)| status == "success")
                    .or_else(|| live_rows.iter().find(|(_, _, paused)| paused.is_true()))
                    .map(|(id, _, _)| *id);
                // CLOACINA-T-1173: a candidate that waits for its build is
                // never built once superseded: it ends `skipped`.
                skip_pending!(tx, &name_in_tx, &skip_reason, now)?;
                if born_active {
                    // Already built: this row is active at once, so every
                    // other live row of the name is retired.
                    diesel::update(live)
                        .set((
                            workflow_packages::superseded.eq(UniversalBool(true)),
                            workflow_packages::updated_at.eq(now),
                        ))
                        .execute(tx)?;
                } else {
                    diesel::update(live.filter(workflow_packages::build_status.ne("success")))
                        .set((
                            workflow_packages::superseded.eq(UniversalBool(true)),
                            workflow_packages::updated_at.eq(now),
                        ))
                        .execute(tx)?;
                }
                diesel::insert_into(workflow_packages::table)
                    .values(&new_row)
                    .execute(tx)?;
                if let Some(replaced) = replaced {
                    copy_pause!(tx, replaced, new_id);
                }
                Ok(new_id.0)
            })
        })
        .map_err(|e| match e {
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::UniqueViolation,
                _,
            ) => RegistryError::PackageExists {
                package_name: pkg_name.clone(),
                version: pkg_version.clone(),
            },
            _ => RegistryError::Database(format!("Database error: {}", e)),
        })
    }

    /// Every stored version of `package_name`, newest upload first, with its
    /// build state. Each version tells if it is the active one. The list has
    /// the superseded and the failed rows. The method does not read the
    /// compiled bytes (CLOACINA-T-1018).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn list_package_versions(
        &self,
        package_name: &str,
    ) -> Result<Vec<PackageVersion>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};

        type Row = (
            UniversalUuid,
            String,
            String,
            Option<String>,
            UniversalBool,
            String,
            UniversalTimestamp,
            Option<UniversalTimestamp>,
            Option<String>,
            String,
            Option<UniversalTimestamp>,
            Option<String>,
            Option<String>,
        );

        let name = package_name.to_string();
        let dal = self.dal();
        let rows: Vec<Row> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::package_name.eq(&name))
                .order((
                    workflow_packages::created_at.desc(),
                    workflow_packages::id.asc(),
                ))
                .select((
                    workflow_packages::id,
                    workflow_packages::version,
                    workflow_packages::build_status,
                    workflow_packages::build_error,
                    workflow_packages::superseded,
                    workflow_packages::content_hash,
                    workflow_packages::created_at,
                    workflow_packages::compiled_at,
                    workflow_packages::describe_error,
                    workflow_packages::metadata,
                    workflow_packages::loaded_at,
                    workflow_packages::load_error,
                    workflow_packages::metadata_document,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        Ok(rows
            .into_iter()
            .map(
                |(
                    id,
                    version,
                    build_status,
                    build_error,
                    superseded,
                    content_hash,
                    created,
                    built,
                    describe_error,
                    metadata,
                    loaded_at,
                    load_error,
                    document,
                )| {
                    let superseded = superseded.is_true();
                    PackageVersion {
                        id: id.0,
                        package_name: package_name.to_string(),
                        version,
                        active: !superseded && build_status == "success",
                        superseded,
                        build_status,
                        build_error,
                        describe_error,
                        content_hash,
                        created_at: created.0,
                        compiled_at: built.map(|t| t.0),
                        load: LoadState {
                            loaded_at: loaded_at.map(|t| t.0),
                            load_error,
                        },
                        warnings: document
                            .as_deref()
                            .map(crate::registry::package_description::warnings_of_document_json)
                            .unwrap_or_default(),
                        source: crate::registry::loader::package_loader::source_of_metadata_json(
                            &metadata,
                        ),
                    }
                },
            )
            .collect())
    }

    /// The names of the packages that hold a workflow named `workflow_name`,
    /// sorted and without repeats (CLOACINA-T-1509). Each stored version
    /// counts, in each build state. A version that has no workflow name yet
    /// does not count. The search stays in the database of this registry.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn packages_holding_workflow(
        &self,
        workflow_name: &str,
    ) -> Result<Vec<String>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;

        let dal = self.dal();
        let rows: Vec<(String, String)> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .select((workflow_packages::package_name, workflow_packages::metadata))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        let mut names: Vec<String> = rows
            .into_iter()
            .filter(|(_, metadata)| {
                serde_json::from_str::<crate::registry::loader::package_loader::PackageMetadata>(
                    metadata,
                )
                .map(|m| !m.workflow_name.is_empty() && m.workflow_name == workflow_name)
                .unwrap_or(false)
            })
            .map(|(package_name, _)| package_name)
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    /// The versions that a run can use, for the check after a revoke
    /// (CLOACINA-T-1745). See
    /// [`WorkflowRegistry::versions_in_use`](crate::registry::traits::WorkflowRegistry::versions_in_use).
    pub(super) async fn versions_in_use(
        &self,
    ) -> Result<Vec<crate::registry::traits::VersionInUse>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        type Replaced = (UniversalUuid, String, String, String);
        type Live = (
            UniversalUuid,
            String,
            String,
            String,
            String,
            Option<String>,
        );
        let dal = self.dal();
        let live: Vec<Live> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .select((
                    workflow_packages::id,
                    workflow_packages::package_name,
                    workflow_packages::version,
                    workflow_packages::content_hash,
                    workflow_packages::metadata,
                    workflow_packages::metadata_document,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let replaced: Vec<Replaced> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::superseded.eq(UniversalBool(true)))
                .select((
                    workflow_packages::id,
                    workflow_packages::package_name,
                    workflow_packages::version,
                    workflow_packages::content_hash,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        let mut versions: Vec<_> = live
            .into_iter()
            .map(
                |(id, package_name, version, package_hash, metadata, document)| {
                    // The document decides, as at a load from it. A row has the
                    // name of its manifest until then.
                    let workflow_name = document
                        .as_deref()
                        .and_then(workflow_name_of_json)
                        .or_else(|| workflow_name_of_json(&metadata))
                        .unwrap_or_else(|| package_name.clone());
                    crate::registry::traits::VersionInUse {
                        id: id.0,
                        package_name,
                        version,
                        workflow_name: Some(workflow_name),
                        package_hash,
                    }
                },
            )
            .collect();
        // In chunks, to keep under the bind limits.
        for chunk in replaced.chunks(500) {
            let ids: Vec<Uuid> = chunk.iter().map(|(id, ..)| id.0).collect();
            let open = dal
                .workflow_packages()
                .versions_with_open_runs(&ids)
                .await?;
            versions.extend(chunk.iter().filter(|(id, ..)| open.contains(&id.0)).map(
                |(id, package_name, version, package_hash)| crate::registry::traits::VersionInUse {
                    id: id.0,
                    package_name: package_name.clone(),
                    version: version.clone(),
                    workflow_name: None,
                    package_hash: package_hash.clone(),
                },
            ));
        }
        Ok(versions)
    }

    /// The package versions that the execution `execution_id` runs on, from
    /// its version pins, with the source of each version (CLOACINA-T-1372). A
    /// version with no row has no source.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn pinned_packages_of_execution(
        &self,
        execution_id: Uuid,
    ) -> Result<Vec<PinnedPackage>, RegistryError> {
        use crate::database::schema::unified::{
            workflow_execution_package_pins as pins, workflow_packages,
        };
        use crate::database::universal_types::UniversalUuid;

        let exec = UniversalUuid(execution_id);
        let dal = self.dal();
        let pinned: Vec<(UniversalUuid, String, String)> =
            crate::interact_on_backend!(dal, |conn| {
                pins::table
                    .filter(pins::workflow_execution_id.eq(exec))
                    .order(pins::package_name.asc())
                    .select((pins::package_id, pins::package_name, pins::version))
                    .load(conn)
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let ids: Vec<UniversalUuid> = pinned.iter().map(|(id, _, _)| *id).collect();
        let stored: Vec<(UniversalUuid, String)> = if ids.is_empty() {
            Vec::new()
        } else {
            crate::interact_on_backend!(dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::id.eq_any(&ids))
                    .select((workflow_packages::id, workflow_packages::metadata))
                    .load(conn)
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?
        };
        Ok(pinned
            .into_iter()
            .map(|(id, package_name, version)| PinnedPackage {
                package_id: id.0,
                package_name,
                version,
                source: stored
                    .iter()
                    .find(|(sid, _)| *sid == id)
                    .and_then(|(_, m)| {
                        crate::registry::loader::package_loader::source_of_metadata_json(m)
                    }),
            })
            .collect())
    }

    /// Makes an earlier built version of `package_name` the active one, with
    /// no rebuild. Returns the ID of the row that is now active.
    ///
    /// One transaction (CLOACINA-T-1018). The target must have
    /// `build_status = 'success'`. The method marks the active row and all
    /// candidates of the name as superseded. Then it sets the target to
    /// `superseded = false`. The target takes the paused flag of the row that
    /// it replaces, so a paused workflow stays paused. The reconciler loads
    /// the target on its next pass.
    ///
    /// The target loses the reason of an earlier load that failed
    /// (CLOACINA-T-1664): this activation tries its load again.
    ///
    /// Errors: `PackageNotFound` when the version does not exist.
    /// `ValidationError` when the version has no successful build.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::PackageNotFound` when the version does not exist.
    /// Returns `RegistryError::ValidationError` when the version has no successful
    /// build. Returns `RegistryError::Database` when the transaction fails.
    pub async fn activate_package_version(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Uuid, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};

        enum Outcome {
            NotFound,
            NotBuilt(String),
            Active(Uuid),
        }

        let name = package_name.to_string();
        let ver = version.to_string();
        let now = UniversalTimestamp::now();
        let skip_reason = skipped_before_build(version, true);
        let dal = self.dal();
        let outcome: Outcome = crate::interact_on_backend!(dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                let target: Option<(UniversalUuid, String, UniversalBool)> =
                    workflow_packages::table
                        .filter(workflow_packages::package_name.eq(&name))
                        .filter(workflow_packages::version.eq(&ver))
                        .select((
                            workflow_packages::id,
                            workflow_packages::build_status,
                            workflow_packages::superseded,
                        ))
                        .first(tx)
                        .optional()?;
                let Some((target_id, status, superseded)) = target else {
                    return Ok(Outcome::NotFound);
                };
                if status != "success" {
                    return Ok(Outcome::NotBuilt(status));
                }
                if !superseded.is_true() {
                    // Already the active row. CLOACINA-T-1665: with no reason
                    // on the row, a server whose load failed tries at once.
                    diesel::update(workflow_packages::table.find(target_id))
                        .set(workflow_packages::load_error.eq(None::<String>))
                        .execute(tx)?;
                    return Ok(Outcome::Active(target_id.0));
                }

                let replaced: Option<UniversalUuid> = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&name))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .select(workflow_packages::id)
                    .first(tx)
                    .optional()?;

                // Retire the active row and the candidates first: the unique
                // index allows one active row per name. A candidate that waits
                // for its build ends `skipped` (CLOACINA-T-1173).
                skip_pending!(tx, &name, &skip_reason, now)?;
                diesel::update(
                    workflow_packages::table
                        .filter(workflow_packages::package_name.eq(&name))
                        .filter(workflow_packages::superseded.eq(UniversalBool(false))),
                )
                .set((
                    workflow_packages::superseded.eq(UniversalBool(true)),
                    workflow_packages::updated_at.eq(now),
                ))
                .execute(tx)?;

                diesel::update(workflow_packages::table.find(target_id))
                    .set((
                        workflow_packages::superseded.eq(UniversalBool(false)),
                        workflow_packages::load_error.eq(None::<String>),
                        workflow_packages::updated_at.eq(now),
                    ))
                    .execute(tx)?;
                if let Some(replaced) = replaced {
                    copy_pause!(tx, replaced, target_id);
                }
                Ok(Outcome::Active(target_id.0))
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        match outcome {
            Outcome::Active(id) => Ok(id),
            Outcome::NotFound => Err(RegistryError::PackageNotFound {
                package_name: package_name.to_string(),
                version: version.to_string(),
            }),
            Outcome::NotBuilt(status) => Err(RegistryError::ValidationError {
                reason: format!(
                    "version {version} of {package_name} has build status '{status}': \
                     only a version with a successful build can be made active"
                ),
            }),
        }
    }

    /// Goes back to the version `earlier_id` after the load of the active
    /// version `failed_id` of the same package failed (CLOACINA-T-1664).
    /// Returns `true` when the rows changed.
    ///
    /// The method uses one transaction. It changes the rows only when three
    /// conditions hold. The failed row is live (not superseded). The earlier
    /// row has a successful build and the superseded flag. No other version
    /// of the name is active.
    ///
    /// The failed row then gets the superseded flag and `reason` in
    /// `load_error`, and keeps its build status. The earlier row is active
    /// again, and takes the paused flag of the failed row: an operator can
    /// pause or resume the workflow until then. A candidate of the name that waits
    /// for its build does not change: its build makes it active.
    ///
    /// In each other state the method changes nothing and returns `false`.
    /// An example is a second replica whose load of the same version failed:
    /// the first replica changed the rows.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the transaction fails.
    pub async fn return_to_package_version(
        &self,
        failed_id: Uuid,
        earlier_id: Uuid,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};

        let failed = UniversalUuid(failed_id);
        let earlier = UniversalUuid(earlier_id);
        let reason = truncate_reason(reason);
        let now = UniversalTimestamp::now();
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                let live: Option<String> = workflow_packages::table
                    .filter(workflow_packages::id.eq(failed))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .select(workflow_packages::package_name)
                    .first(tx)
                    .optional()?;
                let Some(name) = live else {
                    return Ok(false);
                };
                let earlier_is_built: i64 = workflow_packages::table
                    .filter(workflow_packages::id.eq(earlier))
                    .filter(workflow_packages::package_name.eq(&name))
                    .filter(workflow_packages::superseded.eq(UniversalBool(true)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .count()
                    .get_result(tx)?;
                // The failed row may be a refused one (`failed`), and a newer
                // version may have become active since: that one stays.
                let other_active: i64 = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&name))
                    .filter(workflow_packages::id.ne(failed))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .count()
                    .get_result(tx)?;
                if earlier_is_built == 0 || other_active > 0 {
                    return Ok(false);
                }

                // The failed row first: the unique index allows one active
                // row per name.
                diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(failed)))
                    .set((
                        workflow_packages::superseded.eq(UniversalBool(true)),
                        workflow_packages::load_error.eq(Some(reason)),
                        workflow_packages::updated_at.eq(now),
                    ))
                    .execute(tx)?;
                diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(earlier)))
                    .set((
                        workflow_packages::superseded.eq(UniversalBool(false)),
                        workflow_packages::updated_at.eq(now),
                    ))
                    .execute(tx)?;
                copy_pause!(tx, failed, earlier);
                Ok(true)
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// Inspects a package by ID. Returns the metadata, `build_status` and
    /// `build_error`, whatever the build result. This method does not filter
    /// by `build_status = 'success'`, as `get_package_metadata_by_id` does.
    /// Thus operators see pending, building and failed rows through
    /// `package inspect`.
    ///
    /// It returns only rows with `superseded = false`: the active row or a
    /// candidate. `list_package_versions` gives the superseded history.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn inspect_package_by_id(
        &self,
        package_id: Uuid,
    ) -> Result<Option<InspectedPackage>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        let pkg_id = UniversalUuid(package_id);

        let dal = self.dal();
        let record: Option<UnifiedWorkflowPackage> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::id.eq(pkg_id))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .first::<UnifiedWorkflowPackage>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        record.map(inspected).transpose()
    }

    /// Inspects one version of a package by its name and version, in any
    /// state: active, candidate, failed or superseded (CLOACINA-T-1576). A
    /// package keeps each version number once, so the pair names one row.
    /// `None` when no such row exists, for example after a delete.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn inspect_package_version(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Option<InspectedPackage>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;

        let name = package_name.to_string();
        let version = version.to_string();
        let dal = self.dal();
        let record: Option<UnifiedWorkflowPackage> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::package_name.eq(&name))
                .filter(workflow_packages::version.eq(&version))
                .first::<UnifiedWorkflowPackage>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        record.map(inspected).transpose()
    }

    /// The packages with no version in service (CLOACINA-T-1636). For each
    /// package name that has no built, live row, the result has its newest
    /// live row: `pending`, `building` or `failed`. `list_all_packages` gives
    /// the packages in service.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn list_packages_not_in_service(
        &self,
    ) -> Result<Vec<InspectedPackage>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalBool;

        let dal = self.dal();
        let (in_service, waiting): (Vec<String>, Vec<UnifiedWorkflowPackage>) =
            crate::interact_on_backend!(dal, |conn| {
                let in_service = workflow_packages::table
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .select(workflow_packages::package_name)
                    .load::<String>(conn)?;
                let waiting = workflow_packages::table
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.ne("success"))
                    .order((
                        workflow_packages::created_at.desc(),
                        workflow_packages::package_name.asc(),
                        workflow_packages::id.asc(),
                    ))
                    .load::<UnifiedWorkflowPackage>(conn)?;
                Ok::<_, diesel::result::Error>((in_service, waiting))
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        let mut seen: std::collections::HashSet<String> = in_service.into_iter().collect();
        waiting
            .into_iter()
            .filter(|record| seen.insert(record.package_name.clone()))
            .map(inspected)
            .collect()
    }

    /// Deletes a package version by the ID of its row, as
    /// `delete_package_metadata` does (CLOACINA-T-1098).
    pub(super) async fn delete_package_metadata_by_id(
        &self,
        package_id: Uuid,
    ) -> Result<(), RegistryError> {
        let dal = self.dal();
        dal.workflow_packages()
            .delete_package_metadata_by_id(package_id)
            .await
    }

    // ========================================================================
    // Build queue (COLLIERY-I-0096)
    // ========================================================================

    /// Claims a pending build for the compiler. The result holds all that the
    /// compiler needs to get the source and make a cdylib.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the claim transaction fails.
    pub async fn claim_next_build(&self) -> Result<Option<ClaimedBuild>, RegistryError> {
        claim_next_build(&self.database).await
    }

    /// Records a successful build of a claimed row. It writes the compiled
    /// bytes and moves the row to `success`.
    ///
    /// When the row is no longer in the `building` state, it returns a
    /// `RegistryError::Database` error ("stale build claim"). This guard
    /// stops the race of COR-16. Without it, two compilers on the same row
    /// both succeed, and the second writes over the first.
    ///
    /// **Note on the guard column (COR-16):** the spec asked for a filter on
    /// `compiler_instance_id`. `workflow_packages` has no such column: that
    /// ID lives only in memory and in audit events. A new column needs a
    /// migration, which this change did not include. The filter on
    /// `build_status = 'building'` is a cheaper guard that also stops the
    /// race.
    ///
    /// Only `claim_next_build` moves a row from `pending` to `building`,
    /// with `FOR UPDATE SKIP LOCKED`. Thus only one caller can hold the
    /// `building` state at a time. After the move to `success`, the filter
    /// of the second caller finds no row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the update fails, or when the claim
    /// is stale.
    pub async fn mark_build_success(
        &self,
        package_id: Uuid,
        compiled: Vec<u8>,
    ) -> Result<(), RegistryError> {
        self.mark_build_success_with_docs(
            package_id,
            compiled,
            std::collections::HashMap::new(),
            Vec::new(),
            Vec::new(),
        )
        .await
    }

    /// Does the same as [`Self::mark_build_success`]. It also puts the
    /// "what and why" documentation of each task, from the compiler parse,
    /// into the stored metadata (CLOACINA-T-0752). The key of `task_docs` is
    /// the local task ID. The method ignores IDs that match no task. A task
    /// that is not in the map keeps `None` docs.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the update fails, or when the claim
    /// is stale. A failed read of the build metadata is not an error: the method
    /// logs it and records the build.
    pub async fn mark_build_success_with_docs(
        &self,
        package_id: Uuid,
        compiled: Vec<u8>,
        task_docs: std::collections::HashMap<
            String,
            crate::registry::loader::package_loader::TaskDocs,
        >,
        declared_params: Vec<cloacina_api_types::InputSlot>,
        declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,
    ) -> Result<(), RegistryError> {
        // Extract the authoritative metadata (executable `workflow_name`, task
        // list, graph data, triggers) from the freshly compiled cdylib and
        // merge it into the stored row's `metadata` JSON. At upload time the
        // row only carries manifest-derived fields (no workflow_name, empty
        // tasks); the cdylib is the only place the real workflow name lives.
        // Persisting it here is what lets the UI/API resolve and execute a
        // workflow by name when package name ≠ workflow name.
        // (CLOACINA-T-0671 / CLOACINA-T-0663)
        let merged_metadata_json: Option<String> = match self
            .extract_and_merge_build_metadata(
                package_id,
                &compiled,
                &task_docs,
                &declared_params,
                &declared_surfaces,
            )
            .await
        {
            Ok(json) => json,
            Err(e) => {
                // Metadata extraction is best-effort: a failure here must not
                // block recording the successful build (the compiled bytes are
                // still valid and loadable). Log and proceed without updating
                // the metadata column.
                tracing::warn!(
                    %package_id,
                    error = %e,
                    "failed to extract/merge build metadata; recording build success without metadata update"
                );
                None
            }
        };

        // No document: this path opens the library in the calling process
        // (embedded use and tests). The compiler service uses
        // `mark_build_success_described`.
        self.finish_build(package_id, compiled, merged_metadata_json, None, None)
            .await
    }

    /// Records a successful build with the full metadata document that the
    /// describe child of the compiler wrote (CLOACINA-T-1074).
    ///
    /// This method does not open the compiled library. Some fields of the
    /// `metadata` JSON of the row came from the library before. The method
    /// now takes them from `document`: the workflow name, the task list, the
    /// graph data, the subscriptions, and the declared params and surfaces.
    /// It stores `document` in `metadata_document` with its format version,
    /// and clears `describe_error`.
    ///
    /// `task_docs`, `declared_params` and `declared_surfaces` come from the
    /// parse of the package source by the compiler. The caller has already
    /// put them into `document` with
    /// [`PackageDescription::overlay_source_parse`](crate::registry::package_description::PackageDescription::overlay_source_parse).
    ///
    /// The swap of the active version is that of
    /// [`Self::mark_build_success_with_docs`].
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when a query or the update fails, or when
    /// the claim is stale. Returns `RegistryError::Serialization` when the metadata
    /// or `document` does not convert to or from JSON.
    pub async fn mark_build_success_described(
        &self,
        package_id: Uuid,
        compiled: Vec<u8>,
        document: &crate::registry::package_description::PackageDescription,
        task_docs: std::collections::HashMap<
            String,
            crate::registry::loader::package_loader::TaskDocs,
        >,
        declared_params: Vec<cloacina_api_types::InputSlot>,
        declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,
    ) -> Result<(), RegistryError> {
        let merged = self
            .merge_described_build_metadata(
                package_id,
                document,
                &task_docs,
                &declared_params,
                &declared_surfaces,
            )
            .await?;
        let document_json =
            serde_json::to_string(document).map_err(RegistryError::Serialization)?;
        // CLOACINA-T-1086: a Rust build passed the describe, which loads the
        // library with this binary's fidius host, so it has this binary's
        // plugin interface version. A Python package has none, but the native
        // providers that it bundles have (CLOACINA-T-1734).
        let has_native_code =
            document.language != "python" || self.has_native_provider(package_id).await?;
        let plugin_interface =
            has_native_code.then_some(crate::fleet::PLUGIN_INTERFACE_VERSION as i32);
        self.finish_build(
            package_id,
            compiled,
            merged,
            Some((document_json, document.format_version as i32)),
            plugin_interface,
        )
        .await
    }

    /// The `metadata` JSON of the row after a described build. It is the
    /// stored JSON, with the fields that come from the code replaced from
    /// `document`. `None` when the row does not exist.
    async fn merge_described_build_metadata(
        &self,
        package_id: Uuid,
        document: &crate::registry::package_description::PackageDescription,
        task_docs: &std::collections::HashMap<
            String,
            crate::registry::loader::package_loader::TaskDocs,
        >,
        source_declared_params: &[cloacina_api_types::InputSlot],
        source_declared_surfaces: &[cloacina_api_types::DeclaredSurface],
    ) -> Result<Option<String>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let record: Option<UnifiedWorkflowPackage> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .first::<UnifiedWorkflowPackage>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let Some(record) = record else {
            return Ok(None);
        };
        let mut merged: crate::registry::loader::package_loader::PackageMetadata =
            serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;

        if document.language == "python" {
            // As before the document existed: a Python row gets the source
            // parse at build, and its task list at load
            // (`persist_task_graph_db`).
            merged.declared_params = source_declared_params.to_vec();
            merged.declared_surfaces = source_declared_surfaces.to_vec();
        } else {
            // CLOACINA-T-0736: the compiled code is authoritative for
            // workflow_name; a manifest value that disagrees is replaced.
            if !merged.workflow_name.is_empty()
                && !document.workflow_name.is_empty()
                && merged.workflow_name != document.workflow_name
            {
                tracing::warn!(
                    manifest = %merged.workflow_name,
                    code = %document.workflow_name,
                    package = %record.package_name,
                    "package.toml workflow_name disagrees with the compiled code — \
                     the code value wins (drop the manifest line; it is optional)"
                );
            }
            document.merge_into_legacy(&mut merged);
        }
        merged.task_docs = task_docs.clone();

        let json = serde_json::to_string(&merged).map_err(RegistryError::Serialization)?;
        Ok(Some(json))
    }

    /// Writes a finished build. It writes the compiled bytes, the new
    /// `metadata` JSON and the metadata document, when they exist. Then it
    /// swaps the active version.
    async fn finish_build(
        &self,
        package_id: Uuid,
        compiled: Vec<u8>,
        merged_metadata_json: Option<String>,
        document: Option<(String, i32)>,
        plugin_interface: Option<i32>,
    ) -> Result<(), RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{
            UniversalBinary, UniversalTimestamp, UniversalUuid,
        };

        let pid = UniversalUuid(package_id);
        let now = UniversalTimestamp::now();
        let bytes = UniversalBinary::new(compiled);
        let meta = merged_metadata_json;
        // A build with no document leaves the row "not described": a document
        // of an earlier build of the row does not describe the new bytes.
        let (document_json, document_version) = match document {
            Some((json, version)) => (Some(json), Some(version)),
            None => (None, None),
        };
        let dal = self.dal();
        // CLOACINA-T-1018: the swap. One transaction retires the active row of
        // the same name and makes this row `success`. Until here the old
        // version was active and loaded; a failed build never gets here.
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use crate::database::universal_types::UniversalBool;
            use diesel::prelude::*;
            let swap = conn.write_transaction::<usize, diesel::result::Error, _>(|tx| {
                // A no-change write first: on PostgreSQL it locks the row before
                // the read, so a resume cannot come in between (CLOACINA-T-1698).
                diesel::update(workflow_packages::table.find(pid))
                    .set(workflow_packages::updated_at.eq(workflow_packages::updated_at))
                    .execute(tx)?;
                // Only a live claim may swap: `building` and not superseded.
                // A candidate that a newer upload or an activation replaced
                // is superseded, so its late build cannot become active.
                let name: Option<String> = workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("building"))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .select(workflow_packages::package_name)
                    .first(tx)
                    .optional()?;
                let Some(name) = name else {
                    // CLOACINA-T-1173: a build that a newer version
                    // superseded while it ran ends `skipped`, not `building`
                    // (which the stale sweeper would put back to `pending`).
                    diesel::update(
                        workflow_packages::table
                            .filter(workflow_packages::id.eq(pid))
                            .filter(workflow_packages::build_status.eq("building"))
                            .filter(workflow_packages::superseded.eq(UniversalBool(true))),
                    )
                    .set((
                        workflow_packages::build_status.eq(BUILD_SKIPPED),
                        workflow_packages::build_error.eq(Some(SKIPPED_WHILE_BUILDING)),
                        workflow_packages::build_claimed_at.eq::<Option<UniversalTimestamp>>(None),
                        workflow_packages::updated_at.eq(now),
                    ))
                    .execute(tx)?;
                    return Ok(0);
                };
                // Retire the active row first: the unique index allows one
                // active row per name.
                let active = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&name))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(workflow_packages::build_status.eq("success"))
                    .filter(workflow_packages::id.ne(pid));
                let replaced: Option<UniversalUuid> =
                    active.select(workflow_packages::id).first(tx).optional()?;
                diesel::update(active)
                    .set((
                        workflow_packages::superseded.eq(UniversalBool(true)),
                        workflow_packages::updated_at.eq(now),
                    ))
                    .execute(tx)?;
                let target = workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("building"))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)));
                let n = match meta {
                    Some(meta) => diesel::update(target)
                        .set((
                            workflow_packages::build_status.eq("success"),
                            workflow_packages::compiled_data.eq(Some(bytes)),
                            workflow_packages::compiled_at.eq(Some(now)),
                            workflow_packages::build_error.eq::<Option<String>>(None),
                            // CLOACINA-T-1665: no server has tried this build.
                            workflow_packages::load_error.eq::<Option<String>>(None),
                            workflow_packages::metadata.eq(meta),
                            workflow_packages::metadata_document.eq(document_json),
                            workflow_packages::metadata_document_version.eq(document_version),
                            workflow_packages::describe_error.eq::<Option<String>>(None),
                            workflow_packages::plugin_interface_version.eq(plugin_interface),
                            // CLOACINA-T-1085: a finished build needs nothing.
                            workflow_packages::needs_new_build.eq::<Option<String>>(None),
                        ))
                        .execute(tx)?,
                    None => diesel::update(target)
                        .set((
                            workflow_packages::build_status.eq("success"),
                            workflow_packages::compiled_data.eq(Some(bytes)),
                            workflow_packages::compiled_at.eq(Some(now)),
                            workflow_packages::build_error.eq::<Option<String>>(None),
                            // CLOACINA-T-1665: no server has tried this build.
                            workflow_packages::load_error.eq::<Option<String>>(None),
                            workflow_packages::metadata_document.eq(document_json),
                            workflow_packages::metadata_document_version.eq(document_version),
                            workflow_packages::describe_error.eq::<Option<String>>(None),
                            workflow_packages::plugin_interface_version.eq(plugin_interface),
                            // CLOACINA-T-1085: a finished build needs nothing.
                            workflow_packages::needs_new_build.eq::<Option<String>>(None),
                        ))
                        .execute(tx)?,
                };
                if n == 0 {
                    // The claim was lost between the read and the write: undo
                    // the retire so the old version stays active.
                    return Err(diesel::result::Error::RollbackTransaction);
                }
                if let Some(replaced) = replaced {
                    copy_pause!(tx, replaced, pid);
                }
                Ok(n)
            });
            match swap {
                Err(diesel::result::Error::RollbackTransaction) => Ok(0),
                other => other,
            }
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        if updated == 0 {
            return Err(RegistryError::Database(format!(
                "stale build claim on package {pid}: row no longer in 'building' state \
                 or replaced by a newer upload — this build does not become active"
            )));
        }
        Ok(())
    }

    /// Sets the `paused` flag of a package row by ID (CLOACINA-T-0749). Returns
    /// `true` when the method changed a row. It does not change a row that
    /// another version replaced (CLOACINA-T-1698). The execute chokepoint
    /// refuses new executions of a paused package, and the scheduler starts
    /// none. Running executions continue.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn set_package_paused(
        &self,
        package_id: Uuid,
        paused: bool,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let now = UniversalTimestamp::now();
        let paused_val = UniversalBool::from(paused);
        let paused_at_val: Option<UniversalTimestamp> = if paused { Some(now) } else { None };

        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .find(pid)
                    .filter(workflow_packages::superseded.eq(UniversalBool(false))),
            )
            .set((
                workflow_packages::paused.eq(paused_val),
                workflow_packages::paused_at.eq(paused_at_val),
                workflow_packages::updated_at.eq(now),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        Ok(updated > 0)
    }

    /// Extracts metadata from new compiled cdylib bytes. It merges the
    /// fields that the cdylib owns (workflow name, tasks, graph data,
    /// triggers) into the stored `PackageMetadata` of the row. It returns the
    /// new serialized JSON.
    ///
    /// Returns `Ok(None)` when there is nothing to write: no compiled bytes,
    /// or no metadata in the cdylib. The caller then does not update the
    /// metadata column. The identity fields of the package (`package_name`,
    /// `version`, `description`, `author`) keep their values from the row.
    /// Only the fields from the cdylib change (CLOACINA-T-0671, CLOACINA-T-0663).
    async fn extract_and_merge_build_metadata(
        &self,
        package_id: Uuid,
        compiled: &[u8],
        task_docs: &std::collections::HashMap<
            String,
            crate::registry::loader::package_loader::TaskDocs,
        >,
        source_declared_params: &[cloacina_api_types::InputSlot],
        source_declared_surfaces: &[cloacina_api_types::DeclaredSurface],
    ) -> Result<Option<String>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        if compiled.is_empty() {
            // Pure-Python packages have no cdylib to extract from. CLOACINA-T-0760:
            // if the compiler parsed declared params from the Python source,
            // persist them onto the stored (manifest-derived) metadata — this is
            // the Python parity carry path. CLOACINA-T-0754: the docstring
            // what/why parse rides the same carry (persist_task_graph_db
            // re-merges it when it writes the task list at load).
            if source_declared_params.is_empty()
                && source_declared_surfaces.is_empty()
                && task_docs.is_empty()
            {
                return Ok(None);
            }
            let pid = UniversalUuid(package_id);
            let dal = self.dal();
            let record: Option<UnifiedWorkflowPackage> = crate::interact_on_backend!(dal, |conn| {
                use diesel::prelude::*;
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .first::<UnifiedWorkflowPackage>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
            let record = match record {
                Some(r) => r,
                None => return Ok(None),
            };
            let mut merged: crate::registry::loader::package_loader::PackageMetadata =
                serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;
            merged.declared_params = source_declared_params.to_vec();
            // CLOACINA-T-0770: carry source-parsed CG boundary surfaces too.
            merged.declared_surfaces = source_declared_surfaces.to_vec();
            // CLOACINA-T-0754: preserve the raw docstring parse — the Python
            // task list doesn't exist yet (written at load by
            // persist_task_graph_db, which merges docs from this map).
            merged.task_docs = task_docs.clone();
            let json = serde_json::to_string(&merged).map_err(RegistryError::Serialization)?;
            return Ok(Some(json));
        }

        // Pull the authoritative fields out of the compiled library.
        let loader = crate::registry::loader::package_loader::PackageLoader::new()
            .map_err(|e| RegistryError::Internal(format!("loader init failed: {e}")))?;
        let extracted = loader
            .extract_metadata(compiled)
            .await
            .map_err(|e| RegistryError::Internal(format!("metadata extraction failed: {e}")))?;

        // Read the row's existing stored metadata so we keep identity fields.
        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let record: Option<UnifiedWorkflowPackage> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .first::<UnifiedWorkflowPackage>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        let record = match record {
            Some(r) => r,
            None => return Ok(None),
        };

        // Start from the existing metadata (preserves package_name, version,
        // description, author) and overwrite the cdylib-derived fields.
        let mut merged: crate::registry::loader::package_loader::PackageMetadata =
            serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;

        // CLOACINA-T-0736: the COMPILED CODE is authoritative for
        // workflow_name — the manifest value is at most a pre-build hint.
        // A disagreement is the CLOACINA-T-0666 drift class: never silently prefer
        // the manifest; adopt the code value and warn loudly so the author
        // fixes (or deletes) the stale manifest line.
        if !merged.workflow_name.is_empty()
            && !extracted.workflow_name.is_empty()
            && merged.workflow_name != extracted.workflow_name
        {
            tracing::warn!(
                manifest = %merged.workflow_name,
                code = %extracted.workflow_name,
                package = %record.package_name,
                "package.toml workflow_name disagrees with the compiled code —                  the code value wins (drop the manifest line; it is optional)"
            );
        }
        merged.workflow_name = extracted.workflow_name;
        merged.tasks = extracted.tasks;
        merged.graph_data = extracted.graph_data;
        merged.architecture = extracted.architecture;
        merged.symbols = extracted.symbols;
        merged.workflow_triggers = extracted.workflow_triggers;
        merged.workflow_reactor_subscriptions = extracted.workflow_reactor_subscriptions;
        // COLLIERY-I-0127: persist the declared input params from the cdylib's
        // input-interface entrypoint.
        merged.declared_params = extracted.declared_params;
        // COLLIERY-I-0127 (CLOACINA-T-0758): persist the non-workflow surface interfaces
        // (graph/reactor/accumulator) for injection validation.
        merged.declared_surfaces = extracted.declared_surfaces;

        // CLOACINA-T-0752: overlay compiler-parsed doc-comment "what & why" onto
        // the cdylib-extracted task list, matched by local id. FFI metadata
        // carries no docs, so this is the only place they land.
        if !task_docs.is_empty() {
            for task in merged.tasks.iter_mut() {
                if let Some(docs) = task_docs.get(&task.local_id) {
                    task.doc_what = docs.what.clone();
                    task.doc_why = docs.why.clone();
                }
            }
        }
        // CLOACINA-T-0754: also persist the RAW doc map. Python packages have no
        // tasks at build time (no cdylib) — their task list is written later by
        // persist_task_graph_db, which re-merges docs from this map.
        merged.task_docs = task_docs.clone();

        let json = serde_json::to_string(&merged).map_err(RegistryError::Serialization)?;
        Ok(Some(json))
    }

    /// Writes a task list (local IDs and dependency edges) into the stored
    /// `PackageMetadata` of the row. The Python load path uses it, because it
    /// has no cdylib to read. The reconciler gives the task graph that it
    /// read from the scoped Runtime (CLOACINA-T-0672).
    pub(super) async fn persist_task_graph_db(
        &self,
        package_id: Uuid,
        tasks: Vec<(String, Vec<String>)>,
    ) -> Result<(), RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;
        use crate::registry::loader::package_loader::TaskMetadata;

        let pid = UniversalUuid(package_id);

        // Read the existing metadata so we preserve identity + workflow_name.
        let dal = self.dal();
        let record: Option<UnifiedWorkflowPackage> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .first::<UnifiedWorkflowPackage>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        let record = match record {
            Some(r) => r,
            None => return Ok(()),
        };

        let mut merged: crate::registry::loader::package_loader::PackageMetadata =
            serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;

        let workflow = if merged.workflow_name.is_empty() {
            merged.package_name.clone()
        } else {
            merged.workflow_name.clone()
        };
        merged.tasks = tasks
            .iter()
            .enumerate()
            .map(|(i, (id, deps))| TaskMetadata {
                index: i as u32,
                local_id: id.clone(),
                namespaced_id_template: format!(
                    "{{tenant}}::{}::{}::{}",
                    merged.package_name, workflow, id
                ),
                dependencies: deps.clone(),
                description: String::new(),
                source_location: String::new(),
                // CLOACINA-T-0754: re-merge the compiler's build-time doc parse
                // (stored on the metadata by mark_build_success_with_docs) so
                // Python docstring what/why survive the load-time task rewrite.
                doc_what: merged.task_docs.get(id).and_then(|d| d.what.clone()),
                doc_why: merged.task_docs.get(id).and_then(|d| d.why.clone()),
            })
            .collect();

        let json = serde_json::to_string(&merged).map_err(RegistryError::Serialization)?;

        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
                .set(workflow_packages::metadata.eq(json))
                .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        if updated == 0 {
            tracing::warn!(%package_id, "persist_task_graph_db updated no rows");
        }
        Ok(())
    }

    /// Records a failed build. A long error keeps its end: the last 64 KiB,
    /// from a character boundary. When the row is no longer in the `building`
    /// state, it returns a `RegistryError::Database` error ("stale build
    /// claim"). This is the race guard of [`Self::mark_build_success`]
    /// (COR-16).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the update fails, or when the claim
    /// is stale.
    pub async fn mark_build_failed(
        &self,
        package_id: Uuid,
        error: &str,
    ) -> Result<(), RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        // The end of the output holds the error (CLOACINA-T-1394).
        let truncated = truncate_reason(error);
        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("building")),
            )
            .set((
                workflow_packages::build_status.eq("failed"),
                workflow_packages::build_error.eq(Some(truncated)),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        if updated == 0 {
            return Err(RegistryError::Database(format!(
                "stale build claim on package {pid}: row no longer in 'building' state \
                 — another compiler must have raced this mark_build_failed"
            )));
        }
        Ok(())
    }

    /// Records that the load refuses a built package (CLOACINA-T-1027). A
    /// task of the package names an agent pool that the tenant does not
    /// have. Or a task asks for more than one agent of its pool can hold. The
    /// row goes from `success` to `failed`, with the reason in `build_error`.
    /// The package routes and `cloacinactl package inspect` show this for a
    /// failed build.
    ///
    /// The method changes only a `success` row, and never a running build.
    /// Returns `true` when the row changed.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn refuse_package(
        &self,
        package_id: Uuid,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let reason = reason.to_string();
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("success")),
            )
            .set((
                workflow_packages::build_status.eq("failed"),
                workflow_packages::build_error.eq(Some(reason)),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// Sets a built package back to `pending`, so the compiler rebuilds it
    /// from its kept source (CLOACINA-T-0835: the recompile signal after an
    /// upgrade). The reconciler uses it when a load fails with a
    /// STALE-ARTIFACT error: a new fidius ABI, or a `CloacinaPlugin`
    /// interface hash that does not match. The recorded artifact is older
    /// than the ABI that the host expects, and only a rebuild fixes it.
    ///
    /// It changes only `success` and `failed` rows. It never changes a
    /// running `building` claim. Returns `true` when the row changed.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn request_recompile(&self, package_id: Uuid) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq_any(["success", "failed"])),
            )
            .set((
                workflow_packages::build_status.eq("pending"),
                workflow_packages::build_error.eq(None::<String>),
                workflow_packages::build_claimed_at
                    .eq(None::<crate::database::universal_types::UniversalTimestamp>),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    // ========================================================================
    // The plugin interface of a build (CLOACINA-T-1085)
    // ========================================================================

    /// The packages in service that a compiler of this build checks for its
    /// plugin interface. These are active rows (`success`, not superseded)
    /// with a `plugin_interface_version` that is NULL or not
    /// [`PLUGIN_INTERFACE_VERSION`](crate::fleet::PLUGIN_INTERFACE_VERSION).
    /// The rows also have no check for that version yet. Oldest upload
    /// first, at most `limit` rows. The list leaves out a row whose
    /// maintenance fetch waits for its next try (`fetch_retry_at` later than
    /// now, CLOACINA-T-1499).
    ///
    /// The compiler checks each row once for each interface version. The
    /// check records `interface_checked_for`, also when it marks the row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn list_packages_to_check_interface(
        &self,
        limit: i64,
    ) -> Result<Vec<InterfaceCheck>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};

        let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
        let now = UniversalTimestamp::now();
        let dal = self.dal();
        let rows: Vec<(UniversalUuid, String, String, Option<i32>, i32)> =
            crate::interact_on_backend!(dal, |conn| {
                use diesel::prelude::*;
                workflow_packages::table
                    .filter(workflow_packages::build_status.eq("success"))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .filter(
                        workflow_packages::plugin_interface_version
                            .is_null()
                            .or(workflow_packages::plugin_interface_version.ne(current)),
                    )
                    .filter(
                        workflow_packages::interface_checked_for
                            .is_null()
                            .or(workflow_packages::interface_checked_for.ne(current)),
                    )
                    .filter(
                        workflow_packages::fetch_retry_at
                            .is_null()
                            .or(workflow_packages::fetch_retry_at.le(Some(now))),
                    )
                    .order(workflow_packages::created_at.asc())
                    .limit(limit)
                    .select((
                        workflow_packages::id,
                        workflow_packages::package_name,
                        workflow_packages::version,
                        workflow_packages::plugin_interface_version,
                        workflow_packages::fetch_failures,
                    ))
                    .load(conn)
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(rows
            .into_iter()
            .map(
                |(id, package_name, version, piv, failures)| InterfaceCheck {
                    id: id.0,
                    package_name,
                    version,
                    plugin_interface_version: piv.and_then(|v| u32::try_from(v).ok()),
                    fetch_failures: u32::try_from(failures).unwrap_or(0),
                },
            )
            .collect())
    }

    /// Records that the build of a package in service has the plugin
    /// interface of this build. Its stored library opened, or its rebuild had
    /// the interface. It clears a mark. Returns `true` when the method wrote
    /// the row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn record_interface_current(&self, package_id: Uuid) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("success")),
            )
            .set((
                workflow_packages::plugin_interface_version.eq(Some(current)),
                workflow_packages::interface_checked_for.eq(Some(current)),
                workflow_packages::needs_new_build.eq::<Option<String>>(None),
                workflow_packages::fetch_failures.eq(0),
                workflow_packages::fetch_retry_at.eq(None::<UniversalTimestamp>),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// Records that the compiler checked a package for the plugin interface
    /// of this build, and that no action is necessary. This is a Python
    /// package (no interface), or a library that does not open for a reason
    /// other than its interface. Returns `true` when the method wrote the
    /// row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn record_interface_checked(&self, package_id: Uuid) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
                .set((
                    workflow_packages::interface_checked_for.eq(Some(current)),
                    workflow_packages::fetch_failures.eq(0),
                    workflow_packages::fetch_retry_at.eq(None::<UniversalTimestamp>),
                ))
                .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// Marks a package in service as "needs a new publish" (CLOACINA-T-1085).
    /// Its rebuild from kept source still had another plugin interface, or
    /// failed. The row stays `success` and in service. Agents of its
    /// interface still run it during a roll.
    ///
    /// When the caller gives `built_for`, the method writes it to
    /// `plugin_interface_version`. Dispatch then sends the package only to
    /// agents of that interface. Returns `true` when the method wrote the row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn mark_needs_new_build(
        &self,
        package_id: Uuid,
        built_for: Option<u32>,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
        let reason = truncate_reason(reason);
        let built_for = built_for.and_then(|v| i32::try_from(v).ok());
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            let target = workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .filter(workflow_packages::build_status.eq("success"));
            match built_for {
                Some(v) => diesel::update(target)
                    .set((
                        workflow_packages::interface_checked_for.eq(Some(current)),
                        workflow_packages::needs_new_build.eq(Some(reason)),
                        workflow_packages::plugin_interface_version.eq(Some(v)),
                        workflow_packages::fetch_failures.eq(0),
                        workflow_packages::fetch_retry_at.eq(None::<UniversalTimestamp>),
                    ))
                    .execute(conn),
                None => diesel::update(target)
                    .set((
                        workflow_packages::interface_checked_for.eq(Some(current)),
                        workflow_packages::needs_new_build.eq(Some(reason)),
                        workflow_packages::fetch_failures.eq(0),
                        workflow_packages::fetch_retry_at.eq(None::<UniversalTimestamp>),
                    ))
                    .execute(conn),
            }
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// Records the failed maintenance fetches of a package in service since
    /// its last interface check (CLOACINA-T-1499), and its next try. The row
    /// is not due for its interface check for `wait`. Returns `true` when the
    /// method writes the row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn record_fetch_failure(
        &self,
        package_id: Uuid,
        failures: u32,
        wait: std::time::Duration,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let failures = i32::try_from(failures).unwrap_or(i32::MAX);
        let retry_at = retry_at_after(wait);
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("success")),
            )
            .set((
                workflow_packages::fetch_failures.eq(failures),
                workflow_packages::fetch_retry_at.eq(Some(retry_at)),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// Puts off the interface check of a package in service for `wait`
    /// (CLOACINA-T-1499). The method counts no failed fetch. The maintenance
    /// fetch could not read the package sources of the tenant, and the fault
    /// is not in the package. Returns `true` when the method writes the row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn defer_interface_check(
        &self,
        package_id: Uuid,
        wait: std::time::Duration,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let retry_at = retry_at_after(wait);
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("success")),
            )
            .set(workflow_packages::fetch_retry_at.eq(Some(retry_at)))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// Writes the rebuild from kept source of a package in service, in place
    /// (CLOACINA-T-1085). The row stays `success` and in service. It gets the
    /// new library, its metadata document, the plugin interface of this build
    /// and the record of the check. The builds of the version for other targets
    /// go, because they have the old interface. The compiler of each target
    /// builds them again.
    ///
    /// The caller uses it when the rebuild has the interface of this build. Returns `true` when the method wrote the
    /// row, and `false` when the row is no longer in service.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when a query or the update fails.
    /// Returns `RegistryError::Serialization` when the metadata or `document`
    /// does not convert to or from JSON.
    pub async fn replace_build_in_place(
        &self,
        package_id: Uuid,
        compiled: Vec<u8>,
        document: &crate::registry::package_description::PackageDescription,
        task_docs: std::collections::HashMap<
            String,
            crate::registry::loader::package_loader::TaskDocs,
        >,
        declared_params: Vec<cloacina_api_types::InputSlot>,
        declared_surfaces: Vec<cloacina_api_types::DeclaredSurface>,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::{
            package_artifacts, package_providers, workflow_packages,
        };
        use crate::database::universal_types::{
            UniversalBinary, UniversalBool, UniversalTimestamp, UniversalUuid,
        };

        let Some(merged) = self
            .merge_described_build_metadata(
                package_id,
                document,
                &task_docs,
                &declared_params,
                &declared_surfaces,
            )
            .await?
        else {
            return Ok(false);
        };
        let document_json =
            serde_json::to_string(document).map_err(RegistryError::Serialization)?;
        let document_version = document.format_version as i32;
        let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
        let interface = (document.language != "python").then_some(current);
        let pid = UniversalUuid(package_id);
        let now = UniversalTimestamp::now();
        let bytes = UniversalBinary::new(compiled);
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                let updated = diesel::update(
                    workflow_packages::table
                        .filter(workflow_packages::id.eq(pid))
                        .filter(workflow_packages::build_status.eq("success"))
                        .filter(workflow_packages::superseded.eq(UniversalBool(false))),
                )
                .set((
                    workflow_packages::compiled_data.eq(Some(bytes)),
                    workflow_packages::compiled_at.eq(Some(now)),
                    workflow_packages::updated_at.eq(now),
                    workflow_packages::metadata.eq(merged),
                    workflow_packages::metadata_document.eq(Some(document_json)),
                    workflow_packages::metadata_document_version.eq(Some(document_version)),
                    workflow_packages::describe_error.eq::<Option<String>>(None),
                    workflow_packages::plugin_interface_version.eq(interface),
                    workflow_packages::interface_checked_for.eq(Some(current)),
                    workflow_packages::needs_new_build.eq::<Option<String>>(None),
                    workflow_packages::fetch_failures.eq(0),
                    workflow_packages::fetch_retry_at.eq(None::<UniversalTimestamp>),
                ))
                .execute(tx)?;
                if updated > 0 {
                    let (name, version): (String, String) = workflow_packages::table
                        .filter(workflow_packages::id.eq(pid))
                        .select((workflow_packages::package_name, workflow_packages::version))
                        .first(tx)?;
                    diesel::delete(
                        package_artifacts::table
                            .filter(package_artifacts::package_name.eq(&name))
                            .filter(package_artifacts::version.eq(&version)),
                    )
                    .execute(tx)?;
                    diesel::delete(
                        package_providers::table
                            .filter(package_providers::package_name.eq(&name))
                            .filter(package_providers::version.eq(&version))
                            .filter(package_providers::target_triple.is_not_null()),
                    )
                    .execute(tx)?;
                }
                Ok(updated)
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// The one rebuild for each interface version on the in-process path
    /// (CLOACINA-T-1085). It is for a daemon, for embedded use and for a
    /// server with single trust. A library of another interface did not load
    /// here.
    ///
    /// When the row has no check for the interface of this build, the method
    /// records the check and sets the row back to `pending`. The compiler
    /// then builds it again from kept source ([`InterfaceRebuild::Requested`]).
    /// When the row has the check, the rebuild happened already. The method
    /// then marks the row "needs a new publish" with `reason`
    /// ([`InterfaceRebuild::Marked`]). It never changes a running build.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn request_interface_rebuild(
        &self,
        package_id: Uuid,
        built_for: Option<u32>,
        reason: &str,
    ) -> Result<InterfaceRebuild, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
        let dal = self.dal();
        let requested: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq_any(["success", "failed"]))
                    .filter(
                        workflow_packages::interface_checked_for
                            .is_null()
                            .or(workflow_packages::interface_checked_for.ne(current)),
                    ),
            )
            .set((
                workflow_packages::build_status.eq("pending"),
                workflow_packages::build_error.eq(None::<String>),
                workflow_packages::build_claimed_at
                    .eq(None::<crate::database::universal_types::UniversalTimestamp>),
                workflow_packages::interface_checked_for.eq(Some(current)),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        if requested > 0 {
            return Ok(InterfaceRebuild::Requested);
        }
        if self
            .mark_needs_new_build(package_id, built_for, reason)
            .await?
        {
            Ok(InterfaceRebuild::Marked)
        } else {
            Ok(InterfaceRebuild::Unchanged)
        }
    }

    /// Ends the build of a row after the one rebuild for the interface of
    /// this build (CLOACINA-T-1085). The in-process path asked for the
    /// rebuild ([`Self::request_interface_rebuild`]), and the result still
    /// had another interface. The row goes back to `success` with its earlier
    /// library, and the mark "needs a new publish". It stays in service. For
    /// any other build, the method writes nothing and returns `false`. A new
    /// upload of another interface fails as a build does.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn end_interface_rebuild(
        &self,
        package_id: Uuid,
        built_for: Option<u32>,
        reason: &str,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let current = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
        let reason = truncate_reason(reason);
        let built_for = built_for.and_then(|v| i32::try_from(v).ok());
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("building"))
                    .filter(workflow_packages::interface_checked_for.eq(current))
                    .filter(workflow_packages::compiled_data.is_not_null()),
            )
            .set((
                workflow_packages::build_status.eq("success"),
                workflow_packages::build_error.eq(None::<String>),
                workflow_packages::build_claimed_at
                    .eq(None::<crate::database::universal_types::UniversalTimestamp>),
                workflow_packages::needs_new_build.eq(Some(reason)),
                workflow_packages::plugin_interface_version.eq(built_for),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// The packages in service that need a new publish (CLOACINA-T-1085),
    /// by name.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn list_packages_needing_new_build(
        &self,
    ) -> Result<Vec<PackageNeedingNewBuild>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        let dal = self.dal();
        type Row = (UniversalUuid, String, String, Option<i32>, Option<String>);
        let rows: Vec<Row> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::build_status.eq("success"))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::needs_new_build.is_not_null())
                .order(workflow_packages::package_name.asc())
                .select((
                    workflow_packages::id,
                    workflow_packages::package_name,
                    workflow_packages::version,
                    workflow_packages::plugin_interface_version,
                    workflow_packages::needs_new_build,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(rows
            .into_iter()
            .map(
                |(id, package_name, version, piv, reason)| PackageNeedingNewBuild {
                    id: id.0,
                    package_name,
                    version,
                    built_for: piv.and_then(|v| u32::try_from(v).ok()),
                    reason: reason.unwrap_or_default(),
                },
            )
            .collect())
    }

    /// The interface status of each package row of this registry, by row ID
    /// (CLOACINA-T-1085). A Python row has no interface.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn interface_statuses(
        &self,
    ) -> Result<std::collections::HashMap<Uuid, InterfaceStatus>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let dal = self.dal();
        let rows: Vec<(UniversalUuid, Option<i32>, Option<String>)> =
            crate::interact_on_backend!(dal, |conn| {
                use diesel::prelude::*;
                workflow_packages::table
                    .select((
                        workflow_packages::id,
                        workflow_packages::plugin_interface_version,
                        workflow_packages::needs_new_build,
                    ))
                    .load(conn)
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(rows
            .into_iter()
            .map(|(id, piv, needs)| {
                (
                    id.0,
                    InterfaceStatus {
                        plugin_interface_version: piv.and_then(|v| u32::try_from(v).ok()),
                        needs_new_build: needs,
                    },
                )
            })
            .collect())
    }

    /// The interface status of one package row (CLOACINA-T-1085). `None`
    /// when the row does not exist.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn interface_status(
        &self,
        package_id: Uuid,
    ) -> Result<Option<InterfaceStatus>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let row: Option<(Option<i32>, Option<String>)> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .select((
                    workflow_packages::plugin_interface_version,
                    workflow_packages::needs_new_build,
                ))
                .first(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(row.map(|(piv, needs)| InterfaceStatus {
            plugin_interface_version: piv.and_then(|v| u32::try_from(v).ok()),
            needs_new_build: needs,
        }))
    }

    /// Writes what a load of the built version `package_id` gave
    /// (CLOACINA-T-1665): `error`, or a load that passed now. A row whose
    /// build status is not `success` does not change: a refused version has its
    /// reason in `build_error`.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn record_package_load(
        &self,
        package_id: Uuid,
        error: Option<&str>,
    ) -> Result<(), RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let error = error.map(truncate_reason);
        let now = UniversalTimestamp::now();
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            let row = workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .filter(workflow_packages::build_status.eq("success"));
            match error {
                Some(reason) => diesel::update(row)
                    .set(workflow_packages::load_error.eq(Some(reason)))
                    .execute(conn),
                None => diesel::update(row)
                    .set((
                        workflow_packages::loaded_at.eq(Some(now)),
                        workflow_packages::load_error.eq(None::<String>),
                    ))
                    .execute(conn),
            }
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(())
    }

    /// The load state of each version in service, by row ID (CLOACINA-T-1665).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn load_states(
        &self,
    ) -> Result<std::collections::HashMap<Uuid, LoadState>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};

        type Row = (UniversalUuid, Option<UniversalTimestamp>, Option<String>);
        let dal = self.dal();
        let rows: Vec<Row> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::build_status.eq("success"))
                .select((
                    workflow_packages::id,
                    workflow_packages::loaded_at,
                    workflow_packages::load_error,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(rows
            .into_iter()
            .map(|(id, loaded_at, load_error)| {
                (
                    id.0,
                    LoadState {
                        loaded_at: loaded_at.map(|t| t.0),
                        load_error,
                    },
                )
            })
            .collect())
    }

    /// The version that was in service before `package_id`, when no server
    /// has loaded `package_id` (CLOACINA-T-1665). It is the replaced version of
    /// the same package that a server loaded last. `None` when a server has
    /// loaded `package_id`, and when no replaced version has such a record.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when a database query fails, and
    /// `RegistryError::Serialization` when the stored metadata does not parse.
    pub async fn version_loaded_before(
        &self,
        package_id: Uuid,
    ) -> Result<Option<WorkflowMetadata>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let before: Option<UniversalUuid> = crate::interact_on_backend!(dal, |conn| {
            let name: Option<String> = workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .filter(workflow_packages::loaded_at.is_null())
                .select(workflow_packages::package_name)
                .first(conn)
                .optional()?;
            let Some(name) = name else {
                return Ok(None);
            };
            workflow_packages::table
                .filter(workflow_packages::package_name.eq(name))
                .filter(workflow_packages::superseded.eq(UniversalBool(true)))
                .filter(workflow_packages::build_status.eq("success"))
                .filter(workflow_packages::loaded_at.is_not_null())
                .filter(workflow_packages::load_error.is_null())
                .order(workflow_packages::loaded_at.desc())
                .select(workflow_packages::id)
                .first(conn)
                .optional()
        })
        .map_err(|e: diesel::result::Error| {
            RegistryError::Database(format!("Database error: {}", e))
        })?;
        let Some(before) = before else {
            return Ok(None);
        };
        Ok(self
            .get_built_version(before.0, true)
            .await?
            .map(|(_, metadata, _)| metadata))
    }

    // ========================================================================
    // The metadata document (CLOACINA-T-1074)
    // ========================================================================

    /// The packages in service that have no metadata document of the format
    /// of this build. These are active rows (`success`, not superseded) with
    /// a `metadata_document_version` that is NULL or older than
    /// [`PACKAGE_DESCRIPTION_VERSION`](crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION).
    /// Oldest upload first, at most `limit` rows.
    ///
    /// Three kinds of packages match. Some have a build from before the
    /// document existed. Some took the build of an identical upload. Some
    /// have a build that recorded no document. A row with a failed
    /// describe has the version of that try. The list then leaves it out
    /// until the format changes or a new build of the package happens.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn list_undescribed_packages(
        &self,
        limit: i64,
    ) -> Result<Vec<UndescribedPackage>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        let current = crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION as i32;
        let dal = self.dal();
        let rows: Vec<(UniversalUuid, String, String)> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::build_status.eq("success"))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(
                    workflow_packages::metadata_document_version
                        .is_null()
                        .or(workflow_packages::metadata_document_version.lt(current)),
                )
                .order(workflow_packages::created_at.asc())
                .limit(limit)
                .select((
                    workflow_packages::id,
                    workflow_packages::package_name,
                    workflow_packages::version,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(rows
            .into_iter()
            .map(|(id, package_name, version)| UndescribedPackage {
                id: id.0,
                package_name,
                version,
            })
            .collect())
    }

    /// The compiled library of a package row, by ID. `None` when the row does
    /// not exist or holds no library (a Python package holds an empty one).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn get_compiled_data_by_id(
        &self,
        package_id: Uuid,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBinary, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let data: Option<Option<UniversalBinary>> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .select(workflow_packages::compiled_data)
                .first(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(data.flatten().map(|b| b.into_inner()))
    }

    /// Stores the metadata document of a package that is already built
    /// (CLOACINA-T-1074). It is for the describe of a package from before the
    /// document existed. The method writes only a `success` row. The build
    /// state, the library and the `metadata` JSON do not change. Returns
    /// `true` when the method wrote the row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Serialization` when `document` does not convert to
    /// JSON. Returns `RegistryError::Database` when the update fails.
    pub async fn store_package_description(
        &self,
        package_id: Uuid,
        document: &crate::registry::package_description::PackageDescription,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let json = serde_json::to_string(document).map_err(RegistryError::Serialization)?;
        let version = document.format_version as i32;
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("success")),
            )
            .set((
                workflow_packages::metadata_document.eq(Some(json)),
                workflow_packages::metadata_document_version.eq(Some(version)),
                workflow_packages::describe_error.eq::<Option<String>>(None),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// Records that the describe of a built package failed (CLOACINA-T-1074).
    /// `describe_error` gets the reason, and `metadata_document_version` gets
    /// the format version of the try. Thus the same compiler version does not
    /// try the package again. The method removes a document of an earlier
    /// format, because it does not describe the package in the current
    /// format. The build state does not change. Returns `true` when the
    /// method wrote the row.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn store_describe_error(
        &self,
        package_id: Uuid,
        error: &str,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        const MAX_ERR: usize = 64 * 1024;
        let reason = if error.len() > MAX_ERR {
            let mut start = error.len() - MAX_ERR;
            while !error.is_char_boundary(start) {
                start += 1;
            }
            error[start..].to_string()
        } else {
            error.to_string()
        };
        let pid = UniversalUuid(package_id);
        let version = crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION as i32;
        let dal = self.dal();
        let updated: usize = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("success")),
            )
            .set((
                workflow_packages::metadata_document.eq::<Option<String>>(None),
                workflow_packages::metadata_document_version.eq(Some(version)),
                workflow_packages::describe_error.eq(Some(reason)),
            ))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(updated > 0)
    }

    /// The docs of the computation graph `graph_name` (CLOACINA-T-1531), from
    /// the metadata documents of the active packages. The graph doc comes
    /// from the package that declares the graph. The node docs are the docs of
    /// `reactor` and `accumulators`. They come from any package, as a
    /// reactor can be in a package of its own. A document that does not
    /// parse gives no docs.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn graph_docs(
        &self,
        graph_name: &str,
        reactor: Option<&str>,
        accumulators: &[String],
    ) -> Result<(Option<String>, Vec<cloacina_api_types::GraphNodeDoc>), RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalBool;
        use cloacina_api_types::GraphNodeKind;

        let dal = self.dal();
        let documents: Vec<Option<String>> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::build_status.eq("success"))
                .select(workflow_packages::metadata_document)
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        let mut graph_doc = None;
        let mut node_docs = Vec::new();
        for json in documents.into_iter().flatten() {
            let Ok(document) = serde_json::from_str::<
                crate::registry::package_description::PackageDescription,
            >(&json) else {
                continue;
            };
            if graph_doc.is_none() && document.declares_graph(graph_name) {
                graph_doc = document.graph_docs.get(graph_name).cloned();
            }
            node_docs.extend(
                document
                    .node_docs
                    .into_iter()
                    .filter(|node| match node.kind {
                        GraphNodeKind::Reactor => reactor == Some(node.name.as_str()),
                        GraphNodeKind::Accumulator => accumulators.contains(&node.name),
                    }),
            );
        }
        node_docs.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
        node_docs.dedup_by(|a, b| a.kind == b.kind && a.name == b.name);
        Ok((graph_doc, node_docs))
    }

    /// The `build_status` of one row, superseded or not. `None` when no row
    /// has this ID. A compiler run with `--build-id` reads it before it
    /// builds (CLOACINA-T-1408).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn build_status(&self, package_id: Uuid) -> Result<Option<String>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .select(workflow_packages::build_status)
                .first::<String>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// When the build of a `building` row last reported (CLOACINA-T-1623): the
    /// time of its claim, or of the last [`Self::heartbeat_build`]. `None`
    /// when the row is not `building`.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn build_reported_at(
        &self,
        package_id: Uuid,
    ) -> Result<Option<chrono::DateTime<chrono::Utc>>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .filter(workflow_packages::build_status.eq("building"))
                .select(workflow_packages::build_claimed_at)
                .first::<Option<UniversalTimestamp>>(conn)
                .optional()
        })
        .map(|at| at.flatten().map(|at| at.0))
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// Refreshes `build_claimed_at`, so the sweeper of stale builds does not
    /// reset the row. It does nothing when the row is no longer in the
    /// `building` state.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn heartbeat_build(&self, package_id: Uuid) -> Result<(), RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

        let pid = UniversalUuid(package_id);
        let now = UniversalTimestamp::now();
        let dal = self.dal();
        crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .filter(workflow_packages::build_status.eq("building")),
            )
            .set(workflow_packages::build_claimed_at.eq(Some(now)))
            .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(())
    }

    /// Resets the rows that stay in `building` with a last heartbeat older
    /// than `stale_threshold`. A live row goes back to `pending`. A
    /// superseded row ends `skipped` (CLOACINA-T-1173). Returns the number of
    /// changed rows.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database update fails.
    pub async fn sweep_stale_builds(
        &self,
        stale_threshold: std::time::Duration,
    ) -> Result<usize, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalTimestamp;

        let cutoff = UniversalTimestamp(
            chrono::Utc::now()
                - chrono::Duration::from_std(stale_threshold)
                    .unwrap_or_else(|_| chrono::Duration::seconds(60)),
        );
        let dal = self.dal();
        let n: usize = crate::interact_on_backend!(dal, |conn| {
            use crate::database::universal_types::UniversalBool;
            use diesel::prelude::*;
            // CLOACINA-T-1173: a superseded row is never built again, so its
            // stale build ends `skipped`; only a live row goes back to
            // `pending`.
            let skipped = diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::build_status.eq("building"))
                    .filter(workflow_packages::build_claimed_at.lt(Some(cutoff)))
                    .filter(workflow_packages::superseded.eq(UniversalBool(true))),
            )
            .set((
                workflow_packages::build_status.eq(BUILD_SKIPPED),
                workflow_packages::build_claimed_at.eq::<Option<UniversalTimestamp>>(None),
                workflow_packages::build_error.eq(Some(SKIPPED_WHILE_BUILDING)),
            ))
            .execute(conn)?;
            let reset = diesel::update(
                workflow_packages::table
                    .filter(workflow_packages::build_status.eq("building"))
                    .filter(workflow_packages::build_claimed_at.lt(Some(cutoff))),
            )
            .set((
                workflow_packages::build_status.eq("pending"),
                workflow_packages::build_claimed_at.eq::<Option<UniversalTimestamp>>(None),
                workflow_packages::build_error
                    .eq(Some("(reset after stale heartbeat)".to_string())),
            ))
            .execute(conn)?;
            Ok::<usize, diesel::result::Error>(skipped + reset)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(n)
    }

    /// Finds the most recent compiled artifact for `content_hash`, in all
    /// rows, also the superseded ones. Returns `(row_id, compiled_bytes)`
    /// when one exists. The upload path uses it to skip the build queue when
    /// an identical artifact exists already.
    pub(super) async fn find_success_by_hash(
        &self,
        hash: &str,
    ) -> Result<Option<(Uuid, Vec<u8>)>, RegistryError> {
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;

        let hash = hash.to_string();
        let dal = self.dal();
        let record: Option<UnifiedWorkflowPackage> = crate::interact_on_backend!(dal, |conn| {
            use diesel::prelude::*;
            workflow_packages::table
                .filter(workflow_packages::content_hash.eq(&hash))
                .filter(workflow_packages::build_status.eq("success"))
                .filter(workflow_packages::compiled_data.is_not_null())
                .order(workflow_packages::compiled_at.desc())
                .first::<UnifiedWorkflowPackage>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(record.and_then(|r| r.compiled_data.map(|b| (r.id.0, b.into_inner()))))
    }

    /// The summary telemetry for the `/v1/status` endpoint of the compiler
    /// service.
    ///
    /// Returns the pending and building counts, with no superseded rows. It
    /// also returns the most recent success, failure and heartbeat times of
    /// all rows. For each time, the method loads one row, in the order of the
    /// related column. `DbTimestamp` has no `MAX` aggregation, so
    /// `ORDER BY … DESC LIMIT 1` is the simplest portable replacement.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails.
    pub async fn build_queue_stats(&self) -> Result<BuildQueueStats, RegistryError> {
        build_queue_stats(&self.database).await
    }

    /// The stored metadata document of a package row, with the reason of a
    /// failed describe. `None` when the row does not exist.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when the database query fails. Returns
    /// `RegistryError::Serialization` when the stored document does not parse.
    pub async fn get_package_description(
        &self,
        package_id: Uuid,
    ) -> Result<Option<StoredDescription>, RegistryError> {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pid = UniversalUuid(package_id);
        let dal = self.dal();
        let row: Option<(Option<String>, Option<i32>, Option<String>)> =
            crate::interact_on_backend!(dal, |conn| {
                use diesel::prelude::*;
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .select((
                        workflow_packages::metadata_document,
                        workflow_packages::metadata_document_version,
                        workflow_packages::describe_error,
                    ))
                    .first(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let Some((json, version, describe_error)) = row else {
            return Ok(None);
        };
        let document = match json {
            Some(json) => Some(serde_json::from_str(&json).map_err(RegistryError::Serialization)?),
            None => None,
        };
        Ok(Some(StoredDescription {
            document,
            version: version.map(|v| v as u32),
            describe_error,
        }))
    }
}

/// The time of the next maintenance fetch try, `wait` from now
/// (CLOACINA-T-1499).
fn retry_at_after(
    wait: std::time::Duration,
) -> crate::database::universal_types::UniversalTimestamp {
    let wait = chrono::Duration::from_std(wait).unwrap_or(chrono::Duration::MAX);
    let now = chrono::Utc::now();
    crate::database::universal_types::UniversalTimestamp(
        now.checked_add_signed(wait)
            .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC),
    )
}

/// Returns the stored `[metadata.build]` (JSON) of each package that a
/// maintenance build can rebuild from kept source (CLOACINA-T-1485). These
/// are the rows of `interface_due` in [`build_queue_stats`] that declare one.
/// The server
/// sizes the maintenance build for the largest of them.
///
/// # Errors
///
/// Returns `RegistryError::Database` when the database query fails.
pub async fn maintenance_build_limits(
    database: &crate::database::Database,
) -> Result<Vec<String>, RegistryError> {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalBool, UniversalTimestamp};

    let current_interface = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
    let now = UniversalTimestamp::now();
    let dal = crate::dal::unified::DAL::new(database.clone());
    crate::interact_on_backend!(dal, |conn| {
        workflow_packages::table
            .filter(workflow_packages::build_status.eq("success"))
            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
            .filter(
                workflow_packages::plugin_interface_version
                    .is_null()
                    .or(workflow_packages::plugin_interface_version.ne(current_interface)),
            )
            .filter(
                workflow_packages::interface_checked_for
                    .is_null()
                    .or(workflow_packages::interface_checked_for.ne(current_interface)),
            )
            .filter(
                workflow_packages::fetch_retry_at
                    .is_null()
                    .or(workflow_packages::fetch_retry_at.le(Some(now))),
            )
            .filter(workflow_packages::build_limits.is_not_null())
            .select(workflow_packages::build_limits.assume_not_null())
            .load::<String>(conn)
    })
    .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
}

/// The telemetry of the build queue, read through a raw
/// [`Database`](crate::database::Database) handle. It does not use the
/// package loader of the registry. The compiler uses it for `/v1/status`
/// (through [`WorkflowRegistryImpl::build_queue_stats`]). The operator
/// endpoint for the compiler status on the server also uses it
/// (COLLIERY-I-0123). That endpoint has a `Database`, and must not make a
/// full registry (with its FFI loader) for each request.
///
/// # Errors
///
/// Returns `RegistryError::Database` when the database query fails.
pub async fn build_queue_stats(
    database: &crate::database::Database,
) -> Result<BuildQueueStats, RegistryError> {
    use crate::dal::unified::models::UnifiedWorkflowPackage;
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalBool, UniversalTimestamp};

    let current_interface = crate::fleet::PLUGIN_INTERFACE_VERSION as i32;
    let now = UniversalTimestamp::now();
    let dal = crate::dal::unified::DAL::new(database.clone());
    crate::interact_on_backend!(dal, |conn| {
        let pending = workflow_packages::table
            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
            .filter(workflow_packages::build_status.eq("pending"))
            .count()
            .get_result::<i64>(conn)?;
        let building = workflow_packages::table
            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
            .filter(workflow_packages::build_status.eq("building"))
            .count()
            .get_result::<i64>(conn)?;
        // CLOACINA-T-1074: active packages with no metadata document of the
        // current format. The compiler describes them from the stored build.
        let undescribed =
            workflow_packages::table
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::build_status.eq("success"))
                .filter(workflow_packages::metadata_document_version.is_null().or(
                    workflow_packages::metadata_document_version.lt(
                        crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION as i32,
                    ),
                ))
                .count()
                .get_result::<i64>(conn)?;
        // CLOACINA-T-1408: the rows that `list_packages_to_check_interface`
        // lists (the same filter). The server starts a maintenance run for
        // them. A row whose maintenance fetch waits for its next try is not
        // due (CLOACINA-T-1499).
        let interface_due = workflow_packages::table
            .filter(workflow_packages::build_status.eq("success"))
            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
            .filter(
                workflow_packages::plugin_interface_version
                    .is_null()
                    .or(workflow_packages::plugin_interface_version.ne(current_interface)),
            )
            .filter(
                workflow_packages::interface_checked_for
                    .is_null()
                    .or(workflow_packages::interface_checked_for.ne(current_interface)),
            )
            .filter(
                workflow_packages::fetch_retry_at
                    .is_null()
                    .or(workflow_packages::fetch_retry_at.le(Some(now))),
            )
            .count()
            .get_result::<i64>(conn)?;
        let last_success: Option<UnifiedWorkflowPackage> = workflow_packages::table
            .filter(workflow_packages::build_status.eq("success"))
            .order(workflow_packages::compiled_at.desc())
            .first::<UnifiedWorkflowPackage>(conn)
            .optional()?;
        let last_failure: Option<UnifiedWorkflowPackage> = workflow_packages::table
            .filter(workflow_packages::build_status.eq("failed"))
            .order(workflow_packages::updated_at.desc())
            .first::<UnifiedWorkflowPackage>(conn)
            .optional()?;
        let heartbeat_row: Option<UnifiedWorkflowPackage> = workflow_packages::table
            .filter(workflow_packages::build_status.eq("building"))
            .order(workflow_packages::build_claimed_at.desc())
            .first::<UnifiedWorkflowPackage>(conn)
            .optional()?;
        Ok::<_, diesel::result::Error>(BuildQueueStats {
            pending: pending as u64,
            building: building as u64,
            undescribed: undescribed as u64,
            interface_due: interface_due as u64,
            last_success_at: last_success.and_then(|r| r.compiled_at.map(|t| t.0)),
            last_failure_at: last_failure.map(|r| r.updated_at.0),
            heartbeat_at: heartbeat_row.and_then(|r| r.build_claimed_at.map(|t| t.0)),
        })
    })
    .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
}

/// A snapshot of the build queue for the status endpoint of the compiler.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BuildQueueStats {
    /// The count of live rows in `pending`.
    pub pending: u64,
    /// The count of live rows in `building`.
    pub building: u64,
    /// CLOACINA-T-1074: the packages in service with no metadata document of
    /// the current format. The compiler describes them from the stored build.
    /// Thus they are work for the compiler, as a pending build is.
    pub undescribed: u64,
    /// CLOACINA-T-1408: the packages in service to check for the plugin
    /// interface of this build. These are the rows that
    /// `list_packages_to_check_interface` lists. The count leaves out a
    /// package whose maintenance fetch waits for its next try
    /// (CLOACINA-T-1499).
    pub interface_due: u64,
    /// The `compiled_at` time of the most recent successful build, in UTC.
    pub last_success_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The last update time of the most recently changed failed row, in UTC.
    pub last_failure_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The most recent `build_claimed_at` time of a row in `building`, in UTC.
    pub heartbeat_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// A snapshot of the packages for the reconciler tile (CLOACINA-T-0718, which
/// includes CLOACINA-T-0717). It counts the packages with a successful build that a
/// load can use, and the failed packages. It also gives the time of the most
/// recent successful build. It counts the active (not superseded) rows. It
/// does not use the package loader of the registry. The ops-metrics
/// publisher of the server uses it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ReconcilerStats {
    /// The count of active rows with a successful build.
    pub built: u64,
    /// The count of active rows with a failed build.
    pub failed: u64,
    /// The `compiled_at` time of the most recent successful build, in UTC.
    pub last_built_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Computes [`ReconcilerStats`] through a raw
/// [`Database`](crate::database::Database) handle.
///
/// # Errors
///
/// Returns `RegistryError::Database` when the database query fails.
pub async fn reconciler_stats(
    database: &crate::database::Database,
) -> Result<ReconcilerStats, RegistryError> {
    use crate::dal::unified::models::UnifiedWorkflowPackage;
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::UniversalBool;

    let dal = crate::dal::unified::DAL::new(database.clone());
    crate::interact_on_backend!(dal, |conn| {
        let built = workflow_packages::table
            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
            .filter(workflow_packages::build_status.eq("success"))
            .count()
            .get_result::<i64>(conn)?;
        let failed = workflow_packages::table
            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
            .filter(workflow_packages::build_status.eq("failed"))
            .count()
            .get_result::<i64>(conn)?;
        let last_built: Option<UnifiedWorkflowPackage> = workflow_packages::table
            .filter(workflow_packages::build_status.eq("success"))
            .order(workflow_packages::compiled_at.desc())
            .first::<UnifiedWorkflowPackage>(conn)
            .optional()?;
        Ok::<_, diesel::result::Error>(ReconcilerStats {
            built: built as u64,
            failed: failed as u64,
            last_built_at: last_built.and_then(|r| r.compiled_at.map(|t| t.0)),
        })
    })
    .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
}

/// Claims the oldest live `pending` row. The row goes to `building`, with
/// `build_claimed_at` set to now. The claim loop of the compiler calls it
/// through [`WorkflowRegistryImpl::claim_next_build`]. The server calls it
/// before it starts a build Job for the row (CLOACINA-T-1409).
///
/// # Errors
///
/// Returns `RegistryError::Database` when the connection or the claim
/// transaction fails.
pub async fn claim_next_build(
    database: &crate::database::Database,
) -> Result<Option<ClaimedBuild>, RegistryError> {
    use crate::dal::unified::models::UnifiedWorkflowPackage;
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalBool, UniversalTimestamp};

    let now = UniversalTimestamp::now();
    // KEPT AS EXPLICIT TWINS (COLLIERY-I-0134): the two arms genuinely
    // diverge — the Postgres claim uses `FOR UPDATE SKIP LOCKED`
    // (`.for_update().skip_locked()`) so concurrent compiler instances
    // don't block on each other's claims; SQLite has no such construct and
    // relies on its single-writer lock instead. Not a backend-agnostic
    // body, so it cannot fold into `interact_on_backend!`.
    crate::dispatch_backend!(
        database.backend(),
        {
            let conn = database
                .get_postgres_connection()
                .await
                .map_err(|e| RegistryError::Database(e.to_string()))?;
            let claimed: Option<UnifiedWorkflowPackage> = conn
                .interact(move |conn| {
                    conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                        use diesel::prelude::*;
                        // FOR UPDATE SKIP LOCKED so concurrent compiler
                        // instances don't block on each other's claims.
                        let candidate: Option<UnifiedWorkflowPackage> = workflow_packages::table
                            .filter(workflow_packages::build_status.eq("pending"))
                            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                            .order(workflow_packages::created_at.asc())
                            .limit(1)
                            .for_update()
                            .skip_locked()
                            .first::<UnifiedWorkflowPackage>(tx)
                            .optional()?;
                        let Some(mut row) = candidate else {
                            return Ok(None);
                        };
                        diesel::update(
                            workflow_packages::table.filter(workflow_packages::id.eq(row.id)),
                        )
                        .set((
                            workflow_packages::build_status.eq("building"),
                            workflow_packages::build_claimed_at.eq(Some(now)),
                            workflow_packages::build_error.eq::<Option<String>>(None),
                        ))
                        .execute(tx)?;
                        row.build_status = "building".to_string();
                        row.build_claimed_at = Some(now);
                        row.build_error = None;
                        Ok(Some(row))
                    })
                })
                .await
                .map_err(|e| RegistryError::Database(e.to_string()))?
                .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
            Ok(claimed.map(Into::into))
        },
        {
            let conn = database
                .get_sqlite_connection()
                .await
                .map_err(|e| RegistryError::Database(e.to_string()))?;
            let claimed: Option<UnifiedWorkflowPackage> = conn
                .interact(move |conn| {
                    conn.write_transaction::<_, diesel::result::Error, _>(|tx| {
                        use diesel::prelude::*;
                        let candidate: Option<UnifiedWorkflowPackage> = workflow_packages::table
                            .filter(workflow_packages::build_status.eq("pending"))
                            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                            .order(workflow_packages::created_at.asc())
                            .limit(1)
                            .first::<UnifiedWorkflowPackage>(tx)
                            .optional()?;
                        let Some(mut row) = candidate else {
                            return Ok(None);
                        };
                        diesel::update(
                            workflow_packages::table.filter(workflow_packages::id.eq(row.id)),
                        )
                        .set((
                            workflow_packages::build_status.eq("building"),
                            workflow_packages::build_claimed_at.eq(Some(now)),
                            workflow_packages::build_error.eq::<Option<String>>(None),
                        ))
                        .execute(tx)?;
                        row.build_status = "building".to_string();
                        row.build_claimed_at = Some(now);
                        row.build_error = None;
                        Ok(Some(row))
                    })
                })
                .await
                .map_err(|e| RegistryError::Database(e.to_string()))?
                .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
            Ok(claimed.map(Into::into))
        }
    )
}

/// The creation time of the oldest live `pending` row (CLOACINA-T-1409). The
/// server starts the builds of the tenants in this order. `None`: no such
/// row.
///
/// # Errors
///
/// Returns `RegistryError::Database` when the database query fails.
pub async fn oldest_pending_build_at(
    database: &crate::database::Database,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, RegistryError> {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalBool, UniversalTimestamp};

    let dal = crate::dal::unified::DAL::new(database.clone());
    let oldest: Option<UniversalTimestamp> = crate::interact_on_backend!(dal, |conn| {
        workflow_packages::table
            .filter(workflow_packages::build_status.eq("pending"))
            .filter(workflow_packages::superseded.eq(UniversalBool(false)))
            .order(workflow_packages::created_at.asc())
            .select(workflow_packages::created_at)
            .first::<UniversalTimestamp>(conn)
            .optional()
    })
    .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
    Ok(oldest.map(|t| t.0))
}

/// The IDs of the rows in `building`, superseded or not (CLOACINA-T-1409).
/// The server compares them with its live build Jobs. A row with no Job
/// goes back through [`release_build`].
///
/// # Errors
///
/// Returns `RegistryError::Database` when the database query fails.
pub async fn building_build_ids(
    database: &crate::database::Database,
) -> Result<Vec<Uuid>, RegistryError> {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::UniversalUuid;

    let dal = crate::dal::unified::DAL::new(database.clone());
    let ids: Vec<UniversalUuid> = crate::interact_on_backend!(dal, |conn| {
        workflow_packages::table
            .filter(workflow_packages::build_status.eq("building"))
            .select(workflow_packages::id)
            .load::<UniversalUuid>(conn)
    })
    .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
    Ok(ids.into_iter().map(|id| id.0).collect())
}

/// Writes `failed` with `reason` on a row that is still `building`
/// (CLOACINA-T-1409). The server does it for a build Job that ended with no
/// result. `Ok(false)`: the row is not `building`, because the build wrote
/// its own result. The function then writes nothing.
///
/// # Errors
///
/// Returns `RegistryError::Database` when the database update fails.
pub async fn fail_building_build(
    database: &crate::database::Database,
    package_id: Uuid,
    reason: &str,
) -> Result<bool, RegistryError> {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};

    let pid = UniversalUuid(package_id);
    let reason = truncate_reason(reason);
    let now = UniversalTimestamp::now();
    let dal = crate::dal::unified::DAL::new(database.clone());
    let updated: usize = crate::interact_on_backend!(dal, |conn| {
        diesel::update(
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .filter(workflow_packages::build_status.eq("building")),
        )
        .set((
            workflow_packages::build_status.eq("failed"),
            workflow_packages::build_error.eq(Some(reason)),
            workflow_packages::updated_at.eq(now),
        ))
        .execute(conn)
    })
    .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
    Ok(updated > 0)
}

/// Takes back a `building` row that has no build any more (CLOACINA-T-1409).
/// A live row goes back to `pending`, and a superseded row ends `skipped`.
/// [`WorkflowRegistryImpl::sweep_stale_builds`] does the same, but this
/// function works by ID. `Ok(false)`: the row is not `building`.
///
/// # Errors
///
/// Returns `RegistryError::Database` when the database update fails.
pub async fn release_build(
    database: &crate::database::Database,
    package_id: Uuid,
) -> Result<bool, RegistryError> {
    use crate::database::schema::unified::workflow_packages;
    use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};

    let pid = UniversalUuid(package_id);
    let dal = crate::dal::unified::DAL::new(database.clone());
    let n: usize = crate::interact_on_backend!(dal, |conn| {
        let skipped = diesel::update(
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .filter(workflow_packages::build_status.eq("building"))
                .filter(workflow_packages::superseded.eq(UniversalBool(true))),
        )
        .set((
            workflow_packages::build_status.eq(BUILD_SKIPPED),
            workflow_packages::build_claimed_at.eq::<Option<UniversalTimestamp>>(None),
            workflow_packages::build_error.eq(Some(SKIPPED_WHILE_BUILDING)),
        ))
        .execute(conn)?;
        let reset = diesel::update(
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .filter(workflow_packages::build_status.eq("building")),
        )
        .set((
            workflow_packages::build_status.eq("pending"),
            workflow_packages::build_claimed_at.eq::<Option<UniversalTimestamp>>(None),
            workflow_packages::build_error
                .eq(Some("(reset: its build ended with no result)".to_string())),
        ))
        .execute(conn)?;
        Ok::<usize, diesel::result::Error>(skipped + reset)
    })
    .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
    Ok(n > 0)
}

/// A build row that the compiler claimed. It holds all that the compiler
/// needs to find the source and write back the results.
#[derive(Debug, Clone)]
pub struct ClaimedBuild {
    /// The ID of the package row.
    pub id: Uuid,
    /// The `registry_id` of the row: the storage key of the source archive.
    pub registry_id: Uuid,
    /// The name of the package.
    pub package_name: String,
    /// The version of the package.
    pub version: String,
    /// The `metadata` column of the row: the package metadata as JSON.
    pub metadata: String,
    /// CLOACINA-T-1485: `[metadata.build]` of the package, as JSON. `None`:
    /// the package declares none.
    pub build_limits: Option<String>,
}

impl From<crate::dal::unified::models::UnifiedWorkflowPackage> for ClaimedBuild {
    fn from(u: crate::dal::unified::models::UnifiedWorkflowPackage) -> Self {
        ClaimedBuild {
            id: u.id.0,
            registry_id: u.registry_id.0,
            package_name: u.package_name,
            version: u.version,
            metadata: u.metadata,
            build_limits: u.build_limits,
        }
    }
}

#[cfg(test)]
mod tests;
