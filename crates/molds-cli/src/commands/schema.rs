use crate::app::render_result;
use crate::cli_error::CliError;
use crate::commands::profile::local_profile;
use crate::config::RuntimeConfig;
use molds_contract::schema::{SchemaOutput, contract_schema};
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    json: bool,
) -> Result<String, CliError> {
    let project = config.require_selected_project(explicit_project)?;
    let project_schema = store.project_vocabulary(&project, config.read_surface())?;
    let (profile_local, _) = local_profile(&config.paths, &project_schema.profile.pin);
    let output = SchemaOutput {
        contract: contract_schema(),
        project: project_schema,
        profile_local,
    };
    let human = format!("{}\n", serde_json::to_string_pretty(&output)?);
    render_result(json, &output, human)
}
