# linux-packager

Reusable Rust library for building and packaging Linux musl release artifacts
from Windows, Linux, or macOS.

## build.rs

```toml
[build-dependencies]
linux-packager = { path = "../linux-packager" }
```

```rust
fn main() {
    linux_packager::build_rs_auto().expect("Linux package build failed");
}
```

`build_rs_auto` only triggers on `cargo build --release`. It skips debug builds,
the Linux musl target build itself, and runs disabled when
`XBUILD_DISABLE_BUILD_RS=1`.

Use `release_rs_auto` when `cargo build --release` should also create a release
package under `dist/`.

```rust
fn main() {
    linux_packager::release_rs_auto().expect("Linux release failed");
}
```

## Library API

Build the Linux executable only:

```rust
fn main() -> Result<(), String> {
    let config = linux_packager::BuildConfig::current_dir()?;
    linux_packager::build_linux(&config)
}
```

Build the Linux executable and return its path:

```rust
fn main() -> Result<(), String> {
    let config = linux_packager::ReleaseConfig::current_dir()?;
    let output = linux_packager::build_linux_artifact(&config)?;

    println!("{}", output.binary_path.display());
    Ok(())
}
```

Build and package a complete Linux release:

```rust
fn main() -> Result<(), String> {
    let config = linux_packager::ReleaseConfig::current_dir()?;
    let output = linux_packager::release_linux(&config)?;

    println!("{}", output.package.archive_path.display());
    Ok(())
}
```

Package an already-built Linux executable:

```rust
fn main() -> Result<(), String> {
    let config = linux_packager::ReleaseConfig::current_dir()?;
    linux_packager::package_linux(&config)?;
    Ok(())
}
```

The default release output is:

```text
dist/
  <package>-v<version>-x86_64-unknown-linux-musl/
    <binary>
    README.md
    LICENSE
  <package>-v<version>-x86_64-unknown-linux-musl.tar.gz
  <package>-v<version>-x86_64-unknown-linux-musl.tar.gz.sha256
  <package>-v<version>-x86_64-unknown-linux-musl.json
```

## Multi-Architecture Packaging

Build or package multiple Linux musl targets (including `aarch64-unknown-linux-musl`)
and emit a unified `<package>-v<version>-release.json` manifest:

```rust
fn main() -> Result<(), String> {
    let config = linux_packager::ReleaseConfig::current_dir()?;
    let output = linux_packager::release_linux_targets(
        &config,
        linux_packager::SUPPORTED_LINUX_MUSL_TARGETS,
    )?;

    println!("Unified manifest: {}", output.manifest_path.display());
    Ok(())
}
```

Use `package_linux_targets` when the per-target binaries are already built.
Each target emits its own archive, `.sha256` checksum, and per-target `.json` manifest,
and the unified manifest aggregates every target entry.

## Verification & Release

GitHub Actions CI (`.github/workflows/ci.yml`) runs:

- `cargo fmt --all -- --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo test --all-targets` on Linux, macOS, and Windows
- `cargo check --lib --target` for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`

## File Upload

Add host upload settings to the calling project's `linux-packager.toml`:

```toml
[hosts.jump-bn]
user = "root"
host = "10.0.8.7"

[hosts.hongkong]
user = "oaadmin"
host = "103.1.32.201"
password = "..."
remote_dir = "/home/oaadmin/thales"
local_file = "./send_test_file"
proxy_jump = "jump-bn"

[hosts.shanghai]
user = "bruce"
host = "103.97.112.248"
port = "8822"
password = "..."
remote_dir = "/home/bruce/thales"
local_file = "./send_test_file"
```

Upload every host that defines `local_file`:

```powershell
cargo run --example send-files
```

Preview commands without uploading:

```powershell
cargo run --example send-files -- --dry-run
```

Upload selected hosts:

```powershell
cargo run --example send-files -- hongkong shanghai
```

Use `proxy_jumps` for multiple jump hosts:

```toml
[hosts.target]
user = "deploy"
host = "target.example.com"
remote_dir = "/srv/app"
local_file = "./dist/app.tar.gz"
proxy_jumps = ["jump-a", "jump-b"]
```

Uploads are performed over SSH by running a remote command like
`mkdir -p <remote_dir> && cat > <remote_file>` and streaming `local_file` to
that command's stdin. On Windows, hosts with `password` use PuTTY `plink` with a
temporary `-pwfile`; if `plink` is missing, the library attempts to install PuTTY
with `winget install --id PuTTY.PuTTY -e --silent`. When a Windows password
upload uses `proxy_jump` or `proxy_jumps`, the proxy chain is opened with
OpenSSH `ssh -W`, so existing OpenSSH keys, `~/.ssh/config`, and jump-host
known_hosts entries can be reused. Before the batch upload, password hosts run a
non-interactive PuTTY preflight so the library can complete the final
`plink -batch -pwfile` upload without asking the user for input. On Linux and
macOS, hosts with `password` use `sshpass -e ssh`.
