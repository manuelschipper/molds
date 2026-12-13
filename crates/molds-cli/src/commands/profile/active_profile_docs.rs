use crate::app::connect_store;
use crate::cli_error::CliError;
use crate::commands::profile::active_profile::active_installed_profile;
use crate::config::{Authority, ConfigPaths, RuntimeConfig};
use crate::profile_package::InstalledProfile;
use molds_contract::results::TopicSummaryResult;
use molds_store::ReadSurface;
use std::fs;

/// The most an active profile documentation topic may print: 8 KiB.
const PROFILE_DOC_TOPIC_MAX_BYTES: usize = 8 * 1024;

/// Every active profile topic carries this summary in the `molds docs` index.
const PROFILE_TOPIC_SUMMARY: &str = "Active profile documentation topic.";

/// The contents of the active profile's documentation topic `topic`, or
/// `None` when the selected project's profile declares no such topic.
pub fn active_profile_doc(
    paths: &ConfigPaths,
    explicit_project: Option<&str>,
    topic: &str,
) -> Result<Option<String>, CliError> {
    let Some((installed, path)) = active_profile_doc_entry(paths, explicit_project, topic)? else {
        return Ok(None);
    };
    let bytes = fs::read(installed.root.join(path))?;
    if bytes.len() > PROFILE_DOC_TOPIC_MAX_BYTES {
        return Err(CliError::invalid(format!(
            "profile documentation topic {topic:?} exceeds {} KiB",
            PROFILE_DOC_TOPIC_MAX_BYTES / 1024
        )));
    }
    let contents = String::from_utf8(bytes).map_err(|error| {
        CliError::invalid(format!(
            "profile documentation topic {topic:?} is not UTF-8: {error}"
        ))
    })?;
    Ok(Some(contents))
}

/// The topics the selected project's active profile declares, for the bare
/// `molds docs` index.
pub fn active_profile_doc_topics(
    paths: &ConfigPaths,
    explicit_project: Option<&str>,
) -> Result<Vec<TopicSummaryResult>, CliError> {
    let Some(installed) = active_installed_profile_for_docs(paths, explicit_project)? else {
        return Ok(Vec::new());
    };
    Ok(installed
        .profile()
        .docs
        .keys()
        .map(|name| TopicSummaryResult {
            name: name.clone(),
            summary: PROFILE_TOPIC_SUMMARY.to_string(),
        })
        .collect())
}

fn active_profile_doc_entry(
    paths: &ConfigPaths,
    explicit_project: Option<&str>,
    topic: &str,
) -> Result<Option<(InstalledProfile, String)>, CliError> {
    let Some(installed) = active_installed_profile_for_docs(paths, explicit_project)? else {
        return Ok(None);
    };
    let path = installed.profile().docs.get(topic).cloned();
    Ok(path.map(|path| (installed, path)))
}

/// `molds docs` works without configuration or a selected project: either
/// absence means there is no active profile to read topics from.
fn active_installed_profile_for_docs(
    paths: &ConfigPaths,
    explicit_project: Option<&str>,
) -> Result<Option<InstalledProfile>, CliError> {
    let Ok(config) = RuntimeConfig::load(paths.clone()) else {
        return Ok(None);
    };
    let Ok(Some((project, _))) = config.selected_project_with_source(explicit_project) else {
        return Ok(None);
    };
    let active = || -> Result<_, CliError> {
        let (mut store, _) = connect_store(&config, Authority::ReadOnly)?;
        Ok(store.project_profile(&project, ReadSurface::ApiV1)?)
    };
    let active =
        active().map_err(|error| error.naming_database_url_source(config.database_url_source()))?;
    active_installed_profile(paths, &active)
}
