#!/bin/sh
# Runs install.sh against a fake release served from file://, with a fake
# uname, sysctl, rex and git on a PATH that holds nothing else of the
# machine's but the tools the script needs. HOME, TMPDIR and the install
# directory are temporary, so the machine's own files are never touched.
#
# Usage: sh tests/install-test.sh   (from the repository root, or anywhere)

set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
script="$root/install.sh"
version=0.9.0

work=$(mktemp -d "${TMPDIR:-/tmp}/kitchn-install-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

failures=0
pass() { printf 'ok    %s\n' "$1"; }
fail() {
    printf 'FAIL  %s\n' "$1"
    failures=$((failures + 1))
}

# A release with one archive per target. Each "binary" prints its target, so
# a test can tell which archive was installed.
release="$work/release"
mkdir -p "$release"
for target in aarch64-apple-darwin x86_64-apple-darwin; do
    dir="$work/build/kitchn-$version-$target"
    mkdir -p "$dir"
    cat > "$dir/kitchn" <<EOF
#!/bin/sh
if [ "\$1" = --version ]; then echo "kitchn $version"; else echo $target; fi
EOF
    chmod 755 "$dir/kitchn"
    printf 'license\n' > "$dir/LICENSE-MIT"
    tar -C "$work/build" -czf "$release/kitchn-$version-$target.tar.gz" "kitchn-$version-$target"
done
(cd "$release" && shasum -a 256 kitchn-*.tar.gz > SHA256SUMS)

# The same release with the Apple Silicon archive's checksum altered.
bad="$work/bad-release"
mkdir -p "$bad"
cp "$release"/*.tar.gz "$bad/"
awk '$2 ~ /aarch64/ { $1 = "0000000000000000000000000000000000000000000000000000000000000000" } { print $1 "  " $2 }' \
    "$release/SHA256SUMS" > "$bad/SHA256SUMS"

# The same release with an Apple Silicon archive whose kitchn does not run
# as the release's version; its checksum is right.
broken="$work/broken-release"
mkdir -p "$broken" "$work/broken/kitchn-$version-aarch64-apple-darwin"
printf '#!/bin/sh\necho kitchn 0.0.1\n' > "$work/broken/kitchn-$version-aarch64-apple-darwin/kitchn"
chmod 755 "$work/broken/kitchn-$version-aarch64-apple-darwin/kitchn"
tar -C "$work/broken" -czf "$broken/kitchn-$version-aarch64-apple-darwin.tar.gz" "kitchn-$version-aarch64-apple-darwin"
(cd "$broken" && shasum -a 256 kitchn-*.tar.gz > SHA256SUMS)

# The machine's tools that install.sh uses, and nothing else of its PATH.
real_bin="$work/real-bin"
mkdir -p "$real_bin"
for tool in awk cat chmod cp curl gzip mkdir mktemp mv perl rm shasum tar; do
    path=$(command -v "$tool") || {
        echo "install-test: $tool is required to run this test" >&2
        exit 1
    }
    ln -s "$path" "$real_bin/$tool"
done

# Fakes: uname and sysctl answer from FAKE_* variables; rex and git exist.
fake_bin="$work/fake-bin"
mkdir -p "$fake_bin"
cat > "$fake_bin/uname" <<'EOF'
#!/bin/sh
case "$1" in
    -s) echo "$FAKE_OS" ;;
    -m) echo "$FAKE_ARCH" ;;
    *) exit 1 ;;
esac
EOF
cat > "$fake_bin/sysctl" <<'EOF'
#!/bin/sh
[ -n "${FAKE_ARM64:-}" ] || exit 1
echo "$FAKE_ARM64"
EOF
printf '#!/bin/sh\nexit 0\n' > "$fake_bin/rex"
printf '#!/bin/sh\nexit 0\n' > "$fake_bin/git"
chmod 755 "$fake_bin"/*

# Claude Code alone is enough for the agent check.
claude_bin="$work/claude-bin"
mkdir -p "$claude_bin"
for tool in uname sysctl rex git; do ln -s "$fake_bin/$tool" "$claude_bin/$tool"; done
printf '#!/bin/sh\nexit 0\n' > "$claude_bin/claude"
chmod 755 "$claude_bin/claude"

# Without rex on PATH, for the REX_BIN cases.
not_executable="$work/not-executable"
printf 'not a program\n' > "$not_executable"

# A bin directory with only some of the fakes, for the missing-tool cases.
no_rex_bin="$work/no-rex-bin"
mkdir -p "$no_rex_bin"
for tool in uname sysctl git; do ln -s "$fake_bin/$tool" "$no_rex_bin/$tool"; done
no_git_bin="$work/no-git-bin"
mkdir -p "$no_git_bin"
for tool in uname sysctl rex; do ln -s "$fake_bin/$tool" "$no_git_bin/$tool"; done

case_no=0
# run <fake-bin-dir> [VAR=value ...]: runs install.sh in a clean environment,
# leaving its output in $out, its status in $status and the install directory
# in $dest. TMPDIR is a fresh directory so leftovers can be checked.
run() {
    bin=$1
    shift
    case_no=$((case_no + 1))
    home="$work/home-$case_no"
    dest="$work/dest-$case_no"
    tmpdir="$work/tmp-$case_no"
    mkdir -p "$home" "$tmpdir"
    status=0
    out=$(env -i HOME="$home" TMPDIR="$tmpdir" PATH="$bin:$real_bin" \
        FAKE_OS=Darwin FAKE_ARCH=arm64 FAKE_ARM64=1 \
        KITCHN_RELEASE_URL="file://$release" KITCHN_INSTALL_DIR="$dest" \
        "$@" /bin/sh "$script" 2>&1) || status=$?
}

installed() { [ -x "$dest/kitchn" ] && [ "$("$dest/kitchn")" = "$1" ]; }
contains() { case "$out" in *"$1"*) return 0 ;; *) return 1 ;; esac; }
temp_cleaned() { [ -z "$(ls -A "$tmpdir")" ]; }
show() { printf '%s\n' "$out" | sed 's/^/      | /'; }

run "$fake_bin"
if [ "$status" -eq 0 ] && installed aarch64-apple-darwin && temp_cleaned &&
    contains "Installed kitchn $version" && contains "is not on your PATH" &&
    contains "Neither claude nor codex" && contains "kitchn setup"; then
    pass "Apple Silicon gets the aarch64 archive, installed to KITCHN_INSTALL_DIR"
else
    fail "Apple Silicon gets the aarch64 archive (status $status)"
    show
fi

run "$fake_bin" FAKE_ARCH=x86_64
if [ "$status" -eq 0 ] && installed aarch64-apple-darwin; then
    pass "Apple Silicon under Rosetta still gets the aarch64 archive"
else
    fail "Apple Silicon under Rosetta still gets the aarch64 archive (status $status)"
    show
fi

run "$fake_bin" FAKE_ARCH=x86_64 FAKE_ARM64=
if [ "$status" -eq 0 ] && installed x86_64-apple-darwin && temp_cleaned; then
    pass "Intel gets the x86_64 archive"
else
    fail "Intel gets the x86_64 archive (status $status)"
    show
fi

run "$fake_bin" FAKE_ARCH=x86_64 FAKE_ARM64=0
if [ "$status" -eq 0 ] && installed x86_64-apple-darwin; then
    pass "hw.optional.arm64 = 0 means Intel"
else
    fail "hw.optional.arm64 = 0 means Intel (status $status)"
    show
fi

run "$fake_bin" KITCHN_RELEASE_URL="file://$bad"
if [ "$status" -ne 0 ] && [ ! -e "$dest/kitchn" ] && temp_cleaned &&
    contains "checksum mismatch"; then
    pass "a bad checksum installs nothing"
else
    fail "a bad checksum installs nothing (status $status)"
    show
fi

run "$no_rex_bin"
if [ "$status" -ne 0 ] && [ ! -e "$dest" ] && contains "Rex not found"; then
    pass "a missing Rex stops before downloading"
else
    fail "a missing Rex stops before downloading (status $status)"
    show
fi

run "$no_git_bin"
if [ "$status" -ne 0 ] && [ ! -e "$dest" ] && contains "git not found"; then
    pass "a missing git stops before downloading"
else
    fail "a missing git stops before downloading (status $status)"
    show
fi

run "$fake_bin" FAKE_OS=Linux
if [ "$status" -ne 0 ] && [ ! -e "$dest" ] && contains "macOS only"; then
    pass "anything but macOS is refused"
else
    fail "anything but macOS is refused (status $status)"
    show
fi

run "$fake_bin" KITCHN_VERSION="v$version"
if [ "$status" -eq 0 ] && installed aarch64-apple-darwin; then
    pass "KITCHN_VERSION with a leading v picks that version"
else
    fail "KITCHN_VERSION with a leading v picks that version (status $status)"
    show
fi

run "$fake_bin" KITCHN_VERSION=1.0.0
if [ "$status" -ne 0 ] && [ ! -e "$dest/kitchn" ] && contains "no archive for aarch64-apple-darwin at version 1.0.0"; then
    pass "a KITCHN_VERSION the release lacks installs nothing"
else
    fail "a KITCHN_VERSION the release lacks installs nothing (status $status)"
    show
fi

run "$fake_bin" KITCHN_RELEASE_URL="file://$work/missing"
if [ "$status" -ne 0 ] && [ ! -e "$dest/kitchn" ] && temp_cleaned &&
    contains "could not download"; then
    pass "an unreachable release installs nothing"
else
    fail "an unreachable release installs nothing (status $status)"
    show
fi

run "$fake_bin" PATH="$fake_bin:$real_bin:$work/dest-$((case_no + 1))"
if [ "$status" -eq 0 ] && ! contains "is not on your PATH"; then
    pass "no PATH advice when the install directory is on PATH"
else
    fail "no PATH advice when the install directory is on PATH (status $status)"
    show
fi

run "$claude_bin"
if [ "$status" -eq 0 ] && installed aarch64-apple-darwin && ! contains "Neither claude nor codex"; then
    pass "no agent warning when claude is found"
else
    fail "no agent warning when claude is found (status $status)"
    show
fi

run "$no_rex_bin" REX_BIN="$fake_bin/rex"
if [ "$status" -eq 0 ] && installed aarch64-apple-darwin; then
    pass "an executable REX_BIN counts as Rex"
else
    fail "an executable REX_BIN counts as Rex (status $status)"
    show
fi

run "$fake_bin" REX_BIN=rex
if [ "$status" -eq 0 ] && installed aarch64-apple-darwin; then
    pass "a REX_BIN naming a program on PATH counts as Rex"
else
    fail "a REX_BIN naming a program on PATH counts as Rex (status $status)"
    show
fi

run "$no_rex_bin" REX_BIN=rex
if [ "$status" -ne 0 ] && [ ! -e "$dest" ] && contains "REX_BIN=rex is not an executable file or a program on PATH"; then
    pass "a REX_BIN naming no program on PATH stops, naming it"
else
    fail "a REX_BIN naming no program on PATH stops, naming it (status $status)"
    show
fi

run "$fake_bin" REX_BIN="$not_executable"
if [ "$status" -ne 0 ] && [ ! -e "$dest" ] && contains "REX_BIN=$not_executable is not an executable file"; then
    pass "a REX_BIN that is not executable stops, even with rex on PATH"
else
    fail "a REX_BIN that is not executable stops, even with rex on PATH (status $status)"
    show
fi

run "$fake_bin" REX_BIN="$work/no-such-rex"
if [ "$status" -ne 0 ] && [ ! -e "$dest" ] && contains "REX_BIN=$work/no-such-rex is not an executable file"; then
    pass "a REX_BIN that does not exist stops, naming it"
else
    fail "a REX_BIN that does not exist stops, naming it (status $status)"
    show
fi

next_dest="$work/dest-$((case_no + 1))"
mkdir -p "$next_dest/kitchn"
run "$fake_bin"
if [ "$status" -ne 0 ] && [ -d "$dest/kitchn" ] && [ -z "$(ls -A "$dest/kitchn")" ] &&
    [ "$(ls -A "$dest")" = kitchn ] && contains "is a directory"; then
    pass "a directory at the install path is refused and left alone"
else
    fail "a directory at the install path is refused and left alone (status $status)"
    show
fi

next_dest="$work/dest-$((case_no + 1))"
mkdir -p "$next_dest" "$work/elsewhere"
ln -s "$work/elsewhere" "$next_dest/kitchn"
run "$fake_bin"
if [ "$status" -ne 0 ] && [ -z "$(ls -A "$work/elsewhere")" ] && contains "is a directory"; then
    pass "a link to a directory at the install path is refused"
else
    fail "a link to a directory at the install path is refused (status $status)"
    show
fi

run "$fake_bin" KITCHN_RELEASE_URL="file://$broken"
if [ "$status" -ne 0 ] && [ -z "$(ls -A "$dest" 2>/dev/null)" ] && temp_cleaned &&
    contains "does not run as kitchn $version; nothing was installed"; then
    pass "a binary that does not report the release's version is not installed"
else
    fail "a binary that does not report the release's version is not installed (status $status)"
    show
fi

next_dest="$work/dest-$((case_no + 1))"
mkdir -p "$next_dest"
printf '#!/bin/sh\necho old\n' > "$next_dest/kitchn"
chmod 755 "$next_dest/kitchn"
run "$fake_bin"
if [ "$status" -eq 0 ] && installed aarch64-apple-darwin && [ "$(ls -A "$dest")" = kitchn ]; then
    pass "an existing kitchn is replaced, with no staging file left"
else
    fail "an existing kitchn is replaced, with no staging file left (status $status)"
    show
fi

# curl | sh runs whatever arrived. Every cut before the last line must stop
# before the install starts.
whole=$script
script="$work/cut.sh"
lines=$(awk 'END { print NR }' "$whole")
cut=1
ran_at=
while [ "$cut" -lt "$lines" ]; do
    head -n "$cut" "$whole" > "$script"
    run "$fake_bin"
    if [ -e "$dest" ] || contains "Downloading"; then
        ran_at=$cut
        break
    fi
    cut=$((cut + 1))
done
script=$whole
if [ "$lines" -gt 1 ] && [ -z "$ran_at" ]; then
    pass "a script cut short at any line installs nothing"
else
    fail "a script cut short installs nothing (it ran when cut after line $ran_at)"
    show
fi

if [ "$failures" -ne 0 ]; then
    echo "install-test: $failures failed" >&2
    exit 1
fi
echo "install-test: all passed"
