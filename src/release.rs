use std::path::PathBuf;

use crate::ReleaseConfig;
use crate::artifact::{BuildOutput, ensure_binary_exists, resolve_build_output};
use crate::builder::build_linux;
use crate::metadata::{ProjectMetadata, read_project_metadata};
use crate::package::{PackageOutput, create_linux_package};

#[derive(Clone, Debug)]
pub struct ReleaseOutput {
    pub build: BuildOutput,
    pub package: PackageOutput,
}

#[derive(Clone, Debug)]
pub struct MultiReleaseOutput {
    pub package_name: String,
    pub version: String,
    pub releases: Vec<ReleaseOutput>,
    pub manifest_path: PathBuf,
}

pub fn build_linux_artifact(config: &ReleaseConfig) -> Result<BuildOutput, String> {
    build_linux(&config.build_config())?;
    let metadata = read_project_metadata(config)?;
    let build = resolve_build_output(config, &metadata);
    ensure_binary_exists(&build)?;
    Ok(build)
}

pub fn release_linux(config: &ReleaseConfig) -> Result<ReleaseOutput, String> {
    let metadata = read_project_metadata(config)?;
    release_linux_with_metadata(config, &metadata)
}

fn release_linux_with_metadata(
    config: &ReleaseConfig,
    metadata: &ProjectMetadata,
) -> Result<ReleaseOutput, String> {
    build_linux(&config.build_config())?;

    let build = resolve_build_output(config, metadata);
    ensure_binary_exists(&build)?;
    let package = create_linux_package(config, metadata, &build)?;

    Ok(ReleaseOutput { build, package })
}

pub fn release_linux_targets<S: AsRef<str>>(
    config: &ReleaseConfig,
    targets: &[S],
) -> Result<MultiReleaseOutput, String> {
    if targets.is_empty() {
        return Err("at least one target triple must be provided".to_string());
    }

    let metadata = read_project_metadata(config)?;
    let mut releases = Vec::with_capacity(targets.len());
    for target in targets {
        let target_config = config.clone().with_target(target.as_ref());
        releases.push(release_linux_with_metadata(&target_config, &metadata)?);
    }

    let manifest_path = crate::package::write_unified_manifest(config, &metadata, &releases)?;
    Ok(MultiReleaseOutput {
        package_name: metadata.package_name,
        version: metadata.version,
        releases,
        manifest_path,
    })
}

pub fn package_linux_targets<S: AsRef<str>>(
    config: &ReleaseConfig,
    targets: &[S],
) -> Result<MultiReleaseOutput, String> {
    if targets.is_empty() {
        return Err("at least one target triple must be provided".to_string());
    }

    let metadata = read_project_metadata(config)?;
    let mut releases = Vec::with_capacity(targets.len());
    for target in targets {
        let target_config = config.clone().with_target(target.as_ref());
        let build = resolve_build_output(&target_config, &metadata);
        ensure_binary_exists(&build)?;
        let package = create_linux_package(&target_config, &metadata, &build)?;
        releases.push(ReleaseOutput { build, package });
    }

    let manifest_path = crate::package::write_unified_manifest(config, &metadata, &releases)?;
    Ok(MultiReleaseOutput {
        package_name: metadata.package_name,
        version: metadata.version,
        releases,
        manifest_path,
    })
}
