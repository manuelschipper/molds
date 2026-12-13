use crate::args::DeleteArgs;
use crate::cli_error::CliError;
use crate::commands::write_result;
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: DeleteArgs,
    json: bool,
) -> Result<String, CliError> {
    config.assert_mold_project(args.id.project(), explicit_project)?;
    let result = store.mold_delete(
        &args.id,
        args.base_revision,
        args.idempotency.idempotency_key.as_ref(),
        args.assertion.lease.as_deref(),
    )?;
    write_result::render(json, &result)
}
