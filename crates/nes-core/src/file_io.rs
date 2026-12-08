//! Size-capped file reads for user-supplied paths.
//!
//! `std::fs::read` trusts the file to end. Pointed at `/dev/zero`, `/dev/urandom`
//! or a huge file, it keeps allocating until the process is OOM-killed. That
//! matters most where the path comes from a remote caller (the MCP `load_rom`
//! tool), but every ROM and save-state loader goes through here so one bad path
//! can't take a frontend down.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Largest ROM file the loaders accept: 16 MiB.
///
/// The biggest real cartridges (NES 2.0 headers allow more, but no shipped
/// board uses it) are a few MiB of PRG plus CHR, so this leaves ample headroom.
pub const MAX_ROM_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Largest save-state or snapshot file the loaders accept: 64 MiB.
///
/// A JSON-encoded `CoreSnapshot` is well under 1 MiB, so this only stops
/// runaway reads.
pub const MAX_SAVE_STATE_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Read at most `max_bytes` from `path`.
///
/// Reads `max_bytes + 1` bytes at most, so a file of unknown length (a device,
/// a pipe) is cut off without allocating more than the cap.
///
/// # Errors
///
/// Returns the underlying I/O error if the file cannot be opened or read, or an
/// [`io::ErrorKind::InvalidData`] error if the file is larger than `max_bytes`.
pub fn read_file_capped(path: impl AsRef<Path>, max_bytes: u64) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let hint = file
        .metadata()
        .ok()
        .map_or(0, |meta| meta.len().min(max_bytes));
    let mut bytes = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds the {max_bytes}-byte limit"),
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_file_with(len: usize) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "nes-core-file-io-{}-{len}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let mut file = File::create(&path).expect("create temp file");
        file.write_all(&vec![0xAB; len]).expect("write temp file");
        path
    }

    #[test]
    fn reads_file_under_the_cap() {
        let path = temp_file_with(10);
        let bytes = read_file_capped(&path, 16).expect("small file reads");
        assert_eq!(bytes, vec![0xAB; 10]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn reads_file_exactly_at_the_cap() {
        let path = temp_file_with(16);
        let bytes = read_file_capped(&path, 16).expect("file at cap reads");
        assert_eq!(bytes.len(), 16);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn rejects_file_one_byte_over_the_cap() {
        let path = temp_file_with(17);
        let err = read_file_capped(&path, 16).expect_err("over cap");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("16-byte limit"), "{err}");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn missing_file_keeps_not_found_kind() {
        let err = read_file_capped("/definitely/not/here.nes", 16).expect_err("missing");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[cfg(unix)]
    #[test]
    fn endless_device_is_cut_off_at_the_cap() {
        let err = read_file_capped("/dev/zero", 1024).expect_err("endless stream");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
