use crate::BuildConfig;
use crate::host::{HostOs, detect_host};
use crate::platforms::unix::build_linux_from_unix;
use crate::platforms::windows::build_linux_from_windows;

pub fn build_linux(config: &BuildConfig) -> Result<(), String> {
    let status_code = build_linux_with_status(config)?;
    if status_code == 0 {
        Ok(())
    } else {
        Err(format!(
            "Linux package build failed with status {status_code}"
        ))
    }
}

pub fn build_linux_with_status(config: &BuildConfig) -> Result<i32, String> {
    let host = detect_host();
    println!("Detected host: {}", host.as_str());

    match host {
        HostOs::Windows => build_linux_from_windows(config),
        HostOs::Linux | HostOs::Macos => build_linux_from_unix(config),
        HostOs::Unknown(value) => Err(format!("Unsupported host OS: {value}")),
    }
}
