use clap::error::ErrorKind;
use molds_cli::app::execute;
use molds_cli::args::{parse_from, requests_json};
use molds_contract::exit::Exit;
use molds_contract::results::{JsonError, WIRE_SCHEMA_VERSION};
use std::io::{self, IsTerminal, Write};

fn main() {
    molds_cli::sealed_environment::seal_environment();
    let cli = match parse_from(std::env::args_os()) {
        Ok(cli) => cli,
        Err(error) => exit_clap(error),
    };
    let json = cli.json;
    match execute(cli) {
        Ok(output) => {
            let stdout = if !json && io::stdout().is_terminal() {
                molds_cli::terminal::sanitize(&output.stdout)
            } else {
                output.stdout
            };
            let stderr = if !json && io::stderr().is_terminal() {
                molds_cli::terminal::sanitize(&output.stderr)
            } else {
                output.stderr
            };
            write(io::stdout(), &stdout);
            write(io::stderr(), &stderr);
            if output.exit_code != Exit::Ok.code() {
                std::process::exit(output.exit_code);
            }
        }
        Err(error) => {
            let rendered = error.render(json);
            let rendered = if !json && io::stderr().is_terminal() {
                molds_cli::terminal::sanitize(&rendered)
            } else {
                rendered
            };
            write(io::stderr(), &rendered);
            std::process::exit(error.exit.code());
        }
    }
}

fn exit_clap(error: clap::Error) -> ! {
    let informational = matches!(
        error.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    );
    let rendered = error.to_string();
    if informational {
        write(io::stdout(), &rendered);
        std::process::exit(Exit::Ok.code());
    }
    if requests_json(std::env::args_os()) {
        let envelope = JsonError::from_exit(
            WIRE_SCHEMA_VERSION,
            Exit::Invalid,
            rendered.trim().to_string(),
        )
        .expect("invalid errors have an envelope");
        let envelope = serde_json::to_string(&envelope).expect("error envelopes serialize");
        write(io::stderr(), &format!("{envelope}\n"));
    } else {
        let rendered = if io::stderr().is_terminal() {
            molds_cli::terminal::sanitize(&rendered)
        } else {
            rendered
        };
        write(io::stderr(), &rendered);
    }
    std::process::exit(Exit::Invalid.code());
}

fn write(mut target: impl Write, value: &str) {
    if let Err(error) = target.write_all(value.as_bytes())
        && error.kind() != io::ErrorKind::BrokenPipe
    {
        std::process::exit(Exit::Environment.code());
    }
}
