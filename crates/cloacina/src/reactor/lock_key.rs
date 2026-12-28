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

//! The advisory lock key of the replica that owns a reactor
//! (CLOACINA-A-0012). A server with single trust uses these locks
//! (CLOACINA-A-0025). On a server with agents, the owner of a reactor is an
//! agent with an epoch (CLOACINA-A-0024).
//!
//! # Why this needs its own module and its own tests
//!
//! A replica claims a reactor with a Postgres **session-level advisory
//! lock**, as the fleet control loop does
//! (`cloacina_server_fleet::autoscaler::leader`). Advisory locks share one key
//! space for the **whole database**: a schema does NOT separate them.
//!
//! Cloacina isolates tenants by **schema within one database**
//! (`SET LOCAL search_path TO <tenant>`; see `database::admin`). So each DAL
//! table separates tenants with no more work, but advisory locks do not.
//! Assume that the lock key of a reactor comes from the graph name alone.
//! Then two tenants with a graph of the same name contend for one lock. One
//! of them never runs its reactor, and nothing reports it. No test with one
//! tenant can find this fault.
//!
//! So the key comes from this module, with its tests, not from code at the
//! lock call.
//!
//! `save_reactor_state` keys checkpoints by graph name alone, and it is safe
//! only BECAUSE the DAL separates schemas. That difference is the trap. The
//! nearby code that stores state looks like a model for a key of the name
//! alone, but it is not a model for locks.
//!
//! # Why not `DefaultHasher`
//!
//! `std::collections::hash_map::DefaultHasher`, and each hasher on
//! `RandomState`, has a random seed **per process**. Two replicas would
//! compute DIFFERENT keys for the same `(tenant, reactor)`. Then both get
//! "the lock" and both run the reactor. That is the split brain that this
//! lock must prevent, and it shows as a duplicate from time to time, not as
//! an error.
//!
//! So the hash is an FNV-1a of our own over a delimited encoding. It has
//! fixed constants and no seed. It gives the same key in each process,
//! release and architecture.

/// The high bit that separates the keys of reactor owners from the advisory
/// locks of other parts of the system. They all share one key space for the
/// database.
///
/// `cloacina_server_fleet::autoscaler::leader::FLEET_CONTROL_LOCK_KEY` is the small
/// positive integer `8_110_127`. This bit makes each reactor key negative. So
/// a reactor key is never equal to that key. It is also never equal to a
/// small key that a later part of the system chooses by hand.
const REACTOR_LOCK_KEY_SIGN_BIT: u64 = 1 << 63;

/// The FNV-1a 64-bit offset basis and prime, as constants. The module doc
/// says why a hasher with a seed is a fault.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Gives the advisory lock key of the owner of `reactor_name` in `tenant`.
///
/// `tenant` is the tenant scope, as the scheduler keys it. `None` is for a
/// reactor with no tenant or of the admin. `None` has its own key space,
/// apart from each named tenant (see the test
/// `none_tenant_is_distinct_from_named_tenant`).
///
/// The encoding puts the length before each field. So
/// `(tenant="a", reactor="bc")` and `(tenant="ab", reactor="c")` give
/// different keys. A separator between the fields is not sufficient, because
/// a tenant or reactor name can contain the separator.
pub(crate) fn reactor_lock_key(tenant: Option<&str>, reactor_name: &str) -> i64 {
    let mut buf = Vec::with_capacity(reactor_name.len() + 32);

    // Domain tag: keeps this hash space distinct from any other FNV use.
    buf.extend_from_slice(b"cloacina.reactor.ownership.v1\0");

    match tenant {
        // A named tenant is encoded with its length; `None` uses a marker that
        // no length-prefixed string can produce.
        Some(t) => {
            buf.push(1);
            buf.extend_from_slice(&(t.len() as u64).to_be_bytes());
            buf.extend_from_slice(t.as_bytes());
        }
        None => buf.push(0),
    }

    buf.extend_from_slice(&(reactor_name.len() as u64).to_be_bytes());
    buf.extend_from_slice(reactor_name.as_bytes());

    // Force the sign bit so reactor keys occupy the negative half of the i64
    // space, disjoint from hand-picked small positive keys like
    // FLEET_CONTROL_LOCK_KEY.
    (fnv1a(&buf) | REACTOR_LOCK_KEY_SIGN_BIT) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The purpose of the module: two tenants with a reactor of the same name
    /// must not contend for one lock.
    #[test]
    fn same_reactor_in_different_tenants_gets_different_keys() {
        let a = reactor_lock_key(Some("tenant_a"), "orders_reactor");
        let b = reactor_lock_key(Some("tenant_b"), "orders_reactor");
        assert_ne!(
            a, b,
            "same-named reactors in different tenants must not share a lock key"
        );
    }

    #[test]
    fn different_reactors_in_same_tenant_get_different_keys() {
        let a = reactor_lock_key(Some("tenant_a"), "orders_reactor");
        let b = reactor_lock_key(Some("tenant_a"), "billing_reactor");
        assert_ne!(a, b);
    }

    /// A stable key is necessary for correct operation. Replicas are separate
    /// processes, so a seed per process gives each replica its own key. Then
    /// each replica gets "the lock" at the same time. The test fixes these
    /// literals. So a change to the hash constants or the encoding fails here,
    /// and does not cause a split brain in production.
    #[test]
    fn keys_are_stable_across_processes() {
        assert_eq!(
            reactor_lock_key(Some("public"), "orders_reactor"),
            reactor_lock_key(Some("public"), "orders_reactor"),
        );
        // Pinned expectations — update ONLY with a deliberate migration plan,
        // since changing them means old and new replicas disagree about
        // ownership during a rolling deploy.
        assert_eq!(
            reactor_lock_key(Some("public"), "orders_reactor"),
            -798_654_939_832_276_275,
        );
        assert_eq!(
            reactor_lock_key(None, "orders_reactor"),
            -6_219_432_407_812_253_675,
        );
    }

    /// `None` (no tenant, or the admin) has its own key space. Assume that it
    /// has the key of a tenant named "" or "public". Then a reactor of the
    /// admin and a reactor of that tenant contend for one lock.
    #[test]
    fn none_tenant_is_distinct_from_named_tenant() {
        let none_key = reactor_lock_key(None, "r");
        assert_ne!(none_key, reactor_lock_key(Some(""), "r"));
        assert_ne!(none_key, reactor_lock_key(Some("public"), "r"));
    }

    /// The length before each field is necessary. Without it, ("a","bc") and
    /// ("ab","c") hash the same bytes. Then two unrelated reactors share one
    /// owner, and nothing reports it.
    #[test]
    fn field_boundaries_cannot_be_forged() {
        assert_ne!(
            reactor_lock_key(Some("a"), "bc"),
            reactor_lock_key(Some("ab"), "c"),
        );
        // A name containing the kind of separator a naive encoding would use.
        assert_ne!(
            reactor_lock_key(Some("a:b"), "c"),
            reactor_lock_key(Some("a"), "b:c"),
        );
    }

    /// A reactor key must never be equal to a key that another part of the
    /// system chooses by hand. FLEET_CONTROL_LOCK_KEY (8_110_127) is small and
    /// positive. Each reactor key is negative.
    #[test]
    fn reactor_keys_never_collide_with_handpicked_subsystem_keys() {
        const FLEET_CONTROL_LOCK_KEY: i64 = 8_110_127;
        for name in ["a", "orders_reactor", "", "x".repeat(500).as_str()] {
            for tenant in [None, Some("public"), Some("tenant_a")] {
                let key = reactor_lock_key(tenant, name);
                assert!(
                    key < 0,
                    "reactor key must be negative to stay disjoint from small positive subsystem keys, got {key}"
                );
                assert_ne!(key, FLEET_CONTROL_LOCK_KEY);
            }
        }
    }

    /// A quick check of the spread of keys over a realistic set of names. It
    /// does not prove that no two keys are equal. At this scale, the 64-bit
    /// birthday bound makes that chance very small. But the check finds an
    /// encoding fault that gives one key to many inputs.
    #[test]
    fn no_collisions_across_a_realistic_population() {
        let mut keys = std::collections::HashSet::new();
        for t in 0..200 {
            for r in 0..50 {
                let tenant = format!("tenant_{t}");
                let reactor = format!("reactor_{r}");
                assert!(
                    keys.insert(reactor_lock_key(Some(&tenant), &reactor)),
                    "collision at tenant_{t}/reactor_{r}"
                );
            }
        }
        assert_eq!(keys.len(), 200 * 50);
    }
}
