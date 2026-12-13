use crate::args::UnsetArgs;
use crate::cli_error::CliError;
use crate::commands::write_result;
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: UnsetArgs,
    json: bool,
) -> Result<String, CliError> {
    config.assert_mold_project(args.id.project(), explicit_project)?;
    let result = store.fields_unset(
        &args.id,
        args.keys.into_iter().collect(),
        args.write.base_revision,
        args.write.rebase,
        args.write.idempotency.idempotency_key.as_ref(),
        args.write.assertion.lease.as_deref(),
    )?;
    write_result::render(json, &result)
}
