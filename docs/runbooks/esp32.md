# Runbook: run the emulator on an ESP32-S3

This is the procedure for the first real-hardware test of the reference
firmware in `crates/nes-embassy/firmware/esp32-s3`. Until now the firmware
has only booted in Espressif's QEMU fork (`.github/workflows/esp32s3-qemu.yml`).

Status of each step, so you know what has been checked and what has not:

| Step | Status |
|---|---|
| Toolchain install (Xtensa Rust 1.97.0.0 + `xtensa-esp-elf` GCC) | Verified on Linux (cloud), 2026-12-11. Windows steps follow espup's docs, not run. |
| `cargo +esp build --release` (real-hardware build) | Verified on Linux. Before 2026-12-11 this build did **not link** (see Troubleshooting); fixed in the same PR as this runbook. |
| `cargo +esp build --release --features psram` | Verified to build. Not run on a chip. |
| `espflash save-image` accepts the image (espflash 4.7.0) | Verified. |
| Flashing, boot, display, buttons, audio on a real board | **Never done.** This runbook is that test. |

Everything under "Expected result" is what the code says should happen, not
something anyone has seen on hardware yet.

## 1. Hardware

### Board

Any ESP32-S3 board works. The firmware targets the S3 only (`xtensa-esp32s3-none-elf`);
an original ESP32, S2, C3 or C6 will not run it.

Recommended: **ESP32-S3-DevKitC-1-N8R8** (8 MB flash, 8 MB octal PSRAM), or N16R8.

- **Flash**: 4 MB is enough. The release image is ~456 KB of the 4 MB app partition
  espflash creates by default.
- **PSRAM**: optional for the bundled ROM. Internal heap is 328 KiB
  (256 KiB main region + 72 KiB reclaimed from the bootloader), which fits
  NROM-class games. The core copies the cartridge into heap, so bigger banked
  games (MMC1/MMC3 with 128 KiB+ PRG) need the `psram` feature and a board with
  PSRAM. PSRAM mode (quad/octal) is auto-detected by esp-hal.
- **Two USB ports**: the DevKitC-1 has a `UART` port (USB-to-UART bridge on
  GPIO43/44) and a `USB` port (native USB-Serial-JTAG). **Use the `UART` port.**
  The firmware logs to UART0 (`esp-println` with the `uart` feature, so the
  same log works in QEMU). On the `USB` port you can flash, but you will see no
  log after boot.

### Peripherals and wiring

The pin map lives in `crates/nes-embassy/firmware/esp32-s3/src/board.rs`. It is
the only file to edit if your board differs. None of these pins collide with
the octal PSRAM (GPIO33-37), the UART0 console (GPIO43/44) or native USB (GPIO19/20).

**Display**: ST7789 240x240 SPI panel (the common 1.3"/1.54" modules). ILI9341
320x240 also works after editing `src/display.rs` and `board.rs`.

| Panel pin | GPIO |
|---|---|
| SCL / SCK | 12 |
| SDA / MOSI | 11 |
| CS | 10 |
| DC | 9 |
| RES / RST | 14 |
| BLK / BL | 15 (driven high) |
| VCC | 3V3 |
| GND | GND |

SPI runs at 40 MHz (`LCD_SPI_HZ`). The 256-wide NES picture is center-cropped
to 240 (8 px of overscan per side). `DISP_Y_OFFSET = 80` is set for 240x240
modules that sit in a 240x320 controller window. If the picture is shifted or
wraps, set it to `0`.

**Buttons**: 8 momentary switches, each between the GPIO and GND. Internal
pull-ups are enabled, so no resistors are needed.

| Button | GPIO |
|---|---|
| A | 4 |
| B | 5 |
| Select | 6 |
| Start | 7 |
| Up | 16 |
| Down | 17 |
| Left | 18 |
| Right | 8 |

**Audio** (optional): an I2S DAC or amp that accepts 16-bit Philips I2S at
44.1 kHz stereo, for example a MAX98357A breakout or a PCM5102A board.

| DAC pin | GPIO |
|---|---|
| BCLK | 1 |
| LRC / WS / LCK | 2 |
| DIN | 3 |
| VIN / VCC | 3V3 or 5V per the breakout |
| GND | GND |

With nothing on the I2S pins the firmware still runs: the DMA transfer goes
out to unconnected pins. Audio pacing still holds the loop to real time.

**Minimum for a first test**: just the board on the `UART` port. With no
display wired, the SPI writes go nowhere, but the serial log still proves boot,
ROM load and the frame loop. Add the display next, then buttons, then audio.

## 2. Toolchain (Windows)

Pin the Xtensa toolchain to **1.97.0.0**. 1.100.0.0 (2026-12-09) breaks
esp-hal 1.2's link (`dangerous relocation: l32r: literal placed after use`).
CI uses the same pin.

You need a normal Rust install (rustup + MSVC build tools) first.

```powershell
# 1. espup: installs the Espressif Rust fork and the Xtensa GCC linker
cargo install espup --locked
espup install --targets esp32s3 --toolchain-version 1.97.0.0
```

If espup fails with "rate limit exceeded", set a GitHub token first:
`$env:GITHUB_TOKEN = "<a personal access token>"`.

On Windows espup sets `PATH` (adds the `xtensa-esp-elf` GCC) and `LIBCLANG_PATH`
in your user environment and also writes `%USERPROFILE%\export-esp.ps1`.
**Open a new terminal** afterwards, or run `. $HOME\export-esp.ps1` in the
current one.

```powershell
# 2. espflash 4.x: flasher + serial monitor
cargo install espflash --locked

# 3. check
rustc +esp --version              # rustc 1.97.0-nightly (...) (1.97.0.0)
xtensa-esp32s3-elf-gcc --version  # must be on PATH, it is the linker
espflash --version                # 4.x
```

**USB driver**: the DevKitC-1 `UART` port uses a Silicon Labs CP210x or a WCH
CH343 bridge, depending on the board revision. If no COM port shows up in
Device Manager, install that vendor's VCP driver.

On Linux/macOS the same commands work; after `espup install`, run
`. ~/export-esp.sh` in each shell. On Linux add yourself to the `dialout`
group for serial access.

## 3. Pick the ROM

The ROM is compiled into the firmware. There is no SD card or filesystem.
`src/rom.rs`:

```rust
pub const ROM: &[u8] = include_bytes!("../../../../../roms/homebrew/homebrew.nes");
```

For the first test, keep the bundled `roms/homebrew/homebrew.nes` (24 KiB NROM).
It is the ROM the QEMU CI boots.

To run something else, put the `.nes` file in `roms/` (or anywhere) and change
that path. The path is relative to `src/rom.rs`. Rebuild and reflash. Do not
commit commercial ROMs. Supported mappers are the ones in
`crates/nes-core/src/mapper/` (NROM, MMC1-5, UxROM, CNROM, AxROM, GxROM,
Color Dreams, Camerica, Namco 108, FME-7). Anything past NROM size wants `--features psram`.

## 4. Build

```powershell
cd crates\nes-embassy\firmware\esp32-s3
cargo +esp build --release                    # no PSRAM
# or
cargo +esp build --release --features psram   # board has PSRAM, large games
```

`+esp` matters: the firmware's `.cargo/config.toml` sets the target and
`build-std`, but not the toolchain. The first build compiles `core`/`alloc`
from source and takes a few minutes. Expect harmless warnings from the vendored
`serde_yaml` and a linker note about an RWX LOAD segment.

Output: `target\xtensa-esp32s3-none-elf\release\nes-esp32-s3`.

**Never** build real-hardware firmware with `--features qemu`. That skips the
SPI and I2S transfers and uses a QEMU-only linker script.

## 5. Flash and monitor

Plug the board in by its `UART` port. Find the port (`COM5` below) in Device Manager.

```powershell
espflash flash --chip esp32s3 --port COM5 --monitor `
  target\xtensa-esp32s3-none-elf\release\nes-esp32-s3
```

espflash writes its own ESP-IDF second-stage bootloader, a partition table and the app,
then opens the serial monitor (115200 baud). Press `Ctrl+C` to quit. To
reattach later without reflashing: `espflash monitor --port COM5`.

If espflash cannot connect, put the chip in download mode by hand: hold **BOOT**,
tap **RESET**, release **BOOT**, and run the command again. After flashing, tap
**RESET** to run.

## 6. Expected result

Serial log, in this order (these are the markers the QEMU CI asserts):

```
nes: boot
nes: rom loaded, 24592 bytes
nes: entering frame loop
NES_ESP32S3_BOOT_OK
nes: frame 60
nes: frame 120
...
```

- `nes: frame N` prints every 60 emulated frames. Measure speed from the
  timestamps: one line per second is full speed. The firmware README estimates
  **about half speed** on simple games (S3 at 240 MHz has ~4M cycles per frame
  and the core needs ~6.5M host cycles, plus ~24 ms of blocking SPI per frame).
  A line every ~2 s is a pass for this first test.
- Display: the homebrew ROM's picture, cropped to 240 wide.
- Buttons: the ROM responds to the pad.
- Audio: the APU output through the DAC.

What to record from the first run: board model and flash/PSRAM size, the serial
log, the seconds per 60 frames, and whether display, buttons and audio each work.

## 7. QEMU fallback (no board)

The same boot test CI runs. It needs Linux or WSL2: Espressif's QEMU fork is
downloaded as a Linux x86_64 build.

```sh
cd crates/nes-embassy/firmware/esp32-s3
NES_QEMU_APU_STUB=1 cargo +esp build --release --features qemu
pip install esptool
python3 -m esptool --chip esp32s3 elf2image --flash-mode dio --flash-freq 80m \
  --flash-size 4MB -o /tmp/nes-app.bin target/xtensa-esp32s3-none-elf/release/nes-esp32-s3
python3 -c "app=open('/tmp/nes-app.bin','rb').read(); f=bytearray(b'\xff'*(4<<20)); f[:len(app)]=app; open('/tmp/qemu_flash.bin','wb').write(f)"

# qemu-system-xtensa from https://github.com/espressif/qemu/releases
# (CI uses tag esp-develop-9.2.2-20260417; needs libslirp0 libsdl2-2.0-0 libpixman-1-0 libgcrypt20)
qemu-system-xtensa -nographic -machine esp32s3 \
  -drive file=/tmp/qemu_flash.bin,if=mtd,format=raw \
  -monitor none -serial file:/tmp/qemu_serial.log -no-reboot &
sleep 60; grep "nes:" /tmp/qemu_serial.log
```

The QEMU build is a different program: no RTOS, no display or audio transfers,
no APU mixer, a smaller heap and a RAM-only linker script. A pass in QEMU says
nothing about the display, buttons, audio, PSRAM or speed.

## 8. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| Link error `stack.x ... cannot move location counter backwards` | Statics overflow `dram_seg` (~334 KiB). The old single 320 KiB heap did this. Keep `HEAP_BYTES` at 256 KiB and put extra heap in `DRAM2_HEAP_BYTES` or PSRAM. |
| Link error `dangerous relocation: l32r: literal placed after use` | Toolchain 1.100.x. Run `espup install --toolchain-version 1.97.0.0` and build with `cargo +esp`. |
| `linker 'xtensa-esp32s3-elf-gcc' not found` | espup's PATH change isn't in this shell. Open a new terminal or run `. $HOME\export-esp.ps1`. |
| `error[E0463]: can't find crate for core` | Built without `+esp`, or the `rust-src` component is missing. Rerun `espup install ...`. |
| espflash: `app descriptor ... missing` | Firmware predates this runbook's PR, which added `esp_app_desc!()`. Pull trunk. (`--ignore-app-descriptor` gets past the check, but the bootloader may still refuse the image.) |
| espflash: `Failed to connect` / timeout | Wrong COM port, missing CP210x/CH343 driver, or a charge-only cable. Use the BOOT+RESET sequence above. |
| Flashes fine, monitor shows nothing | You are on the native `USB` port. Move to the `UART` port, or wire a 3.3 V USB-UART adapter to GPIO43 (TX) and GPIO44 (RX). |
| Log stops before `nes: boot` | Fault during `esp_hal::init`. Look for an `esp-backtrace` dump in the log and decode the addresses with `xtensa-esp32s3-elf-addr2line -e target/.../nes-esp32-s3 <addr>`. |
| `memory allocation failed` panic after `nes: boot` | Heap too small for the ROM. Rebuild with `--features psram` on a PSRAM board. |
| PSRAM build logs `Failed to configure PSRAM` | The board has no PSRAM, or auto-detect guessed the mode wrong. Build without `psram`. |
| Screen stays red | `nes: rom load failed` (bad or unsupported ROM) or `step_frame failed` in the log. |
| Backlight on, picture black or shifted | Wiring or panel variant. Check DC/RST, try `DISP_Y_OFFSET = 0`, or lower `LCD_SPI_HZ` to 20 MHz for long jumper wires. |
| Wrong colors | Change `ColorOrder::Rgb` to `Bgr` in `src/display.rs`, or add `.invert_colors(...)` for panels that need inversion. |
| Buttons do nothing | Switches must short the GPIO to GND. GPIO numbers are the chip's, not the header's silkscreen order. |
| Audio silent or clicking | Check BCLK/WS/DIN order and the amp's power. Clicks mean underruns: the emulator is slower than real time (expected, see speed note). |

## References

- Firmware README: `crates/nes-embassy/firmware/esp32-s3/README.md`
- QEMU CI: `.github/workflows/esp32s3-qemu.yml`
- espflash: <https://github.com/esp-rs/espflash>
- espup: <https://github.com/esp-rs/espup>
- esp-hal app descriptor: <https://docs.espressif.com/projects/rust/esp-bootloader-esp-idf/latest>
