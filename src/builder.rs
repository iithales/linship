use crate::BuildConfig;
use crate::platforms::unix::build_linux_from_unix;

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
    build_linux_from_unix(config)
}
