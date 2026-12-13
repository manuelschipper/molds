use crate::app::connect_store;
use crate::cli_error::CliError;
use crate::config::{Authority, ConfigPaths, ManagedRole, RuntimeConfig};
use crate::profile_package::{InstalledProfile, PackageError, ProfilePackages};
use molds_contract::installation_id::InstallationId;
use molds_contract::profiles::{ProfileHookBudgets, ProfilePin, default_profile_pin};
use molds_contract::results::{ProfileLocalState, ProjectProfile};
use molds_store::error::StoreError;
use molds_store::{ProfileRuntime, ReadSurface};
use std::sync::{Arc, Mutex};

/// Keeps the package a resolved runtime runs from locked until the command
/// that wrote under it, post-write hooks included, has finished.
pub type ProfileGuard = Arc<Mutex<Option<InstalledProfile>>>;

/// How a write obtains the runtime of its project's active profile. The store
/// calls this with the profile it read as the write opened, and only for a
/// custom profile, so a write to a project on the built-in profile needs no
/// transaction just to learn the pin. No transaction is open during the call.
pub fn profile_runtime_resolver(
    config: &RuntimeConfig,
    installation_id: &InstallationId,
) -> (
    impl FnMut(ProjectProfile) -> Result<ProfileRuntime, StoreError> + Send + 'static,
    ProfileGuard,
) {
    let guard = ProfileGuard::default();
    let held = guard.clone();
    let profiles_dir = config.paths.profiles_dir.clone();
    let read_only_url = config.child_role_url(ManagedRole::ReadOnly).to_string();
    let app_url = config.child_role_url(ManagedRole::App).to_string();
    let installation_id = installation_id.to_string();
    let resolver = move |active: ProjectProfile| {
        if active.pin == default_profile_pin() {
            if active.config != serde_json::json!({})
                || active.hook_budgets != ProfileHookBudgets::default()
            {
                return Err(StoreError::ProfileRuntimeUnavailable(
                    "the built-in default profile has invalid stored configuration".to_string(),
                ));
            }
            return Ok(ProfileRuntime::default());
        }
        let packages = ProfilePackages::new(profiles_dir.clone());
        let installed = packages
            .inspect_pin(&active.pin)
            .map_err(|error| StoreError::ProfileRuntimeUnavailable(error.to_string()))?;
        let runtime = ProfileRuntime::from_package(
            &installed.root,
            &installed.profiles_dir,
            active.pin,
            active.config,
            active.hook_budgets,
            &read_only_url,
            &app_url,
            &installation_id,
        )
        .map_err(|error| StoreError::ProfileRuntimeUnavailable(error.to_string()))?;
        *held.lock().expect("profile guard lock") = Some(installed);
        Ok(runtime)
    };
    (resolver, guard)
}

/// The active profile's declaration of the profile command `verb`, with the
/// installed package it runs from. A database with no usable schema has no
/// profile commands rather than an error.
pub fn active_command(
    config: &RuntimeConfig,
    project: &str,
    verb: &str,
) -> Result<Option<(InstalledProfile, Vec<String>)>, CliError> {
    let (mut store, _) = connect_store(config, Authority::ReadOnly)?;
    let active = match store.project_profile(project, ReadSurface::ApiV1) {
        Ok(active) => active,
        Err(
            molds_store::error::StoreError::SchemaMissing
            | molds_store::error::StoreError::SchemaIncompatible { .. }
            | molds_store::error::StoreError::SchemaUpgradeRequired { .. },
        ) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let Some(installed) = active_installed_profile(&config.paths, &active)? else {
        return Ok(None);
    };
    let command = installed.profile().commands.get(verb).cloned();
    Ok(command.map(|command| (installed, command)))
}

/// The project's active custom profile as installed locally, or `None` on the
/// built-in default profile. Fails `profile_unavailable` when the pinned
/// package is not installed or was modified.
pub(crate) fn active_installed_profile(
    paths: &ConfigPaths,
    active: &ProjectProfile,
) -> Result<Option<InstalledProfile>, CliError> {
    if active.pin == default_profile_pin() {
        return Ok(None);
    }
    ProfilePackages::new(paths.profiles_dir.clone())
        .inspect_pin(&active.pin)
        .map(Some)
        .map_err(|error| CliError::profile_unavailable(error.to_string()))
}

pub(crate) fn local_profile(
    paths: &ConfigPaths,
    pin: &ProfilePin,
) -> (ProfileLocalState, Option<InstalledProfile>) {
    if pin == &default_profile_pin() {
        return (ProfileLocalState::BuiltIn, None);
    }
    let packages = ProfilePackages::new(paths.profiles_dir.clone());
    match packages.inspect_pin(pin) {
        Ok(installed) => (ProfileLocalState::Ready, Some(installed)),
        Err(PackageError::NotInstalled(_) | PackageError::TreeMissing(_)) => {
            (ProfileLocalState::Missing, None)
        }
        Err(_) => (ProfileLocalState::Modified, None),
    }
}
