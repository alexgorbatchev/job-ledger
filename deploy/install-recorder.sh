#!/usr/bin/env bash
# Installs or updates the recorder on this Linux machine from a release binary.
# Usage: sudo deploy/install-recorder.sh [binary] [configuration]
set -euo pipefail
here=$(dirname "$(readlink -f "$0")")
binary=${1:-$here/../bin/job-ledger}
if [[ -n ${2:-} ]]; then install -m 600 "$2" /etc/job-ledger.toml; fi
if [[ ! -s /etc/job-ledger.toml ]]; then
    echo "Write /etc/job-ledger.toml first, readable only by root." >&2
    exit 1
fi
install -m 755 "$binary" /usr/local/bin/job-ledger
install -m 644 "$here/job-ledger.service" /etc/systemd/system/job-ledger.service
systemctl daemon-reload
systemctl enable --quiet job-ledger
systemctl restart job-ledger
sleep 2
systemctl is-active job-ledger
