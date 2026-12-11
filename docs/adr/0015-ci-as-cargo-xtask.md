# ADR 0015: CI Jobs as `cargo xtask` Commands, Scripted with smop

**Date:** 2026-12-11
**Status:** Accepted
**Context:** `xtask/`, `.cargo/config.toml`, `.github/workflows/ci.yml`,
`.github/workflows/esp32s3-qemu.yml`, `.github/workflows/edge-release.yml`

---

## Context

CI logic was split across three languages. `ci.yml` and `esp32s3-qemu.yml`
held inline bash (a QEMU boot loop, a Python flash-image heredoc, `grep`
assertions); `edge-release.yml` held bash packaging and the `gh` release
calls; `scripts/` held `install-verus.sh`, `verus-check.sh`,
`verus-check.ps1` (a second copy of the proof loop for Windows) and
`pgo-build.sh`; `run-qemu-s3.sh` was a third copy of the QEMU boot test.
Most of it could only run on a GitHub runner, the Windows developer machine
could run none of the bash, and the copies drifted (the local QEMU script
checked a different exit-status rule than CI).

## Decision

Every CI job is a subcommand of a `cargo xtask` binary, a workspace member
at `xtask/`, and the workflows keep only what has to be an action:
checkout, toolchain setup, cache, artifact upload/download and the Codecov
upload.

```mermaid
flowchart LR
  subgraph Workflows
    ci[ci.yml] --> fmt & clippy & test & nostd[no-std] & cov[coverage] & verus
    esp[esp32s3-qemu.yml] --> hg[esp32s3 host-gates] & boot[esp32s3 boot]
    edge[edge-release.yml] --> eb[edge build] & sums[edge checksums] & pub[edge publish]
  end
  eb --> pgo[pgo-build]
  subgraph xtask
    fmt & clippy & test & nostd & cov & verus & hg & boot & eb & sums & pub & pgo
  end
  xtask --> smop["smop: sh, fs, path, hash, cli, script"]
```

| Job | Command |
|-----|---------|
| Windows checks | `cargo xtask fmt`, `clippy`, `test` (or `cargo xtask ci`) |
| no_std | `cargo xtask no-std` |
| coverage | `cargo xtask coverage` |
| Verus | `cargo xtask verus install --dest <dir>`, `cargo xtask verus check` |
| ESP32-S3 | `cargo xtask esp32s3 host-gates`, `install-qemu`, `boot` |
| Edge release | `cargo xtask edge build --target <t>`, `checksums`, `publish` |
| PGO | `cargo xtask pgo-build [--target <t>] -- <cargo args>` |
| apt packages | `cargo xtask install-deps desktop|qemu` |

Scripting uses [smop](https://crates.io/crates/smop) 0.4 with only the
`sh`, `fs`, `path`, `hash`, `cli` and `script` features. `sh::cargo()`
honours `$CARGO`, `.echo()` prints each command before it runs, and a failed
command's error names the command line and exit code; `script::main` turns
that into the process exit code. `cli` re-exports clap for the argument
parser, `hash` replaces `sha256sum`.

Details that matter:

- **Own target dir.** The alias is
  `run --package xtask --target-dir target/xtask`. On Windows a running
  `.exe` can't be overwritten, and `cargo xtask test` runs
  `cargo test --workspace`, which would otherwise rebuild `xtask.exe` under
  different feature unification while it runs.
- **Pins in one place.** `xtask/src/pins.rs` holds the Verus release and the
  Espressif QEMU release, so local runs use what CI uses. The Xtensa Rust
  pin (1.97.0.0) stays in `esp32s3-qemu.yml` because the toolchain action
  installs it before any xtask runs.
- **`cargo +esp`, not `$CARGO`.** The firmware build calls the rustup proxy
  (`cargo +esp`); `$CARGO` is the host toolchain's own cargo and ignores
  `+toolchain`. The ESP32-S3 workflow runs xtask as `cargo +stable xtask`
  because the Xtensa action makes `esp` the default toolchain.
- **Publishing guards itself.** `edge publish` refuses to run outside
  GitHub Actions, for pull requests, or for any ref but trunk, on top of the
  workflow's `if:`.
- **Workflows that dry-run on PRs watch `xtask/**`.** `edge-release.yml`
  and `esp32s3-qemu.yml` path filters include `xtask/**`, since their logic
  now lives there.
- **Archives still use `tar` and `7z`.** `smop::archive::create_tar_gz`
  archives a directory's contents without the top-level directory, which
  would change the release layout (`nes-edge-<target>/...`), and its zip
  writer builds entry names from the OS path, so the external tools stay.

Removed: `scripts/install-verus.sh`, `scripts/verus-check.sh`,
`scripts/verus-check.ps1`, `scripts/pgo-build.sh`, `run-qemu-s3.sh`. The
PowerShell demo launchers in `scripts/` are developer tools, not CI, and
stay.

## Consequences

- Every job runs locally with the same command on Windows and Linux (jobs
  that need Linux-only tools, such as Verus install or QEMU, say so).
- CI logic is Rust: clippy pedantic/nursery, and unit tests for the parts
  that can be tested without the real tools (flash image, serial-log
  assertions, the QEMU wait loop and Verus loop against stand-in scripts,
  release staging, fingerprint and checksum parsing, argument lists).
- xtask is excluded from the coverage report (`cargo xtask coverage`
  passes `--exclude xtask`). Unit tests, with stand-in `verus`, QEMU and
  `nes-relay` scripts on Unix, cover about 60% of its lines; the rest calls
  cargo, gh, rustup, esptool and QEMU, which only CI's own runs of each job
  exercise. Counting it would hold the workspace's 90% gate hostage to
  mocking cargo. Every workflow that runs xtask code watches `xtask/**`.
- Each workflow job compiles xtask first (about 15 s cold, cached after).
- The workspace gains smop and its small dependency set (clap derive,
  `which`, `shellexpand`, `sha2`).
- The local QEMU script's machine-specific setup (`export-esp.sh`,
  `LD_LIBRARY_PATH` for a local QEMU build) is no longer scripted: set it
  in the shell, then run `cargo xtask esp32s3 boot --qemu <path> --offline`.
