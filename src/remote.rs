use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;

pub const DEFAULT_REMOTE_CONFIG_FILE: &str = "linux-packager.toml";

#[derive(Clone, Debug, Deserialize)]
pub struct RemoteConfig {
    #[serde(default)]
    pub hosts: BTreeMap<String, HostConfig>,
    #[serde(skip)]
    pub base_dir: PathBuf,
}

impl RemoteConfig {
    pub fn from_project(project_root: impl AsRef<Path>) -> Result<Self, String> {
        Self::from_file(project_root.as_ref().join(DEFAULT_REMOTE_CONFIG_FILE))
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let content = fs::read_to_string(path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let mut config: Self = toml::from_str(&content)
            .map_err(|error| format!("failed to parse {}: {error}", path.display()))?;
        config.base_dir = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.hosts.is_empty() {
            return Err("remote config does not define any [hosts.*] entries".to_string());
        }

        for (name, host) in &self.hosts {
            if host.host.trim().is_empty() {
                return Err(format!("host `{name}` requires a non-empty `host` field"));
            }

            if host.proxy_jump.is_some() && !host.proxy_jumps.is_empty() {
                return Err(format!(
                    "host `{name}` cannot define both `proxy_jump` and `proxy_jumps`"
                ));
            }

            if let Some(port) = &host.port {
                validate_port(name, port)?;
            }

            if let Some(proxy_jump) = &host.proxy_jump {
                validate_host_ref(&self.hosts, name, proxy_jump)?;
            }

            for proxy_jump in &host.proxy_jumps {
                validate_host_ref(&self.hosts, name, proxy_jump)?;
            }

            resolve_proxy_route(self, name)?;
        }

        Ok(())
    }

    pub fn hosts_with_local_file(&self) -> Vec<String> {
        self.hosts
            .iter()
            .filter(|(_, host)| host.local_file.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct HostConfig {
    pub host: String,
    pub user: Option<String>,
    pub port: Option<PortValue>,
    pub password: Option<String>,
    pub remote_dir: Option<String>,
    pub local_file: Option<PathBuf>,
    pub proxy_jump: Option<String>,
    #[serde(default)]
    pub proxy_jumps: Vec<String>,
}

impl HostConfig {
    fn has_password(&self) -> bool {
        self.password
            .as_deref()
            .is_some_and(|password| !password.trim().is_empty())
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum PortValue {
    Integer(u16),
    String(String),
}

impl PortValue {
    fn as_ssh_value(&self) -> String {
        match self {
            Self::Integer(port) => port.to_string(),
            Self::String(port) => port.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RemoteCommandOptions {
    pub ssh: String,
    pub sshpass: String,
    pub plink: String,
    pub backend: RemoteBackend,
    pub auto_install_plink: bool,
}

impl RemoteCommandOptions {
    pub fn from_env() -> Self {
        Self {
            ssh: std::env::var("XBUILD_SSH").unwrap_or_else(|_| "ssh".to_string()),
            sshpass: std::env::var("XBUILD_SSHPASS").unwrap_or_else(|_| "sshpass".to_string()),
            plink: std::env::var("XBUILD_PLINK").unwrap_or_else(|_| "plink".to_string()),
            backend: RemoteBackend::from_env(),
            auto_install_plink: true,
        }
    }
}

impl Default for RemoteCommandOptions {
    fn default() -> Self {
        Self::from_env()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteBackend {
    Auto,
    OpenSsh,
    Putty,
}

impl RemoteBackend {
    fn from_env() -> Self {
        match std::env::var("XBUILD_REMOTE_BACKEND") {
            Ok(value) if value.eq_ignore_ascii_case("openssh") => Self::OpenSsh,
            Ok(value) if value.eq_ignore_ascii_case("putty") => Self::Putty,
            _ => Self::Auto,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PreparedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub envs: Vec<(String, String)>,
    pub stdin_file: Option<PathBuf>,
    pub stdin_text: Option<String>,
    pub password_file: Option<String>,
    pub auto_install_plink: bool,
    pub preflight_commands: Vec<PreparedCommand>,
    pub discover_putty_host_key: bool,
}

impl PreparedCommand {
    pub fn redacted_display(&self) -> String {
        let mut parts = Vec::new();

        for (name, _) in &self.envs {
            if name == "SSHPASS" {
                parts.push("SSHPASS=***".to_string());
            } else {
                parts.push(format!("{name}=***"));
            }
        }

        parts.push(self.program.clone());
        parts.extend(self.args.iter().map(|arg| {
            if arg == PASSWORD_FILE_PLACEHOLDER {
                "<password-file>".to_string()
            } else {
                arg.clone()
            }
        }));
        parts
            .iter()
            .map(|part| quote_command_part(part))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub fn run_inherited(&self) -> Result<i32, String> {
        let mut discovered_putty_host_key = None;

        for preflight_command in &self.preflight_commands {
            if preflight_command.discover_putty_host_key {
                let output = preflight_command.run_single_captured()?;

                if output.status_code == 0 {
                    continue;
                }

                let combined_output = format!("{}\n{}", output.stdout, output.stderr);
                if let Some(host_key) = parse_putty_host_key(&combined_output) {
                    discovered_putty_host_key = Some(host_key);
                    continue;
                }

                output.write_inherited();
                return Ok(output.status_code);
            }

            let status_code = preflight_command.run_single_inherited(None)?;
            if status_code != 0 {
                return Ok(status_code);
            }
        }

        self.run_single_inherited(discovered_putty_host_key.as_deref())
    }

    fn run_single_inherited(&self, putty_host_key: Option<&str>) -> Result<i32, String> {
        let program = if self.auto_install_plink {
            ensure_windows_plink_installed(&self.program)?
        } else {
            self.program.clone()
        };

        let password_file = match &self.password_file {
            Some(password) => Some(TemporaryPasswordFile::new(password)?),
            None => None,
        };
        let args = self.resolved_args(password_file.as_ref(), putty_host_key);

        let mut command = Command::new(&program);
        command
            .args(&args)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());

        if let Some(stdin_file) = &self.stdin_file {
            let file = File::open(stdin_file)
                .map_err(|error| format!("failed to open {}: {error}", stdin_file.display()))?;
            command.stdin(Stdio::from(file));
        } else if self.stdin_text.is_some() {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::inherit());
        }

        for (name, value) in &self.envs {
            command.env(name, value);
        }

        let status = if let Some(stdin_text) = &self.stdin_text {
            let mut child = command
                .spawn()
                .map_err(|error| format!("failed to run {program}: {error}"))?;

            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| format!("failed to open stdin for {program}"))?;
            stdin
                .write_all(stdin_text.as_bytes())
                .map_err(|error| format!("failed to write stdin for {program}: {error}"))?;
            drop(stdin);

            child
                .wait()
                .map_err(|error| format!("failed to wait for {program}: {error}"))?
        } else {
            command
                .status()
                .map_err(|error| format!("failed to run {program}: {error}"))?
        };

        Ok(status.code().unwrap_or(1))
    }

    fn run_single_captured(&self) -> Result<CapturedCommandOutput, String> {
        let program = if self.auto_install_plink {
            ensure_windows_plink_installed(&self.program)?
        } else {
            self.program.clone()
        };
        let password_file = match &self.password_file {
            Some(password) => Some(TemporaryPasswordFile::new(password)?),
            None => None,
        };
        let args = self.resolved_args(password_file.as_ref(), None);

        let output = Command::new(&program)
            .args(&args)
            .envs(self.envs.iter().map(|(name, value)| (name, value)))
            .output()
            .map_err(|error| format!("failed to run {program}: {error}"))?;

        Ok(CapturedCommandOutput {
            status_code: output.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        })
    }

    fn resolved_args(
        &self,
        password_file: Option<&TemporaryPasswordFile>,
        putty_host_key: Option<&str>,
    ) -> Vec<String> {
        let args = self
            .args
            .iter()
            .map(|arg| {
                if arg == PASSWORD_FILE_PLACEHOLDER {
                    password_file
                        .map(|file| file.path.to_string_lossy().to_string())
                        .unwrap_or_else(|| arg.clone())
                } else {
                    arg.clone()
                }
            })
            .collect::<Vec<_>>();

        match putty_host_key {
            Some(host_key) => with_plink_host_key_arg(args, host_key),
            None => args,
        }
    }
}

#[derive(Clone, Debug)]
struct CapturedCommandOutput {
    status_code: i32,
    stdout: String,
    stderr: String,
}

impl CapturedCommandOutput {
    fn write_inherited(&self) {
        print!("{}", self.stdout);
        eprint!("{}", self.stderr);
    }
}

#[derive(Clone, Debug)]
pub struct FileUploadOutput {
    pub host_name: String,
    pub local_file: PathBuf,
    pub remote_destination: String,
    pub command: PreparedCommand,
    pub status_code: i32,
}

pub fn prepare_file_upload(
    config: &RemoteConfig,
    host_name: &str,
) -> Result<PreparedCommand, String> {
    prepare_file_upload_with_options(config, host_name, &RemoteCommandOptions::default())
}

pub fn prepare_file_upload_with_options(
    config: &RemoteConfig,
    host_name: &str,
    options: &RemoteCommandOptions,
) -> Result<PreparedCommand, String> {
    let transfer = prepare_transfer(config, host_name)?;
    let backend = select_backend(&transfer.host, options);
    let remote_command = remote_upload_command(&transfer.remote_dir, &transfer.remote_file_name);

    match backend {
        RemoteBackend::OpenSsh | RemoteBackend::Auto => {
            prepare_openssh_upload(options, transfer, remote_command)
        }
        RemoteBackend::Putty => prepare_putty_upload(options, transfer, remote_command),
    }
}

fn prepare_openssh_upload(
    options: &RemoteCommandOptions,
    transfer: PreparedTransfer,
    remote_command: String,
) -> Result<PreparedCommand, String> {
    let mut ssh_args = Vec::new();

    if !transfer.proxy_route.is_empty() {
        ssh_args.push("-J".to_string());
        ssh_args.push(proxy_jump_arg(&transfer.proxy_route)?);
    }

    if let Some(port) = &transfer.host.port {
        ssh_args.push("-p".to_string());
        ssh_args.push(port.as_ssh_value());
    }

    ssh_args.push(endpoint(&transfer.host_name, &transfer.host, false)?);
    ssh_args.push(remote_command);

    if transfer.host.has_password() {
        let mut args = vec!["-e".to_string(), options.ssh.clone()];
        args.extend(ssh_args);
        Ok(PreparedCommand {
            program: options.sshpass.clone(),
            args,
            envs: vec![(
                "SSHPASS".to_string(),
                transfer.host.password.clone().unwrap_or_default(),
            )],
            stdin_file: Some(transfer.local_file),
            stdin_text: None,
            password_file: None,
            auto_install_plink: false,
            preflight_commands: Vec::new(),
            discover_putty_host_key: false,
        })
    } else {
        Ok(PreparedCommand {
            program: options.ssh.clone(),
            args: ssh_args,
            envs: Vec::new(),
            stdin_file: Some(transfer.local_file),
            stdin_text: None,
            password_file: None,
            auto_install_plink: false,
            preflight_commands: Vec::new(),
            discover_putty_host_key: false,
        })
    }
}

fn prepare_putty_upload(
    options: &RemoteCommandOptions,
    transfer: PreparedTransfer,
    remote_command: String,
) -> Result<PreparedCommand, String> {
    let mut plink_args = vec![
        "-ssh".to_string(),
        "-batch".to_string(),
        "-no-antispoof".to_string(),
    ];
    let proxy_command = if transfer.proxy_route.is_empty() {
        None
    } else {
        Some(openssh_proxy_command(options, &transfer.proxy_route)?)
    };

    if let Some(proxy_command) = &proxy_command {
        plink_args.push("-proxycmd".to_string());
        plink_args.push(proxy_command.clone());
    }

    if let Some(port) = &transfer.host.port {
        plink_args.push("-P".to_string());
        plink_args.push(port.as_ssh_value());
    }

    if transfer.host.has_password() {
        plink_args.push("-pwfile".to_string());
        plink_args.push(PASSWORD_FILE_PLACEHOLDER.to_string());
    }

    plink_args.push(endpoint(&transfer.host_name, &transfer.host, false)?);
    plink_args.push(remote_command);
    let preflight_commands = if transfer.host.has_password() {
        vec![prepare_putty_cache_preflight(
            options,
            &transfer,
            proxy_command.as_deref(),
        )?]
    } else {
        Vec::new()
    };

    Ok(PreparedCommand {
        program: options.plink.clone(),
        args: plink_args,
        envs: Vec::new(),
        stdin_file: Some(transfer.local_file),
        stdin_text: None,
        password_file: transfer.host.password.clone(),
        auto_install_plink: true,
        preflight_commands,
        discover_putty_host_key: false,
    })
}

fn prepare_putty_cache_preflight(
    options: &RemoteCommandOptions,
    transfer: &PreparedTransfer,
    proxy_command: Option<&str>,
) -> Result<PreparedCommand, String> {
    let mut args = vec![
        "-ssh".to_string(),
        "-batch".to_string(),
        "-no-antispoof".to_string(),
    ];

    if let Some(proxy_command) = proxy_command {
        args.push("-proxycmd".to_string());
        args.push(proxy_command.to_string());
    }

    if let Some(port) = &transfer.host.port {
        args.push("-P".to_string());
        args.push(port.as_ssh_value());
    }

    args.push("-pwfile".to_string());
    args.push(PASSWORD_FILE_PLACEHOLDER.to_string());
    args.push(endpoint(&transfer.host_name, &transfer.host, false)?);
    args.push("exit".to_string());

    Ok(PreparedCommand {
        program: options.plink.clone(),
        args,
        envs: Vec::new(),
        stdin_file: None,
        stdin_text: None,
        password_file: transfer.host.password.clone(),
        auto_install_plink: true,
        preflight_commands: Vec::new(),
        discover_putty_host_key: true,
    })
}

pub fn upload_host_file(
    config: &RemoteConfig,
    host_name: &str,
) -> Result<FileUploadOutput, String> {
    upload_host_file_with_options(config, host_name, &RemoteCommandOptions::default())
}

pub fn upload_host_file_with_options(
    config: &RemoteConfig,
    host_name: &str,
    options: &RemoteCommandOptions,
) -> Result<FileUploadOutput, String> {
    let transfer = prepare_transfer(config, host_name)?;
    let command = prepare_file_upload_with_options(config, host_name, options)?;
    let status_code = command.run_inherited()?;

    if status_code != 0 {
        return Err(format!(
            "file upload to host `{host_name}` failed with status {status_code}"
        ));
    }

    Ok(FileUploadOutput {
        host_name: host_name.to_string(),
        local_file: transfer.local_file,
        remote_destination: transfer.remote_destination,
        command,
        status_code,
    })
}

pub fn upload_configured_files(config: &RemoteConfig) -> Result<Vec<FileUploadOutput>, String> {
    upload_configured_files_with_options(config, &[], &RemoteCommandOptions::default())
}

pub fn upload_configured_files_with_options(
    config: &RemoteConfig,
    host_names: &[String],
    options: &RemoteCommandOptions,
) -> Result<Vec<FileUploadOutput>, String> {
    let selected_hosts = selected_host_names(config, host_names)?;
    let mut outputs = Vec::new();

    for host_name in selected_hosts {
        outputs.push(upload_host_file_with_options(config, &host_name, options)?);
    }

    Ok(outputs)
}

fn selected_host_names(
    config: &RemoteConfig,
    host_names: &[String],
) -> Result<Vec<String>, String> {
    if !host_names.is_empty() {
        for host_name in host_names {
            if !config.hosts.contains_key(host_name) {
                return Err(format!("host `{host_name}` is not defined"));
            }
        }

        return Ok(host_names.to_vec());
    }

    let hosts = config.hosts_with_local_file();
    if hosts.is_empty() {
        Err("no hosts define `local_file`; nothing to upload".to_string())
    } else {
        Ok(hosts)
    }
}

fn prepare_transfer(config: &RemoteConfig, host_name: &str) -> Result<PreparedTransfer, String> {
    let host = config
        .hosts
        .get(host_name)
        .ok_or_else(|| format!("host `{host_name}` is not defined"))?;
    let local_file = resolve_local_file(config, host_name, host)?;
    let remote_dir = host
        .remote_dir
        .as_deref()
        .ok_or_else(|| format!("host `{host_name}` requires `remote_dir` for file upload"))?;
    let remote_file_name = local_file
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            format!(
                "host `{host_name}` local_file does not have a valid file name: {}",
                local_file.display()
            )
        })?
        .to_string();
    let remote_destination = remote_destination(endpoint(host_name, host, false)?, remote_dir)?;
    let proxy_route = resolve_proxy_route(config, host_name)?;
    let proxy_hosts_with_password: Vec<String> = proxy_route
        .iter()
        .filter(|(_, host)| host.has_password())
        .map(|(name, _)| name.clone())
        .collect();

    if !proxy_hosts_with_password.is_empty() {
        return Err(format!(
            "password login on proxy jump hosts is not supported; use SSH keys for jump hosts: {}",
            proxy_hosts_with_password.join(", ")
        ));
    }

    Ok(PreparedTransfer {
        host_name: host_name.to_string(),
        host: host.clone(),
        local_file,
        remote_dir: remote_dir.to_string(),
        remote_file_name,
        remote_destination,
        proxy_route,
    })
}

fn resolve_local_file(
    config: &RemoteConfig,
    host_name: &str,
    host: &HostConfig,
) -> Result<PathBuf, String> {
    let local_file = host
        .local_file
        .as_ref()
        .ok_or_else(|| format!("host `{host_name}` requires `local_file` for file upload"))?;
    let local_file = if local_file.is_absolute() {
        local_file.clone()
    } else {
        config.base_dir.join(local_file)
    };

    if local_file.is_file() {
        Ok(local_file)
    } else {
        Err(format!(
            "host `{host_name}` local_file does not exist or is not a file: {}",
            local_file.display()
        ))
    }
}

fn remote_destination(endpoint: String, remote_dir: &str) -> Result<String, String> {
    let remote_dir = remote_dir.trim();
    if remote_dir.is_empty() {
        return Err("remote_dir cannot be empty".to_string());
    }

    if remote_dir == "/" {
        Ok(format!("{endpoint}:/"))
    } else {
        Ok(format!("{endpoint}:{}/", remote_dir.trim_end_matches('/')))
    }
}

fn remote_upload_command(remote_dir: &str, file_name: &str) -> String {
    let remote_dir = remote_dir.trim_end_matches('/');
    let remote_file = if remote_dir.is_empty() {
        file_name.to_string()
    } else {
        format!("{remote_dir}/{file_name}")
    };

    format!(
        "mkdir -p {} && cat > {}",
        sh_quote(remote_dir),
        sh_quote(&remote_file)
    )
}

fn resolve_proxy_route(
    config: &RemoteConfig,
    host_name: &str,
) -> Result<Vec<(String, HostConfig)>, String> {
    let mut seen = BTreeSet::new();
    let mut route = Vec::new();
    resolve_proxy_route_inner(config, host_name, &mut seen, &mut route)?;
    Ok(route)
}

fn resolve_proxy_route_inner(
    config: &RemoteConfig,
    host_name: &str,
    seen: &mut BTreeSet<String>,
    route: &mut Vec<(String, HostConfig)>,
) -> Result<(), String> {
    if !seen.insert(host_name.to_string()) {
        return Err(format!("proxy jump cycle detected at `{host_name}`"));
    }

    let host = config
        .hosts
        .get(host_name)
        .ok_or_else(|| format!("host `{host_name}` is not defined"))?;

    for proxy_name in proxy_names(host) {
        resolve_proxy_route_inner(config, &proxy_name, seen, route)?;

        if !route.iter().any(|(name, _)| name == &proxy_name) {
            let proxy = config
                .hosts
                .get(&proxy_name)
                .ok_or_else(|| format!("proxy jump host `{proxy_name}` is not defined"))?;
            route.push((proxy_name, proxy.clone()));
        }
    }

    seen.remove(host_name);
    Ok(())
}

fn proxy_names(host: &HostConfig) -> Vec<String> {
    match &host.proxy_jump {
        Some(proxy_jump) if !proxy_jump.trim().is_empty() => vec![proxy_jump.clone()],
        _ => host.proxy_jumps.clone(),
    }
}

fn endpoint(host_name: &str, host: &HostConfig, for_proxy_jump: bool) -> Result<String, String> {
    if host.host.trim().is_empty() {
        return Err(format!(
            "host `{host_name}` requires a non-empty `host` field"
        ));
    }

    let mut value = match host.user.as_deref() {
        Some(user) if !user.trim().is_empty() => format!("{user}@{}", host.host),
        _ => host.host.clone(),
    };

    if for_proxy_jump && let Some(port) = &host.port {
        value.push(':');
        value.push_str(&port.as_ssh_value());
    }

    Ok(value)
}

fn proxy_jump_arg(route: &[(String, HostConfig)]) -> Result<String, String> {
    route
        .iter()
        .map(|(name, host)| endpoint(name, host, true))
        .collect::<Result<Vec<_>, _>>()
        .map(|jumps| jumps.join(","))
}

fn parse_putty_host_key(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .find(|part| part.starts_with("SHA256:"))
        .map(|part| part.trim_matches(|ch: char| ch == '.' || ch == ',' || ch == ';'))
        .map(ToString::to_string)
}

fn with_plink_host_key_arg(mut args: Vec<String>, host_key: &str) -> Vec<String> {
    let insert_at = args.len().saturating_sub(2);
    args.insert(insert_at, "-hostkey".to_string());
    args.insert(insert_at + 1, host_key.to_string());
    args
}

fn openssh_proxy_command(
    options: &RemoteCommandOptions,
    route: &[(String, HostConfig)],
) -> Result<String, String> {
    let (final_jump_name, final_jump_host) = route
        .last()
        .ok_or_else(|| "proxy route cannot be empty".to_string())?;
    let mut parts = vec![
        quote_command_part(&options.ssh),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
    ];

    if route.len() > 1 {
        parts.push("-J".to_string());
        parts.push(proxy_jump_arg(&route[..route.len() - 1])?);
    }

    if let Some(port) = &final_jump_host.port {
        parts.push("-p".to_string());
        parts.push(port.as_ssh_value());
    }

    parts.push("-W".to_string());
    parts.push("%host:%port".to_string());
    parts.push(endpoint(final_jump_name, final_jump_host, false)?);

    Ok(parts.join(" "))
}

fn select_backend(host: &HostConfig, options: &RemoteCommandOptions) -> RemoteBackend {
    match options.backend {
        RemoteBackend::Auto if cfg!(windows) && host.has_password() => RemoteBackend::Putty,
        RemoteBackend::Auto => RemoteBackend::OpenSsh,
        ref backend => backend.clone(),
    }
}

pub fn ensure_windows_plink_installed(plink: &str) -> Result<String, String> {
    if !cfg!(windows) {
        return Ok(plink.to_string());
    }

    if let Some(resolved) = resolve_command_path(plink) {
        return Ok(resolved);
    }

    install_putty_with_winget()?;

    resolve_command_path(plink).ok_or_else(|| {
        "plink was not found after installing PuTTY; set XBUILD_PLINK to the full plink.exe path"
            .to_string()
    })
}

fn resolve_command_path(command: &str) -> Option<String> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }

    let path = Path::new(command);
    if path.is_file() {
        return Some(command.to_string());
    }

    if cfg!(windows) {
        resolve_common_windows_plink_path(command).or_else(|| resolve_windows_command(command))
    } else {
        resolve_unix_command(command)
    }
}

fn resolve_windows_command(command: &str) -> Option<String> {
    let output = Command::new("where")
        .arg(command)
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|path| Path::new(path).is_file())
        .map(ToString::to_string)
}

fn resolve_unix_command(command: &str) -> Option<String> {
    let output = Command::new("sh")
        .args(["-c", "command -v -- \"$1\"", "sh", command])
        .stderr(Stdio::null())
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .find(|path| Path::new(path).is_file())
        .map(ToString::to_string)
}

fn resolve_common_windows_plink_path(command: &str) -> Option<String> {
    if !is_plink_command(command) {
        return None;
    }

    common_windows_plink_paths()
        .into_iter()
        .find(|path| path.is_file())
        .map(|path| path.to_string_lossy().to_string())
}

fn is_plink_command(command: &str) -> bool {
    let file_name = Path::new(command)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(command);

    file_name.eq_ignore_ascii_case("plink") || file_name.eq_ignore_ascii_case("plink.exe")
}

fn common_windows_plink_paths() -> Vec<PathBuf> {
    let mut roots = Vec::new();

    for variable in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(value) = std::env::var_os(variable) {
            roots.push(PathBuf::from(value));
        }
    }

    roots.push(PathBuf::from(r"C:\Program Files"));
    roots.push(PathBuf::from(r"C:\Program Files (x86)"));

    roots
        .into_iter()
        .map(|root| {
            if root.ends_with("Local") {
                root.join("Programs").join("PuTTY").join("plink.exe")
            } else {
                root.join("PuTTY").join("plink.exe")
            }
        })
        .collect()
}

fn install_putty_with_winget() -> Result<(), String> {
    println!("plink was not found; installing PuTTY with winget.");
    let status = Command::new("winget")
        .args([
            "install",
            "--id",
            "PuTTY.PuTTY",
            "-e",
            "--silent",
            "--accept-package-agreements",
            "--accept-source-agreements",
        ])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| format!("failed to run winget to install PuTTY: {error}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "winget failed to install PuTTY with status {}",
            status.code().unwrap_or(1)
        ))
    }
}

fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

const PASSWORD_FILE_PLACEHOLDER: &str = "{password-file}";

struct TemporaryPasswordFile {
    path: PathBuf,
}

impl TemporaryPasswordFile {
    fn new(password: &str) -> Result<Self, String> {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("failed to read system time: {error}"))?
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "linux-packager-password-{}-{suffix}.txt",
            std::process::id()
        ));

        fs::write(&path, password)
            .map_err(|error| format!("failed to write temporary password file: {error}"))?;

        Ok(Self { path })
    }
}

impl Drop for TemporaryPasswordFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn validate_host_ref(
    hosts: &BTreeMap<String, HostConfig>,
    host_name: &str,
    ref_name: &str,
) -> Result<(), String> {
    if hosts.contains_key(ref_name) {
        Ok(())
    } else {
        Err(format!(
            "host `{host_name}` references missing proxy jump `{ref_name}`"
        ))
    }
}

fn validate_port(host_name: &str, port: &PortValue) -> Result<(), String> {
    let value = port.as_ssh_value();
    if value.parse::<u16>().is_ok() {
        Ok(())
    } else {
        Err(format!("host `{host_name}` has invalid SSH port `{value}`"))
    }
}

fn quote_command_part(part: &str) -> String {
    if part
        .chars()
        .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\'')
    {
        format!("\"{}\"", part.replace('"', "\\\""))
    } else {
        part.to_string()
    }
}

#[derive(Clone, Debug)]
struct PreparedTransfer {
    host_name: String,
    host: HostConfig,
    local_file: PathBuf,
    remote_dir: String,
    remote_file_name: String,
    remote_destination: String,
    proxy_route: Vec<(String, HostConfig)>,
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        PreparedCommand, RemoteCommandOptions, RemoteConfig, prepare_file_upload,
        prepare_file_upload_with_options,
    };

    fn parse_config(toml: &str, base_dir: PathBuf) -> RemoteConfig {
        let mut config: RemoteConfig = toml::from_str(toml).unwrap();
        config.base_dir = base_dir;
        config.validate().unwrap();
        config
    }

    fn test_dir() -> PathBuf {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("linux-packager-remote-test-{suffix}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn test_file(dir: &Path, name: &str) -> PathBuf {
        let file = dir.join(name);
        fs::write(&file, "payload").unwrap();
        file
    }

    #[test]
    fn prepares_direct_upload_with_port() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.shanghai]
user = "bruce"
host = "103.97.112.248"
port = "8822"
remote_dir = "/home/bruce/thales"
local_file = "payload.bin"
"#,
            dir.clone(),
        );

        let command = prepare_file_upload(&config, "shanghai").unwrap();

        assert_eq!("ssh", command.program);
        assert_eq!(
            vec![
                "-p",
                "8822",
                "bruce@103.97.112.248",
                "mkdir -p '/home/bruce/thales' && cat > '/home/bruce/thales/payload.bin'"
            ],
            command.args
        );
        assert_eq!(Some(dir.join("payload.bin")), command.stdin_file);
    }

    #[test]
    fn prepares_single_proxy_jump_upload() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.jump-bn]
user = "root"
host = "10.0.8.7"

[hosts.hongkong]
user = "oaadmin"
host = "103.1.32.201"
remote_dir = "/home/oaadmin/thales"
local_file = "payload.bin"
proxy_jump = "jump-bn"
"#,
            dir.clone(),
        );

        let command = prepare_file_upload(&config, "hongkong").unwrap();

        assert_eq!(
            vec![
                "-J",
                "root@10.0.8.7",
                "oaadmin@103.1.32.201",
                "mkdir -p '/home/oaadmin/thales' && cat > '/home/oaadmin/thales/payload.bin'"
            ],
            command.args
        );
    }

    #[test]
    fn prepares_chained_proxy_jumps() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.jump-a]
user = "root"
host = "jump-a.example.com"
port = 2201

[hosts.jump-b]
user = "ops"
host = "jump-b.example.com"
proxy_jump = "jump-a"

[hosts.target]
user = "deploy"
host = "target.example.com"
remote_dir = "/srv/app"
local_file = "payload.bin"
proxy_jump = "jump-b"
"#,
            dir.clone(),
        );

        let command = prepare_file_upload(&config, "target").unwrap();

        assert_eq!(
            vec![
                "-J",
                "root@jump-a.example.com:2201,ops@jump-b.example.com",
                "deploy@target.example.com",
                "mkdir -p '/srv/app' && cat > '/srv/app/payload.bin'"
            ],
            command.args
        );
    }

    #[test]
    fn prepares_explicit_proxy_jump_list() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.jump-a]
user = "root"
host = "jump-a.example.com"

[hosts.jump-b]
user = "ops"
host = "jump-b.example.com"

[hosts.target]
user = "deploy"
host = "target.example.com"
port = "2222"
remote_dir = "/srv/app"
local_file = "payload.bin"
proxy_jumps = ["jump-a", "jump-b"]
"#,
            dir.clone(),
        );

        let command = prepare_file_upload(&config, "target").unwrap();

        assert_eq!(
            vec![
                "-J",
                "root@jump-a.example.com,ops@jump-b.example.com",
                "-p",
                "2222",
                "deploy@target.example.com",
                "mkdir -p '/srv/app' && cat > '/srv/app/payload.bin'"
            ],
            command.args
        );
    }

    #[test]
    fn uses_sshpass_for_target_password() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.target]
user = "deploy"
host = "target.example.com"
password = "secret"
remote_dir = "/srv/app"
local_file = "payload.bin"
"#,
            dir,
        );
        let options = RemoteCommandOptions {
            ssh: "fake-ssh".to_string(),
            sshpass: "fake-sshpass".to_string(),
            plink: "fake-plink".to_string(),
            backend: super::RemoteBackend::OpenSsh,
            auto_install_plink: false,
        };

        let command = prepare_file_upload_with_options(&config, "target", &options).unwrap();

        assert_eq!("fake-sshpass", command.program);
        assert_eq!("-e", command.args[0]);
        assert_eq!("fake-ssh", command.args[1]);
        assert_eq!(
            vec![("SSHPASS".to_string(), "secret".to_string())],
            command.envs
        );
        assert!(!command.redacted_display().contains("secret"));
    }

    #[test]
    fn rejects_password_proxy_jumps() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.jump]
user = "root"
host = "jump.example.com"
password = "secret"

[hosts.target]
user = "deploy"
host = "target.example.com"
remote_dir = "/srv/app"
local_file = "payload.bin"
proxy_jump = "jump"
"#,
            dir,
        );

        let error = prepare_file_upload(&config, "target").unwrap_err();

        assert!(error.contains("password login on proxy jump hosts is not supported"));
    }

    #[test]
    fn uses_plink_password_file_for_windows_password_backend() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.target]
user = "deploy"
host = "target.example.com"
password = "secret"
remote_dir = "/srv/app"
local_file = "payload.bin"
"#,
            dir,
        );
        let options = RemoteCommandOptions {
            ssh: "fake-ssh".to_string(),
            sshpass: "fake-sshpass".to_string(),
            plink: "fake-plink".to_string(),
            backend: super::RemoteBackend::Putty,
            auto_install_plink: false,
        };

        let command = prepare_file_upload_with_options(&config, "target", &options).unwrap();

        assert_eq!("fake-plink", command.program);
        assert_eq!(
            vec![
                "-ssh",
                "-batch",
                "-no-antispoof",
                "-pwfile",
                "{password-file}",
                "deploy@target.example.com",
                "mkdir -p '/srv/app' && cat > '/srv/app/payload.bin'"
            ],
            command.args
        );
        assert_eq!(Some("secret".to_string()), command.password_file);
        assert!(!command.redacted_display().contains("secret"));
        assert!(command.redacted_display().contains("<password-file>"));
        assert_eq!(1, command.preflight_commands.len());
        let preflight = &command.preflight_commands[0];
        assert_eq!("fake-plink", preflight.program);
        assert_eq!(
            vec![
                "-ssh",
                "-batch",
                "-no-antispoof",
                "-pwfile",
                "{password-file}",
                "deploy@target.example.com",
                "exit"
            ],
            preflight.args
        );
        assert_eq!(Some("secret".to_string()), preflight.password_file);
        assert_eq!(None, preflight.stdin_text);
        assert!(preflight.discover_putty_host_key);
    }

    #[test]
    fn uses_openssh_proxy_command_for_putty_upload() {
        let dir = test_dir();
        test_file(&dir, "payload.bin");
        let config = parse_config(
            r#"
[hosts.jump]
user = "root"
host = "jump.example.com"

[hosts.target]
user = "deploy"
host = "target.example.com"
password = "secret"
remote_dir = "/srv/app"
local_file = "payload.bin"
proxy_jump = "jump"
"#,
            dir,
        );
        let options = RemoteCommandOptions {
            ssh: "fake-ssh".to_string(),
            sshpass: "fake-sshpass".to_string(),
            plink: "fake-plink".to_string(),
            backend: super::RemoteBackend::Putty,
            auto_install_plink: false,
        };

        let command = prepare_file_upload_with_options(&config, "target", &options).unwrap();

        assert_eq!(
            vec![
                "-ssh",
                "-batch",
                "-no-antispoof",
                "-proxycmd",
                "fake-ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -W %host:%port root@jump.example.com",
                "-pwfile",
                "{password-file}",
                "deploy@target.example.com",
                "mkdir -p '/srv/app' && cat > '/srv/app/payload.bin'"
            ],
            command.args
        );
        assert!(
            command
                .redacted_display()
                .contains("fake-ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -W %host:%port root@jump.example.com")
        );
        assert_eq!(1, command.preflight_commands.len());
        let preflight = &command.preflight_commands[0];
        assert_eq!(
            vec![
                "-ssh",
                "-batch",
                "-no-antispoof",
                "-proxycmd",
                "fake-ssh -o BatchMode=yes -o StrictHostKeyChecking=accept-new -W %host:%port root@jump.example.com",
                "-pwfile",
                "{password-file}",
                "deploy@target.example.com",
                "exit"
            ],
            preflight.args
        );
        assert_eq!(None, preflight.stdin_text);
        assert!(preflight.discover_putty_host_key);
    }

    #[test]
    fn rejects_proxy_jump_cycles() {
        let mut config: RemoteConfig = toml::from_str(
            r#"
[hosts.a]
host = "a.example.com"
proxy_jump = "b"

[hosts.b]
host = "b.example.com"
proxy_jump = "a"
"#,
        )
        .unwrap();
        config.base_dir = test_dir();

        let error = config.validate().unwrap_err();

        assert!(error.contains("proxy jump cycle detected"));
    }

    #[test]
    fn runs_prepared_command_display_without_password_leak() {
        let command = PreparedCommand {
            program: "sshpass".to_string(),
            args: vec!["-e".to_string(), "ssh".to_string(), "a b".to_string()],
            envs: vec![("SSHPASS".to_string(), "secret".to_string())],
            stdin_file: None,
            stdin_text: None,
            password_file: None,
            auto_install_plink: false,
            preflight_commands: Vec::new(),
            discover_putty_host_key: false,
        };

        assert_eq!(
            "SSHPASS=*** sshpass -e ssh \"a b\"",
            command.redacted_display()
        );
    }

    #[cfg(windows)]
    #[test]
    fn resolves_common_putty_plink_install_path() {
        let installed_plink = PathBuf::from(r"C:\Program Files\PuTTY\plink.exe");
        if !installed_plink.is_file() {
            return;
        }

        assert_eq!(
            Some(installed_plink.to_string_lossy().to_string()),
            super::resolve_command_path("plink")
        );
    }
}
