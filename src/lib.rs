mod artifact;
mod builder;
pub mod cli;
mod config;
pub mod deploy;
mod metadata;
mod package;
mod process;
mod release;
mod remote;

pub use artifact::BuildOutput;
pub use builder::{build_linux, build_linux_with_status};
pub use config::{
    BuildBackend, BuildConfig, LINUX_MUSL_AARCH64_TARGET, LINUX_MUSL_TARGET,
    LINUX_MUSL_X86_64_TARGET, RELEASE_PROFILE, ReleaseConfig, SUPPORTED_LINUX_MUSL_TARGETS,
    default_linux_musl_targets,
};
pub use package::{PackageOutput, package_linux};
pub use release::{
    MultiReleaseOutput, ReleaseOutput, build_linux_artifact, package_linux_targets, release_linux,
    release_linux_targets,
};
pub use remote::{
    DEFAULT_REMOTE_CONFIG_FILE, FileUploadOutput, HostConfig, PreparedCommand, RemoteBackend,
    RemoteCommandOptions, RemoteConfig, ensure_windows_plink_installed, prepare_file_upload,
    prepare_file_upload_with_options, upload_configured_files,
    upload_configured_files_with_options, upload_host_file, upload_host_file_with_options,
};
