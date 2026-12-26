#!/usr/bin/env bash
# Rewrites the README's screenshots from the demo that JOB_LEDGER_DEMO_URL names; see `just screenshots`.
set -euo pipefail
cd "$(dirname "$0")/.."

export AGENT=1 AGENT_BROWSER_SESSION=job-ledger-screenshots-$$
page=$(mktemp --suffix .png)
trap 'agent-browser close >/dev/null 2>&1; rm -f "$page"' EXIT

# Writes docs/<name>.png: the page between the tops of two sections or panels, given by title.
shoot() {
    local box
    box=$(agent-browser eval "(() => {
        const top = title => title === 'page' ? 0 : [...document.querySelectorAll('[data-testid]')]
            .find(e => e.dataset.testid.endsWith(title)).closest('.react-grid-item').getBoundingClientRect().top - 4;
        const from = Math.round(top('$2'));
        return [0, from, innerWidth, Math.round(top('$3')) - from].join();
    })()" | tr -d '"')
    agent-snip image crop --box "$box" --output "docs/$1.png" "$page" >/dev/null
    echo "docs/$1.png"
}

# Grafana loads only the panels in view, so the window holds the whole dashboard.
agent-browser set viewport 1400 3400 >/dev/null
agent-browser open "$JOB_LEDGER_DEMO_URL&kiosk" >/dev/null
errors="document.querySelectorAll('[data-testid*=\"Panel status error\"]').length"
agent-browser wait --fn "$errors || (document.body.innerText.includes('Typical wait') && document.body.innerText.includes('Shown')
    && !document.querySelector('[aria-label=\"Panel loading bar\"]'))" >/dev/null
sleep 2 # charts draw after their data arrives
if [[ $(agent-browser eval "$errors") != 0 ]]; then
    echo "A panel failed to load. Open the dashboard with \`just demo\` to see why." >&2
    exit 1
fi
agent-browser screenshot "$page" >/dev/null

shoot overview page 'Most expensive commands: select one to chart its runs below'
shoot command 'Most expensive commands: select one to chart its runs below' '-Disks'
shoot disks '-Disks' '-Remote jobs'
