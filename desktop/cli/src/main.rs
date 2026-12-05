//! `darkp2p`: the command-line client. `send` and `receive` arrive in Phase D2;
//! until then it answers `--version` and `--help` only.

use std::process::ExitCode;

const USAGE: &str = "\
usage: darkp2p send <path>...
       darkp2p receive <link> [--dir <directory>]
       darkp2p --version

send and receive are not available in this build yet.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["--version" | "-V"] => {
            println!("darkp2p {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        ["--help" | "-h"] => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
