use super::{PackageError, Result};
use molds_contract::git_commit::GitCommit;
use molds_contract::git_ref::GitRef;
use molds_contract::profiles::ProfilePackageSource;
use std::fs;
use std::path::Path;
use std::process::Command;

pub(super) fn looks_like_git(source: &str) -> bool {
    source.contains("://")
        || source.ends_with(".git")
        || source
            .split_once(':')
            .is_some_and(|(host, _)| !host.contains('/'))
}

/// Whether `path` is a local Git working tree or bare repository.
pub(super) fn is_local_git_repository(path: &Path) -> bool {
    path.join(".git").exists()
        || (path.join("HEAD").is_file()
            && path.join("objects").is_dir()
            && path.join("refs").is_dir())
}

/// Refuse any profile source that could carry a credential or select a
/// transport molds does not expect, before it is echoed, acquired, or stored.
///
/// molds never accepts a secret in a source: Git and its transports re-encode
/// a secret in too many ways for molds to remove it from their output again.
/// Private repositories authenticate through a Git credential helper or an
/// SSH key, which molds never sees. A source that passes carries nothing
/// secret, so receipts and messages may show it as given.
pub(super) fn check_source(source: &str) -> Result<()> {
    let accepted = if source.contains("://") {
        url::Url::parse(source).is_ok_and(|url| {
            // Git splits a URL by its own rules, so the parser's reading is
            // only trusted for text it would write back unchanged. That one
            // comparison refuses extra slashes, uppercase schemes (which Git
            // hands to a remote helper), and re-encoded or padded text.
            url.as_str() == source
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                // Git decodes `%` before it splits the authority, and reads
                // a backslash the parser keeps as plain text.
                && !url.host_str().is_some_and(|host| host.contains('%'))
                && !source.contains('\\')
                && match url.scheme() {
                    // An SSH user is an account name, not a secret.
                    "ssh" => url.username().is_empty() || is_name(url.username()),
                    // Over HTTP a lone user is how an access token is passed.
                    "https" | "http" | "git" | "file" => url.username().is_empty(),
                    _ => false,
                }
        })
    } else if source.contains("::") {
        // `<helper>::<address>` runs a remote helper on the address.
        false
    } else {
        match source.split_once(':') {
            // Git reads a colon before the first slash as scp-style
            // `[user@]host:path`; anything else is a local path.
            Some((host, path)) if !host.contains('/') => {
                let host = host
                    .split_once('@')
                    .map_or(Some(host), |(user, host)| is_name(user).then_some(host));
                host.is_some_and(is_name) && !path.contains('@')
            }
            // Refuse a leading `-` on Git-looking local paths (e.g. `--tags.git`)
            // so Git subcommands cannot parse the source as an option.
            _ => !(looks_like_git(source) && source.starts_with('-')),
        }
    };
    if accepted {
        Ok(())
    } else {
        Err(PackageError::UnsafeSource)
    }
}

pub(super) fn acquire_git(
    source: &str,
    git_ref: &GitRef,
    destination: &Path,
) -> Result<ProfilePackageSource> {
    fs::create_dir(destination)?;
    git(destination, &["init"], source)?;
    git(
        destination,
        &["remote", "add", "--", "origin", source],
        source,
    )?;
    git(
        destination,
        &["fetch", "--depth=1", "origin", git_ref.as_str()],
        source,
    )?;
    git(destination, &["checkout", "--detach", "FETCH_HEAD"], source)?;
    let commit = GitCommit::parse(&git(destination, &["rev-parse", "HEAD"], source)?)
        .map_err(|error| PackageError::Store(error.to_string()))?;
    let git_dir = destination.join(".git");
    if git_dir.is_dir() {
        fs::remove_dir_all(git_dir)?;
    }
    ProfilePackageSource::git(source.to_string(), commit).map_err(PackageError::Invalid)
}

fn git(directory: &Path, arguments: &[&str], source: &str) -> Result<String> {
    let output = git_command(directory, arguments)?;
    if !output.status.success() {
        let mut stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if let Ok(url) = url::Url::parse(source)
            && let Some(host) = url.host_str()
        {
            stderr = stderr.replace(host, "<host>");
        }
        let mut end = stderr.len().min(8 * 1024);
        while !stderr.is_char_boundary(end) {
            end -= 1;
        }
        stderr.truncate(end);
        return Err(PackageError::Store(format!(
            "Git acquisition from {source:?} failed: {stderr}"
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_command(directory: &Path, arguments: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        // Configured credential helpers stay in effect: they are how a
        // private repository authenticates. Only prompting is disabled.
        .args(["-c", "core.askPass=true"])
        .args(arguments)
        .current_dir(directory)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|error| PackageError::Store(format!("could not run Git: {error}")))
}

fn is_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-".contains(character))
}
