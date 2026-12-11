//! Pinned tool versions. Bump deliberately: each note says what breaks.
//!
//! The Xtensa Rust toolchain pin (1.97.0.0) lives in
//! `.github/workflows/esp32s3-qemu.yml`, because the toolchain action installs
//! it before any xtask runs.

/// Verus release used by CI. New Verus versions can change vstd lemmas and
/// break proofs.
pub const VERUS_TAG: &str = "release/0.2026.12.06.d8ac11a";

/// Espressif QEMU fork release for the ESP32-S3 boot test.
pub const ESP_QEMU_TAG: &str = "esp-develop-9.2.2-20260417";

/// Prebuilt QEMU asset in [`ESP_QEMU_TAG`].
pub const ESP_QEMU_PKG: &str =
    "qemu-xtensa-softmmu-esp_develop_9.2.2_20260417-x86_64-linux-gnu.tar.xz";
