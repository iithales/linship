use std::env;
use std::path::PathBuf;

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

#[derive(Clone, Debug)]
pub struct BuildConfig {
    pub project_root: PathBuf,
    pub target: String,
}

impl BuildConfig {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            target: LINUX_MUSL_TARGET.to_string(),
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
}

#[derive(Clone, Debug)]
pub struct ReleaseConfig {
    pub project_root: PathBuf,
    pub target: String,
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
        }
    }

    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.target = target.into();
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
