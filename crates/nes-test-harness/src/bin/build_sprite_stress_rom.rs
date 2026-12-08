//! Writes the sprite/audio stress ROM used by the hot-loop golden test and
//! the `sprite_stress_frame_warm` benchmark.
//!
//! Usage: `build_sprite_stress_rom [--out <path>]`

fn main() {
    match nes_test_harness::run_sprite_stress_cli(std::env::args().skip(1)) {
        Ok(out) => println!("wrote {}", out.display()),
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}
