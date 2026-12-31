mod artifact;
mod build_script;
mod builder;
pub mod cli;
mod config;
mod host;
mod metadata;
mod package;
mod platforms;
mod process;
mod release;
mod remote;
mod shell;

pub use artifact::BuildOutput;
pub use build_script::{build_rs_auto, release_rs_auto};
pub use builder::{build_linux, build_linux_with_status};
pub use config::{
    BuildConfig, LINUX_MUSL_AARCH64_TARGET, LINUX_MUSL_TARGET, LINUX_MUSL_X86_64_TARGET,
    RELEASE_PROFILE, ReleaseConfig, SUPPORTED_LINUX_MUSL_TARGETS, default_linux_musl_targets,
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
