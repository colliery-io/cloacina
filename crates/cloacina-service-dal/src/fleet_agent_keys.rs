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

//! The one-time secret keys of the fleet agents (CLOACINA-T-1172).
//!
//! An agent posts the public halves of one-time X25519 keypairs; the server
//! wraps a dispatch's secrets to one of them (CLOACINA-T-0861). The keys are in
//! one table, so every server replica uses the same pool of an agent.
//!
//! [`take`](FleetAgentKeyDAL::take) hands a key out once: it picks the
//! agent's oldest key and deletes that row by its key. Only the caller whose
//! delete removed the row gets the key; a caller that lost the row to
//! another replica picks again. A key is never handed out twice.
//!
//! The fleet runs on Postgres only (CLOACINA-A-0006); the SQLite arms exist
//! for schema parity and tests.

use super::DAL;
use cloacina::database::WriteTransaction;
use cloacina::database::schema::unified::fleet_agent_keys;
use cloacina::database::universal_types::UniversalTimestamp;
use cloacina::error::ValidationError;
use cloacina_fleet_protocol::EphemeralKeyEntry;
use diesel::prelude::*;

/// How many times [`FleetAgentKeyDAL::take`] picks again after another
/// replica took the key it picked. After that it answers `None`, and the
/// dispatch waits and tries again.
const TAKE_TRIES: usize = 8;

/// Data access layer for the agents' one-time public keys.
#[derive(Clone)]
pub struct FleetAgentKeyDAL<'a> {
    dal: &'a DAL,
}

/// Inserts the keys that an agent posted. It skips a key id that the agent
/// has already. Returns how many keys it added.
macro_rules! insert_keys {
    ($conn:ident, $agent:expr, $keys:expr) => {{
        let mut added = 0usize;
        for key in $keys {
            added += diesel::insert_into(fleet_agent_keys::table)
                .values((
                    fleet_agent_keys::agent_id.eq($agent),
                    fleet_agent_keys::key_id.eq(&key.key_id),
                    fleet_agent_keys::public_key_b64.eq(&key.public_key_b64),
                    fleet_agent_keys::added_at.eq(UniversalTimestamp::now()),
                ))
                .on_conflict_do_nothing()
                .execute($conn)?;
        }
        added
    }};
}

impl<'a> FleetAgentKeyDAL<'a> {
    pub fn new(dal: &'a DAL) -> Self {
        Self { dal }
    }

    /// Sets the pool of an agent to `keys` (at register). It deletes the old
    /// keys in the same transaction. Returns how many keys it added: the size
    /// of the new pool.
    pub async fn replace(
        &self,
        agent_id: &str,
        keys: Vec<EphemeralKeyEntry>,
    ) -> Result<usize, ValidationError> {
        let agent = agent_id.to_string();
        let added: usize = cloacina::interact_on_backend!(self.dal, |conn| {
            conn.write_transaction::<usize, diesel::result::Error, _>(|conn| {
                diesel::delete(
                    fleet_agent_keys::table.filter(fleet_agent_keys::agent_id.eq(&agent)),
                )
                .execute(conn)?;
                Ok(insert_keys!(conn, &agent, &keys))
            })
        })?;
        Ok(added)
    }

    /// Adds keys to the pool of an agent (a top-up). It skips a key id that
    /// the pool has already, so a repeated top-up adds nothing. Returns how
    /// many keys it added.
    pub async fn add(
        &self,
        agent_id: &str,
        keys: Vec<EphemeralKeyEntry>,
    ) -> Result<usize, ValidationError> {
        let agent = agent_id.to_string();
        let added: usize = cloacina::interact_on_backend!(self.dal, |conn| {
            Ok::<usize, diesel::result::Error>(insert_keys!(conn, &agent, &keys))
        })?;
        Ok(added)
    }

    /// Takes one key of the agent, the oldest first, and removes it from the
    /// pool. `None`: the pool is empty (or other replicas took each key this
    /// call picked, `TAKE_TRIES` times).
    pub async fn take(&self, agent_id: &str) -> Result<Option<EphemeralKeyEntry>, ValidationError> {
        let agent = agent_id.to_string();
        let taken: Option<(String, String)> = cloacina::interact_on_backend!(self.dal, |conn| {
            let mut taken = None;
            for _ in 0..TAKE_TRIES {
                let picked: Option<(String, String)> = fleet_agent_keys::table
                    .filter(fleet_agent_keys::agent_id.eq(&agent))
                    .order((
                        fleet_agent_keys::added_at.asc(),
                        fleet_agent_keys::key_id.asc(),
                    ))
                    .select((fleet_agent_keys::key_id, fleet_agent_keys::public_key_b64))
                    .first(conn)
                    .optional()?;
                let Some((key_id, public_key_b64)) = picked else {
                    break;
                };
                // The one delete that decides who has the key.
                let removed = diesel::delete(
                    fleet_agent_keys::table
                        .filter(fleet_agent_keys::agent_id.eq(&agent))
                        .filter(fleet_agent_keys::key_id.eq(&key_id)),
                )
                .execute(conn)?;
                if removed == 1 {
                    taken = Some((key_id, public_key_b64));
                    break;
                }
            }
            Ok::<_, diesel::result::Error>(taken)
        })?;
        Ok(taken.map(|(key_id, public_key_b64)| EphemeralKeyEntry {
            key_id,
            public_key_b64,
        }))
    }

    /// How many keys the pool of the agent holds.
    pub async fn count(&self, agent_id: &str) -> Result<usize, ValidationError> {
        let agent = agent_id.to_string();
        let n: i64 = cloacina::interact_on_backend!(self.dal, |conn| {
            fleet_agent_keys::table
                .filter(fleet_agent_keys::agent_id.eq(&agent))
                .count()
                .get_result(conn)
        })?;
        Ok(usize::try_from(n).unwrap_or(0))
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use crate::FleetAgentRegistration;
    use crate::ServiceDal;
    use cloacina::database::Database;
    use cloacina::security::ownership::Principal;
    use std::time::Duration;

    #[cfg(feature = "sqlite")]
    fn shared_url() -> String {
        format!(
            "file:fleet_agent_keys_test_{}?mode=memory&cache=shared",
            uuid::Uuid::new_v4()
        )
    }

    #[cfg(feature = "sqlite")]
    async fn dal_for(url: &str) -> DAL {
        let db = Database::new(url, "", 5);
        db.run_migrations()
            .await
            .expect("migrations should succeed");
        DAL::new(db)
    }

    #[cfg(feature = "sqlite")]
    async fn registered(dal: &DAL, agent_id: &str) {
        dal.fleet_agents()
            .register(
                FleetAgentRegistration {
                    agent_id: agent_id.to_string(),
                    target_triple: "aarch64-apple-darwin".to_string(),
                    capabilities: vec![],
                    max_concurrency: 1,
                    cpu_millis: None,
                    memory_bytes: None,
                    agent_version: None,
                    protocol_version: None,
                    plugin_interface_version: None,
                },
                &Principal {
                    key_id: uuid::Uuid::new_v4(),
                    tenant_id: Some("t1".to_string()),
                    is_admin: false,
                },
            )
            .await
            .unwrap()
            .unwrap();
    }

    #[cfg(feature = "sqlite")]
    fn keys(ids: &[&str]) -> Vec<EphemeralKeyEntry> {
        ids.iter()
            .map(|id| EphemeralKeyEntry {
                key_id: id.to_string(),
                public_key_b64: format!("pk-{id}"),
            })
            .collect()
    }

    /// Two DAL handles on one database stand for two server replicas. One
    /// handle adds a key, and the other handle takes it, once.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn a_key_added_through_one_replica_is_taken_once_through_another() {
        let url = shared_url();
        let replica_a = dal_for(&url).await;
        let replica_b = DAL::new(Database::new(&url, "", 5));
        registered(&replica_a, "a1").await;

        assert_eq!(
            replica_a
                .fleet_agent_keys()
                .replace("a1", keys(&["k1", "k2"]))
                .await
                .unwrap(),
            2
        );
        assert_eq!(replica_b.fleet_agent_keys().count("a1").await.unwrap(), 2);

        let first = replica_b.fleet_agent_keys().take("a1").await.unwrap();
        let second = replica_a.fleet_agent_keys().take("a1").await.unwrap();
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_ne!(first.key_id, second.key_id, "each take gets another key");
        assert_eq!(first.public_key_b64, format!("pk-{}", first.key_id));
        assert!(
            replica_b
                .fleet_agent_keys()
                .take("a1")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(replica_a.fleet_agent_keys().count("a1").await.unwrap(), 0);
    }

    /// A top-up sent again adds nothing; `replace` drops the old keys.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn add_skips_a_key_it_has_and_replace_drops_the_old_keys() {
        let dal = dal_for(&shared_url()).await;
        registered(&dal, "a1").await;
        let pool = dal.fleet_agent_keys();
        assert_eq!(pool.add("a1", keys(&["k1", "k2"])).await.unwrap(), 2);
        assert_eq!(pool.add("a1", keys(&["k2", "k3"])).await.unwrap(), 1);
        assert_eq!(pool.count("a1").await.unwrap(), 3);

        assert_eq!(pool.replace("a1", keys(&["n1"])).await.unwrap(), 1);
        assert_eq!(pool.count("a1").await.unwrap(), 1);
        assert_eq!(pool.take("a1").await.unwrap().unwrap().key_id, "n1");
        // Another agent's pool is its own.
        assert!(pool.take("other").await.unwrap().is_none());
    }

    /// The keys of an agent go with its roster row: a delete and the
    /// liveness sweep remove them.
    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn the_keys_of_an_agent_go_with_its_row() {
        let dal = dal_for(&shared_url()).await;
        registered(&dal, "gone").await;
        registered(&dal, "swept").await;
        dal.fleet_agent_keys()
            .add("gone", keys(&["k1"]))
            .await
            .unwrap();
        dal.fleet_agent_keys()
            .add("swept", keys(&["k2"]))
            .await
            .unwrap();

        dal.fleet_agents().delete("gone").await.unwrap();
        assert_eq!(dal.fleet_agent_keys().count("gone").await.unwrap(), 0);

        tokio::time::sleep(Duration::from_millis(10)).await;
        assert_eq!(
            dal.fleet_agents()
                .sweep_dead(Duration::ZERO)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(dal.fleet_agent_keys().count("swept").await.unwrap(), 0);
    }
}
