use std::{env, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    match (
        args.next().as_deref().and_then(|arg| arg.to_str()),
        args.next(),
    ) {
        (Some("--version" | "-V"), None) => println!("{}", simbox_cli::VERSION),
        (Some("--help" | "-h") | None, None) => {
            println!(
                "Simbox native preview\n\nUsage: simbox [--help | --version]\n\nUse the Python distribution for existing commands."
            );
        }
        _ => {
            eprintln!("Unknown arguments. Try simbox --help.");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}
