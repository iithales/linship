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
