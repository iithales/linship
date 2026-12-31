use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::ReleaseConfig;
use crate::process::default_cargo_tool;

#[derive(Clone, Debug)]
pub(crate) struct ProjectMetadata {
    pub(crate) package_name: String,
    pub(crate) version: String,
    pub(crate) binary_name: String,
    pub(crate) target_directory: PathBuf,
}

pub(crate) fn read_project_metadata(config: &ReleaseConfig) -> Result<ProjectMetadata, String> {
    let cargo = std::env::var("LINSHIP_CARGO").unwrap_or_else(|_| default_cargo_tool("cargo"));
    let output = Command::new(&cargo)
        .current_dir(&config.project_root)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .map_err(|error| format!("failed to run {cargo} metadata: {error}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{cargo} metadata failed with status {}: {}",
            output.status.code().unwrap_or(1),
            stderr.trim()
        ));
    }

    let metadata: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("failed to parse cargo metadata: {error}"))?;
    let package = select_package(&metadata, config)?;
    let cargo_package_name = required_string(package, "name")?;
    let package_name = config
        .package_name
        .clone()
        .unwrap_or_else(|| cargo_package_name.to_string());
    let version = match config.package_version.clone() {
        Some(version) => version,
        None => required_string(package, "version")?.to_string(),
    };
    let binary_name = select_binary_name(package, config.bin_name.as_deref())?;
    let target_directory = required_string(&metadata, "target_directory")?;

    Ok(ProjectMetadata {
        package_name,
        version,
        binary_name,
        target_directory: PathBuf::from(target_directory),
    })
}

fn select_package<'a>(metadata: &'a Value, config: &ReleaseConfig) -> Result<&'a Value, String> {
    let packages = metadata
        .get("packages")
        .and_then(Value::as_array)
        .ok_or_else(|| "cargo metadata did not contain a packages array".to_string())?;

    if let Some(package) = &config.package {
        return packages
            .iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(package))
            .ok_or_else(|| format!("package `{package}` was not found in cargo metadata"));
    }

    if let Some(package_name) = &config.package_name {
        if let Some(package) = packages
            .iter()
            .find(|package| package.get("name").and_then(Value::as_str) == Some(package_name))
        {
            return Ok(package);
        }

        if packages.len() != 1 {
            return Err(format!(
                "package `{package_name}` was not found in cargo metadata"
            ));
        }
    }

    if packages.len() == 1 {
        return Ok(&packages[0]);
    }

    let manifest_path = config.project_root.join("Cargo.toml");
    packages
        .iter()
        .find(|package| {
            package
                .get("manifest_path")
                .and_then(Value::as_str)
                .is_some_and(|path| paths_match(path, &manifest_path))
        })
        .ok_or_else(|| {
            format!(
                "failed to identify package for project root {}",
                config.project_root.display()
            )
        })
}

fn select_binary_name(package: &Value, configured: Option<&str>) -> Result<String, String> {
    let targets = package
        .get("targets")
        .and_then(Value::as_array)
        .ok_or_else(|| "selected package did not contain a targets array".to_string())?;
    let binaries: Vec<&Value> = targets
        .iter()
        .filter(|target| is_binary_target(target))
        .collect();

    if let Some(name) = configured {
        return binaries
            .iter()
            .find(|target| target.get("name").and_then(Value::as_str) == Some(name))
            .map(|target| name_from_target(target))
            .transpose()?
            .ok_or_else(|| format!("binary target `{name}` was not found in selected package"));
    }

    match binaries.as_slice() {
        [target] => name_from_target(target),
        [] => Err("selected package does not define a binary target".to_string()),
        _ => Err(
            "selected package defines multiple binary targets; set ReleaseConfig::with_bin_name"
                .to_string(),
        ),
    }
}

fn is_binary_target(target: &Value) -> bool {
    target
        .get("kind")
        .and_then(Value::as_array)
        .is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("bin")))
}

fn name_from_target(target: &Value) -> Result<String, String> {
    required_string(target, "name").map(ToString::to_string)
}

fn required_string<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("cargo metadata value `{key}` was missing or not a string"))
}

fn paths_match(left: &str, right: &Path) -> bool {
    let left = PathBuf::from(left);
    if left == right {
        return true;
    }

    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{select_binary_name, select_package};
    use crate::ReleaseConfig;

    #[test]
    fn selects_member_package_in_virtual_workspace() {
        let metadata = json!({
            "target_directory": "/tmp/ws/target",
            "packages": [
                {
                    "name": "crate-a",
                    "version": "0.1.0",
                    "manifest_path": "/tmp/ws/crates/crate-a/Cargo.toml",
                    "targets": [
                        { "name": "crate-a", "kind": ["bin"] }
                    ]
                },
                {
                    "name": "crate-b",
                    "version": "0.2.0",
                    "manifest_path": "/tmp/ws/crates/crate-b/Cargo.toml",
                    "targets": [
                        { "name": "worker", "kind": ["bin"] },
                        { "name": "admin", "kind": ["bin"] }
                    ]
                }
            ]
        });

        let root_cfg = ReleaseConfig::new("/tmp/ws");
        assert!(select_package(&metadata, &root_cfg).is_err());

        let selected_cfg = ReleaseConfig::new("/tmp/ws")
            .with_package("crate-b")
            .with_bin_name("worker");
        let pkg = select_package(&metadata, &selected_cfg).unwrap();
        assert_eq!(pkg["name"], "crate-b");
        assert_eq!(
            select_binary_name(pkg, selected_cfg.bin_name.as_deref()).unwrap(),
            "worker"
        );

        let missing_cfg = ReleaseConfig::new("/tmp/ws").with_package("does-not-exist");
        let err = select_package(&metadata, &missing_cfg).unwrap_err();
        assert!(err.contains("does-not-exist"));
    }
}
