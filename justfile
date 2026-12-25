default:
    @just --list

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

# The script behind `just changelog`, and the notes waiting in changes/.
changelog-test:
    python3 tests/changelog_test.py
    python3 scripts/changelog.py --check

# The script that checks the links of changed documents (`just check-docs`).
doc-links-test:
    python3 tests/doc_links_test.py

# The script that tests agents' logins in a sandbox, with fake agents. Where
# no sandbox can start (Linux), only what needs none runs.
sandbox-login-test:
    python3 tests/sandbox_login_test.py

# Release step: moves changes/*.md into CHANGES.md under the workspace
# version (or the one given) and deletes them (docs/release.md).
changelog *version:
    python3 scripts/changelog.py {{version}}

# Keep this compiler aligned with workspace.package.rust-version.
msrv-check:
    cargo +1.98.1 check --workspace --all-targets --locked --offline

check: fmt-check lint test install-test changelog-test doc-links-test sandbox-login-test build docs msrv-check workflow-check

# What a change to documents only (*.md, *.mdx) needs in place of `check`:
# the change notes, the links, and the website when it changed. `kitchn land` runs it
# with CHECK_BASE, the commit the change starts from.
check-docs: changelog-test
    #!/usr/bin/env bash
    set -euo pipefail
    base=${CHECK_BASE:-$(git merge-base origin/main HEAD)}
    python3 scripts/doc_links.py "$base"
    changed=$(git diff --name-only "$base" -- apps/website)
    if [ -n "$changed" ]; then
        pnpm install --frozen-lockfile --offline
        just website-check
    fi

# Website at apps/website (Node 22.13+, pnpm). Kept out of `check` so Rust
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

# Records the website's scenes (apps/website/scenes/<name>.json): real
# terminal panes on a scratch Rex server, then their posters. No names: all.
website-scene *names:
    #!/usr/bin/env bash
    set -euo pipefail
    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s apps/website/scenes
    cargo build -p kitchn --bin kitchn --locked --offline
    target=$(cargo metadata --format-version 1 --no-deps --locked --offline \
        | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
    names="{{names}}"
    if [ -z "$names" ]; then
        names=$(cd apps/website/scenes && ls *.json | sed 's/\.json$//' | tr '\n' ' ')
    fi
    # shellcheck disable=SC2086 # one word per scene
    PYTHONDONTWRITEBYTECODE=1 python3 apps/website/scenes/record.py "$target/debug/kitchn" $names
    # shellcheck disable=SC2086
    (cd apps/website && node scenes/poster.mjs $names)
    # The recordings in the site's JSON format, as `just check` expects.
    (cd apps/website && pnpm exec biome format --write src/data/scenes >/dev/null)

# Publishes getkitchn.com. Needs Cloudflare access; never part of checks.
website-deploy:
    pnpm --filter website run deploy

# Networked advisory and workflow audits; kept separate from offline checks.
security:
    cargo deny check
    zizmor --min-severity medium .github/

# Installs the kitchn CLI, then restarts the boards and the watcher that
# still run the one it replaced (the keep-alive pass the watcher runs each
# minute). Cargo says where it put kitchn: that also covers an install.root
# in its settings.
install:
    #!/usr/bin/env bash
    set -euo pipefail
    said=$(CARGO_TERM_COLOR=never cargo install --path crates/kitchn --locked --force \
        2>&1 | tee /dev/stderr)
    kitchn=$(sed -nE 's|^ *(Installing\|Replacing) (/.*/kitchn)$|\2|p' <<<"$said" | tail -n 1)
    if [ ! -x "$kitchn" ]; then
        echo "kitchn is installed, but cargo did not say where: run kitchn souschef ensure --all" >&2
        exit 1
    fi
    "$kitchn" souschef ensure --all
