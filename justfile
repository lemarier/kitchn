default:
    @just --list

skills-sync:
    python3 .origin89/sync-engineering.py

skills-offline:
    python3 .origin89/sync-engineering.py --offline

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all -- --check

lint:
    cargo clippy --workspace --all-targets --locked --offline -- -D warnings

# Every test, the end-to-end ones (`just e2e`) included.
test:
    cargo test --workspace --locked --offline

# Whole workflows on the real binary, with fakes and no network (tests/e2e).
e2e:
    cargo test -p kitchn --test e2e --locked --offline

# Temporary checks for the upstream Python bootstrap only.
bootstrap-test:
    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s .origin89/tests -v

build:
    cargo build --workspace --locked --offline

docs:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked --offline

workflow-check:
    actionlint .github/workflows/*.yml

# install.sh against a fake local release; needs shellcheck.
install-test:
    shellcheck -s sh install.sh tests/install-test.sh
    sh tests/install-test.sh

# Keep this compiler aligned with workspace.package.rust-version.
msrv-check:
    cargo +1.98.1 check --workspace --all-targets --locked --offline

check: fmt-check lint test bootstrap-test install-test build docs msrv-check workflow-check

# Website at apps/website (Node 22.12+, pnpm). Kept out of `check` so Rust
# work doesn't need Node; CI runs it as its own job.
website-dev:
    pnpm --filter website run dev

website-check:
    pnpm --filter website run check

# Records `kitchn board --demo` as the website's asciinema casts
# (apps/website/recordings). Each scene is recorded twice and replaced only
# when both runs match and pass its checks.
recordings *scenes:
    #!/usr/bin/env bash
    set -euo pipefail
    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s apps/website/recordings
    cargo build -p kitchn --bin kitchn --locked --offline
    target=$(cargo metadata --format-version 1 --no-deps --locked --offline \
        | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
    PYTHONDONTWRITEBYTECODE=1 python3 apps/website/recordings/record.py \
        "$target/debug/kitchn" apps/website/recordings {{scenes}}

# Publishes getkitchn.com. Needs Cloudflare access; never part of checks.
website-deploy:
    pnpm --filter website run deploy

# Networked advisory and workflow audits; kept separate from offline checks.
security:
    cargo deny check
    zizmor --min-severity medium .github/

# Installs the kitchn CLI. The build records KITCHEN_COMMIT (which lets guided
# `house init` pin the built-in guidance) only from a clean tree whose commit is
# on a remote-tracking branch; otherwise it installs without it and says why.
install:
    #!/usr/bin/env bash
    set -euo pipefail
    commit=$(git rev-parse HEAD)
    if [ -n "$(git status --porcelain --untracked-files=all)" ]; then
        echo "not recording the commit: the working tree has uncommitted changes" >&2
        commit=
    elif [ -z "$(git branch -r --contains "$commit")" ]; then
        echo "not recording the commit: $commit is not on a remote-tracking branch (fetch, or push it)" >&2
        commit=
    else
        echo "recording commit $commit"
    fi
    KITCHEN_COMMIT="$commit" cargo install --path crates/kitchn --locked --force
