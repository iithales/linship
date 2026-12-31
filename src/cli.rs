use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::{
    BuildBackend, BuildConfig, LINUX_MUSL_TARGET, ReleaseConfig, build_linux, package_linux,
};

#[derive(Debug, Parser)]
#[command(
    name = "linship",
    version,
    about = "Cross-platform CLI for building, packaging, and shipping Linux musl binaries."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Cross-compile a Linux musl binary.
    Build(BuildArgs),
    /// Package an already-built Linux musl binary into a release archive.
    Package(PackageArgs),
    /// Upload build or release artifacts to configured remote hosts.
    Upload(UploadArgs),
    /// Build, package, and optionally upload Linux musl release artifacts.
    Release(ReleaseArgs),
    /// Initialize a starter linship.toml configuration file.
    Init(InitArgs),
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    /// Path to the Rust project root (defaults to current directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Target triple to build.
    #[arg(long, default_value = LINUX_MUSL_TARGET)]
    pub target: String,

    /// Cross-compilation backend (`zigbuild` or `cross`).
    #[arg(long, default_value = "zigbuild")]
    pub backend: BuildBackend,
}

#[derive(Debug, Args)]
pub struct PackageArgs {
    /// Path to the Rust project root (defaults to current directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Target triple to package.
    #[arg(long, default_value = LINUX_MUSL_TARGET)]
    pub target: String,

    /// Output directory for packaged artifacts.
    #[arg(long)]
    pub dist_dir: Option<PathBuf>,

    /// Explicit binary name when the package defines multiple binaries.
    #[arg(long)]
    pub bin: Option<String>,

    /// Additional files to include in the release archive (repeatable).
    #[arg(long = "include")]
    pub include_files: Vec<PathBuf>,
}

#[derive(Debug, Args)]
pub struct UploadArgs {
    /// Path to the configuration file.
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Preview upload actions without connecting to remote hosts.
    #[arg(long)]
    pub dry_run: bool,

    /// Specific host names to upload to (defaults to all configured upload hosts).
    pub hosts: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ReleaseArgs {
    /// Path to the Rust project root (defaults to current directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Target triple(s) to build and package.
    #[arg(long)]
    pub target: Vec<String>,

    /// Output directory for packaged artifacts.
    #[arg(long)]
    pub dist_dir: Option<PathBuf>,

    /// Upload packaged artifacts after building.
    #[arg(long)]
    pub upload: bool,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Path to write the starter configuration file.
    #[arg(short, long)]
    pub path: Option<PathBuf>,

    /// Overwrite an existing configuration file.
    #[arg(long)]
    pub force: bool,
}

/// Normalize arguments so both `linship <cmd>` and `cargo linship <cmd>` work transparently.
pub fn normalize_args<I, T>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut raw: Vec<OsString> = args.into_iter().map(Into::into).collect();
    if raw.len() >= 2 && raw[1].to_str() == Some("linship") {
        raw.remove(1);
    }
    raw
}

pub fn parse_from_env() -> Cli {
    Cli::parse_from(normalize_args(std::env::args_os()))
}

pub fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Build(args) => {
            let mut config = match args.project_dir {
                Some(dir) => BuildConfig::new(dir),
                None => BuildConfig::current_dir()?,
            };
            config = config.with_target(args.target).with_backend(args.backend);
            build_linux(&config)
        }
        Command::Package(args) => {
            let mut config = match args.project_dir {
                Some(dir) => ReleaseConfig::new(dir),
                None => ReleaseConfig::current_dir()?,
            };
            config = config.with_target(args.target);
            if let Some(dist_dir) = args.dist_dir {
                config = config.with_dist_dir(dist_dir);
            }
            if let Some(bin) = args.bin {
                config = config.with_bin_name(bin);
            }
            for include in args.include_files {
                config = config.with_include_file(include);
            }
            package_linux(&config).map(|_| ())
        }
        Command::Upload(_) => {
            Err("`linship upload` will be wired to the native SSH/SFTP engine".to_string())
        }
        Command::Release(_) => {
            Err("`linship release` is being wired in an upcoming issue".to_string())
        }
        Command::Init(_) => Err("`linship init` is being wired in an upcoming issue".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command, normalize_args};
    use clap::Parser;

    #[test]
    fn normalizes_cargo_subcommand_invocation() {
        let args = normalize_args([
            "cargo-linship",
            "linship",
            "build",
            "--target",
            "x86_64-unknown-linux-musl",
        ]);
        let cli = Cli::try_parse_from(args).expect("parse cargo subcommand args");
        assert!(matches!(cli.command, Command::Build(_)));
    }

    #[test]
    fn parses_direct_cli_invocation() {
        let args = normalize_args(["linship", "package"]);
        let cli = Cli::try_parse_from(args).expect("parse direct args");
        assert!(matches!(cli.command, Command::Package(_)));
    }

    #[test]
    fn parses_build_backend_flag() {
        let args = normalize_args([
            "linship",
            "build",
            "--target",
            "aarch64-unknown-linux-musl",
            "--backend",
            "cross",
        ]);
        let cli = Cli::try_parse_from(args).expect("parse build backend flag");
        match cli.command {
            Command::Build(build) => {
                assert_eq!("aarch64-unknown-linux-musl", build.target);
                assert_eq!(crate::BuildBackend::Cross, build.backend);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
}
