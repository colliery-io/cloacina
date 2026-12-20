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
    pub metadata: WorkflowMetadata,
    pub build_status: String,
    pub build_error: Option<String>,
    /// CLOACINA-T-1074: why the compiler could not write the metadata
    /// document of the package. `None` when it could, or has not tried yet.
    pub describe_error: Option<String>,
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
    /// CLOACINA-T-1372: where this version came from.
    pub source: Option<cloacina_api_types::PackageSource>,
}

/// One package version that an execution runs on (CLOACINA-T-1372). It holds
/// the version pin, and the source of the version when the row still exists.
#[derive(Debug, Clone)]
pub struct PinnedPackage {
    pub package_id: Uuid,
    pub package_name: String,
    pub version: String,
    pub source: Option<cloacina_api_types::PackageSource>,
}

/// What a delete of one package name and version did (CLOACINA-T-1122).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageVersionDelete {
    /// The delete removed the rows and their stored archives.
    Removed {
        package_ids: Vec<Uuid>,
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
    pub id: Uuid,
    pub package_name: String,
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
    pub id: Uuid,
    pub package_name: String,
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
    pub id: Uuid,
    pub package_name: String,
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
pub const BUILD_SKIPPED: &str = "skipped";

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
        describe_error: record.describe_error,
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
    /// (`build_status = 'success'`) and no `superseded` flag.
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
                use crate::dal::unified::retention::TERMINAL_EXECUTION_STATUSES;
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
                    conn.transaction::<_, diesel::result::Error, _>(|tx| {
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
                    conn.immediate_transaction::<_, diesel::result::Error, _>(|tx| {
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
        use crate::dal::unified::models::UnifiedWorkflowPackage;
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::UniversalUuid;

        let pkg_id = UniversalUuid(package_id);
        let dal = self.dal();
        let package_record: Option<UnifiedWorkflowPackage> =
            crate::interact_on_backend!(dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pkg_id))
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
            conn.transaction::<_, diesel::result::Error, _>(|tx| {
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
            conn.transaction::<_, diesel::result::Error, _>(|tx| {
                let live = workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&name_in_tx))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)));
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
        );

        let name = package_name.to_string();
        let dal = self.dal();
        let rows: Vec<Row> = crate::interact_on_backend!(dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::package_name.eq(&name))
                .order(workflow_packages::created_at.desc())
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

    /// The package versions that the execution `execution_id` runs on, from
    /// its version pins, with the source of each version (CLOACINA-T-1372). A
    /// version with no row has no source.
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
    /// Errors: `PackageNotFound` when the version does not exist.
    /// `ValidationError` when the version has no successful build.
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
            conn.transaction::<_, diesel::result::Error, _>(|tx| {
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
                    // Already the active row. Nothing to do.
                    return Ok(Outcome::Active(target_id.0));
                }

                let replaced: Option<(UniversalBool, Option<UniversalTimestamp>)> =
                    workflow_packages::table
                        .filter(workflow_packages::package_name.eq(&name))
                        .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                        .filter(workflow_packages::build_status.eq("success"))
                        .select((workflow_packages::paused, workflow_packages::paused_at))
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

                let target_row =
                    workflow_packages::table.filter(workflow_packages::id.eq(target_id));
                match replaced {
                    Some((paused, paused_at)) => diesel::update(target_row)
                        .set((
                            workflow_packages::superseded.eq(UniversalBool(false)),
                            workflow_packages::paused.eq(paused),
                            workflow_packages::paused_at.eq(paused_at),
                            workflow_packages::updated_at.eq(now),
                        ))
                        .execute(tx)?,
                    None => diesel::update(target_row)
                        .set((
                            workflow_packages::superseded.eq(UniversalBool(false)),
                            workflow_packages::updated_at.eq(now),
                        ))
                        .execute(tx)?,
                };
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

    /// Inspects a package by ID. Returns the metadata, `build_status` and
    /// `build_error`, whatever the build result. This method does not filter
    /// by `build_status = 'success'`, as `get_package_metadata_by_id` does.
    /// Thus operators see pending, building and failed rows through
    /// `package inspect`.
    ///
    /// It returns only rows with `superseded = false`: the active row or a
    /// candidate. `list_package_versions` gives the superseded history.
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
        // plugin interface version. Python packages have none.
        let plugin_interface = (document.language != "python")
            .then_some(crate::fleet::PLUGIN_INTERFACE_VERSION as i32);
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
            let swap = conn.transaction::<usize, diesel::result::Error, _>(|tx| {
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
                diesel::update(
                    workflow_packages::table
                        .filter(workflow_packages::package_name.eq(&name))
                        .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                        .filter(workflow_packages::build_status.eq("success"))
                        .filter(workflow_packages::id.ne(pid)),
                )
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
    /// `true` when the method changed a row. The execute chokepoint refuses
    /// new executions of a paused package. Running executions continue.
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
            diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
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
    /// and the record of the check. The caller uses it when the rebuild has
    /// the interface of this build. Returns `true` when the method wrote the
    /// row, and `false` when the row is no longer in service.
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
        use crate::database::schema::unified::workflow_packages;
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
            diesel::update(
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
            .execute(conn)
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

    /// The stored metadata document of a package row, with the reason of a
    /// failed describe. `None` when the row does not exist.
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

    /// The docs of the computation graph `graph_name` (CLOACINA-T-1531), from
    /// the metadata documents of the active packages. The graph doc comes
    /// from the package that declares the graph. The node docs are the docs of
    /// `reactor` and `accumulators`. They come from any package, as a
    /// reactor can be in a package of its own. A document that does not
    /// parse gives no docs.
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

    /// Refreshes `build_claimed_at`, so the sweeper of stale builds does not
    /// reset the row. It does nothing when the row is no longer in the
    /// `building` state.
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
    pub async fn build_queue_stats(&self) -> Result<BuildQueueStats, RegistryError> {
        build_queue_stats(&self.database).await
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
    pub pending: u64,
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
    pub last_success_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_failure_at: Option<chrono::DateTime<chrono::Utc>>,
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
    pub built: u64,
    pub failed: u64,
    pub last_built_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Computes [`ReconcilerStats`] through a raw
/// [`Database`](crate::database::Database) handle.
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
                    conn.transaction::<_, diesel::result::Error, _>(|tx| {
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
                    conn.transaction::<_, diesel::result::Error, _>(|tx| {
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
    pub id: Uuid,
    pub registry_id: Uuid,
    pub package_name: String,
    pub version: String,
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
mod tests {
    use super::*;
    use crate::dal::unified::workflow_registry_storage::UnifiedRegistryStorage;
    use crate::database::Database;
    use crate::registry::loader::package_loader::{PackageMetadata, TaskMetadata};

    #[cfg(feature = "sqlite")]
    async fn create_test_registry() -> WorkflowRegistryImpl<UnifiedRegistryStorage> {
        let url = format!(
            "file:wfreg_test_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        let storage = UnifiedRegistryStorage::new(db.clone());
        WorkflowRegistryImpl::new(storage, db).unwrap()
    }

    #[cfg(feature = "sqlite")]
    fn sample_metadata(name: &str, version: &str) -> PackageMetadata {
        PackageMetadata {
            package_name: name.to_string(),
            workflow_name: name.to_string(),
            version: version.to_string(),
            description: Some("A test package".to_string()),
            author: Some("test-author".to_string()),
            tasks: vec![TaskMetadata {
                index: 0,
                local_id: "my_task".to_string(),
                namespaced_id_template: "{tenant}.{package}.{workflow}.my_task".to_string(),
                dependencies: vec![],
                description: "a task".to_string(),
                source_location: "lib.rs:1".to_string(),
                doc_what: None,
                doc_why: None,
            }],
            graph_data: None,
            architecture: "x86_64".to_string(),
            symbols: vec![],
            workflow_triggers: vec![],
            workflow_reactor_subscriptions: vec![],
            declared_params: vec![],
            declared_surfaces: vec![],
            task_docs: Default::default(),
            python_platforms: None,
            source: None,
        }
    }

    /// CLOACINA-T-0905 (more than one architecture): `get_compiled_data_for_target`
    /// selects the artifact of exactly `(package, version, triple)`. A
    /// simulated second architecture gets ITS bytes. A triple with no
    /// artifact gets `None`, and the caller then uses the primary build. The
    /// artifact of another VERSION never serves the load of this version.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_compiled_data_for_target_is_version_and_triple_scoped() {
        use crate::registry::traits::WorkflowRegistry as _;

        let url = format!(
            "file:wfreg_target_test_{}?mode=memory&cache=shared",
            Uuid::new_v4()
        );
        let db = Database::new(&url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        let storage = UnifiedRegistryStorage::new(db.clone());
        let registry = WorkflowRegistryImpl::new(storage, db.clone()).unwrap();

        // A success package whose PRIMARY build is the compiler host's arch.
        let registry_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("arch-pkg", "1.0.0");
        let pkg_id = registry
            .store_package_metadata(&registry_id, &meta)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();
        registry
            .mark_build_success(pkg_id, b"primary-arch-bytes".to_vec())
            .await
            .unwrap();

        // Simulated second arch: the per-target compiler stored ITS cdylib.
        let dal = crate::dal::DAL::new(db);
        dal.workflow_packages()
            .upsert_artifact(
                "arch-pkg",
                "1.0.0",
                None,
                "testarch-testos",
                "digest-testarch",
                b"testarch-bytes".to_vec(),
            )
            .await
            .unwrap();
        // A DIFFERENT VERSION's artifact for the same triple — must never leak
        // into 1.0.0's selection.
        dal.workflow_packages()
            .upsert_artifact(
                "arch-pkg",
                "2.0.0",
                None,
                "otherarch-testos",
                "digest-otherarch-v2",
                b"v2-otherarch-bytes".to_vec(),
            )
            .await
            .unwrap();

        // The simulated arch loads ITS OWN cdylib.
        let got = registry
            .get_compiled_data_for_target("arch-pkg", "1.0.0", "testarch-testos")
            .await
            .unwrap();
        assert_eq!(got.as_deref(), Some(b"testarch-bytes".as_slice()));

        // No artifact for this triple+version → None (caller falls back to the
        // primary build) — including when only ANOTHER version has that triple.
        assert!(
            registry
                .get_compiled_data_for_target("arch-pkg", "1.0.0", "missing-arch")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            registry
                .get_compiled_data_for_target("arch-pkg", "1.0.0", "otherarch-testos")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_store_and_get_package_metadata() {
        let registry = create_test_registry().await;
        let registry_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("reg-pkg", "1.0.0");

        let pkg_id = registry
            .store_package_metadata(&registry_id, &meta)
            .await
            .unwrap();
        assert_ne!(pkg_id, Uuid::nil());

        // Filtered reads require build_status = 'success'
        registry.claim_next_build().await.unwrap();
        registry
            .mark_build_success(pkg_id, Vec::new())
            .await
            .unwrap();

        let result = registry
            .get_package_metadata("reg-pkg", "1.0.0")
            .await
            .unwrap();
        assert!(result.is_some());
        let (reg_id, retrieved, _compiled) = result.unwrap();
        assert_eq!(reg_id, registry_id);
        assert_eq!(retrieved.package_name, "reg-pkg");
        assert_eq!(retrieved.version, "1.0.0");
    }

    /// CLOACINA-T-0754: a Python package has NO tasks at build time (no
    /// cdylib). `persist_task_graph_db` writes its task list later. The
    /// docstring parse of the compiler must stay after that rewrite.
    /// `mark_build_success_with_docs` stores the raw docs map on the
    /// metadata, and the task rewrite at load merges it again. The test
    /// follows the real Python flow: upload (no tasks), build with docs, task
    /// graph from the reconciler, docs on each task.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_python_task_docs_survive_load_time_task_rewrite() {
        use crate::registry::loader::package_loader::TaskDocs;

        let registry = create_test_registry().await;
        let registry_id = Uuid::new_v4().to_string();
        // Python-style row: no tasks at upload/build time.
        let mut meta = sample_metadata("py-docs-pkg", "1.0.0");
        meta.tasks = vec![];
        let pkg_id = registry
            .store_package_metadata(&registry_id, &meta)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();

        let mut docs = std::collections::HashMap::new();
        docs.insert(
            "prepare".to_string(),
            TaskDocs {
                what: Some("Stage the batch".to_string()),
                why: Some("Bad seeds fail the run".to_string()),
            },
        );
        registry
            .mark_build_success_with_docs(pkg_id, Vec::new(), docs, Vec::new(), Vec::new())
            .await
            .unwrap();

        // The reconciler writes the task graph at load (the step that previously
        // clobbered docs with None).
        registry
            .persist_task_graph_db(
                pkg_id,
                vec![
                    ("prepare".to_string(), vec![]),
                    ("undocumented".to_string(), vec!["prepare".to_string()]),
                ],
            )
            .await
            .unwrap();

        let (_, retrieved, _) = registry
            .get_package_metadata("py-docs-pkg", "1.0.0")
            .await
            .unwrap()
            .unwrap();
        let prepare = retrieved
            .tasks
            .iter()
            .find(|t| t.local_id == "prepare")
            .expect("prepare task persisted");
        assert_eq!(prepare.doc_what.as_deref(), Some("Stage the batch"));
        assert_eq!(prepare.doc_why.as_deref(), Some("Bad seeds fail the run"));
        let undoc = retrieved
            .tasks
            .iter()
            .find(|t| t.local_id == "undocumented")
            .unwrap();
        assert!(undoc.doc_what.is_none() && undoc.doc_why.is_none());
    }

    /// CLOACINA-T-1073: the flow of a compiler that vendors a Python package.
    /// The build stores the sets, and the metadata of the row names where the
    /// package runs. Both stay after the build-success write and the task
    /// rewrite at load. A loader gets the set of its platform and no other.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_python_vendor_sets_survive_build_success_and_load() {
        use crate::registry::traits::WorkflowRegistry;

        let registry = create_test_registry().await;
        let mut meta = sample_metadata("py-lock-pkg", "1.0.0");
        meta.tasks = vec![];
        let pkg_id = registry
            .store_package_metadata(&Uuid::new_v4().to_string(), &meta)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();

        let linux = vec!["aarch64-linux".to_string(), "x86_64-linux".to_string()];
        registry
            .store_python_vendor(
                pkg_id,
                "py-lock-pkg",
                "1.0.0",
                vec![
                    ("aarch64-linux".to_string(), b"arm-set".to_vec()),
                    ("x86_64-linux".to_string(), b"x86-set".to_vec()),
                ],
                Some(linux.clone()),
            )
            .await
            .unwrap();
        registry
            .mark_build_success_with_docs(
                pkg_id,
                Vec::new(),
                std::collections::HashMap::new(),
                Vec::new(),
                Vec::new(),
            )
            .await
            .unwrap();
        registry
            .persist_task_graph_db(pkg_id, vec![("prepare".to_string(), vec![])])
            .await
            .unwrap();

        let (_, retrieved, _) = registry
            .get_package_metadata("py-lock-pkg", "1.0.0")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retrieved.python_platforms, Some(linux.clone()));
        assert_eq!(
            registry
                .python_vendor_platforms("py-lock-pkg", "1.0.0")
                .await
                .unwrap(),
            linux
        );
        assert_eq!(
            registry
                .get_python_vendor("py-lock-pkg", "1.0.0", "x86_64-linux")
                .await
                .unwrap(),
            Some(b"x86-set".to_vec())
        );
        assert_eq!(
            registry
                .get_python_vendor("py-lock-pkg", "1.0.0", "aarch64-macos")
                .await
                .unwrap(),
            None
        );
        // The set is not the library of the platform.
        assert_eq!(
            registry
                .get_compiled_data_for_target("py-lock-pkg", "1.0.0", "x86_64-linux")
                .await
                .unwrap(),
            None
        );

        // A later build of the same version that vendors nothing leaves no set.
        registry
            .clear_python_vendor("py-lock-pkg", "1.0.0")
            .await
            .unwrap();
        assert_eq!(
            registry
                .get_python_vendor("py-lock-pkg", "1.0.0", "x86_64-linux")
                .await
                .unwrap(),
            None
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_workflow_pause_resume() {
        // CLOACINA-T-0749: pause/resume a workflow by name and observe the flag
        // through list_all_packages + is_workflow_paused (the execute gate's
        // source of truth).
        let registry = create_test_registry().await;
        let registry_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("pause-pkg", "1.0.0");
        let pkg_id = registry
            .store_package_metadata(&registry_id, &meta)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();
        registry
            .mark_build_success(pkg_id, Vec::new())
            .await
            .unwrap();

        // Not paused on registration.
        assert!(!registry.is_workflow_paused("pause-pkg").await.unwrap());
        assert!(
            registry
                .list_all_packages()
                .await
                .unwrap()
                .iter()
                .all(|w| !w.paused)
        );

        // Pause by name → flag set everywhere the gate / API read it.
        let affected = registry
            .set_workflow_paused("pause-pkg", true)
            .await
            .unwrap();
        assert_eq!(affected, Some(pkg_id));
        assert!(registry.is_workflow_paused("pause-pkg").await.unwrap());
        assert!(
            registry
                .list_all_packages()
                .await
                .unwrap()
                .iter()
                .any(|w| w.package_name == "pause-pkg" && w.paused)
        );

        // Resume clears it.
        registry
            .set_workflow_paused("pause-pkg", false)
            .await
            .unwrap();
        assert!(!registry.is_workflow_paused("pause-pkg").await.unwrap());

        // Unknown workflow: not paused, and set is a no-op returning None.
        assert!(!registry.is_workflow_paused("nope").await.unwrap());
        assert_eq!(
            registry.set_workflow_paused("nope", true).await.unwrap(),
            None
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_package_metadata_not_found() {
        let registry = create_test_registry().await;

        let result = registry
            .get_package_metadata("nonexistent", "0.0.0")
            .await
            .unwrap();
        assert!(result.is_none());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_all_packages() {
        let registry = create_test_registry().await;

        // Initially empty
        let list = registry.list_all_packages().await.unwrap();
        assert!(list.is_empty());

        // Store two packages and mark both as successfully built.
        let reg_id = Uuid::new_v4().to_string();
        let meta1 = sample_metadata("list-a", "1.0.0");
        let meta2 = sample_metadata("list-b", "2.0.0");
        let id1 = registry
            .store_package_metadata(&reg_id, &meta1)
            .await
            .unwrap();
        let id2 = registry
            .store_package_metadata(&reg_id, &meta2)
            .await
            .unwrap();
        for id in [id1, id2] {
            registry.claim_next_build().await.unwrap();
            registry.mark_build_success(id, Vec::new()).await.unwrap();
        }

        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 2);

        let names: Vec<&str> = list.iter().map(|w| w.package_name.as_str()).collect();
        assert!(names.contains(&"list-a"));
        assert!(names.contains(&"list-b"));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_delete_package_metadata() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("del-pkg", "1.0.0");

        let pkg_id = registry
            .store_package_metadata(&reg_id, &meta)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();
        registry
            .mark_build_success(pkg_id, Vec::new())
            .await
            .unwrap();

        // Confirm exists
        assert!(
            registry
                .get_package_metadata("del-pkg", "1.0.0")
                .await
                .unwrap()
                .is_some()
        );

        // Delete
        registry
            .delete_package_metadata("del-pkg", "1.0.0")
            .await
            .unwrap();

        // Confirm gone
        assert!(
            registry
                .get_package_metadata("del-pkg", "1.0.0")
                .await
                .unwrap()
                .is_none()
        );
    }

    /// CLOACINA-T-1122: the delete of a name and version in each build state.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn t1122_delete_version_rows_in_each_build_state() {
        let registry = create_test_registry().await;

        assert_eq!(
            registry.delete_version_rows("none", "1.0.0").await.unwrap(),
            PackageVersionDelete::NotFound
        );

        // Pending: removed.
        let pending = registry
            .store_package_metadata(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pend", "1.0.0"),
            )
            .await
            .unwrap();
        match registry.delete_version_rows("pend", "1.0.0").await.unwrap() {
            PackageVersionDelete::Removed { package_ids, .. } => {
                assert_eq!(package_ids, vec![pending])
            }
            other => panic!("pending: {other:?}"),
        }
        assert_eq!(
            registry.delete_version_rows("pend", "1.0.0").await.unwrap(),
            PackageVersionDelete::NotFound
        );

        // Building: refused, the row stays; failed: removed.
        let built = registry
            .store_package_metadata(
                &Uuid::new_v4().to_string(),
                &sample_metadata("bld", "1.0.0"),
            )
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap().expect("a claim");
        assert_eq!(
            registry.delete_version_rows("bld", "1.0.0").await.unwrap(),
            PackageVersionDelete::Building
        );
        registry.mark_build_failed(built, "boom").await.unwrap();
        assert!(matches!(
            registry.delete_version_rows("bld", "1.0.0").await.unwrap(),
            PackageVersionDelete::Removed { .. }
        ));
        assert!(
            registry
                .inspect_package_by_id(built)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_package_metadata_by_id() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("by-id-pkg", "3.0.0");

        let pkg_id = registry
            .store_package_metadata(&reg_id, &meta)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();
        registry
            .mark_build_success(pkg_id, Vec::new())
            .await
            .unwrap();

        let result = registry.get_package_metadata_by_id(pkg_id).await.unwrap();
        assert!(result.is_some());
        let (_, wf_meta, _compiled) = result.unwrap();
        assert_eq!(wf_meta.package_name, "by-id-pkg");
        assert_eq!(wf_meta.version, "3.0.0");
        assert!(wf_meta.tasks.contains(&"my_task".to_string()));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_get_package_metadata_by_id_not_found() {
        let registry = create_test_registry().await;

        let result = registry
            .get_package_metadata_by_id(Uuid::new_v4())
            .await
            .unwrap();
        assert!(result.is_none());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_delete_package_metadata_by_id() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("del-id-pkg", "1.0.0");

        let pkg_id = registry
            .store_package_metadata(&reg_id, &meta)
            .await
            .unwrap();

        registry
            .delete_package_metadata_by_id(pkg_id)
            .await
            .unwrap();

        assert!(
            registry
                .get_package_metadata_by_id(pkg_id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_delete_nonexistent_does_not_error() {
        let registry = create_test_registry().await;

        registry
            .delete_package_metadata("nonexistent", "0.0.0")
            .await
            .unwrap();

        registry
            .delete_package_metadata_by_id(Uuid::new_v4())
            .await
            .unwrap();
    }

    // ========================================================================
    // Package lifecycle tests (CLOACINA-T-0497)
    // ========================================================================

    /// Test helper: uploads a candidate and runs its build to `success`.
    #[cfg(feature = "sqlite")]
    async fn upload_and_build(
        registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
        name: &str,
        version: &str,
        hash: &str,
    ) -> Uuid {
        let id = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata(name, version),
                hash,
                None,
                None,
            )
            .await
            .unwrap();
        let claimed = registry.claim_next_build().await.unwrap().expect("claim");
        assert_eq!(claimed.id, id);
        registry.mark_build_success(id, Vec::new()).await.unwrap();
        id
    }

    /// Test helper: `(superseded, build_status)` of a row, read with no filter.
    #[cfg(feature = "sqlite")]
    async fn row_state(
        registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
        name: &str,
        id: Uuid,
    ) -> (bool, String) {
        let v = registry
            .list_package_versions(name)
            .await
            .unwrap()
            .into_iter()
            .find(|v| v.id == id)
            .expect("row exists");
        (v.superseded, v.build_status)
    }

    /// Test helper: `build_error` of a row, read with no filter.
    #[cfg(feature = "sqlite")]
    async fn build_error_of(
        registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
        name: &str,
        id: Uuid,
    ) -> Option<String> {
        registry
            .list_package_versions(name)
            .await
            .unwrap()
            .into_iter()
            .find(|v| v.id == id)
            .expect("row exists")
            .build_error
    }

    /// CLOACINA-T-1173: a version that a newer publish supersedes before its
    /// build ends `skipped`, with the newer version in its reason. The
    /// compiler never claims it. Before this task, it stayed `pending`.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_version_superseded_before_its_build_ends_skipped() {
        let registry = create_test_registry().await;
        let id_v1 = upload_and_build(&registry, "pkg-s", "0.1.0", "hash-s1").await;
        let id_v2 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-s", "0.1.1"),
                "hash-s2",
                None,
                None,
            )
            .await
            .unwrap();
        // 0.1.2 arrives before 0.1.1 is claimed.
        let id_v3 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-s", "0.1.2"),
                "hash-s3",
                None,
                None,
            )
            .await
            .unwrap();

        assert_eq!(
            row_state(&registry, "pkg-s", id_v2).await,
            (true, BUILD_SKIPPED.to_string())
        );
        assert_eq!(
            build_error_of(&registry, "pkg-s", id_v2).await.as_deref(),
            Some("superseded by version 0.1.2 before it was built")
        );
        // The active row and the new candidate are not touched.
        assert_eq!(
            row_state(&registry, "pkg-s", id_v1).await,
            (false, "success".into())
        );
        assert_eq!(
            row_state(&registry, "pkg-s", id_v3).await,
            (false, "pending".into())
        );
        let claimed = registry.claim_next_build().await.unwrap().expect("claim");
        assert_eq!(claimed.id, id_v3);
        assert!(registry.claim_next_build().await.unwrap().is_none());
    }

    /// CLOACINA-T-1173: a publish of bytes with an earlier build (reuse by
    /// content hash, active at once) replaces the waiting candidate. That
    /// candidate also ends `skipped`.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_prebuilt_publish_skips_the_waiting_candidate() {
        let registry = create_test_registry().await;
        let _id_v1 = upload_and_build(&registry, "pkg-p", "1", "hash-p1").await;
        let id_v2 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-p", "2"),
                "hash-p2",
                None,
                None,
            )
            .await
            .unwrap();
        let id_v3 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-p", "3"),
                "hash-p1",
                Some(Vec::new()),
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            row_state(&registry, "pkg-p", id_v2).await,
            (true, BUILD_SKIPPED.to_string())
        );
        assert_eq!(
            build_error_of(&registry, "pkg-p", id_v2).await.as_deref(),
            Some("superseded by version 3 before it was built")
        );
        assert_eq!(
            row_state(&registry, "pkg-p", id_v3).await,
            (false, "success".into())
        );
    }

    /// CLOACINA-T-1173: the stale sweeper puts a live build back to
    /// `pending`, and ends a superseded one `skipped`.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_sweeper_ends_a_superseded_stale_build_skipped() {
        let registry = create_test_registry().await;
        let id_v1 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-w", "1"),
                "hash-w1",
                None,
                None,
            )
            .await
            .unwrap();
        let claimed = registry.claim_next_build().await.unwrap().expect("claim");
        assert_eq!(claimed.id, id_v1);
        let id_v2 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-w", "2"),
                "hash-w2",
                None,
                None,
            )
            .await
            .unwrap();
        let claimed = registry.claim_next_build().await.unwrap().expect("claim");
        assert_eq!(claimed.id, id_v2);

        let n = registry
            .sweep_stale_builds(std::time::Duration::from_secs(0))
            .await
            .unwrap();
        assert_eq!(n, 2);
        assert_eq!(
            row_state(&registry, "pkg-w", id_v1).await,
            (true, BUILD_SKIPPED.to_string())
        );
        assert_eq!(
            build_error_of(&registry, "pkg-w", id_v1).await.as_deref(),
            Some(SKIPPED_WHILE_BUILDING)
        );
        assert_eq!(
            row_state(&registry, "pkg-w", id_v2).await,
            (false, "pending".into())
        );
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_insert_candidate_fresh_name() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("pkg-a", "1");

        let pkg_id = registry
            .insert_candidate(&reg_id, &meta, "hash-v1", None, None)
            .await
            .unwrap();

        let live = registry.get_live_rows_by_name("pkg-a").await.unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].0, pkg_id);
        assert_eq!(live[0].1, "hash-v1");
        assert_eq!(live[0].2, "pending");
        // A candidate is not in service.
        assert!(registry.list_all_packages().await.unwrap().is_empty());
    }

    /// CLOACINA-T-1085: the in-process path asks for one rebuild for each
    /// package and interface version, and the row records it. A rebuild that
    /// still has the old interface puts the row back in service, with the
    /// mark. The next load failure does not ask again. A new upload of
    /// another interface fails as any build does.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_in_process_path_asks_for_one_rebuild_per_interface_then_marks() {
        use crate::registry::plugin_interface::needs_new_build_reason;

        let registry = create_test_registry().await;
        let id = upload_and_build(&registry, "iface-pkg", "1", "hash-iface-1").await;
        let reason = needs_new_build_reason(Some(7), "the rebuilt library still fails to load");

        assert_eq!(
            registry
                .request_interface_rebuild(id, Some(7), &reason)
                .await
                .unwrap(),
            InterfaceRebuild::Requested
        );
        assert_eq!(
            row_state(&registry, "iface-pkg", id).await,
            (false, "pending".to_string())
        );

        // The compiler builds it again; the build still has interface 7.
        let claimed = registry.claim_next_build().await.unwrap().expect("claim");
        assert_eq!(claimed.id, id);
        assert!(
            registry
                .end_interface_rebuild(id, Some(7), &reason)
                .await
                .unwrap()
        );
        assert_eq!(
            row_state(&registry, "iface-pkg", id).await,
            (false, "success".to_string())
        );
        let listed = registry.list_packages_needing_new_build().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert_eq!(listed[0].built_for, Some(7));
        assert_eq!(listed[0].reason, reason);

        // The next load failure marks; it asks for no rebuild.
        assert_eq!(
            registry
                .request_interface_rebuild(id, Some(7), &reason)
                .await
                .unwrap(),
            InterfaceRebuild::Marked
        );
        assert_eq!(
            row_state(&registry, "iface-pkg", id).await,
            (false, "success".to_string())
        );

        // A new upload: its build is not ended this way.
        let new_id = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("iface-pkg", "2"),
                "hash-iface-2",
                None,
                None,
            )
            .await
            .unwrap();
        let claimed = registry.claim_next_build().await.unwrap().expect("claim");
        assert_eq!(claimed.id, new_id);
        assert!(
            !registry
                .end_interface_rebuild(new_id, Some(7), &reason)
                .await
                .unwrap()
        );
    }

    /// CLOACINA-T-1018: the old version stays active until the build of the
    /// new one succeeds. The build success swaps the two.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_old_version_stays_active_until_new_build_succeeds() {
        let registry = create_test_registry().await;
        let id_v1 = upload_and_build(&registry, "pkg-b", "1", "hash-v1").await;

        let id_v2 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-b", "2"),
                "hash-v2",
                None,
                None,
            )
            .await
            .unwrap();
        assert_ne!(id_v1, id_v2);

        // Uploaded, not built: v1 is still the one the reconciler loads.
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v1);
        assert_eq!(
            row_state(&registry, "pkg-b", id_v1).await,
            (false, "success".into())
        );
        assert_eq!(
            row_state(&registry, "pkg-b", id_v2).await,
            (false, "pending".into())
        );

        // Building: still v1.
        let claimed = registry
            .claim_next_build()
            .await
            .unwrap()
            .expect("claim v2");
        assert_eq!(claimed.id, id_v2);
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v1);
        assert!(
            registry
                .get_package_metadata("pkg-b", "1")
                .await
                .unwrap()
                .is_some()
        );

        // Build success: the swap.
        registry
            .mark_build_success(id_v2, Vec::new())
            .await
            .unwrap();
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v2);
        assert_eq!(
            row_state(&registry, "pkg-b", id_v1).await,
            (true, "success".into())
        );
        assert_eq!(
            row_state(&registry, "pkg-b", id_v2).await,
            (false, "success".into())
        );

        // The old row is no longer visible through the active reads.
        assert!(
            registry
                .get_package_metadata("pkg-b", "1")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            registry
                .get_package_metadata_by_id(id_v1)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            registry
                .get_package_metadata("pkg-b", "2")
                .await
                .unwrap()
                .is_some()
        );
    }

    /// CLOACINA-T-1018: a failed build leaves the old version in service.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_failed_build_leaves_old_version_active() {
        let registry = create_test_registry().await;
        let id_v1 = upload_and_build(&registry, "pkg-f", "1", "hash-v1").await;

        let id_v2 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-f", "2"),
                "hash-v2",
                None,
                None,
            )
            .await
            .unwrap();
        registry
            .claim_next_build()
            .await
            .unwrap()
            .expect("claim v2");
        registry
            .mark_build_failed(id_v2, "error[E0425]")
            .await
            .unwrap();

        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v1);
        assert_eq!(
            row_state(&registry, "pkg-f", id_v1).await,
            (false, "success".into())
        );
        assert_eq!(
            row_state(&registry, "pkg-f", id_v2).await,
            (false, "failed".into())
        );
        // The failed candidate can still be inspected by id.
        let ins = registry
            .inspect_package_by_id(id_v2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ins.build_status, "failed");

        // A fixed upload replaces the failed candidate and then swaps in.
        let id_v3 = upload_and_build(&registry, "pkg-f", "3", "hash-v3").await;
        assert_eq!(
            row_state(&registry, "pkg-f", id_v2).await,
            (true, "failed".into())
        );
        assert_eq!(
            row_state(&registry, "pkg-f", id_v1).await,
            (true, "success".into())
        );
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v3);
    }

    /// CLOACINA-T-1018: a newer upload replaces a candidate with no build.
    /// The late build of the replaced candidate cannot become active.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_newer_upload_abandons_candidate_and_its_late_build() {
        let registry = create_test_registry().await;
        let id_v1 = upload_and_build(&registry, "pkg-n", "1", "hash-v1").await;

        let id_v2 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-n", "2"),
                "hash-v2",
                None,
                None,
            )
            .await
            .unwrap();
        // The compiler claims v2, then v3 arrives.
        registry
            .claim_next_build()
            .await
            .unwrap()
            .expect("claim v2");
        let id_v3 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-n", "3"),
                "hash-v3",
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            row_state(&registry, "pkg-n", id_v2).await,
            (true, "building".into())
        );

        // The late success of v2 is refused, and v1 stays active.
        let err = registry
            .mark_build_success(id_v2, Vec::new())
            .await
            .expect_err("an abandoned build must not become active");
        assert!(format!("{err}").contains("stale build claim"), "{err}");
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v1);
        // CLOACINA-T-1173: the refused build ends `skipped`, not `building`.
        assert_eq!(
            row_state(&registry, "pkg-n", id_v2).await,
            (true, "skipped".into())
        );
        assert_eq!(
            build_error_of(&registry, "pkg-n", id_v2).await.as_deref(),
            Some(SKIPPED_WHILE_BUILDING)
        );

        // v3 builds and swaps in.
        let claimed = registry
            .claim_next_build()
            .await
            .unwrap()
            .expect("claim v3");
        assert_eq!(claimed.id, id_v3);
        registry
            .mark_build_success(id_v3, Vec::new())
            .await
            .unwrap();
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v3);
    }

    /// The partial unique index keeps one active row for each name. A second
    /// built row of a name cannot become active beside the first.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_partial_unique_rejects_second_active_for_same_name() {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        let registry = create_test_registry().await;
        let id_v1 = upload_and_build(&registry, "pkg-c", "1", "hash-v1").await;
        let _id_v2 = upload_and_build(&registry, "pkg-c", "2", "hash-v2").await;

        // Force v1 back to "not superseded" with no swap: the index refuses.
        let dal = registry.dal();
        let pid = UniversalUuid(id_v1);
        let res: Result<usize, diesel::result::Error> = crate::interact_on_backend!(dal, |conn| {
            Ok::<_, diesel::result::Error>(
                diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
                    .set(workflow_packages::superseded.eq(UniversalBool(false)))
                    .execute(conn),
            )
        })
        .unwrap();
        assert!(
            matches!(
                res,
                Err(diesel::result::Error::DatabaseError(
                    diesel::result::DatabaseErrorKind::UniqueViolation,
                    _
                ))
            ),
            "expected a unique violation, got {:?}",
            res
        );

        // The same version number cannot be uploaded again.
        let err = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-c", "2"),
                "hash-other",
                None,
                None,
            )
            .await
            .expect_err("version numbers are single-use");
        assert!(
            matches!(err, RegistryError::PackageExists { .. }),
            "{err:?}"
        );
    }

    /// CLOACINA-T-1509: the packages that hold a workflow name, sorted, once
    /// each, from rows in each build state.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_packages_holding_workflow() {
        let registry = create_test_registry().await;
        let insert = |package: &'static str, version: &'static str, workflow: &'static str| {
            let registry = &registry;
            async move {
                let mut metadata = sample_metadata(package, version);
                metadata.workflow_name = workflow.to_string();
                registry
                    .insert_candidate(
                        &Uuid::new_v4().to_string(),
                        &metadata,
                        &format!("hash-{package}-{version}"),
                        None,
                        None,
                    )
                    .await
                    .unwrap();
            }
        };
        insert("etl-b", "1", "etl").await;
        insert("etl-a", "1", "etl").await;
        insert("etl-a", "2", "etl").await;
        insert("other", "1", "other_flow").await;
        insert("blank", "1", "").await;

        assert_eq!(
            registry.packages_holding_workflow("etl").await.unwrap(),
            vec!["etl-a".to_string(), "etl-b".to_string()]
        );
        assert_eq!(
            registry
                .packages_holding_workflow("other_flow")
                .await
                .unwrap(),
            vec!["other".to_string()]
        );
        // A package name is not a workflow name here.
        assert!(
            registry
                .packages_holding_workflow("etl-a")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            registry
                .packages_holding_workflow("")
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// CLOACINA-T-1018: the versions list shows every row, and `activate`
    /// makes an earlier built version the active one in one step.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_list_versions_and_activate_earlier_version() {
        let registry = create_test_registry().await;
        let id_v1 = upload_and_build(&registry, "pkg-r", "1", "hash-v1").await;
        let id_v2 = upload_and_build(&registry, "pkg-r", "2", "hash-v2").await;
        // A candidate that waits while the operator goes back.
        let id_v3 = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("pkg-r", "3"),
                "hash-v3",
                None,
                None,
            )
            .await
            .unwrap();
        // v2 is paused: the pause must survive the activation.
        assert!(registry.set_package_paused(id_v2, true).await.unwrap());

        let versions = registry.list_package_versions("pkg-r").await.unwrap();
        assert_eq!(versions.len(), 3);
        let by_id = |id: Uuid| versions.iter().find(|v| v.id == id).unwrap().clone();
        assert!(!by_id(id_v1).active && by_id(id_v1).superseded);
        assert!(by_id(id_v2).active && !by_id(id_v2).superseded);
        assert!(!by_id(id_v3).active && by_id(id_v3).build_status == "pending");
        assert!(
            registry
                .list_package_versions("no-such")
                .await
                .unwrap()
                .is_empty()
        );

        // Go back to version 1.
        let active = registry
            .activate_package_version("pkg-r", "1")
            .await
            .unwrap();
        assert_eq!(active, id_v1);
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id_v1);
        assert!(
            list[0].paused,
            "the paused flag moves with the active version"
        );
        assert_eq!(
            row_state(&registry, "pkg-r", id_v2).await,
            (true, "success".into())
        );
        // The candidate was abandoned: its build cannot undo the activation.
        // It ends `skipped`, naming the version made active (CLOACINA-T-1173).
        assert_eq!(
            row_state(&registry, "pkg-r", id_v3).await,
            (true, "skipped".into())
        );
        assert_eq!(
            build_error_of(&registry, "pkg-r", id_v3).await.as_deref(),
            Some("superseded by version 1 (made active) before it was built")
        );
        assert!(registry.claim_next_build().await.unwrap().is_none());

        // Activating the active version changes nothing.
        let again = registry
            .activate_package_version("pkg-r", "1")
            .await
            .unwrap();
        assert_eq!(again, id_v1);

        // And forward again to version 2.
        let active = registry
            .activate_package_version("pkg-r", "2")
            .await
            .unwrap();
        assert_eq!(active, id_v2);
        assert_eq!(
            row_state(&registry, "pkg-r", id_v1).await,
            (true, "success".into())
        );

        // A version that does not exist, and one that was never built.
        let err = registry
            .activate_package_version("pkg-r", "9")
            .await
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::PackageNotFound { .. }),
            "{err:?}"
        );
        let err = registry
            .activate_package_version("pkg-r", "3")
            .await
            .unwrap_err();
        assert!(
            matches!(err, RegistryError::ValidationError { .. }),
            "{err:?}"
        );
        let list = registry.list_all_packages().await.unwrap();
        assert_eq!(list[0].id, id_v2, "a refused activation changes nothing");
    }

    // ========================================================================
    // Build queue tests (COLLIERY-I-0096)
    // ========================================================================

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_claim_next_build_returns_pending_row() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("claim-pkg", "1");
        let pkg_id = registry
            .insert_candidate(&reg_id, &meta, "hash-claim", None, None)
            .await
            .unwrap();

        let claimed = registry.claim_next_build().await.unwrap().expect("row");
        assert_eq!(claimed.id, pkg_id);
        assert_eq!(claimed.package_name, "claim-pkg");

        // Second claim sees nothing — it's `building` now.
        assert!(registry.claim_next_build().await.unwrap().is_none());
    }

    /// CLOACINA-T-1409: the server claims a row and lists the `building`
    /// rows. It writes the reason of a Job that ended with no result. It puts
    /// back a row that has no Job.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_server_claims_fails_and_releases_build_rows_by_id() {
        let registry = create_test_registry().await;
        let db = registry.database.clone();
        let reg_id = Uuid::new_v4().to_string();
        let a = registry
            .insert_candidate(
                &reg_id,
                &sample_metadata("job-a", "1"),
                "hash-ja",
                None,
                None,
            )
            .await
            .unwrap();
        let b = registry
            .insert_candidate(
                &reg_id,
                &sample_metadata("job-b", "1"),
                "hash-jb",
                None,
                None,
            )
            .await
            .unwrap();
        assert!(building_build_ids(&db).await.unwrap().is_empty());
        assert!(oldest_pending_build_at(&db).await.unwrap().is_some());

        let first = claim_next_build(&db).await.unwrap().expect("row");
        let second = claim_next_build(&db).await.unwrap().expect("row");
        let mut names = [first.package_name, second.package_name];
        names.sort();
        assert_eq!(names, ["job-a".to_string(), "job-b".to_string()]);
        assert!(claim_next_build(&db).await.unwrap().is_none());
        assert!(oldest_pending_build_at(&db).await.unwrap().is_none());
        let mut ids = building_build_ids(&db).await.unwrap();
        ids.sort();
        let mut want = vec![a, b];
        want.sort();
        assert_eq!(ids, want);

        // A Job that failed: the reason is written once.
        assert!(
            fail_building_build(&db, a, "the build Job failed: OOMKilled (exit 137)")
                .await
                .unwrap()
        );
        assert_eq!(row_state(&registry, "job-a", a).await.1, "failed");
        assert_eq!(
            build_error_of(&registry, "job-a", a).await.as_deref(),
            Some("the build Job failed: OOMKilled (exit 137)")
        );
        assert!(!fail_building_build(&db, a, "again").await.unwrap());

        // A row with no Job goes back to `pending`, and is claimed again.
        assert!(release_build(&db, b).await.unwrap());
        assert_eq!(row_state(&registry, "job-b", b).await.1, "pending");
        assert!(!release_build(&db, b).await.unwrap());
        assert_eq!(claim_next_build(&db).await.unwrap().map(|c| c.id), Some(b));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_mark_build_success_flips_state_and_writes_bytes() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("ok-pkg", "1");
        let pkg_id = registry
            .insert_candidate(&reg_id, &meta, "hash-ok", None, None)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();

        registry
            .mark_build_success(pkg_id, vec![0xAA, 0xBB, 0xCC])
            .await
            .unwrap();

        // Row now reachable again via the normal read methods
        let found = registry
            .get_package_metadata("ok-pkg", "1")
            .await
            .unwrap()
            .expect("should still be visible");
        assert_eq!(found.0, reg_id);
        assert_eq!(found.2, Some(vec![0xAA, 0xBB, 0xCC]));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_mark_build_failed_writes_error() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("bad-pkg", "1");
        let pkg_id = registry
            .insert_candidate(&reg_id, &meta, "hash-bad", None, None)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();
        registry
            .mark_build_failed(pkg_id, "compile error on line 42")
            .await
            .unwrap();
    }

    /// CLOACINA-T-1394: the error of a build is the output of the failed
    /// command, and its cause is in the last lines. A long error keeps its
    /// end. The cut is on a character boundary. Before this task, a cut in
    /// the middle of a character made the compiler panic, and the row stayed
    /// `building`.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_long_build_error_keeps_its_last_lines() {
        let registry = create_test_registry().await;
        let pkg_id = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("long-error-pkg", "1"),
                "hash-long-error",
                None,
                None,
            )
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();

        let last_lines = "error[E0786]: found invalid metadata files for crate `tokio_util`\n\
                          error: could not compile `a-provider` (lib) due to 1 previous error";
        // Characters of 3 bytes, and a length that puts the cut in one.
        let mut error = "\u{2026}".repeat(40 * 1024);
        error.push('x');
        error.push_str(last_lines);
        assert!(!error.is_char_boundary(error.len() - 64 * 1024));
        registry.mark_build_failed(pkg_id, &error).await.unwrap();

        let kept = build_error_of(&registry, "long-error-pkg", pkg_id)
            .await
            .expect("the row has its error");
        assert!(kept.ends_with(last_lines), "the end of the error is kept");
        assert!(kept.len() <= 64 * 1024 && kept.len() > 64 * 1024 - 3);
        assert!(kept.starts_with('\u{2026}'));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_heartbeat_updates_claim_timestamp_only_while_building() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("hb-pkg", "1");
        let pkg_id = registry
            .insert_candidate(&reg_id, &meta, "hash-hb", None, None)
            .await
            .unwrap();

        // Not yet building → heartbeat is no-op (doesn't error).
        registry.heartbeat_build(pkg_id).await.unwrap();

        // Claim → building → heartbeat updates.
        registry.claim_next_build().await.unwrap();
        registry.heartbeat_build(pkg_id).await.unwrap();

        // Mark success → heartbeat no-ops again.
        registry.mark_build_success(pkg_id, vec![]).await.unwrap();
        registry.heartbeat_build(pkg_id).await.unwrap();
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_sweep_stale_builds_resets_old_rows() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("stale-pkg", "1");
        registry
            .insert_candidate(&reg_id, &meta, "hash-stale", None, None)
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap();

        // Threshold of zero means every `building` row looks stale.
        let n = registry
            .sweep_stale_builds(std::time::Duration::from_secs(0))
            .await
            .unwrap();
        assert_eq!(n, 1, "expected one row reset to pending");

        // Next claim picks it up again.
        let re_claimed = registry.claim_next_build().await.unwrap();
        assert!(re_claimed.is_some());
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_find_success_by_hash_returns_matching_artifact() {
        let registry = create_test_registry().await;
        let reg_id = Uuid::new_v4().to_string();
        let meta = sample_metadata("hash-reuse-pkg", "1");

        // No match when nothing has been built.
        assert!(
            registry
                .find_success_by_hash("abc")
                .await
                .unwrap()
                .is_none()
        );

        let pkg_id = registry
            .insert_candidate(&reg_id, &meta, "abc", None, None)
            .await
            .unwrap();

        // Still no match — row is pending, not success.
        assert!(
            registry
                .find_success_by_hash("abc")
                .await
                .unwrap()
                .is_none()
        );

        registry.claim_next_build().await.unwrap();
        registry
            .mark_build_success(pkg_id, vec![0xDE, 0xAD, 0xBE, 0xEF])
            .await
            .unwrap();

        let hit = registry
            .find_success_by_hash("abc")
            .await
            .unwrap()
            .expect("should find the artifact");
        assert_eq!(hit.0, pkg_id);
        assert_eq!(hit.1, vec![0xDE, 0xAD, 0xBE, 0xEF]);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_insert_candidate_with_prebuilt_skips_queue() {
        let registry = create_test_registry().await;
        let reg_id_a = Uuid::new_v4().to_string();
        let reg_id_b = Uuid::new_v4().to_string();
        let meta_a = sample_metadata("prebuilt-a", "1");
        let meta_b = sample_metadata("prebuilt-b", "1");

        let prebuilt = vec![0xCA, 0xFE, 0xBA, 0xBE];
        // Insert package A as already-successful via the prebuilt path.
        registry
            .insert_candidate(
                &reg_id_a,
                &meta_a,
                "shared-hash",
                Some(prebuilt.clone()),
                None,
            )
            .await
            .unwrap();

        // It's already success, so claim_next_build returns None.
        assert!(registry.claim_next_build().await.unwrap().is_none());

        // Insert package B as pending (normal path) so we can confirm the
        // queue still works when no prebuilt is supplied.
        registry
            .insert_candidate(&reg_id_b, &meta_b, "other-hash", None, None)
            .await
            .unwrap();
        assert!(registry.claim_next_build().await.unwrap().is_some());
    }

    // ========================================================================
    // The metadata document (CLOACINA-T-1074)
    // ========================================================================

    /// A document as the describe child writes it for a Rust library with two
    /// tasks, a trigger subscription and a declared secret.
    #[cfg(feature = "sqlite")]
    fn sample_document(
        workflow_name: &str,
    ) -> crate::registry::package_description::PackageDescription {
        use crate::registry::package_description::{PackageDescription, RustLibraryMetadata};
        use cloacina_workflow_plugin::types::{PackageTasksMetadata, TaskMetadataEntry};

        let task = |index: u32, id: &str, deps: &[&str]| TaskMetadataEntry {
            index,
            id: id.to_string(),
            namespaced_id_template: format!("{{tenant}}::pkg::{workflow_name}::{id}"),
            dependencies: deps.iter().map(|d| d.to_string()).collect(),
            description: format!("{id} step"),
            source_location: "src/lib.rs".to_string(),
            trigger_rules: "{\"type\":\"Always\"}".to_string(),
            requires_handle: false,
            retry_policy: String::new(),
            timeout_seconds: Some(30),
            pool: Some("large".to_string()),
            cpu: None,
            memory: Some("2Gi".to_string()),
            inline: false,
            priority: None,
            workflow_priority: None,
        };
        PackageDescription::from_rust_library(RustLibraryMetadata {
            tasks: PackageTasksMetadata {
                workflow_name: workflow_name.to_string(),
                package_name: "pkg".to_string(),
                package_description: None,
                package_author: None,
                workflow_fingerprint: None,
                graph_data_json: None,
                tasks: vec![task(0, "extract", &[]), task(1, "load", &["extract"])],
                triggers: vec!["nightly".to_string()],
                reactor_subscriptions: Vec::new(),
            },
            declared_params: vec![cloacina_api_types::InputSlot::secret("warehouse")],
            declared_surfaces: Vec::new(),
            graph: None,
            reactors: Vec::new(),
            triggers: Vec::new(),
            triggerless_graphs: Vec::new(),
            constructors: Vec::new(),
        })
    }

    /// A described build stores the document, and fills the `metadata` of the
    /// row from it. The compiled bytes here are not a library, and nothing
    /// opens them.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_described_build_stores_the_document_and_opens_no_library() {
        use crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION;

        let registry = create_test_registry().await;
        let mut manifest_meta = sample_metadata("described-pkg", "1.0.0");
        manifest_meta.workflow_name = String::new();
        manifest_meta.tasks = Vec::new();
        let id = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &manifest_meta,
                "h-described",
                None,
                None,
            )
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap().expect("claim");

        let mut document = sample_document("etl_workflow");
        let docs = std::collections::HashMap::from([(
            "load".to_string(),
            crate::registry::loader::package_loader::TaskDocs {
                what: Some("loads".to_string()),
                why: None,
            },
        )]);
        document.overlay_source_parse(
            &docs,
            &crate::registry::package_description::PackageDocs::default(),
            &[],
            &[],
        );

        registry
            .mark_build_success_described(
                id,
                b"not a library: a described build never opens it".to_vec(),
                &document,
                docs,
                Vec::new(),
                Vec::new(),
            )
            .await
            .expect("a described build needs no loadable library");

        let stored = registry
            .get_package_description(id)
            .await
            .unwrap()
            .expect("row");
        assert_eq!(stored.version, Some(PACKAGE_DESCRIPTION_VERSION));
        assert!(stored.describe_error.is_none());
        let stored_doc = stored.document.expect("document");
        assert_eq!(
            serde_json::to_value(&stored_doc).unwrap(),
            serde_json::to_value(&document).unwrap()
        );
        assert_eq!(stored_doc.tasks[1].pool.as_deref(), Some("large"));
        assert_eq!(stored_doc.tasks[1].timeout_seconds, Some(30));
        assert_eq!(stored_doc.declared_secrets, vec!["warehouse"]);

        // The fields the library used to be opened for are in `metadata`.
        let inspected = registry
            .inspect_package_by_id(id)
            .await
            .unwrap()
            .expect("row");
        assert_eq!(inspected.build_status, "success");
        assert_eq!(inspected.metadata.workflow_name, "etl_workflow");
        assert_eq!(inspected.metadata.tasks, vec!["extract", "load"]);
        assert_eq!(
            inspected.metadata.task_graph[1].dependencies,
            vec!["extract"]
        );
        assert_eq!(
            inspected.metadata.task_graph[1].doc_what.as_deref(),
            Some("loads")
        );
        assert_eq!(inspected.metadata.workflow_triggers, vec!["nightly"]);
        assert_eq!(inspected.metadata.declared_params.len(), 1);
        assert!(inspected.describe_error.is_none());

        assert!(
            registry
                .list_undescribed_packages(10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 0);

        // CLOACINA-T-1086: a described Rust build records the plugin
        // interface version of the compiler that built it; dispatch reads it.
        let dispatch = registry
            .dal()
            .workflow_packages()
            .get_active_dispatch("described-pkg", None)
            .await
            .unwrap()
            .expect("active build");
        assert_eq!(dispatch.language, "rust");
        assert_eq!(
            dispatch.plugin_interface_version,
            Some(crate::fleet::PLUGIN_INTERFACE_VERSION)
        );
    }

    /// CLOACINA-T-1485: the `[metadata.build]` of each package that a
    /// maintenance build may rebuild: built, in service, interface not
    /// checked, with a declared section.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn maintenance_build_limits_lists_the_packages_due_for_a_check() {
        let registry = create_test_registry().await;
        let limits = r#"{"memory_limit":"12Gi"}"#;
        let big = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("big", "1"),
                "h-big",
                None,
                Some(limits.to_string()),
            )
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap().expect("claim");
        registry.mark_build_success(big, Vec::new()).await.unwrap();
        upload_and_build(&registry, "plain", "1", "h-plain").await;

        assert_eq!(
            maintenance_build_limits(&registry.database).await.unwrap(),
            vec![limits.to_string()]
        );
        registry.record_interface_current(big).await.unwrap();
        assert!(
            maintenance_build_limits(&registry.database)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Test helper: `(fetch_failures, fetch_retry_at is set)` of a row.
    #[cfg(feature = "sqlite")]
    async fn fetch_state(
        registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
        id: Uuid,
    ) -> (i32, bool) {
        use crate::database::schema::unified::workflow_packages;
        use crate::database::universal_types::{UniversalTimestamp, UniversalUuid};
        let pid = UniversalUuid(id);
        let dal = crate::dal::unified::DAL::new(registry.database.clone());
        let (failures, retry_at): (i32, Option<UniversalTimestamp>) =
            crate::interact_on_backend!(dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::id.eq(pid))
                    .select((
                        workflow_packages::fetch_failures,
                        workflow_packages::fetch_retry_at,
                    ))
                    .first(conn)
            })
            .unwrap();
        (failures, retry_at.is_some())
    }

    /// CLOACINA-T-1499: a package whose maintenance fetch waits for its next
    /// try is not due. The list and `interface_due` leave it out, and its
    /// `[metadata.build]` does not size the maintenance build. When the wait
    /// ends, it is due again with its failed fetches. Each end of a check
    /// clears the count and the wait: the current interface, the record of
    /// the check, and the mark.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_package_waiting_for_its_next_fetch_try_is_not_due() {
        use std::time::Duration;
        let registry = create_test_registry().await;
        let limits = r#"{"memory_limit":"12Gi"}"#;
        let waiting = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("waiting", "1"),
                "h-waiting",
                None,
                Some(limits.to_string()),
            )
            .await
            .unwrap();
        registry.claim_next_build().await.unwrap().expect("claim");
        registry
            .mark_build_success(waiting, Vec::new())
            .await
            .unwrap();
        let checked = upload_and_build(&registry, "checked", "1", "h-checked").await;
        let marked = upload_and_build(&registry, "marked", "1", "h-marked").await;
        async fn listed(
            registry: &WorkflowRegistryImpl<UnifiedRegistryStorage>,
        ) -> std::collections::HashMap<Uuid, u32> {
            registry
                .list_packages_to_check_interface(10)
                .await
                .unwrap()
                .into_iter()
                .map(|p| (p.id, p.fetch_failures))
                .collect()
        }
        assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 3);

        for id in [waiting, checked, marked] {
            assert!(
                registry
                    .record_fetch_failure(id, 2, Duration::from_secs(3600))
                    .await
                    .unwrap()
            );
            assert_eq!(fetch_state(&registry, id).await, (2, true));
        }
        assert!(listed(&registry).await.is_empty());
        assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 0);
        assert!(
            maintenance_build_limits(&registry.database)
                .await
                .unwrap()
                .is_empty()
        );

        // The wait ends.
        for id in [waiting, checked, marked] {
            assert!(
                registry
                    .defer_interface_check(id, Duration::ZERO)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(
            listed(&registry).await,
            [(waiting, 2), (checked, 2), (marked, 2)].into()
        );
        assert_eq!(registry.build_queue_stats().await.unwrap().interface_due, 3);
        assert_eq!(
            maintenance_build_limits(&registry.database).await.unwrap(),
            vec![limits.to_string()]
        );

        // A wait with no failed fetch counted keeps the count.
        assert!(
            registry
                .defer_interface_check(waiting, Duration::from_secs(900))
                .await
                .unwrap()
        );
        assert_eq!(fetch_state(&registry, waiting).await, (2, true));
        assert!(!listed(&registry).await.contains_key(&waiting));

        // The end of the check clears both.
        registry.record_interface_current(waiting).await.unwrap();
        registry.record_interface_checked(checked).await.unwrap();
        registry
            .mark_needs_new_build(marked, None, "the reason")
            .await
            .unwrap();
        for id in [waiting, checked, marked] {
            assert_eq!(fetch_state(&registry, id).await, (0, false));
        }

        // A row not in service is not written.
        assert!(
            !registry
                .record_fetch_failure(Uuid::new_v4(), 1, Duration::ZERO)
                .await
                .unwrap()
        );
    }

    /// The list holds a package in service with no document until a describe
    /// succeeds or fails for it. The build state does not change.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn test_undescribed_packages_are_listed_until_described_or_marked() {
        use crate::registry::package_description::PACKAGE_DESCRIPTION_VERSION;

        let registry = create_test_registry().await;
        // Built the old way: no document.
        let ok_id = upload_and_build(&registry, "old-ok", "1", "h-old-ok").await;
        let bad_id = upload_and_build(&registry, "old-bad", "1", "h-old-bad").await;
        // A candidate that is not built is not listed.
        let pending_id = registry
            .insert_candidate(
                &Uuid::new_v4().to_string(),
                &sample_metadata("old-pending", "1"),
                "h-old-pending",
                None,
                None,
            )
            .await
            .unwrap();

        let listed: std::collections::HashSet<Uuid> = registry
            .list_undescribed_packages(10)
            .await
            .unwrap()
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(listed, std::collections::HashSet::from([ok_id, bad_id]));
        assert_eq!(
            registry.list_undescribed_packages(1).await.unwrap().len(),
            1
        );
        assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 2);

        // Neither write touches a row that is not built.
        assert!(
            !registry
                .store_package_description(pending_id, &sample_document("wf"))
                .await
                .unwrap()
        );
        assert!(
            !registry
                .store_describe_error(pending_id, "not built")
                .await
                .unwrap()
        );

        assert!(
            registry
                .store_package_description(ok_id, &sample_document("old_ok_workflow"))
                .await
                .unwrap()
        );
        assert!(
            registry
                .store_describe_error(bad_id, "the library does not load")
                .await
                .unwrap()
        );

        let ok = registry
            .get_package_description(ok_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ok.document.expect("document").workflow_name,
            "old_ok_workflow"
        );
        assert!(ok.describe_error.is_none());

        let bad = registry
            .get_package_description(bad_id)
            .await
            .unwrap()
            .unwrap();
        assert!(bad.document.is_none());
        assert_eq!(bad.version, Some(PACKAGE_DESCRIPTION_VERSION));
        assert_eq!(
            bad.describe_error.as_deref(),
            Some("the library does not load")
        );

        // Both stay in service; the mark is on the inspect and versions reads.
        for (name, id) in [("old-ok", ok_id), ("old-bad", bad_id)] {
            assert_eq!(
                row_state(&registry, name, id).await,
                (false, "success".to_string())
            );
        }
        let inspected = registry
            .inspect_package_by_id(bad_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            inspected.describe_error.as_deref(),
            Some("the library does not load")
        );
        let versions = registry.list_package_versions("old-bad").await.unwrap();
        assert_eq!(
            versions[0].describe_error.as_deref(),
            Some("the library does not load")
        );

        assert!(
            registry
                .list_undescribed_packages(10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(registry.build_queue_stats().await.unwrap().undescribed, 0);

        // A new build of the row with no document makes it "not described"
        // again: the document of the earlier bytes is gone.
        registry.request_recompile(ok_id).await.unwrap();
        registry.claim_next_build().await.unwrap().expect("claim");
        registry
            .mark_build_success(ok_id, Vec::new())
            .await
            .unwrap();
        let rebuilt = registry
            .get_package_description(ok_id)
            .await
            .unwrap()
            .unwrap();
        assert!(rebuilt.document.is_none() && rebuilt.version.is_none());
    }
}
