use crate::args::StateArgs;
use crate::cli_error::CliError;
use crate::commands::write_result;
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: StateArgs,
    json: bool,
) -> Result<String, CliError> {
    config.assert_mold_project(args.id.project(), explicit_project)?;
    let result = store.state_move(
        &args.id,
        &args.state,
        args.write.base_revision,
        args.write.rebase,
        args.write.idempotency.idempotency_key.as_ref(),
        args.write.assertion.lease.as_deref(),
    )?;
    write_result::render(json, &result)
}
