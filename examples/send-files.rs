use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use linux_packager::{
    DEFAULT_REMOTE_CONFIG_FILE, RemoteCommandOptions, RemoteConfig,
    prepare_file_upload_with_options, upload_configured_files_with_options,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<(), String> {
    let mut config_path = PathBuf::from(DEFAULT_REMOTE_CONFIG_FILE);
    let mut dry_run = false;
    let mut host_names = Vec::new();
    let mut args = env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" => {
                let value = args
                    .next()
                    .ok_or_else(|| format!("{arg} requires a config path"))?;
                config_path = PathBuf::from(value);
            }
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            other if other.starts_with('-') => {
                return Err(format!("unsupported argument: {other}"));
            }
            host_name => host_names.push(host_name.to_string()),
        }
    }

    let config = RemoteConfig::from_file(&config_path)?;
    let options = RemoteCommandOptions::default();
    let selected_hosts = if host_names.is_empty() {
        config.hosts_with_local_file()
    } else {
        host_names
    };

    if selected_hosts.is_empty() {
        return Err("no hosts define `local_file`; nothing to upload".to_string());
    }

    if dry_run {
        for host_name in &selected_hosts {
            let command = prepare_file_upload_with_options(&config, host_name, &options)?;
            for preflight_command in &command.preflight_commands {
                println!(
                    "{host_name}: preflight {}",
                    preflight_command.redacted_display()
                );
            }
            println!("{host_name}: {}", command.redacted_display());
        }
        return Ok(());
    }

    let outputs = upload_configured_files_with_options(&config, &selected_hosts, &options)?;
    for output in outputs {
        println!(
            "{}: {} -> {}",
            output.host_name,
            output.local_file.display(),
            output.remote_destination
        );
    }

    Ok(())
}

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  cargo run --example send-files -- [--config <path>] [--dry-run] [host ...]");
    eprintln!();
    eprintln!("When no host is given, every [hosts.*] entry with local_file is uploaded.");
}
