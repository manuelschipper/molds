//! Profile command composition and dispatch.

mod activation;
mod active_profile;
mod active_profile_docs;
mod local;

pub(crate) use active_profile::local_profile;
pub use active_profile::{active_command, profile_runtime_resolver};
pub use active_profile_docs::{active_profile_doc, active_profile_doc_topics};

use self::activation::{activate, audit, hook_summaries};
use self::local::{inspect, install, remove};
use crate::app::{Execution, connect_store, render_result};
use crate::args::ProfileCommand;
use crate::cli_error::CliError;
use crate::config::{Authority, ConfigPaths, RuntimeConfig};
use crate::profile_package::ProfilePackages;
use molds_contract::exit::Exit;
use molds_contract::results::ProfileShowResult;
use molds_store::ReadSurface;

pub fn run_local(
    command: ProfileCommand,
    paths: &ConfigPaths,
    json: bool,
) -> Result<Execution, CliError> {
    let packages = ProfilePackages::new(paths.profiles_dir.clone());
    let stdout = match command {
        ProfileCommand::Install(args) => install(&packages, args, json)?,
        ProfileCommand::Inspect(args) => inspect(&packages, args, json)?,
        ProfileCommand::Remove(args) => remove(&packages, paths, args, json)?,
        _ => unreachable!("project-scoped profile command reached local dispatch"),
    };
    Ok(Execution {
        stdout,
        stderr: String::new(),
        exit_code: Exit::Ok.code(),
    })
}

pub fn run_project(
    command: ProfileCommand,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    json: bool,
) -> Result<Execution, CliError> {
    let project = config.require_selected_project(explicit_project)?;
    let stdout = match command {
        ProfileCommand::Show => show(config, &project, json)?,
        ProfileCommand::Audit(args) => audit(config, &project, args, json)?,
        ProfileCommand::Activate(args) => activate(config, &project, args, json)?,
        _ => unreachable!("local profile command reached project dispatch"),
    };
    Ok(Execution {
        stdout,
        stderr: String::new(),
        exit_code: Exit::Ok.code(),
    })
}

fn show(config: &RuntimeConfig, project: &str, json: bool) -> Result<String, CliError> {
    let (mut store, _) = connect_store(config, Authority::ReadOnly)?;
    let schema = store.project_vocabulary(project, ReadSurface::ApiV1)?;
    let (profile_local, installed) = local_profile(&config.paths, &schema.profile.pin);
    let hooks = installed.map_or_else(Vec::new, |installed| {
        hook_summaries(installed.profile(), &schema.profile.hook_budgets)
    });
    let result = ProfileShowResult {
        project: project.to_string(),
        active: schema.profile,
        types: schema.types,
        hooks,
        profile_local,
    };
    let human = format!(
        "{}@{}\nwrite ready: {}\n",
        result.active.pin.name,
        result.active.pin.version,
        result.profile_local.write_ready()
    );
    render_result(json, &result, human)
}
