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

# Keep this compiler aligned with workspace.package.rust-version.
msrv-check:
    cargo +1.98.1 check --workspace --all-targets --locked --offline

check: fmt-check lint test install-test build docs msrv-check workflow-check

# Website at apps/website (Node 22.12+, pnpm). Kept out of `check` so Rust
# work doesn't need Node; CI runs it as its own job.
website-dev:
    pnpm --filter website run dev

website-check:
    pnpm --filter website run check

# Publishes getkitchn.com. Needs Cloudflare access; never part of checks.
website-deploy:
    pnpm --filter website run deploy

# Networked advisory and workflow audits; kept separate from offline checks.
security:
    cargo deny check
    zizmor --min-severity medium .github/

# Installs the kitchn CLI.
install:
    cargo install --path crates/kitchn --locked --force
