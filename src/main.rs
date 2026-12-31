use std::process::ExitCode;

fn main() -> ExitCode {
    let cli = linship::cli::parse_from_env();
    match linship::cli::run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}
