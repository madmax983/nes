#!/usr/bin/env bash
# Profile-guided release build (PGO). See docs/adr/0007-pgo-release-builds.md.
#
#   scripts/pgo-build.sh [--target <triple>] [--keep-profile] -- <cargo build args...>
#
# 1. Builds nes-core's `profile_frames` example with LLVM instrumentation for
#    the host and runs it on the in-repo homebrew and sprite-stress ROMs.
# 2. Merges the raw profiles with the toolchain's llvm-profdata.
# 3. Runs `cargo build --release <args>` with `-Cprofile-use`, so every binary
#    that links nes-core gets the profile-optimized emulator core.
#
# LLVM matches profile records to functions by mangled symbol name, and the
# symbol hash of every crate depends on Cargo's feature unification and on the
# `--target` flag. So the instrumented build and the optimized build use the
# exact same cargo arguments (plus the trainer example in both); otherwise the
# profile silently matches nothing and the build is an ordinary release build.
# With `--target` the trainer is built for that target and must be runnable
# on this machine (the macOS x86_64 build runs it under Rosetta 2).
#
# Needs the llvm-tools rustup component (`rustup component add llvm-tools`).
set -euo pipefail

target=""
keep_profile=0
while [ $# -gt 0 ]; do
  case "$1" in
    --target) target="$2"; shift 2 ;;
    --keep-profile) keep_profile=1; shift ;;
    --) shift; break ;;
    *) echo "unknown option $1 (cargo build args go after --)" >&2; exit 2 ;;
  esac
done

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

# rustc on Windows needs native paths, not Git Bash /c/... paths.
native_path() {
  if command -v cygpath >/dev/null 2>&1; then cygpath -m "$1"; else printf '%s' "$1"; fi
}

host="$(rustc -vV | sed -n 's/^host: //p')"
sysroot="$(rustc --print sysroot)"
profdata="$sysroot/lib/rustlib/$host/bin/llvm-profdata"
[ -x "$profdata" ] || profdata="$profdata.exe"
if [ ! -x "$profdata" ]; then
  echo "llvm-profdata not found under $sysroot; run: rustup component add llvm-tools" >&2
  exit 1
fi

pgo_dir="$repo_root/target/pgo"
raw_dir="$pgo_dir/raw"
merged="$pgo_dir/merged.profdata"
rm -rf "$raw_dir"
mkdir -p "$raw_dir"

base_rustflags="${RUSTFLAGS:-}"

target_args=()
[ -n "$target" ] && target_args=(--target "$target")
# Same arguments for both builds; see the note at the top.
build_args=(--release "${target_args[@]}" "$@" -p nes-core --example profile_frames)

echo "==> PGO: instrumented build"
RUSTFLAGS="$base_rustflags -Cprofile-generate=$(native_path "$raw_dir")" \
  CARGO_TARGET_DIR="$pgo_dir/gen-target" \
  cargo build "${build_args[@]}"

trainer="$pgo_dir/gen-target/${target:+$target/}release/examples/profile_frames"
[ -x "$trainer" ] || trainer="$trainer.exe"
# Build scripts are instrumented too and drop their own profiles while the
# instrumented build runs; only the trainer's runs matter.
rm -rf "$raw_dir"
mkdir -p "$raw_dir"

# Echo the run's output to stderr (Git Bash on Windows has no /dev/stderr for
# tee) and print just its output fingerprint.
fingerprint() {
  local out
  out="$("$@")"
  printf '%s\n' "$out" >&2
  printf '%s\n' "$out" | sed -n 's/.*output \([0-9a-f]*\)$/\1/p'
}

echo "==> PGO: training"
train_homebrew="$(fingerprint "$trainer" 1200)"
train_stress="$(fingerprint "$trainer" 1200 roms/homebrew/sprite_stress.nes)"

"$profdata" merge -o "$merged" "$raw_dir"
echo "==> PGO: merged profile $(wc -c < "$merged") bytes"

echo "==> PGO: optimized build"
RUSTFLAGS="$base_rustflags -Cprofile-use=$(native_path "$merged")" \
  cargo build "${build_args[@]}"

# PGO must not change behavior: the optimized trainer has to reproduce the
# instrumented run's output fingerprint exactly.
optimized="target/${target:+$target/}release/examples/profile_frames"
[ -x "$optimized" ] || optimized="$optimized.exe"
echo "==> PGO: checking optimized output matches"
opt_homebrew="$(fingerprint "$optimized" 1200)"
opt_stress="$(fingerprint "$optimized" 1200 roms/homebrew/sprite_stress.nes)"
if [ -z "$train_homebrew" ] || [ "$train_homebrew" != "$opt_homebrew" ] \
  || [ "$train_stress" != "$opt_stress" ]; then
  echo "PGO build changed emulator output ($train_homebrew/$train_stress -> $opt_homebrew/$opt_stress)" >&2
  exit 1
fi

if [ "$keep_profile" -eq 0 ]; then
  rm -rf "$raw_dir" "$pgo_dir/gen-target"
fi
