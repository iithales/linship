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
    Cargo,
}

impl BuildBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zigbuild => "zigbuild",
            Self::Cross => "cross",
            Self::Cargo => "cargo",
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
            "cargo" => Ok(Self::Cargo),
            other => Err(format!(
                "unsupported build backend `{other}`; expected `zigbuild`, `cross`, or `cargo`"
            )),
        }
    }
}

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub project_root: PathBuf,
    pub target: String,
    pub backend: BuildBackend,
    pub package: Option<String>,
    pub bin: Option<String>,
    pub features: Vec<String>,
    pub no_default_features: bool,
    pub all_features: bool,
    pub strip: bool,
    pub cargo_args: Vec<String>,
}

impl BuildConfig {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            target: LINUX_MUSL_TARGET.to_string(),
            backend: BuildBackend::default(),
            package: None,
            bin: None,
            features: Vec::new(),
            no_default_features: false,
            all_features: false,
            strip: false,
            cargo_args: Vec::new(),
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

    pub fn with_package(mut self, package: impl Into<String>) -> Self {
        self.package = Some(package.into());
        self
    }

    pub fn with_bin(mut self, bin: impl Into<String>) -> Self {
        self.bin = Some(bin.into());
        self
    }

    pub fn with_feature(mut self, feature: impl Into<String>) -> Self {
        self.features.push(feature.into());
        self
    }

    pub fn with_features<I, S>(mut self, features: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.features.extend(features.into_iter().map(Into::into));
        self
    }

    pub fn with_no_default_features(mut self, no_default_features: bool) -> Self {
        self.no_default_features = no_default_features;
        self
    }

    pub fn with_all_features(mut self, all_features: bool) -> Self {
        self.all_features = all_features;
        self
    }

    pub fn with_strip(mut self, strip: bool) -> Self {
        self.strip = strip;
        self
    }

    pub fn with_cargo_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.cargo_args.extend(args.into_iter().map(Into::into));
        self
    }
}

#[derive(Clone, Debug)]
pub struct ReleaseConfig {
    pub project_root: PathBuf,
    pub target: String,
    pub backend: BuildBackend,
    pub dist_dir: PathBuf,
    pub package: Option<String>,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub bin_name: Option<String>,
    pub features: Vec<String>,
    pub no_default_features: bool,
    pub all_features: bool,
    pub strip: bool,
    pub cargo_args: Vec<String>,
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
            package: None,
            package_name: None,
            package_version: None,
            bin_name: None,
            features: Vec::new(),
            no_default_features: false,
            all_features: false,
            strip: false,
            cargo_args: Vec::new(),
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
            package: self.package.clone(),
            bin: self.bin_name.clone(),
            features: self.features.clone(),
            no_default_features: self.no_default_features,
            all_features: self.all_features,
            strip: self.strip,
            cargo_args: self.cargo_args.clone(),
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

    pub fn with_package(mut self, package: impl Into<String>) -> Self {
        self.package = Some(package.into());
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

    pub fn with_feature(mut self, feature: impl Into<String>) -> Self {
        self.features.push(feature.into());
        self
    }

    pub fn with_features<I, S>(mut self, features: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.features.extend(features.into_iter().map(Into::into));
        self
    }

    pub fn with_no_default_features(mut self, no_default_features: bool) -> Self {
        self.no_default_features = no_default_features;
        self
    }

    pub fn with_all_features(mut self, all_features: bool) -> Self {
        self.all_features = all_features;
        self
    }

    pub fn with_strip(mut self, strip: bool) -> Self {
        self.strip = strip;
        self
    }

    pub fn with_cargo_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.cargo_args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn with_include_file(mut self, include_file: impl Into<PathBuf>) -> Self {
        self.include_files.push(include_file.into());
        self
    }
}
