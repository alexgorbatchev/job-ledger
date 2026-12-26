set dotenv-load := false

default:
    @just --list

# Prepare development dependencies
setup:
    rustup component add clippy rustfmt llvm-tools-preview
    command -v cargo-llvm-cov >/dev/null || cargo install --locked cargo-llvm-cov
    cargo fetch --locked

# Run in human mode
run *args:
    cargo run --quiet --locked -- {{ args }}

# Run in agent mode
run-ai *args:
    AGENT=1 cargo run --quiet --locked -- {{ args }}

# Build the optimized CLI
build:
    cargo build --release --locked
    mkdir -p bin
    cp "${CARGO_TARGET_DIR:-target}/release/job-ledger" bin/job-ledger

# Build this machine's release archive into dist/: Linux x86-64 or Apple silicon
package:
    #!/usr/bin/env bash
    set -euo pipefail
    case "$(uname -sm)" in
        "Linux x86_64") target=x86_64-unknown-linux-musl name=linux_amd64 ;;
        "Darwin arm64") target=aarch64-apple-darwin name=darwin_arm64 ;;
        *) echo "Releases are built on Linux x86-64 and Apple silicon." >&2; exit 1 ;;
    esac
    version=$(cargo pkgid --locked | sed 's/.*[#@]//')
    cargo build --release --locked --target "$target"
    mkdir -p dist
    # Without this, macOS adds its file attributes as extra `._` files.
    COPYFILE_DISABLE=1 tar --no-xattrs -czf "dist/job-ledger_${version}_$name.tar.gz" README.md LICENSE deploy \
        -C "${CARGO_TARGET_DIR:-$PWD/target}/$target/release" job-ledger

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

lint:
    cargo clippy --all-targets --locked -- -D warnings

# Run tests against a throwaway database, optionally passing a Cargo target or name filter
[positional-arguments]
test *args:
    ./scripts/with-database.sh cargo test --locked "$@"

# Run every test and require 90% line and function coverage
coverage:
    ./scripts/with-database.sh cargo llvm-cov --locked --fail-under-lines 90 --fail-under-functions 90

# Run tests affected since the merge base, including local edits
[positional-arguments]
test-affected base="origin/main":
    #!/usr/bin/env bash
    set -euo pipefail
    base=$(git merge-base -- "$1" HEAD)
    changed=$({ git diff --no-renames --name-only "$base" --; git ls-files --others --exclude-standard; } | sort -u)
    targets=()
    for path in $changed; do
        case "$path" in
            README.md|AGENTS.md|LICENSE|deploy/*|docs/*|scripts/demo.*|scripts/screenshots.sh|.gitignore|.cleanup) ;;
            skills/job-ledger/SKILL.md) targets+=(--test interface) ;;
            tests/common/*) targets+=(--test store --test recorder --test interface) ;;
            tests/*.rs) name=${path#tests/}; targets+=(--test "${name%.rs}") ;;
            *) echo "Run all tests: every test links $path."; exec just test ;;
        esac
    done
    if (( ${#targets[@]} == 0 )); then echo "No tests are affected."; exit 0; fi
    echo "Selected: ${targets[*]}"
    just test "${targets[@]}"

# Serve the Grafana dashboard with invented records until interrupted
demo:
    ./scripts/demo.sh

# Rewrite the README's screenshots from the demo; needs agent-browser and agent-snip
screenshots:
    ./scripts/demo.sh ./scripts/screenshots.sh

# Validate without modifying files
check: fmt-check lint coverage

clean:
    cargo clean
    rm -rf dist
