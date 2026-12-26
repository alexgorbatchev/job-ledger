#!/bin/sh
# Creates the role dashboards and people read with. Runs once, on an empty data directory.
set -eu
psql --set ON_ERROR_STOP=1 --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" \
    --set password="$READER_PASSWORD" <<'SQL'
CREATE ROLE job_ledger_reader LOGIN PASSWORD :'password' CONNECTION LIMIT 20;
ALTER ROLE job_ledger_reader SET default_transaction_read_only = on;
ALTER ROLE job_ledger_reader SET statement_timeout = '30s';
ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO job_ledger_reader;
SQL
