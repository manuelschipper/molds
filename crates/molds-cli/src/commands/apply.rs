use crate::app::render_result;
use crate::args::ApplyArgs;
use crate::cli_error::CliError;
use crate::commands::input;
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: ApplyArgs,
    json: bool,
) -> Result<String, CliError> {
    config.assert_mold_project(args.id.project(), explicit_project)?;
    let materialized = input::read_input_text(
        args.stdin,
        args.file.as_deref(),
        input::APPLY_INPUT_MAX_BYTES,
        "document",
    )?;
    let result = store.document_apply(
        &args.id,
        &materialized,
        args.idempotency.idempotency_key.as_ref(),
        args.assertion.lease.as_deref(),
    )?;
    // The rendered line is a write's, plus what the document left out and so
    // deleted.
    let mut removed = Vec::new();
    if !result.removed.fields.is_empty() {
        removed.push(format!("fields [{}]", result.removed.fields.join(", ")));
    }
    if !result.removed.sections.is_empty() {
        removed.push(format!("sections [{}]", result.removed.sections.join(", ")));
    }
    render_result(
        json,
        &result,
        format!(
            "{}\t{}\t{}{}{}\n",
            result.id,
            result.revision,
            if result.changed {
                "changed"
            } else {
                "unchanged"
            },
            if result.reused { "\treused" } else { "" },
            if removed.is_empty() {
                String::new()
            } else {
                format!("\tremoved {}", removed.join(", "))
            }
        ),
    )
}
