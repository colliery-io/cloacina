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

//! The identity that the Docker actuator writes on its containers, and the keys
//! that show the owner of an older one (CLOACINA-T-1761).

use super::*;
use crate::actuator::deployment::deployment_identity;
use crate::actuator::docker::{DalKeyMinter, KeyMinter};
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
