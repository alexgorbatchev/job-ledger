#!/usr/bin/env bash
# Serves the Grafana dashboard with invented records on a free local port. Runs a command with
# JOB_LEDGER_DEMO_URL naming it, or without a command keeps serving until interrupted.
set -euo pipefail
cd "$(dirname "$0")/.."

name=job-ledger-demo-$$
dashboards=$(mktemp -d)
chmod 755 "$dashboards"
trap 'docker rm --force --volumes "$name-grafana" "$name-postgres" >/dev/null 2>&1; docker network rm "$name" >/dev/null 2>&1; rm -rf "$dashboards"' EXIT
trap 'exit 130' INT TERM
cat >"$dashboards/provider.yaml" <<'YAML'
apiVersion: 1
providers:
  - name: job-ledger
    type: file
    options: {path: /dashboards}
YAML

docker network create "$name" >/dev/null
docker run --detach --name "$name-postgres" --network "$name" --tmpfs /var/lib/postgresql \
    --env POSTGRES_USER=job_ledger --env POSTGRES_PASSWORD=demo --env READER_PASSWORD=demo \
    --volume "$PWD/deploy/postgres/reader.sh:/docker-entrypoint-initdb.d/reader.sh:ro" \
    postgres:18.3-alpine -c fsync=off >/dev/null
docker run --detach --name "$name-grafana" --network "$name" --tmpfs /var/lib/grafana:mode=1777 \
    --publish 127.0.0.1::3000 \
    --env JOB_LEDGER_ADDRESS="$name-postgres:5432" --env JOB_LEDGER_READER_PASSWORD=demo \
    --env GF_AUTH_ANONYMOUS_ENABLED=true --env GF_ANALYTICS_REPORTING_ENABLED=false \
    --env GF_ANALYTICS_CHECK_FOR_UPDATES=false --env GF_PLUGINS_PREINSTALL_DISABLED=true \
    --volume "$PWD/deploy/grafana/datasource.yaml:/etc/grafana/provisioning/datasources/job-ledger.yaml:ro" \
    --volume "$dashboards:/etc/grafana/provisioning/dashboards:ro" \
    --volume "$PWD/deploy/grafana/dashboard.json:/dashboards/job-ledger.json:ro" \
    grafana/grafana:12.4.14 >/dev/null

# The image runs a temporary server first, reachable only over its Unix socket.
until docker exec "$name-postgres" pg_isready --quiet --host 127.0.0.1 --username job_ledger; do sleep 0.2; done
{ echo 'BEGIN;'; cat src/schema.sql; echo 'COMMIT;'; cat scripts/demo.sql; } |
    docker exec --interactive "$name-postgres" psql --quiet --set ON_ERROR_STOP=1 --username job_ledger >/dev/null
address=$(docker port "$name-grafana" 3000/tcp | head -1)
until curl --silent --fail --output /dev/null "http://$address/api/health"; do sleep 0.5; done

export JOB_LEDGER_DEMO_URL="http://$address/d/job-ledger/development-jobs?timezone=utc"
if (($#)); then
    "$@"
else
    echo "$JOB_LEDGER_DEMO_URL (Ctrl+C stops it)"
    docker wait "$name-grafana" >/dev/null &
    wait $!
fi
