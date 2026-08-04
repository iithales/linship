use std::env;

use crate::BuildConfig;
use crate::process::{run_output, run_status};
use crate::shell::{bash_single_quote, windows_to_wsl_path};

pub(crate) fn build_linux_from_windows(config: &BuildConfig) -> Result<i32, String> {
    let wsl = env::var("XBUILD_WSL").unwrap_or_else(|_| "wsl.exe".to_string());
    let distro = env::var("XBUILD_DISTRO").unwrap_or_else(|_| "Ubuntu".to_string());

    ensure_wsl2_distro(&wsl, &distro)?;

    if !wsl_build_env_ready(&wsl, &distro, &config.target)? {
        println!("Bootstrapping {distro} build environment.");
        let bootstrap = windows_bootstrap_script(&config.target);
        let bootstrap_exit = run_status(
            &wsl,
            &["-d", &distro, "--", "bash", "-lc", bootstrap.as_str()],
        )?;
        if bootstrap_exit != 0 {
            return Ok(bootstrap_exit);
        }
    } else {
        println!("{distro} build environment already ready.");
    }

    let project_root = windows_to_wsl_path(&config.project_root)?;
    let build_command = format!(
        "set -euo pipefail; export XBUILD_FROM_BUILD_RS=1; cd {}; if [ -f \"$HOME/.cargo/env\" ]; then . \"$HOME/.cargo/env\"; fi; cargo zigbuild --target {} --release",
        bash_single_quote(&project_root),
        config.target
    );

    println!("Building Linux musl target in {distro}.");
    run_status(
        &wsl,
        &["-d", &distro, "--", "bash", "-lc", build_command.as_str()],
    )
}

fn ensure_wsl2_distro(wsl: &str, distro: &str) -> Result<(), String> {
    let output = run_output(wsl, &["--list", "--verbose"])?;
    if output.status_code != 0 {
        return Err(format!("failed to list WSL distributions with {wsl}"));
    }

    for line in output.stdout.lines() {
        let clean = line.replace('\0', "");
        let clean = clean.trim().trim_start_matches('*').trim();
        let parts: Vec<&str> = clean.split_whitespace().collect();

        if parts.len() >= 3 && parts[0] == distro && parts.last() == Some(&"2") {
            return Ok(());
        }
    }

    Err(format!(
        "{distro} is not installed as a WSL 2 distribution."
    ))
}

fn wsl_build_env_ready(wsl: &str, distro: &str, target: &str) -> Result<bool, String> {
    let ready_check = format!(
        "command -v rustc >/dev/null 2>&1 && command -v cargo >/dev/null 2>&1 && command -v zig >/dev/null 2>&1 && command -v cargo-zigbuild >/dev/null 2>&1 && rustup target list --installed | grep -qx {target}"
    );

    let status = run_status(
        wsl,
        &["-d", distro, "--", "bash", "-lc", ready_check.as_str()],
    )?;

    Ok(status == 0)
}

fn windows_bootstrap_script(target: &str) -> String {
    if let Ok(script) = env::var("XBUILD_BOOTSTRAP_SCRIPT") {
        return script;
    }

    format!(
        r#"set -euo pipefail

if [ "$(id -u)" -eq 0 ]; then
  SUDO=""
else
  SUDO="sudo"
fi

export DEBIAN_FRONTEND=noninteractive

APT_MIRROR="${{XBUILD_APT_MIRROR:-http://mirrors.aliyun.com/ubuntu}}"
if [ -n "$APT_MIRROR" ]; then
  $SUDO mkdir -p /etc/apt/sources.list.d
  if [ -f /etc/apt/sources.list.d/ubuntu.sources ] && [ ! -f /etc/apt/sources.list.d/ubuntu.sources.xbuild-backup ]; then
    $SUDO cp /etc/apt/sources.list.d/ubuntu.sources /etc/apt/sources.list.d/ubuntu.sources.xbuild-backup
  fi

  cat > /tmp/xbuild-ubuntu.sources <<EOF
Types: deb
URIs: $APT_MIRROR
Suites: noble noble-updates noble-backports noble-security
Components: main universe restricted multiverse
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
EOF
  $SUDO mv /tmp/xbuild-ubuntu.sources /etc/apt/sources.list.d/ubuntu.sources
fi

$SUDO apt-get update
$SUDO apt-get install -y build-essential pkg-config curl ca-certificates git clang lld musl-tools xz-utils

export RUSTUP_DIST_SERVER="${{XBUILD_RUSTUP_DIST_SERVER:-https://rsproxy.cn}}"
export RUSTUP_UPDATE_ROOT="${{XBUILD_RUSTUP_UPDATE_ROOT:-https://rsproxy.cn/rustup}}"

if [ -f "$HOME/.cargo/env" ]; then
  . "$HOME/.cargo/env"
fi

if ! command -v rustup >/dev/null 2>&1; then
  curl --proto '=https' --tlsv1.2 -sSf "${{XBUILD_RUSTUP_INIT_URL:-https://rsproxy.cn/rustup-init.sh}}" | sh -s -- -y --profile minimal
fi

if [ -f "$HOME/.cargo/env" ]; then
  . "$HOME/.cargo/env"
fi

rustup target add {target}

if ! command -v zig >/dev/null 2>&1; then
  ZIG_VERSION="${{XBUILD_ZIG_VERSION:-0.13.0}}"
  ZIG_ARCHIVE="zig-linux-x86_64-$ZIG_VERSION.tar.xz"
  ZIG_URL="https://ziglang.org/download/$ZIG_VERSION/$ZIG_ARCHIVE"
  ZIG_TMP="/tmp/$ZIG_ARCHIVE"

  curl -L --retry 10 --retry-delay 5 --retry-all-errors -o "$ZIG_TMP" "$ZIG_URL"
  $SUDO tar -C /opt -xf "$ZIG_TMP"
  $SUDO ln -sf "/opt/zig-linux-x86_64-$ZIG_VERSION/zig" /usr/local/bin/zig
fi

if ! command -v cargo-zigbuild >/dev/null 2>&1; then
  cargo install --locked cargo-zigbuild
fi

rustc --version
cargo --version
zig version
cargo-zigbuild --version
"#
    )
}
