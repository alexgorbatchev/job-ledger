#!/usr/bin/env bash
# Runs a command with JOB_LEDGER_TEST_DATABASE naming a throwaway Postgres server.
set -euo pipefail

id=$(docker run --detach --rm --tmpfs /var/lib/postgresql --env POSTGRES_PASSWORD=test \
    --publish 127.0.0.1::5432 postgres:18.3-alpine -c fsync=off)
trap 'docker stop --time 1 "$id" >/dev/null' EXIT
# The image runs a temporary server first, reachable only over its Unix socket.
for _ in $(seq 150); do
    docker exec "$id" pg_isready --quiet --host 127.0.0.1 --username postgres && break
    sleep 0.2
done
address=$(docker port "$id" 5432/tcp | head -1)
JOB_LEDGER_TEST_DATABASE="postgres://postgres:test@$address/postgres" "$@"
