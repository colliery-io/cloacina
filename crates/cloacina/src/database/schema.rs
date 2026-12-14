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

//! Diesel table definitions of the database. `unified` uses the custom SQL
//! types that work with both backends; `postgres` and `sqlite` give the
//! native typing of one backend, behind its feature.

// Schema selection based on backend feature flags

// ======================================================================// Unified Schema using Custom SQL Types
// ======================================================================// This schema uses custom SQL types (DbUuid, DbTimestamp, DbBool) that work
// with both PostgreSQL and SQLite backends. Use this for new code.

mod unified_schema {
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        contexts (id) {
            id -> DbUuid,
            value -> Text,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        workflow_executions (id) {
            id -> DbUuid,
            workflow_name -> Text,
            workflow_version -> Text,
            status -> Text,
            context_id -> Nullable<DbUuid>,
            started_at -> DbTimestamp,
            completed_at -> Nullable<DbTimestamp>,
            error_details -> Nullable<Text>,
            recovery_attempts -> Integer,
            last_recovery_at -> Nullable<DbTimestamp>,
            paused_at -> Nullable<DbTimestamp>,
            pause_reason -> Nullable<Text>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
            trigger_origin -> Nullable<Text>,
            priority_asked -> Nullable<Integer>,
            priority -> Integer,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        task_executions (id) {
            id -> DbUuid,
            workflow_execution_id -> DbUuid,
            task_name -> Text,
            status -> Text,
            started_at -> Nullable<DbTimestamp>,
            completed_at -> Nullable<DbTimestamp>,
            attempt -> Integer,
            max_attempts -> Integer,
            error_details -> Nullable<Text>,
            trigger_rules -> Text,
            task_configuration -> Text,
            retry_at -> Nullable<DbTimestamp>,
            last_error -> Nullable<Text>,
            recovery_attempts -> Integer,
            last_recovery_at -> Nullable<DbTimestamp>,
            sub_status -> Nullable<Text>,
            claimed_by -> Nullable<DbUuid>,
            heartbeat_at -> Nullable<DbTimestamp>,
            waiting_since -> Nullable<DbTimestamp>,
            artifact_fetch_wait_since -> Nullable<DbTimestamp>,
            pool -> Nullable<Text>,
            cpu_request_millis -> Nullable<BigInt>,
            memory_request_bytes -> Nullable<BigInt>,
            fleet_agent_id -> Nullable<Text>,
            fleet_dispatch_id -> Nullable<Text>,
            fleet_packet_row_id -> Nullable<BigInt>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
            workflow_priority -> Integer,
            task_priority -> Integer,
            fleet_dispatch_claimed_by -> Nullable<DbUuid>,
            task_priority_asked -> Nullable<Integer>,
            wait_reason -> Nullable<Text>,
            wait_message -> Nullable<Text>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        recovery_events (id) {
            id -> DbUuid,
            workflow_execution_id -> DbUuid,
            task_execution_id -> Nullable<DbUuid>,
            recovery_type -> Text,
            recovered_at -> DbTimestamp,
            details -> Nullable<Text>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Execution events table for complete audit trail of task/workflow state transitions.
        /// Append-only: events are never updated after creation.
        execution_events (sequence_num) {
            id -> DbUuid,
            workflow_execution_id -> DbUuid,
            task_execution_id -> Nullable<DbUuid>,
            event_type -> Text,
            event_data -> Nullable<Text>,
            worker_id -> Nullable<Text>,
            created_at -> DbTimestamp,
            sequence_num -> BigInt,
            // CLOACINA-T-0583 correlation columns. All nullable: pre-migration
            // rows have no context (no backfill), and the daemon path emits
            // events without any of these.
            request_id -> Nullable<DbUuid>,
            runner_id -> Nullable<DbUuid>,
            tenant_id -> Nullable<Text>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Delivery outbox — durable, ack-tracked, recipient-addressed push
        /// delivery for the interservice communication substrate (CLOACINA-D-0012).
        /// Postgres-only at runtime; present here for unified-schema parity.
        delivery_outbox (id) {
            id -> BigInt,
            recipient -> Text,
            kind -> Text,
            tenant_id -> Nullable<Text>,
            payload -> DbBinary,
            delivery_state -> Text,
            delivery_attempts -> Integer,
            created_at -> DbTimestamp,
            delivered_at -> Nullable<DbTimestamp>,
            acked_at -> Nullable<DbTimestamp>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Single-use WebSocket auth tickets (CLOACINA-T-0916). DB-backed so a
        /// ticket minted on one server replica redeems on any other (no
        /// session affinity). Redemption is an atomic compare-and-set on
        /// `redeemed_at IS NULL`.
        ws_tickets (ticket) {
            ticket -> Text,
            key_id -> DbUuid,
            key_name -> Text,
            permissions -> Text,
            tenant_id -> Nullable<Text>,
            is_admin -> DbBool,
            created_at -> DbTimestamp,
            expires_at -> DbTimestamp,
            redeemed_at -> Nullable<DbTimestamp>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Failed-login counters for the local-login brute-force throttle
        /// (CLOACINA-T-0923, COLLIERY-I-0117 OQ-13). DB-backed so a lockout decided on one
        /// server replica is enforced by every replica and an attacker cannot
        /// evade it by spraying attempts across the load balancer.
        ///
        /// `throttle_key` is opaque and dual-scoped: `u:<tenant-or-_>/<username>`
        /// rows catch an attacker rotating source IPs, `ip:<source>` rows catch
        /// one host spraying many usernames. `locked_until` is NULL until the
        /// scope's threshold is crossed.
        login_throttle (throttle_key) {
            throttle_key -> Text,
            scope -> Text,
            failure_count -> Integer,
            first_failure_at -> DbTimestamp,
            last_failure_at -> DbTimestamp,
            locked_until -> Nullable<DbTimestamp>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Where to reach the replica that owns a reactor (CLOACINA-T-0851 /
        /// ADR CLOACINA-A-0012 Amendment 3).
        ///
        /// **A ROUTING HINT, NOT A SOURCE OF TRUTH FOR OWNERSHIP.** Ownership is
        /// decided solely by the advisory lock in
        /// `computation_graph::reactor_lock_key`; that lock proves who owns a
        /// reactor but yields no address. This table supplies only the address.
        ///
        /// A stale row must cost at most a wasted redirect — the request lands
        /// on a replica that no longer owns the reactor and is redirected again
        /// or falls back to the delivery outbox. Reading a row here as proof of
        /// ownership is a bug: it is a second, weaker answer to a question the
        /// lock already answers, and the two disagree during a takeover.
        reactor_owner_addresses (reactor_name) {
            tenant_id -> Nullable<Text>,
            reactor_name -> Text,
            address -> Text,
            claimed_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Fleet result inbox (CLOACINA-T-1015): an agent report that reached
        /// a server replica with no wait for it, kept until the replica that
        /// waits takes it. `task_execution_id` is the key of the wait (a task
        /// execution id or a poll id). A row nobody takes is deleted
        /// by age and changes no state.
        fleet_result_inbox (id) {
            id -> DbUuid,
            task_execution_id -> DbUuid,
            dispatch_id -> Nullable<Text>,
            payload -> DbBinary,
            created_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Audit record (CLOACINA-T-1024): who did what, when, in which
        /// tenant. Lives in the admin schema with a tenant column. `detail`
        /// is a small JSON object; it never holds a secret or a payload.
        audit_events (id) {
            id -> BigInt,
            created_at -> DbTimestamp,
            tenant_id -> Nullable<Text>,
            actor_key_id -> Text,
            actor_key_name -> Text,
            actor_identity -> Nullable<Text>,
            action -> Text,
            target_kind -> Text,
            target -> Nullable<Text>,
            outcome -> Text,
            detail -> Text,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Execution-agent fleet roster (CLOACINA-T-0916). DB-backed so
        /// register/heartbeat state, same-tenant selection, capacity views and
        /// dead-agent reclaim are correct across server replicas. Reads are
        /// heartbeat-recency-filtered; `capabilities` is a JSON string array.
        fleet_agents (agent_id) {
            agent_id -> Text,
            tenant_id -> Nullable<Text>,
            target_triple -> Text,
            capabilities -> Text,
            max_concurrency -> Integer,
            in_flight -> Integer,
            available_capacity -> Integer,
            registered_at -> DbTimestamp,
            last_heartbeat_at -> DbTimestamp,
            /// The API key that registered the agent (CLOACINA-T-1051).
            /// NULL on a row from before the column.
            owner_key_id -> Nullable<DbUuid>,
            cpu_millis -> Nullable<BigInt>,
            memory_bytes -> Nullable<BigInt>,
            /// CLOACINA-T-1086: what the agent reported at register.
            agent_version -> Nullable<Text>,
            protocol_version -> Nullable<Integer>,
            plugin_interface_version -> Nullable<Integer>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// The one-time public secret keys of the fleet agents
        /// (CLOACINA-T-1172): one pool per agent, shared by every server
        /// replica. A dispatch takes a key by deleting its row.
        fleet_agent_keys (agent_id, key_id) {
            agent_id -> Text,
            key_id -> Text,
            public_key_b64 -> Text,
            added_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// The owner of each reactor that runs on an agent (CLOACINA-T-1317,
        /// CLOACINA-A-0024): the agent and an epoch. `tenant_id` is `''` for
        /// no tenant. `spec` is the JSON of a `ReactorSpec`.
        reactor_assignments (tenant_id, reactor_name) {
            tenant_id -> Text,
            reactor_name -> Text,
            spec -> Text,
            agent_id -> Nullable<Text>,
            epoch -> BigInt,
            start_push_id -> Nullable<BigInt>,
            needs_placement -> Integer,
            status -> Nullable<Text>,
            status_at -> Nullable<DbTimestamp>,
            assigned_at -> Nullable<DbTimestamp>,
            updated_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// The last stored checkpoint of each reactor that runs on an agent
        /// (CLOACINA-T-1379): a tenant table. `epoch` is the epoch of the
        /// owner that wrote the row or that started from it.
        reactor_checkpoints (tenant_id, reactor_name) {
            tenant_id -> Text,
            reactor_name -> Text,
            epoch -> BigInt,
            version -> Nullable<BigInt>,
            state -> Nullable<DbBinary>,
            stored_at -> Nullable<DbTimestamp>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// Agent pools (CLOACINA-T-1021). One row per (tenant, pool) that has
        /// settings; `settings` is a JSON object. The pool `default` needs
        /// no row.
        agent_pools (tenant_id, pool) {
            tenant_id -> Text,
            pool -> Text,
            settings -> Text,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        task_execution_metadata (id) {
            id -> DbUuid,
            task_execution_id -> DbUuid,
            workflow_execution_id -> DbUuid,
            task_name -> Text,
            context_id -> Nullable<DbUuid>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
            context_size_bytes -> Nullable<BigInt>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        workflow_registry (id) {
            id -> DbUuid,
            created_at -> DbTimestamp,
            data -> DbBinary,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        workflow_packages (id) {
            id -> DbUuid,
            registry_id -> DbUuid,
            package_name -> Text,
            version -> Text,
            description -> Nullable<Text>,
            author -> Nullable<Text>,
            metadata -> Text,
            storage_type -> Text,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
            tenant_id -> Nullable<Text>,
            content_hash -> Text,
            superseded -> DbBool,
            compiled_data -> Nullable<DbBinary>,
            build_status -> Text,
            build_error -> Nullable<Text>,
            build_claimed_at -> Nullable<DbTimestamp>,
            compiled_at -> Nullable<DbTimestamp>,
            paused -> DbBool,
            paused_at -> Nullable<DbTimestamp>,
            // CLOACINA-T-1074: the full metadata document a describe child
            // of the compiler wrote, its format version, and why the last
            // describe failed.
            metadata_document -> Nullable<Text>,
            metadata_document_version -> Nullable<Integer>,
            describe_error -> Nullable<Text>,
            // CLOACINA-T-1086: the plugin interface version of a Rust build.
            plugin_interface_version -> Nullable<Integer>,
            // CLOACINA-T-1085: the interface version the row was checked for,
            // and why it needs a new publish.
            interface_checked_for -> Nullable<Integer>,
            needs_new_build -> Nullable<Text>,
            // CLOACINA-T-1485: `[metadata.build]` of the package, as JSON.
            build_limits -> Nullable<Text>,
            // CLOACINA-T-1499: the failed fetches of a maintenance build for
            // the package, and when the next fetch may try.
            fetch_failures -> Integer,
            fetch_retry_at -> Nullable<DbTimestamp>,
        }
    }

    // CLOACINA-T-0780: per-target compiled artifacts (multi-arch). workflow_packages
    // holds the primary (host-arch) build; this holds extra cdylibs, one per
    // target_triple, so dispatch can hand each agent the matching arch.
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBinary};

        package_artifacts (id) {
            id -> DbUuid,
            package_name -> Text,
            version -> Text,
            tenant_id -> Nullable<Text>,
            target_triple -> Text,
            content_hash -> Text,
            compiled_data -> DbBinary,
            created_at -> DbTimestamp,
        }
    }

    // CLOACINA-T-1100: the error of each failed attempt of a task.
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp};

        task_attempt_errors (id) {
            id -> DbUuid,
            task_execution_id -> DbUuid,
            workflow_execution_id -> DbUuid,
            attempt -> Integer,
            message -> Text,
            details -> Nullable<Text>,
            failed_at -> DbTimestamp,
        }
    }

    // CLOACINA-T-1091: the end of the output of each attempt of a task.
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool};

        task_attempt_outputs (id) {
            id -> DbUuid,
            task_execution_id -> DbUuid,
            workflow_execution_id -> DbUuid,
            attempt -> Integer,
            output -> Text,
            total_bytes -> BigInt,
            cut -> DbBool,
            recorded_at -> DbTimestamp,
        }
    }

    // CLOACINA-T-1018: the package version an execution runs on. Written at the
    // first dispatch of a task of the execution, read at each later one.
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp};

        workflow_execution_package_pins (workflow_execution_id, package_name) {
            workflow_execution_id -> DbUuid,
            package_name -> Text,
            package_id -> DbUuid,
            version -> Text,
            created_at -> DbTimestamp,
        }
    }

    // CLOACINA-T-0836: bundled constructor providers for hermetic packaged
    // workflows. One row per (consumer package, provider): the provider's packed
    // `.cloacina` archive (arch-neutral WASM), unpacked by the reconciler into a
    // `providers/` tree that `constructor!` nodes resolve against at load.
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBinary};

        package_providers (id) {
            id -> DbUuid,
            package_name -> Text,
            version -> Text,
            tenant_id -> Nullable<Text>,
            provider_name -> Text,
            provider_version -> Text,
            content_hash -> Text,
            provider_data -> DbBinary,
            created_at -> DbTimestamp,
            // CLOACINA-T-0908: NULL = the primary build; per-arch NATIVE builds
            // carry their triple. `runtime` ('wasm'|'native') drives the
            // per-target missing-arch scan without unpacking archives.
            target_triple -> Nullable<Text>,
            runtime -> Text,
        }
    }

    // ==================================================================    // Unified Schedule Tables
    // ==================================================================
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        schedules (id) {
            id -> DbUuid,
            schedule_type -> Text,
            workflow_name -> Text,
            enabled -> DbBool,
            cron_expression -> Nullable<Text>,
            timezone -> Nullable<Text>,
            catchup_policy -> Nullable<Text>,
            start_date -> Nullable<DbTimestamp>,
            end_date -> Nullable<DbTimestamp>,
            trigger_name -> Nullable<Text>,
            poll_interval_ms -> Nullable<Integer>,
            allow_concurrent -> Nullable<DbBool>,
            next_run_at -> Nullable<DbTimestamp>,
            last_run_at -> Nullable<DbTimestamp>,
            last_poll_at -> Nullable<DbTimestamp>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
            paused -> DbBool,
            paused_at -> Nullable<DbTimestamp>,
            params -> Nullable<Text>,
            instance_name -> Nullable<Text>,
            max_active_runs -> Nullable<Integer>,
            backfill -> Nullable<Text>,
            last_poll_error -> Nullable<Text>,
            trigger_cursor -> Nullable<Text>,
        }
    }

    // CLOACINA-T-1123: who set the priority of a package or a schedule, and
    // the priority its last run was given. `updated_at` is in the table and
    // set by its default; the code does not read it.
    diesel::table! {
        use diesel::sql_types::*;

        priority_grants (kind, target) {
            kind -> Text,
            target -> Text,
            set_by -> Text,
            set_by_role -> Text,
            asked -> Nullable<Integer>,
            last_given -> Nullable<Integer>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        schedule_executions (id) {
            id -> DbUuid,
            schedule_id -> DbUuid,
            workflow_execution_id -> Nullable<DbUuid>,
            scheduled_time -> Nullable<DbTimestamp>,
            claimed_at -> Nullable<DbTimestamp>,
            context_hash -> Nullable<Text>,
            started_at -> DbTimestamp,
            completed_at -> Nullable<DbTimestamp>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
            /// CLOACINA-T-0926 — durable cron-recovery accounting. `recovery_attempts`
            /// is the per-handoff attempt cap (was an in-process HashMap, so it
            /// reset on every restart); `recovery_claimed_by` / `recovery_heartbeat_at`
            /// are the CAS claim that makes exactly one recovery service own a
            /// given lost handoff.
            recovery_attempts -> Integer,
            recovery_claimed_by -> Nullable<DbUuid>,
            recovery_heartbeat_at -> Nullable<DbTimestamp>,
        }
    }

    // ==================================================================    // Package Signing Tables
    // ==================================================================
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        signing_keys (id) {
            id -> DbUuid,
            org_id -> DbUuid,
            key_name -> Text,
            encrypted_private_key -> DbBinary,
            public_key -> DbBinary,
            key_fingerprint -> Text,
            created_at -> DbTimestamp,
            revoked_at -> Nullable<DbTimestamp>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        trusted_keys (id) {
            id -> DbUuid,
            org_id -> DbUuid,
            key_fingerprint -> Text,
            public_key -> DbBinary,
            key_name -> Nullable<Text>,
            trusted_at -> DbTimestamp,
            revoked_at -> Nullable<DbTimestamp>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        key_trust_acls (id) {
            id -> DbUuid,
            parent_org_id -> DbUuid,
            child_org_id -> DbUuid,
            granted_at -> DbTimestamp,
            revoked_at -> Nullable<DbTimestamp>,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        package_signatures (id) {
            id -> DbUuid,
            package_hash -> Text,
            key_fingerprint -> Text,
            signature -> DbBinary,
            signed_at -> DbTimestamp,
            org_id -> Nullable<DbUuid>,
        }
    }

    // ==================================================================    // Secrets Tables (COLLIERY-I-0132 / CLOACINA-T-0857)
    // ==================================================================
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        tenant_data_keys (id) {
            id -> DbUuid,
            org_id -> DbUuid,
            wrapped_dek -> DbBinary,
            created_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        secrets (id) {
            id -> DbUuid,
            org_id -> DbUuid,
            name -> Text,
            field_names -> Text,
            encrypted_fields -> DbBinary,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    // ==================================================================    // Computation Graph State Tables
    // ==================================================================
    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        accumulator_checkpoints (id) {
            id -> DbUuid,
            graph_name -> Text,
            accumulator_name -> Text,
            checkpoint_data -> DbBinary,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        accumulator_boundaries (id) {
            id -> DbUuid,
            graph_name -> Text,
            accumulator_name -> Text,
            boundary_data -> DbBinary,
            sequence_number -> BigInt,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        reactor_state (id) {
            id -> DbUuid,
            graph_name -> Text,
            cache_data -> DbBinary,
            dirty_flags -> DbBinary,
            sequential_queue -> Nullable<DbBinary>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        state_accumulator_buffers (id) {
            id -> DbUuid,
            graph_name -> Text,
            accumulator_name -> Text,
            buffer_data -> DbBinary,
            capacity -> Integer,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
        }
    }

    diesel::joinable!(workflow_executions -> contexts (context_id));
    diesel::joinable!(task_executions -> workflow_executions (workflow_execution_id));
    diesel::joinable!(task_execution_metadata -> task_executions (task_execution_id));
    diesel::joinable!(task_execution_metadata -> workflow_executions (workflow_execution_id));
    diesel::joinable!(task_execution_metadata -> contexts (context_id));
    diesel::joinable!(recovery_events -> workflow_executions (workflow_execution_id));
    diesel::joinable!(recovery_events -> task_executions (task_execution_id));
    diesel::joinable!(execution_events -> workflow_executions (workflow_execution_id));
    diesel::joinable!(execution_events -> task_executions (task_execution_id));
    diesel::joinable!(schedule_executions -> schedules (schedule_id));
    diesel::joinable!(schedule_executions -> workflow_executions (workflow_execution_id));
    diesel::joinable!(task_attempt_errors -> task_executions (task_execution_id));
    diesel::joinable!(task_attempt_outputs -> task_executions (task_execution_id));

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// COLLIERY-I-0099 / CLOACINA-T-0598 — append-only reactor firing event log.
        /// Written by the reactor runtime alongside the in-process CG dispatch;
        /// consumed by the subscription poller in the unified scheduler.
        reactor_firings (id) {
            id -> DbUuid,
            reactor_name -> Text,
            tenant_id -> Text,
            payload -> Nullable<DbBinary>,
            fired_at -> DbTimestamp,
            created_at -> DbTimestamp,
        }
    }

    diesel::table! {
        use diesel::sql_types::*;
        use crate::database::universal_types::{DbUuid, DbTimestamp, DbBool, DbBinary};

        /// COLLIERY-I-0099 / CLOACINA-T-0598 — one row per (reactor, workflow, tenant).
        /// `last_seen_fired_at` is the watermark the poller advances after
        /// dispatching a workflow for the corresponding `reactor_firings` row.
        reactor_trigger_subscriptions (id) {
            id -> DbUuid,
            reactor_name -> Text,
            workflow_name -> Text,
            tenant_id -> Text,
            enabled -> DbBool,
            last_seen_fired_at -> Nullable<DbTimestamp>,
            created_at -> DbTimestamp,
            updated_at -> DbTimestamp,
            // CLOACINA-T-0602 — optional CEL filter. NULL means "fire on
            // every firing"; non-NULL is evaluated against the firing
            // payload before dispatch.
            predicate_expression -> Nullable<Text>,
            // CLOACINA-T-0922 — bounded retry + dead-letter state for CEL
            // predicate evaluation errors. An eval error HOLDS the
            // watermark (the firing is retried); after
            // MAX_CONSECUTIVE_PREDICATE_ERRORS the firing is dead-lettered
            // (`predicate_degraded`) and the watermark force-advances so a
            // poison firing cannot wedge the subscription forever.
            predicate_error_count -> Integer,
            predicate_error_firing_id -> Nullable<DbUuid>,
            last_predicate_error -> Nullable<Text>,
            last_predicate_error_at -> Nullable<DbTimestamp>,
            predicate_degraded -> DbBool,
            // CLOACINA-T-1224 — 'package' (the reconciler, from a workflow's
            // declaration) or 'api'. An unload removes only 'package' rows.
            source -> Text,
        }
    }

    diesel::allow_tables_to_appear_in_same_query!(
        accumulator_boundaries,
        accumulator_checkpoints,
        contexts,
        execution_events,
        key_trust_acls,
        package_signatures,
        workflow_executions,
        reactor_firings,
        reactor_state,
        reactor_trigger_subscriptions,
        recovery_events,
        schedule_executions,
        schedules,
        secrets,
        signing_keys,
        state_accumulator_buffers,
        task_attempt_errors,
        task_attempt_outputs,
        task_executions,
        task_execution_metadata,
        tenant_data_keys,
        trusted_keys,
        workflow_packages,
        workflow_registry,
    );
}

// ======================================================================// Backend-specific schemas — kept for code paths that still need
// native-type access (Postgres uuid/timestamptz, SQLite text/integer)
// alongside the unified-types schema above.
// ======================================================================
#[cfg(feature = "postgres")]
mod postgres_schema {
    // PostgreSQL schema using native types
    diesel::table! {
        contexts (id) {
            id -> Uuid,
            value -> Varchar,
            created_at -> Timestamp,
            updated_at -> Timestamp,
        }
    }

    diesel::table! {
        workflow_executions (id) {
            id -> Uuid,
            workflow_name -> Varchar,
            workflow_version -> Varchar,
            status -> Varchar,
            context_id -> Nullable<Uuid>,
            started_at -> Timestamp,
            completed_at -> Nullable<Timestamp>,
            error_details -> Nullable<Text>,
            recovery_attempts -> Int4,
            last_recovery_at -> Nullable<Timestamp>,
            paused_at -> Nullable<Timestamp>,
            pause_reason -> Nullable<Text>,
            created_at -> Timestamp,
            updated_at -> Timestamp,
            trigger_origin -> Nullable<Text>,
        }
    }

    diesel::table! {
        task_executions (id) {
            id -> Uuid,
            workflow_execution_id -> Uuid,
            task_name -> Varchar,
            status -> Varchar,
            started_at -> Nullable<Timestamp>,
            completed_at -> Nullable<Timestamp>,
            attempt -> Int4,
            max_attempts -> Int4,
            error_details -> Nullable<Text>,
            trigger_rules -> Text,
            task_configuration -> Text,
            retry_at -> Nullable<Timestamp>,
            last_error -> Nullable<Text>,
            recovery_attempts -> Int4,
            last_recovery_at -> Nullable<Timestamp>,
            sub_status -> Nullable<Varchar>,
            created_at -> Timestamp,
            updated_at -> Timestamp,
        }
    }

    diesel::table! {
        recovery_events (id) {
            id -> Uuid,
            workflow_execution_id -> Uuid,
            task_execution_id -> Nullable<Uuid>,
            recovery_type -> Varchar,
            recovered_at -> Timestamp,
            details -> Nullable<Text>,
            created_at -> Timestamp,
            updated_at -> Timestamp,
        }
    }

    diesel::table! {
        execution_events (id) {
            id -> Uuid,
            workflow_execution_id -> Uuid,
            task_execution_id -> Nullable<Uuid>,
            event_type -> Varchar,
            event_data -> Nullable<Text>,
            worker_id -> Nullable<Varchar>,
            created_at -> Timestamp,
            sequence_num -> Int8,
            request_id -> Nullable<Uuid>,
            runner_id -> Nullable<Uuid>,
            tenant_id -> Nullable<Text>,
        }
    }

    diesel::table! {
        delivery_outbox (id) {
            id -> Int8,
            recipient -> Text,
            kind -> Text,
            tenant_id -> Nullable<Text>,
            payload -> Bytea,
            delivery_state -> Text,
            delivery_attempts -> Int4,
            created_at -> Timestamp,
            delivered_at -> Nullable<Timestamp>,
            acked_at -> Nullable<Timestamp>,
        }
    }

    diesel::table! {
        task_execution_metadata (id) {
            id -> Uuid,
            task_execution_id -> Uuid,
            workflow_execution_id -> Uuid,
            task_name -> Varchar,
            context_id -> Nullable<Uuid>,
            created_at -> Timestamp,
            updated_at -> Timestamp,
            context_size_bytes -> Nullable<Int8>,
        }
    }

    diesel::table! {
        workflow_registry (id) {
            id -> Uuid,
            created_at -> Timestamp,
            data -> Bytea,
        }
    }

    diesel::table! {
        workflow_packages (id) {
            id -> Uuid,
            registry_id -> Uuid,
            package_name -> Varchar,
            version -> Varchar,
            description -> Nullable<Text>,
            author -> Nullable<Varchar>,
            metadata -> Text,
            storage_type -> Varchar,
            created_at -> Timestamp,
            updated_at -> Timestamp,
            tenant_id -> Nullable<Text>,
            content_hash -> Text,
            superseded -> Bool,
            compiled_data -> Nullable<Bytea>,
            build_status -> Text,
            build_error -> Nullable<Text>,
            build_claimed_at -> Nullable<Timestamp>,
            compiled_at -> Nullable<Timestamp>,
        }
    }

    diesel::table! {
        schedules (id) {
            id -> Uuid,
            schedule_type -> Varchar,
            workflow_name -> Varchar,
            enabled -> Bool,
            cron_expression -> Nullable<Varchar>,
            timezone -> Nullable<Varchar>,
            catchup_policy -> Nullable<Varchar>,
            start_date -> Nullable<Timestamp>,
            end_date -> Nullable<Timestamp>,
            next_run_at -> Nullable<Timestamp>,
            last_run_at -> Nullable<Timestamp>,
            trigger_name -> Nullable<Varchar>,
            poll_interval_ms -> Nullable<Int4>,
            allow_concurrent -> Nullable<Bool>,
            last_poll_at -> Nullable<Timestamp>,
            created_at -> Timestamp,
            updated_at -> Timestamp,
        }
    }

    diesel::table! {
        schedule_executions (id) {
            id -> Uuid,
            schedule_id -> Uuid,
            workflow_execution_id -> Nullable<Uuid>,
            scheduled_time -> Nullable<Timestamp>,
            claimed_at -> Nullable<Timestamp>,
            created_at -> Timestamp,
            updated_at -> Timestamp,
        }
    }

    // Package Signing Tables
    diesel::table! {
        signing_keys (id) {
            id -> Uuid,
            org_id -> Uuid,
            key_name -> Varchar,
            encrypted_private_key -> Bytea,
            public_key -> Bytea,
            key_fingerprint -> Varchar,
            created_at -> Timestamp,
            revoked_at -> Nullable<Timestamp>,
        }
    }

    diesel::table! {
        trusted_keys (id) {
            id -> Uuid,
            org_id -> Uuid,
            key_fingerprint -> Varchar,
            public_key -> Bytea,
            key_name -> Nullable<Varchar>,
            trusted_at -> Timestamp,
            revoked_at -> Nullable<Timestamp>,
        }
    }

    diesel::table! {
        key_trust_acls (id) {
            id -> Uuid,
            parent_org_id -> Uuid,
            child_org_id -> Uuid,
            granted_at -> Timestamp,
            revoked_at -> Nullable<Timestamp>,
        }
    }

    diesel::table! {
        package_signatures (id) {
            id -> Uuid,
            package_hash -> Varchar,
            key_fingerprint -> Varchar,
            signature -> Bytea,
            signed_at -> Timestamp,
            org_id -> Nullable<Uuid>,
        }
    }

    // Computation Graph State Tables
    diesel::table! {
        accumulator_checkpoints (id) {
            id -> Uuid,
            graph_name -> Text,
            accumulator_name -> Text,
            checkpoint_data -> Bytea,
            created_at -> Timestamptz,
            updated_at -> Timestamptz,
        }
    }

    diesel::table! {
        accumulator_boundaries (id) {
            id -> Uuid,
            graph_name -> Text,
            accumulator_name -> Text,
            boundary_data -> Bytea,
            sequence_number -> Int8,
            created_at -> Timestamptz,
            updated_at -> Timestamptz,
        }
    }

    diesel::table! {
        reactor_state (id) {
            id -> Uuid,
            graph_name -> Text,
            cache_data -> Bytea,
            dirty_flags -> Bytea,
            sequential_queue -> Nullable<Bytea>,
            created_at -> Timestamptz,
            updated_at -> Timestamptz,
        }
    }

    diesel::table! {
        state_accumulator_buffers (id) {
            id -> Uuid,
            graph_name -> Text,
            accumulator_name -> Text,
            buffer_data -> Bytea,
            capacity -> Int4,
            created_at -> Timestamptz,
            updated_at -> Timestamptz,
        }
    }

    #[cfg(feature = "auth")]
    diesel::table! {
        auth_tokens (token_id) {
            token_id -> Varchar,
            name -> Varchar,
            role -> Varchar,
            tenant_id -> Varchar,
            created_at -> Timestamptz,
            expires_at -> Nullable<Timestamptz>,
            last_used_at -> Nullable<Timestamptz>,
            created_by_token_id -> Nullable<Varchar>,
            status -> Varchar,
        }
    }

    #[cfg(feature = "auth")]
    diesel::table! {
        auth_audit_log (id) {
            id -> Int4,
            timestamp -> Timestamptz,
            action -> Varchar,
            token_id -> Nullable<Varchar>,
            actor_token_id -> Nullable<Varchar>,
            tenant_id -> Nullable<Varchar>,
            details -> Nullable<Json>,
            ip_address -> Nullable<Inet>,
            user_agent -> Nullable<Varchar>,
            resource -> Nullable<Varchar>,
            action_type -> Nullable<Varchar>,
        }
    }

    diesel::joinable!(workflow_executions -> contexts (context_id));
    diesel::joinable!(task_executions -> workflow_executions (workflow_execution_id));
    diesel::joinable!(task_execution_metadata -> task_executions (task_execution_id));
    diesel::joinable!(task_execution_metadata -> workflow_executions (workflow_execution_id));
    diesel::joinable!(task_execution_metadata -> contexts (context_id));
    diesel::joinable!(recovery_events -> workflow_executions (workflow_execution_id));
    diesel::joinable!(recovery_events -> task_executions (task_execution_id));
    diesel::joinable!(schedule_executions -> schedules (schedule_id));
    diesel::joinable!(schedule_executions -> workflow_executions (workflow_execution_id));
    diesel::joinable!(workflow_packages -> workflow_registry (registry_id));
    diesel::joinable!(execution_events -> workflow_executions (workflow_execution_id));
    diesel::joinable!(execution_events -> task_executions (task_execution_id));

    // API Keys table (server mode only — Postgres)
    diesel::table! {
        api_keys (id) {
            id -> Uuid,
            key_hash -> Text,
            name -> Text,
            permissions -> Text,
            created_at -> Timestamptz,
            revoked_at -> Nullable<Timestamptz>,
            tenant_id -> Nullable<Text>,
            is_admin -> Bool,
            expires_at -> Nullable<Timestamptz>,
            issued_via -> Nullable<Text>,
            // CLOACINA-T-1123: the highest priority the key may set; NULL is
            // the default of its role.
            max_priority -> Nullable<Integer>,
        }
    }

    // CLOACINA-T-0793: encrypted refresh-token store (server mode only — Postgres).
    // CLOACINA-T-0923: repurposed as the OIDC *login-session* record — `key_id` is
    // the currently-valid minted key (rotated in place on refresh) and
    // `expires_at` is the session's absolute deadline. `refresh_enc` is NULL
    // under that design (no IdP token custody) and kept only so a deployment
    // that later wants it needs no migration.
    diesel::table! {
        oidc_sessions (id) {
            id -> Uuid,
            key_id -> Uuid,
            provider -> Text,
            refresh_enc -> Nullable<Bytea>,
            created_at -> Timestamptz,
            expires_at -> Nullable<Timestamptz>,
            login_id -> Nullable<Uuid>,
            claims -> Nullable<Text>,
            checked_at -> Nullable<Timestamptz>,
        }
    }

    // CLOACINA-T-0795: local accounts — self-managed login (server mode only — Postgres).
    diesel::table! {
        local_accounts (id) {
            id -> Uuid,
            username -> Text,
            password_hash -> Text,
            tenant_id -> Nullable<Text>,
            role -> Text,
            status -> Text,
            created_at -> Timestamptz,
        }
    }

    // CLOACINA-T-0801: OIDC in-flight login state (server mode only — Postgres).
    diesel::table! {
        oidc_login_flows (state) {
            state -> Text,
            nonce -> Text,
            pkce_verifier -> Text,
            created_at -> Timestamptz,
            expires_at -> Timestamptz,
        }
    }

    // CLOACINA-T-0808: per-tenant agent-capacity exceptions (server mode only — Postgres).
    diesel::table! {
        agent_capacity_limits (tenant_id) {
            tenant_id -> Text,
            max_agents -> Int4,
            created_at -> Timestamptz,
            updated_at -> Timestamptz,
        }
    }

    // CLOACINA-T-0809: per-tenant desired agent count (server mode only — Postgres).
    diesel::table! {
        agent_desired_counts (tenant_id) {
            tenant_id -> Text,
            desired_count -> Int4,
            updated_at -> Timestamptz,
            last_autoscaled_at -> Nullable<Timestamptz>,
        }
    }

    // CLOACINA-T-1029: the autoscaler's state per agent pool (server mode only — Postgres).
    diesel::table! {
        agent_pool_scale (tenant_id, pool) {
            tenant_id -> Text,
            pool -> Text,
            desired_count -> Nullable<Int4>,
            idle_since -> Nullable<Timestamptz>,
            last_scaled_down_at -> Nullable<Timestamptz>,
            updated_at -> Timestamptz,
        }
    }

    // CLOACINA-T-1372: the settings of each tenant (server mode only — Postgres).
    diesel::table! {
        tenant_settings (tenant_id) {
            tenant_id -> Text,
            refuse_dirty_packages -> Bool,
            updated_at -> Timestamptz,
        }
    }

    // CLOACINA-T-1483: the package sources of each tenant (server mode only — Postgres).
    diesel::table! {
        tenant_package_sources (tenant_id, name) {
            tenant_id -> Text,
            name -> Text,
            kind -> Text,
            settings -> Text,
            encrypted_credential -> Nullable<Bytea>,
            created_at -> Timestamptz,
            updated_at -> Timestamptz,
        }
    }

    // CLOACINA-T-1513: what the tenants file declares (server mode only — Postgres).
    diesel::table! {
        tenant_declarations (tenant_id, pool) {
            tenant_id -> Text,
            pool -> Text,
            status -> Text,
            file_digest -> Text,
            declared_at -> Timestamptz,
            updated_at -> Timestamptz,
        }
    }

    // CLOACINA-T-1513: the state of the tenants file (server mode only — Postgres).
    diesel::table! {
        tenants_file_state (id) {
            id -> Int4,
            applied_digest -> Nullable<Text>,
            applied_at -> Nullable<Timestamptz>,
            errors -> Nullable<Text>,
            errors_digest -> Nullable<Text>,
            updated_at -> Timestamptz,
        }
    }

    // Auth table relationships - using allow_tables_to_appear_in_same_query instead
    // of joinable! to avoid conflicts with multiple foreign keys to same table.
    // Manual join syntax should be used in queries when joining auth tables.

    #[cfg(not(feature = "auth"))]
    diesel::allow_tables_to_appear_in_same_query!(
        accumulator_boundaries,
        accumulator_checkpoints,
        api_keys,
        contexts,
        execution_events,
        key_trust_acls,
        package_signatures,
        workflow_executions,
        reactor_state,
        recovery_events,
        schedule_executions,
        schedules,
        signing_keys,
        state_accumulator_buffers,
        task_executions,
        task_execution_metadata,
        trusted_keys,
        workflow_packages,
        workflow_registry,
    );

    #[cfg(feature = "auth")]
    diesel::allow_tables_to_appear_in_same_query!(
        accumulator_boundaries,
        accumulator_checkpoints,
        auth_audit_log,
        auth_tokens,
        contexts,
        execution_events,
        key_trust_acls,
        package_signatures,
        workflow_executions,
        reactor_state,
        recovery_events,
        schedule_executions,
        schedules,
        signing_keys,
        state_accumulator_buffers,
        task_executions,
        task_execution_metadata,
        trusted_keys,
        workflow_packages,
        workflow_registry,
    );
}

#[cfg(feature = "sqlite")]
mod sqlite_schema {
    // SQLite schema with appropriate type mappings
    diesel::table! {
        contexts (id) {
            id -> Binary,
            value -> Text,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        workflow_executions (id) {
            id -> Binary,
            workflow_name -> Text,
            workflow_version -> Text,
            status -> Text,
            context_id -> Nullable<Binary>,
            started_at -> Text,
            completed_at -> Nullable<Text>,
            error_details -> Nullable<Text>,
            recovery_attempts -> Integer,
            last_recovery_at -> Nullable<Text>,
            paused_at -> Nullable<Text>,
            pause_reason -> Nullable<Text>,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        task_executions (id) {
            id -> Binary,
            workflow_execution_id -> Binary,
            task_name -> Text,
            status -> Text,
            started_at -> Nullable<Text>,
            completed_at -> Nullable<Text>,
            attempt -> Integer,
            max_attempts -> Integer,
            error_details -> Nullable<Text>,
            trigger_rules -> Text,
            task_configuration -> Text,
            retry_at -> Nullable<Text>,
            last_error -> Nullable<Text>,
            recovery_attempts -> Integer,
            last_recovery_at -> Nullable<Text>,
            sub_status -> Nullable<Text>,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        recovery_events (id) {
            id -> Binary,
            workflow_execution_id -> Binary,
            task_execution_id -> Nullable<Binary>,
            recovery_type -> Text,
            recovered_at -> Text,
            details -> Nullable<Text>,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        execution_events (sequence_num) {
            id -> Binary,
            workflow_execution_id -> Binary,
            task_execution_id -> Nullable<Binary>,
            event_type -> Text,
            event_data -> Nullable<Text>,
            worker_id -> Nullable<Text>,
            created_at -> Text,
            sequence_num -> BigInt,
            request_id -> Nullable<Binary>,
            runner_id -> Nullable<Binary>,
            tenant_id -> Nullable<Text>,
        }
    }

    diesel::table! {
        delivery_outbox (id) {
            id -> BigInt,
            recipient -> Text,
            kind -> Text,
            tenant_id -> Nullable<Text>,
            payload -> Binary,
            delivery_state -> Text,
            delivery_attempts -> Integer,
            created_at -> Text,
            delivered_at -> Nullable<Text>,
            acked_at -> Nullable<Text>,
        }
    }

    diesel::table! {
        task_execution_metadata (id) {
            id -> Binary,
            task_execution_id -> Binary,
            workflow_execution_id -> Binary,
            task_name -> Text,
            context_id -> Nullable<Binary>,
            created_at -> Text,
            updated_at -> Text,
            context_size_bytes -> Nullable<BigInt>,
        }
    }

    diesel::table! {
        workflow_registry (id) {
            id -> Binary,
            created_at -> Text,
            data -> Binary,
        }
    }

    diesel::table! {
        workflow_packages (id) {
            id -> Binary,
            registry_id -> Binary,
            package_name -> Text,
            version -> Text,
            description -> Nullable<Text>,
            author -> Nullable<Text>,
            metadata -> Text,
            storage_type -> Text,
            created_at -> Text,
            updated_at -> Text,
            tenant_id -> Nullable<Text>,
            content_hash -> Text,
            superseded -> Integer,
            compiled_data -> Nullable<Binary>,
            build_status -> Text,
            build_error -> Nullable<Text>,
            build_claimed_at -> Nullable<Text>,
            compiled_at -> Nullable<Text>,
        }
    }

    diesel::table! {
        schedules (id) {
            id -> Binary,
            schedule_type -> Text,
            workflow_name -> Text,
            enabled -> Integer,
            cron_expression -> Nullable<Text>,
            timezone -> Nullable<Text>,
            catchup_policy -> Nullable<Text>,
            start_date -> Nullable<Text>,
            end_date -> Nullable<Text>,
            next_run_at -> Nullable<Text>,
            last_run_at -> Nullable<Text>,
            trigger_name -> Nullable<Text>,
            poll_interval_ms -> Nullable<Integer>,
            allow_concurrent -> Nullable<Integer>,
            last_poll_at -> Nullable<Text>,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        schedule_executions (id) {
            id -> Binary,
            schedule_id -> Binary,
            workflow_execution_id -> Nullable<Binary>,
            scheduled_time -> Nullable<Text>,
            claimed_at -> Nullable<Text>,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    // Package Signing Tables
    diesel::table! {
        signing_keys (id) {
            id -> Binary,
            org_id -> Binary,
            key_name -> Text,
            encrypted_private_key -> Binary,
            public_key -> Binary,
            key_fingerprint -> Text,
            created_at -> Text,
            revoked_at -> Nullable<Text>,
        }
    }

    diesel::table! {
        trusted_keys (id) {
            id -> Binary,
            org_id -> Binary,
            key_fingerprint -> Text,
            public_key -> Binary,
            key_name -> Nullable<Text>,
            trusted_at -> Text,
            revoked_at -> Nullable<Text>,
        }
    }

    diesel::table! {
        key_trust_acls (id) {
            id -> Binary,
            parent_org_id -> Binary,
            child_org_id -> Binary,
            granted_at -> Text,
            revoked_at -> Nullable<Text>,
        }
    }

    diesel::table! {
        package_signatures (id) {
            id -> Binary,
            package_hash -> Text,
            key_fingerprint -> Text,
            signature -> Binary,
            signed_at -> Text,
            org_id -> Nullable<Binary>,
        }
    }

    // Computation Graph State Tables
    diesel::table! {
        accumulator_checkpoints (id) {
            id -> Binary,
            graph_name -> Text,
            accumulator_name -> Text,
            checkpoint_data -> Binary,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        accumulator_boundaries (id) {
            id -> Binary,
            graph_name -> Text,
            accumulator_name -> Text,
            boundary_data -> Binary,
            sequence_number -> BigInt,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        reactor_state (id) {
            id -> Binary,
            graph_name -> Text,
            cache_data -> Binary,
            dirty_flags -> Binary,
            sequential_queue -> Nullable<Binary>,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::table! {
        state_accumulator_buffers (id) {
            id -> Binary,
            graph_name -> Text,
            accumulator_name -> Text,
            buffer_data -> Binary,
            capacity -> Integer,
            created_at -> Text,
            updated_at -> Text,
        }
    }

    diesel::joinable!(workflow_executions -> contexts (context_id));
    diesel::joinable!(task_executions -> workflow_executions (workflow_execution_id));
    diesel::joinable!(task_execution_metadata -> task_executions (task_execution_id));
    diesel::joinable!(task_execution_metadata -> workflow_executions (workflow_execution_id));
    diesel::joinable!(task_execution_metadata -> contexts (context_id));
    diesel::joinable!(recovery_events -> workflow_executions (workflow_execution_id));
    diesel::joinable!(recovery_events -> task_executions (task_execution_id));
    diesel::joinable!(schedule_executions -> schedules (schedule_id));
    diesel::joinable!(schedule_executions -> workflow_executions (workflow_execution_id));
    diesel::joinable!(execution_events -> workflow_executions (workflow_execution_id));
    diesel::joinable!(execution_events -> task_executions (task_execution_id));

    diesel::allow_tables_to_appear_in_same_query!(
        accumulator_boundaries,
        accumulator_checkpoints,
        contexts,
        execution_events,
        key_trust_acls,
        package_signatures,
        workflow_executions,
        reactor_state,
        recovery_events,
        schedule_executions,
        schedules,
        signing_keys,
        state_accumulator_buffers,
        task_executions,
        task_execution_metadata,
        trusted_keys,
    );
}

// Re-export the appropriate schema based on feature flags

// Unified schema - use this for new code (works with both backends)
pub mod unified {
    pub use super::unified_schema::*;
}

// Backend-specific module aliases. Code that needs native Postgres or
// SQLite typing imports from `schema::postgres::*` / `schema::sqlite::*`
// instead of the unified-types schema above.
#[cfg(feature = "postgres")]
pub mod postgres {
    pub use super::postgres_schema::*;
}

#[cfg(feature = "sqlite")]
pub mod sqlite {
    pub use super::sqlite_schema::*;
}
