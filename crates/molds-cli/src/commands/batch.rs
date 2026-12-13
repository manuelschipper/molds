use crate::app::render_result;
use crate::args::BatchArgs;
use crate::cli_error::CliError;
use crate::commands::input;
use crate::config::RuntimeConfig;
use molds_contract::json_value::parse_json_value;
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{BatchOperation, MoldRef};
use molds_store::Store;
use molds_store::error::StoreError;
use serde_json::Value;
use serde_json::value::RawValue;

/// Reads and decodes the batch input before any database work.
pub(crate) fn prepare(args: &BatchArgs) -> Result<Vec<BatchOperation>, CliError> {
    let input = input::read_input_text(
        args.stdin,
        args.file.as_deref(),
        input::BATCH_INPUT_MAX_BYTES,
        "batch JSON",
    )?;
    let values: Vec<Box<RawValue>> = serde_json::from_str(&input)
        .map_err(|error| CliError::invalid(format!("invalid batch JSON: {error}")))?;
    // Decode each operation separately, from its own text, so a malformed
    // value or a number that cannot be stored exactly reports its zero-based
    // operation index like any other failing operation.
    let operations = values
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            let operation = serde_json::from_str::<Value>(raw.get())
                .ok()
                .and_then(|value| Some(value.get("op")?.as_str()?.to_string()))
                .unwrap_or_else(|| "unknown".to_string());
            let invalid = |error: &dyn std::fmt::Display| StoreError::BatchOperation {
                index,
                operation: operation.clone(),
                source: Box::new(StoreError::Invalid(error.to_string())),
            };
            let value = parse_json_value(raw.get()).map_err(|error| invalid(&error))?;
            serde_json::from_value::<BatchOperation>(value).map_err(|error| invalid(&error))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(operations)
}

/// The project a batch writes: that of the first mold id it names, so its
/// creates land there too, or the selected project when it names none. The
/// store refuses an id in any other project.
pub(crate) fn project(
    operations: &[BatchOperation],
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
) -> Result<String, CliError> {
    let Some(id) = operations.iter().find_map(first_mold_id) else {
        return Ok(config.require_selected_project(explicit_project)?);
    };
    config.assert_mold_project(id.project(), explicit_project)?;
    Ok(id.project().to_string())
}

fn first_mold_id(operation: &BatchOperation) -> Option<&MoldId> {
    let targets = match operation {
        BatchOperation::Create { .. } | BatchOperation::Emit { .. } => vec![],
        BatchOperation::State { id, .. }
        | BatchOperation::SectionSet { id, .. }
        | BatchOperation::SectionAppend { id, .. }
        | BatchOperation::SectionRemove { id, .. }
        | BatchOperation::FieldSet { id, .. }
        | BatchOperation::FieldUnset { id, .. }
        | BatchOperation::TitleSet { id, .. }
        | BatchOperation::Delete { id, .. } => vec![id],
        BatchOperation::EdgeAdd { from, to, .. } | BatchOperation::EdgeRemove { from, to, .. } => {
            vec![from, to]
        }
    };
    targets.into_iter().find_map(|target| match target {
        MoldRef::Id(id) => Some(id),
        MoldRef::Alias(_) => None,
    })
}

pub fn run(
    store: &mut Store,
    project: &str,
    operations: Vec<BatchOperation>,
    args: BatchArgs,
    json: bool,
) -> Result<String, CliError> {
    let result = store.batch_write(
        project,
        operations,
        args.rebase,
        args.idempotency.idempotency_key.as_ref(),
        args.assertion.lease.as_deref(),
    )?;
    // One write line per mold the batch wrote, in id order, like every other
    // write verb; the per-operation detail is in `--json`.
    let mut writes: Vec<_> = result.writes.iter().collect();
    writes.sort_by_key(|(id, _)| MoldId::parse(id).map(|id| id.seq()).ok());
    let human = writes
        .into_iter()
        .map(|(id, write)| {
            format!(
                "{id}\t{}\t{}{}\n",
                write.revision,
                if write.changed {
                    "changed"
                } else {
                    "unchanged"
                },
                if result.reused { "\treused" } else { "" }
            )
        })
        .collect();
    render_result(json, &result, human)
}
