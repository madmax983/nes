#!/usr/bin/env bash
# Download a pinned Verus release for x86-64 Linux and install the Rust
# toolchain it requires. Prints the verus binary path to $GITHUB_ENV as VERUS
# when run in GitHub Actions.
#
# Usage: scripts/install-verus.sh <release-tag> <install-dir>
# Needs: gh (authenticated via GH_TOKEN), unzip, rustup.
set -euo pipefail

tag="${1:?release tag required, e.g. release/0.2025.11.05.1950}"
dest="${2:?install dir required}"

mkdir -p "$dest"
gh release download "$tag" --repo verus-lang/verus \
    --pattern '*x86-linux.zip' --dir "$dest" --clobber
unzip -q -o "$dest"/*x86-linux.zip -d "$dest"

verus="$(find "$dest" -type f -name verus -perm -u+x | head -n 1)"
if [[ -z "$verus" ]]; then
    echo "error: verus binary not found in release archive" >&2
    exit 1
fi

# Verus is built against a specific rustc; install it (it is reported by
# the bundled rust-toolchain file or by `verus --version` on a miss).
toolchain_file="$(dirname "$verus")/rust-toolchain.toml"
if [[ -f "$toolchain_file" ]]; then
    toolchain="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$toolchain_file")"
else
    toolchain="$("$verus" --version 2>&1 | grep -oE '[0-9]+\.[0-9]+\.[0-9]+-x86_64-unknown-linux-gnu' | head -n 1 || true)"
fi
if [[ -n "$toolchain" ]]; then
    echo "Installing Rust toolchain $toolchain for Verus"
    rustup toolchain install "$toolchain" --profile minimal
fi

"$verus" --version
if [[ -n "${GITHUB_ENV:-}" ]]; then
    echo "VERUS=$verus" >> "$GITHUB_ENV"
fi
