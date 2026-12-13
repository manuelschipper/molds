use crate::args::EdgeCommand;
use crate::cli_error::CliError;
use crate::commands::write_result;
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    command: EdgeCommand,
    json: bool,
) -> Result<String, CliError> {
    let (add, args) = match command {
        EdgeCommand::Add(args) => (true, args),
        EdgeCommand::Remove(args) => (false, args),
    };
    config.assert_mold_project(args.from.project(), explicit_project)?;
    config.assert_mold_project(args.to.project(), explicit_project)?;
    let result = if add {
        store.edge_add(
            &args.from,
            &args.edge_type,
            &args.to,
            args.base_revision,
            args.idempotency.idempotency_key.as_ref(),
            args.assertion.lease.as_deref(),
        )?
    } else {
        store.edge_remove(
            &args.from,
            &args.edge_type,
            &args.to,
            args.base_revision,
            args.idempotency.idempotency_key.as_ref(),
            args.assertion.lease.as_deref(),
        )?
    };
    write_result::render(json, &result)
}
