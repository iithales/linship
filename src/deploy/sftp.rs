use std::collections::BTreeMap;
use std::io::{IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::deploy::config::{
    LinshipConfig, ResolvedHop, normalize_remote_dir, normalize_remote_file_path,
    render_post_upload_command,
};
use crate::deploy::ssh::{SshConnectOptions, SshConnection, connect_hops};

const UPLOAD_CHUNK_BYTES: usize = 64 * 1024;
pub const DEFAULT_UPLOAD_CONCURRENCY: usize = 4;
static TEMP_UPLOAD_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct UploadPlan {
    pub host_name: String,
    pub hops: Vec<ResolvedHop>,
    pub local_file: PathBuf,
    pub remote_dir: String,
    pub remote_path: String,
    pub file_mode: u32,
    pub post_upload: Vec<String>,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadProgress {
    pub host_name: String,
    pub remote_path: String,
    pub bytes_written: u64,
    pub total_bytes: u64,
}

pub type ProgressCallback = Arc<dyn Fn(UploadProgress) + Send + Sync>;

/// Create a stderr progress callback when `enabled` is true and stderr is an interactive TTY.
/// Returns `None` in non-TTY / CI environments so logs remain free of control characters.
pub fn stderr_progress_callback(enabled: bool) -> Option<ProgressCallback> {
    if !enabled || !std::io::stderr().is_terminal() {
        return None;
    }

    struct Tracker {
        started_at: BTreeMap<(String, String), Instant>,
        last_render: Option<Instant>,
    }

    let state = Arc::new(Mutex::new(Tracker {
        started_at: BTreeMap::new(),
        last_render: None,
    }));

    Some(Arc::new(move |progress: UploadProgress| {
        let Ok(mut tracker) = state.lock() else {
            return;
        };
        let now = Instant::now();
        let key = (progress.host_name.clone(), progress.remote_path.clone());
        let start = *tracker.started_at.entry(key.clone()).or_insert(now);
        let finished = progress.bytes_written >= progress.total_bytes;

        if !finished
            && tracker
                .last_render
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(100))
        {
            return;
        }
        tracker.last_render = Some(now);

        let line = format_progress_line(&progress, now.duration_since(start));
        let mut stderr = std::io::stderr();
        if finished {
            let _ = writeln!(stderr, "\r\x1b[2K{line}");
            tracker.started_at.remove(&key);
        } else {
            let _ = write!(stderr, "\r\x1b[2K{line}");
        }
        let _ = stderr.flush();
    }))
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.2} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_progress_line(progress: &UploadProgress, elapsed: Duration) -> String {
    let pct = progress
        .bytes_written
        .saturating_mul(100)
        .checked_div(progress.total_bytes)
        .map_or(100, |value| value.min(100));
    let file_name = progress
        .remote_path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(progress.remote_path.as_str());

    let secs = elapsed.as_secs_f64();
    let speed_bytes_per_sec = if secs > 0.001 && progress.bytes_written > 0 {
        Some((progress.bytes_written as f64 / secs) as u64)
    } else {
        None
    };

    let speed_text = speed_bytes_per_sec
        .map(|bps| format!("{}/s", format_bytes(bps)))
        .unwrap_or_else(|| "-- B/s".to_string());

    let eta_text = if progress.bytes_written >= progress.total_bytes {
        "done".to_string()
    } else if let Some(bps) = speed_bytes_per_sec.filter(|bps| *bps > 0) {
        let remaining = progress.total_bytes.saturating_sub(progress.bytes_written);
        let eta_secs = remaining.div_ceil(bps);
        if eta_secs >= 60 {
            format!("ETA {}m{:02}s", eta_secs / 60, eta_secs % 60)
        } else {
            format!("ETA {eta_secs}s")
        }
    } else {
        "ETA --".to_string()
    };

    format!(
        "Uploading {}: {} {:>3}% ({}/{}) {} {}",
        progress.host_name,
        file_name,
        pct,
        format_bytes(progress.bytes_written),
        format_bytes(progress.total_bytes),
        speed_text,
        eta_text
    )
}

pub fn plan_host_upload(
    config: &LinshipConfig,
    host_name: &str,
    override_file: Option<&Path>,
    override_remote_dir: Option<&str>,
) -> Result<UploadPlan, String> {
    let local_file = config.resolve_local_file(host_name, override_file)?;
    let file_mode = infer_remote_mode(&local_file);
    build_host_upload_plan(
        config,
        host_name,
        local_file,
        override_remote_dir,
        file_mode,
    )
}

/// Build an upload plan for dry-run previews without requiring `local_file` to exist on disk.
pub fn plan_host_upload_preview(
    config: &LinshipConfig,
    host_name: &str,
    local_file: PathBuf,
    override_remote_dir: Option<&str>,
    file_mode: u32,
) -> Result<UploadPlan, String> {
    build_host_upload_plan(
        config,
        host_name,
        local_file,
        override_remote_dir,
        file_mode,
    )
}

fn build_host_upload_plan(
    config: &LinshipConfig,
    host_name: &str,
    local_file: PathBuf,
    override_remote_dir: Option<&str>,
    file_mode: u32,
) -> Result<UploadPlan, String> {
    let host = config
        .hosts
        .get(host_name)
        .ok_or_else(|| format!("host `{host_name}` is not defined"))?;
    let hops = config.resolve_hop_chain(host_name)?;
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
    let post_upload = host
        .post_upload
        .as_ref()
        .map(|hooks| {
            hooks
                .commands()
                .into_iter()
                .map(|cmd| render_post_upload_command(cmd, &remote_path, &remote_dir, file_name))
                .collect()
        })
        .unwrap_or_default();

    Ok(UploadPlan {
        host_name: host_name.to_string(),
        hops,
        local_file,
        remote_dir,
        remote_path,
        file_mode,
        post_upload,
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
    let mut outcomes = upload_plans_over_connection(conn, std::slice::from_ref(plan)).await?;
    outcomes
        .pop()
        .ok_or_else(|| "internal error: expected one upload outcome".to_string())
}

pub async fn upload_plans_over_connection(
    conn: &SshConnection,
    plans: &[UploadPlan],
) -> Result<Vec<UploadOutcome>, String> {
    upload_plans_over_connection_with_progress(conn, plans, None).await
}

pub async fn upload_plans_over_connection_with_progress(
    conn: &SshConnection,
    plans: &[UploadPlan],
    progress: Option<&ProgressCallback>,
) -> Result<Vec<UploadOutcome>, String> {
    if plans.is_empty() {
        return Ok(Vec::new());
    }

    validate_upload_plans(plans)?;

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

    let mut outcomes = Vec::with_capacity(plans.len());
    let mut upload_err = None;

    for plan in plans {
        match upload_via_sftp_session_with_progress(
            &sftp,
            &plan.local_file,
            &plan.remote_dir,
            &plan.remote_path,
            plan.file_mode,
            &plan.host_name,
            progress,
        )
        .await
        {
            Ok(bytes_written) => outcomes.push(UploadOutcome {
                host_name: plan.host_name.clone(),
                local_file: plan.local_file.clone(),
                remote_path: plan.remote_path.clone(),
                bytes_written,
            }),
            Err(error) => {
                upload_err = Some(error);
                break;
            }
        }
    }

    let _ = sftp.close().await;

    if let Some(error) = upload_err {
        return Err(error);
    }

    for plan in plans {
        for command in &plan.post_upload {
            conn.exec_checked(command, true).await.map_err(|error| {
                format!(
                    "post_upload hook failed on host `{}` after uploading `{}`: {error}",
                    plan.host_name, plan.remote_path
                )
            })?;
        }
    }

    Ok(outcomes)
}

pub async fn upload_host_plans(
    config: &LinshipConfig,
    plans: &[UploadPlan],
    options: &SshConnectOptions,
) -> Result<Vec<UploadOutcome>, String> {
    upload_host_plans_with_progress(config, plans, options, None).await
}

pub async fn upload_host_plans_with_progress(
    config: &LinshipConfig,
    plans: &[UploadPlan],
    options: &SshConnectOptions,
    progress: Option<&ProgressCallback>,
) -> Result<Vec<UploadOutcome>, String> {
    let Some(first) = plans.first() else {
        return Ok(Vec::new());
    };
    if plans.iter().any(|plan| plan.host_name != first.host_name) {
        return Err(
            "upload_host_plans requires all upload plans to target the same host".to_string(),
        );
    }

    let conn = connect_hops(&first.hops, &config.base_dir, options).await?;
    let outcome = upload_plans_over_connection_with_progress(&conn, plans, progress).await;
    let _ = conn.close().await;
    outcome
}

/// Validate that no two plans target the same `(host_name, remote_path)`.
pub fn validate_upload_plans(plans: &[UploadPlan]) -> Result<(), String> {
    let mut destinations: BTreeMap<(&str, &str), &Path> = BTreeMap::new();
    for plan in plans {
        let key = (plan.host_name.as_str(), plan.remote_path.as_str());
        if let Some(previous_local) = destinations.insert(key, plan.local_file.as_path()) {
            return Err(format!(
                "upload collision on host `{}` for remote path `{}`: both {} and {} resolve to the same destination (set per-host `target` in linship.toml or upload target-suffixed archives)",
                plan.host_name,
                plan.remote_path,
                previous_local.display(),
                plan.local_file.display()
            ));
        }
    }
    Ok(())
}

/// Group upload plans by `host_name` while preserving first-seen host order and per-host plan order.
pub fn group_plans_by_host(plans: &[UploadPlan]) -> Vec<Vec<UploadPlan>> {
    let mut host_order = Vec::new();
    let mut by_host: BTreeMap<String, Vec<UploadPlan>> = BTreeMap::new();

    for plan in plans {
        if !by_host.contains_key(&plan.host_name) {
            host_order.push(plan.host_name.clone());
        }
        by_host
            .entry(plan.host_name.clone())
            .or_default()
            .push(plan.clone());
    }

    host_order
        .into_iter()
        .filter_map(|host| by_host.remove(&host))
        .collect()
}

fn batch_requires_interactive_prompt(plans: &[UploadPlan], options: &SshConnectOptions) -> bool {
    options.interactive_password
        && plans
            .iter()
            .any(|plan| plan.hops.iter().any(|hop| hop.config.prompt_password))
}

pub async fn execute_upload_batch(
    config: &LinshipConfig,
    plans: &[UploadPlan],
    options: &SshConnectOptions,
    max_concurrency: usize,
) -> Result<Vec<UploadOutcome>, String> {
    execute_upload_batch_with_options(config, plans, |_| options.clone(), max_concurrency).await
}

pub async fn execute_upload_batch_with_options<F>(
    config: &LinshipConfig,
    plans: &[UploadPlan],
    resolve_options: F,
    max_concurrency: usize,
) -> Result<Vec<UploadOutcome>, String>
where
    F: FnMut(&str) -> SshConnectOptions,
{
    execute_upload_batch_with_progress(config, plans, resolve_options, max_concurrency, None).await
}

pub async fn execute_upload_batch_with_progress<F>(
    config: &LinshipConfig,
    plans: &[UploadPlan],
    mut resolve_options: F,
    max_concurrency: usize,
    progress: Option<ProgressCallback>,
) -> Result<Vec<UploadOutcome>, String>
where
    F: FnMut(&str) -> SshConnectOptions,
{
    if plans.is_empty() {
        return Ok(Vec::new());
    }

    validate_upload_plans(plans)?;

    let groups = group_plans_by_host(plans);
    let group_options: Vec<SshConnectOptions> = groups
        .iter()
        .map(|group| resolve_options(&group[0].host_name))
        .collect();
    let any_interactive = groups
        .iter()
        .zip(group_options.iter())
        .any(|(group, opts)| batch_requires_interactive_prompt(group, opts));
    let effective_concurrency = if any_interactive {
        1
    } else {
        max_concurrency.max(1)
    };

    if effective_concurrency == 1 || groups.len() <= 1 {
        let mut outcomes = Vec::with_capacity(plans.len());
        for (group, opts) in groups.iter().zip(group_options.iter()) {
            let mut host_outcomes =
                upload_host_plans_with_progress(config, group, opts, progress.as_ref()).await?;
            outcomes.append(&mut host_outcomes);
        }
        return Ok(outcomes);
    }

    let semaphore = Arc::new(Semaphore::new(effective_concurrency));
    let mut join_set = JoinSet::new();

    for (idx, (group, opts)) in groups.into_iter().zip(group_options).enumerate() {
        let host_name = group[0].host_name.clone();
        let cfg = config.clone();
        let sem = Arc::clone(&semaphore);
        let prog = progress.clone();

        join_set.spawn(async move {
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|_| format!("host `{host_name}`: upload concurrency semaphore closed"))?;
            let result = upload_host_plans_with_progress(&cfg, &group, &opts, prog.as_ref()).await;
            Ok::<(usize, String, Result<Vec<UploadOutcome>, String>), String>((
                idx, host_name, result,
            ))
        });
    }

    let mut ordered: Vec<(usize, Vec<UploadOutcome>)> = Vec::new();
    let mut errors: Vec<(usize, String)> = Vec::new();

    while let Some(joined) = join_set.join_next().await {
        match joined {
            Ok(Ok((idx, _host_name, Ok(host_outcomes)))) => {
                ordered.push((idx, host_outcomes));
            }
            Ok(Ok((idx, host_name, Err(error)))) => {
                errors.push((idx, format!("host `{host_name}`: {error}")));
            }
            Ok(Err(error)) => {
                errors.push((usize::MAX, error));
            }
            Err(join_error) => {
                errors.push((usize::MAX, format!("upload task panicked: {join_error}")));
            }
        }
    }

    if !errors.is_empty() {
        errors.sort_by_key(|(idx, _)| *idx);
        let messages: Vec<String> = errors.into_iter().map(|(_, msg)| msg).collect();
        return Err(messages.join("; "));
    }

    ordered.sort_by_key(|(idx, _)| *idx);
    let mut outcomes = Vec::with_capacity(plans.len());
    for (_, mut host_outcomes) in ordered {
        outcomes.append(&mut host_outcomes);
    }

    Ok(outcomes)
}

pub async fn upload_via_sftp_session(
    sftp: &SftpSession,
    local_file: &Path,
    remote_dir: &str,
    remote_path: &str,
    file_mode: u32,
) -> Result<u64, String> {
    upload_via_sftp_session_with_progress(
        sftp,
        local_file,
        remote_dir,
        remote_path,
        file_mode,
        "",
        None,
    )
    .await
}

pub async fn upload_via_sftp_session_with_progress(
    sftp: &SftpSession,
    local_file: &Path,
    remote_dir: &str,
    remote_path: &str,
    file_mode: u32,
    host_name: &str,
    progress: Option<&ProgressCallback>,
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

    let temp_path = make_temp_remote_path(remote_dir, remote_path);
    let upload_result = write_temp_remote_file(
        sftp,
        &mut source,
        local_file,
        &temp_path,
        remote_path,
        file_mode,
        total_size,
        host_name,
        progress,
    )
    .await;

    let written_total = match upload_result {
        Ok(written) => written,
        Err(error) => {
            let _ = sftp.remove_file(&temp_path).await;
            return Err(error);
        }
    };

    if let Err(error) = replace_remote_file(sftp, &temp_path, remote_path).await {
        let _ = sftp.remove_file(&temp_path).await;
        return Err(error);
    }

    Ok(written_total)
}

#[allow(clippy::too_many_arguments)]
async fn write_temp_remote_file(
    sftp: &SftpSession,
    source: &mut File,
    local_file: &Path,
    temp_path: &str,
    remote_path: &str,
    file_mode: u32,
    total_size: u64,
    host_name: &str,
    progress: Option<&ProgressCallback>,
) -> Result<u64, String> {
    let mut remote_file = sftp
        .open_with_flags(
            temp_path,
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
        )
        .await
        .map_err(|error| format!("failed to open temporary remote file `{temp_path}`: {error}"))?;

    if let Some(callback) = progress {
        callback(UploadProgress {
            host_name: host_name.to_string(),
            remote_path: remote_path.to_string(),
            bytes_written: 0,
            total_bytes: total_size,
        });
    }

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
            .map_err(|error| format!("failed to write to `{temp_path}`: {error}"))?;
        written_total += read as u64;
        if let Some(callback) = progress {
            callback(UploadProgress {
                host_name: host_name.to_string(),
                remote_path: remote_path.to_string(),
                bytes_written: written_total,
                total_bytes: total_size,
            });
        }
    }

    remote_file
        .flush()
        .await
        .map_err(|error| format!("failed to flush remote file `{temp_path}`: {error}"))?;
    remote_file
        .shutdown()
        .await
        .map_err(|error| format!("failed to close remote file `{temp_path}`: {error}"))?;

    let attrs = FileAttributes {
        permissions: Some(file_mode),
        ..FileAttributes::empty()
    };
    if let Err(error) = sftp.set_metadata(temp_path, attrs).await {
        eprintln!(
            "linship: warning: uploaded `{temp_path}` ({written_total}/{total_size} bytes) but failed to set mode {:o}: {error}",
            file_mode
        );
    }

    Ok(written_total)
}

async fn replace_remote_file(
    sftp: &SftpSession,
    temp_path: &str,
    remote_path: &str,
) -> Result<(), String> {
    match sftp.posix_rename(temp_path, remote_path).await {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) => {
            return Err(format!(
                "failed to atomically rename `{temp_path}` to `{remote_path}`: {error}"
            ));
        }
    }

    if let Err(rename_err) = sftp.rename(temp_path, remote_path).await {
        if sftp.try_exists(remote_path).await.unwrap_or(false) {
            sftp.remove_file(remote_path).await.map_err(|remove_err| {
                format!(
                    "failed to replace existing remote file `{remote_path}` (rename error: {rename_err}; remove error: {remove_err})"
                )
            })?;
            sftp.rename(temp_path, remote_path)
                .await
                .map_err(|retry_err| {
                    format!(
                        "failed to rename `{temp_path}` to `{remote_path}` after removing previous file: {retry_err}"
                    )
                })?;
        } else {
            return Err(format!(
                "failed to rename `{temp_path}` to `{remote_path}`: {rename_err}"
            ));
        }
    }

    Ok(())
}

fn make_temp_remote_path(remote_dir: &str, remote_path: &str) -> String {
    let base_name = remote_path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("upload");
    let seq = TEMP_UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp_name = format!(
        ".{base_name}.linship.tmp.{}.{seq}.{nanos}",
        std::process::id()
    );
    let dir = remote_dir.trim().trim_end_matches('/');
    if dir.is_empty() && remote_dir.trim().starts_with('/') {
        format!("/{temp_name}")
    } else if dir.is_empty() || dir == "." {
        temp_name
    } else {
        format!("{dir}/{temp_name}")
    }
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
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use russh_sftp::client::SftpSession;
    use russh_sftp::extensions;
    use russh_sftp::protocol::{
        Attrs, FileAttributes, Handle, OpenFlags, Packet, SftpHandle, SftpString, Status,
        StatusCode, Version,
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
        fail_write_after_bytes: Option<u64>,
        support_posix_rename: bool,
        posix_rename_calls: usize,
        remove_calls: usize,
    }

    struct MockSftpHandler {
        state: Arc<Mutex<MockFsState>>,
    }

    fn decode_two_sftp_strings(data: &[u8]) -> Option<(String, String)> {
        let len1 = u32::from_be_bytes(data.get(0..4)?.try_into().ok()?) as usize;
        let s1_end = 4 + len1;
        let s1 = std::str::from_utf8(data.get(4..s1_end)?).ok()?.to_string();
        let len2 = u32::from_be_bytes(data.get(s1_end..s1_end + 4)?.try_into().ok()?) as usize;
        let s2_start = s1_end + 4;
        let s2 = std::str::from_utf8(data.get(s2_start..s2_start + len2)?)
            .ok()?
            .to_string();
        Some((s1, s2))
    }

    impl server::Handler for MockSftpHandler {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn init(
            &mut self,
            _version: u32,
            _extensions: HashMap<String, String>,
        ) -> Result<Version, Self::Error> {
            let mut version = Version::new();
            if self.state.lock().unwrap().support_posix_rename {
                version
                    .extensions
                    .insert(extensions::POSIX_RENAME.to_string(), "1".to_string());
            }
            Ok(version)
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
            if let Some(limit) = state.fail_write_after_bytes
                && offset + data.len() as u64 > limit
            {
                return Err(StatusCode::Failure);
            }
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

        async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
            let mut state = self.state.lock().unwrap();
            state.remove_calls += 1;
            if state.files.remove(&filename).is_none() {
                return Err(StatusCode::NoSuchFile);
            }
            state.modes.remove(&filename);
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "ok".to_string(),
                language_tag: "en".to_string(),
            })
        }

        async fn rename(
            &mut self,
            id: u32,
            oldpath: SftpString,
            newpath: SftpString,
        ) -> Result<Status, Self::Error> {
            let mut state = self.state.lock().unwrap();
            // Standard SFTP v3 rename fails if destination already exists
            if state.files.contains_key(&newpath) {
                return Err(StatusCode::Failure);
            }
            let content = state.files.remove(&oldpath).ok_or(StatusCode::NoSuchFile)?;
            state.files.insert(newpath.clone(), content);
            if let Some(mode) = state.modes.remove(&oldpath) {
                state.modes.insert(newpath, mode);
            }
            Ok(Status {
                id,
                status_code: StatusCode::Ok,
                error_message: "ok".to_string(),
                language_tag: "en".to_string(),
            })
        }

        async fn extended(
            &mut self,
            id: u32,
            request: String,
            data: Vec<u8>,
        ) -> Result<Packet, Self::Error> {
            if request == extensions::POSIX_RENAME {
                let (oldpath, newpath) =
                    decode_two_sftp_strings(&data).ok_or(StatusCode::BadMessage)?;
                let mut state = self.state.lock().unwrap();
                state.posix_rename_calls += 1;
                let content = state.files.remove(&oldpath).ok_or(StatusCode::NoSuchFile)?;
                state.files.insert(newpath.clone(), content);
                if let Some(mode) = state.modes.remove(&oldpath) {
                    state.modes.insert(newpath, mode);
                } else {
                    state.modes.remove(&newpath);
                }
                return Ok(Packet::Status(Status {
                    id,
                    status_code: StatusCode::Ok,
                    error_message: "ok".to_string(),
                    language_tag: "en".to_string(),
                }));
            }
            Err(StatusCode::OpUnsupported)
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
            assert_eq!(guard.files.len(), 1);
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
        assert_eq!(guard.files.len(), 2);
        assert_eq!(guard.files.get("/app.tar.gz"), Some(&payload));
        assert_eq!(guard.modes.get("/app.tar.gz"), Some(&0o755));

        let _ = fs::remove_dir_all(local.parent().unwrap());
    }

    #[tokio::test]
    async fn replaces_existing_file_via_posix_rename_and_v3_fallback() {
        let updated_payload = b"new-binary-payload".to_vec();
        let local = temp_file("replace", "my-app", &updated_payload);

        // 1. Server with posix-rename@openssh.com replaces atomically in one step
        let posix_state = Arc::new(Mutex::new(MockFsState {
            support_posix_rename: true,
            ..MockFsState::default()
        }));
        {
            let mut guard = posix_state.lock().unwrap();
            guard.dirs.insert("/srv".to_string());
            guard
                .files
                .insert("/srv/my-app".to_string(), b"old-binary".to_vec());
            guard.modes.insert("/srv/my-app".to_string(), 0o644);
        }

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        server::run(
            server_io,
            MockSftpHandler {
                state: Arc::clone(&posix_state),
            },
        )
        .await;
        let sftp = SftpSession::new(client_io).await.unwrap();

        upload_via_sftp_session(&sftp, &local, "/srv", "/srv/my-app", 0o755)
            .await
            .unwrap();
        {
            let guard = posix_state.lock().unwrap();
            assert_eq!(guard.posix_rename_calls, 1);
            assert_eq!(guard.remove_calls, 0);
            assert_eq!(guard.files.len(), 1);
            assert_eq!(guard.files.get("/srv/my-app"), Some(&updated_payload));
            assert_eq!(guard.modes.get("/srv/my-app"), Some(&0o755));
        }

        // 2. Server without posix-rename falls back to remove + rename
        let v3_state = Arc::new(Mutex::new(MockFsState::default()));
        {
            let mut guard = v3_state.lock().unwrap();
            guard.dirs.insert("/srv".to_string());
            guard
                .files
                .insert("/srv/my-app".to_string(), b"old-binary".to_vec());
        }

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        server::run(
            server_io,
            MockSftpHandler {
                state: Arc::clone(&v3_state),
            },
        )
        .await;
        let sftp = SftpSession::new(client_io).await.unwrap();

        upload_via_sftp_session(&sftp, &local, "/srv", "/srv/my-app", 0o755)
            .await
            .unwrap();
        {
            let guard = v3_state.lock().unwrap();
            assert_eq!(guard.posix_rename_calls, 0);
            assert_eq!(guard.remove_calls, 1);
            assert_eq!(guard.files.len(), 1);
            assert_eq!(guard.files.get("/srv/my-app"), Some(&updated_payload));
            assert_eq!(guard.modes.get("/srv/my-app"), Some(&0o755));
        }

        let _ = fs::remove_dir_all(local.parent().unwrap());
    }

    #[tokio::test]
    async fn cleans_up_temp_file_and_preserves_existing_file_on_write_error() {
        let large_payload = vec![b'z'; 150_000];
        let local = temp_file("fail-cleanup", "app.bin", &large_payload);

        let state = Arc::new(Mutex::new(MockFsState {
            fail_write_after_bytes: Some(32 * 1024),
            ..MockFsState::default()
        }));
        {
            let mut guard = state.lock().unwrap();
            guard.dirs.insert("/srv".to_string());
            guard
                .files
                .insert("/srv/app.bin".to_string(), b"original-live-binary".to_vec());
            guard.modes.insert("/srv/app.bin".to_string(), 0o755);
        }

        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        server::run(
            server_io,
            MockSftpHandler {
                state: Arc::clone(&state),
            },
        )
        .await;
        let sftp = SftpSession::new(client_io).await.unwrap();

        let err = upload_via_sftp_session(&sftp, &local, "/srv", "/srv/app.bin", 0o755)
            .await
            .unwrap_err();
        assert!(
            err.contains("failed to write")
                || err.contains("failed to flush")
                || err.contains("failed to close"),
            "unexpected upload error: {err}"
        );

        let guard = state.lock().unwrap();
        // Temp file was cleaned up and the existing live binary remained intact
        assert_eq!(guard.files.len(), 1);
        assert_eq!(
            guard.files.get("/srv/app.bin").map(Vec::as_slice),
            Some(b"original-live-binary".as_slice())
        );

        let _ = fs::remove_dir_all(local.parent().unwrap());
    }

    #[derive(Clone)]
    struct MockSshSftpServer {
        expected_user: String,
        expected_password: String,
        fs_state: Arc<Mutex<MockFsState>>,
        ssh_connections: Arc<std::sync::atomic::AtomicUsize>,
        sftp_sessions: Arc<std::sync::atomic::AtomicUsize>,
        exec_commands: Arc<Mutex<Vec<String>>>,
        channels: Arc<Mutex<HashMap<russh::ChannelId, russh::Channel<russh::server::Msg>>>>,
    }

    impl russh::server::Server for MockSshSftpServer {
        type Handler = Self;

        fn new_client(&mut self, _peer_addr: Option<std::net::SocketAddr>) -> Self::Handler {
            self.ssh_connections
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Self {
                expected_user: self.expected_user.clone(),
                expected_password: self.expected_password.clone(),
                fs_state: Arc::clone(&self.fs_state),
                ssh_connections: Arc::clone(&self.ssh_connections),
                sftp_sessions: Arc::clone(&self.sftp_sessions),
                exec_commands: Arc::clone(&self.exec_commands),
                channels: Arc::new(Mutex::new(HashMap::new())),
            }
        }
    }

    impl russh::server::Handler for MockSshSftpServer {
        type Error = russh::Error;

        async fn auth_password(
            &mut self,
            user: &str,
            password: &str,
        ) -> Result<russh::server::Auth, Self::Error> {
            if user == self.expected_user && password == self.expected_password {
                Ok(russh::server::Auth::Accept)
            } else {
                Ok(russh::server::Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                })
            }
        }

        async fn channel_open_session(
            &mut self,
            channel: russh::Channel<russh::server::Msg>,
            _session: &mut russh::server::Session,
        ) -> Result<bool, Self::Error> {
            self.channels.lock().unwrap().insert(channel.id(), channel);
            Ok(true)
        }

        async fn subsystem_request(
            &mut self,
            channel_id: russh::ChannelId,
            name: &str,
            session: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            if name == "sftp"
                && let Some(channel) = self.channels.lock().unwrap().remove(&channel_id)
            {
                self.sftp_sessions
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                session.channel_success(channel_id)?;
                let handler = MockSftpHandler {
                    state: Arc::clone(&self.fs_state),
                };
                tokio::spawn(async move {
                    server::run(channel.into_stream(), handler).await;
                });
                return Ok(());
            }
            session.channel_failure(channel_id)?;
            Ok(())
        }

        async fn exec_request(
            &mut self,
            channel: russh::ChannelId,
            data: &[u8],
            session: &mut russh::server::Session,
        ) -> Result<(), Self::Error> {
            let cmd = String::from_utf8_lossy(data).to_string();
            self.exec_commands.lock().unwrap().push(cmd.clone());
            session.channel_success(channel)?;
            if cmd.contains("exit 1") {
                session.exit_status_request(channel, 1)?;
            } else {
                session.exit_status_request(channel, 0)?;
            }
            session.eof(channel)?;
            session.close(channel)?;
            Ok(())
        }
    }

    async fn spawn_mock_ssh_sftp(
        user: &str,
        password: &str,
    ) -> (
        u16,
        Arc<Mutex<MockFsState>>,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<Mutex<Vec<String>>>,
    ) {
        use russh::keys::ssh_key::rand_core::OsRng;
        use russh::keys::{Algorithm, PrivateKey};
        use russh::server::Server as _;

        let fs_state = Arc::new(Mutex::new(MockFsState {
            support_posix_rename: true,
            ..MockFsState::default()
        }));
        let ssh_connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let sftp_sessions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let exec_commands = Arc::new(Mutex::new(Vec::new()));

        let host_key = PrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let config = Arc::new(russh::server::Config {
            keys: vec![host_key],
            ..russh::server::Config::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let mut srv = MockSshSftpServer {
            expected_user: user.to_string(),
            expected_password: password.to_string(),
            fs_state: Arc::clone(&fs_state),
            ssh_connections: Arc::clone(&ssh_connections),
            sftp_sessions: Arc::clone(&sftp_sessions),
            exec_commands: Arc::clone(&exec_commands),
            channels: Arc::new(Mutex::new(HashMap::new())),
        };
        tokio::spawn(async move {
            let _ = srv.run_on_socket(config, &listener).await;
        });

        (
            port,
            fs_state,
            ssh_connections,
            sftp_sessions,
            exec_commands,
        )
    }

    #[tokio::test]
    async fn reuses_single_ssh_and_sftp_session_per_host_and_runs_multi_host_batch() {
        use super::{
            batch_requires_interactive_prompt, execute_upload_batch, group_plans_by_host,
            plan_host_upload,
        };
        use crate::deploy::{LinshipConfig, SshConnectOptions};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("linship-batch-test-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file_a = dir.join("app-x86_64.tar.gz");
        let file_b = dir.join("app-aarch64.tar.gz");
        fs::write(&file_a, b"payload-x86_64").unwrap();
        fs::write(&file_b, b"payload-aarch64").unwrap();

        let (port_a, state_a, conns_a, sftps_a, exec_a) =
            spawn_mock_ssh_sftp("deploy", "pw-a").await;
        let (port_b, state_b, conns_b, sftps_b, _exec_b) =
            spawn_mock_ssh_sftp("deploy", "pw-b").await;

        let config = LinshipConfig::parse_str(
            &format!(
                r#"
[hosts.alpha]
host = "127.0.0.1"
port = {port_a}
user = "deploy"
password = "pw-a"
remote_dir = "/srv/alpha"
host_key_checking = "insecure"
post_upload = "echo deployed {{file_name}} to {{remote_dir}}"

[hosts.beta]
host = "127.0.0.1"
port = {port_b}
user = "deploy"
password = "pw-b"
remote_dir = "/srv/beta"
host_key_checking = "insecure"
"#
            ),
            dir.clone(),
        )
        .unwrap();

        // Interleave plans across hosts to confirm grouping merges same-host uploads
        let plans = vec![
            plan_host_upload(&config, "alpha", Some(&file_a), None).unwrap(),
            plan_host_upload(&config, "beta", Some(&file_a), None).unwrap(),
            plan_host_upload(&config, "alpha", Some(&file_b), None).unwrap(),
            plan_host_upload(&config, "beta", Some(&file_b), None).unwrap(),
        ];

        let grouped = group_plans_by_host(&plans);
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[0].len(), 2);
        assert_eq!(grouped[0][0].host_name, "alpha");
        assert_eq!(grouped[1][0].host_name, "beta");

        let options = SshConnectOptions {
            known_hosts_path: Some(dir.join("known_hosts")),
            interactive_password: false,
            ..SshConnectOptions::default()
        };
        assert!(!batch_requires_interactive_prompt(&plans, &options));

        let outcomes = execute_upload_batch(&config, &plans, &options, 4)
            .await
            .unwrap();
        assert_eq!(outcomes.len(), 4);
        assert_eq!(outcomes[0].host_name, "alpha");
        assert_eq!(outcomes[1].host_name, "alpha");
        assert_eq!(outcomes[2].host_name, "beta");
        assert_eq!(outcomes[3].host_name, "beta");

        // Each host opened exactly 1 SSH connection and 1 SFTP session for both files
        assert_eq!(conns_a.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sftps_a.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(conns_b.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(sftps_b.load(std::sync::atomic::Ordering::SeqCst), 1);

        {
            let guard_a = state_a.lock().unwrap();
            assert_eq!(
                guard_a
                    .files
                    .get("/srv/alpha/app-x86_64.tar.gz")
                    .map(Vec::as_slice),
                Some(b"payload-x86_64".as_slice())
            );
            assert_eq!(
                guard_a
                    .files
                    .get("/srv/alpha/app-aarch64.tar.gz")
                    .map(Vec::as_slice),
                Some(b"payload-aarch64".as_slice())
            );
        }
        {
            let guard_b = state_b.lock().unwrap();
            assert_eq!(
                guard_b
                    .files
                    .get("/srv/beta/app-x86_64.tar.gz")
                    .map(Vec::as_slice),
                Some(b"payload-x86_64".as_slice())
            );
            assert_eq!(
                guard_b
                    .files
                    .get("/srv/beta/app-aarch64.tar.gz")
                    .map(Vec::as_slice),
                Some(b"payload-aarch64".as_slice())
            );
        }

        // Verify post_upload hooks ran over the existing alpha SSH connection
        let executed = exec_a.lock().unwrap();
        assert_eq!(
            *executed,
            vec![
                "echo deployed app-x86_64.tar.gz to /srv/alpha".to_string(),
                "echo deployed app-aarch64.tar.gz to /srv/alpha".to_string(),
            ]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_interactive_prompt_requirement_across_jump_hops() {
        use super::{batch_requires_interactive_prompt, plan_host_upload};
        use crate::deploy::{LinshipConfig, SshConnectOptions};

        let local = temp_file("prompt-check", "app.tar.gz", b"payload");
        let dir = local.parent().unwrap().to_path_buf();

        let config = LinshipConfig::parse_str(
            r#"
[hosts.bastion]
host = "10.0.0.1"
user = "root"
prompt_password = true

[hosts.prod]
host = "10.0.0.2"
user = "deploy"
remote_dir = "/srv/app"
proxy_jump = "bastion"
"#,
            dir.clone(),
        )
        .unwrap();

        let plan = plan_host_upload(&config, "prod", Some(&local), None).unwrap();
        let interactive_opts = SshConnectOptions {
            interactive_password: true,
            ..SshConnectOptions::default()
        };
        let non_interactive_opts = SshConnectOptions {
            interactive_password: false,
            ..SshConnectOptions::default()
        };

        assert!(batch_requires_interactive_prompt(
            std::slice::from_ref(&plan),
            &interactive_opts
        ));
        assert!(!batch_requires_interactive_prompt(
            &[plan],
            &non_interactive_opts
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_duplicate_remote_destination_on_same_host() {
        use super::{plan_host_upload, validate_upload_plans};
        use crate::deploy::LinshipConfig;

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "linship-collision-test-{}-{nanos}",
            std::process::id()
        ));
        let x86_dir = dir.join("x86");
        let arm_dir = dir.join("arm");
        fs::create_dir_all(&x86_dir).unwrap();
        fs::create_dir_all(&arm_dir).unwrap();
        let x86_bin = x86_dir.join("my-app");
        let arm_bin = arm_dir.join("my-app");
        fs::write(&x86_bin, b"x86").unwrap();
        fs::write(&arm_bin, b"arm").unwrap();

        let config = LinshipConfig::parse_str(
            r#"
[hosts.prod]
host = "10.0.0.2"
user = "deploy"
remote_dir = "/srv/app"
"#,
            dir.clone(),
        )
        .unwrap();

        let plan_a = plan_host_upload(&config, "prod", Some(&x86_bin), None).unwrap();
        let plan_b = plan_host_upload(&config, "prod", Some(&arm_bin), None).unwrap();

        let err = validate_upload_plans(&[plan_a, plan_b]).unwrap_err();
        assert!(err.contains("upload collision on host `prod`"));
        assert!(err.contains("/srv/app/my-app"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn reports_monotonic_upload_progress_and_formats_speed_eta() {
        use std::time::Duration;

        use super::{
            ProgressCallback, UploadProgress, format_bytes, format_progress_line,
            upload_via_sftp_session_with_progress,
        };

        let payload = vec![b'p'; 160_000];
        let local = temp_file("progress", "demo.tar.gz", &payload);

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

        let events = Arc::new(Mutex::new(Vec::<UploadProgress>::new()));
        let events_clone = Arc::clone(&events);
        let cb: ProgressCallback = Arc::new(move |progress| {
            events_clone.lock().unwrap().push(progress);
        });

        let written = upload_via_sftp_session_with_progress(
            &sftp,
            &local,
            "/srv/app",
            "/srv/app/demo.tar.gz",
            0o644,
            "prod",
            Some(&cb),
        )
        .await
        .unwrap();
        assert_eq!(written, payload.len() as u64);

        let recorded = events.lock().unwrap();
        assert!(recorded.len() >= 3);
        assert_eq!(recorded.first().unwrap().bytes_written, 0);
        assert_eq!(recorded.last().unwrap().bytes_written, payload.len() as u64);
        for window in recorded.windows(2) {
            assert!(window[1].bytes_written >= window[0].bytes_written);
            assert_eq!(window[1].total_bytes, payload.len() as u64);
            assert_eq!(window[1].host_name, "prod");
        }

        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MiB");

        let mid_line = format_progress_line(
            &UploadProgress {
                host_name: "prod".to_string(),
                remote_path: "/srv/app/demo.tar.gz".to_string(),
                bytes_written: 5 * 1024 * 1024,
                total_bytes: 10 * 1024 * 1024,
            },
            Duration::from_secs(2),
        );
        assert!(mid_line.contains("prod: demo.tar.gz"));
        assert!(mid_line.contains("50%"));
        assert!(mid_line.contains("2.50 MiB/s"));
        assert!(mid_line.contains("ETA 2s"));

        let _ = fs::remove_dir_all(local.parent().unwrap());
    }
}
