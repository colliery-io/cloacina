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

//! Unified Workflow Packages DAL with runtime backend selection
//!
//! This module gives the CRUD operations for WorkflowPackage entities. They work
//! with PostgreSQL and SQLite. The database connection type selects the
//! implementation at runtime.

use super::DAL;
use super::models::{NewUnifiedWorkflowPackage, UnifiedWorkflowPackage};
use crate::database::WriteTransaction;
use crate::database::schema::unified::{workflow_packages, workflow_registry};
use crate::database::universal_types::{UniversalBool, UniversalTimestamp, UniversalUuid};
#[cfg(any(test, feature = "test-support"))]
use crate::models::workflow_packages::WorkflowPackage;
use crate::registry::error::RegistryError;
use crate::registry::package_metadata::PackageMetadata;
use diesel::dsl::sql;
use diesel::expression::SqlLiteral;
use diesel::prelude::*;
use diesel::sql_types::Bool;
use uuid::Uuid;

/// Data access layer for workflow package operations with runtime backend selection.
#[derive(Clone)]
pub struct WorkflowPackagesDAL<'a> {
    dal: &'a DAL,
}

impl<'a> WorkflowPackagesDAL<'a> {
    /// Creates a new WorkflowPackagesDAL instance.
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Store package metadata in the database.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::InvalidUuid` when `registry_id` is not a UUID.
    /// Returns `RegistryError::Serialization` when it cannot serialize the metadata to JSON.
    /// Returns `RegistryError::PackageExists` when a row with this name and version exists.
    /// Returns `RegistryError::Database` for each other database error.
    pub async fn store_package_metadata(
        &self,
        registry_id: &str,
        package_metadata: &PackageMetadata,
        storage_type: crate::models::workflow_packages::StorageType,
        tenant_id: Option<&str>,
    ) -> Result<Uuid, RegistryError> {
        let registry_uuid = Uuid::parse_str(registry_id).map_err(RegistryError::InvalidUuid)?;
        let metadata =
            serde_json::to_string(package_metadata).map_err(RegistryError::Serialization)?;

        let id = UniversalUuid::new_v4();
        let now = UniversalTimestamp::now();

        let tenant_id_owned = tenant_id.map(|s| s.to_string());
        let new_unified = NewUnifiedWorkflowPackage {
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
            tenant_id: tenant_id_owned,
            content_hash: String::new(),
            superseded: UniversalBool(false),
            compiled_data: None,
            build_status: "pending".to_string(),
            build_error: None,
            build_claimed_at: None,
            compiled_at: None,
            build_limits: None,
        };

        let package_name_clone = package_metadata.package_name.clone();
        let version_clone = package_metadata.version.clone();

        crate::interact_on_backend!(self.dal, |conn| {
            diesel::insert_into(workflow_packages::table)
                .values(&new_unified)
                .execute(conn)
        })
        .map_err(|e| match e {
            diesel::result::Error::DatabaseError(
                diesel::result::DatabaseErrorKind::UniqueViolation,
                _info,
            ) => RegistryError::PackageExists {
                package_name: package_name_clone,
                version: version_clone,
            },
            _ => RegistryError::Database(format!("Database error: {}", e)),
        })?;

        Ok(id.0)
    }

    /// The names of the workflows that an operator paused: those of the active
    /// package versions with the paused flag (CLOACINA-T-1698). The scheduler
    /// starts no run of them.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    /// Returns `RegistryError::Serialization` when the stored metadata does not parse.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn paused_workflow_names(&self) -> Result<Vec<String>, RegistryError> {
        let rows: Vec<(String, String)> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::paused.eq(UniversalBool(true)))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::build_status.eq("success"))
                .select((workflow_packages::package_name, workflow_packages::metadata))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        rows.into_iter()
            .map(|(package_name, metadata)| {
                let metadata: PackageMetadata =
                    serde_json::from_str(&metadata).map_err(RegistryError::Serialization)?;
                Ok(if metadata.workflow_name.is_empty() {
                    package_name
                } else {
                    metadata.workflow_name
                })
            })
            .collect()
    }

    /// The names of the poll triggers of each active package version, from its
    /// metadata document (CLOACINA-T-1878). A package with no poll trigger, with
    /// no document, or with a document that does not parse, is not in the list.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the server uses it.
    pub async fn poll_triggers_by_package(
        &self,
    ) -> Result<Vec<(String, Vec<String>)>, RegistryError> {
        #[derive(serde::Deserialize)]
        struct Document {
            #[serde(default)]
            triggers: Vec<Trigger>,
        }
        #[derive(serde::Deserialize)]
        struct Trigger {
            name: String,
            #[serde(default)]
            cron_expression: Option<String>,
        }
        let rows: Vec<(String, Option<String>)> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::tenant_id.is_null())
                .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                .filter(workflow_packages::build_status.eq("success"))
                .select((
                    workflow_packages::package_name,
                    workflow_packages::metadata_document,
                ))
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(rows
            .into_iter()
            .filter_map(|(package, document)| {
                let document: Document = serde_json::from_str(&document?).ok()?;
                let polls: Vec<String> = document
                    .triggers
                    .into_iter()
                    .filter(|t| t.cron_expression.is_none())
                    .map(|t| t.name)
                    .collect();
                (!polls.is_empty()).then_some((package, polls))
            })
            .collect())
    }

    /// Retrieve package metadata by UUID from the database.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    /// Returns `RegistryError::Serialization` when the stored metadata does not parse.
    pub async fn get_package_metadata_by_id(
        &self,
        package_id: Uuid,
    ) -> Result<Option<(String, PackageMetadata)>, RegistryError> {
        let id = UniversalUuid(package_id);
        let result: Option<UnifiedWorkflowPackage> =
            crate::interact_on_backend!(self.dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::id.eq(id))
                    .first::<UnifiedWorkflowPackage>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        if let Some(record) = result {
            let metadata: PackageMetadata =
                serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;
            Ok(Some((record.registry_id.0.to_string(), metadata)))
        } else {
            Ok(None)
        }
    }

    /// Write the version pin of an execution (CLOACINA-T-1018) in a
    /// transaction. On PostgreSQL, the transaction first takes a share lock on
    /// the row of the pinned version (CLOACINA-T-1130). Thus a delete of that
    /// version cannot miss this pin between its in-use count and its delete.
    /// Returns `false`, and writes no pin, when the row does not exist: a
    /// delete committed first. SQLite has no row locks and always writes the pin.
    async fn write_pin_if_version_exists(
        &self,
        pin: crate::dal::unified::models::WorkflowExecutionPackagePin,
    ) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::workflow_execution_package_pins as pins;

        #[derive(diesel::QueryableByName)]
        struct Found {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            n: i64,
        }

        let lock = row_locks(self.dal);
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let present = if lock {
                    // `FOR SHARE` cannot go with an aggregate: lock the row,
                    // then count what was locked.
                    diesel::sql_query(
                        "SELECT COUNT(*) AS n FROM (SELECT id FROM workflow_packages \
                         WHERE package_name = $1 AND version = $2 FOR SHARE) AS locked",
                    )
                    .bind::<diesel::sql_types::Text, _>(&pin.package_name)
                    .bind::<diesel::sql_types::Text, _>(&pin.version)
                    .get_result::<Found>(conn)?
                    .n > 0
                } else {
                    true
                };
                if !present {
                    return Ok(false);
                }
                diesel::insert_into(pins::table)
                    .values(&pin)
                    .on_conflict_do_nothing()
                    .execute(conn)?;
                Ok(true)
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// Delete a package version in one transaction (CLOACINA-T-1098). The
    /// delete removes the `workflow_packages` row and the builds of the version.
    /// The builds are the `package_artifacts` rows and the `package_providers`
    /// rows. A `package_artifacts` row holds a library per target, or a
    /// vendored Python set per platform.
    ///
    /// While an unfinished execution has a version pin on it (CLOACINA-T-1018),
    /// the delete fails with [`RegistryError::PackageInUse`] and removes nothing.
    /// The server dispatches the later tasks of that execution from this row and
    /// its artifacts. A pin of a finished execution does not count. A pin of an
    /// execution that retention removed (CLOACINA-T-1023) does not count.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::PackageInUse` when an unfinished execution has a version pin on this version.
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when a statement of the transaction fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn delete_package_metadata(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<(), RegistryError> {
        use crate::dal::unified::workflow_execution::TERMINAL_EXECUTION_STATUSES;
        use crate::database::schema::unified::{
            package_artifacts, package_providers, workflow_execution_package_pins as pins,
            workflow_executions,
        };

        let (pn, ver) = (package_name.to_string(), version.to_string());
        let lock = row_locks(self.dal);
        let in_use: i64 = crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                // CLOACINA-T-1130: lock the version's row before the count. A
                // pin write takes a share lock on it first, so a pin is either
                // committed before this count or written after the delete,
                // when the row is gone and the write makes no pin.
                if lock {
                    diesel::sql_query(
                        "SELECT id FROM workflow_packages \
                         WHERE package_name = $1 AND version = $2 FOR UPDATE",
                    )
                    .bind::<diesel::sql_types::Text, _>(&pn)
                    .bind::<diesel::sql_types::Text, _>(&ver)
                    .execute(conn)?;
                }
                let pinned: Vec<UniversalUuid> = pins::table
                    .filter(pins::package_name.eq(&pn))
                    .filter(pins::version.eq(&ver))
                    .select(pins::workflow_execution_id)
                    .load(conn)?;
                // Pins of finished executions stay (nothing deletes them), so
                // the ids are read in chunks to keep under the bind limits.
                let mut in_use: i64 = 0;
                for chunk in pinned.chunks(500) {
                    in_use += workflow_executions::table
                        .filter(workflow_executions::id.eq_any(chunk.to_vec()))
                        .filter(
                            workflow_executions::status
                                .ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                        )
                        .count()
                        .get_result::<i64>(conn)?;
                }
                if in_use > 0 {
                    return Ok(in_use);
                }
                diesel::delete(
                    package_artifacts::table
                        .filter(package_artifacts::package_name.eq(&pn))
                        .filter(package_artifacts::version.eq(&ver)),
                )
                .execute(conn)?;
                diesel::delete(
                    package_providers::table
                        .filter(package_providers::package_name.eq(&pn))
                        .filter(package_providers::version.eq(&ver)),
                )
                .execute(conn)?;
                diesel::delete(
                    workflow_packages::table
                        .filter(workflow_packages::package_name.eq(&pn))
                        .filter(workflow_packages::version.eq(&ver)),
                )
                .execute(conn)?;
                Ok(0)
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        if in_use > 0 {
            return Err(RegistryError::PackageInUse {
                package_name: package_name.to_string(),
                version: version.to_string(),
                active_count: in_use as usize,
            });
        }
        Ok(())
    }

    /// Delete a package version by the UUID of its row, as
    /// `delete_package_metadata` does. A row that is not there is not
    /// an error.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    /// Also returns the errors of `delete_package_metadata`.
    pub async fn delete_package_metadata_by_id(
        &self,
        package_id: Uuid,
    ) -> Result<(), RegistryError> {
        let id = UniversalUuid(package_id);

        let key: Option<(String, String)> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::id.eq(id))
                .select((workflow_packages::package_name, workflow_packages::version))
                .first::<(String, String)>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        match key {
            Some((name, version)) => self.delete_package_metadata(&name, &version).await,
            None => Ok(()),
        }
    }

    // ────────────────────────────────────────────────────────────────────
    // CLOACINA-T-0631: agent fleet artifact fetch.
    // ────────────────────────────────────────────────────────────────────

    /// Look up a compiled package by its `content_hash` digest and return
    /// the raw cdylib bytes. `GET /v1/agent/artifact/{digest}` uses it, so a
    /// DB-less agent can fetch the artifact that a work packet names.
    ///
    /// Returns `Ok(None)` when no successful primary build and no per-target
    /// artifact has the digest. The partial index `idx_wfp_content_hash_success`
    /// (PostgreSQL migration 022, SQLite migration 019) keeps this lookup fast.
    ///
    /// # Errors
    ///
    /// Returns the errors of `get_build_by_content_hash`.
    pub async fn get_compiled_data_by_content_hash(
        &self,
        content_hash: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        Ok(self
            .get_build_by_content_hash(content_hash)
            .await?
            .map(|build| build.data))
    }

    /// The build whose digest is `content_hash`, with the target it is for
    /// (CLOACINA-T-1254): a successful primary build, or else a per-target
    /// artifact (CLOACINA-T-0780). The target of a primary build is the target
    /// that its metadata document records. This function reads it as dispatch
    /// reads it (CLOACINA-T-1201). For a document that records no target, it
    /// is the target of this process. Empty bytes (a Python package: no
    /// library) have no target.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when one of the queries fails.
    pub async fn get_build_by_content_hash(
        &self,
        content_hash: &str,
    ) -> Result<Option<BuildByDigest>, RegistryError> {
        let content_hash_owned = content_hash.to_string();
        let result: Option<UnifiedWorkflowPackage> =
            crate::interact_on_backend!(self.dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::content_hash.eq(&content_hash_owned))
                    .filter(workflow_packages::build_status.eq("success"))
                    .first::<UnifiedWorkflowPackage>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        if let Some(row) = result
            && let Some(data) = row.compiled_data.map(|b| b.into_inner())
        {
            let target_triple = if data.is_empty() {
                None
            } else {
                Some(
                    row.metadata_document
                        .as_deref()
                        .and_then(target_triple_of_document)
                        .unwrap_or_else(cloacina_fleet_protocol::host_target_triple),
                )
            };
            return Ok(Some(BuildByDigest {
                data,
                target_triple,
            }));
        }
        // CLOACINA-T-0780: the digest may name a per-target artifact (multi-arch),
        // not the primary build — fall back to package_artifacts.
        use crate::database::schema::unified::package_artifacts;
        let ch = content_hash.to_string();
        let artifact: Option<(crate::database::universal_types::UniversalBinary, String)> =
            crate::interact_on_backend!(self.dal, |conn| {
                package_artifacts::table
                    .filter(package_artifacts::content_hash.eq(ch))
                    .select((
                        package_artifacts::compiled_data,
                        package_artifacts::target_triple,
                    ))
                    .first::<(crate::database::universal_types::UniversalBinary, String)>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(artifact.map(|(data, target_triple)| BuildByDigest {
            data: data.into_inner(),
            target_triple: Some(target_triple),
        }))
    }

    /// CLOACINA-T-0780 (multi-arch): the content-hash of the per-target artifact for
    /// `(package, version, target_triple)`, or `None` when no build for that
    /// target exists. Dispatch prefers this to the primary build, so that each
    /// agent gets the library of its architecture. When more than one row
    /// matches, the newest row wins.
    ///
    /// CLOACINA-T-1018: the version is part of the key. The caller passes the
    /// version of the row that it dispatches: the active version, or the pin of
    /// the execution. Thus an agent of a second architecture never gets the
    /// library of another version.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_artifact_digest_for_target(
        &self,
        package_name: &str,
        version: &str,
        target_triple: &str,
    ) -> Result<Option<String>, RegistryError> {
        use crate::database::schema::unified::package_artifacts;
        let (pn, ver, tt) = (
            package_name.to_string(),
            version.to_string(),
            target_triple.to_string(),
        );
        crate::interact_on_backend!(self.dal, |conn| {
            package_artifacts::table
                .filter(package_artifacts::package_name.eq(pn))
                .filter(package_artifacts::version.eq(ver))
                .filter(package_artifacts::target_triple.eq(tt))
                .order(package_artifacts::created_at.desc())
                .select(package_artifacts::content_hash)
                .first::<String>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// CLOACINA-T-0905 (multi-arch, version-scoped): the cdylib bytes of the
    /// per-target artifact for `(package, version, target_triple)`, or `None` when
    /// no build exists for that target. The reconciler loads one specific
    /// package version, so the version is part of the selection. Without it,
    /// the artifact of an old version could serve the load of a new version.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_artifact_data_for_target(
        &self,
        package_name: &str,
        version: &str,
        target_triple: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        use crate::database::schema::unified::package_artifacts;
        let (pn, ver, tt) = (
            package_name.to_string(),
            version.to_string(),
            target_triple.to_string(),
        );
        let bytes: Option<crate::database::universal_types::UniversalBinary> =
            crate::interact_on_backend!(self.dal, |conn| {
                package_artifacts::table
                    .filter(package_artifacts::package_name.eq(pn))
                    .filter(package_artifacts::version.eq(ver))
                    .filter(package_artifacts::target_triple.eq(tt))
                    .select(package_artifacts::compiled_data)
                    .first::<crate::database::universal_types::UniversalBinary>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(bytes.map(|b| b.into_inner()))
    }

    /// CLOACINA-T-0780: the set of target triples this package version has a
    /// per-target artifact for. The fleet adds the host primary to this set.
    /// It dispatches a package only to an agent whose architecture has a cdylib.
    /// Thus an agent never gets a WorkPacket that it must refuse.
    /// CLOACINA-T-1018: the set is for `version` only, like the digest lookup.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_artifact_triples_for_package(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Vec<String>, RegistryError> {
        use crate::database::schema::unified::package_artifacts;
        let (pn, ver) = (package_name.to_string(), version.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            package_artifacts::table
                .filter(package_artifacts::package_name.eq(pn))
                .filter(package_artifacts::version.eq(ver))
                .select(package_artifacts::target_triple)
                .distinct()
                .load::<String>(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// CLOACINA-T-0780: store (replace) the per-target artifact for
    /// `(package, version, tenant, target_triple)`. A target-scoped compiler
    /// calls it. A delete, then an insert, keeps it idempotent across rebuilds.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn upsert_artifact(
        &self,
        package_name: &str,
        version: &str,
        tenant_id: Option<&str>,
        target_triple: &str,
        content_hash: &str,
        compiled_data: Vec<u8>,
    ) -> Result<(), RegistryError> {
        use crate::database::schema::unified::package_artifacts;
        use crate::database::universal_types::{
            UniversalBinary, UniversalTimestamp, UniversalUuid,
        };
        let new = crate::dal::unified::models::NewPackageArtifact {
            id: UniversalUuid::new_v4(),
            package_name: package_name.to_string(),
            version: version.to_string(),
            tenant_id: tenant_id.map(|s| s.to_string()),
            target_triple: target_triple.to_string(),
            content_hash: content_hash.to_string(),
            compiled_data: UniversalBinary::new(compiled_data),
            created_at: UniversalTimestamp::now(),
        };
        let (pn, ver, tt) = (
            package_name.to_string(),
            version.to_string(),
            target_triple.to_string(),
        );
        let tid = tenant_id.map(|s| s.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                let mut del = diesel::delete(package_artifacts::table)
                    .filter(package_artifacts::package_name.eq(&pn))
                    .filter(package_artifacts::version.eq(&ver))
                    .filter(package_artifacts::target_triple.eq(&tt))
                    .into_boxed();
                del = match &tid {
                    Some(t) => del.filter(package_artifacts::tenant_id.eq(t.clone())),
                    None => del.filter(package_artifacts::tenant_id.is_null()),
                };
                del.execute(conn)?;
                diesel::insert_into(package_artifacts::table)
                    .values(&new)
                    .execute(conn)?;
                Ok(())
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// CLOACINA-T-1073: make the vendored sets of a Python package version be
    /// exactly `sets` (platform, digest, archive). Each platform gets one row,
    /// under the key `python-vendor:<platform>`. The function removes the rows
    /// of the version that are not in `sets`. Thus a build with no vendored set
    /// leaves none behind: the package ships `vendor/`, or has no dependencies.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when a statement of the transaction fails.
    pub async fn replace_python_vendor_artifacts(
        &self,
        package_name: &str,
        version: &str,
        sets: Vec<(String, String, Vec<u8>)>,
    ) -> Result<(), RegistryError> {
        use crate::database::schema::unified::package_artifacts;
        use crate::database::universal_types::UniversalBinary;
        use cloacina_workflow_plugin::python_vendor::{
            VENDOR_ARTIFACT_PREFIX, vendor_artifact_key,
        };
        let rows: Vec<crate::dal::unified::models::NewPackageArtifact> = sets
            .into_iter()
            .map(
                |(platform, digest, data)| crate::dal::unified::models::NewPackageArtifact {
                    id: UniversalUuid::new_v4(),
                    package_name: package_name.to_string(),
                    version: version.to_string(),
                    tenant_id: None,
                    target_triple: vendor_artifact_key(&platform),
                    content_hash: digest,
                    compiled_data: UniversalBinary::new(data),
                    created_at: UniversalTimestamp::now(),
                },
            )
            .collect();
        let (pn, ver) = (package_name.to_string(), version.to_string());
        let pattern = format!("{VENDOR_ARTIFACT_PREFIX}%");
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                diesel::delete(package_artifacts::table)
                    .filter(package_artifacts::package_name.eq(&pn))
                    .filter(package_artifacts::version.eq(&ver))
                    .filter(package_artifacts::target_triple.like(&pattern))
                    .execute(conn)?;
                for row in &rows {
                    diesel::insert_into(package_artifacts::table)
                        .values(row)
                        .execute(conn)?;
                }
                Ok(())
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// CLOACINA-T-1073: the platforms that a Python package version has a
    /// vendored set for, sorted.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn python_vendor_platforms(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Vec<String>, RegistryError> {
        use crate::database::schema::unified::package_artifacts;
        use cloacina_workflow_plugin::python_vendor::{
            VENDOR_ARTIFACT_PREFIX, vendor_artifact_platform,
        };
        let (pn, ver) = (package_name.to_string(), version.to_string());
        let pattern = format!("{VENDOR_ARTIFACT_PREFIX}%");
        let keys: Vec<String> = crate::interact_on_backend!(self.dal, |conn| {
            package_artifacts::table
                .filter(package_artifacts::package_name.eq(pn))
                .filter(package_artifacts::version.eq(ver))
                .filter(package_artifacts::target_triple.like(pattern))
                .select(package_artifacts::target_triple)
                .load::<String>(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let mut platforms: Vec<String> = keys
            .iter()
            .filter_map(|k| vendor_artifact_platform(k).map(str::to_string))
            .collect();
        platforms.sort();
        platforms.dedup();
        Ok(platforms)
    }

    /// CLOACINA-T-1073: the vendored set of a Python package version for
    /// `platform`, or `None` when the compiler stored none for it. The set of
    /// another platform never serves: environment markers make the sets differ
    /// even when no wheel holds compiled code.
    ///
    /// # Errors
    ///
    /// Returns the errors of `get_artifact_data_for_target`.
    pub async fn get_python_vendor_artifact(
        &self,
        package_name: &str,
        version: &str,
        platform: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        use cloacina_workflow_plugin::python_vendor::vendor_artifact_key;
        self.get_artifact_data_for_target(package_name, version, &vendor_artifact_key(platform))
            .await
    }

    /// CLOACINA-T-1073: write `python_platforms` into the stored metadata of a
    /// package row: the platforms a compiler vendored compiled code for, or
    /// `None` for any platform. Fleet dispatch reads it
    /// ([`DispatchPackage::python_platforms`]).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query or the update fails.
    /// Returns `RegistryError::Serialization` when the stored metadata does not parse, or cannot go back to JSON.
    pub async fn set_python_platforms(
        &self,
        package_id: Uuid,
        platforms: Option<Vec<String>>,
    ) -> Result<(), RegistryError> {
        let pid = UniversalUuid(package_id);
        let stored: Option<String> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .select(workflow_packages::metadata)
                .first::<String>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let Some(stored) = stored else {
            return Ok(());
        };
        let mut metadata: PackageMetadata =
            serde_json::from_str(&stored).map_err(RegistryError::Serialization)?;
        if metadata.python_platforms == platforms {
            return Ok(());
        }
        metadata.python_platforms = platforms;
        let json = serde_json::to_string(&metadata).map_err(RegistryError::Serialization)?;
        crate::interact_on_backend!(self.dal, |conn| {
            diesel::update(workflow_packages::table.filter(workflow_packages::id.eq(pid)))
                .set(workflow_packages::metadata.eq(json))
                .execute(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(())
    }

    /// CLOACINA-T-0836: upsert one packed constructor provider for a consumer
    /// package. `provider_data` is the packed `.cloacina` archive of the
    /// provider. The reconciler unpacks it into a `providers/` tree at load.
    /// `runtime` is the provider runtime, and `target_triple` is `None` for the
    /// primary row. A delete and an insert run in one transaction, as in
    /// [`Self::upsert_artifact`]. Thus a rebuild replaces the previous row for
    /// the same package, tenant, provider and target (CLOACINA-T-0908).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when a statement of the transaction fails.
    #[allow(clippy::too_many_arguments)]
    pub async fn upsert_provider(
        &self,
        package_name: &str,
        version: &str,
        tenant_id: Option<&str>,
        provider_name: &str,
        provider_version: &str,
        content_hash: &str,
        provider_data: Vec<u8>,
        runtime: &str,
        target_triple: Option<&str>,
    ) -> Result<(), RegistryError> {
        use crate::database::schema::unified::package_providers;
        use crate::database::universal_types::{
            UniversalBinary, UniversalTimestamp, UniversalUuid,
        };
        let new = crate::dal::unified::models::NewPackageProvider {
            id: UniversalUuid::new_v4(),
            package_name: package_name.to_string(),
            version: version.to_string(),
            tenant_id: tenant_id.map(|s| s.to_string()),
            provider_name: provider_name.to_string(),
            provider_version: provider_version.to_string(),
            content_hash: content_hash.to_string(),
            provider_data: UniversalBinary::new(provider_data),
            created_at: UniversalTimestamp::now(),
            target_triple: target_triple.map(|s| s.to_string()),
            runtime: runtime.to_string(),
        };
        let (pn, ver, prov) = (
            package_name.to_string(),
            version.to_string(),
            provider_name.to_string(),
        );
        let tid = tenant_id.map(|s| s.to_string());
        let tt = target_triple.map(|s| s.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<_, diesel::result::Error, _>(|conn| {
                // CLOACINA-T-0908: the delete-filter is TRIPLE-scoped so the
                // primary (NULL) row and per-arch rows COEXIST — previously a
                // second-arch per-target compile clobbered the primary build.
                let mut del = diesel::delete(package_providers::table)
                    .filter(package_providers::package_name.eq(&pn))
                    .filter(package_providers::version.eq(&ver))
                    .filter(package_providers::provider_name.eq(&prov))
                    .into_boxed();
                del = match &tid {
                    Some(t) => del.filter(package_providers::tenant_id.eq(t.clone())),
                    None => del.filter(package_providers::tenant_id.is_null()),
                };
                del = match &tt {
                    Some(t) => del.filter(package_providers::target_triple.eq(t.clone())),
                    None => del.filter(package_providers::target_triple.is_null()),
                };
                del.execute(conn)?;
                diesel::insert_into(package_providers::table)
                    .values(&new)
                    .execute(conn)?;
                Ok(())
            })
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// CLOACINA-T-0836: every packed provider row for a consumer package. The
    /// reconciler unpacks this set into `providers/` before it resolves the
    /// `constructor!` nodes. Empty for packages that use no constructors.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_providers_for_package(
        &self,
        package_name: &str,
        version: &str,
        tenant_id: Option<&str>,
    ) -> Result<Vec<crate::dal::unified::models::PackageProvider>, RegistryError> {
        use crate::database::schema::unified::package_providers;
        let (pn, ver) = (package_name.to_string(), version.to_string());
        let tid = tenant_id.map(|s| s.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            let mut q = package_providers::table
                .filter(package_providers::package_name.eq(&pn))
                .filter(package_providers::version.eq(&ver))
                .into_boxed();
            q = match &tid {
                Some(t) => q.filter(package_providers::tenant_id.eq(t.clone())),
                None => q.filter(package_providers::tenant_id.is_null()),
            };
            q.select(crate::dal::unified::models::PackageProvider::as_select())
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// `true` when the primary build of a package has a native provider
    /// (CLOACINA-T-1734).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn has_native_provider(&self, package_id: Uuid) -> Result<bool, RegistryError> {
        use crate::database::schema::unified::{package_providers, workflow_packages};
        let id = crate::database::universal_types::UniversalUuid(package_id);
        let count: i64 = crate::interact_on_backend!(self.dal, |conn| {
            let row: Option<(String, String)> = workflow_packages::table
                .filter(workflow_packages::id.eq(id))
                .select((workflow_packages::package_name, workflow_packages::version))
                .first(conn)
                .optional()?;
            let Some((pn, ver)) = row else {
                return Ok(0);
            };
            package_providers::table
                .filter(package_providers::package_name.eq(&pn))
                .filter(package_providers::version.eq(&ver))
                .filter(package_providers::tenant_id.is_null())
                .filter(package_providers::target_triple.is_null())
                .filter(package_providers::runtime.eq("native"))
                .count()
                .get_result(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(count > 0)
    }

    /// CLOACINA-T-0908 (producer): the active (success, not superseded) packages
    /// whose primary rows have a native provider with no per-arch row for
    /// `target_triple`. This scan is the provider twin of
    /// [`find_packages_missing_target_artifact`](Self::find_packages_missing_target_artifact).
    /// The per-target compiler joins the two results. A rebuild of the package,
    /// from kept source on the target arch, packs its native providers again.
    /// The rebuild stores rows with the triple as key. WASM providers do not
    /// depend on the architecture, so they never appear here.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when one of the queries fails.
    pub async fn find_packages_missing_target_provider(
        &self,
        target_triple: &str,
        tenant_id: Option<&str>,
        name_filter: Option<&str>,
    ) -> Result<
        Vec<(
            crate::database::universal_types::UniversalUuid,
            String,
            String,
        )>,
        RegistryError,
    > {
        use crate::database::schema::unified::{package_providers, workflow_packages};
        use crate::database::universal_types::{UniversalBool, UniversalUuid};

        let (tid, nf, tt) = (
            tenant_id.map(|s| s.to_string()),
            name_filter.map(|s| s.to_string()),
            target_triple.to_string(),
        );
        // 1. Active success packages (optionally one name) in tenant scope.
        let success: Vec<(UniversalUuid, String, String)> =
            crate::interact_on_backend!(self.dal, |conn| {
                let mut q = workflow_packages::table
                    .filter(workflow_packages::build_status.eq("success"))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .into_boxed();
                q = match &tid {
                    Some(t) => q.filter(workflow_packages::tenant_id.eq(t.clone())),
                    None => q.filter(workflow_packages::tenant_id.is_null()),
                };
                if let Some(n) = &nf {
                    q = q.filter(workflow_packages::package_name.eq(n.clone()));
                }
                q.select((
                    workflow_packages::id,
                    workflow_packages::package_name,
                    workflow_packages::version,
                ))
                .load(conn)
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        // 2. Keep packages with a primary NATIVE provider row missing its
        //    per-arch twin. Row counts are tiny; filter in Rust for clarity.
        let mut missing = Vec::new();
        for (id, name, version) in success {
            let (pn, ver, tt2) = (name.clone(), version.clone(), tt.clone());
            let rows: Vec<(String, Option<String>, String)> =
                crate::interact_on_backend!(self.dal, |conn| {
                    package_providers::table
                        .filter(package_providers::package_name.eq(&pn))
                        .filter(package_providers::version.eq(&ver))
                        .filter(package_providers::tenant_id.is_null())
                        .filter(
                            package_providers::target_triple
                                .is_null()
                                .or(package_providers::target_triple.eq(&tt2)),
                        )
                        .select((
                            package_providers::provider_name,
                            package_providers::target_triple,
                            package_providers::runtime,
                        ))
                        .load(conn)
                })
                .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
            let needs = rows.iter().any(|(prov, triple, runtime)| {
                triple.is_none()
                    && runtime == "native"
                    && !rows
                        .iter()
                        .any(|(p2, t2, _)| p2 == prov && t2.as_deref() == Some(tt.as_str()))
            });
            if needs {
                missing.push((id, name, version));
            }
        }
        Ok(missing)
    }

    /// CLOACINA-T-0780 (producer): the active (success, not superseded) packages in
    /// this tenant scope that have no per-target artifact for `target_triple`.
    /// A `--build-target` compiler scans this set and fills it. `name_filter`
    /// limits the scan to one package, to keep the emulated demo build cheap.
    /// Returns (id, name, version), so the caller can call `execute_build(id)`
    /// and then `upsert_artifact`.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when one of the queries fails.
    pub async fn find_packages_missing_target_artifact(
        &self,
        target_triple: &str,
        tenant_id: Option<&str>,
        name_filter: Option<&str>,
    ) -> Result<
        Vec<(
            crate::database::universal_types::UniversalUuid,
            String,
            String,
        )>,
        RegistryError,
    > {
        use crate::database::schema::unified::{package_artifacts, workflow_packages};
        use crate::database::universal_types::{UniversalBool, UniversalUuid};
        // 1. Active success packages (optionally a single name) in tenant scope.
        let (tid, nf) = (
            tenant_id.map(|s| s.to_string()),
            name_filter.map(|s| s.to_string()),
        );
        let success: Vec<(UniversalUuid, String, String)> =
            crate::interact_on_backend!(self.dal, |conn| {
                let mut q = workflow_packages::table
                    .filter(workflow_packages::build_status.eq("success"))
                    .filter(workflow_packages::superseded.eq(UniversalBool(false)))
                    .into_boxed();
                q = match &tid {
                    Some(t) => q.filter(workflow_packages::tenant_id.eq(t.clone())),
                    None => q.filter(workflow_packages::tenant_id.is_null()),
                };
                if let Some(n) = &nf {
                    q = q.filter(workflow_packages::package_name.eq(n.clone()));
                }
                q.select((
                    workflow_packages::id,
                    workflow_packages::package_name,
                    workflow_packages::version,
                ))
                .load::<(UniversalUuid, String, String)>(conn)
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        // 2. (package_name, version) that already have an artifact for this triple.
        let tt = target_triple.to_string();
        let existing: Vec<(String, String)> = crate::interact_on_backend!(self.dal, |conn| {
            package_artifacts::table
                .filter(package_artifacts::target_triple.eq(tt))
                .select((package_artifacts::package_name, package_artifacts::version))
                .load::<(String, String)>(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let have: std::collections::HashSet<(String, String)> = existing.into_iter().collect();
        Ok(success
            .into_iter()
            .filter(|(_, n, v)| !have.contains(&(n.clone(), v.clone())))
            .collect())
    }

    // ────────────────────────────────────────────────────────────────────
    // CLOACINA-T-0716: agent fleet — Python source fetch + language dispatch.
    // ────────────────────────────────────────────────────────────────────

    /// The active build of a package as a [`DispatchPackage`]: the row id and
    /// version, with the digest and the language. The active-row filter is that
    /// of `get_active_row_for_package`. (CLOACINA-T-1018)
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_active_dispatch(
        &self,
        package_name: &str,
        tenant_id: Option<&str>,
    ) -> Result<Option<DispatchPackage>, RegistryError> {
        let row = self
            .get_active_row_for_package(package_name, tenant_id)
            .await?;
        Ok(row.map(DispatchPackage::from_row))
    }

    /// The package version that a task of `workflow_execution_id` runs on
    /// (CLOACINA-T-1018).
    ///
    /// The rule: an execution runs all its tasks on one version of a package.
    /// The first dispatched task of the execution pins the version that is
    /// active at that moment (a row in `workflow_execution_package_pins`).
    /// Each later task reads the pin and gets that version. This stays true when
    /// a newer version becomes active and supersedes the pinned one.
    ///
    /// Returns `Ok(None)` when there is no pin and no active version. Returns
    /// an error when the pinned version has no successful build or no longer
    /// exists: the execution does not move to another version.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Internal` when the pinned version has no successful build or no longer exists.
    /// It also returns `RegistryError::Internal` when three pin writes in a row find the active version gone.
    /// It also returns `RegistryError::Internal` when the read of the new pin finds no pin.
    /// Returns `RegistryError::Database` when a database query or write fails.
    pub async fn resolve_dispatch_for_execution(
        &self,
        workflow_execution_id: UniversalUuid,
        package_name: &str,
        tenant_id: Option<&str>,
    ) -> Result<Option<DispatchPackage>, RegistryError> {
        use crate::dal::unified::models::WorkflowExecutionPackagePin;

        let pinned = match self
            .get_execution_pin(workflow_execution_id, package_name)
            .await?
        {
            Some(pin) => pin,
            None => {
                // A version deleted between the read of the active row and the
                // pin write is not pinned (CLOACINA-T-1130): read the active
                // row again.
                let mut tries = 0;
                let active = loop {
                    let Some(active) = self
                        .get_active_row_for_package(package_name, tenant_id)
                        .await?
                    else {
                        return Ok(None);
                    };
                    let pin = WorkflowExecutionPackagePin {
                        workflow_execution_id,
                        package_name: package_name.to_string(),
                        package_id: active.id,
                        version: active.version.clone(),
                        created_at: UniversalTimestamp::now(),
                    };
                    if self.write_pin_if_version_exists(pin).await? {
                        break active;
                    }
                    tries += 1;
                    if tries == 3 {
                        return Err(RegistryError::Internal(format!(
                            "the active version of package `{}` was deleted while execution {} \
                             was pinned to it, {} times",
                            package_name, workflow_execution_id.0, tries
                        )));
                    }
                };
                // Read back: another task of the execution may have pinned first.
                let stored = self
                    .get_execution_pin(workflow_execution_id, package_name)
                    .await?
                    .ok_or_else(|| {
                        RegistryError::Internal(format!(
                            "version pin of execution {} for package `{}` was not stored",
                            workflow_execution_id.0, package_name
                        ))
                    })?;
                if stored.package_id == active.id {
                    return Ok(Some(DispatchPackage::from_row(active)));
                }
                stored
            }
        };

        let package_id = pinned.package_id;
        let row: Option<DispatchRow> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::id.eq(package_id))
                .filter(workflow_packages::build_status.eq("success"))
                .select(DispatchRow::as_select())
                .first(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        match row {
            Some(row) => Ok(Some(DispatchPackage::from_row(row))),
            None => Err(RegistryError::Internal(format!(
                "execution {} is pinned to version {} of package `{}`, which is no longer \
                 built or was deleted",
                workflow_execution_id.0, pinned.version, package_name
            ))),
        }
    }

    /// The version pin of an execution for a package, if the table has one.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_execution_pin(
        &self,
        workflow_execution_id: UniversalUuid,
        package_name: &str,
    ) -> Result<Option<crate::dal::unified::models::WorkflowExecutionPackagePin>, RegistryError>
    {
        use crate::dal::unified::models::WorkflowExecutionPackagePin;
        use crate::database::schema::unified::workflow_execution_package_pins as pins;
        let name = package_name.to_string();
        crate::interact_on_backend!(self.dal, |conn| {
            pins::table
                .filter(pins::workflow_execution_id.eq(workflow_execution_id))
                .filter(pins::package_name.eq(name))
                .select(WorkflowExecutionPackagePin::as_select())
                .first(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// Of the package rows `package_ids`, those with the pin of an execution
    /// that has not ended (CLOACINA-T-1639).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    #[cfg_attr(not(feature = "test-support"), doc(hidden))] // Not API: the engine uses it.
    pub async fn versions_with_open_runs(
        &self,
        package_ids: &[Uuid],
    ) -> Result<std::collections::HashSet<Uuid>, RegistryError> {
        use crate::dal::unified::workflow_execution::TERMINAL_EXECUTION_STATUSES;
        use crate::database::schema::unified::{
            workflow_execution_package_pins as pins, workflow_executions,
        };
        let ids: Vec<UniversalUuid> = package_ids.iter().map(|id| UniversalUuid(*id)).collect();
        let open: Vec<UniversalUuid> = crate::interact_on_backend!(self.dal, |conn| {
            pins::table
                .filter(pins::package_id.eq_any(ids))
                .filter(
                    pins::workflow_execution_id.eq_any(
                        workflow_executions::table
                            .filter(
                                workflow_executions::status
                                    .ne_all(TERMINAL_EXECUTION_STATUSES.to_vec()),
                            )
                            .select(workflow_executions::id),
                    ),
                )
                .select(pins::package_id)
                .distinct()
                .load(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(open.into_iter().map(|id| id.0).collect())
    }

    /// The version pin of an execution for a package. When there is no pin,
    /// this function writes it now (CLOACINA-T-1137). The in-process executor
    /// calls it with the version that it has loaded. The first task of an
    /// execution pins that version. Each later task gets the stored pin back,
    /// which can name another version. Returns an error when a delete removed
    /// the version that `package_id` names before the pin write.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Internal` when a delete removes the version of `package_id` before the pin write.
    /// It also returns `RegistryError::Internal` when the read of the new pin finds no pin.
    /// Returns `RegistryError::Database` when a database query or write fails.
    pub async fn pin_execution_to_version(
        &self,
        workflow_execution_id: UniversalUuid,
        package_name: &str,
        package_id: UniversalUuid,
        version: &str,
    ) -> Result<crate::dal::unified::models::WorkflowExecutionPackagePin, RegistryError> {
        use crate::dal::unified::models::WorkflowExecutionPackagePin;

        if let Some(pin) = self
            .get_execution_pin(workflow_execution_id, package_name)
            .await?
        {
            return Ok(pin);
        }
        let pin = WorkflowExecutionPackagePin {
            workflow_execution_id,
            package_name: package_name.to_string(),
            package_id,
            version: version.to_string(),
            created_at: UniversalTimestamp::now(),
        };
        if !self.write_pin_if_version_exists(pin).await? {
            return Err(RegistryError::Internal(format!(
                "version {} of package `{}` was deleted before execution {} was pinned to it",
                version, package_name, workflow_execution_id.0
            )));
        }
        // Read back: another task of the execution may have pinned first.
        self.get_execution_pin(workflow_execution_id, package_name)
            .await?
            .ok_or_else(|| {
                RegistryError::Internal(format!(
                    "version pin of execution {} for package `{}` was not stored",
                    workflow_execution_id.0, package_name
                ))
            })
    }

    /// The dependencies of `task` in the package row `package_id`, from the
    /// task list on the row (CLOACINA-T-1137). An execution makes the input
    /// context of a task from the version of its pin. It does not use the
    /// version that the process has loaded now.
    ///
    /// The row holds a dependency as a local task id or as a
    /// `{tenant}::package::workflow::task` template. Both resolve in the
    /// tenant, package and workflow of `task`, as the task registrar does.
    ///
    /// Returns `Ok(None)` when the row has no task list (metadata from before
    /// the task list): the caller uses the loaded task. Returns an error when
    /// the row does not exist, or lists tasks but not `task`.
    ///
    /// # Errors
    ///
    /// Returns the errors of `version_task_edges`.
    /// Returns `RegistryError::Internal` when the version does not list `task`, or when a dependency does not parse.
    pub async fn task_dependencies_in_version(
        &self,
        package_id: Uuid,
        task: &cloacina_workflow::TaskNamespace,
    ) -> Result<Option<Vec<cloacina_workflow::TaskNamespace>>, RegistryError> {
        match self.version_task_edges(package_id).await? {
            Some(edges) => edges.dependencies_of(task).map(Some),
            None => Ok(None),
        }
    }

    /// The edges of every task of the package row `package_id`, from the task
    /// list stored on the row (CLOACINA-T-1146). The scheduler decides when a
    /// task of a pinned execution is ready from them.
    ///
    /// Returns `Ok(None)` when the row has no task list, and an error when
    /// the row does not exist.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    /// Returns `RegistryError::Internal` when no row has the id `package_id`.
    /// Returns `RegistryError::Serialization` when the stored metadata does not parse.
    pub async fn version_task_edges(
        &self,
        package_id: Uuid,
    ) -> Result<Option<VersionTaskEdges>, RegistryError> {
        use crate::registry::package_metadata::PackageMetadata;

        let pid = UniversalUuid(package_id);
        let stored: Option<String> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .select(workflow_packages::metadata)
                .first::<String>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        let stored = stored.ok_or_else(|| {
            RegistryError::Internal(format!("package row {} is gone", package_id))
        })?;
        let metadata: PackageMetadata =
            serde_json::from_str(&stored).map_err(RegistryError::Serialization)?;
        if metadata.tasks.is_empty() {
            return Ok(None);
        }
        Ok(Some(VersionTaskEdges {
            version: metadata.version,
            tasks: metadata
                .tasks
                .into_iter()
                .map(|t| (t.local_id, t.dependencies))
                .collect(),
        }))
    }

    /// The metadata document on the package row `package_id`: `None` when the
    /// row has no document.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    /// Returns `RegistryError::Internal` when no row has the id `package_id`.
    #[doc(hidden)] // Not API: the engine uses it.
    pub async fn metadata_document(
        &self,
        package_id: Uuid,
    ) -> Result<Option<String>, RegistryError> {
        let pid = UniversalUuid(package_id);
        let stored: Option<Option<String>> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::id.eq(pid))
                .select(workflow_packages::metadata_document)
                .first::<Option<String>>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        stored.ok_or_else(|| RegistryError::Internal(format!("package row {} is gone", package_id)))
    }

    /// The **active** row of a package name in a tenant scope.
    ///
    /// "Active" = `build_status = 'success'` AND `NOT superseded`. Both filters
    /// are necessary. Without `superseded`, agents get a stale cdylib after a
    /// new upload. Without the status filter, the row can be an unbuilt or
    /// failed build. Returns `Ok(None)` when no active row matches.
    async fn get_active_row_for_package(
        &self,
        package_name: &str,
        tenant_id: Option<&str>,
    ) -> Result<Option<DispatchRow>, RegistryError> {
        let package_name = package_name.to_string();
        let tenant_id = tenant_id.map(|s| s.to_string());
        crate::interact_on_backend!(self.dal, |conn| {
            let base = workflow_packages::table
                .filter(workflow_packages::package_name.eq(package_name))
                .filter(workflow_packages::build_status.eq("success"))
                .filter(workflow_packages::superseded.eq(UniversalBool(false)));
            match tenant_id {
                Some(t) => base
                    .filter(workflow_packages::tenant_id.eq(t))
                    .select(DispatchRow::as_select())
                    .first(conn)
                    .optional(),
                None => base
                    .filter(workflow_packages::tenant_id.is_null())
                    .select(DispatchRow::as_select())
                    .first(conn)
                    .optional(),
            }
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))
    }

    /// The source `.cloacina` archive bytes of the package whose successful
    /// build has `content_hash == digest`. A newer version can supersede it. The
    /// registry (`workflow_registry.data`) holds the uploaded archive. For a
    /// Python package, it is the importable `workflow/` + `vendor/` tree
    /// (`compiled_data` is empty). `GET /v1/agent/source/{digest}` serves it,
    /// so a DB-less agent can fetch and import a Python package (CLOACINA-T-0716).
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_package_archive_by_content_hash(
        &self,
        content_hash: &str,
    ) -> Result<Option<Vec<u8>>, RegistryError> {
        use crate::database::universal_types::UniversalBinary;
        let content_hash = content_hash.to_string();
        // Two single-table lookups (package row → registry_id → archive),
        // avoiding a cross-table join the unified schema doesn't wire up.
        let result: Option<UniversalBinary> = crate::interact_on_backend!(self.dal, |conn| {
            let pkg: Option<UnifiedWorkflowPackage> = workflow_packages::table
                .filter(workflow_packages::content_hash.eq(content_hash))
                .filter(workflow_packages::build_status.eq("success"))
                .first::<UnifiedWorkflowPackage>(conn)
                .optional()?;
            match pkg {
                Some(p) => workflow_registry::table
                    .filter(workflow_registry::id.eq(p.registry_id))
                    .select(workflow_registry::data)
                    .first::<UniversalBinary>(conn)
                    .optional(),
                None => Ok(None),
            }
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(result.map(|b| b.into_inner()))
    }

    /// Resolve the `(package_name, version)` of a successful build from its
    /// content hash. CLOACINA-T-0838: agents name packages by artifact digest
    /// (content-addressed), but `package_providers` uses name and version as
    /// key. The `/v1/agent/providers/{digest}` route uses this function as the
    /// bridge.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_package_name_version_by_content_hash(
        &self,
        content_hash: &str,
    ) -> Result<Option<(String, String)>, RegistryError> {
        let content_hash = content_hash.to_string();
        let result: Option<(String, String)> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table
                .filter(workflow_packages::content_hash.eq(content_hash))
                .filter(workflow_packages::build_status.eq("success"))
                .select((workflow_packages::package_name, workflow_packages::version))
                .first::<(String, String)>(conn)
                .optional()
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;
        Ok(result)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<'a> WorkflowPackagesDAL<'a> {
    /// Retrieve package metadata from the database.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    /// Returns `RegistryError::Serialization` when the stored metadata does not parse.
    pub async fn get_package_metadata(
        &self,
        package_name: &str,
        version: &str,
    ) -> Result<Option<(String, PackageMetadata)>, RegistryError> {
        let package_name = package_name.to_string();
        let version = version.to_string();

        let result: Option<UnifiedWorkflowPackage> =
            crate::interact_on_backend!(self.dal, |conn| {
                workflow_packages::table
                    .filter(workflow_packages::package_name.eq(&package_name))
                    .filter(workflow_packages::version.eq(&version))
                    .first::<UnifiedWorkflowPackage>(conn)
                    .optional()
            })
            .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        if let Some(record) = result {
            let metadata: PackageMetadata =
                serde_json::from_str(&record.metadata).map_err(RegistryError::Serialization)?;
            Ok(Some((record.registry_id.0.to_string(), metadata)))
        } else {
            Ok(None)
        }
    }

    /// List all packages in the registry.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn list_all_packages(&self) -> Result<Vec<WorkflowPackage>, RegistryError> {
        let results: Vec<UnifiedWorkflowPackage> = crate::interact_on_backend!(self.dal, |conn| {
            workflow_packages::table.load::<UnifiedWorkflowPackage>(conn)
        })
        .map_err(|e| RegistryError::Database(format!("Database error: {}", e)))?;

        Ok(results.into_iter().map(Into::into).collect())
    }

    /// `(content_hash, language)` for the **active** build of a package.
    /// `language` is `"python"` when the build made no cdylib, else `"rust"`.
    /// The compiler gives a pure-Python package an empty artifact, so its
    /// `compiled_data` is empty. The `FleetExecutor` writes `language` into the
    /// `WorkPacket`, so the agent loads the package the right way (dlopen or
    /// PyO3 import). The active-row filter is that of
    /// `get_active_row_for_package`.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Database` when it cannot get a database connection, or when the query fails.
    pub async fn get_active_dispatch_for_package(
        &self,
        package_name: &str,
        tenant_id: Option<&str>,
    ) -> Result<Option<(String, String)>, RegistryError> {
        let row = self
            .get_active_row_for_package(package_name, tenant_id)
            .await?;
        Ok(row
            .map(DispatchPackage::from_row)
            .map(|p| (p.content_hash, p.language)))
    }
}

/// The columns of a package row that [`DispatchPackage`] needs (CLOACINA-T-1878).
/// The library is some megabytes, and the fleet loop reads the builds on each
/// tick. Thus the database gives only whether there is a library.
#[derive(Debug, Queryable, Selectable)]
#[diesel(table_name = workflow_packages)]
struct DispatchRow {
    id: UniversalUuid,
    version: String,
    metadata: String,
    content_hash: String,
    superseded: UniversalBool,
    metadata_document: Option<String>,
    plugin_interface_version: Option<i32>,
    interface_checked_for: Option<i32>,
    needs_new_build: Option<String>,
    // The two databases get the length with no read of the bytes.
    #[diesel(select_expression = sql::<Bool>("COALESCE(LENGTH(compiled_data), 0) > 0"))]
    #[diesel(select_expression_type = SqlLiteral<Bool>)]
    has_library: bool,
}

/// What fleet dispatch needs to know about the package version a task runs on
/// (CLOACINA-T-1018).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPackage {
    /// The `workflow_packages` row.
    pub package_id: Uuid,
    /// The version of the package row.
    pub version: String,
    /// Digest of the primary build (the uploaded archive's content hash).
    pub content_hash: String,
    /// `"python"` when the build produced no cdylib, else `"rust"`.
    pub language: String,
    /// CLOACINA-T-1048: the platforms that a Python package can run on, in the
    /// `<arch>-<os>` form of the `target_triple` of an agent. `None` means any
    /// platform: the package has no vendored dependencies with compiled code.
    /// Always `None` for a Rust package: its platforms are its per-target
    /// artifacts.
    pub python_platforms: Option<Vec<String>>,
    /// CLOACINA-T-1081: the names of the secrets this version declares, from
    /// its stored metadata document. `None` when the row has no document (no
    /// describe yet, or the describe failed), or the document does not parse.
    pub declared_secrets: Option<Vec<String>>,
    /// CLOACINA-T-1086: the plugin interface version of a Rust build, as its
    /// compiler recorded it. Dispatch sends the package only to an agent with
    /// the same number. A Python package has a number when it has a bundled
    /// native provider (CLOACINA-T-1734). `None`: any other Python package, or
    /// a build from before the column. Dispatch sends such a package to any
    /// agent.
    pub plugin_interface_version: Option<u32>,
    /// CLOACINA-T-1085: why the package needs a new publish, and what to do.
    /// `None` when the package needs nothing.
    pub needs_new_build: Option<String>,
    /// CLOACINA-T-1774: the plugin interface version that a compiler checked
    /// this row for last. `None`: no check yet.
    pub interface_checked_for: Option<u32>,
    /// A newer version of the package is in service. The compiler builds only
    /// the version in service again.
    pub superseded: bool,
    /// CLOACINA-T-1201: the target of the primary build of a Rust package,
    /// as its metadata document records it. It is the target of the compiler
    /// that made the build. `None`: a Python package, or no recorded target
    /// (no document, or a document from before the field).
    pub primary_target_triple: Option<String>,
}

impl DispatchPackage {
    /// The target that an agent must have to run the primary build. It is the
    /// recorded target. For a build that records none, it is the target of this
    /// process, as before the record (CLOACINA-T-1201).
    pub fn primary_build_target(&self) -> String {
        self.primary_target_triple
            .clone()
            .unwrap_or_else(cloacina_fleet_protocol::host_target_triple)
    }
}

/// The edges of the tasks of one package version, as its row holds them
/// (CLOACINA-T-1146). Each local task id has the dependencies that it names.
/// A dependency is a local id or a `{tenant}::package::workflow::task` template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionTaskEdges {
    /// The version of the row.
    pub version: String,
    /// Local task id to the dependencies it names.
    pub tasks: std::collections::HashMap<String, Vec<String>>,
}

impl VersionTaskEdges {
    /// The dependencies of `task` in this version. Local ids and templates
    /// resolve in the tenant, package and workflow of `task`, as the task
    /// registrar does. Returns an error when the version does not list the task.
    ///
    /// # Errors
    ///
    /// Returns `RegistryError::Internal` when this version does not list `task`.
    /// It also returns `RegistryError::Internal` when a dependency template does not parse as a task namespace.
    pub fn dependencies_of(
        &self,
        task: &cloacina_workflow::TaskNamespace,
    ) -> Result<Vec<cloacina_workflow::TaskNamespace>, RegistryError> {
        let deps = self.tasks.get(&task.task_id).ok_or_else(|| {
            RegistryError::Internal(format!(
                "version {} of package `{}` has no task `{}`",
                self.version, task.package_name, task.task_id
            ))
        })?;
        deps.iter()
            .map(|dep| {
                if dep.contains("::") {
                    let full = dep.replace("{tenant}", &task.tenant_id);
                    cloacina_workflow::parse_namespace(&full).map_err(|e| {
                        RegistryError::Internal(format!(
                            "version {} of package `{}`: dependency `{}` of task `{}` does \
                             not parse: {}",
                            self.version, task.package_name, dep, task.task_id, e
                        ))
                    })
                } else {
                    Ok(cloacina_workflow::TaskNamespace::new(
                        &task.tenant_id,
                        &task.package_name,
                        &task.workflow_id,
                        dep,
                    ))
                }
            })
            .collect()
    }
}

impl DispatchPackage {
    fn from_row(row: DispatchRow) -> Self {
        let has_cdylib = row.has_library;
        let python_platforms = if has_cdylib {
            None
        } else {
            python_platforms_of_metadata(&row.metadata)
        };
        let declared_secrets = row
            .metadata_document
            .as_deref()
            .and_then(declared_secrets_of_document);
        let primary_target_triple = if has_cdylib {
            row.metadata_document
                .as_deref()
                .and_then(target_triple_of_document)
        } else {
            None
        };
        Self {
            primary_target_triple,
            package_id: row.id.0,
            version: row.version,
            content_hash: row.content_hash,
            language: if has_cdylib { "rust" } else { "python" }.to_string(),
            python_platforms,
            declared_secrets,
            plugin_interface_version: row
                .plugin_interface_version
                .and_then(|v| u32::try_from(v).ok()),
            needs_new_build: row.needs_new_build,
            interface_checked_for: row
                .interface_checked_for
                .and_then(|v| u32::try_from(v).ok()),
            superseded: row.superseded.0,
        }
    }
}

/// A build served by its digest (CLOACINA-T-1254).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildByDigest {
    /// The library bytes (empty for a package with no library).
    pub data: Vec<u8>,
    /// The `<arch>-<os>` target the library is for. `None`: no library.
    pub target_triple: Option<String>,
}

/// CLOACINA-T-1201: the `target_triple` of a stored metadata document: the
/// target of the library it describes. `None` when the text is not a JSON
/// object, or the document records no target.
pub(crate) fn target_triple_of_document(document_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(document_json).ok()?;
    value
        .as_object()?
        .get("target_triple")?
        .as_str()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// CLOACINA-T-1081: the `declared_secrets` of a stored metadata document.
/// `None` when the text is not a JSON object. A document with no
/// `declared_secrets` key declares none.
pub(crate) fn declared_secrets_of_document(document_json: &str) -> Option<Vec<String>> {
    let value: serde_json::Value = serde_json::from_str(document_json).ok()?;
    let object = value.as_object()?;
    Some(
        object
            .get("declared_secrets")
            .and_then(|v| v.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// CLOACINA-T-1048: the `python_platforms` of a stored `metadata` JSON.
/// `None` (any platform) when the key is absent, null, empty or not readable.
pub(crate) fn python_platforms_of_metadata(metadata_json: &str) -> Option<Vec<String>> {
    let value: serde_json::Value = serde_json::from_str(metadata_json).ok()?;
    let list: Vec<String> = value
        .get("python_platforms")?
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if list.is_empty() { None } else { Some(list) }
}

/// CLOACINA-T-0908 (consumer): pick the provider rows that this host stages, from
/// all the rows of a package. For each `provider_name`, it prefers the row whose
/// `target_triple` is exactly `target_triple` (a per-arch native build). Else it
/// uses the primary row (`target_triple` NULL). It never returns rows of other
/// triples. It is a pure function, so the reconciler, the agent route and the
/// tests share one selection rule.
pub fn select_provider_rows_for_target(
    rows: Vec<crate::dal::unified::models::PackageProvider>,
    target_triple: &str,
) -> Vec<crate::dal::unified::models::PackageProvider> {
    let mut names: Vec<String> = Vec::new();
    for r in &rows {
        if !names.contains(&r.provider_name) {
            names.push(r.provider_name.clone());
        }
    }
    names
        .into_iter()
        .filter_map(|name| {
            rows.iter()
                .find(|r| {
                    r.provider_name == name && r.target_triple.as_deref() == Some(target_triple)
                })
                .or_else(|| {
                    rows.iter()
                        .find(|r| r.provider_name == name && r.target_triple.is_none())
                })
                .cloned()
        })
        .collect()
}

/// `true` when the backend takes row locks (`FOR UPDATE`, `FOR SHARE`):
/// PostgreSQL. SQLite runs one writer at a time and has no row locks.
pub(super) fn row_locks(dal: &DAL) -> bool {
    #[cfg(feature = "postgres")]
    {
        matches!(dal.backend(), crate::database::BackendType::Postgres)
    }
    #[cfg(not(feature = "postgres"))]
    {
        let _ = dal;
        false
    }
}

#[cfg(test)]
mod tests;
