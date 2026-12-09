//! Writes the MMC3, FME-7 and MMC5 IRQ stress ROMs used by the hot-loop
//! golden test and the `mapper_irq_frame_warm` benchmarks.
//!
//! Usage: `build_mapper_irq_stress_roms [--out-dir <dir>]`

fn main() {
    match nes_test_harness::run_mapper_irq_stress_cli(std::env::args().skip(1)) {
        Ok(paths) => {
            for path in paths {
                println!("wrote {}", path.display());
            }
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}
