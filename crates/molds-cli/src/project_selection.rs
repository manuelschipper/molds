//! Project selection: which project a command addresses, and the
//! `.molds-project` directory binding that selects one for a directory tree.

use crate::config::{ConfigError, ConfigPaths};
use molds_contract::name;
use molds_contract::project_name::ProjectName;
use molds_contract::results::ProjectSource;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};

/// A directory binding holds one project name (at most 16 bytes) and one LF.
const BINDING_MAX_BYTES: usize = 17;

/// Project selection: `--project`, then `MOLDS_PROJECT`, then the nearest
/// `.molds-project` directory binding. `validate` is false only for `status`,
/// which reports an invalid name as an issue instead of failing.
pub(crate) fn select_project(
    paths: &ConfigPaths,
    environment: &BTreeMap<String, String>,
    explicit_project: Option<&str>,
    validate: bool,
) -> Result<Option<(String, ProjectSource)>, ConfigError> {
    if let Some(project) = explicit_project {
        if project.is_empty() {
            return Err(ConfigError::EmptyProject);
        }
        if validate {
            validate_selected_project(project)?;
        }
        return Ok(Some((project.to_string(), ProjectSource::Explicit)));
    }
    if let Some(project) = environment
        .get(name::MOLDS_PROJECT)
        .filter(|project| !project.is_empty())
    {
        if validate {
            validate_selected_project(project)?;
        }
        return Ok(Some((project.clone(), ProjectSource::Environment)));
    }
    if let Some(project) = paths.binding_project()? {
        return Ok(Some((project, ProjectSource::Directory)));
    }
    Ok(None)
}

fn validate_selected_project(project: &str) -> Result<(), ConfigError> {
    ProjectName::parse(project)
        .map(|_| ())
        .map_err(|_| ConfigError::InvalidProject)
}

pub(crate) fn read_binding_file(path: &Path) -> Result<String, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path).map_err(|error| error.to_string())?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err("must be a regular, non-symlink file".to_string());
    }
    let mut bytes = Vec::with_capacity(BINDING_MAX_BYTES + 1);
    file.take((BINDING_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > BINDING_MAX_BYTES {
        return Err("must contain exactly <project> followed by LF".to_string());
    }
    let value = bytes
        .strip_suffix(b"\n")
        .ok_or_else(|| "must end with exactly one LF byte".to_string())?;
    let project = std::str::from_utf8(value).map_err(|_| "must be UTF-8".to_string())?;
    ProjectName::parse(project)
        .map_err(|_| "project must match [a-z][a-z0-9]{0,15}".to_string())?;
    Ok(project.to_string())
}

impl ConfigPaths {
    /// The project named by the directory binding, if a binding was found.
    pub(crate) fn binding_project(&self) -> Result<Option<String>, ConfigError> {
        let Some(path) = &self.binding_file else {
            return Ok(None);
        };
        if let Some(message) = &self.binding_discovery_error {
            return Err(binding_invalid(path, message));
        }
        read_binding_file(path)
            .map(Some)
            .map_err(|message| binding_invalid(path, &message))
    }
}

/// The nearest `.molds-project` at or above `cwd`, and why it could not be
/// examined if that failed. A candidate of any file type shadows its parents.
pub(crate) fn find_binding(cwd: &Path) -> (Option<PathBuf>, Option<String>) {
    for directory in cwd.ancestors() {
        let path = directory.join(name::PROJECT_BINDING_FILE);
        match fs::symlink_metadata(&path) {
            Ok(_) => return (Some(path), None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return (Some(path), Some(error.to_string())),
        }
    }
    (None, None)
}

fn binding_invalid(path: &Path, message: &str) -> ConfigError {
    ConfigError::BindingInvalid {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_fixtures::{paths, runtime_environment};
    use crate::config::{Authority, RuntimeConfig};

    #[test]
    fn selects_project_in_the_frozen_order() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        fs::create_dir_all(paths.binding_file.as_ref().unwrap().parent().unwrap()).unwrap();
        fs::write(paths.binding_file.as_ref().unwrap(), "directory\n").unwrap();
        let app_url = "postgres://app:secret@example.invalid/molds";
        let mut environment = runtime_environment(app_url);
        environment.insert(name::MOLDS_PROJECT.to_string(), "environment".to_string());
        let config = RuntimeConfig::load_with_environment(paths.clone(), environment).unwrap();
        assert_eq!(
            config.require_selected_project(Some("flag")).unwrap(),
            "flag"
        );
        assert_eq!(
            config.require_selected_project(None).unwrap(),
            "environment"
        );
        assert_eq!(config.connection_url(Authority::App), app_url);

        let mut environment = runtime_environment(app_url);
        environment.insert(name::MOLDS_PROJECT.to_string(), String::new());
        let config = RuntimeConfig::load_with_environment(paths, environment).unwrap();
        assert_eq!(
            config.selected_project_with_source(None).unwrap(),
            Some(("directory".to_string(), ProjectSource::Directory))
        );
    }

    #[test]
    fn binding_is_opened_only_during_selection() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        fs::create_dir_all(paths.binding_file.as_ref().unwrap().parent().unwrap()).unwrap();
        fs::write(paths.binding_file.as_ref().unwrap(), "malformed").unwrap();
        let config = RuntimeConfig::load_with_environment(
            paths,
            runtime_environment("postgres://app:secret@example.invalid/molds"),
        )
        .unwrap();
        assert_eq!(
            config.require_selected_project(Some("explicit")).unwrap(),
            "explicit"
        );
        assert!(matches!(
            config.selected_project_with_source(None),
            Err(ConfigError::BindingInvalid { .. })
        ));
    }

    #[test]
    fn nearest_binding_candidate_shadows_parent() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("parent");
        let child = parent.join("child");
        fs::create_dir_all(&child).unwrap();
        fs::write(parent.join(".molds-project"), "parent\n").unwrap();
        fs::create_dir(child.join(".molds-project")).unwrap();

        assert_eq!(
            find_binding(&child),
            (Some(child.join(".molds-project")), None)
        );
    }

    #[test]
    fn binding_requires_exact_valid_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        fs::create_dir_all(paths.binding_file.as_ref().unwrap().parent().unwrap()).unwrap();
        let path = paths.binding_file.as_ref().unwrap();
        for invalid in [
            b"".as_slice(),
            b"work",
            b"work\r\n",
            b" work\n",
            b"work \n",
            b"work\nother\n",
            b"\xef\xbb\xbfwork\n",
            b"WORK\n",
            b"\xff\n",
            b"abcdefghijklmnopq\n",
        ] {
            fs::write(path, invalid).unwrap();
            assert!(matches!(
                paths.binding_project(),
                Err(ConfigError::BindingInvalid { .. })
            ));
        }
        fs::write(path, b"work\n").unwrap();
        assert_eq!(paths.binding_project().unwrap().as_deref(), Some("work"));
    }

    #[test]
    fn every_selected_project_source_is_validated() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        let mut environment = runtime_environment("postgres://app:secret@example.invalid/molds");
        environment.insert(name::MOLDS_PROJECT.to_string(), "NOT_VALID".to_string());
        let config = RuntimeConfig::load_with_environment(paths.clone(), environment).unwrap();
        assert!(matches!(
            config.selected_project_with_source(Some("NOT_VALID")),
            Err(ConfigError::InvalidProject)
        ));
        assert!(matches!(
            config.selected_project_with_source(None),
            Err(ConfigError::InvalidProject)
        ));

        let mut paths_without_binding = paths;
        paths_without_binding.binding_file = None;
        let config = RuntimeConfig::load_with_environment(
            paths_without_binding,
            runtime_environment("postgres://app:secret@example.invalid/molds"),
        )
        .unwrap();
        assert_eq!(config.selected_project_with_source(None).unwrap(), None);
    }

    #[test]
    fn binding_errors_do_not_echo_file_contents() {
        let temp = tempfile::tempdir().unwrap();
        let paths = paths(&temp);
        fs::create_dir_all(paths.binding_file.as_ref().unwrap().parent().unwrap()).unwrap();
        let secret = "do-not-log=secret-value";
        fs::write(paths.binding_file.as_ref().unwrap(), format!("{secret}\n")).unwrap();
        let error = paths.binding_project().unwrap_err().to_string();
        assert!(!error.contains(secret));
    }
}
