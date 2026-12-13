//! External command dispatch: an unknown verb runs the active profile's
//! profile command, else the extension command `molds-<verb>` on PATH, in a
//! child environment that holds only the credentials that child may use.

use crate::app::Execution;
use crate::cli_error::CliError;
use crate::commands::profile;
use crate::config::{Authority, ConfigError, ManagedRole, RuntimeConfig};
use molds_contract::exit::Exit;
use molds_contract::name;
use signal_hook::{
    consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM},
    iterator::Signals,
};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

pub fn run(
    mut args: Vec<OsString>,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    json: bool,
) -> Result<Execution, CliError> {
    if config.is_hook_runtime() {
        return Err(CliError::invalid(
            "hooks and auditors cannot run external commands",
        ));
    }
    let installation_id = config.resolve_installation_id()?;
    let verb = args
        .first()
        .and_then(|value| value.to_str())
        .ok_or_else(|| CliError::invalid("extension command name is not valid UTF-8"))?
        .to_string();
    args.remove(0);
    if json {
        forward_json_flag(&mut args);
    }
    let executable_name = format!("{}{verb}", name::EXTENSION_COMMAND_PREFIX);
    let extension_command = find_extension_executable(&executable_name);
    let project = match config.require_selected_project(explicit_project) {
        Ok(project) => project,
        Err(ConfigError::MissingProject) if extension_command.is_none() => {
            return Err(unknown_command(&executable_name));
        }
        Err(error) => return Err(error.into()),
    };
    let profile_command = profile::active_command(config, &project, &verb)?;
    let status = if let Some((installed, declared)) = profile_command {
        config.assert_child_role(ManagedRole::App, installation_id.as_str())?;
        config.assert_child_role(ManagedRole::ReadOnly, installation_id.as_str())?;
        let path = installed.root.join(&declared[0]);
        let mut combined = declared[1..].iter().map(OsString::from).collect::<Vec<_>>();
        combined.extend(args);
        let status = spawn_external_command(
            &path,
            &combined,
            config,
            &project,
            installation_id.as_str(),
            Some(&installed.profiles_dir),
        )?;
        drop(installed);
        status
    } else if let Some(path) = extension_command {
        config.assert_authority(Authority::Ext, installation_id.as_str())?;
        config.assert_child_role(ManagedRole::App, installation_id.as_str())?;
        spawn_external_command(
            &path,
            &args,
            config,
            &project,
            installation_id.as_str(),
            None,
        )?
    } else {
        return Err(unknown_command(&executable_name));
    };
    Ok(Execution {
        stdout: String::new(),
        stderr: String::new(),
        exit_code: child_exit_code(status),
    })
}

fn child_exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    use std::os::unix::process::ExitStatusExt;
    status
        .signal()
        .map_or(Exit::Environment.code(), |signal| 128 + signal)
}

fn unknown_command(executable_name: &str) -> CliError {
    let verb = executable_name
        .strip_prefix(name::EXTENSION_COMMAND_PREFIX)
        .unwrap_or(executable_name);
    CliError::invalid(format!(
        "unknown command {verb:?}: no built-in, profile command, or {executable_name:?} extension in an absolute PATH directory was found; \
         run `molds docs extending`"
    ))
}

/// Runs one external command in its child environment: the inherited
/// database URLs and child runtime markers are removed, then the child gets
/// only the URLs and the one marker its kind may use.
fn spawn_external_command(
    executable: &Path,
    args: &[OsString],
    config: &RuntimeConfig,
    project: &str,
    installation_id: &str,
    profiles_dir: Option<&Path>,
) -> std::io::Result<ExitStatus> {
    let mut command = Command::new(executable);
    for variable in name::CHILD_ENVIRONMENT_REMOVED {
        command.env_remove(variable);
    }
    command
        .env_remove(name::MOLDS_EXTENSION_STATE_DIR)
        .env_remove(name::MOLDS_HOST_PROFILES_DIR);
    let isolated_home = molds_store::isolated_home("molds-command-home-")?;
    let signals = Signals::new([SIGHUP, SIGINT, SIGQUIT, SIGTERM])?;
    command
        .args(args)
        .env(name::MOLDS_BIN, std::env::current_exe()?)
        .env(name::MOLDS_PROJECT, project)
        .env(name::MOLDS_INSTALLATION_ID, installation_id)
        .env("HOME", isolated_home.path())
        .env("XDG_CONFIG_HOME", isolated_home.path().join("config"))
        .stdin(Stdio::inherit());
    if profiles_dir.is_some() {
        command
            .env(
                name::MOLDS_DATABASE_URL,
                config.child_role_url(ManagedRole::App),
            )
            .env(
                name::MOLDS_RO_URL,
                config.child_role_url(ManagedRole::ReadOnly),
            )
            .env(
                name::MOLDS_HOST_PROFILES_DIR,
                std::env::var_os(name::MOLDS_HOST_PROFILES_DIR)
                    .unwrap_or_else(|| config.paths.profiles_dir.clone().into_os_string()),
            )
            .env(name::MOLDS_INTERNAL_PROFILE_COMMAND, "1");
    } else {
        command
            .env(
                name::MOLDS_DATABASE_URL,
                config.child_role_url(ManagedRole::App),
            )
            .env(name::MOLDS_EXT_URL, config.child_role_url(ManagedRole::Ext))
            .env(name::MOLDS_INTERNAL_EXTENSION, "1");
    }
    if profiles_dir.is_none() {
        command.env(
            name::MOLDS_EXTENSION_STATE_DIR,
            config.paths.config_dir.join("extensions"),
        );
    }
    command.env(
        name::MOLDS_PROFILES_DIR,
        profiles_dir.unwrap_or(&config.paths.profiles_dir),
    );
    let mut child = command.spawn()?;
    wait_forwarding_signals(&mut child, signals)
}

fn wait_forwarding_signals(child: &mut Child, mut signals: Signals) -> io::Result<ExitStatus> {
    let handle = signals.handle();
    let child_pid = child.id() as libc::pid_t;
    let forwarder = std::thread::spawn(move || {
        for signal in signals.forever() {
            // The child may exit between signal delivery and forwarding.
            unsafe {
                libc::kill(child_pid, signal);
            }
        }
    });
    let status = child.wait();
    handle.close();
    let _ = forwarder.join();
    status
}

fn executable_in(directory: &Path, executable_name: &str) -> Option<PathBuf> {
    let direct = directory.join(executable_name);
    if executable(&direct) {
        return Some(direct);
    }
    None
}

/// Find an extension on PATH. An extension is handed the app credential, so
/// empty and relative entries, which name whatever directory the caller
/// happens to stand in, are not searched.
fn find_extension_executable(executable_name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .filter(|directory| directory.is_absolute())
        .find_map(|directory| executable_in(&directory, executable_name))
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Forward a hoisted `--json` option before any `--` delimiter so everything
/// after `--` remains positional data for the child command.
fn forward_json_flag(args: &mut Vec<OsString>) {
    let delimiter = args.iter().position(|arg| arg == "--");
    let before_delimiter = delimiter.map_or(args.as_slice(), |index| &args[..index]);
    if !before_delimiter.iter().any(|arg| arg == "--json") {
        match delimiter {
            Some(index) => args.insert(index, OsString::from("--json")),
            None => args.push(OsString::from("--json")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vec_os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn forward_json_flag_stays_before_delimiter() {
        let mut args = vec_os(&["sub"]);
        forward_json_flag(&mut args);
        assert_eq!(args, vec_os(&["sub", "--json"]));

        let mut args = vec_os(&["--", "foo"]);
        forward_json_flag(&mut args);
        assert_eq!(args, vec_os(&["--json", "--", "foo"]));

        let mut args = vec_os(&["sub", "--", "--json"]);
        forward_json_flag(&mut args);
        assert_eq!(args, vec_os(&["sub", "--json", "--", "--json"]));

        let mut args = vec_os(&["--json", "--", "foo"]);
        forward_json_flag(&mut args);
        assert_eq!(args, vec_os(&["--json", "--", "foo"]));
    }
}
