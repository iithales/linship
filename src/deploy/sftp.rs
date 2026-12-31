use std::path::{Path, PathBuf};

use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::deploy::config::{
    LinshipConfig, ResolvedHop, normalize_remote_dir, normalize_remote_file_path,
};
use crate::deploy::ssh::{SshConnectOptions, SshConnection, connect_hops};

const UPLOAD_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct UploadPlan {
    pub host_name: String,
    pub hops: Vec<ResolvedHop>,
    pub local_file: PathBuf,
    pub remote_dir: String,
    pub remote_path: String,
    pub file_mode: u32,
}

impl UploadPlan {
    pub fn route_display(&self) -> String {
        self.hops
            .iter()
            .map(|hop| {
                format!(
                    "{} [{} | {}]",
                    hop.endpoint(),
                    hop.config.auth_summary(),
                    hop.config.host_key_checking
                )
            })
            .collect::<Vec<_>>()
            .join(" -> ")
    }
}

#[derive(Clone, Debug)]
pub struct UploadOutcome {
    pub host_name: String,
    pub local_file: PathBuf,
    pub remote_path: String,
    pub bytes_written: u64,
}

pub fn plan_host_upload(
    config: &LinshipConfig,
    host_name: &str,
    override_file: Option<&Path>,
    override_remote_dir: Option<&str>,
) -> Result<UploadPlan, String> {
    let host = config
        .hosts
        .get(host_name)
        .ok_or_else(|| format!("host `{host_name}` is not defined"))?;
    let hops = config.resolve_hop_chain(host_name)?;
    let local_file = config.resolve_local_file(host_name, override_file)?;
    let raw_remote_dir = override_remote_dir
        .or(host.remote_dir.as_deref())
        .ok_or_else(|| {
            format!("host `{host_name}` requires `remote_dir` in config or `--remote-dir`")
        })?;
    let remote_dir = normalize_remote_dir(raw_remote_dir)?;
    let file_name = local_file
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            format!(
                "local file does not have a valid UTF-8 file name: {}",
                local_file.display()
            )
        })?;
    let remote_path = normalize_remote_file_path(&remote_dir, file_name)?;
    let file_mode = infer_remote_mode(&local_file);

    Ok(UploadPlan {
        host_name: host_name.to_string(),
        hops,
        local_file,
        remote_dir,
        remote_path,
        file_mode,
    })
}

pub async fn upload_host(
    config: &LinshipConfig,
    host_name: &str,
    override_file: Option<&Path>,
    override_remote_dir: Option<&str>,
    options: &SshConnectOptions,
) -> Result<UploadOutcome, String> {
    let plan = plan_host_upload(config, host_name, override_file, override_remote_dir)?;
    let conn = connect_hops(&plan.hops, &config.base_dir, options).await?;
    let outcome = upload_over_connection(&conn, &plan).await;
    let _ = conn.close().await;
    outcome
}

pub async fn upload_over_connection(
    conn: &SshConnection,
    plan: &UploadPlan,
) -> Result<UploadOutcome, String> {
    let channel = conn
        .session()
        .channel_open_session()
        .await
        .map_err(|error| format!("failed to open SSH session channel for SFTP: {error}"))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|error| format!("failed to start remote SFTP subsystem: {error}"))?;

    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(|error| format!("failed to initialize SFTP session: {error}"))?;

    let result = upload_via_sftp_session(
        &sftp,
        &plan.local_file,
        &plan.remote_dir,
        &plan.remote_path,
        plan.file_mode,
    )
    .await;

    let _ = sftp.close().await;

    let bytes_written = result?;
    Ok(UploadOutcome {
        host_name: plan.host_name.clone(),
        local_file: plan.local_file.clone(),
        remote_path: plan.remote_path.clone(),
        bytes_written,
    })
}

pub async fn upload_via_sftp_session(
    sftp: &SftpSession,
    local_file: &Path,
    remote_dir: &str,
    remote_path: &str,
    file_mode: u32,
) -> Result<u64, String> {
    ensure_remote_dir(sftp, remote_dir).await?;

    let mut source = File::open(local_file).await.map_err(|error| {
        format!(
            "failed to open local file {}: {error}",
            local_file.display()
        )
    })?;
    let total_size = source
        .metadata()
        .await
        .map_err(|error| {
            format!(
                "failed to stat local file {}: {error}",
                local_file.display()
            )
        })?
        .len();

    let mut remote_file = sftp
        .open_with_flags(
            remote_path,
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
        )
        .await
        .map_err(|error| format!("failed to open remote file `{remote_path}`: {error}"))?;

    let mut buf = vec![0_u8; UPLOAD_CHUNK_BYTES];
    let mut written_total: u64 = 0;

    loop {
        let read = source.read(&mut buf).await.map_err(|error| {
            format!(
                "failed to read local file {}: {error}",
                local_file.display()
            )
        })?;
        if read == 0 {
            break;
        }
        remote_file
            .write_all(&buf[..read])
            .await
            .map_err(|error| format!("failed to write to `{remote_path}`: {error}"))?;
        written_total += read as u64;
    }

    remote_file
        .flush()
        .await
        .map_err(|error| format!("failed to flush remote file `{remote_path}`: {error}"))?;
    remote_file
        .shutdown()
        .await
        .map_err(|error| format!("failed to close remote file `{remote_path}`: {error}"))?;

    let attrs = FileAttributes {
        permissions: Some(file_mode),
        ..FileAttributes::empty()
    };
    if let Err(error) = sftp.set_metadata(remote_path, attrs).await {
        eprintln!(
            "linship: warning: uploaded `{remote_path}` ({written_total}/{total_size} bytes) but failed to set mode {:o}: {error}",
            file_mode
        );
    }

    Ok(written_total)
}

pub async fn ensure_remote_dir(sftp: &SftpSession, remote_dir: &str) -> Result<(), String> {
    for dir in remote_dir_ancestors(remote_dir) {
        let exists = sftp.try_exists(&dir).await.unwrap_or(false);
        if exists {
            continue;
        }

        if let Err(error) = sftp.create_dir(&dir).await {
            // Re-check in case another process created it concurrently or parent existed.
            if !sftp.try_exists(&dir).await.unwrap_or(false) {
                return Err(format!(
                    "failed to create remote directory `{dir}`: {error}"
                ));
            }
        }
    }
    Ok(())
}

pub fn remote_dir_ancestors(remote_dir: &str) -> Vec<String> {
    let trimmed = remote_dir.trim();
    if trimmed.is_empty() || trimmed == "/" || trimmed == "." {
        return Vec::new();
    }

    let is_abs = trimmed.starts_with('/');
    let mut ancestors = Vec::new();
    let mut current = String::new();

    for segment in trimmed
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
    {
        if is_abs {
            current.push('/');
            current.push_str(segment);
        } else {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(segment);
        }
        ancestors.push(current.clone());
    }

    ancestors
}

fn infer_remote_mode(local_file: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(local_file) {
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o111 != 0 {
                return 0o755;
            }
        }
    }

    let ext = local_file
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    match ext.as_deref() {
        Some("sh") => 0o755,
        None => 0o755,
        _ => 0o644,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use russh_sftp::client::SftpSession;
    use russh_sftp::protocol::{
        Attrs, FileAttributes, Handle, OpenFlags, SftpHandle, SftpString, Status, StatusCode,
    };
    use russh_sftp::server;

    use super::{remote_dir_ancestors, upload_via_sftp_session};

    #[derive(Default)]
    struct MockFsState {
        dirs: BTreeSet<String>,
        files: BTreeMap<String, Vec<u8>>,
        modes: BTreeMap<String, u32>,
        open_handles: BTreeMap<String, String>,
        next_handle: u64,
    }

    struct MockSftpHandler {
        state: Arc<Mutex<MockFsState>>,
    }

    impl server::Handler for MockSftpHandler {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
            let state = self.state.lock().unwrap();
            if path == "/" || state.dirs.contains(&path) || state.files.contains_key(&path) {
                Ok(Attrs {
                    id,
                    attrs: FileAttributes::empty(),
                })
            } else {
                Err(StatusCode::NoSuchFile)
            }
        }

        async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
            self.stat(id, path).await
        }

        async fn mkdir(
            &mut self,
            id: u32,
            path: SftpString,
            _attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            let mut state = self.state.lock().unwrap();
            state.dirs.insert(path);
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "ok".to_string(),
                language_tag: "en".to_string(),
            })
        }

        async fn open(
            &mut self,
            id: u32,
            filename: SftpString,
            _pflags: OpenFlags,
            _attrs: FileAttributes,
        ) -> Result<Handle, Self::Error> {
            let mut state = self.state.lock().unwrap();
            state.next_handle += 1;
            let handle_id = format!("h{}", state.next_handle);
            state.files.insert(filename.clone(), Vec::new());
            state.open_handles.insert(handle_id.clone(), filename);
            Ok(Handle {
                id,
                handle: SftpHandle::from(handle_id),
            })
        }

        async fn write(
            &mut self,
            id: u32,
            handle: SftpHandle,
            offset: u64,
            data: Vec<u8>,
        ) -> Result<Status, Self::Error> {
            let handle_key = String::from_utf8_lossy(handle.as_ref()).to_string();
            let mut state = self.state.lock().unwrap();
            let path = state
                .open_handles
                .get(&handle_key)
                .cloned()
                .ok_or(StatusCode::Failure)?;
            let buf = state.files.entry(path).or_default();
            let end = offset as usize + data.len();
            if buf.len() < end {
                buf.resize(end, 0);
            }
            buf[offset as usize..end].copy_from_slice(&data);
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "ok".to_string(),
                language_tag: "en".to_string(),
            })
        }

        async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
            let handle_key = String::from_utf8_lossy(handle.as_ref()).to_string();
            let mut state = self.state.lock().unwrap();
            state.open_handles.remove(&handle_key);
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "ok".to_string(),
                language_tag: "en".to_string(),
            })
        }

        async fn setstat(
            &mut self,
            id: u32,
            path: SftpString,
            attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            if let Some(mode) = attrs.permissions {
                let mut state = self.state.lock().unwrap();
                state.modes.insert(path, mode);
            }
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "ok".to_string(),
                language_tag: "en".to_string(),
            })
        }
    }

    fn temp_file(label: &str, name: &str, content: &[u8]) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "linship-sftp-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn computes_remote_directory_ancestors_safely() {
        assert_eq!(Vec::<String>::new(), remote_dir_ancestors("/"));
        assert_eq!(Vec::<String>::new(), remote_dir_ancestors("."));
        assert_eq!(
            vec!["/srv", "/srv/app", "/srv/app/releases"],
            remote_dir_ancestors("/srv/app/releases/")
        );
        assert_eq!(
            vec!["deploy", "deploy/bin"],
            remote_dir_ancestors("deploy/bin")
        );
    }

    #[tokio::test]
    async fn uploads_file_recursively_creating_dirs_and_setting_mode() {
        let payload = vec![b'x'; 150_000];
        let local = temp_file("nested", "app.tar.gz", &payload);

        let state = Arc::new(Mutex::new(MockFsState::default()));
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        server::run(
            server_io,
            MockSftpHandler {
                state: Arc::clone(&state),
            },
        )
        .await;

        let sftp = SftpSession::new(client_io).await.unwrap();
        let written = upload_via_sftp_session(
            &sftp,
            &local,
            "/srv/app/releases",
            "/srv/app/releases/app.tar.gz",
            0o644,
        )
        .await
        .unwrap();

        assert_eq!(written, payload.len() as u64);

        {
            let guard = state.lock().unwrap();
            assert!(guard.dirs.contains("/srv"));
            assert!(guard.dirs.contains("/srv/app"));
            assert!(guard.dirs.contains("/srv/app/releases"));
            assert_eq!(
                guard.files.get("/srv/app/releases/app.tar.gz"),
                Some(&payload)
            );
            assert_eq!(
                guard.modes.get("/srv/app/releases/app.tar.gz"),
                Some(&0o644)
            );
        }

        // Also test uploading directly to root "/" without calling mkdir on "/"
        let root_written = upload_via_sftp_session(&sftp, &local, "/", "/app.tar.gz", 0o755)
            .await
            .unwrap();
        assert_eq!(root_written, payload.len() as u64);
        let guard = state.lock().unwrap();
        assert!(!guard.dirs.contains("/"));
        assert_eq!(guard.files.get("/app.tar.gz"), Some(&payload));
        assert_eq!(guard.modes.get("/app.tar.gz"), Some(&0o755));

        let _ = fs::remove_dir_all(local.parent().unwrap());
    }
}
