use crate::app::{ensure_trailing_lf, render_result};
use crate::args::{TypesCommand, TypesEdgesCommand};
use crate::cli_error::CliError;
use crate::commands::states::{change_label, renamed};
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    command: TypesCommand,
    json: bool,
) -> Result<String, CliError> {
    let project = config.require_selected_project(explicit_project)?;
    let result = match command {
        TypesCommand::List => {
            let result = store.types_read(&project, config.read_surface())?;
            // One line per type; `states list --type` prints its vocabulary.
            let lines = result
                .types
                .iter()
                .map(|mold_type| {
                    format!(
                        "type\t{}\t{}{}",
                        mold_type.name,
                        mold_type.transition_mode,
                        if mold_type.is_default {
                            "\tdefault"
                        } else {
                            ""
                        }
                    )
                })
                .collect::<Vec<_>>();
            return render_result(json, &result, ensure_trailing_lf(lines.join("\n")));
        }
        TypesCommand::Add(args) => store.types_add(
            &project,
            args.name.as_str(),
            args.idempotency.idempotency_key.as_ref(),
        )?,
        TypesCommand::Remove(args) => store.types_remove(
            &project,
            args.name.as_str(),
            args.idempotency.idempotency_key.as_ref(),
        )?,
        TypesCommand::Default(args) => store.types_default(
            &project,
            args.name.as_str(),
            args.idempotency.idempotency_key.as_ref(),
        )?,
        TypesCommand::Rename(args) => {
            let result = store.types_rename(
                &project,
                args.from.as_str(),
                args.to.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            return renamed(json, result);
        }
        TypesCommand::Edges(args) => match args.command {
            TypesEdgesCommand::List(args) => {
                let result =
                    store.types_edges_read(&project, args.name.as_str(), config.read_surface())?;
                let mut lines = vec![
                    format!("type\t{}", result.mold_type),
                    format!("mode\t{}", result.transition_mode),
                ];
                lines.extend(
                    result
                        .edge_rules
                        .iter()
                        .map(|rule| format!("allow\t{}\t{}", rule.edge_type, rule.target_type)),
                );
                return render_result(json, &result, ensure_trailing_lf(lines.join("\n")));
            }
            TypesEdgesCommand::Allow(args) => store.types_edges_allow(
                &project,
                args.name.as_str(),
                args.edge_type.as_str(),
                args.target_type.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?,
            TypesEdgesCommand::Deny(args) => store.types_edges_deny(
                &project,
                args.name.as_str(),
                args.edge_type.as_str(),
                args.target_type.as_str(),
                args.idempotency.idempotency_key.as_ref(),
            )?,
        },
    };
    render_result(json, &result, format!("{}\n", change_label(&result)))
}
