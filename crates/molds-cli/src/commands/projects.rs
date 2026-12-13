use crate::app::{ensure_trailing_lf, render_result};
use crate::args::ProjectsCommand;
use crate::cli_error::CliError;
use molds_contract::results::ProjectCreateResult;
use molds_store::Store;

pub fn run(store: &mut Store, command: ProjectsCommand, json: bool) -> Result<String, CliError> {
    match command {
        ProjectsCommand::Create(args) => {
            let registration = store.project_register(args.project.as_str())?;
            let result = ProjectCreateResult {
                project: args.project.to_string(),
                profile: registration.profile,
                registered: registration.registered,
            };
            let status = if result.registered {
                "registered"
            } else {
                "already registered"
            };
            render_result(json, &result, format!("{}\t{status}\n", result.project))
        }
        ProjectsCommand::Archive(ref args) | ProjectsCommand::Unarchive(ref args) => {
            let archived = matches!(command, ProjectsCommand::Archive(_));
            let result = store.project_archive_set(
                args.project.as_str(),
                archived,
                args.idempotency.idempotency_key.as_ref(),
            )?;
            let status = match (result.archived, result.changed) {
                (true, true) => "archived",
                (true, false) => "already archived",
                (false, true) => "unarchived",
                (false, false) => "not archived",
            };
            render_result(json, &result, format!("{}\t{status}\n", result.project))
        }
        ProjectsCommand::List(args) => {
            let result = store.projects_list(args.archived)?;
            let human = ensure_trailing_lf(result.join("\n"));
            render_result(json, &result, human)
        }
    }
}
