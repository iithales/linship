use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

use crate::builder::BuildTooling;
use crate::deploy::{
    DEFAULT_CONFIG_FILE, DEFAULT_UPLOAD_CONCURRENCY, LinshipConfig, SshConnectOptions, UploadPlan,
    default_known_hosts_path, execute_upload_batch_with_progress, plan_host_upload,
    plan_host_upload_preview, stderr_progress_callback, validate_upload_plans,
};
use crate::metadata::read_project_metadata;
use crate::process::run_output;
use crate::{
    BuildBackend, BuildConfig, LINUX_MUSL_TARGET, RELEASE_PROFILE, ReleaseConfig, build_linux,
    package_linux, package_linux_targets, release_linux, release_linux_targets,
};

pub const STARTER_LINSHIP_TOML: &str = r#"# linship configuration — cross-platform Linux musl build, package & SSH/SFTP deploy

[build]
# Target triples built by `linship release` when `--target` is not passed.
targets = ["x86_64-unknown-linux-musl"]
# Cross-compilation backend: "zigbuild" (default, native on Win/Mac/Linux), "cross" (Docker), or "cargo" (native Linux).
backend = "zigbuild"
# Workspace package name (equivalent to `cargo --package <name>`).
# package = "my-app"
# Explicit binary target to build (equivalent to `cargo --bin <name>`).
# bin = "my-app"
# Optional Cargo feature flags and release symbol stripping.
# features = []
# no_default_features = false
# all_features = false
# strip = true
# Extra trailing arguments passed to Cargo.
# cargo_args = ["--locked"]

[package]
# Output directory for release archives, checksums, and manifests.
dist_dir = "dist"
# Explicit binary name when the Cargo package defines multiple binaries.
# bin_name = "my-app"
# Additional files to include inside the release archive (relative paths are preserved).
# include_files = ["config/default.toml"]

# Optional global SSH transport defaults (can also be overridden per host).
# [deploy]
# connect_timeout_secs = 20
# inactivity_timeout_secs = 60
# keepalive_interval_secs = 15   # set to 0 to disable SSH keepalives
# keepalive_max = 3
# known_hosts = "~/.ssh/known_hosts"

# Define jump hosts and deployment targets below.
# Jump hosts can authenticate with SSH keys OR passwords.
[hosts.jump-bastion]
host = "10.0.0.1"
user = "root"
port = 22
# identity_file = "~/.ssh/id_ed25519"
# password_env = "BASTION_SSH_PASSWORD"
host_key_checking = "accept-new"

[hosts.prod]
host = "10.0.0.10"
user = "deploy"
port = 22
# Prefer identity_file or password_env instead of plaintext passwords.
# identity_file = "~/.ssh/id_ed25519"
password_env = "PROD_SSH_PASSWORD"
# prompt_password = true
remote_dir = "/srv/app"
# Optional: restrict which target triple(s) this host receives during multi-target `linship release --upload`.
# target = "x86_64-unknown-linux-musl"
# Optional for `linship release --upload` (defaults to the produced archive/binary).
# local_file = "dist/my-app-v0.1.0-x86_64-unknown-linux-musl.tar.gz"
proxy_jump = "jump-bastion"
# For multiple jump hosts, use: proxy_jumps = ["jump-a", "jump-b"]
host_key_checking = "accept-new"
# Optional remote command(s) executed over the existing SSH session after upload succeeds.
# Supports {remote_path}, {remote_dir}, and {file_name} placeholders.
# post_upload = ["tar -xzf {remote_path} -C {remote_dir}", "systemctl restart my-app"]
"#;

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
    /// Check local toolchain prerequisites, Rust targets, and linship.toml health.
    Doctor(DoctorArgs),
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    /// Path to the Rust project root (defaults to current directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Path to the configuration file (defaults to <project-dir>/linship.toml if present).
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Target triple to build (defaults to first target in linship.toml or x86_64-unknown-linux-musl).
    #[arg(long)]
    pub target: Option<String>,

    /// Cross-compilation backend (`zigbuild`, `cross`, or `cargo`).
    #[arg(long)]
    pub backend: Option<BuildBackend>,

    /// Cargo workspace package to build (`cargo --package`).
    #[arg(short = 'p', long)]
    pub package: Option<String>,

    /// Explicit binary target to build (`cargo --bin`).
    #[arg(long)]
    pub bin: Option<String>,

    /// Space or comma separated list of Cargo features to activate.
    #[arg(long, value_delimiter = ',')]
    pub features: Vec<String>,

    /// Do not activate the `default` Cargo feature.
    #[arg(long)]
    pub no_default_features: bool,

    /// Activate all available Cargo features.
    #[arg(long)]
    pub all_features: bool,

    /// Strip debug symbols from the release binary (`CARGO_PROFILE_RELEASE_STRIP=symbols`).
    #[arg(long)]
    pub strip: bool,

    /// Additional trailing arguments passed through to Cargo (after `--`).
    #[arg(last = true)]
    pub cargo_args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct PackageArgs {
    /// Path to the Rust project root (defaults to current directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Path to the configuration file (defaults to <project-dir>/linship.toml if present).
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Target triple(s) to package (repeatable; defaults to linship.toml `[build].targets`).
    #[arg(long = "target")]
    pub targets: Vec<String>,

    /// Output directory for packaged artifacts.
    #[arg(long)]
    pub dist_dir: Option<PathBuf>,

    /// Cargo workspace package to package (`cargo --package`).
    #[arg(short = 'p', long)]
    pub package: Option<String>,

    /// Explicit binary name when the package defines multiple binaries.
    #[arg(long)]
    pub bin: Option<String>,

    /// Additional files or directories to include in the release archive (repeatable).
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

    /// Maximum number of distinct hosts to upload to concurrently (forced to 1 for interactive password prompts).
    #[arg(long, default_value_t = DEFAULT_UPLOAD_CONCURRENCY)]
    pub concurrency: usize,

    /// Custom OpenSSH known_hosts file path (overrides `[deploy].known_hosts`).
    #[arg(long)]
    pub known_hosts: Option<PathBuf>,

    /// SSH connection timeout in seconds (overrides `[deploy].connect_timeout_secs`).
    #[arg(long)]
    pub connect_timeout: Option<u64>,

    /// Suppress interactive upload progress output on stderr.
    #[arg(short, long)]
    pub quiet: bool,

    /// Specific host names to upload to (defaults to all hosts defining `local_file`, or all with `remote_dir` when `--file` is set).
    pub hosts: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ReleaseArgs {
    /// Path to the Rust project root (defaults to current directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Path to the configuration file (defaults to <project-dir>/linship.toml if present).
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Target triple(s) to build and package (repeatable; defaults to linship.toml `[build].targets`).
    #[arg(long = "target")]
    pub targets: Vec<String>,

    /// Cross-compilation backend (`zigbuild`, `cross`, or `cargo`).
    #[arg(long)]
    pub backend: Option<BuildBackend>,

    /// Output directory for packaged artifacts.
    #[arg(long)]
    pub dist_dir: Option<PathBuf>,

    /// Cargo workspace package to build and package (`cargo --package`).
    #[arg(short = 'p', long)]
    pub package: Option<String>,

    /// Explicit binary name when the package defines multiple binaries.
    #[arg(long)]
    pub bin: Option<String>,

    /// Space or comma separated list of Cargo features to activate.
    #[arg(long, value_delimiter = ',')]
    pub features: Vec<String>,

    /// Do not activate the `default` Cargo feature.
    #[arg(long)]
    pub no_default_features: bool,

    /// Activate all available Cargo features.
    #[arg(long)]
    pub all_features: bool,

    /// Strip debug symbols from the release binary (`CARGO_PROFILE_RELEASE_STRIP=symbols`).
    #[arg(long)]
    pub strip: bool,

    /// Additional files or directories to include in the release archive (repeatable).
    #[arg(long = "include")]
    pub include_files: Vec<PathBuf>,

    /// Upload packaged artifacts after building and packaging.
    #[arg(long)]
    pub upload: bool,

    /// Upload the raw Linux binary instead of the `.tar.gz` archive when `--upload` is enabled.
    #[arg(long)]
    pub upload_binary: bool,

    /// Also upload the `.tar.gz.sha256` checksum sidecar file alongside each archive when `--upload` is enabled.
    #[arg(long)]
    pub upload_checksum: bool,

    /// Preview release and upload actions without executing builds or SSH uploads.
    #[arg(long)]
    pub dry_run: bool,

    /// Maximum number of distinct hosts to upload to concurrently (forced to 1 for interactive password prompts).
    #[arg(long, default_value_t = DEFAULT_UPLOAD_CONCURRENCY)]
    pub concurrency: usize,

    /// Custom OpenSSH known_hosts file path (overrides `[deploy].known_hosts`).
    #[arg(long)]
    pub known_hosts: Option<PathBuf>,

    /// SSH connection timeout in seconds (overrides `[deploy].connect_timeout_secs`).
    #[arg(long)]
    pub connect_timeout: Option<u64>,

    /// Suppress interactive upload progress output on stderr.
    #[arg(short, long)]
    pub quiet: bool,

    /// Specific host names to upload to when `--upload` is enabled.
    #[arg(long = "host")]
    pub hosts: Vec<String>,

    /// Additional trailing arguments passed through to Cargo (after `--`).
    #[arg(last = true)]
    pub cargo_args: Vec<String>,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Path to write the starter configuration file (defaults to ./linship.toml).
    #[arg(short, long)]
    pub path: Option<PathBuf>,

    /// Overwrite an existing configuration file.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Path to the Rust project root (defaults to current directory).
    #[arg(long)]
    pub project_dir: Option<PathBuf>,

    /// Path to the configuration file (defaults to <project-dir>/linship.toml if present).
    #[arg(short, long)]
    pub config: Option<PathBuf>,

    /// Cross-compilation backend to verify (`zigbuild`, `cross`, or `cargo`).
    #[arg(long)]
    pub backend: Option<BuildBackend>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug)]
pub struct DoctorCheck {
    pub name: String,
    pub status: CheckStatus,
    pub detail: String,
    pub hint: Option<String>,
}

#[derive(Clone, Debug)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn has_failures(&self) -> bool {
        self.checks
            .iter()
            .any(|check| check.status == CheckStatus::Fail)
    }

    pub fn render(&self) -> String {
        let mut lines = Vec::with_capacity(self.checks.len() * 2);
        for check in &self.checks {
            let tag = match check.status {
                CheckStatus::Ok => "OK",
                CheckStatus::Warn => "WARN",
                CheckStatus::Fail => "FAIL",
            };
            lines.push(format!("[{tag}] {}: {}", check.name, check.detail));
            if let Some(hint) = &check.hint {
                lines.push(format!("       hint: {hint}"));
            }
        }
        lines.join("\n")
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedPackagePlan {
    pub release_config: ReleaseConfig,
    pub targets: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ResolvedReleasePlan {
    pub release_config: ReleaseConfig,
    pub targets: Vec<String>,
    pub file_config: Option<LinshipConfig>,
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
        Command::Build(args) => run_build(args),
        Command::Package(args) => run_package(args),
        Command::Upload(args) => run_upload(args),
        Command::Release(args) => run_release(args),
        Command::Init(args) => run_init(args),
        Command::Doctor(args) => run_doctor(args),
    }
}

pub fn init_config_file(path: &Path, force: bool) -> Result<PathBuf, String> {
    if path.exists() && !force {
        return Err(format!(
            "{} already exists; pass `--force` to overwrite",
            path.display()
        ));
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "failed to create parent directory {}: {error}",
                parent.display()
            )
        })?;
    }

    fs::write(path, STARTER_LINSHIP_TOML)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    Ok(path.to_path_buf())
}

fn load_optional_config(
    project_root: &Path,
    explicit_path: Option<&Path>,
) -> Result<Option<LinshipConfig>, String> {
    if let Some(path) = explicit_path {
        return LinshipConfig::from_file(path).map(Some);
    }

    let default_path = project_root.join(DEFAULT_CONFIG_FILE);
    if default_path.is_file() {
        LinshipConfig::from_file(&default_path).map(Some)
    } else {
        Ok(None)
    }
}

fn resolve_project_root(project_dir: Option<PathBuf>) -> Result<PathBuf, String> {
    match project_dir {
        Some(dir) => Ok(dir),
        None => {
            std::env::current_dir().map_err(|error| format!("failed to read current dir: {error}"))
        }
    }
}

fn run_build(args: BuildArgs) -> Result<(), String> {
    let config = resolve_build_config(&args)?;
    build_linux(&config)
}

pub fn resolve_build_config(args: &BuildArgs) -> Result<BuildConfig, String> {
    let project_root = resolve_project_root(args.project_dir.clone())?;
    let file_config = load_optional_config(&project_root, args.config.as_deref())?;

    let target = args
        .target
        .clone()
        .or_else(|| {
            file_config
                .as_ref()
                .and_then(|cfg| cfg.build.targets.first().cloned())
        })
        .unwrap_or_else(|| LINUX_MUSL_TARGET.to_string());
    let backend = args
        .backend
        .or_else(|| file_config.as_ref().and_then(|cfg| cfg.build.backend))
        .unwrap_or_default();

    let mut config = BuildConfig::new(project_root)
        .with_target(target)
        .with_backend(backend);

    if let Some(cfg) = &file_config {
        if let Some(package) = &cfg.build.package {
            config = config.with_package(package);
        }
        if let Some(bin) = cfg.build.bin.as_ref().or(cfg.package.bin_name.as_ref()) {
            config = config.with_bin(bin);
        }
        if !cfg.build.features.is_empty() {
            config = config.with_features(cfg.build.features.iter().cloned());
        }
        config = config
            .with_no_default_features(cfg.build.no_default_features)
            .with_all_features(cfg.build.all_features)
            .with_strip(cfg.build.strip)
            .with_cargo_args(cfg.build.cargo_args.iter().cloned());
    }

    if let Some(package) = &args.package {
        config = config.with_package(package);
    }
    if let Some(bin) = &args.bin {
        config = config.with_bin(bin);
    }
    if !args.features.is_empty() {
        config.features = args.features.clone();
    }
    if args.no_default_features {
        config = config.with_no_default_features(true);
    }
    if args.all_features {
        config = config.with_all_features(true);
    }
    if args.strip {
        config = config.with_strip(true);
    }
    if !args.cargo_args.is_empty() {
        config = config.with_cargo_args(args.cargo_args.iter().cloned());
    }

    Ok(config)
}

pub fn resolve_package_plan(args: &PackageArgs) -> Result<ResolvedPackagePlan, String> {
    let project_root = resolve_project_root(args.project_dir.clone())?;
    let file_config = load_optional_config(&project_root, args.config.as_deref())?;

    let targets = if !args.targets.is_empty() {
        args.targets.clone()
    } else if let Some(cfg) = &file_config
        && !cfg.build.targets.is_empty()
    {
        cfg.build.targets.clone()
    } else {
        vec![LINUX_MUSL_TARGET.to_string()]
    };

    let mut config = ReleaseConfig::new(&project_root).with_target(&targets[0]);
    if let Some(cfg) = &file_config {
        if let Some(package) = &cfg.build.package {
            config = config.with_package(package);
        }
        if let Some(dist_dir) = &cfg.package.dist_dir {
            let resolved = if dist_dir.is_absolute() {
                dist_dir.clone()
            } else {
                project_root.join(dist_dir)
            };
            config = config.with_dist_dir(resolved);
        }
        if let Some(bin_name) = cfg.package.bin_name.as_ref().or(cfg.build.bin.as_ref()) {
            config = config.with_bin_name(bin_name);
        }
        for include in &cfg.package.include_files {
            config = config.with_include_file(include);
        }
    }

    if let Some(dist_dir) = &args.dist_dir {
        config = config.with_dist_dir(dist_dir);
    }
    if let Some(package) = &args.package {
        config = config.with_package(package);
    }
    if let Some(bin) = &args.bin {
        config = config.with_bin_name(bin);
    }
    for include in &args.include_files {
        config = config.with_include_file(include);
    }

    Ok(ResolvedPackagePlan {
        release_config: config,
        targets,
    })
}

fn run_package(args: PackageArgs) -> Result<(), String> {
    let plan = resolve_package_plan(&args)?;
    if plan.targets.len() == 1 {
        package_linux(&plan.release_config).map(|_| ())
    } else {
        let multi = package_linux_targets(&plan.release_config, &plan.targets)?;
        println!(
            "Unified manifest written to {}",
            multi.manifest_path.display()
        );
        Ok(())
    }
}

pub fn resolve_release_plan(args: &ReleaseArgs) -> Result<ResolvedReleasePlan, String> {
    let project_root = resolve_project_root(args.project_dir.clone())?;
    let file_config = load_optional_config(&project_root, args.config.as_deref())?;

    let targets = if !args.targets.is_empty() {
        args.targets.clone()
    } else if let Some(cfg) = &file_config
        && !cfg.build.targets.is_empty()
    {
        cfg.build.targets.clone()
    } else {
        vec![LINUX_MUSL_TARGET.to_string()]
    };

    let backend = args
        .backend
        .or_else(|| file_config.as_ref().and_then(|cfg| cfg.build.backend))
        .unwrap_or_default();

    let mut release_config = ReleaseConfig::new(&project_root)
        .with_target(&targets[0])
        .with_backend(backend);

    if let Some(cfg) = &file_config {
        if let Some(package) = &cfg.build.package {
            release_config = release_config.with_package(package);
        }
        if !cfg.build.features.is_empty() {
            release_config = release_config.with_features(cfg.build.features.iter().cloned());
        }
        release_config = release_config
            .with_no_default_features(cfg.build.no_default_features)
            .with_all_features(cfg.build.all_features)
            .with_strip(cfg.build.strip)
            .with_cargo_args(cfg.build.cargo_args.iter().cloned());

        if let Some(dist_dir) = &cfg.package.dist_dir {
            let resolved = if dist_dir.is_absolute() {
                dist_dir.clone()
            } else {
                project_root.join(dist_dir)
            };
            release_config = release_config.with_dist_dir(resolved);
        }
        if let Some(bin_name) = cfg.build.bin.as_ref().or(cfg.package.bin_name.as_ref()) {
            release_config = release_config.with_bin_name(bin_name);
        }
        for include in &cfg.package.include_files {
            release_config = release_config.with_include_file(include);
        }
    }

    if let Some(dist_dir) = &args.dist_dir {
        release_config = release_config.with_dist_dir(dist_dir);
    }
    if let Some(package) = &args.package {
        release_config = release_config.with_package(package);
    }
    if let Some(bin) = &args.bin {
        release_config = release_config.with_bin_name(bin);
    }
    if !args.features.is_empty() {
        release_config.features = args.features.clone();
    }
    if args.no_default_features {
        release_config = release_config.with_no_default_features(true);
    }
    if args.all_features {
        release_config = release_config.with_all_features(true);
    }
    if args.strip {
        release_config = release_config.with_strip(true);
    }
    if !args.cargo_args.is_empty() {
        release_config = release_config.with_cargo_args(args.cargo_args.iter().cloned());
    }
    for include in &args.include_files {
        release_config = release_config.with_include_file(include);
    }

    Ok(ResolvedReleasePlan {
        release_config,
        targets,
        file_config,
    })
}

pub fn render_release_dry_run_lines(
    plan: &ResolvedReleasePlan,
    args: &ReleaseArgs,
) -> Result<Vec<String>, String> {
    let mut lines = vec![format!(
        "[dry-run] release project={} backend={} targets=[{}] dist_dir={}",
        plan.release_config.project_root.display(),
        plan.release_config.backend,
        plan.targets.join(", "),
        plan.release_config.dist_dir.display()
    )];

    if args.upload {
        let cfg = plan.file_config.as_ref().ok_or_else(|| {
            format!(
                "`--upload` requires a configuration file ({DEFAULT_CONFIG_FILE}); run `linship init` to create one"
            )
        })?;
        let hosts = select_upload_hosts(cfg, &args.hosts, true)?;
        let metadata = read_project_metadata(&plan.release_config).ok();

        let mut preview_plans = Vec::new();
        for target in &plan.targets {
            let (local_primary, local_checksum, mode) = if args.upload_binary {
                let (target_dir, bin_name) = match &metadata {
                    Some(meta) => (meta.target_directory.clone(), meta.binary_name.clone()),
                    None => (
                        plan.release_config.project_root.join("target"),
                        plan.release_config
                            .bin_name
                            .clone()
                            .unwrap_or_else(|| "<binary>".to_string()),
                    ),
                };
                (
                    target_dir.join(target).join(RELEASE_PROFILE).join(bin_name),
                    None,
                    0o755,
                )
            } else {
                let release_name = match &metadata {
                    Some(meta) => format!("{}-v{}-{target}", meta.package_name, meta.version),
                    None => format!("<package>-v<version>-{target}"),
                };
                let archive = plan
                    .release_config
                    .dist_dir
                    .join(format!("{release_name}.tar.gz"));
                let checksum = args.upload_checksum.then(|| {
                    plan.release_config
                        .dist_dir
                        .join(format!("{release_name}.tar.gz.sha256"))
                });
                (archive, checksum, 0o644)
            };

            for host in &hosts {
                let host_cfg = cfg
                    .hosts
                    .get(host)
                    .ok_or_else(|| format!("host `{host}` is not defined in config"))?;
                if host_cfg.matches_target(target) {
                    if let Some(checksum_path) = &local_checksum {
                        let mut checksum_plan = plan_host_upload_preview(
                            cfg,
                            host,
                            checksum_path.clone(),
                            None,
                            0o644,
                        )?;
                        checksum_plan.post_upload.clear();
                        preview_plans.push(checksum_plan);
                    }
                    preview_plans.push(plan_host_upload_preview(
                        cfg,
                        host,
                        local_primary.clone(),
                        None,
                        mode,
                    )?);
                }
            }
        }

        if preview_plans.is_empty() {
            return Err(format!(
                "no selected hosts ({}) match the planned target(s) [{}]",
                hosts.join(", "),
                plan.targets.join(", ")
            ));
        }

        validate_upload_plans(&preview_plans)?;
        for upload_plan in &preview_plans {
            lines.push(render_upload_plan(upload_plan));
        }
    }

    Ok(lines)
}

fn run_release(args: ReleaseArgs) -> Result<(), String> {
    let plan = resolve_release_plan(&args)?;

    if args.dry_run {
        for line in render_release_dry_run_lines(&plan, &args)? {
            println!("{line}");
        }
        return Ok(());
    }

    let artifacts: Vec<(String, PathBuf, Option<PathBuf>)> = if plan.targets.len() == 1 {
        let output = release_linux(&plan.release_config)?;
        let (primary, checksum) = if args.upload_binary {
            (output.build.binary_path, None)
        } else {
            (
                output.package.archive_path,
                args.upload_checksum.then_some(output.package.checksum_path),
            )
        };
        vec![(output.build.target, primary, checksum)]
    } else {
        let multi = release_linux_targets(&plan.release_config, &plan.targets)?;
        println!(
            "Unified manifest written to {}",
            multi.manifest_path.display()
        );
        multi
            .releases
            .into_iter()
            .map(|release| {
                if args.upload_binary {
                    (release.build.target, release.build.binary_path, None)
                } else {
                    (
                        release.build.target,
                        release.package.archive_path,
                        args.upload_checksum
                            .then_some(release.package.checksum_path),
                    )
                }
            })
            .collect()
    };

    if args.upload {
        let cfg = plan.file_config.as_ref().ok_or_else(|| {
            format!(
                "`--upload` requires a configuration file ({DEFAULT_CONFIG_FILE}); run `linship init` to create one"
            )
        })?;
        let hosts = select_upload_hosts(cfg, &args.hosts, true)?;
        let upload_plans = build_release_upload_plans_with_checksums(cfg, &hosts, &artifacts)?;
        execute_upload_plans(
            cfg,
            &upload_plans,
            args.concurrency,
            args.known_hosts.as_deref(),
            args.connect_timeout,
            args.quiet,
        )?;
    }

    Ok(())
}

fn run_init(args: InitArgs) -> Result<(), String> {
    let path = args
        .path
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_FILE));
    let written = init_config_file(&path, args.force)?;
    println!("Created starter configuration at {}", written.display());
    Ok(())
}

pub fn collect_doctor_report(args: &DoctorArgs) -> Result<DoctorReport, String> {
    let project_root = resolve_project_root(args.project_dir.clone())?;
    let mut checks = Vec::new();

    let config_path = args
        .config
        .clone()
        .unwrap_or_else(|| project_root.join(DEFAULT_CONFIG_FILE));
    let file_config = if args.config.is_some() || config_path.is_file() {
        match LinshipConfig::from_file(&config_path) {
            Ok(cfg) => {
                checks.push(DoctorCheck {
                    name: "config".to_string(),
                    status: CheckStatus::Ok,
                    detail: format!(
                        "{} (valid; {} host(s) configured)",
                        config_path.display(),
                        cfg.hosts.len()
                    ),
                    hint: None,
                });
                Some(cfg)
            }
            Err(error) => {
                checks.push(DoctorCheck {
                    name: "config".to_string(),
                    status: CheckStatus::Fail,
                    detail: format!("{}: {error}", config_path.display()),
                    hint: Some(
                        "Fix the configuration error or regenerate with `linship init`."
                            .to_string(),
                    ),
                });
                None
            }
        }
    } else {
        checks.push(DoctorCheck {
            name: "config".to_string(),
            status: CheckStatus::Warn,
            detail: format!("{} not found", config_path.display()),
            hint: Some("Run `linship init` to create a starter configuration.".to_string()),
        });
        None
    };

    let backend = args
        .backend
        .or_else(|| file_config.as_ref().and_then(|cfg| cfg.build.backend))
        .unwrap_or_default();
    let targets = file_config
        .as_ref()
        .filter(|cfg| !cfg.build.targets.is_empty())
        .map(|cfg| cfg.build.targets.clone())
        .unwrap_or_else(|| vec![LINUX_MUSL_TARGET.to_string()]);
    let tooling = BuildTooling::from_env();

    checks.push(probe_tool(
        "cargo",
        &tooling.cargo,
        &["--version"],
        true,
        "Install Rust via https://rustup.rs or set LINSHIP_CARGO.",
    ));

    match backend {
        BuildBackend::Zigbuild => {
            checks.push(probe_tool(
                "rustup",
                &tooling.rustup,
                &["--version"],
                true,
                "Install rustup via https://rustup.rs or set LINSHIP_RUSTUP.",
            ));
            checks.push(probe_tool(
                "cargo-zigbuild",
                &tooling.cargo_zigbuild,
                &["--version"],
                true,
                "Install it with `cargo install --locked cargo-zigbuild` or set LINSHIP_CARGO_ZIGBUILD.",
            ));
            checks.push(probe_tool(
                "zig",
                &tooling.zig,
                &["version"],
                true,
                "Install Zig (e.g. `winget install zig.zig`, `brew install zig`, or your Linux package manager) or set LINSHIP_ZIG.",
            ));
            checks.extend(probe_rustup_targets(&tooling.rustup, &targets));
        }
        BuildBackend::Cross => {
            checks.push(probe_tool(
                "cross",
                &tooling.cross,
                &["--version"],
                true,
                "Install it with `cargo install --locked cross` (requires Docker or Podman) or set LINSHIP_CROSS.",
            ));
        }
        BuildBackend::Cargo => {
            checks.push(probe_tool(
                "rustup",
                &tooling.rustup,
                &["--version"],
                true,
                "Install rustup via https://rustup.rs or set LINSHIP_RUSTUP.",
            ));
            checks.extend(probe_rustup_targets(&tooling.rustup, &targets));
        }
    }

    let kh_path = file_config
        .as_ref()
        .and_then(|cfg| cfg.ssh_connect_options(None).known_hosts_path)
        .or_else(|| default_known_hosts_path().ok());
    match kh_path {
        Some(path) if path.is_file() => checks.push(DoctorCheck {
            name: "known_hosts".to_string(),
            status: CheckStatus::Ok,
            detail: format!("{}", path.display()),
            hint: None,
        }),
        Some(path) => checks.push(DoctorCheck {
            name: "known_hosts".to_string(),
            status: CheckStatus::Warn,
            detail: format!("{} does not exist yet", path.display()),
            hint: Some(
                "Will be created automatically on first connection when `host_key_checking = \"accept-new\"`."
                    .to_string(),
            ),
        }),
        None => checks.push(DoctorCheck {
            name: "known_hosts".to_string(),
            status: CheckStatus::Warn,
            detail: "unable to resolve default ~/.ssh/known_hosts path".to_string(),
            hint: Some("Set HOME/USERPROFILE or configure `[deploy].known_hosts`.".to_string()),
        }),
    }

    Ok(DoctorReport { checks })
}

fn probe_tool(name: &str, program: &str, args: &[&str], required: bool, hint: &str) -> DoctorCheck {
    match run_output(program, args) {
        Ok(output) if output.status_code == 0 => {
            let version = output
                .stdout
                .lines()
                .next()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .unwrap_or("available");
            DoctorCheck {
                name: name.to_string(),
                status: CheckStatus::Ok,
                detail: format!("{version} ({program})"),
                hint: None,
            }
        }
        Ok(output) => DoctorCheck {
            name: name.to_string(),
            status: if required {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            detail: format!("`{program}` exited with status {}", output.status_code),
            hint: Some(hint.to_string()),
        },
        Err(error) => DoctorCheck {
            name: name.to_string(),
            status: if required {
                CheckStatus::Fail
            } else {
                CheckStatus::Warn
            },
            detail: error,
            hint: Some(hint.to_string()),
        },
    }
}

fn probe_rustup_targets(rustup: &str, targets: &[String]) -> Vec<DoctorCheck> {
    let installed: Vec<String> = match run_output(rustup, &["target", "list", "--installed"]) {
        Ok(output) if output.status_code == 0 => output
            .stdout
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToString::to_string)
            .collect(),
        _ => {
            return vec![DoctorCheck {
                name: "rustup-targets".to_string(),
                status: CheckStatus::Warn,
                detail: "unable to query installed rustup targets".to_string(),
                hint: Some(format!(
                    "Ensure `{rustup} target list --installed` works in this shell."
                )),
            }];
        }
    };

    targets
        .iter()
        .map(|target| {
            if installed.iter().any(|item| item == target) {
                DoctorCheck {
                    name: format!("target:{target}"),
                    status: CheckStatus::Ok,
                    detail: "installed".to_string(),
                    hint: None,
                }
            } else {
                DoctorCheck {
                    name: format!("target:{target}"),
                    status: CheckStatus::Warn,
                    detail: "not installed yet".to_string(),
                    hint: Some(format!(
                        "Run `rustup target add {target}` (or let `linship build` install it automatically)."
                    )),
                }
            }
        })
        .collect()
}

fn run_doctor(args: DoctorArgs) -> Result<(), String> {
    let report = collect_doctor_report(&args)?;
    println!("{}", report.render());
    if report.has_failures() {
        Err("linship doctor detected one or more failed checks".to_string())
    } else {
        Ok(())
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
    let base = format!(
        "[dry-run] {}: {} -> {} (mode {:o}) via {}",
        plan.host_name,
        plan.local_file.display(),
        plan.remote_path,
        plan.file_mode,
        plan.route_display()
    );
    if plan.post_upload.is_empty() {
        base
    } else {
        format!("{base} | post_upload: [{}]", plan.post_upload.join(" && "))
    }
}

pub fn build_release_upload_plans(
    config: &LinshipConfig,
    hosts: &[String],
    artifacts: &[(String, PathBuf)],
) -> Result<Vec<UploadPlan>, String> {
    let wrapped: Vec<(String, PathBuf, Option<PathBuf>)> = artifacts
        .iter()
        .map(|(target, path)| (target.clone(), path.clone(), None))
        .collect();
    build_release_upload_plans_with_checksums(config, hosts, &wrapped)
}

pub fn build_release_upload_plans_with_checksums(
    config: &LinshipConfig,
    hosts: &[String],
    artifacts: &[(String, PathBuf, Option<PathBuf>)],
) -> Result<Vec<UploadPlan>, String> {
    let mut upload_plans = Vec::new();
    for (target, artifact, checksum) in artifacts {
        for host in hosts {
            let host_cfg = config
                .hosts
                .get(host)
                .ok_or_else(|| format!("host `{host}` is not defined in config"))?;
            if host_cfg.matches_target(target) {
                if let Some(checksum_path) = checksum {
                    let mut checksum_plan =
                        plan_host_upload(config, host, Some(checksum_path), None)?;
                    // Sidecar checksum uploads do not re-trigger post_upload hooks.
                    checksum_plan.post_upload.clear();
                    upload_plans.push(checksum_plan);
                }
                upload_plans.push(plan_host_upload(config, host, Some(artifact), None)?);
            }
        }
    }

    if upload_plans.is_empty() {
        let target_list: Vec<&str> = artifacts
            .iter()
            .map(|(target, _, _)| target.as_str())
            .collect();
        return Err(format!(
            "no selected hosts ({}) match the built target(s) [{}]",
            hosts.join(", "),
            target_list.join(", ")
        ));
    }

    validate_upload_plans(&upload_plans)?;
    Ok(upload_plans)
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
    validate_upload_plans(&plans)?;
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

    execute_upload_plans(
        &config,
        &plans,
        args.concurrency,
        args.known_hosts.as_deref(),
        args.connect_timeout,
        args.quiet,
    )
}

pub fn resolve_cli_ssh_options(
    config: &LinshipConfig,
    host_name: Option<&str>,
    cli_known_hosts: Option<&Path>,
    cli_connect_timeout: Option<u64>,
) -> Result<SshConnectOptions, String> {
    if cli_connect_timeout == Some(0) {
        return Err("`--connect-timeout` must be greater than 0 seconds".to_string());
    }

    let mut options = config.ssh_connect_options(host_name);
    if let Some(known_hosts) = cli_known_hosts {
        options.known_hosts_path = Some(known_hosts.to_path_buf());
    }
    if let Some(secs) = cli_connect_timeout {
        options.connect_timeout = Duration::from_secs(secs);
    }
    Ok(options)
}

fn execute_upload_plans(
    config: &LinshipConfig,
    plans: &[UploadPlan],
    concurrency: usize,
    cli_known_hosts: Option<&Path>,
    cli_connect_timeout: Option<u64>,
    quiet: bool,
) -> Result<(), String> {
    if cli_connect_timeout == Some(0) {
        return Err("`--connect-timeout` must be greater than 0 seconds".to_string());
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("failed to initialize async runtime: {error}"))?;
    let progress = stderr_progress_callback(!quiet);

    runtime.block_on(async {
        let outcomes = execute_upload_batch_with_progress(
            config,
            plans,
            |host| {
                resolve_cli_ssh_options(config, Some(host), cli_known_hosts, cli_connect_timeout)
                    .expect("validated connect timeout")
            },
            concurrency,
            progress,
        )
        .await?;
        for outcome in outcomes {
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

    use super::{
        Cli, Command, build_release_upload_plans, build_upload_plans, init_config_file,
        normalize_args, render_upload_plan, resolve_build_config, resolve_cli_ssh_options,
        resolve_package_plan, resolve_release_plan, run,
    };
    use crate::BuildBackend;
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
                assert_eq!(build.target.as_deref(), Some("aarch64-unknown-linux-musl"));
                assert_eq!(build.backend, Some(BuildBackend::Cross));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn init_writes_valid_linship_toml_and_guards_overwrite() {
        let dir = temp_dir("init");
        let cfg_path = dir.join("linship.toml");

        init_config_file(&cfg_path, false).unwrap();
        let parsed = LinshipConfig::from_file(&cfg_path).unwrap();
        assert_eq!(parsed.build.targets, vec!["x86_64-unknown-linux-musl"]);
        assert!(parsed.hosts.contains_key("jump-bastion"));
        assert!(parsed.hosts.contains_key("prod"));

        // Without --force it refuses to overwrite
        let err = init_config_file(&cfg_path, false).unwrap_err();
        assert!(err.contains("already exists"));

        // With --force it overwrites cleanly
        init_config_file(&cfg_path, true).unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn release_plan_merges_linship_toml_defaults_and_cli_overrides() {
        let dir = temp_dir("release-plan");
        let cfg_path = dir.join("linship.toml");
        fs::write(
            &cfg_path,
            r#"
[build]
targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
backend = "cross"

[package]
dist_dir = "artifacts"
bin_name = "demo-bin"
include_files = ["extra.conf"]

[hosts.prod]
host = "10.0.0.2"
user = "deploy"
remote_dir = "/srv/demo"
"#,
        )
        .unwrap();

        let cli = Cli::try_parse_from([
            "linship",
            "release",
            "--project-dir",
            dir.to_str().unwrap(),
            "--upload",
            "--dry-run",
        ])
        .unwrap();

        let Command::Release(release_args) = cli.command else {
            panic!("expected release command");
        };
        let plan = resolve_release_plan(&release_args).unwrap();
        assert_eq!(plan.targets.len(), 2);
        assert_eq!(plan.release_config.backend, BuildBackend::Cross);
        assert_eq!(plan.release_config.dist_dir, dir.join("artifacts"));
        assert_eq!(plan.release_config.bin_name.as_deref(), Some("demo-bin"));
        assert_eq!(
            plan.release_config.include_files,
            vec![PathBuf::from("extra.conf")]
        );

        // Executing --dry-run succeeds without running cargo or opening SSH connections
        run(Cli {
            command: Command::Release(release_args),
        })
        .unwrap();

        let _ = fs::remove_dir_all(&dir);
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

    #[test]
    fn dry_run_renders_post_upload_hooks_and_checksum_sidecar_skips_hooks() {
        use super::build_release_upload_plans_with_checksums;

        let dir = temp_dir("post-upload-dry-run");
        let archive = dir.join("app.tar.gz");
        let checksum = dir.join("app.tar.gz.sha256");
        fs::write(&archive, b"archive").unwrap();
        fs::write(&checksum, b"deadbeef  app.tar.gz\n").unwrap();

        let config = LinshipConfig::parse_str(
            r#"
[hosts.prod]
host = "10.0.0.2"
user = "deploy"
remote_dir = "/srv/app"
post_upload = ["cd {remote_dir} && sha256sum -c {file_name}.sha256", "systemctl restart app"]
"#,
            dir.clone(),
        )
        .unwrap();

        let plans = build_release_upload_plans_with_checksums(
            &config,
            &["prod".to_string()],
            &[(
                "x86_64-unknown-linux-musl".to_string(),
                archive,
                Some(checksum),
            )],
        )
        .unwrap();
        assert_eq!(plans.len(), 2);
        // Checksum uploaded first without triggering hooks
        assert!(plans[0].remote_path.ends_with(".sha256"));
        assert!(plans[0].post_upload.is_empty());
        // Archive carries rendered hooks
        assert!(plans[1].remote_path.ends_with("app.tar.gz"));
        let rendered = render_upload_plan(&plans[1]);
        assert!(rendered.contains("post_upload:"));
        assert!(rendered.contains("sha256sum -c app.tar.gz.sha256"));
        assert!(rendered.contains("systemctl restart app"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn release_dry_run_renders_full_hop_routes_and_post_upload_without_built_artifacts() {
        use super::render_release_dry_run_lines;

        let dir = temp_dir("release-dry-run-preview");
        fs::write(
            dir.join("linship.toml"),
            r#"
[build]
targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]

[hosts.bastion]
host = "10.0.0.1"
user = "root"
password = "bastion-secret"

[hosts.prod-x86]
host = "10.0.0.10"
user = "deploy"
remote_dir = "/srv/app"
target = "x86_64-unknown-linux-musl"
proxy_jump = "bastion"
post_upload = "systemctl restart app"

[hosts.prod-arm]
host = "10.0.0.11"
user = "deploy"
remote_dir = "/srv/app"
target = "aarch64-unknown-linux-musl"
"#,
        )
        .unwrap();

        let cli = Cli::try_parse_from([
            "linship",
            "release",
            "--project-dir",
            dir.to_str().unwrap(),
            "--upload",
            "--upload-checksum",
            "--dry-run",
        ])
        .unwrap();
        let Command::Release(release_args) = cli.command else {
            panic!("expected release command");
        };
        let plan = resolve_release_plan(&release_args).unwrap();
        let lines = render_release_dry_run_lines(&plan, &release_args).unwrap();
        let joined = lines.join("\n");

        assert!(joined.contains("prod-x86:"));
        assert!(joined.contains("prod-arm:"));
        assert!(joined.contains("root@10.0.0.1"));
        assert!(joined.contains("deploy@10.0.0.10"));
        assert!(joined.contains(".tar.gz.sha256"));
        assert!(joined.contains("post_upload: [systemctl restart app]"));
        assert!(!joined.contains("bastion-secret"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn doctor_reports_invalid_config_as_failure() {
        use super::{CheckStatus, collect_doctor_report};

        let dir = temp_dir("doctor-bad-cfg");
        let bad_cfg = dir.join("linship.toml");
        fs::write(&bad_cfg, "unknown_key = 123\n").unwrap();

        let cli = Cli::try_parse_from([
            "linship",
            "doctor",
            "--project-dir",
            dir.to_str().unwrap(),
            "--config",
            bad_cfg.to_str().unwrap(),
        ])
        .unwrap();
        let Command::Doctor(doctor_args) = cli.command else {
            panic!("expected doctor command");
        };
        let report = collect_doctor_report(&doctor_args).unwrap();
        assert!(report.has_failures());
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.name == "config" && c.status == CheckStatus::Fail)
        );
        let rendered = report.render();
        assert!(rendered.contains("[FAIL] config:"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn release_upload_plans_filter_hosts_by_target_and_block_binary_collisions() {
        let dir = temp_dir("release-target-filter");
        let x86_dir = dir.join("x86");
        let arm_dir = dir.join("arm");
        fs::create_dir_all(&x86_dir).unwrap();
        fs::create_dir_all(&arm_dir).unwrap();
        let x86_bin = x86_dir.join("my-app");
        let arm_bin = arm_dir.join("my-app");
        fs::write(&x86_bin, b"x86-bin").unwrap();
        fs::write(&arm_bin, b"arm-bin").unwrap();

        let filtered_cfg = LinshipConfig::parse_str(
            r#"
[hosts.prod-x86]
host = "10.0.0.1"
user = "deploy"
remote_dir = "/srv/app"
target = "x86_64-unknown-linux-musl"

[hosts.prod-arm]
host = "10.0.0.2"
user = "deploy"
remote_dir = "/srv/app"
target = "aarch64-unknown-linux-musl"
"#,
            dir.clone(),
        )
        .unwrap();

        let artifacts = vec![
            ("x86_64-unknown-linux-musl".to_string(), x86_bin.clone()),
            ("aarch64-unknown-linux-musl".to_string(), arm_bin.clone()),
        ];
        let hosts = vec!["prod-x86".to_string(), "prod-arm".to_string()];

        let plans = build_release_upload_plans(&filtered_cfg, &hosts, &artifacts).unwrap();
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].host_name, "prod-x86");
        assert_eq!(plans[0].local_file, x86_bin);
        assert_eq!(plans[1].host_name, "prod-arm");
        assert_eq!(plans[1].local_file, arm_bin);

        // Without per-host target filters, uploading identically named binaries collides
        let unfiltered_cfg = LinshipConfig::parse_str(
            r#"
[hosts.prod]
host = "10.0.0.1"
user = "deploy"
remote_dir = "/srv/app"
"#,
            dir.clone(),
        )
        .unwrap();
        let err = build_release_upload_plans(&unfiltered_cfg, &["prod".to_string()], &artifacts)
            .unwrap_err();
        assert!(err.contains("upload collision on host `prod`"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merges_build_flags_from_linship_toml_and_cli_overrides() {
        let dir = temp_dir("build-flags");
        fs::write(
            dir.join("linship.toml"),
            r#"
[build]
targets = ["x86_64-unknown-linux-musl"]
package = "ws-member"
bin = "server"
features = ["default-feat"]
strip = true
cargo_args = ["--locked"]
"#,
        )
        .unwrap();

        let cli = Cli::try_parse_from([
            "linship",
            "build",
            "--project-dir",
            dir.to_str().unwrap(),
            "--features",
            "prod,metrics",
            "--no-default-features",
            "--",
            "--verbose",
        ])
        .unwrap();

        let Command::Build(build_args) = cli.command else {
            panic!("expected build command");
        };
        let cfg = resolve_build_config(&build_args).unwrap();
        assert_eq!(cfg.package.as_deref(), Some("ws-member"));
        assert_eq!(cfg.bin.as_deref(), Some("server"));
        assert_eq!(cfg.features, vec!["prod", "metrics"]);
        assert!(cfg.no_default_features);
        assert!(cfg.strip);
        assert_eq!(cfg.cargo_args, vec!["--locked", "--verbose"]);

        let rel_cli = Cli::try_parse_from([
            "linship",
            "release",
            "--project-dir",
            dir.to_str().unwrap(),
            "-p",
            "override-pkg",
            "--all-features",
            "--dry-run",
        ])
        .unwrap();
        let Command::Release(rel_args) = rel_cli.command else {
            panic!("expected release command");
        };
        let plan = resolve_release_plan(&rel_args).unwrap();
        let build_cfg = plan.release_config.build_config();
        assert_eq!(build_cfg.package.as_deref(), Some("override-pkg"));
        assert_eq!(build_cfg.bin.as_deref(), Some("server"));
        assert!(build_cfg.all_features);
        assert!(build_cfg.strip);
        assert_eq!(build_cfg.cargo_args, vec!["--locked"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cli_ssh_flags_override_config_defaults() {
        use std::path::Path;
        use std::time::Duration;

        let config = LinshipConfig::parse_str(
            r#"
[deploy]
connect_timeout_secs = 25
keepalive_interval_secs = 10
known_hosts = "config_known_hosts"

[hosts.prod]
host = "10.0.0.1"
user = "deploy"
"#,
            PathBuf::from("/tmp/proj"),
        )
        .unwrap();

        let opts = resolve_cli_ssh_options(
            &config,
            Some("prod"),
            Some(Path::new("/custom/known_hosts")),
            Some(45),
        )
        .unwrap();
        assert_eq!(opts.connect_timeout, Duration::from_secs(45));
        assert_eq!(opts.keepalive_interval, Some(Duration::from_secs(10)));
        assert_eq!(
            opts.known_hosts_path,
            Some(PathBuf::from("/custom/known_hosts"))
        );

        assert!(resolve_cli_ssh_options(&config, Some("prod"), None, Some(0)).is_err());
    }

    #[test]
    fn package_plan_supports_multiple_targets_from_config_and_cli() {
        let dir = temp_dir("pkg-multi-target");
        fs::write(
            dir.join("linship.toml"),
            r#"
[build]
targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
"#,
        )
        .unwrap();

        let cli_from_cfg =
            Cli::try_parse_from(["linship", "package", "--project-dir", dir.to_str().unwrap()])
                .unwrap();
        let Command::Package(pkg_args) = cli_from_cfg.command else {
            panic!("expected package command");
        };
        let plan = resolve_package_plan(&pkg_args).unwrap();
        assert_eq!(
            plan.targets,
            vec!["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
        );

        let cli_override = Cli::try_parse_from([
            "linship",
            "package",
            "--project-dir",
            dir.to_str().unwrap(),
            "--target",
            "aarch64-unknown-linux-musl",
        ])
        .unwrap();
        let Command::Package(pkg_args2) = cli_override.command else {
            panic!("expected package command");
        };
        let plan2 = resolve_package_plan(&pkg_args2).unwrap();
        assert_eq!(plan2.targets, vec!["aarch64-unknown-linux-musl"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
