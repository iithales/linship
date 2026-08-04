use std::env;
use std::path::PathBuf;

use crate::{BuildConfig, LINUX_MUSL_TARGET, ReleaseConfig, build_linux, release_linux};

pub fn build_rs_auto() -> Result<(), String> {
    emit_build_rs_rerun_directives();

    let manifest_dir = match build_rs_manifest_dir()? {
        Some(manifest_dir) => manifest_dir,
        None => return Ok(()),
    };

    println!("cargo:warning=triggering Linux binary build through linux-packager");
    build_linux(&BuildConfig::new(manifest_dir))
}

pub fn release_rs_auto() -> Result<(), String> {
    emit_build_rs_rerun_directives();

    let manifest_dir = match build_rs_manifest_dir()? {
        Some(manifest_dir) => manifest_dir,
        None => return Ok(()),
    };

    println!("cargo:warning=triggering Linux release package through linux-packager");
    release_linux(&ReleaseConfig::new(manifest_dir)).map(|_| ())
}

fn build_rs_manifest_dir() -> Result<Option<PathBuf>, String> {
    if env::var("PROFILE").as_deref() != Ok("release") {
        return Ok(None);
    }

    if env::var("TARGET").as_deref() == Ok(LINUX_MUSL_TARGET) {
        return Ok(None);
    }

    if env::var("XBUILD_FROM_BUILD_RS").as_deref() == Ok("1") {
        return Ok(None);
    }

    if env::var("XBUILD_DISABLE_BUILD_RS").as_deref() == Ok("1") {
        return Ok(None);
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").map_err(|_| {
        "CARGO_MANIFEST_DIR is required when linux-packager build.rs automation runs".to_string()
    })?);

    Ok(Some(manifest_dir))
}

fn emit_build_rs_rerun_directives() {
    for name in [
        "XBUILD_DISABLE_BUILD_RS",
        "XBUILD_FROM_BUILD_RS",
        "XBUILD_OS_OVERRIDE",
        "XBUILD_TEST_RUN_ID",
        "XBUILD_WSL",
        "XBUILD_DISTRO",
        "XBUILD_BOOTSTRAP_SCRIPT",
        "XBUILD_APT_MIRROR",
        "XBUILD_RUSTUP_DIST_SERVER",
        "XBUILD_RUSTUP_UPDATE_ROOT",
        "XBUILD_RUSTUP_INIT_URL",
        "XBUILD_ZIG_VERSION",
        "XBUILD_CARGO",
        "XBUILD_RUSTUP",
        "XBUILD_ZIG",
        "XBUILD_CARGO_ZIGBUILD",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
}
