//! `cargo xtask <job>`: every CI and release job for this repository.
//!
//! The GitHub Actions workflows install toolchains and upload artifacts, and
//! call one `cargo xtask` command per step for everything else, so each job
//! can be run the same way on a Windows or Linux machine. See
//! `docs/adr/0015-ci-as-cargo-xtask.md`.

mod checks;
mod deps;
mod edge;
mod esp32s3;
mod gha;
mod pgo;
mod pins;
mod repo;
mod verus;

use std::path::PathBuf;

use smop::Result;
use smop::cli::{Parser, Subcommand, clap};

/// CI and release automation for the NES workspace.
#[derive(Parser, Debug)]
#[command(name = "xtask", bin_name = "cargo xtask", version, about)]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand, Debug)]
enum Task {
    /// The Windows CI `checks` job: fmt check, clippy and tests.
    Ci,
    /// `cargo fmt` check of the host workspace (`--fix` rewrites files).
    Fmt {
        /// Format the files instead of checking them.
        #[arg(long)]
        fix: bool,
    },
    /// Clippy over the whole workspace with warnings denied.
    Clippy,
    /// Every test in the workspace, all targets and features.
    Test,
    /// Builds nes-core for a bare-metal target, with and without `tas`.
    NoStd,
    /// lcov coverage report for the workspace (needs cargo-llvm-cov).
    Coverage {
        /// Where to write the lcov report.
        #[arg(long, default_value = "lcov.info")]
        output: PathBuf,
    },
    /// Installs the apt packages a Linux job needs (uses sudo).
    InstallDeps {
        /// Which package set to install.
        #[arg(value_enum)]
        set: deps::DepSet,
    },
    /// Verus proofs of `crates/nes-proof`.
    #[command(subcommand)]
    Verus(verus::Command),
    /// ESP32-S3 firmware: host gates and the QEMU boot smoke test.
    #[command(subcommand)]
    Esp32s3(esp32s3::Command),
    /// Profile-guided release build (ADR 0007).
    PgoBuild(pgo::Args),
    /// Rolling `edge` release: build, checksum, publish.
    #[command(subcommand)]
    Edge(edge::Command),
}

fn main() {
    smop::script::main(|| run(Cli::parse()));
}

fn run(cli: Cli) -> Result<()> {
    match cli.task {
        Task::Ci => checks::ci(),
        Task::Fmt { fix } => checks::fmt(fix),
        Task::Clippy => checks::clippy(),
        Task::Test => checks::test(),
        Task::NoStd => checks::no_std(),
        Task::Coverage { output } => checks::coverage(&output),
        Task::InstallDeps { set } => deps::install(set),
        Task::Verus(cmd) => verus::run(cmd),
        Task::Esp32s3(cmd) => esp32s3::run(cmd),
        Task::PgoBuild(args) => pgo::run(&args),
        Task::Edge(cmd) => edge::run(cmd),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smop::cli::clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_pgo_build_with_trailing_cargo_args() -> Result<()> {
        let cli = Cli::try_parse_from([
            "xtask",
            "pgo-build",
            "--target",
            "x86_64-unknown-linux-gnu",
            "--",
            "-p",
            "nes-core",
        ])?;
        let Task::PgoBuild(args) = cli.task else {
            smop::anyhow::bail!("expected pgo-build, got {:?}", cli.task);
        };
        assert_eq!(args.target.as_deref(), Some("x86_64-unknown-linux-gnu"));
        assert_eq!(args.cargo_args, ["-p", "nes-core"]);
        Ok(())
    }

    #[test]
    fn rejects_unknown_job() {
        let err = Cli::try_parse_from(["xtask", "deploy-to-prod"]).map(|_| ());
        assert_eq!(
            err.map_err(|e| e.kind()),
            Err(clap::error::ErrorKind::InvalidSubcommand)
        );
    }
}
