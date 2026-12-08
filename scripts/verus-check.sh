#!/usr/bin/env bash
# Verify every Verus proof file in crates/nes-proof/src.
#
# Every `*.rs` file there except `lib.rs` is a standalone Verus crate root, so
# new proofs are picked up without editing this script. Fails if Verus is
# missing (CI must never silently skip proofs) or if any proof fails.
#
# Usage: scripts/verus-check.sh [path/to/verus]
set -euo pipefail

verus="${1:-${VERUS:-verus}}"
if ! command -v "$verus" >/dev/null 2>&1; then
    echo "error: Verus not found (looked for '$verus'). Set VERUS or pass the path." >&2
    exit 1
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
proof_dir="$repo_root/crates/nes-proof/src"

failed=()
checked=0
for file in "$proof_dir"/*.rs; do
    [[ "$(basename "$file")" == "lib.rs" ]] && continue
    checked=$((checked + 1))
    echo "::group::[verus] $(basename "$file")"
    if "$verus" "$file"; then
        echo "::endgroup::"
    else
        echo "::endgroup::"
        echo "::error file=crates/nes-proof/src/$(basename "$file")::Verus verification failed"
        failed+=("$(basename "$file")")
    fi
done

if [[ "$checked" -eq 0 ]]; then
    echo "error: no proof files found in $proof_dir" >&2
    exit 1
fi

if [[ "${#failed[@]}" -ne 0 ]]; then
    echo "Verus failed on ${#failed[@]} of $checked file(s): ${failed[*]}" >&2
    exit 1
fi

echo "All $checked Verus proof files verified."
