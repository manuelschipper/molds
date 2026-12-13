use super::{MANIFEST_MAX_BYTES, PACKAGE_MANIFEST_FILE, PackageError, Result};
use clap::CommandFactory;
use molds_contract::profiles::{PackageManifest, validate_relative_path};
use std::fs;
use std::path::Path;

pub(super) fn read_manifest(root: &Path) -> Result<PackageManifest> {
    let path = root.join(PACKAGE_MANIFEST_FILE);
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(PackageError::Invalid(format!(
            "profile manifest {:?} must be a regular file",
            path.display()
        )));
    }
    if metadata.len() > MANIFEST_MAX_BYTES {
        return Err(PackageError::Invalid(
            "profile manifest exceeds 1 MiB".to_string(),
        ));
    }
    let bytes = fs::read(path)?;
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn validate_assets(root: &Path, manifest: &PackageManifest) -> Result<()> {
    let profile = manifest
        .profile
        .as_ref()
        .ok_or_else(|| PackageError::Invalid("package is not a profile".to_string()))?;
    let builtins = crate::args::Cli::command()
        .get_subcommands()
        .map(|command| command.get_name().to_string())
        .collect::<std::collections::BTreeSet<_>>();
    if let Some(name) = profile
        .commands
        .keys()
        .find(|name| builtins.contains(*name))
    {
        return Err(PackageError::Invalid(format!(
            "profile command {name:?} collides with a built-in"
        )));
    }
    // `molds docs` serves its own topics first, so a profile topic with one
    // of those names could never be read.
    let builtin_topics = crate::builtin_docs::builtin_topic_names();
    if let Some(topic) = profile
        .docs
        .keys()
        .find(|topic| builtin_topics.contains(&topic.as_str()))
    {
        return Err(PackageError::Invalid(format!(
            "profile documentation topic {topic:?} collides with a built-in"
        )));
    }
    if let Some(path) = &profile.config_schema {
        require_regular_asset(root, path)?;
    }
    if let Some(audit) = &profile.audit {
        require_program(root, &audit.command)?;
    }
    for hook in profile
        .hooks
        .pre_write
        .iter()
        .chain(&profile.hooks.post_write)
    {
        require_program(root, &hook.command)?;
    }
    for command in profile.commands.values() {
        require_program(root, command)?;
    }
    for path in profile.docs.values() {
        require_regular_asset(root, path)?;
    }
    Ok(())
}

pub(crate) fn validate_profile_config(
    root: &Path,
    profile: &molds_contract::profiles::ProfileManifest,
    config: &serde_json::Value,
) -> Result<()> {
    if !config.is_object() {
        return Err(PackageError::Invalid(
            "profile configuration must be an object".to_string(),
        ));
    }
    let Some(schema_path) = &profile.config_schema else {
        if config != &serde_json::json!({}) {
            return Err(PackageError::Invalid(
                "this profile accepts no configuration".to_string(),
            ));
        }
        return Ok(());
    };
    let bytes = fs::read(root.join(schema_path))?;
    let schema: serde_json::Value = serde_json::from_slice(&bytes)?;
    require_closed_objects(&schema)?;
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&schema)
        .map_err(|error| {
            PackageError::Invalid(format!("invalid profile config schema: {error}"))
        })?;
    if let Err(error) = validator.validate(config) {
        return Err(PackageError::Invalid(format!(
            "profile configuration is invalid: {error}"
        )));
    }
    Ok(())
}

fn require_closed_objects(schema: &serde_json::Value) -> Result<()> {
    match schema {
        serde_json::Value::Object(object) => {
            if object.get("type").and_then(serde_json::Value::as_str) == Some("object")
                && object.get("additionalProperties") != Some(&serde_json::Value::Bool(false))
            {
                return Err(PackageError::Invalid(
                    "profile config schema object definitions must set additionalProperties=false"
                        .to_string(),
                ));
            }
            for value in object.values() {
                require_closed_objects(value)?;
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                require_closed_objects(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn require_program(root: &Path, argv: &[String]) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let program = argv
        .first()
        .ok_or_else(|| PackageError::Invalid("profile command has no program".to_string()))?;
    require_regular_asset(root, program)?;
    if fs::metadata(root.join(program))?.permissions().mode() & 0o111 == 0 {
        return Err(PackageError::Invalid(format!(
            "profile program {program:?} is not executable"
        )));
    }
    Ok(())
}

fn require_regular_asset(root: &Path, relative: &str) -> Result<()> {
    validate_relative_path(relative).map_err(PackageError::Invalid)?;
    let path = root.join(relative);
    let metadata = fs::symlink_metadata(&path).map_err(|error| {
        PackageError::Invalid(format!(
            "profile asset {relative:?} is unavailable: {error}"
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PackageError::Invalid(format!(
            "profile asset {relative:?} must be a regular file"
        )));
    }
    Ok(())
}
