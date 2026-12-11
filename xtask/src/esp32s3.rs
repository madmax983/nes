//! ESP32-S3 firmware gates and the QEMU boot smoke test.
//!
//! The boot test runs the reference firmware in Espressif's QEMU fork
//! (`esp32s3` machine) and asserts it gets from reset through ROM load into
//! the frame loop. It is not a performance or peripheral-fidelity test: the
//! `qemu` cargo feature skips the ST7789 SPI and I2S DMA transfers.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use smop::anyhow::{bail, ensure};
use smop::cli::{Subcommand, clap};
use smop::{Context, Result, fs, path, sh};

use crate::{checks, gha, pins, repo};

/// Firmware crate, relative to the workspace root.
pub const FIRMWARE_DIR: &str = "crates/nes-embassy/firmware/esp32-s3";
/// Detached `no_std` workspace, relative to the workspace root.
pub const EMBASSY_DIR: &str = "crates/nes-embassy";
/// Flash size the S3 ROM boots from in QEMU.
pub const FLASH_SIZE: usize = 4 * 1024 * 1024;
/// Serial lines a good boot prints, in order.
pub const BOOT_MARKERS: [&str; 5] = [
    "nes: boot",
    "nes: rom loaded",
    "nes: entering frame loop",
    "NES_ESP32S3_BOOT_OK",
    "nes: frame 60",
];
const FAULT_SIGNATURES: [&str; 4] = ["panicked", "panic:", "exception", "guru meditation"];

/// `cargo xtask esp32s3 ...`
#[derive(Subcommand, Debug)]
pub enum Command {
    /// fmt of all three workspaces, nes-core and nes-embassy host tests.
    HostGates,
    /// Downloads the pinned Espressif QEMU fork (Linux x86-64).
    /// In Actions, exports `QEMU_BIN` for later steps.
    InstallQemu {
        /// Directory to unpack into.
        #[arg(long, default_value_os_t = path::home().join(".esp-qemu"))]
        dest: PathBuf,
    },
    /// Builds the firmware, makes a flash image and boots it in QEMU.
    Boot {
        /// qemu-system-xtensa binary. Default: `$QEMU_BIN`, then PATH.
        #[arg(long)]
        qemu: Option<PathBuf>,
        /// Pass `--offline` to the firmware build.
        #[arg(long)]
        offline: bool,
        /// Seconds to wait for frame 60.
        #[arg(long, default_value_t = 150)]
        timeout_secs: u64,
    },
}

/// Runs an `esp32s3` subcommand.
pub fn run(cmd: Command) -> Result<()> {
    match cmd {
        Command::HostGates => host_gates(),
        Command::InstallQemu { dest } => install_qemu(&dest),
        Command::Boot {
            qemu,
            offline,
            timeout_secs,
        } => boot(qemu, offline, Duration::from_secs(timeout_secs)),
    }
}

fn host_gates() -> Result<()> {
    let root = repo::root();
    gha::group("fmt (host workspace)", || checks::fmt_in(&root, false))?;
    gha::group("fmt (nes-embassy workspace)", || {
        checks::fmt_in(&root.join(EMBASSY_DIR), false)
    })?;
    gha::group("fmt (firmware)", || {
        checks::fmt_in(&root.join(FIRMWARE_DIR), false)
    })?;
    gha::group("nes-core tests", || {
        repo::cargo().args(["test", "-p", "nes-core"]).run()
    })?;
    gha::group("nes-embassy host tests", || {
        sh::cargo()
            .arg("test")
            .dir(root.join(EMBASSY_DIR))
            .echo()
            .run()
    })
}

fn install_qemu(dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    let url = format!(
        "https://github.com/espressif/qemu/releases/download/{}/{}",
        pins::ESP_QEMU_TAG,
        pins::ESP_QEMU_PKG
    );
    let archive = dest.join(pins::ESP_QEMU_PKG);
    sh::cmd("curl")
        .args(["-L", "--fail", "--retry", "3", "-o"])
        .arg(&archive)
        .arg(&url)
        .echo()
        .run()?;
    sh::cmd("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(dest)
        .echo()
        .run()?;
    let qemu = fs::walk(dest)?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|n| n == "qemu-system-xtensa"))
        .context("qemu-system-xtensa not found in the QEMU archive")?;
    sh::cmd(&qemu).arg("--version").run()?;
    gha::set_env("QEMU_BIN", &qemu.to_string_lossy())
}

fn resolve_qemu(flag: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(qemu) = flag.or_else(|| std::env::var_os("QEMU_BIN").map(PathBuf::from)) {
        return Ok(qemu);
    }
    path::which("qemu-system-xtensa").context(
        "qemu-system-xtensa not found: pass --qemu, set QEMU_BIN, \
         or run `cargo xtask esp32s3 install-qemu`",
    )
}

fn boot(qemu: Option<PathBuf>, offline: bool, timeout: Duration) -> Result<()> {
    let qemu = resolve_qemu(qemu)?;
    let firmware = repo::root().join(FIRMWARE_DIR);
    let build = firmware.join("target/qemu-boot");
    fs::create_dir_all(&build)?;

    gha::group("Build firmware for xtensa-esp32s3-none-elf", || {
        // `cargo +esp` needs the rustup proxy, not `$CARGO` (the host
        // toolchain's cargo). build-std is set in the firmware's
        // .cargo/config.toml.
        // NES_QEMU_APU_STUB: this QEMU fork faults on the APU mixer's float
        // instructions (guest IllegalInstruction before frame 1), so the
        // boot-test build stubs the mixer to silence through nes-core's
        // build.rs cfg. Host builds never set it.
        let mut cmd = sh::cmd("cargo")
            .args(["+esp", "build", "--release", "--features", "qemu"])
            .env("NES_QEMU_APU_STUB", "1")
            .env_remove("RUSTUP_TOOLCHAIN")
            .dir(&firmware)
            .echo();
        if offline {
            cmd = cmd.arg("--offline");
        }
        cmd.run()
    })?;

    let app = build.join("nes-app.bin");
    let flash = build.join("qemu_flash.bin");
    gha::group("Assemble QEMU flash image", || -> Result<()> {
        // esptool elf2image makes the boot image the S3 ROM understands; the
        // ROM loads it from flash offset 0x0 on S2/S3/C3, with no IDF
        // bootloader or partition table (same recipe as madmax983/tallow).
        let python = std::env::var_os("PYTHON").unwrap_or_else(|| "python3".into());
        sh::cmd(python)
            .args(["-m", "esptool", "--chip", "esp32s3", "elf2image"])
            .args([
                "--flash-mode",
                "dio",
                "--flash-freq",
                "80m",
                "--flash-size",
                "4MB",
            ])
            .arg("-o")
            .arg(&app)
            .arg(firmware.join("target/xtensa-esp32s3-none-elf/release/nes-esp32-s3"))
            .echo()
            .run()?;
        let image = flash_image(&fs::read_bytes(&app)?)?;
        fs::write_bytes(&flash, &image)?;
        println!("app {} bytes -> {}", image.len(), flash.display());
        Ok(())
    })?;

    let log = build.join("qemu_serial.log");
    fs::remove_if_exists(&log)?;
    let serial = run_qemu(&qemu, &flash, &log, timeout)?;
    println!("--- serial log ---\n{serial}\n--- assertions ---");
    if let Err(err) = check_serial_log(&serial) {
        gha::error(None, &format!("{err:#}"));
        return Err(err);
    }
    println!("S3 boot smoke test passed");
    Ok(())
}

/// Boots `flash` and returns the serial log once frame 60 shows up, QEMU
/// exits, or `timeout` passes.
fn run_qemu(qemu: &Path, flash: &Path, log: &Path, timeout: Duration) -> Result<String> {
    let mut child = sh::cmd(qemu)
        .args(["-nographic", "-machine", "esp32s3", "-drive"])
        .arg(format!("file={},if=mtd,format=raw", flash.display()))
        .args(["-monitor", "none", "-serial"])
        .arg(format!("file:{}", log.display()))
        .arg("-no-reboot")
        .echo()
        .spawn()?;
    let start = Instant::now();
    let mut exited_early = false;
    while start.elapsed() < timeout {
        std::thread::sleep(Duration::from_secs(1));
        if read_log(log).contains("nes: frame 60") {
            break;
        }
        if child.try_wait()?.is_some() {
            exited_early = true;
            break;
        }
    }
    if !exited_early {
        // The frame loop never ends; stopping QEMU is the normal path.
        child.kill()?;
    }
    let _ = child.wait();
    if exited_early {
        gha::error(None, "QEMU exited before the firmware reached frame 60");
    }
    Ok(read_log(log))
}

fn read_log(log: &Path) -> String {
    std::fs::read(log).map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// A [`FLASH_SIZE`] image: `app` at offset 0, erased (0xFF) bytes after it.
pub fn flash_image(app: &[u8]) -> Result<Vec<u8>> {
    ensure!(!app.is_empty(), "app image is empty");
    ensure!(
        app.len() <= FLASH_SIZE,
        "app image is {} bytes, larger than the {FLASH_SIZE}-byte flash",
        app.len()
    );
    let mut flash = vec![0xFF; FLASH_SIZE];
    flash[..app.len()].copy_from_slice(app);
    Ok(flash)
}

/// Fails unless every boot marker is present and no fault signature is.
pub fn check_serial_log(log: &str) -> Result<()> {
    let missing: Vec<_> = BOOT_MARKERS
        .iter()
        .filter(|marker| !log.contains(*marker))
        .collect();
    let lower = log.to_lowercase();
    if let Some(fault) = FAULT_SIGNATURES.iter().find(|sig| lower.contains(*sig)) {
        bail!("fault signature in serial log: {fault:?}");
    }
    if !missing.is_empty() {
        bail!("serial log is missing {missing:?}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD_LOG: &str = "ESP-ROM:esp32s3\nnes: boot\nnes: rom loaded\n\
        nes: entering frame loop\nNES_ESP32S3_BOOT_OK\nnes: frame 60\n";

    #[test]
    fn flash_image_pads_with_erased_bytes() -> Result<()> {
        let image = flash_image(&[1, 2, 3])?;
        assert_eq!(image.len(), FLASH_SIZE);
        assert_eq!(&image[..3], &[1, 2, 3]);
        assert!(image[3..].iter().all(|&b| b == 0xFF));
        Ok(())
    }

    #[test]
    fn flash_image_rejects_empty_and_oversized_apps() {
        assert!(flash_image(&[]).is_err());
        assert!(flash_image(&vec![0; FLASH_SIZE + 1]).is_err());
        assert!(flash_image(&vec![0; FLASH_SIZE]).is_ok());
    }

    #[test]
    fn good_boot_log_passes() -> Result<()> {
        check_serial_log(GOOD_LOG)
    }

    #[test]
    fn missing_marker_fails() {
        let log = GOOD_LOG.replace("nes: frame 60\n", "");
        let err = check_serial_log(&log).map_err(|e| e.to_string());
        assert!(err.is_err_and(|e| e.contains("nes: frame 60")));
    }

    #[test]
    fn fault_signature_fails_even_with_all_markers() {
        for fault in [
            "Guru Meditation Error",
            "panicked at src/main.rs",
            "Exception (LoadProhibited)",
        ] {
            let log = format!("{GOOD_LOG}{fault}\n");
            assert!(check_serial_log(&log).is_err(), "{fault}");
        }
    }

    #[test]
    fn missing_log_reads_as_empty() {
        assert_eq!(read_log(Path::new("/definitely/not/here.log")), "");
    }

    /// A stand-in QEMU that writes `log_text` to its `-serial file:` path,
    /// then either idles (like a running frame loop) or exits.
    #[cfg(unix)]
    fn fake_qemu(dir: &Path, log_text: &str, idle: bool) -> Result<PathBuf> {
        let path = dir.join("fake-qemu");
        let tail = if idle { "exec sleep 30\n" } else { "exit 0\n" };
        let script = format!(
            "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in file:*) log=\"${{a#file:}}\";; esac; done\n\
             printf '%s' '{log_text}' > \"$log\"\n{tail}"
        );
        fs::write_string(&path, &script)?;
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        Ok(path)
    }

    #[cfg(unix)]
    #[test]
    fn qemu_run_stops_at_frame_60() -> Result<()> {
        let dir = fs::temp_dir()?;
        let qemu = fake_qemu(dir.path(), GOOD_LOG, true)?;
        let start = Instant::now();
        let log = run_qemu(
            &qemu,
            Path::new("flash.bin"),
            &dir.path().join("serial.log"),
            Duration::from_secs(20),
        )?;
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "did not stop at frame 60"
        );
        check_serial_log(&log)
    }

    #[cfg(unix)]
    #[test]
    fn qemu_exiting_early_returns_its_partial_log() -> Result<()> {
        let dir = fs::temp_dir()?;
        let qemu = fake_qemu(dir.path(), "nes: boot\n", false)?;
        let log = run_qemu(
            &qemu,
            Path::new("flash.bin"),
            &dir.path().join("serial.log"),
            Duration::from_secs(20),
        )?;
        assert_eq!(log, "nes: boot\n");
        assert!(check_serial_log(&log).is_err());
        Ok(())
    }

    #[test]
    fn explicit_qemu_path_wins() -> Result<()> {
        let path = PathBuf::from("/opt/qemu/bin/qemu-system-xtensa");
        assert_eq!(resolve_qemu(Some(path.clone()))?, path);
        Ok(())
    }
}
