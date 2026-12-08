//! Writes the sprite/audio stress ROM used by the hot-loop golden test and
//! the `sprite_stress_frame_warm` benchmark.
//!
//! Usage: `build_sprite_stress_rom [--out <path>]`

use std::path::PathBuf;

use nes_test_harness::{default_sprite_stress_rom_path, write_sprite_stress_rom};

fn main() {
    let mut args = std::env::args().skip(1);
    let mut out = default_sprite_stress_rom_path();
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--out", Some(path)) => out = PathBuf::from(path),
            _ => {
                eprintln!("Usage: build_sprite_stress_rom [--out <path>]");
                std::process::exit(2);
            }
        }
    }
    if let Err(err) = write_sprite_stress_rom(&out) {
        eprintln!("{err}");
        std::process::exit(1);
    }
    println!("wrote {}", out.display());
}
