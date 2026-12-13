use crate::app::render_result;
use crate::args::CreateArgs;
use crate::cli_error::CliError;
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: CreateArgs,
    json: bool,
) -> Result<String, CliError> {
    let project = config.require_selected_project(explicit_project)?;
    let result = store.mold_create(
        &project,
        &args.title,
        args.mold_type.as_ref(),
        args.state.as_ref(),
        args.idempotency.idempotency_key.as_ref(),
    )?;
    let human = format!(
        "{}\t{}\tchanged{}\n",
        result.id,
        result.revision,
        if result.reused { "\treused" } else { "" }
    );
    render_result(json, &result, human)
}
