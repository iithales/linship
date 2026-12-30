use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::json;
use sha2::{Digest, Sha256};
use tar::{Builder, Header};

use crate::artifact::{BuildOutput, ensure_binary_exists, resolve_build_output};
use crate::metadata::{ProjectMetadata, read_project_metadata};
use crate::{RELEASE_PROFILE, ReleaseConfig};

#[derive(Clone, Debug)]
pub struct PackageOutput {
    pub staging_dir: PathBuf,
    pub archive_path: PathBuf,
    pub checksum_path: PathBuf,
    pub manifest_path: PathBuf,
    pub sha256: String,
}

pub fn package_linux(config: &ReleaseConfig) -> Result<PackageOutput, String> {
    let metadata = read_project_metadata(config)?;
    let build = resolve_build_output(config, &metadata);
    create_linux_package(config, &metadata, &build)
}

pub(crate) fn create_linux_package(
    config: &ReleaseConfig,
    metadata: &ProjectMetadata,
    build: &BuildOutput,
) -> Result<PackageOutput, String> {
    ensure_binary_exists(build)?;

    let release_name = release_name(metadata, config);
    let staging_dir = config.dist_dir.join(&release_name);
    let archive_path = config.dist_dir.join(format!("{release_name}.tar.gz"));
    let checksum_path = config
        .dist_dir
        .join(format!("{release_name}.tar.gz.sha256"));
    let manifest_path = config.dist_dir.join(format!("{release_name}.json"));

    fs::create_dir_all(&config.dist_dir).map_err(|error| {
        format!(
            "failed to create dist dir {}: {error}",
            config.dist_dir.display()
        )
    })?;

    if staging_dir.exists() {
        fs::remove_dir_all(&staging_dir).map_err(|error| {
            format!(
                "failed to remove stale staging dir {}: {error}",
                staging_dir.display()
            )
        })?;
    }
    fs::create_dir_all(&staging_dir).map_err(|error| {
        format!(
            "failed to create staging dir {}: {error}",
            staging_dir.display()
        )
    })?;

    let staged_files = stage_files(config, metadata, build, &release_name, &staging_dir)?;
    write_tar_gz(&archive_path, &staged_files)?;
    let sha256 = sha256_file(&archive_path)?;
    write_checksum(&checksum_path, &archive_path, &sha256)?;
    write_manifest(
        &manifest_path,
        config,
        metadata,
        build,
        &archive_path,
        &sha256,
        &staged_files,
    )?;

    println!(
        "Linux release package written to {}",
        archive_path.display()
    );

    Ok(PackageOutput {
        staging_dir,
        archive_path,
        checksum_path,
        manifest_path,
        sha256,
    })
}

fn stage_files(
    config: &ReleaseConfig,
    metadata: &ProjectMetadata,
    build: &BuildOutput,
    release_name: &str,
    staging_dir: &Path,
) -> Result<Vec<StagedFile>, String> {
    let mut staged_files = Vec::new();
    let mut seen_names = BTreeSet::new();

    let binary_staged_path = staging_dir.join(&metadata.binary_name);
    fs::copy(&build.binary_path, &binary_staged_path).map_err(|error| {
        format!(
            "failed to stage binary {}: {error}",
            build.binary_path.display()
        )
    })?;
    seen_names.insert(metadata.binary_name.clone());
    staged_files.push(StagedFile {
        source_path: binary_staged_path,
        archive_path: archive_path(release_name, &metadata.binary_name),
        manifest_path: metadata.binary_name.clone(),
        mode: 0o755,
    });

    for include in include_files(config) {
        let file_name = file_name(&include)?;
        if !seen_names.insert(file_name.clone()) {
            continue;
        }

        if !include.is_file() {
            return Err(format!("include file {} is not a file", include.display()));
        }

        let staged_path = staging_dir.join(&file_name);
        fs::copy(&include, &staged_path).map_err(|error| {
            format!(
                "failed to stage include file {}: {error}",
                include.display()
            )
        })?;
        staged_files.push(StagedFile {
            source_path: staged_path,
            archive_path: archive_path(release_name, &file_name),
            manifest_path: file_name,
            mode: 0o644,
        });
    }

    Ok(staged_files)
}

fn include_files(config: &ReleaseConfig) -> Vec<PathBuf> {
    let mut files = Vec::new();

    for name in [
        "README.md",
        "README",
        "LICENSE",
        "LICENSE.md",
        "COPYING",
        "NOTICE",
    ] {
        let path = config.project_root.join(name);
        if path.is_file() {
            files.push(path);
        }
    }

    for path in &config.include_files {
        if path.is_absolute() {
            files.push(path.clone());
        } else {
            files.push(config.project_root.join(path));
        }
    }

    files
}

fn write_tar_gz(archive_path: &Path, files: &[StagedFile]) -> Result<(), String> {
    let archive = File::create(archive_path).map_err(|error| {
        format!(
            "failed to create archive {}: {error}",
            archive_path.display()
        )
    })?;
    let encoder = GzEncoder::new(archive, Compression::default());
    let mut tar = Builder::new(encoder);

    for file in files {
        append_file(&mut tar, file)?;
    }

    let encoder = tar
        .into_inner()
        .map_err(|error| format!("failed to finish tar archive: {error}"))?;
    encoder
        .finish()
        .map_err(|error| format!("failed to finish gzip archive: {error}"))?;

    Ok(())
}

fn append_file<W: Write>(tar: &mut Builder<W>, file: &StagedFile) -> Result<(), String> {
    let mut source = File::open(&file.source_path).map_err(|error| {
        format!(
            "failed to open staged file {}: {error}",
            file.source_path.display()
        )
    })?;
    let size = source
        .metadata()
        .map_err(|error| {
            format!(
                "failed to read metadata for staged file {}: {error}",
                file.source_path.display()
            )
        })?
        .len();
    let mut header = Header::new_gnu();
    header.set_size(size);
    header.set_mode(file.mode);
    header.set_mtime(0);
    header.set_cksum();

    tar.append_data(&mut header, file.archive_path.as_str(), &mut source)
        .map_err(|error| {
            format!(
                "failed to append {} to archive: {error}",
                file.source_path.display()
            )
        })
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|error| format!("failed to open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];

    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    Ok(format!("{:x}", hasher.finalize()))
}

fn write_checksum(path: &Path, archive_path: &Path, sha256: &str) -> Result<(), String> {
    let archive_name = file_name(archive_path)?;
    fs::write(path, format!("{sha256}  {archive_name}\n"))
        .map_err(|error| format!("failed to write checksum file {}: {error}", path.display()))
}

fn write_manifest(
    path: &Path,
    config: &ReleaseConfig,
    metadata: &ProjectMetadata,
    build: &BuildOutput,
    archive_path: &Path,
    sha256: &str,
    staged_files: &[StagedFile],
) -> Result<(), String> {
    let files: Vec<&str> = staged_files
        .iter()
        .map(|file| file.manifest_path.as_str())
        .collect();
    let manifest = json!({
        "package": metadata.package_name,
        "version": metadata.version,
        "target": config.target,
        "profile": RELEASE_PROFILE,
        "binary": build.binary_name,
        "archive": file_name(archive_path)?,
        "sha256": sha256,
        "files": files,
    });
    let rendered = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("failed to render release manifest: {error}"))?;
    fs::write(path, format!("{rendered}\n")).map_err(|error| {
        format!(
            "failed to write release manifest {}: {error}",
            path.display()
        )
    })
}

pub(crate) fn write_unified_manifest(
    config: &ReleaseConfig,
    metadata: &ProjectMetadata,
    releases: &[crate::release::ReleaseOutput],
) -> Result<PathBuf, String> {
    let manifest_path = config.dist_dir.join(format!(
        "{}-v{}-release.json",
        metadata.package_name, metadata.version
    ));

    let mut targets = Vec::with_capacity(releases.len());
    for release in releases {
        targets.push(json!({
            "target": release.build.target,
            "profile": release.build.profile,
            "binary": release.build.binary_name,
            "archive": file_name(&release.package.archive_path)?,
            "checksum": file_name(&release.package.checksum_path)?,
            "manifest": file_name(&release.package.manifest_path)?,
            "sha256": release.package.sha256,
        }));
    }

    let manifest = json!({
        "package": metadata.package_name,
        "version": metadata.version,
        "profile": RELEASE_PROFILE,
        "targets": targets,
    });
    let rendered = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("failed to render unified release manifest: {error}"))?;
    fs::write(&manifest_path, format!("{rendered}\n")).map_err(|error| {
        format!(
            "failed to write unified release manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    Ok(manifest_path)
}

fn release_name(metadata: &ProjectMetadata, config: &ReleaseConfig) -> String {
    format!(
        "{}-v{}-{}",
        metadata.package_name, metadata.version, config.target
    )
}

fn archive_path(release_name: &str, file_name: &str) -> String {
    format!("{release_name}/{file_name}")
}

fn file_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(ToString::to_string)
        .ok_or_else(|| format!("path does not have a valid file name: {}", path.display()))
}

struct StagedFile {
    source_path: PathBuf,
    archive_path: String,
    manifest_path: String,
    mode: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LINUX_MUSL_AARCH64_TARGET, LINUX_MUSL_X86_64_TARGET};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "linux-packager-test-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn packages_multiple_targets_and_writes_unified_manifest() {
        let root = unique_temp_dir("multi-arch");
        let dist_dir = root.join("dist");
        fs::write(root.join("README.md"), "# demo\n").expect("write README");

        let metadata = ProjectMetadata {
            package_name: "demo-app".to_string(),
            version: "0.2.0".to_string(),
            binary_name: "demo-app".to_string(),
            target_directory: root.join("target"),
        };

        let mut releases = Vec::new();
        for target in [LINUX_MUSL_X86_64_TARGET, LINUX_MUSL_AARCH64_TARGET] {
            let bin_dir = metadata.target_directory.join(target).join(RELEASE_PROFILE);
            fs::create_dir_all(&bin_dir).expect("create bin dir");
            let bin_path = bin_dir.join(&metadata.binary_name);
            fs::write(&bin_path, format!("binary-{target}")).expect("write binary");

            let config = ReleaseConfig::new(&root)
                .with_target(target)
                .with_dist_dir(&dist_dir);
            let build = BuildOutput {
                target: target.to_string(),
                profile: RELEASE_PROFILE.to_string(),
                binary_name: metadata.binary_name.clone(),
                binary_path: bin_path,
            };
            let package = create_linux_package(&config, &metadata, &build).expect("package");
            assert!(package.archive_path.is_file());
            assert!(package.checksum_path.is_file());
            assert!(package.manifest_path.is_file());
            releases.push(crate::release::ReleaseOutput { build, package });
        }

        let base_config = ReleaseConfig::new(&root).with_dist_dir(&dist_dir);
        let unified_path =
            write_unified_manifest(&base_config, &metadata, &releases).expect("unified manifest");
        let unified_raw = fs::read_to_string(&unified_path).expect("read unified manifest");
        let unified: serde_json::Value =
            serde_json::from_str(&unified_raw).expect("parse unified manifest");

        assert_eq!(unified["package"], "demo-app");
        assert_eq!(unified["version"], "0.2.0");
        let targets = unified["targets"].as_array().expect("targets array");
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0]["target"], LINUX_MUSL_X86_64_TARGET);
        assert_eq!(targets[1]["target"], LINUX_MUSL_AARCH64_TARGET);

        let _ = fs::remove_dir_all(&root);
    }
}
