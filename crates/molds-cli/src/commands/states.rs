use crate::app::{ensure_trailing_lf, render_result};
use crate::args::{InitialMarker, StatesArgs, StatesCommand};
use crate::cli_error::CliError;
use crate::config::RuntimeConfig;
use molds_contract::results::{ChangeResult, RenameResult};
use molds_contract::type_name::TypeName;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: StatesArgs,
    json: bool,
) -> Result<String, CliError> {
    let project = config.require_selected_project(explicit_project)?;
    let mold_type = args.mold_type.as_ref().map(TypeName::as_str);
    match args.command {
        StatesCommand::List => {
            let result = store.states_read(&project, mold_type, config.read_surface())?;
            let mut lines = vec![
                format!("type\t{}", result.mold_type),
                format!("mode\t{}", result.transition_mode),
            ];
            lines.extend(result.states.iter().map(|state| {
                format!(
                    "state\t{}{}{}",
                    state.name,
                    if state.is_default { "\tdefault" } else { "" },
                    if state.is_initial { "\tinitial" } else { "" }
                )
            }));
            lines.extend(
                result
                    .transitions
                    .iter()
                    .map(|rule| format!("allow\t{}\t{}", rule.from, rule.to)),
            );
            render_result(json, &result, ensure_trailing_lf(lines.join("\n")))
        }
        StatesCommand::Add(args) => {
            let result = store.states_add(
                &project,
                mold_type,
                args.name.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            changed(json, result)
        }
        StatesCommand::Remove(args) => {
            let result = store.states_remove(
                &project,
                mold_type,
                args.name.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            changed(json, result)
        }
        StatesCommand::Allow(args) => {
            let result = store.states_allow(
                &project,
                mold_type,
                args.from.as_str(),
                args.to.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            changed(json, result)
        }
        StatesCommand::Deny(args) => {
            let result = store.states_deny(
                &project,
                mold_type,
                args.from.as_str(),
                args.to.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            changed(json, result)
        }
        StatesCommand::Default(args) => {
            let result = store.states_default(
                &project,
                mold_type,
                args.name.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            changed(json, result)
        }
        StatesCommand::Initial(args) => {
            let result = store.states_initial(
                &project,
                mold_type,
                args.name.as_str(),
                matches!(args.marker, InitialMarker::On),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            changed(json, result)
        }
        StatesCommand::Rename(args) => {
            let result = store.states_rename(
                &project,
                mold_type,
                args.from.as_str(),
                args.to.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            renamed(json, result)
        }
        StatesCommand::Mode(args) => {
            let result = store.states_mode(
                &project,
                mold_type,
                args.mode,
                args.idempotency.idempotency_key.as_ref(),
            )?;
            changed(json, result)
        }
    }
}

fn changed(json: bool, result: ChangeResult) -> Result<String, CliError> {
    render_result(json, &result, format!("{}\n", change_label(&result)))
}

/// Render a rename: its change label, then how many molds it moved.
pub(crate) fn renamed(json: bool, result: RenameResult) -> Result<String, CliError> {
    let label = change_label(&ChangeResult {
        changed: result.changed,
        reused: result.reused,
    });
    render_result(json, &result, format!("{label}\nmolds\t{}\n", result.molds))
}

pub(crate) fn change_label(result: &ChangeResult) -> &'static str {
    match (result.changed, result.reused) {
        (true, true) => "changed\treused",
        (true, false) => "changed",
        (false, true) => "unchanged\treused",
        (false, false) => "unchanged",
    }
}
