use crate::app::{Execution, render_result};
use crate::args::{LocalBackupsCommand, LocalCommand};
use crate::cli_error::CliError;
use crate::config::ConfigPaths;
use crate::local_postgres::LocalPostgres;
use molds_contract::exit::Exit;
use molds_contract::results::{
    LocalBackupResult, LocalBackupsListResult, LocalBackupsPruneResult, LocalStopResult,
    LocalUpgradeBackup,
};
use molds_contract::sha256::Sha256Digest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn run(command: &LocalCommand, paths: &ConfigPaths, json: bool) -> Result<Execution, CliError> {
    let local = LocalPostgres::new(&paths.config_dir);
    let stdout = match command {
        LocalCommand::Backup { file } => {
            if file.symlink_metadata().is_ok() {
                return Err(CliError::invalid(format!(
                    "{} already exists; choose a new backup file",
                    file.display()
                )));
            }
            let server_running = local.backup(file).map_err(|error| {
                let error = CliError::from(error);
                error.with_message(format!("backing up {} failed: {error}", file.display()))
            })?;
            let result = LocalBackupResult {
                archive: file.display().to_string(),
                server_running,
            };
            render_result(json, &result, format!("{}\n", file.display()))?
        }
        LocalCommand::Stop => {
            local.stop()?;
            render_result(
                json,
                &LocalStopResult { stopped: true },
                "stopped\n".to_string(),
            )?
        }
        LocalCommand::Backups(args) => match &args.command {
            LocalBackupsCommand::List => {
                let backups: Vec<_> = upgrade_backups(paths)?
                    .into_iter()
                    .map(|receipted| receipted.backup)
                    .collect();
                let human = backups
                    .iter()
                    .map(|backup| format!("{}\n", backup.path))
                    .collect();
                render_result(json, &LocalBackupsListResult { backups }, human)?
            }
            LocalBackupsCommand::Prune { keep, dry_run } => {
                let mut pruned = upgrade_backups(paths)?;
                let kept = pruned.split_off(pruned.len().saturating_sub(*keep));
                // Every file is checked before any is deleted, and a dry run
                // checks too, so it fails exactly when the real run would.
                for receipted in &pruned {
                    if file_sha256(Path::new(&receipted.backup.path))
                        .map_err(CliError::environment)?
                        != receipted.sha256
                    {
                        return Err(CliError::environment(format!(
                            "{} no longer matches the receipt local init wrote beside it, so \
                             molds did not write it; nothing was deleted; move it out of {}",
                            receipted.backup.path,
                            upgrade_backups_dir(paths).display()
                        )));
                    }
                }
                if !dry_run {
                    for receipted in &pruned {
                        fs::remove_file(&receipted.backup.path)
                            .and_then(|()| fs::remove_file(&receipted.receipt))
                            .map_err(|error| {
                                CliError::environment(format!(
                                    "deleting {} failed: {error}; the older backup files are \
                                     deleted and the newer ones kept",
                                    receipted.backup.path
                                ))
                            })?;
                    }
                }
                let verb = if *dry_run { "would delete" } else { "deleted" };
                let human = pruned
                    .iter()
                    .map(|receipted| format!("{verb} {}\n", receipted.backup.path))
                    .collect();
                let unreceipted = |list: Vec<ReceiptedBackup>| {
                    list.into_iter().map(|receipted| receipted.backup).collect()
                };
                let result = LocalBackupsPruneResult {
                    kept: unreceipted(kept),
                    pruned: unreceipted(pruned),
                    dry_run: *dry_run,
                };
                render_result(json, &result, human)?
            }
        },
    };
    Ok(Execution {
        stdout,
        stderr: String::new(),
        exit_code: Exit::Ok.code(),
    })
}

/// Where local `init` writes a backup file before upgrading the schema.
pub(crate) fn upgrade_backups_dir(paths: &ConfigPaths) -> PathBuf {
    paths.config_dir.join("backups")
}

/// What local `init` writes beside each backup file, as
/// `<archive stem>.receipt.json`, once the archive is published. It is how
/// `local backups` tells the files molds wrote from any other file, even one
/// with the same name: an operator's `molds local backup FILE` archive gets no
/// receipt.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpgradeBackupReceipt {
    created_at: String,
    source_digest: Sha256Digest,
    sha256: Sha256Digest,
    bytes: u64,
}

const RECEIPT_SUFFIX: &str = ".receipt.json";

/// Record that `init` wrote `archive`, a published backup of the database at
/// `source_digest` made at `created_at`.
pub(crate) fn write_upgrade_backup_receipt(
    archive: &Path,
    created_at: String,
    source_digest: Sha256Digest,
) -> io::Result<()> {
    let receipt = UpgradeBackupReceipt {
        created_at,
        source_digest,
        sha256: file_sha256(archive)?,
        bytes: archive.metadata()?.len(),
    };
    let directory = archive.parent().expect("backup archives have a directory");
    let stem = archive
        .file_stem()
        .and_then(|stem| stem.to_str())
        .expect("init names its backup archives");
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(&serde_json::to_vec(&receipt)?)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(directory.join(format!("{stem}{RECEIPT_SUFFIX}")))
        .map_err(|error| error.error)?;
    Ok(())
}

fn file_sha256(path: &Path) -> io::Result<Sha256Digest> {
    let mut hasher = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok(Sha256Digest::from_sha256_bytes(hasher.finalize().into()))
}

struct ReceiptedBackup {
    backup: LocalUpgradeBackup,
    receipt: PathBuf,
    sha256: Sha256Digest,
}

/// The backups in `upgrade_backups_dir` that have a receipt, oldest first.
/// Links are not followed, and an archive whose size differs from its
/// receipt's is left out like any other file.
fn upgrade_backups(paths: &ConfigPaths) -> Result<Vec<ReceiptedBackup>, CliError> {
    let directory = upgrade_backups_dir(paths);
    let reading_failed = |error: io::Error| {
        CliError::environment(format!("reading {} failed: {error}", directory.display()))
    };
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(reading_failed(error)),
    };
    let mut backups = Vec::new();
    for entry in entries {
        let entry = entry.map_err(reading_failed)?;
        let file_name = entry.file_name();
        let Some(stem) = file_name
            .to_str()
            .and_then(|name| name.strip_suffix(RECEIPT_SUFFIX))
        else {
            continue;
        };
        if !entry.metadata().map_err(reading_failed)?.is_file() {
            continue;
        }
        let Ok(receipt) = serde_json::from_slice::<UpgradeBackupReceipt>(
            &fs::read(entry.path()).map_err(reading_failed)?,
        ) else {
            continue;
        };
        let archive = directory.join(format!("{stem}.tar"));
        let Ok(metadata) = archive.symlink_metadata() else {
            continue;
        };
        if !metadata.is_file() || metadata.len() != receipt.bytes {
            continue;
        }
        backups.push(ReceiptedBackup {
            backup: LocalUpgradeBackup {
                path: archive.display().to_string(),
                created_at: receipt.created_at,
                source_digest: receipt.source_digest,
                bytes: receipt.bytes,
            },
            receipt: entry.path(),
            sha256: receipt.sha256,
        });
    }
    backups.sort_by(|left, right| {
        (&left.backup.created_at, &left.backup.path)
            .cmp(&(&right.backup.created_at, &right.backup.path))
    });
    Ok(backups)
}
