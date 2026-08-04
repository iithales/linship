use std::env;
use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) fn run_required(command: &str, args: &[&str]) -> Result<(), String> {
    let status = run_status(command, args)?;
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{command} failed with status {status}"))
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
    if let Some(home) = env::var_os("HOME") {
        let candidate = PathBuf::from(home).join(".cargo").join("bin").join(name);
        if candidate.is_file() {
            return candidate.to_string_lossy().to_string();
        }
    }

    name.to_string()
}

pub(crate) struct CommandOutput {
    pub(crate) status_code: i32,
    pub(crate) stdout: String,
}
