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

//! The identity that an actuator writes on its containers or namespaces, and what
//! shows the owner of an older one (CLOACINA-T-1761, CLOACINA-T-1769).

use super::*;
use crate::actuator::deployment::deployment_identity;
use crate::actuator::docker::{DalKeyMinter, KeyMinter};
use crate::actuator::namespaces::{DalRecords, OwnRecords};
use diesel::connection::SimpleConnection;
use diesel::pg::PgConnection;
use diesel::prelude::*;

/// Two replicas of one database get one identity. A different database of the
/// same PostgreSQL server gets a different one. The user is no superuser.
#[tokio::test]
#[serial]
async fn each_database_has_an_identity_that_its_replicas_share() {
    let cleanup = Cleanup::new();
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..12];
    let user = format!("t1761_user_{suffix}");
    let database = format!("t1761_db_{suffix}");
    cleanup.role(&user);
    let mut root = PgConnection::establish(TEST_DB_URL).expect("connect");
    root.batch_execute(&format!(
        "CREATE ROLE {user} LOGIN NOSUPERUSER PASSWORD 'scratch-t1761'"
    ))
    .expect("make the user");
    root.batch_execute(&format!("CREATE DATABASE {database} OWNER {user}"))
        .expect("make the database");
    let (base, _) = TEST_DB_URL.rsplit_once('/').expect("a database in the url");
    let url = cloacina::database::connection::inject_credentials(
        &format!("{base}/{database}"),
        &user,
        "scratch-t1761",
    )
    .expect("url");

    let mut found = Vec::new();
    for url in [url.as_str(), url.as_str(), TEST_DB_URL] {
        let db = cloacina::Database::new(url, "cloacina", 1);
        found.push(deployment_identity(&db).await);
        db.close();
    }
    let _ = root.batch_execute(&format!("DROP DATABASE IF EXISTS {database} WITH (FORCE)"));

    let found: Vec<String> = found.into_iter().map(|i| i.expect("identity")).collect();
    assert_eq!(found[0], found[1]);
    assert_ne!(found[0], found[2]);
    // It is a label value and a part of the name of a volume.
    let (cluster, oid) = found[0].split_once('-').expect("two parts");
    assert!(
        cluster.parse::<u64>().is_ok() && oid.parse::<u32>().is_ok(),
        "{found:?}"
    );
}

/// The database knows its key for that tenant only, also after the revoke.
#[tokio::test]
#[serial]
async fn a_revoked_agent_key_still_shows_its_deployment() {
    let db = cloacina::Database::new(TEST_DB_URL, "cloacina", 1);
    let minter = DalKeyMinter::new(db.clone());
    let key = minter.mint("t1761").await.expect("mint").id;
    assert!(minter.has_key("t1761", &key).await.unwrap());
    minter.revoke(&key).await.expect("revoke");
    assert!(minter.has_key("t1761", &key).await.unwrap());
    assert!(!minter.has_key("other", &key).await.unwrap());
    let unknown = uuid::Uuid::new_v4().to_string();
    assert!(!minter.has_key("t1761", &unknown).await.unwrap());
    db.close();
}

/// The records find a package in the schema of its tenant only. A tenant with
/// no schema has no package, and the read of it is no error.
#[tokio::test]
#[serial]
async fn the_records_know_the_packages_of_each_tenant() {
    let cleanup = Cleanup::new();
    let tenant = format!("t1769_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    cleanup.tenant(&tenant);
    let (of_tenant, of_public) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let mut root = PgConnection::establish(TEST_DB_URL).expect("connect");
    root.batch_execute(&format!(
        "CREATE SCHEMA {tenant};
         CREATE TABLE {tenant}.workflow_packages (id UUID PRIMARY KEY);
         INSERT INTO {tenant}.workflow_packages (id) VALUES ('{of_tenant}');
         INSERT INTO public.workflow_registry (id, data) VALUES ('{of_public}', '');
         INSERT INTO public.workflow_packages
             (id, registry_id, package_name, version, metadata, storage_type, build_status,
              superseded)
           VALUES ('{of_public}', '{of_public}', '{tenant}', '1', '{{}}', 'database', 'success',
                   true);"
    ))
    .expect("make the packages");

    let db = cloacina::Database::new(TEST_DB_URL, "cloacina", 1);
    let records = DalRecords::new(db.clone());
    let mut found = Vec::new();
    for (owner, id) in [
        (tenant.as_str(), of_tenant),
        ("public", of_public),
        (tenant.as_str(), of_public),
        ("public", of_tenant),
        ("t1769_no_such_tenant", of_tenant),
    ] {
        found.push(records.has_package(owner, id).await);
    }
    db.close();
    root.batch_execute(&format!(
        "DELETE FROM public.workflow_packages WHERE id = '{of_public}';
         DELETE FROM public.workflow_registry WHERE id = '{of_public}';"
    ))
    .expect("remove the package");

    let found: Vec<bool> = found.into_iter().map(|f| f.expect("read")).collect();
    assert_eq!(found, [true, true, false, false, false]);
}
