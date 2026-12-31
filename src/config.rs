use std::env;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub const LINUX_MUSL_TARGET: &str = "x86_64-unknown-linux-musl";
pub const LINUX_MUSL_X86_64_TARGET: &str = "x86_64-unknown-linux-musl";
pub const LINUX_MUSL_AARCH64_TARGET: &str = "aarch64-unknown-linux-musl";
pub const SUPPORTED_LINUX_MUSL_TARGETS: &[&str] =
    &[LINUX_MUSL_X86_64_TARGET, LINUX_MUSL_AARCH64_TARGET];
pub const RELEASE_PROFILE: &str = "release";

pub fn default_linux_musl_targets() -> Vec<String> {
    SUPPORTED_LINUX_MUSL_TARGETS
        .iter()
        .map(|target| (*target).to_string())
        .collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildBackend {
    #[default]
    Zigbuild,
    Cross,
}

impl BuildBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zigbuild => "zigbuild",
            Self::Cross => "cross",
        }
    }
}

impl fmt::Display for BuildBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BuildBackend {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "zigbuild" => Ok(Self::Zigbuild),
            "cross" => Ok(Self::Cross),
            other => Err(format!(
                "unsupported build backend `{other}`; expected `zigbuild` or `cross`"
            )),
        }
    }
}

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub project_root: PathBuf,
    pub target: String,
    pub backend: BuildBackend,
}

impl BuildConfig {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            target: LINUX_MUSL_TARGET.to_string(),
            backend: BuildBackend::default(),
        }
    }

    pub fn current_dir() -> Result<Self, String> {
        let project_root =
            env::current_dir().map_err(|error| format!("failed to read current dir: {error}"))?;
        Ok(Self::new(project_root))
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = target.into();
        self
    }

    pub fn with_backend(mut self, backend: BuildBackend) -> Self {
        self.backend = backend;
        self
    }
}

#[derive(Clone, Debug)]
pub struct ReleaseConfig {
    pub project_root: PathBuf,
    pub target: String,
    pub backend: BuildBackend,
    pub dist_dir: PathBuf,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub bin_name: Option<String>,
    pub include_files: Vec<PathBuf>,
}

impl ReleaseConfig {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        let project_root = project_root.into();
        let dist_dir = project_root.join("dist");

        Self {
            project_root,
            target: LINUX_MUSL_TARGET.to_string(),
            backend: BuildBackend::default(),
            dist_dir,
            package_name: None,
            package_version: None,
            bin_name: None,
            include_files: Vec::new(),
        }
    }

    pub fn current_dir() -> Result<Self, String> {
        let project_root =
            env::current_dir().map_err(|error| format!("failed to read current dir: {error}"))?;
        Ok(Self::new(project_root))
    }

    pub fn build_config(&self) -> BuildConfig {
        BuildConfig {
            project_root: self.project_root.clone(),
            target: self.target.clone(),
            backend: self.backend,
        }
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = target.into();
        self
    }

    pub fn with_backend(mut self, backend: BuildBackend) -> Self {
        self.backend = backend;
        self
    }

    pub fn with_dist_dir(mut self, dist_dir: impl Into<PathBuf>) -> Self {
        self.dist_dir = dist_dir.into();
        self
    }

    pub fn with_package_name(mut self, package_name: impl Into<String>) -> Self {
        self.package_name = Some(package_name.into());
        self
    }

    pub fn with_package_version(mut self, package_version: impl Into<String>) -> Self {
        self.package_version = Some(package_version.into());
        self
    }

    pub fn with_bin_name(mut self, bin_name: impl Into<String>) -> Self {
        self.bin_name = Some(bin_name.into());
        self
    }

    pub fn with_include_file(mut self, include_file: impl Into<PathBuf>) -> Self {
        self.include_files.push(include_file.into());
        self
    }
}
