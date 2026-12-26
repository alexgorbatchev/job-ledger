#!/usr/bin/env bash
# Installs or updates the database on this machine. Keeps existing data and passwords.
# Usage: sudo deploy/postgres/install.sh <lan address> <fabric address>
# The addresses and passwords already in /etc/job-ledger/postgres/.env are kept; without that
# file, both addresses are needed.
set -euo pipefail
umask 077
here=$(dirname "$(readlink -f "$0")")
to=/etc/job-ledger/postgres
data=/var/lib/job-ledger/postgres
install -d -m 700 /etc/job-ledger "$to" /var/lib/job-ledger
# The image runs as user 70, which must be able to enter its own directory.
[[ -d $data ]] || install -d -o 70 -g 70 -m 700 "$data"
install -m 600 "$here/compose.yaml" "$to/compose.yaml"
install -m 755 "$here/reader.sh" "$to/reader.sh"
if [[ ! -s $to/.env ]]; then
    lan=${1:?LAN address} fabric=${2:?fabric address}
    cat > "$to/.env" <<ENV
POSTGRES_PASSWORD=$(openssl rand -hex 24)
READER_PASSWORD=$(openssl rand -hex 24)
DATA_DIR=$data
LISTEN_LAN=$lan
LISTEN_FABRIC=$fabric
ENV
fi
cd "$to"
docker compose up --detach --wait --wait-timeout 90
