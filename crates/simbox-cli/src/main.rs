#![deny(unsafe_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]
fn main() -> std::process::ExitCode {
    simbox_cli::run("simbox-v2")
}
