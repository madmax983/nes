# NES Emulator (Proof-Forward + MCP-First)

This repository hosts a Rust NES emulator workspace focused on systems learning, deterministic behavior, and strong correctness checks.

## Workspace

- `crates/nes-core`: deterministic emulation core, command/query API, and stable TAS movie/recorder primitives.
- `crates/nes-mcp`: MCP tool surface mapped to core APIs.
- `crates/nes-desktop`: desktop input bridge and runtime adapter.
- `crates/nes-tui`: terminal (`ratatui`) runtime adapter.
- `crates/nes-web`: browser input bridge and runtime adapter.
- `crates/nes-proof`: Verus proof specs and lemmas.
- `crates/nes-test-harness`: replay + ROM gate tests.
- `crates/nes-netplay`: rollback netcode engine + relay protocol types.
- `crates/nes-relay`: room relay server for internet netplay sessions.
- `crates/nes-ai`: Burn-based training/eval stack for snapshot-start control tasks with TAS replay artifacts.

## Edge builds

Every push to `trunk` publishes prebuilt binaries (`nes-desktop`, `nes-tui`, `nes-mcp`, `nes-relay`) for Linux x86_64, Windows x86_64 and macOS (arm64 and x86_64) to the rolling [`edge` pre-release](https://github.com/madmax983/nes/releases/tag/edge), with a `SHA256SUMS.txt` to verify them. They are unsigned development builds; on macOS clear the quarantine flag with `xattr -d com.apple.quarantine <binary>`. The workflow lives in `.github/workflows/edge-release.yml`.

## v0 Quality Gates

`v0` is considered complete only when all are true:
- Playable behavior on desktop and web.
- ROM credibility targets pass (nestest + blargg suites as configured).
- MCP/core parity tests pass.
- Required Verus proofs pass.

## Verification Commands

Every CI job is a `cargo xtask` command (see `xtask/` and
`docs/adr/0015-ci-as-cargo-xtask.md`), so the same commands work on Windows
and Linux:

```powershell
cargo xtask ci              # fmt check + clippy -D warnings + tests (the Windows job)
cargo xtask fmt --fix       # format instead of check
cargo xtask verus check     # every proof; finds verus via --verus, $VERUS, PATH or ~/verus/
cargo xtask no-std          # nes-core for riscv32imc-unknown-none-elf, with and without `tas`
cargo xtask coverage        # lcov.info, the format CI uploads (needs cargo-llvm-cov)
cargo xtask pgo-build -- -p nes-core   # PGO release build (needs the llvm-tools component)
cargo xtask esp32s3 host-gates         # fmt of all three workspaces + nes-core/nes-embassy tests
cargo xtask esp32s3 boot --qemu <qemu-system-xtensa>   # ESP32-S3 firmware boot in QEMU
cargo xtask --help          # everything else (edge release, Verus/QEMU installers)
```

CI verifies every file in `crates/nes-proof/src` (except `lib.rs`) on Linux
with a pinned Verus release (`VERUS_TAG` in `xtask/src/pins.rs`, installed by
`cargo xtask verus install`). A proof failure fails the build. New proof files
are picked up automatically.

## Runtime And ROM Config

Runtime and ROM paths are configured through `nes.toml` at the workspace root.
Netplay settings are configured in `[netplay]` (see `nes.example.toml`).

Desktop/TUI launch commands:

First, copy the example configuration:

```powershell
cp nes.example.toml nes.toml
```

Then, launch the emulator:

```powershell
cargo run -p nes-desktop --release -- ./roms/homebrew/homebrew.nes
cargo run -p nes-desktop --release -- --config ./nes.toml
cargo run -p nes-tui -- --config ./nes.toml
```

RTA mode (speedrunner-focused):

```powershell
# Strict RTA mode (auto-select profile by ROM hash)
cargo run -p nes-desktop --release -- --rta --rta-profiles-dir ./config/rta/profiles ./roms/homebrew/homebrew.nes

# Pre-start manual profile override
cargo run -p nes-desktop --release -- --rta --rta-profile smb-any --rta-profiles-dir ./config/rta/profiles ./roms/homebrew/homebrew.nes

# Calibration mode -> writes draft profile/report
cargo run -p nes-desktop --release -- --rta --rta-calibrate --rta-profile smb-any --rta-profiles-dir ./config/rta/profiles ./roms/homebrew/homebrew.nes
```

RTA profile + artifacts:
- Profiles live in `config/rta/profiles/*.toml` (see `config/rta/profiles/smb-any.example.toml`).
- Finished runs always write `*.run.json` to `runs/rta` (override with `--rta-runs-dir`).
- Per-frame input logs are optional (`[logging].save_input_log = true`).
- Calibration mode writes `<id>.draft.toml` and `<id>.draft_report.json`; draft profiles are not used by strict auto-selection.
- Hotkeys: `F9` manual split, `F10` finish calibration run.

Rollback netplay (across-town) flow:

```powershell
# Terminal 1: relay server
cargo run -p nes-relay -- --bind 0.0.0.0:4545

# Terminal 2: player 1
cargo run -p nes-desktop --release -- --netplay --netplay-relay <relay-host>:4545 --netplay-room river-city --netplay-player 1 ./roms/homebrew/homebrew.nes

# Terminal 3: player 2
cargo run -p nes-desktop --release -- --netplay --netplay-relay <relay-host>:4545 --netplay-room river-city --netplay-player 2 ./roms/homebrew/homebrew.nes
```

Relay can inject controlled network faults for rollback testing:

```powershell
cargo run -p nes-relay --release -- --bind 0.0.0.0:4545 --latency-ms 45 --jitter-ms 12 --loss-pct 0 --reorder-pct 25
```

Desktop netplay metrics now include `net_rtt_ms`, `net_jitter_ms`, `net_rollbacks`, `net_max_rb`, `net_desyncs`, and adaptive `net_delay_frames`.

WebAssembly build:

```powershell
rustup target add wasm32-unknown-unknown
cargo build -p nes-web --target wasm32-unknown-unknown
```

Web demo build + local serve (Trunk):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File ./scripts/run_web_demo.ps1 -OpenBrowser
```

Web host ROM persistence:
- Uploaded ROMs are stored locally via IndexedDB for next launch.
- The last saved ROM auto-restores on startup.
- `Forget Saved ROM` clears the locally stored ROM bytes.

WASM path (web host -> core):

1. `web/index.html` declares the Rust artifact input (`../crates/nes-web/Cargo.toml`) for Trunk.
2. `crates/nes-web/Trunk.toml` sets the Trunk target to `../../web/index.html` and output to `../../web/dist`.
3. `web/app.js` imports `NesWebEmulator` from generated wasm glue and drives the browser loop.
4. `crates/nes-web/src/lib.rs` (`wasm-bindgen`) forwards JS calls to `WebRuntime`.
5. `crates/nes-web/src/runtime.rs` translates those calls into `nes_core::Command` execution and query reads.
6. `crates/nes-web/src/bridge.rs` maps DOM key codes to core button commands.

Desktop can optionally host MCP on the same live `NesCore` instance:

```powershell
cargo run -p nes-desktop --features mcp-host -- ./roms/homebrew/homebrew.nes --mcp-host --mcp-bind 127.0.0.1:6502
```

Desktop quicksave / quickload:
- `F5` writes a manual save state for the current ROM.
- `F8` loads that manual save state back.
- Save files live under `./savestates/<rom-stem>-<hash8>.state.json`.
- Manual save/load is blocked while netplay rollback is active.

Automation scripts:

```powershell
# Deterministic demo sequence + one capture
powershell -NoProfile -ExecutionPolicy Bypass -File ./scripts/mcp_play_demo.ps1

# Hybrid controller: macro segments + deterministic micro-control + savestate retries
powershell -NoProfile -ExecutionPolicy Bypass -File ./scripts/mcp_hybrid_autoplay.ps1
```

For in-process automation, `nes_core::tas` is now the stable foundation when `nes-core` is built with `--features tas`: it records run-length encoded per-frame controller movies, replays them deterministically against `NesCore`, and can export the legacy macro script format for existing MCP tooling. That gives search/planning work, including `nes-ai`, a structured input tape instead of a stringly experiment.

## AI Control Training

`nes-ai` trains from fixed save-state snapshots and writes replayable TAS artifacts.

```powershell
# 1. Prepare the fixed SMB 1-1 control snapshot (using the bundled homebrew ROM for demonstration)
cargo run -p nes-ai --bin prepare_smb_control -- `
  "./roms/homebrew/homebrew.nes" `
  ./crates/nes-ai/assets/bootstrap/smb_1_1_entry.tas.json `
  ./artifacts/ai/snapshots/smb-1-1-control.state.json
```

Then copy the example configuration:

```powershell
cp config/ai/profiles/smb-control.example.toml config/ai/profiles/smb-control.toml
```

```powershell
# 2. Train from the local profile
cargo run -p nes-ai --bin train_smb_control -- `
  ./config/ai/profiles/smb-control.toml `
  4 `
  ./artifacts/ai/checkpoints `
  ./artifacts/ai/eval

# 3. Evaluate a saved checkpoint base path (the recorder appends .mpk)
cargo run -p nes-ai --bin eval_smb_control -- `
  ./config/ai/profiles/smb-control.toml `
  ./artifacts/ai/checkpoints/policy-update-0002 `
  2 `
  ./artifacts/ai/eval
```

Evaluation writes `*.tas.json`, `*.run.json`, and when possible `*.macro.txt` so runs can be replayed either through `nes_core::tas` or the legacy macro tooling.

ROM harness tests read from:
- `roms.smb`
- `roms.nestest`
- `roms.blargg_cpu`
- `roms.bbbradsmith_audio_suite_dir` (directory containing the bbbradsmith `.nes` suite)
- `roms.bbbradsmith_audio_golden_dir` (directory containing `.s16le.pcm` reference captures)

ROM tests remain ignored by default until those files are present locally/CI.

Run ROM credibility tests (including ignored ROM suites) with:

```powershell
cargo test -p nes-test-harness -- --ignored
```

Run rollback reliability soak gate (deterministic 2-peer fault simulation):

```powershell
cargo test -p nes-test-harness --test netplay_rollback -- --nocapture
```

Run only the bbbradsmith audio checks:

```powershell
cargo test -p nes-test-harness --test rom_bbbradsmith_audio -- --ignored --nocapture
```

Generate/update golden PCM captures for supported mapper ROMs (0/1/2/4):

```powershell
cargo run -p nes-test-harness --bin bbbradsmith_golden_capture -- --config ./nes.toml
```

Force overwrite existing golden files:

```powershell
cargo run -p nes-test-harness --bin bbbradsmith_golden_capture -- --config ./nes.toml --force
```

## Homebrew ROM

Build the in-repo custom ROM (no external assembler required):

```powershell
cargo run -p nes-test-harness --bin build_homebrew_rom
```

Run it:

```powershell
cargo run -p nes-desktop --release -- ./roms/homebrew/homebrew.nes
```

Or build and run in one command:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File ./scripts/run_homebrew.ps1
```
