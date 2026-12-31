use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::BuildBackend;
use crate::deploy::ssh::{SshConnectOptions, expand_tilde_path};

pub const DEFAULT_CONFIG_FILE: &str = "linship.toml";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostKeyPolicy {
    Strict,
    #[default]
    AcceptNew,
    Insecure,
}

impl HostKeyPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::AcceptNew => "accept-new",
            Self::Insecure => "insecure",
        }
    }
}

impl fmt::Display for HostKeyPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BuildSection {
    #[serde(default)]
    pub targets: Vec<String>,
    pub backend: Option<BuildBackend>,
    pub package: Option<String>,
    pub bin: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default)]
    pub no_default_features: bool,
    #[serde(default)]
    pub all_features: bool,
    #[serde(default)]
    pub strip: bool,
    #[serde(default)]
    pub cargo_args: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PackageSection {
    pub dist_dir: Option<PathBuf>,
    pub bin_name: Option<String>,
    #[serde(default)]
    pub include_files: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeploySection {
    pub connect_timeout_secs: Option<u64>,
    pub inactivity_timeout_secs: Option<u64>,
    pub keepalive_interval_secs: Option<u64>,
    pub keepalive_max: Option<usize>,
    pub known_hosts: Option<PathBuf>,
    pub post_upload: Option<PostUploadCommands>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PostUploadCommands {
    Single(String),
    Multiple(Vec<String>),
}

impl PostUploadCommands {
    pub fn commands(&self) -> Vec<&str> {
        match self {
            Self::Single(cmd) => vec![cmd.as_str()],
            Self::Multiple(cmds) => cmds.iter().map(String::as_str).collect(),
        }
    }
}

pub fn render_post_upload_command(
    template: &str,
    remote_path: &str,
    remote_dir: &str,
    file_name: &str,
) -> String {
    template
        .replace("{remote_path}", remote_path)
        .replace("{remote_dir}", remote_dir)
        .replace("{file_name}", file_name)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PortValue {
    Integer(u16),
    String(String),
}

impl PortValue {
    pub fn to_u16(&self) -> Result<u16, String> {
        match self {
            Self::Integer(port) if *port > 0 => Ok(*port),
            Self::Integer(port) => Err(format!("invalid SSH port `{port}`")),
            Self::String(raw) => raw
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or_else(|| format!("invalid SSH port `{raw}`")),
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployHostConfig {
    pub host: String,
    pub user: Option<String>,
    pub port: Option<PortValue>,
    pub identity_file: Option<PathBuf>,
    pub passphrase_env: Option<String>,
    pub password_env: Option<String>,
    pub password: Option<String>,
    #[serde(default)]
    pub prompt_password: bool,
    pub remote_dir: Option<String>,
    pub local_file: Option<PathBuf>,
    pub target: Option<String>,
    #[serde(default)]
    pub targets: Vec<String>,
    pub proxy_jump: Option<String>,
    #[serde(default)]
    pub proxy_jumps: Vec<String>,
    #[serde(default)]
    pub host_key_checking: HostKeyPolicy,
    pub connect_timeout_secs: Option<u64>,
    pub inactivity_timeout_secs: Option<u64>,
    pub keepalive_interval_secs: Option<u64>,
    pub keepalive_max: Option<usize>,
    pub known_hosts: Option<PathBuf>,
    pub post_upload: Option<PostUploadCommands>,
}

impl fmt::Debug for DeployHostConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeployHostConfig")
            .field("host", &self.host)
            .field("user", &self.user)
            .field("port", &self.port)
            .field("identity_file", &self.identity_file)
            .field("passphrase_env", &self.passphrase_env)
            .field("password_env", &self.password_env)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .field("prompt_password", &self.prompt_password)
            .field("remote_dir", &self.remote_dir)
            .field("local_file", &self.local_file)
            .field("target", &self.target)
            .field("targets", &self.targets)
            .field("proxy_jump", &self.proxy_jump)
            .field("proxy_jumps", &self.proxy_jumps)
            .field("host_key_checking", &self.host_key_checking)
            .field("connect_timeout_secs", &self.connect_timeout_secs)
            .field("inactivity_timeout_secs", &self.inactivity_timeout_secs)
            .field("keepalive_interval_secs", &self.keepalive_interval_secs)
            .field("keepalive_max", &self.keepalive_max)
            .field("known_hosts", &self.known_hosts)
            .field("post_upload", &self.post_upload)
            .finish()
    }
}

impl DeployHostConfig {
    pub fn effective_port(&self) -> Result<u16, String> {
        match &self.port {
            Some(port) => port.to_u16(),
            None => Ok(22),
        }
    }

    pub fn effective_user(&self) -> Result<String, String> {
        if let Some(user) = self
            .user
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            return Ok(user.to_string());
        }

        for var in ["USER", "USERNAME"] {
            if let Ok(value) = env::var(var) {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    return Ok(trimmed.to_string());
                }
            }
        }

        Err("SSH user is not configured and USER/USERNAME env vars are unset".to_string())
    }

    pub fn resolve_password_with<F>(&self, lookup_env: F) -> Result<Option<String>, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(var_name) = self
            .password_env
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let value = lookup_env(var_name).ok_or_else(|| {
                format!("environment variable `{var_name}` referenced by `password_env` is not set")
            })?;
            return Ok(Some(value));
        }

        if let Some(password) = &self.password
            && !password.is_empty()
        {
            return Ok(Some(password.clone()));
        }

        Ok(None)
    }

    pub fn uses_inline_password(&self) -> bool {
        let has_env = self
            .password_env
            .as_deref()
            .map(str::trim)
            .is_some_and(|v| !v.is_empty());
        !has_env && self.password.as_deref().is_some_and(|p| !p.is_empty())
    }

    pub fn resolve_passphrase_with<F>(&self, lookup_env: F) -> Result<Option<String>, String>
    where
        F: Fn(&str) -> Option<String>,
    {
        if let Some(var_name) = self
            .passphrase_env
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let value = lookup_env(var_name).ok_or_else(|| {
                format!(
                    "environment variable `{var_name}` referenced by `passphrase_env` is not set"
                )
            })?;
            return Ok(Some(value));
        }

        Ok(None)
    }

    pub fn matches_target(&self, target: &str) -> bool {
        if let Some(expected) = &self.target {
            return expected.trim() == target;
        }
        if !self.targets.is_empty() {
            return self.targets.iter().any(|entry| entry.trim() == target);
        }
        true
    }

    pub fn auth_summary(&self) -> ResolvedAuth {
        if let Some(identity) = &self.identity_file {
            return ResolvedAuth::IdentityFile(identity.clone());
        }
        if let Some(var_name) = self
            .password_env
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return ResolvedAuth::PasswordEnv(var_name.to_string());
        }
        if self.password.as_deref().is_some_and(|p| !p.is_empty()) {
            return ResolvedAuth::PasswordInline;
        }
        if self.prompt_password {
            return ResolvedAuth::PasswordPrompt;
        }
        ResolvedAuth::DefaultKeys
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedAuth {
    IdentityFile(PathBuf),
    PasswordEnv(String),
    PasswordInline,
    PasswordPrompt,
    DefaultKeys,
}

impl fmt::Display for ResolvedAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdentityFile(path) => write!(f, "key({})", path.display()),
            Self::PasswordEnv(var) => write!(f, "password(env:{var})"),
            Self::PasswordInline => write!(f, "password(inline:***)"),
            Self::PasswordPrompt => write!(f, "password(prompt)"),
            Self::DefaultKeys => write!(f, "default-ssh-keys"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ResolvedHop {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub config: DeployHostConfig,
}

impl ResolvedHop {
    pub fn endpoint(&self) -> String {
        if self.port == 22 {
            format!("{}@{}", self.user, self.host)
        } else {
            format!("{}@{}:{}", self.user, self.host, self.port)
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinshipConfig {
    #[serde(default)]
    pub build: BuildSection,
    #[serde(default)]
    pub package: PackageSection,
    #[serde(default)]
    pub deploy: DeploySection,
    #[serde(default)]
    pub hosts: BTreeMap<String, DeployHostConfig>,
    #[serde(skip)]
    pub base_dir: PathBuf,
}

impl LinshipConfig {
    pub fn from_project(project_root: impl AsRef<Path>) -> Result<Self, String> {
        Self::from_file(project_root.as_ref().join(DEFAULT_CONFIG_FILE))
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        let content = fs::read_to_string(path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let base_dir = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        Self::parse_str(&content, base_dir)
    }

    pub fn parse_str(content: &str, base_dir: PathBuf) -> Result<Self, String> {
        let mut config: Self = toml::from_str(content)
            .map_err(|error| format!("failed to parse {DEFAULT_CONFIG_FILE}: {error}"))?;
        config.base_dir = base_dir;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if let Some(package) = &self.build.package
            && package.trim().is_empty()
        {
            return Err("`[build].package` cannot be empty".to_string());
        }

        if let Some(bin) = &self.build.bin
            && bin.trim().is_empty()
        {
            return Err("`[build].bin` cannot be empty".to_string());
        }

        validate_ssh_timeouts(
            "[deploy]",
            self.deploy.connect_timeout_secs,
            self.deploy.inactivity_timeout_secs,
            self.deploy.keepalive_max,
        )?;

        for (name, host) in &self.hosts {
            if host.host.trim().is_empty() {
                return Err(format!("host `{name}` requires a non-empty `host` field"));
            }

            if host.proxy_jump.is_some() && !host.proxy_jumps.is_empty() {
                return Err(format!(
                    "host `{name}` cannot define both `proxy_jump` and `proxy_jumps`"
                ));
            }

            if host.target.is_some() && !host.targets.is_empty() {
                return Err(format!(
                    "host `{name}` cannot define both `target` and `targets`"
                ));
            }

            if let Some(target) = &host.target
                && target.trim().is_empty()
            {
                return Err(format!("host `{name}` cannot define an empty `target`"));
            }

            if host.targets.iter().any(|target| target.trim().is_empty()) {
                return Err(format!(
                    "host `{name}` cannot contain an empty entry in `targets`"
                ));
            }

            host.effective_port()
                .map_err(|err| format!("host `{name}`: {err}"))?;

            if let Some(proxy_jump) = &host.proxy_jump {
                self.validate_host_ref(name, proxy_jump)?;
            }

            for proxy_jump in &host.proxy_jumps {
                self.validate_host_ref(name, proxy_jump)?;
            }

            if let Some(remote_dir) = &host.remote_dir {
                normalize_remote_dir(remote_dir).map_err(|err| format!("host `{name}`: {err}"))?;
            }

            validate_ssh_timeouts(
                &format!("host `{name}`"),
                host.connect_timeout_secs,
                host.inactivity_timeout_secs,
                host.keepalive_max,
            )?;

            if let Some(post_upload) = &host.post_upload
                && post_upload
                    .commands()
                    .iter()
                    .any(|command| command.trim().is_empty())
            {
                return Err(format!(
                    "host `{name}` cannot contain an empty command in `post_upload`"
                ));
            }

            self.resolve_proxy_names(name)?;
        }

        Ok(())
    }

    pub fn ssh_connect_options(&self, host_name: Option<&str>) -> SshConnectOptions {
        let mut options = SshConnectOptions::default();

        apply_ssh_settings(
            &mut options,
            &self.base_dir,
            self.deploy.connect_timeout_secs,
            self.deploy.inactivity_timeout_secs,
            self.deploy.keepalive_interval_secs,
            self.deploy.keepalive_max,
            self.deploy.known_hosts.as_deref(),
        );

        if let Some(host) = host_name.and_then(|name| self.hosts.get(name)) {
            apply_ssh_settings(
                &mut options,
                &self.base_dir,
                host.connect_timeout_secs,
                host.inactivity_timeout_secs,
                host.keepalive_interval_secs,
                host.keepalive_max,
                host.known_hosts.as_deref(),
            );
        }

        options
    }

    pub fn hosts_with_local_file(&self) -> Vec<String> {
        self.hosts
            .iter()
            .filter(|(_, host)| host.local_file.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn hosts_with_remote_dir(&self) -> Vec<String> {
        self.hosts
            .iter()
            .filter(|(_, host)| host.remote_dir.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Resolve all hops in connection order: `[jump_1, jump_2, ..., target]`.
    pub fn resolve_hop_chain(&self, host_name: &str) -> Result<Vec<ResolvedHop>, String> {
        let mut names = self.resolve_proxy_names(host_name)?;
        names.push(host_name.to_string());

        let mut hops = Vec::with_capacity(names.len());
        for name in names {
            let host_cfg = self
                .hosts
                .get(&name)
                .ok_or_else(|| format!("host `{name}` is not defined"))?;
            let port = host_cfg
                .effective_port()
                .map_err(|err| format!("host `{name}`: {err}"))?;
            let user = host_cfg
                .effective_user()
                .map_err(|err| format!("host `{name}`: {err}"))?;
            hops.push(ResolvedHop {
                name,
                host: host_cfg.host.trim().to_string(),
                port,
                user,
                config: host_cfg.clone(),
            });
        }

        Ok(hops)
    }

    pub fn resolve_local_file(
        &self,
        host_name: &str,
        override_file: Option<&Path>,
    ) -> Result<PathBuf, String> {
        let resolved = if let Some(path) = override_file {
            // CLI `--file` overrides are resolved relative to the caller's working directory.
            path.to_path_buf()
        } else {
            let host = self
                .hosts
                .get(host_name)
                .ok_or_else(|| format!("host `{host_name}` is not defined"))?;
            let raw_path = host
                .local_file
                .clone()
                .ok_or_else(|| format!("host `{host_name}` requires `local_file` or `--file`"))?;
            if raw_path.is_absolute() {
                raw_path
            } else {
                self.base_dir.join(raw_path)
            }
        };

        if resolved.is_file() {
            Ok(resolved)
        } else {
            Err(format!(
                "local file for host `{host_name}` does not exist or is not a file: {}",
                resolved.display()
            ))
        }
    }

    fn validate_host_ref(&self, host_name: &str, ref_name: &str) -> Result<(), String> {
        if self.hosts.contains_key(ref_name) {
            Ok(())
        } else {
            Err(format!(
                "host `{host_name}` references missing proxy jump `{ref_name}`"
            ))
        }
    }

    fn resolve_proxy_names(&self, host_name: &str) -> Result<Vec<String>, String> {
        let mut seen = BTreeSet::new();
        let mut route = Vec::new();
        self.resolve_proxy_names_inner(host_name, &mut seen, &mut route)?;
        Ok(route)
    }

    fn resolve_proxy_names_inner(
        &self,
        host_name: &str,
        seen: &mut BTreeSet<String>,
        route: &mut Vec<String>,
    ) -> Result<(), String> {
        if !seen.insert(host_name.to_string()) {
            return Err(format!("proxy jump cycle detected at `{host_name}`"));
        }

        let host = self
            .hosts
            .get(host_name)
            .ok_or_else(|| format!("host `{host_name}` is not defined"))?;

        for proxy_name in direct_proxy_names(host) {
            self.resolve_proxy_names_inner(&proxy_name, seen, route)?;
            if !route.iter().any(|existing| existing == &proxy_name) {
                route.push(proxy_name);
            }
        }

        seen.remove(host_name);
        Ok(())
    }
}

fn validate_ssh_timeouts(
    scope: &str,
    connect_timeout_secs: Option<u64>,
    inactivity_timeout_secs: Option<u64>,
    keepalive_max: Option<usize>,
) -> Result<(), String> {
    if connect_timeout_secs == Some(0) {
        return Err(format!("{scope}: `connect_timeout_secs` must be > 0"));
    }
    if inactivity_timeout_secs == Some(0) {
        return Err(format!("{scope}: `inactivity_timeout_secs` must be > 0"));
    }
    if keepalive_max == Some(0) {
        return Err(format!("{scope}: `keepalive_max` must be > 0"));
    }
    Ok(())
}

fn apply_ssh_settings(
    options: &mut SshConnectOptions,
    base_dir: &Path,
    connect_timeout_secs: Option<u64>,
    inactivity_timeout_secs: Option<u64>,
    keepalive_interval_secs: Option<u64>,
    keepalive_max: Option<usize>,
    known_hosts: Option<&Path>,
) {
    if let Some(secs) = connect_timeout_secs {
        options.connect_timeout = Duration::from_secs(secs);
    }
    if let Some(secs) = inactivity_timeout_secs {
        options.inactivity_timeout = Duration::from_secs(secs);
    }
    if let Some(secs) = keepalive_interval_secs {
        options.keepalive_interval = if secs == 0 {
            None
        } else {
            Some(Duration::from_secs(secs))
        };
    }
    if let Some(max) = keepalive_max {
        options.keepalive_max = max;
    }
    if let Some(path) = known_hosts {
        let expanded = expand_tilde_path(path);
        let resolved = if expanded != path || expanded.is_absolute() {
            expanded
        } else {
            base_dir.join(expanded)
        };
        options.known_hosts_path = Some(resolved);
    }
}

fn direct_proxy_names(host: &DeployHostConfig) -> Vec<String> {
    match &host.proxy_jump {
        Some(proxy) if !proxy.trim().is_empty() => vec![proxy.clone()],
        _ => host.proxy_jumps.clone(),
    }
}

pub fn normalize_remote_dir(remote_dir: &str) -> Result<String, String> {
    let trimmed = remote_dir.trim();
    if trimmed.is_empty() {
        return Err("remote_dir cannot be empty".to_string());
    }

    if trimmed == "/" {
        return Ok("/".to_string());
    }

    let collapsed = trimmed.trim_end_matches('/');
    if collapsed.is_empty() {
        Ok("/".to_string())
    } else {
        Ok(collapsed.to_string())
    }
}

pub fn normalize_remote_file_path(remote_dir: &str, file_name: &str) -> Result<String, String> {
    let file_name = file_name.trim();
    if file_name.is_empty() || file_name.contains('/') || file_name.contains('\\') {
        return Err(format!("invalid remote file name `{file_name}`"));
    }

    let dir = normalize_remote_dir(remote_dir)?;
    if dir == "/" {
        Ok(format!("/{file_name}"))
    } else {
        Ok(format!("{dir}/{file_name}"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        HostKeyPolicy, LinshipConfig, ResolvedAuth, normalize_remote_dir,
        normalize_remote_file_path,
    };

    #[test]
    fn parses_full_linship_toml_and_redacts_password_in_debug() {
        let toml = r#"
[build]
targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
backend = "zigbuild"

[package]
dist_dir = "out"
bin_name = "demo"
include_files = ["config/app.toml"]

[hosts.jump]
host = "10.0.0.1"
user = "root"
password_env = "JUMP_PASS"
host_key_checking = "strict"

[hosts.prod]
host = "10.0.0.2"
user = "deploy"
port = "2222"
password = "super-secret-value"
remote_dir = "/srv/app/"
local_file = "dist/demo.tar.gz"
proxy_jump = "jump"
"#;
        let config = LinshipConfig::parse_str(toml, PathBuf::from(".")).unwrap();

        assert_eq!(config.build.targets.len(), 2);
        assert_eq!(config.package.bin_name.as_deref(), Some("demo"));

        let jump = &config.hosts["jump"];
        assert_eq!(jump.host_key_checking, HostKeyPolicy::Strict);
        assert_eq!(
            jump.auth_summary(),
            ResolvedAuth::PasswordEnv("JUMP_PASS".to_string())
        );

        let prod = &config.hosts["prod"];
        assert_eq!(prod.effective_port().unwrap(), 2222);
        assert_eq!(prod.host_key_checking, HostKeyPolicy::AcceptNew);
        let debug_output = format!("{prod:?}");
        assert!(!debug_output.contains("super-secret-value"));
        assert!(debug_output.contains("***"));
    }

    #[test]
    fn resolves_password_from_env_lookup() {
        let config = LinshipConfig::parse_str(
            r#"
[hosts.web]
host = "web.example.com"
user = "ops"
password_env = "WEB_SSH_PASS"
"#,
            PathBuf::from("."),
        )
        .unwrap();

        let web = &config.hosts["web"];
        let resolved = web
            .resolve_password_with(|name| {
                if name == "WEB_SSH_PASS" {
                    Some("from-env".to_string())
                } else {
                    None
                }
            })
            .unwrap();
        assert_eq!(resolved.as_deref(), Some("from-env"));

        let missing = web.resolve_password_with(|_| None).unwrap_err();
        assert!(missing.contains("WEB_SSH_PASS"));
    }

    #[test]
    fn resolves_multi_hop_chain_including_password_jumps() {
        let config = LinshipConfig::parse_str(
            r#"
[hosts.jump-a]
host = "jump-a.local"
user = "root"
port = 2201
password_env = "JUMP_A_PASS"

[hosts.jump-b]
host = "jump-b.local"
user = "ops"
proxy_jump = "jump-a"

[hosts.target]
host = "target.local"
user = "deploy"
port = 2222
remote_dir = "/srv/app"
proxy_jump = "jump-b"
"#,
            PathBuf::from("."),
        )
        .unwrap();

        let hops = config.resolve_hop_chain("target").unwrap();
        let endpoints: Vec<String> = hops.iter().map(|hop| hop.endpoint()).collect();
        assert_eq!(
            vec![
                "root@jump-a.local:2201",
                "ops@jump-b.local",
                "deploy@target.local:2222"
            ],
            endpoints
        );
    }

    #[test]
    fn detects_proxy_jump_cycles() {
        let err = LinshipConfig::parse_str(
            r#"
[hosts.a]
host = "a.local"
user = "u"
proxy_jump = "b"

[hosts.b]
host = "b.local"
user = "u"
proxy_jump = "a"
"#,
            PathBuf::from("."),
        )
        .unwrap_err();

        assert!(err.contains("proxy jump cycle detected"));
    }

    #[test]
    fn normalizes_root_and_nested_remote_paths() {
        assert_eq!(normalize_remote_dir("/").unwrap(), "/");
        assert_eq!(normalize_remote_dir("///").unwrap(), "/");
        assert_eq!(normalize_remote_dir("/srv/app/").unwrap(), "/srv/app");
        assert_eq!(
            normalize_remote_file_path("/", "app.tar.gz").unwrap(),
            "/app.tar.gz"
        );
        assert_eq!(
            normalize_remote_file_path("/srv/app/", "app.tar.gz").unwrap(),
            "/srv/app/app.tar.gz"
        );
        assert!(normalize_remote_dir("   ").is_err());
    }

    #[test]
    fn validates_and_matches_per_host_targets() {
        let config = LinshipConfig::parse_str(
            r#"
[hosts.any]
host = "10.0.0.1"
user = "deploy"

[hosts.x86]
host = "10.0.0.2"
user = "deploy"
target = "x86_64-unknown-linux-musl"

[hosts.multi]
host = "10.0.0.3"
user = "deploy"
targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
"#,
            PathBuf::from("."),
        )
        .unwrap();

        assert!(config.hosts["any"].matches_target("x86_64-unknown-linux-musl"));
        assert!(config.hosts["any"].matches_target("aarch64-unknown-linux-musl"));

        assert!(config.hosts["x86"].matches_target("x86_64-unknown-linux-musl"));
        assert!(!config.hosts["x86"].matches_target("aarch64-unknown-linux-musl"));

        assert!(config.hosts["multi"].matches_target("x86_64-unknown-linux-musl"));
        assert!(config.hosts["multi"].matches_target("aarch64-unknown-linux-musl"));
        assert!(!config.hosts["multi"].matches_target("armv7-unknown-linux-musleabihf"));

        let conflict = LinshipConfig::parse_str(
            r#"
[hosts.bad]
host = "10.0.0.4"
user = "deploy"
target = "x86_64-unknown-linux-musl"
targets = ["aarch64-unknown-linux-musl"]
"#,
            PathBuf::from("."),
        )
        .unwrap_err();
        assert!(conflict.contains("cannot define both `target` and `targets`"));
    }

    #[test]
    fn resolves_cli_override_file_from_cwd_and_toml_local_file_from_base_dir() {
        use std::fs;
        use std::path::Path;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let cfg_dir = std::env::temp_dir().join(format!(
            "linship-cfg-path-test-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&cfg_dir).unwrap();
        let from_cfg = cfg_dir.join("from-config.tar.gz");
        fs::write(&from_cfg, b"cfg-payload").unwrap();

        let config = LinshipConfig::parse_str(
            r#"
[hosts.prod]
host = "10.0.0.2"
user = "deploy"
remote_dir = "/srv/app"
local_file = "from-config.tar.gz"
"#,
            cfg_dir.clone(),
        )
        .unwrap();

        // TOML local_file resolves relative to config base_dir
        let resolved_from_cfg = config.resolve_local_file("prod", None).unwrap();
        assert_eq!(resolved_from_cfg, from_cfg);

        // CLI override relative path resolves relative to CWD, not config base_dir
        let resolved_override = config
            .resolve_local_file("prod", Some(Path::new("Cargo.toml")))
            .unwrap();
        assert_eq!(resolved_override, PathBuf::from("Cargo.toml"));

        let _ = fs::remove_dir_all(&cfg_dir);
    }

    #[test]
    fn rejects_unknown_fields_across_all_config_sections() {
        let cases = [
            ("unknown_root = true", "unknown field"),
            ("[build]\nunknown_build = 1", "unknown field"),
            ("[package]\noutput_dir = \"dist\"", "unknown field"),
            (
                "[hosts.prod]\nhost = \"10.0.0.1\"\nremote_path = \"/srv/app\"",
                "unknown field",
            ),
        ];

        for (toml, expected) in cases {
            let err = LinshipConfig::parse_str(toml, PathBuf::from(".")).unwrap_err();
            assert!(
                err.contains(expected),
                "expected `{expected}` in error for:\n{toml}\ngot: {err}"
            );
        }
    }

    #[test]
    fn resolves_ssh_keepalive_timeouts_and_known_hosts_with_host_overrides() {
        use std::time::Duration;

        let config = LinshipConfig::parse_str(
            r#"
[deploy]
connect_timeout_secs = 30
inactivity_timeout_secs = 120
keepalive_interval_secs = 20
keepalive_max = 5
known_hosts = "ssh/known_hosts"

[hosts.default-host]
host = "10.0.0.1"
user = "deploy"

[hosts.custom-host]
host = "10.0.0.2"
user = "deploy"
connect_timeout_secs = 10
keepalive_interval_secs = 0
known_hosts = "/etc/ssh/custom_known_hosts"
"#,
            PathBuf::from("/workspace/project"),
        )
        .unwrap();

        let default_opts = config.ssh_connect_options(Some("default-host"));
        assert_eq!(default_opts.connect_timeout, Duration::from_secs(30));
        assert_eq!(default_opts.inactivity_timeout, Duration::from_secs(120));
        assert_eq!(
            default_opts.keepalive_interval,
            Some(Duration::from_secs(20))
        );
        assert_eq!(default_opts.keepalive_max, 5);
        assert_eq!(
            default_opts.known_hosts_path,
            Some(PathBuf::from("/workspace/project/ssh/known_hosts"))
        );

        let custom_opts = config.ssh_connect_options(Some("custom-host"));
        assert_eq!(custom_opts.connect_timeout, Duration::from_secs(10));
        assert_eq!(custom_opts.inactivity_timeout, Duration::from_secs(120));
        assert_eq!(custom_opts.keepalive_interval, None);
        assert_eq!(custom_opts.keepalive_max, 5);
        assert_eq!(
            custom_opts.known_hosts_path,
            Some(PathBuf::from("/etc/ssh/custom_known_hosts"))
        );

        let zero_err =
            LinshipConfig::parse_str("[deploy]\nconnect_timeout_secs = 0", PathBuf::from("."))
                .unwrap_err();
        assert!(zero_err.contains("connect_timeout_secs"));
    }

    #[test]
    fn parses_and_renders_post_upload_commands() {
        use super::render_post_upload_command;

        let config = LinshipConfig::parse_str(
            r#"
[hosts.single]
host = "10.0.0.1"
user = "deploy"
post_upload = "tar -xzf {remote_path} -C {remote_dir}"

[hosts.multi]
host = "10.0.0.2"
user = "deploy"
post_upload = ["cd {remote_dir} && sha256sum -c {file_name}.sha256", "systemctl restart demo"]
"#,
            PathBuf::from("."),
        )
        .unwrap();

        let single_cmds = config.hosts["single"]
            .post_upload
            .as_ref()
            .unwrap()
            .commands();
        assert_eq!(single_cmds, vec!["tar -xzf {remote_path} -C {remote_dir}"]);
        assert_eq!(
            render_post_upload_command(
                single_cmds[0],
                "/srv/app/demo.tar.gz",
                "/srv/app",
                "demo.tar.gz"
            ),
            "tar -xzf /srv/app/demo.tar.gz -C /srv/app"
        );

        let multi_cmds = config.hosts["multi"]
            .post_upload
            .as_ref()
            .unwrap()
            .commands();
        assert_eq!(multi_cmds.len(), 2);

        let empty_err = LinshipConfig::parse_str(
            "[hosts.bad]\nhost = \"10.0.0.3\"\npost_upload = \"   \"",
            PathBuf::from("."),
        )
        .unwrap_err();
        assert!(empty_err.contains("post_upload"));
    }
}
