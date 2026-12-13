use crate::app::{Execution, ensure_trailing_lf, render_result};
use crate::args::ReadArgs;
use crate::cli_error::CliError;
use crate::commands::input;
use crate::config::{Authority, RuntimeConfig};
use molds_contract::exit::Exit;
use molds_contract::read::{READ_MAX_INPUT_BYTES, ReadRequest};
use molds_store::read_queries;

pub(crate) fn prepare(args: &ReadArgs) -> Result<ReadRequest, CliError> {
    let bytes = input::read_input_bytes(
        args.stdin,
        args.file.as_deref(),
        READ_MAX_INPUT_BYTES,
        "read input",
    )?;
    let request: ReadRequest = serde_json::from_slice(&bytes)
        .map_err(|error| CliError::invalid(format!("invalid read JSON: {error}")))?;
    request.validate().map_err(CliError::invalid)?;
    Ok(request)
}

pub(crate) fn run(
    config: &RuntimeConfig,
    request: &ReadRequest,
    json: bool,
) -> Result<Execution, CliError> {
    let installation_id = config.resolve_installation_id()?;
    let mut client = config.operation_connection(Authority::ReadOnly)?;
    config.assert_connected_authority(
        &mut client,
        Authority::ReadOnly,
        installation_id.as_str(),
    )?;
    let result = read_queries(&mut client, request)?;
    let human = result
        .results
        .iter()
        .map(|result| serde_json::to_string(result).expect("read result serializes"))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Execution {
        stdout: render_result(json, &result, ensure_trailing_lf(human))?,
        stderr: String::new(),
        exit_code: Exit::Ok.code(),
    })
}
