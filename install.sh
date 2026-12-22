#!/bin/sh
# Install the kitchn command-line tool on macOS from a GitHub release.
#
#   curl -fsSL https://getkitchn.com/install.sh | sh
#
# Settings, all optional:
#   KITCHN_VERSION       release to install, such as 0.0.1 (default: the latest)
#   KITCHN_INSTALL_DIR   where to put kitchn (default: ~/.local/bin)
#   KITCHN_RELEASE_URL   base URL holding the release assets and SHA256SUMS
#                        (default: the GitHub release for KITCHN_VERSION)
#
# The script writes only the kitchn binary into the install directory, and
# a temporary directory that it removes on exit. It never uses sudo.

set -eu

repo_url="https://github.com/lemarier/kitchn"

say() {
    printf '%s\n' "$*"
}

fail() {
    printf 'kitchn install: %s\n' "$*" >&2
    exit 1
}

# Everything runs from main, called on the last line: a download cut short
# (curl | sh runs what arrives) defines functions and changes nothing.
main() {
    if [ "$(uname -s)" != Darwin ]; then
        fail "kitchn's install script supports macOS only. On other systems, build from source: $repo_url#readme"
    fi

    # hw.optional.arm64 is 1 on Apple Silicon, also when this shell runs under
    # Rosetta and uname -m says x86_64.
    if [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then
        target=aarch64-apple-darwin
    else
        arch=$(uname -m)
        case "$arch" in
            x86_64) target=x86_64-apple-darwin ;;
            arm64) target=aarch64-apple-darwin ;;
            *) fail "unsupported processor: $arch" ;;
        esac
    fi

    # Required tools: stop before downloading anything if one is missing.
    missing=0
    # kitchn uses REX_BIN whenever it is set, so a bad one is an error even
    # when rex is on PATH.
    rex_found() {
        command -v rex >/dev/null 2>&1 && return 0
        [ -f "$HOME/Library/Application Support/com.superlogical.rex/RexServer/Versions/Current/Rex Server.app/Contents/MacOS/rex" ]
    }
    if [ -n "${REX_BIN:-}" ]; then
        # A bare name is looked up on PATH, as kitchn runs it; a path is used
        # as written.
        case $REX_BIN in
            */*) rex_bin=$REX_BIN ;;
            *) rex_bin=$(command -v "$REX_BIN" 2>/dev/null || true) ;;
        esac
        if [ -z "$rex_bin" ] || [ ! -f "$rex_bin" ] || [ ! -x "$rex_bin" ]; then
            say "✗ REX_BIN=$REX_BIN is not an executable file or a program on PATH. Point it at Rex's rex program, or unset it." >&2
            missing=1
        fi
    elif ! rex_found; then
        say "✗ Rex not found. kitchn runs its agents in Rex tabs: install the Rex terminal app, open it once, then run this again." >&2
        missing=1
    fi
    git_path=$(command -v git 2>/dev/null || true)
    # /usr/bin/git is a stub until the Command Line Tools are installed.
    if [ -z "$git_path" ] || { [ "$git_path" = /usr/bin/git ] && ! xcode-select -p >/dev/null 2>&1; }; then
        say "✗ git not found. Install it with: xcode-select --install" >&2
        missing=1
    fi
    if [ "$missing" -ne 0 ]; then
        fail "install the missing tools above, then run this script again"
    fi

    install_dir=${KITCHN_INSTALL_DIR:-$HOME/.local/bin}
    # -d follows symlinks, so this also refuses a link to a directory, which a
    # rename would otherwise move kitchn into.
    if [ -d "$install_dir/kitchn" ]; then
        fail "$install_dir/kitchn is a directory (or a link to one); move it away or set KITCHN_INSTALL_DIR"
    fi

    for tool in curl shasum tar; do
        command -v "$tool" >/dev/null 2>&1 || fail "$tool not found; it ships with macOS"
    done

    version=${KITCHN_VERSION:-}
    version=${version#v}
    case "$version" in
        *[!0-9A-Za-z.+-]*) fail "KITCHN_VERSION is not a version: $version" ;;
    esac
    if [ -n "${KITCHN_RELEASE_URL:-}" ]; then
        base_url=${KITCHN_RELEASE_URL%/}
    elif [ -n "$version" ]; then
        base_url="$repo_url/releases/download/v$version"
    else
        base_url="$repo_url/releases/latest/download"
    fi

    staged=
    tmp=$(mktemp -d "${TMPDIR:-/tmp}/kitchn-install.XXXXXX")
    trap 'rm -rf "$tmp"; [ -z "$staged" ] || rm -f "$staged"' EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM

    say "Downloading kitchn for $target from $base_url"
    curl -fsSL "$base_url/SHA256SUMS" -o "$tmp/SHA256SUMS" ||
        fail "could not download $base_url/SHA256SUMS"

    # SHA256SUMS names each archive, so the latest release needs no API call to
    # learn its version. Lines are "<sha256>  kitchn-<version>-<target>.tar.gz".
    if [ -n "$version" ]; then
        asset="kitchn-$version-$target.tar.gz"
        line=$(awk -v a="$asset" '$2 == a' "$tmp/SHA256SUMS")
    else
        line=$(awk -v t="-$target.tar.gz" '$2 ~ /^kitchn-/ && substr($2, length($2) - length(t) + 1) == t' "$tmp/SHA256SUMS")
    fi
    case "$line" in
        "") fail "the release has no archive for $target${version:+ at version $version}" ;;
        *"
"*) fail "the release lists more than one archive for $target" ;;
    esac
    expected=${line%% *}
    asset=${line##* }
    case "$asset" in
        kitchn-*-"$target".tar.gz) ;;
        *) fail "unexpected archive name in SHA256SUMS: $asset" ;;
    esac
    version=${asset#kitchn-}
    version=${version%-"$target".tar.gz}
    case "$expected" in
        *[!0-9a-f]*) fail "SHA256SUMS has a malformed checksum for $asset" ;;
    esac
    [ "${#expected}" -eq 64 ] || fail "SHA256SUMS has a malformed checksum for $asset"

    curl -fsSL "$base_url/$asset" -o "$tmp/$asset" || fail "could not download $base_url/$asset"
    actual=$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')
    if [ "$actual" != "$expected" ]; then
        fail "checksum mismatch for $asset: expected $expected, got $actual. Nothing was installed."
    fi

    mkdir "$tmp/unpack"
    tar -xzf "$tmp/$asset" -C "$tmp/unpack"
    binary="$tmp/unpack/kitchn-$version-$target/kitchn"
    [ -f "$binary" ] || fail "$asset does not contain kitchn-$version-$target/kitchn"

    mkdir -p "$install_dir"
    # Copy next to the destination, check that it runs as this version, then
    # rename, so kitchn is never left half-written or replaced by a bad copy.
    staged=$(mktemp "$install_dir/.kitchn.XXXXXX")
    cp "$binary" "$staged"
    chmod 755 "$staged"
    check_version() {
        out=$("$1" --version 2>/dev/null) || out=
        [ "$out" = "kitchn $version" ] ||
            fail "$2 (kitchn --version said: ${out:-nothing})"
    }
    check_version "$staged" "the downloaded kitchn does not run as kitchn $version; nothing was installed"
    mv -f "$staged" "$install_dir/kitchn"
    staged=
    if [ ! -f "$install_dir/kitchn" ] || [ ! -x "$install_dir/kitchn" ]; then
        fail "$install_dir/kitchn is not an executable file after installing"
    fi
    check_version "$install_dir/kitchn" "$install_dir/kitchn does not run as kitchn $version after installing"
    say "✓ Installed kitchn $version to $install_dir/kitchn"

    case ":$PATH:" in
        *":$install_dir:"*) ;;
        *)
            say ""
            say "$install_dir is not on your PATH. Add it, then open a new terminal:"
            say "  echo 'export PATH=\"$install_dir:\$PATH\"' >> ~/.zshrc"
            ;;
    esac

    # Agents: kitchn needs Claude Code or Codex.
    if ! command -v claude >/dev/null 2>&1 && ! command -v codex >/dev/null 2>&1; then
        say ""
        say "! Neither claude nor codex was found. kitchn's agents need Claude Code:"
        say "  https://claude.com/claude-code (Codex, optional, for inspections: https://github.com/openai/codex)"
    fi

    say ""
    say "Optional, for where your code lives:"
    if command -v gh >/dev/null 2>&1; then say "  ✓ gh (GitHub)"; else say "  · gh (GitHub): brew install gh"; fi
    if command -v glab >/dev/null 2>&1; then say "  ✓ glab (GitLab)"; else say "  · glab (GitLab): brew install glab"; fi
    if command -v az >/dev/null 2>&1; then say "  ✓ az (Azure DevOps)"; else say "  · az (Azure DevOps): brew install azure-cli && az extension add --name azure-devops"; fi

    say ""
    say "Next steps:"
    say "  1. kitchn setup              (in a Rex tab)"
    say "  2. cd <your project> && kitchn new"
}

main "$@"
