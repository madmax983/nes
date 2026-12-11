//! Reference pin map for the ESP32-S3 NES handheld.
//!
//! This is the only file you need to edit to retarget the firmware to your
//! own board: every pin below is a plain GPIO number, and [`steal_pin`]
//! turns those numbers into the type-erased pins the drivers take.

use esp_hal::gpio::AnyPin;

/// Takes GPIO `n` as a type-erased pin.
///
/// This goes around the typed `peripherals.GPIOx` singletons so the whole
/// wiring map can live in this file as plain numbers. It is sound because
/// each number is stolen at most once and the corresponding typed singleton
/// is never used.
///
/// # Panics
///
/// Panics at boot when `n` is not a valid ESP32-S3 GPIO. That is a wiring
/// bug in this file, so failing loudly here is correct. (`AnyPin::steal`
/// itself panics on unknown numbers.)
#[must_use]
pub fn steal_pin(n: u8) -> AnyPin<'static> {
    // SAFETY: single-ownership contract documented above; each board constant
    // is stolen exactly once in `main`.
    unsafe { AnyPin::steal(n) }
}

/// SPI2 pins for the ST7789 display.
pub const LCD_SCK: u8 = 12;
pub const LCD_MOSI: u8 = 11;
pub const LCD_CS: u8 = 10;
pub const LCD_DC: u8 = 9;
pub const LCD_RST: u8 = 14;
pub const LCD_BL: u8 = 15;

/// Display geometry. The stock target is a 240x240 ST7789; the 256-wide NES
/// frame is center-cropped to fit (the crop eats overscan, not playfield).
/// Set these to 320x240 for an ILI9341 and the frame letterboxes instead.
pub const DISP_W: u16 = 240;
pub const DISP_H: u16 = 240;
/// Row offset some 240x240 ST7789 variants need (set to 0 if yours differs).
pub const DISP_Y_OFFSET: u16 = 80;

/// Controller buttons, active-low with internal pull-ups.
pub const BTN_A: u8 = 4;
pub const BTN_B: u8 = 5;
pub const BTN_SELECT: u8 = 6;
pub const BTN_START: u8 = 7;
pub const BTN_UP: u8 = 16;
pub const BTN_DOWN: u8 = 17;
pub const BTN_LEFT: u8 = 18;
pub const BTN_RIGHT: u8 = 8;

/// I2S0 pins to the DAC (44.1 kHz stereo, 16-bit Philips format).
pub const I2S_BCLK: u8 = 1;
pub const I2S_WS: u8 = 2;
pub const I2S_DOUT: u8 = 3;

/// SPI clock for the display. 40 MHz is safe for most ST7789 modules.
pub const LCD_SPI_HZ: u32 = 40_000_000;

/// Heap for the emulator + Embassy. NROM-class games fit comfortably;
/// enable the `psram` feature for large banked games.
///
/// QEMU builds use a smaller heap to fit within the ESP32-S3's usable DRAM
/// alongside the static allocations. In QEMU mode the driver's RGB565 frame
/// buffer is a 1-pixel dummy (display is a stub), saving 123 KiB.
#[cfg(feature = "qemu")]
pub const HEAP_BYTES: usize = 224 * 1024;
/// Main heap for real hardware (256 KiB), a static in `dram_seg`.
///
/// `dram_seg` is ~334 KiB in total and also holds every other static plus
/// the main stack, so this cannot grow much: 320 KiB overflowed it by
/// ~14 KiB and the link failed (`cannot move location counter backwards`
/// in esp-hal's `stack.x`). The remaining heap comes from
/// [`DRAM2_HEAP_BYTES`].
#[cfg(not(feature = "qemu"))]
pub const HEAP_BYTES: usize = 256 * 1024;

/// Second internal heap region on real hardware: the ~72 KiB `dram2_seg`
/// (0x3FCDB700..0x3FCED710) that the second-stage bootloader uses and hands
/// back once the app starts (esp-hal's `.dram2_uninit` section). Together
/// with [`HEAP_BYTES`] that is 328 KiB of internal heap, a little more than
/// the old single 320 KiB region that no longer links.
#[cfg(not(feature = "qemu"))]
pub const DRAM2_HEAP_BYTES: usize = 72 * 1024;
