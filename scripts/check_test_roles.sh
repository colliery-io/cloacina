#!/usr/bin/env bash
# The Postgres roles a test run leaves (CLOACINA-T-1300).
#
#   scripts/check_test_roles.sh save <file>     write the roles of the cluster
#   scripts/check_test_roles.sh compare <file>  list the roles made since
#                                               `save`; exit 1 if there is one
#
# Roles belong to the cluster, not to one database: a scratch database that
# is dropped leaves them. Each server test that makes a tenant or a role drops
# it at the end (`Cleanup` in crates/cloacina-server/src/tests/role_cleanup.rs).
# Run `save` before the tests and `compare` after them. Another run on the same
# cluster at the same time also shows in the list.
#
# The database is CLOACINA_SERVER_TEST_DATABASE_URL, else the dev database of
# .angreal/docker-compose.yaml. PSQL names the psql binary (default: psql).
set -euo pipefail

url="${CLOACINA_SERVER_TEST_DATABASE_URL:-postgres://cloacina:cloacina@localhost:15432/cloacina}"
psql_bin="${PSQL:-psql}"

# The roles of the `public` tenant belong to the server, not to one test: the
# first server start on a fresh database makes them (CLOACINA-T-1063,
# CLOACINA-T-1080) and they stay. Their names hold the database: the roles of
# `public` of a scratch database are in the list (CLOACINA-T-1714).
list_roles() {
    "$psql_bin" "$url" -Atc "SELECT rolname FROM pg_roles WHERE rolname NOT LIKE 'pg\_%'
        AND rolname NOT IN ('public\$build\$' || current_database(),
                            'public\$server\$' || current_database())" |
        LC_ALL=C sort
}

usage() {
    echo "usage: $0 save <file> | compare <file>" >&2
    exit 2
}

[ $# -eq 2 ] || usage
case "$1" in
    save)
        # A database that has just started may not answer yet: 30 tries.
        for _ in $(seq 30); do
            "$psql_bin" "$url" -Atc "SELECT 1" >/dev/null 2>&1 && break
            sleep 2
        done
        list_roles >"$2"
        echo "$(wc -l <"$2" | tr -d ' ') roles saved to $2"
        ;;
    compare)
        left=$(LC_ALL=C comm -13 <(LC_ALL=C sort "$2") <(list_roles))
        if [ -n "$left" ]; then
            echo "roles left by the run:"
            echo "$left"
            exit 1
        fi
        echo "no role left by the run"
        ;;
    *)
        usage
        ;;
esac
