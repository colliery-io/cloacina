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

//! CLOACINA-T-1360: `SSLMODE=require` against a MySQL that serves TLS with a
//! certificate from a test CA.
//!
//! The test makes the CA and the server certificate, and starts a
//! `mysql:8.4` container with them (Docker). With no Docker, it passes with
//! a SKIP line; with `CLOACINA_TLS_TESTS_REQUIRED` set (CI), it fails.

use super::*;
use crate::conn::MySql;
use crate::tests::rt;
use cloacina_provider_sql_common::test_support::{
    Certs, Server, connection, docker_ok, skip, start, wait_for,
};

/// `mysql:8.4`. With no TLS, the server turns TLS off.
const MYSQL: Server = Server {
    image: "mysql:8.4",
    port: 3306,
    env: &[
        "MYSQL_ROOT_PASSWORD=cloacina",
        "MYSQL_USER=cloacina",
        "MYSQL_PASSWORD=cloacina",
        "MYSQL_DATABASE=cloacina",
    ],
    // MySQL reads its key as the mysql user.
    tls_script: "mkdir -p /etc/mysql-certs && cp /certs/* /etc/mysql-certs/ \
                 && chown -R mysql /etc/mysql-certs && chmod 600 /etc/mysql-certs/server.key \
                 && exec docker-entrypoint.sh mysqld --ssl-ca=/etc/mysql-certs/ca.pem \
                 --ssl-cert=/etc/mysql-certs/server.crt --ssl-key=/etc/mysql-certs/server.key",
    plain_args: &["--tls-version="],
};

/// Polls until `conn` answers (the container is starting), or 180 s pass.
async fn wait(conn: &str) {
    wait_for(conn, 180, || run_query(conn, "SELECT 1 AS one", &[], 1)).await;
}

#[test]
fn tls_require_trusts_only_the_given_root_and_refuses_a_plain_server() {
    if !docker_ok() && skip("mysql", "no Docker") {
        return;
    }
    rt().block_on(async {
        let certs = Certs::new();
        let (_tls, tls_port) = start(&MYSQL, "my-tls", Some(&certs));
        let (_plain, plain_port) = start(&MYSQL, "my-plain", None);

        // 1. `require` with the test CA in SSLROOTCERT: connects over TLS.
        connection::<MySql>("tls_trusted", tls_port, "require", Some(&certs.ca()));
        wait("tls_trusted").await;
        let rows = run_query("tls_trusted", "SHOW STATUS LIKE 'Ssl_cipher'", &[], 1)
            .await
            .unwrap();
        let cipher = rows[0]["Value"].as_str().unwrap_or_default().to_string();
        assert!(!cipher.is_empty(), "the connection uses TLS: {rows:?}");

        // 2. `require` with no SSLROOTCERT: the test CA is not a system root.
        connection::<MySql>("tls_untrusted", tls_port, "require", None);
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
        connection::<MySql>("tls_plain_disable", plain_port, "disable", None);
        wait("tls_plain_disable").await;
        connection::<MySql>("tls_plain_require", plain_port, "require", None);
        let err = run_query("tls_plain_require", "SELECT 1", &[], 1)
            .await
            .unwrap_err()
            .to_string();
        eprintln!("plain with require: {err}");
        assert!(err.contains("SSL"), "{err}");
    });
}
