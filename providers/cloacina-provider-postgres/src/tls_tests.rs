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

//! CLOACINA-T-1360: `SSLMODE=require` against a Postgres that serves TLS
//! with a certificate from a test CA.
//!
//! The test makes the CA and the server certificate, and starts a
//! `postgres:16` container with them (Docker). With no Docker, it passes with
//! a SKIP line; with `CLOACINA_TLS_TESTS_REQUIRED` set (CI), it fails.

use super::*;
use crate::conn::Postgres;
use crate::tests::rt;
use cloacina_provider_sql_common::test_support::{
    Certs, Server, connection, docker_ok, skip, start, wait_for,
};

/// `postgres:16`.
const POSTGRES: Server = Server {
    image: "postgres:16",
    port: 5432,
    env: &[
        "POSTGRES_USER=cloacina",
        "POSTGRES_PASSWORD=cloacina",
        "POSTGRES_DB=cloacina",
    ],
    // Postgres wants its key owned by it and not readable by others.
    tls_script: "cp /certs/server.crt /certs/server.key /var/lib/postgresql/ \
                 && chown postgres /var/lib/postgresql/server.* \
                 && chmod 600 /var/lib/postgresql/server.key \
                 && exec docker-entrypoint.sh postgres -c ssl=on \
                 -c ssl_cert_file=/var/lib/postgresql/server.crt \
                 -c ssl_key_file=/var/lib/postgresql/server.key",
    plain_args: &[],
};

/// Polls until `conn` answers (the container is starting), or 90 s pass.
async fn wait(conn: &str) {
    wait_for(conn, 90, || run_query(conn, "SELECT 1 AS one", &[], 1)).await;
}

#[test]
fn tls_require_trusts_only_the_given_root_and_refuses_a_plain_server() {
    if !docker_ok() && skip("postgres", "no Docker") {
        return;
    }
    rt().block_on(async {
        let certs = Certs::new();
        let (_tls, tls_port) = start(&POSTGRES, "pg-tls", Some(&certs));
        let (_plain, plain_port) = start(&POSTGRES, "pg-plain", None);

        // 1. `require` with the test CA in SSLROOTCERT: connects over TLS.
        connection::<Postgres>("tls_trusted", tls_port, "require", Some(&certs.ca()));
        wait("tls_trusted").await;
        let rows = run_query(
            "tls_trusted",
            "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
            &[],
            1,
        )
        .await
        .unwrap();
        assert_eq!(rows[0]["ssl"], true, "the connection uses TLS");

        // 2. `require` with no SSLROOTCERT: the test CA is not a system root.
        connection::<Postgres>("tls_untrusted", tls_port, "require", None);
        let err = run_query("tls_untrusted", "SELECT 1", &[], 1)
            .await
            .unwrap_err()
            .to_string();
        eprintln!("untrusted: {err}");
        assert!(
            err.contains("certificate") && err.contains("not trusted"),
            "{err}"
        );

        // 3. A server with no TLS: `require` fails, `disable` connects.
        connection::<Postgres>("tls_plain_disable", plain_port, "disable", None);
        wait("tls_plain_disable").await;
        connection::<Postgres>("tls_plain_require", plain_port, "require", None);
        let err = run_query("tls_plain_require", "SELECT 1", &[], 1)
            .await
            .unwrap_err()
            .to_string();
        eprintln!("plain with require: {err}");
        assert!(err.contains("TLS"), "{err}");
    });
}
