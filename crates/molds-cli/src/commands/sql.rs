use crate::app::{Execution, ensure_trailing_lf, render_result};
use crate::args::SqlArgs;
use crate::cli_error::CliError;
use crate::config::{Authority, RuntimeConfig};
use molds_contract::exit::Exit;
use molds_store::{SqlLimits, sql_query};

pub fn run(config: &RuntimeConfig, args: &SqlArgs, json: bool) -> Result<Execution, CliError> {
    let installation_id = config.resolve_installation_id()?;
    let mut client = config.operation_connection(Authority::ReadOnly)?;
    config.assert_connected_authority(
        &mut client,
        Authority::ReadOnly,
        installation_id.as_str(),
    )?;
    let limits = SqlLimits {
        row_cap: args.limit.as_usize(),
        ..SqlLimits::default()
    };
    let result = sql_query(&mut client, &args.query, &args.params, limits)?;
    let human = result
        .rows
        .iter()
        .map(|row| row.get())
        .collect::<Vec<_>>()
        .join("\n");
    let mut stderr = String::new();
    if result.truncation.is_some() && !json {
        stderr.push_str("truncated; add a LIMIT to the query or raise --limit\n");
    }
    let stdout = render_result(json, &result, ensure_trailing_lf(human))?;
    Ok(Execution {
        stdout,
        stderr,
        exit_code: Exit::Ok.code(),
    })
}
