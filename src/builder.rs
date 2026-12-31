use std::env;
use std::process::{Command, Stdio};

use crate::process::{default_cargo_tool, run_output, run_required, run_status};
use crate::{BuildBackend, BuildConfig};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BuildTooling {
    pub(crate) cargo: String,
    pub(crate) rustup: String,
    pub(crate) zig: String,
    pub(crate) cargo_zigbuild: String,
    pub(crate) cross: String,
}

impl BuildTooling {
    pub(crate) fn from_env() -> Self {
        Self {
            cargo: env::var("LINSHIP_CARGO").unwrap_or_else(|_| default_cargo_tool("cargo")),
            rustup: env::var("LINSHIP_RUSTUP").unwrap_or_else(|_| default_cargo_tool("rustup")),
            zig: env::var("LINSHIP_ZIG").unwrap_or_else(|_| "zig".to_string()),
            cargo_zigbuild: env::var("LINSHIP_CARGO_ZIGBUILD")
                .unwrap_or_else(|_| default_cargo_tool("cargo-zigbuild")),
            cross: env::var("LINSHIP_CROSS").unwrap_or_else(|_| default_cargo_tool("cross")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BuildCommandSpec {
    pub(crate) program: String,
    pub(crate) args: Vec<String>,
    pub(crate) env: Vec<(String, String)>,
}

pub(crate) fn build_command_spec(config: &BuildConfig, tooling: &BuildTooling) -> BuildCommandSpec {
    let (program, mut args) = match config.backend {
        BuildBackend::Zigbuild => (
            tooling.cargo.clone(),
            vec![
                "zigbuild".to_string(),
                "--target".to_string(),
                config.target.clone(),
                "--release".to_string(),
            ],
        ),
        BuildBackend::Cross => (
            tooling.cross.clone(),
            vec![
                "build".to_string(),
                "--target".to_string(),
                config.target.clone(),
                "--release".to_string(),
            ],
        ),
        BuildBackend::Cargo => (
            tooling.cargo.clone(),
            vec![
                "build".to_string(),
                "--target".to_string(),
                config.target.clone(),
                "--release".to_string(),
            ],
        ),
    };

    if let Some(package) = config
        .package
        .as_deref()
        .map(str::trim)
        .filter(|pkg| !pkg.is_empty())
    {
        args.push("--package".to_string());
        args.push(package.to_string());
    }

    if let Some(bin) = config
        .bin
        .as_deref()
        .map(str::trim)
        .filter(|bin| !bin.is_empty())
    {
        args.push("--bin".to_string());
        args.push(bin.to_string());
    }

    if config.no_default_features {
        args.push("--no-default-features".to_string());
    }

    if config.all_features {
        args.push("--all-features".to_string());
    }

    let features: Vec<&str> = config
        .features
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|feature| !feature.is_empty())
        .collect();
    if !features.is_empty() {
        args.push("--features".to_string());
        args.push(features.join(","));
    }

    let mut env = Vec::new();
    if config.strip {
        env.push((
            "CARGO_PROFILE_RELEASE_STRIP".to_string(),
            "symbols".to_string(),
        ));
        if config.backend == BuildBackend::Cross {
            args.push("--config".to_string());
            args.push("profile.release.strip=\"symbols\"".to_string());
        }
    }

    args.extend(config.cargo_args.iter().cloned());

    BuildCommandSpec { program, args, env }
}

pub fn build_linux(config: &BuildConfig) -> Result<(), String> {
    let status_code = build_linux_with_status(config)?;
    if status_code == 0 {
        Ok(())
    } else {
        Err(format!(
            "Linux build for `{}` ({}) failed with status {status_code}",
            config.target, config.backend
        ))
    }
}

pub fn build_linux_with_status(config: &BuildConfig) -> Result<i32, String> {
    let tooling = BuildTooling::from_env();

    match config.backend {
        BuildBackend::Zigbuild => {
            run_required(
                &tooling.cargo_zigbuild,
                &["--version"],
                "Install it with `cargo install --locked cargo-zigbuild` or set LINSHIP_CARGO_ZIGBUILD.",
            )?;
            run_required(
                &tooling.zig,
                &["version"],
                "Install Zig (e.g. `winget install zig.zig`, `brew install zig`, or your Linux package manager) or set LINSHIP_ZIG.",
            )?;
            ensure_rust_target(&tooling.rustup, &config.target)?;
        }
        BuildBackend::Cross => {
            run_required(
                &tooling.cross,
                &["--version"],
                "Install it with `cargo install --locked cross` (requires Docker or Podman) or set LINSHIP_CROSS.",
            )?;
        }
        BuildBackend::Cargo => {
            run_required(
                &tooling.cargo,
                &["--version"],
                "Install Rust via https://rustup.rs or set LINSHIP_CARGO.",
            )?;
            ensure_rust_target(&tooling.rustup, &config.target)?;
        }
    }

    let spec = build_command_spec(config, &tooling);
    println!(
        "Building {} using {} ({})",
        config.target,
        config.backend,
        config.project_root.display()
    );

    let status = Command::new(&spec.program)
        .current_dir(&config.project_root)
        .args(&spec.args)
        .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|error| format!("failed to run {}: {error}", spec.program))?;

    Ok(status.code().unwrap_or(1))
}

fn ensure_rust_target(rustup: &str, target: &str) -> Result<(), String> {
    let installed_targets = run_output(rustup, &["target", "list", "--installed"])?;
    if installed_targets.status_code != 0 {
        return Err(format!(
            "`{rustup} target list --installed` failed with status {}",
            installed_targets.status_code
        ));
    }

    if !installed_targets
        .stdout
        .lines()
        .any(|line| line.trim() == target)
    {
        println!("Installing Rust target: {target}");
        let status = run_status(rustup, &["target", "add", target])?;
        if status != 0 {
            return Err(format!(
                "`{rustup} target add {target}` failed with status {status}"
            ));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BuildTooling, build_command_spec};
    use crate::{BuildBackend, BuildConfig, LINUX_MUSL_AARCH64_TARGET};

    fn fake_tooling() -> BuildTooling {
        BuildTooling {
            cargo: "cargo".to_string(),
            rustup: "rustup".to_string(),
            zig: "zig".to_string(),
            cargo_zigbuild: "cargo-zigbuild".to_string(),
            cross: "cross".to_string(),
        }
    }

    #[test]
    fn prepares_zigbuild_command_by_default() {
        let config = BuildConfig::new("/tmp/demo");
        let spec = build_command_spec(&config, &fake_tooling());

        assert_eq!("cargo", spec.program);
        assert_eq!(
            vec![
                "zigbuild",
                "--target",
                "x86_64-unknown-linux-musl",
                "--release"
            ],
            spec.args
        );
    }

    #[test]
    fn prepares_cross_command_when_selected() {
        let config = BuildConfig::new("/tmp/demo")
            .with_target(LINUX_MUSL_AARCH64_TARGET)
            .with_backend(BuildBackend::Cross);
        let spec = build_command_spec(&config, &fake_tooling());

        assert_eq!("cross", spec.program);
        assert_eq!(
            vec!["build", "--target", LINUX_MUSL_AARCH64_TARGET, "--release"],
            spec.args
        );
    }

    #[test]
    fn parses_build_backend_names() {
        assert_eq!(
            BuildBackend::Zigbuild,
            "zigbuild".parse::<BuildBackend>().unwrap()
        );
        assert_eq!(
            BuildBackend::Cross,
            "CROSS".parse::<BuildBackend>().unwrap()
        );
        assert_eq!(
            BuildBackend::Cargo,
            "cargo".parse::<BuildBackend>().unwrap()
        );
        assert!("unknown".parse::<BuildBackend>().is_err());
    }

    #[test]
    fn prepares_native_cargo_command_when_selected() {
        let config = BuildConfig::new("/tmp/demo")
            .with_backend(BuildBackend::Cargo)
            .with_strip(true);
        let spec = build_command_spec(&config, &fake_tooling());

        assert_eq!("cargo", spec.program);
        assert_eq!(
            vec![
                "build",
                "--target",
                "x86_64-unknown-linux-musl",
                "--release"
            ],
            spec.args
        );
        assert_eq!(
            vec![(
                "CARGO_PROFILE_RELEASE_STRIP".to_string(),
                "symbols".to_string()
            )],
            spec.env
        );
    }

    #[test]
    fn forwards_workspace_package_bin_features_strip_and_cargo_args() {
        let config = BuildConfig::new("/tmp/workspace")
            .with_package("api-server")
            .with_bin("api-bin")
            .with_no_default_features(true)
            .with_features(["tls", "metrics"])
            .with_strip(true)
            .with_cargo_args(["--locked"]);

        let spec = build_command_spec(&config, &fake_tooling());
        assert_eq!(spec.program, "cargo");
        assert_eq!(
            spec.args,
            vec![
                "zigbuild",
                "--target",
                "x86_64-unknown-linux-musl",
                "--release",
                "--package",
                "api-server",
                "--bin",
                "api-bin",
                "--no-default-features",
                "--features",
                "tls,metrics",
                "--locked",
            ]
        );
        assert_eq!(
            spec.env,
            vec![(
                "CARGO_PROFILE_RELEASE_STRIP".to_string(),
                "symbols".to_string()
            )]
        );

        let cross_spec = build_command_spec(
            &config
                .clone()
                .with_backend(BuildBackend::Cross)
                .with_all_features(true),
            &fake_tooling(),
        );
        assert_eq!(cross_spec.program, "cross");
        assert!(cross_spec.args.contains(&"--all-features".to_string()));
        assert!(
            cross_spec
                .args
                .contains(&"profile.release.strip=\"symbols\"".to_string())
        );
        assert_eq!(cross_spec.env, spec.env);
    }
}
