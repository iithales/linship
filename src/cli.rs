use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::{Args, Parser, Subcommand};

use crate::deploy::{
    DEFAULT_CONFIG_FILE, LinshipConfig, SshConnectOptions, UploadPlan, plan_host_upload,
    upload_host,
};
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
    /// Upload build or release artifacts to configured remote hosts over native SSH/SFTP.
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
    /// Path to the configuration file (defaults to linship.toml).
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Override local file path to upload for all selected hosts.
    #[arg(short, long)]
    pub file: Option<PathBuf>,

    /// Override remote destination directory for all selected hosts.
    #[arg(long)]
    pub remote_dir: Option<String>,

    /// Preview upload routes and destinations without connecting to remote hosts.
    #[arg(long)]
    pub dry_run: bool,

    /// Specific host names to upload to (defaults to all hosts defining `local_file`, or all with `remote_dir` when `--file` is set).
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
        Command::Upload(args) => run_upload(args),
        Command::Release(_) => {
            Err("`linship release` is being wired in an upcoming issue".to_string())
        }
        Command::Init(_) => Err("`linship init` is being wired in an upcoming issue".to_string()),
    }
}

pub fn select_upload_hosts(
    config: &LinshipConfig,
    explicit_hosts: &[String],
    has_file_override: bool,
) -> Result<Vec<String>, String> {
    if !explicit_hosts.is_empty() {
        for host in explicit_hosts {
            if !config.hosts.contains_key(host) {
                return Err(format!("host `{host}` is not defined in config"));
            }
        }
        return Ok(explicit_hosts.to_vec());
    }

    let selected = if has_file_override {
        config.hosts_with_remote_dir()
    } else {
        config.hosts_with_local_file()
    };

    if selected.is_empty() {
        if has_file_override {
            Err("no hosts define `remote_dir`; specify target host names explicitly".to_string())
        } else {
            Err("no hosts define `local_file`; specify `--file` or add `local_file` in linship.toml".to_string())
        }
    } else {
        Ok(selected)
    }
}

pub fn render_upload_plan(plan: &UploadPlan) -> String {
    format!(
        "[dry-run] {}: {} -> {} (mode {:o}) via {}",
        plan.host_name,
        plan.local_file.display(),
        plan.remote_path,
        plan.file_mode,
        plan.route_display()
    )
}

pub fn build_upload_plans(
    config: &LinshipConfig,
    explicit_hosts: &[String],
    override_file: Option<&Path>,
    override_remote_dir: Option<&str>,
) -> Result<Vec<UploadPlan>, String> {
    let hosts = select_upload_hosts(config, explicit_hosts, override_file.is_some())?;
    let mut plans = Vec::with_capacity(hosts.len());
    for host in &hosts {
        plans.push(plan_host_upload(
            config,
            host,
            override_file,
            override_remote_dir,
        )?);
    }
    Ok(plans)
}

fn run_upload(args: UploadArgs) -> Result<(), String> {
    let config_path = args
        .config
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILE));
    let config = LinshipConfig::from_file(&config_path)?;
    let plans = build_upload_plans(
        &config,
        &args.hosts,
        args.file.as_deref(),
        args.remote_dir.as_deref(),
    )?;

    if args.dry_run {
        for plan in &plans {
            println!("{}", render_upload_plan(plan));
        }
        return Ok(());
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to initialize async runtime: {error}"))?;
    let options = SshConnectOptions::default();

    runtime.block_on(async {
        for plan in &plans {
            let outcome = upload_host(
                &config,
                &plan.host_name,
                Some(&plan.local_file),
                Some(&plan.remote_dir),
                &options,
            )
            .await?;
            println!(
                "Uploaded {}: {} -> {} ({} bytes)",
                outcome.host_name,
                outcome.local_file.display(),
                outcome.remote_path,
                outcome.bytes_written
            );
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use clap::Parser;

    use super::{Cli, Command, build_upload_plans, normalize_args, render_upload_plan};
    use crate::deploy::LinshipConfig;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "linship-cli-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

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

    #[test]
    fn dry_run_upload_plan_redacts_secrets_and_shows_hop_route() {
        let dir = temp_dir("upload-dry-run");
        let artifact = dir.join("app.tar.gz");
        fs::write(&artifact, b"tar-bytes").unwrap();

        let config = LinshipConfig::parse_str(
            r#"
[hosts.jump]
host = "10.0.0.1"
user = "root"
password = "jump-super-secret"

[hosts.prod]
host = "10.0.0.2"
user = "deploy"
port = 2222
password = "prod-super-secret"
remote_dir = "/srv/app"
local_file = "app.tar.gz"
proxy_jump = "jump"
"#,
            dir.clone(),
        )
        .unwrap();

        let plans = build_upload_plans(&config, &[], None, None).unwrap();
        assert_eq!(plans.len(), 1);
        let rendered = render_upload_plan(&plans[0]);

        assert!(rendered.contains("prod:"));
        assert!(rendered.contains("/srv/app/app.tar.gz"));
        assert!(rendered.contains("root@10.0.0.1"));
        assert!(rendered.contains("deploy@10.0.0.2:2222"));
        assert!(!rendered.contains("jump-super-secret"));
        assert!(!rendered.contains("prod-super-secret"));

        let _ = fs::remove_dir_all(&dir);
    }
}
