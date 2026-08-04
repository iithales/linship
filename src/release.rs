use crate::ReleaseConfig;
use crate::artifact::{BuildOutput, ensure_binary_exists, resolve_build_output};
use crate::builder::build_linux;
use crate::metadata::read_project_metadata;
use crate::package::{PackageOutput, create_linux_package};

#[derive(Clone, Debug)]
pub struct ReleaseOutput {
    pub build: BuildOutput,
    pub package: PackageOutput,
}

pub fn build_linux_artifact(config: &ReleaseConfig) -> Result<BuildOutput, String> {
    build_linux(&config.build_config())?;
    let metadata = read_project_metadata(config)?;
    let build = resolve_build_output(config, &metadata);
    ensure_binary_exists(&build)?;
    Ok(build)
}

pub fn release_linux(config: &ReleaseConfig) -> Result<ReleaseOutput, String> {
    build_linux(&config.build_config())?;

    let metadata = read_project_metadata(config)?;
    let build = resolve_build_output(config, &metadata);
    ensure_binary_exists(&build)?;
    let package = create_linux_package(config, &metadata, &build)?;

    Ok(ReleaseOutput { build, package })
}
