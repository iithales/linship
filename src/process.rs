use std::env;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) fn run_required(command: &str, args: &[&str], hint: &str) -> Result<(), String> {
    let status = Command::new(command)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("failed to run `{command}`: {error}. {hint}"))?;

    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`{command}` exited with status {}. {hint}",
            status.code().unwrap_or(1)
        ))
    }
}

pub(crate) fn run_status(command: &str, args: &[&str]) -> Result<i32, String> {
    let status = Command::new(command)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| format!("failed to run {command}: {error}"))?;

    Ok(status.code().unwrap_or(1))
}

pub(crate) fn run_output(command: &str, args: &[&str]) -> Result<CommandOutput, String> {
    let output = Command::new(command)
        .args(args)
        .output()
        .map_err(|error| format!("failed to run {command}: {error}"))?;

    Ok(CommandOutput {
        status_code: output.status.code().unwrap_or(1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
    })
}

pub(crate) fn default_cargo_tool(name: &str) -> String {
    let file_name = if cfg!(windows) && !name.ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    };

    if let Some(cargo_home) = env::var_os("CARGO_HOME") {
        let candidate = PathBuf::from(cargo_home).join("bin").join(&file_name);
        if candidate.is_file() {
            return candidate.to_string_lossy().to_string();
        }
    }

    for home_var in ["HOME", "USERPROFILE"] {
        if let Some(home) = env::var_os(home_var) {
            let candidate = PathBuf::from(home)
                .join(".cargo")
                .join("bin")
                .join(&file_name);
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }

    name.to_string()
}

pub(crate) struct CommandOutput {
    pub(crate) status_code: i32,
    pub(crate) stdout: String,
}
