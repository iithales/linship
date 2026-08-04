use std::env;
use std::process::{Command, Stdio};

use crate::BuildConfig;
use crate::process::{default_cargo_tool, run_output, run_required, run_status};

pub(crate) fn build_linux_from_unix(config: &BuildConfig) -> Result<i32, String> {
    let cargo = env::var("XBUILD_CARGO").unwrap_or_else(|_| default_cargo_tool("cargo"));
    let rustup = env::var("XBUILD_RUSTUP").unwrap_or_else(|_| default_cargo_tool("rustup"));
    let zig = env::var("XBUILD_ZIG").unwrap_or_else(|_| "zig".to_string());
    let cargo_zigbuild =
        env::var("XBUILD_CARGO_ZIGBUILD").unwrap_or_else(|_| default_cargo_tool("cargo-zigbuild"));

    run_required(&cargo_zigbuild, &["--version"])?;
    run_required(&zig, &["version"])?;

    let installed_targets = run_output(&rustup, &["target", "list", "--installed"])?;
    if installed_targets.status_code != 0 {
        return Ok(installed_targets.status_code);
    }

    if !installed_targets
        .stdout
        .lines()
        .any(|line| line.trim() == config.target)
    {
        println!("Installing Rust target: {}", config.target);
        let add_target = run_status(&rustup, &["target", "add", &config.target])?;
        if add_target != 0 {
            return Ok(add_target);
        }
    }

    println!("Building Linux musl target.");
    let status = Command::new(&cargo)
        .current_dir(&config.project_root)
        .env("XBUILD_FROM_BUILD_RS", "1")
        .args(["zigbuild", "--target", &config.target, "--release"])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| format!("failed to run {cargo}: {error}"))?;

    Ok(status.code().unwrap_or(1))
}
