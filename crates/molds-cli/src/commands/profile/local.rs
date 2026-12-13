use crate::app::{connect_store, render_result};
use crate::args::{ProfileInstallArgs, ProfileRemoveArgs, ProfileSelectorArgs};
use crate::cli_error::CliError;
use crate::config::{Authority, ConfigPaths, RuntimeConfig};
use crate::profile_package::{PackageError, ProfilePackages};
use molds_contract::results::{ProfileInstallResult, ProfileRemoveResult};

pub(super) fn install(
    packages: &ProfilePackages,
    args: ProfileInstallArgs,
    json: bool,
) -> Result<String, CliError> {
    let outcome = packages.install(&args.source, args.git_ref.as_ref())?;
    let result = ProfileInstallResult {
        pin: outcome.receipt.pin(),
        source: outcome.receipt.source,
        installed: outcome.installed,
    };
    let action = if result.installed {
        "installed"
    } else {
        "already installed"
    };
    render_result(
        json,
        &result,
        format!("{}@{} {action}\n", result.pin.name, result.pin.version),
    )
}

pub(super) fn inspect(
    packages: &ProfilePackages,
    args: ProfileSelectorArgs,
    json: bool,
) -> Result<String, CliError> {
    let installed = packages.inspect(&args.selector)?;
    let result = ProfileInstallResult {
        pin: installed.receipt.pin(),
        source: installed.receipt.source.clone(),
        installed: true,
    };
    render_result(
        json,
        &result,
        format!(
            "{}@{} {}\n",
            result.pin.name, result.pin.version, result.pin.digest
        ),
    )
}

pub(super) fn remove(
    packages: &ProfilePackages,
    paths: &ConfigPaths,
    args: ProfileRemoveArgs,
    json: bool,
) -> Result<String, CliError> {
    let force = args.force;
    let outcome = if force {
        packages.remove(&args.selector, true, |_| Ok(false))?
    } else {
        // The cause keeps its own exit: an unreachable database is the
        // environment failing, not a request to correct.
        let unproven = |cause: CliError| {
            cause.with_message(format!(
                "cannot prove that profile {} is unused: {}; retry with --force only if removal is intentional",
                args.selector,
                cause.diagnostic_message()
            ))
        };
        let config = RuntimeConfig::load(paths.clone()).map_err(|error| unproven(error.into()))?;
        let (mut store, _) = connect_store(&config, Authority::ReadOnly).map_err(|error| {
            unproven(error.naming_database_url_source(config.database_url_source()))
        })?;
        packages.remove(&args.selector, false, |pin| {
            store.profile_in_use(pin).map_err(|error| {
                PackageError::Store(
                    CliError::from(error)
                        .naming_database_url_source(config.database_url_source())
                        .diagnostic_message()
                        .to_string(),
                )
            })
        })?
    };
    let result = ProfileRemoveResult {
        pin: outcome.receipt.pin(),
        removed: outcome.removed,
        forced: force,
    };
    render_result(
        json,
        &result,
        format!(
            "{}@{} {}\n",
            result.pin.name,
            result.pin.version,
            if result.removed { "removed" } else { "absent" }
        ),
    )
}
