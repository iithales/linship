use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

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

    let archive_entries = collect_archive_entries(config, metadata, build, &release_name)?;
    let sha256 = write_tar_gz_with_sha256(&archive_path, &archive_entries)?;
    write_checksum(&checksum_path, &archive_path, &sha256)?;
    write_manifest(
        &manifest_path,
        config,
        metadata,
        build,
        &archive_path,
        &sha256,
        &archive_entries,
    )?;

    println!(
        "Linux release package written to {}",
        archive_path.display()
    );

    Ok(PackageOutput {
        archive_path,
        checksum_path,
        manifest_path,
        sha256,
    })
}

fn collect_archive_entries(
    config: &ReleaseConfig,
    metadata: &ProjectMetadata,
    build: &BuildOutput,
    release_name: &str,
) -> Result<Vec<ArchiveEntry>, String> {
    let mut entries = Vec::new();
    let mut seen_paths = BTreeSet::new();

    seen_paths.insert(metadata.binary_name.clone());
    entries.push(ArchiveEntry {
        source_path: build.binary_path.clone(),
        archive_path: archive_path(release_name, &metadata.binary_name),
        manifest_path: metadata.binary_name.clone(),
        mode: 0o755,
    });

    for (source_path, rel_path) in include_files(config)? {
        if !seen_paths.insert(rel_path.clone()) {
            continue;
        }

        if !source_path.is_file() {
            return Err(format!(
                "include file {} is not a file",
                source_path.display()
            ));
        }

        entries.push(ArchiveEntry {
            source_path,
            archive_path: archive_path(release_name, &rel_path),
            manifest_path: rel_path,
            mode: 0o644,
        });
    }

    Ok(entries)
}

fn include_files(config: &ReleaseConfig) -> Result<Vec<(PathBuf, String)>, String> {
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
            files.push((path, name.to_string()));
        }
    }

    for configured in &config.include_files {
        let (source_path, rel_path) = if configured.is_absolute() {
            let rel = configured
                .strip_prefix(&config.project_root)
                .ok()
                .and_then(|stripped| normalize_archive_rel_path(stripped).ok());
            let manifest_rel = match rel {
                Some(path) => path,
                None => file_name(configured)?,
            };
            (configured.clone(), manifest_rel)
        } else {
            let rel = normalize_archive_rel_path(configured)?;
            (config.project_root.join(configured), rel)
        };
        files.push((source_path, rel_path));
    }

    Ok(files)
}

fn normalize_archive_rel_path(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let text = part.to_str().ok_or_else(|| {
                    format!("include path is not valid UTF-8: {}", path.display())
                })?;
                parts.push(text);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "include path `{}` cannot escape the archive root",
                    path.display()
                ));
            }
        }
    }

    if parts.is_empty() {
        Err(format!("include path `{}` is empty", path.display()))
    } else {
        Ok(parts.join("/"))
    }
}

struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
}

impl<W> HashingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
        }
    }

    fn finish(mut self) -> io::Result<String>
    where
        W: Write,
    {
        self.inner.flush()?;
        Ok(format!("{:x}", self.hasher.finalize()))
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn write_tar_gz_with_sha256(archive_path: &Path, files: &[ArchiveEntry]) -> Result<String, String> {
    let archive = File::create(archive_path).map_err(|error| {
        format!(
            "failed to create archive {}: {error}",
            archive_path.display()
        )
    })?;
    let hashing = HashingWriter::new(archive);
    let encoder = GzEncoder::new(hashing, Compression::default());
    let mut tar = Builder::new(encoder);

    for file in files {
        append_file(&mut tar, file)?;
    }

    let encoder = tar
        .into_inner()
        .map_err(|error| format!("failed to finish tar archive: {error}"))?;
    let hashing = encoder
        .finish()
        .map_err(|error| format!("failed to finish gzip archive: {error}"))?;
    hashing.finish().map_err(|error| {
        format!(
            "failed to flush archive {}: {error}",
            archive_path.display()
        )
    })
}

fn append_file<W: Write>(tar: &mut Builder<W>, file: &ArchiveEntry) -> Result<(), String> {
    let mut source = File::open(&file.source_path).map_err(|error| {
        format!(
            "failed to open source file {}: {error}",
            file.source_path.display()
        )
    })?;
    let size = source
        .metadata()
        .map_err(|error| {
            format!(
                "failed to read metadata for {}: {error}",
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
    entries: &[ArchiveEntry],
) -> Result<(), String> {
    let files: Vec<&str> = entries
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

fn archive_path(release_name: &str, rel_path: &str) -> String {
    format!("{release_name}/{rel_path}")
}

fn file_name(path: &Path) -> Result<String, String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(ToString::to_string)
        .ok_or_else(|| format!("path does not have a valid file name: {}", path.display()))
}

struct ArchiveEntry {
    source_path: PathBuf,
    archive_path: String,
    manifest_path: String,
    mode: u32,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Read;

    use flate2::read::GzDecoder;
    use tar::Archive;

    use super::*;
    use crate::{LINUX_MUSL_AARCH64_TARGET, LINUX_MUSL_X86_64_TARGET};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("linship-pkg-test-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn independent_sha256(path: &Path) -> String {
        let bytes = fs::read(path).expect("read archive bytes");
        format!("{:x}", Sha256::digest(&bytes))
    }

    #[test]
    fn streams_archive_with_inline_sha256_and_no_staging_dir() {
        let root = unique_temp_dir("streaming");
        let dist_dir = root.join("dist");
        fs::write(root.join("README.md"), "# demo\n").expect("write README");
        fs::create_dir_all(root.join("config")).expect("create config dir");
        fs::write(root.join("config/default.toml"), "port = 8080\n").expect("write config");

        let metadata = ProjectMetadata {
            package_name: "demo-app".to_string(),
            version: "1.0.0".to_string(),
            binary_name: "demo-app".to_string(),
            target_directory: root.join("target"),
        };

        let bin_dir = metadata
            .target_directory
            .join(LINUX_MUSL_X86_64_TARGET)
            .join(RELEASE_PROFILE);
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        let bin_path = bin_dir.join("demo-app");
        fs::write(&bin_path, b"elf-payload").expect("write binary");

        let config = ReleaseConfig::new(&root)
            .with_target(LINUX_MUSL_X86_64_TARGET)
            .with_dist_dir(&dist_dir)
            .with_include_file("config/default.toml");
        let build = BuildOutput {
            target: LINUX_MUSL_X86_64_TARGET.to_string(),
            profile: RELEASE_PROFILE.to_string(),
            binary_name: "demo-app".to_string(),
            binary_path: bin_path,
        };

        let package = create_linux_package(&config, &metadata, &build).expect("package");

        // No leftover staging directory inside dist/
        assert!(
            !dist_dir
                .join("demo-app-v1.0.0-x86_64-unknown-linux-musl")
                .exists()
        );

        // Inline SHA-256 matches independent hash of the written archive
        assert_eq!(package.sha256, independent_sha256(&package.archive_path));

        // Inspect archive entries and modes
        let file = File::open(&package.archive_path).expect("open archive");
        let mut archive = Archive::new(GzDecoder::new(file));
        let mut entries = BTreeMap::new();
        for entry in archive.entries().expect("entries") {
            let mut entry = entry.expect("entry");
            let path = entry.path().expect("path").to_string_lossy().to_string();
            let mode = entry.header().mode().expect("mode");
            let mut content = Vec::new();
            entry.read_to_end(&mut content).expect("read entry");
            entries.insert(path, (mode, content));
        }

        assert_eq!(
            entries.get("demo-app-v1.0.0-x86_64-unknown-linux-musl/demo-app"),
            Some(&(0o755, b"elf-payload".to_vec()))
        );
        assert_eq!(
            entries.get("demo-app-v1.0.0-x86_64-unknown-linux-musl/README.md"),
            Some(&(0o644, b"# demo\n".to_vec()))
        );
        assert_eq!(
            entries.get("demo-app-v1.0.0-x86_64-unknown-linux-musl/config/default.toml"),
            Some(&(0o644, b"port = 8080\n".to_vec()))
        );

        let _ = fs::remove_dir_all(&root);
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
            assert_eq!(package.sha256, independent_sha256(&package.archive_path));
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
