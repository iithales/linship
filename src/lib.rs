mod artifact;
mod build_script;
mod builder;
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
pub use config::{BuildConfig, LINUX_MUSL_TARGET, RELEASE_PROFILE, ReleaseConfig};
pub use package::{PackageOutput, package_linux};
pub use release::{ReleaseOutput, build_linux_artifact, release_linux};
pub use remote::{
    DEFAULT_REMOTE_CONFIG_FILE, FileUploadOutput, HostConfig, PreparedCommand, RemoteBackend,
    RemoteCommandOptions, RemoteConfig, ensure_windows_plink_installed, prepare_file_upload,
    prepare_file_upload_with_options, upload_configured_files,
    upload_configured_files_with_options, upload_host_file, upload_host_file_with_options,
};
