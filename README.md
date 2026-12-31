# linship

Cross-platform CLI for **building**, **packaging**, and **shipping** Linux `musl`
binaries from **Windows**, **Linux**, or **macOS** — with zero changes required in
your project's `Cargo.toml` and zero external SSH tools (`plink`/`sshpass`/WSL2).

## Highlights

- **Identical workflow on Windows, Linux, and macOS**: cross-compiles Linux `musl`
  targets natively using [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild)
  (or optional Docker-based [`cross`](https://github.com/cross-rs/cross)).
- **Streaming release packaging**: writes `.tar.gz`, `.tar.gz.sha256` (hashed inline
  in a single pass), per-target `.json`, and multi-architecture `-release.json`
  manifests without leaving behind staging directories.
- **Native Rust SSH/SFTP deployment (`russh` + `russh-sftp`)**:
  - Arbitrary multi-hop jump host chains (`proxy_jump` / `proxy_jumps`).
  - Supports SSH private keys (`identity_file`, default `~/.ssh/id_*`), environment
    passwords (`password_env`), and interactive prompts (`prompt_password`) on both
    jump hosts and target servers.
  - Proper OpenSSH `~/.ssh/known_hosts` verification (`strict`, `accept-new`, or
    explicit `insecure`).
  - Pure SFTP uploads with recursive directory creation and executable permission
    preservation — no remote shell quoting or external `ssh`/`scp` binaries needed.

## Installation

Install `linship` from source:

```bash
cargo install --path .
```

You can invoke it either directly as `linship <command>` or as a Cargo subcommand
(`cargo linship <command>`).

### Cross-compilation Prerequisites

Install Zig and `cargo-zigbuild` once on your machine (Windows, Linux, or macOS):

```bash
# 1. Install cargo-zigbuild
cargo install --locked cargo-zigbuild

# 2. Install Zig
# Windows: winget install zig.zig   (or: scoop install zig)
# macOS:   brew install zig
# Linux:   use your distro package manager or https://ziglang.org/download/
```

`linship` automatically runs `rustup target add <target>` when needed.
If a project has complex Linux-only C dependencies, install `cross`
(`cargo install --locked cross`, requires Docker or Podman) and pass
`--backend cross`. When already building natively on Linux with `musl-tools`
installed, you can pass `--backend cargo` to invoke `cargo build` directly
without Zig or Docker.

## Quick Start

In any Rust project directory:

```bash
# 1. Create a starter linship.toml
linship init

# 2. Cross-compile x86_64-unknown-linux-musl (or aarch64-unknown-linux-musl)
linship build
linship build --target aarch64-unknown-linux-musl

# 3. Package an already-built binary into dist/
linship package

# 4. Preview upload routes and destinations (no network calls, secrets redacted)
linship upload --dry-run

# 5. Build, package, and upload in one command
linship release --upload
```

## CLI Commands

| Command | Description |
| :--- | :--- |
| `linship init [--path <file>] [--force]` | Scaffold a commented `linship.toml`. |
| `linship doctor [--config <file>] [--backend <backend>]` | Check local cross-compilation toolchain, Rust targets, and `linship.toml` health. |
| `linship build [--target <triple>] [--backend zigbuild\|cross\|cargo] [-p <pkg>] [--bin <name>] [--features <list>] [--strip]` | Cross-compile a Linux `musl` binary (supports workspace packages, features, and symbol stripping). |
| `linship package [--target <triple>...] [--dist-dir <dir>] [-p <pkg>] [--bin <name>] [--include <path>]` | Stream binary and docs/config files or directories into `.tar.gz` + `.sha256` + `.json` (multi-arch supported). |
| `linship upload [--config <file>] [--file <path>] [--remote-dir <dir>] [--dry-run] [hosts...]` | Upload files over native SSH/SFTP (with multi-hop jump host support). |
| `linship release [--target <triple>...] [--backend ...] [--upload] [--upload-binary] [--host <name>...] [--dry-run]` | End-to-end build, package (multi-arch supported), and optional upload. |

### Release Output Layout

Single target:

```text
dist/
  <package>-v<version>-x86_64-unknown-linux-musl.tar.gz
  <package>-v<version>-x86_64-unknown-linux-musl.tar.gz.sha256
  <package>-v<version>-x86_64-unknown-linux-musl.json
```

Multi-target (`--target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl`
or configured via `[build].targets`) also writes:

```text
dist/
  <package>-v<version>-release.json
```

## Configuration (`linship.toml`)

```toml
[build]
targets = ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"]
backend = "zigbuild" # "zigbuild" | "cross" | "cargo"
# package = "my-workspace-crate"
# bin = "my-app"
# features = ["prod"]
# no_default_features = false
# all_features = false
# strip = true
# cargo_args = ["--locked"]

[package]
dist_dir = "dist"
# bin_name = "my-app"
# include_files = ["config/default.toml"]

# Optional SSH transport settings (also overridable per host or via --known-hosts / --connect-timeout)
# [deploy]
# connect_timeout_secs = 20
# inactivity_timeout_secs = 60
# keepalive_interval_secs = 15   # 0 disables keepalive
# keepalive_max = 3
# known_hosts = "~/.ssh/known_hosts"

[hosts.jump-bastion]
host = "10.0.0.1"
user = "root"
port = 22
identity_file = "~/.ssh/id_ed25519"
host_key_checking = "accept-new"

[hosts.prod]
host = "10.0.0.10"
user = "deploy"
port = 2222
password_env = "PROD_SSH_PASSWORD" # reads secret from environment variable
# prompt_password = true           # or prompt interactively without storing secrets
remote_dir = "/srv/app"
# Optional: restrict which target triple(s) this host receives in multi-target releases
# target = "x86_64-unknown-linux-musl"
# local_file = "dist/my-app-v0.1.0-x86_64-unknown-linux-musl.tar.gz"
proxy_jump = "jump-bastion"
# For multi-hop chains: proxy_jumps = ["jump-a", "jump-b"]
host_key_checking = "accept-new"   # "strict" | "accept-new" | "insecure"
# post_upload = ["cd {remote_dir} && sha256sum -c {file_name}.sha256", "systemctl restart my-app"]
```

### Environment Variable Overrides

| Variable | Purpose |
| :--- | :--- |
| `LINSHIP_CARGO` | Custom `cargo` executable path |
| `LINSHIP_RUSTUP` | Custom `rustup` executable path |
| `LINSHIP_ZIG` | Custom `zig` executable path |
| `LINSHIP_CARGO_ZIGBUILD` | Custom `cargo-zigbuild` executable path |
| `LINSHIP_CROSS` | Custom `cross` executable path |

## Migration from `linux-packager`

- **Standalone CLI**: remove `linux-packager` from `[build-dependencies]` and delete
  `build_rs_auto` / `release_rs_auto` calls from `build.rs`; run `linship build` or
  `linship release` directly instead.
- **Configuration file**: rename `linux-packager.toml` to `linship.toml`, replace
  plaintext `password` fields with `password_env` / `identity_file` / `prompt_password`,
  and set `host_key_checking` as needed.
- **Environment variables**: rename `XBUILD_*` tool overrides to `LINSHIP_*`.

## Verification

GitHub Actions CI (`.github/workflows/ci.yml`) runs on every push and PR:

- `cargo fmt --all -- --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test --all-targets` + CLI smoke tests on Linux, macOS, and Windows
- `cargo check --all-targets --target` for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`
