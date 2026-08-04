use std::path::PathBuf;

use crate::metadata::ProjectMetadata;
use crate::{RELEASE_PROFILE, ReleaseConfig};

#[derive(Clone, Debug)]
pub struct BuildOutput {
    pub target: String,
    pub profile: String,
    pub binary_name: String,
    pub binary_path: PathBuf,
}

pub(crate) fn resolve_build_output(
    config: &ReleaseConfig,
    metadata: &ProjectMetadata,
) -> BuildOutput {
    BuildOutput {
        target: config.target.clone(),
        profile: RELEASE_PROFILE.to_string(),
        binary_name: metadata.binary_name.clone(),
        binary_path: metadata
            .target_directory
            .join(&config.target)
            .join(RELEASE_PROFILE)
            .join(&metadata.binary_name),
    }
}

pub(crate) fn ensure_binary_exists(output: &BuildOutput) -> Result<(), String> {
    if output.binary_path.is_file() {
        Ok(())
    } else {
        Err(format!(
            "Linux binary was not found at {}",
            output.binary_path.display()
        ))
    }
}
