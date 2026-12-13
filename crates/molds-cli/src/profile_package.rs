//! Registryless profile package storage under `~/.molds/profiles`.

mod git;
mod storage;
mod validation;

#[cfg(test)]
mod tests;

use self::git::{acquire_git, check_source, is_local_git_repository, looks_like_git};
use self::storage::{
    copy_tree, ensure_private_dir, normalize_permissions, profile_package_digest, read_receipt,
    set_owner_only_file_path, sync_dir, validate_receipt, verify_tree, write_receipt,
};
pub(crate) use self::validation::validate_profile_config;
use self::validation::{read_manifest, validate_assets};
use fs2::FileExt;
use molds_contract::git_ref::GitRef;
use molds_contract::name::{self, PACKAGE_MANIFEST_FILE};
use molds_contract::profiles::{
    PackageManifest, ProfileManifest, ProfilePackageSource, ProfilePin, parse_selector,
};
use molds_contract::sha256::Sha256Digest;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use tempfile::Builder;
use thiserror::Error;

const MANIFEST_MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Error)]
pub enum PackageError {
    /// The request is at fault: its selector, its source, or the package the
    /// source holds.
    #[error("{0}")]
    Invalid(String),
    /// The request is well formed, but the local profile store, the Git that
    /// fills it, or the installation's use of the package stands in its way.
    #[error("{0}")]
    Store(String),
    #[error(
        "profile source is not shown because it is not an accepted form and may carry a credential; use a local path, `[user@]host:path`, or an https, http, ssh, git, or file URL in canonical lowercase form without a password, query, or fragment, and authenticate with a Git credential helper or SSH key"
    )]
    UnsafeSource,
    #[error("profile {0} is not installed")]
    NotInstalled(String),
    #[error("installed profile tree {0:?} is missing")]
    TreeMissing(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, PackageError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileReceipt {
    pub name: String,
    pub version: String,
    pub digest: Sha256Digest,
    #[serde(flatten)]
    pub source: ProfilePackageSource,
}

impl ProfileReceipt {
    pub fn pin(&self) -> ProfilePin {
        ProfilePin {
            name: self.name.clone(),
            version: self.version.clone(),
            digest: self.digest.clone(),
        }
    }
}

// Layout of a profiles directory (`~/.molds/profiles`, `MOLDS_PROFILES_DIR`, or
// one execution copy under `snapshots/`):
//   packages/<name>/<digest>/  installed package trees
//   receipts/<name>/<digest>.json  one install receipt per installed package
//   snapshots/<digest>/        execution copies; each is itself a profiles directory
//   snapshots/<digest>.lock    one lock per execution copy
//   .lock                      the lock that serializes changes to the directory
const PACKAGES_DIR_NAME: &str = "packages";
const RECEIPTS_DIR_NAME: &str = "receipts";
const SNAPSHOTS_DIR_NAME: &str = "snapshots";
const STORE_LOCK_FILE_NAME: &str = ".lock";

pub struct InstalledProfile {
    pub root: PathBuf,
    pub profiles_dir: PathBuf,
    pub manifest: PackageManifest,
    pub receipt: ProfileReceipt,
    _lock: File,
    /// Held until the operation that runs from the snapshot finishes, so no
    /// other molds process rebuilds it underneath.
    _snapshot_lock: File,
}

impl InstalledProfile {
    /// The profile an installed package declares. Installation refuses a
    /// package manifest without one.
    pub fn profile(&self) -> &ProfileManifest {
        self.manifest
            .profile
            .as_ref()
            .expect("installed profile was validated")
    }
}

#[derive(Debug, Clone)]
pub struct InstallOutcome {
    pub receipt: ProfileReceipt,
    pub installed: bool,
}

#[derive(Debug, Clone)]
pub struct RemoveOutcome {
    pub receipt: ProfileReceipt,
    pub removed: bool,
}

#[derive(Debug, Clone)]
pub struct ProfilePackages {
    root: PathBuf,
}

impl ProfilePackages {
    pub fn new(root: PathBuf) -> ProfilePackages {
        ProfilePackages { root }
    }

    pub fn install(&self, source: &str, git_ref: Option<&GitRef>) -> Result<InstallOutcome> {
        // Before anything else: every later step may echo or store the source.
        check_source(source)?;
        let _lock = self.lock(true)?;
        self.sweep_stale_stages()?;
        let stage = Builder::new().prefix(".install-").tempdir_in(&self.root)?;
        let package_stage = stage.path().join("package");
        let is_git = looks_like_git(source)
            || (git_ref.is_some() && is_local_git_repository(Path::new(source)));
        let package_source = if is_git {
            let git_ref = git_ref.ok_or_else(|| {
                PackageError::Invalid("Git profile installation requires --ref".to_string())
            })?;
            let acquired = acquire_git(source, git_ref, &package_stage)?;
            normalize_permissions(&package_stage)?;
            acquired
        } else {
            if git_ref.is_some() {
                return Err(PackageError::Invalid(
                    "--ref is accepted only for a Git source".to_string(),
                ));
            }
            let source_path = fs::canonicalize(source).map_err(|error| {
                PackageError::Invalid(format!("could not read local profile {source:?}: {error}"))
            })?;
            if !source_path.is_dir() {
                return Err(PackageError::Invalid(format!(
                    "local profile source {:?} is not a directory",
                    source_path.display()
                )));
            }
            // The stage lives in the store, so copying a tree that holds
            // the store would copy the stage into itself without end.
            if fs::canonicalize(&self.root)?.starts_with(&source_path) {
                return Err(PackageError::Invalid(format!(
                    "local profile source {:?} contains the profile store",
                    source_path.display()
                )));
            }
            copy_tree(&source_path, &package_stage)?;
            ProfilePackageSource::local(source_path.to_string_lossy().into_owned())
                .map_err(PackageError::Invalid)?
        };

        // The stage is a copy of what the caller named, so a manifest that
        // is absent or does not decode is the caller's package at fault.
        let manifest = read_manifest(&package_stage).map_err(|error| match error {
            PackageError::Json(error) => PackageError::Invalid(format!(
                "profile manifest {PACKAGE_MANIFEST_FILE} is malformed: {error}"
            )),
            PackageError::Io(error) if error.kind() == std::io::ErrorKind::NotFound => {
                PackageError::Invalid(format!("profile source has no {PACKAGE_MANIFEST_FILE}"))
            }
            error => error,
        })?;
        manifest.validate_profile().map_err(PackageError::Invalid)?;
        validate_assets(&package_stage, &manifest)?;
        let profile = manifest
            .profile
            .as_ref()
            .expect("validated package has a profile");
        validate_profile_config(&package_stage, profile, &profile.default_config)?;
        let digest = profile_package_digest(&package_stage)?;
        let digest_hex = digest.hex();
        let receipt = ProfileReceipt {
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            digest: digest.clone(),
            source: package_source,
        };

        if let Some(existing) = self.find_receipt(&manifest.name, &manifest.version)? {
            if existing.digest != digest {
                return Err(PackageError::Invalid(format!(
                    "profile {}@{} is already installed with different bytes; use a new version, or remove the unused installed version before retrying",
                    manifest.name, manifest.version
                )));
            }
            let existing_root = self.package_root(&existing);
            verify_tree(&existing_root, &existing.digest)?;
            return Ok(InstallOutcome {
                receipt: existing,
                installed: false,
            });
        }

        let packages_name = self.root.join(PACKAGES_DIR_NAME).join(&manifest.name);
        let receipts_name = self.root.join(RECEIPTS_DIR_NAME).join(&manifest.name);
        ensure_private_dir(&packages_name)?;
        ensure_private_dir(&receipts_name)?;
        let destination = packages_name.join(digest_hex);
        if destination.exists() {
            return Err(PackageError::Store(format!(
                "profile package residue exists at {:?}",
                destination.display()
            )));
        }
        fs::rename(&package_stage, &destination)?;
        let receipt_path = receipts_name.join(format!("{digest_hex}.json"));
        if let Err(error) =
            sync_dir(&packages_name).and_then(|()| write_receipt(&receipt_path, &receipt))
        {
            if receipt_path.is_file() {
                fs::remove_file(&receipt_path)?;
            }
            if destination.is_dir() {
                fs::remove_dir_all(&destination)?;
                sync_dir(&packages_name)?;
            }
            return Err(error);
        }
        Ok(InstallOutcome {
            receipt,
            installed: true,
        })
    }

    pub fn inspect(&self, selector: &str) -> Result<InstalledProfile> {
        let lock = self.lock(false)?;
        let receipt = self.resolve_receipt(selector)?;
        let installed_root = self.package_root(&receipt);
        verify_tree(&installed_root, &receipt.digest)?;
        let (profiles_dir, snapshot_lock) = self.snapshot(&installed_root, &receipt)?;
        let root = profiles_dir
            .join(PACKAGES_DIR_NAME)
            .join(&receipt.name)
            .join(receipt.digest.hex());
        // Install accepted this package, so one that no longer validates is a
        // fault of the local store, not of the selector that named it.
        let stored = |error| match error {
            PackageError::Invalid(message) => PackageError::Store(message),
            error => error,
        };
        let manifest = read_manifest(&root).map_err(stored)?;
        manifest.validate_profile().map_err(PackageError::Store)?;
        validate_assets(&root, &manifest).map_err(stored)?;
        let profile = manifest
            .profile
            .as_ref()
            .expect("validated package has a profile");
        validate_profile_config(&root, profile, &profile.default_config).map_err(stored)?;
        Ok(InstalledProfile {
            root,
            profiles_dir,
            manifest,
            receipt,
            _lock: lock,
            _snapshot_lock: snapshot_lock,
        })
    }

    /// Return the private profiles directory holding the execution copy of one
    /// installed package, with a shared lock on it, building the copy when it
    /// is absent or no longer matches the verified digest.
    ///
    /// Commands and hooks run from this copy, never from the installed tree,
    /// so nested molds commands see only the active package. The copy is keyed
    /// by digest and reused across operations: macOS assesses every new
    /// executable on its first exec, which a per-operation copy would pay on
    /// every hooked write.
    ///
    /// The copy is rehashed under the returned lock, and molds replaces it
    /// only under the exclusive lock, so no molds process changes it while an
    /// operation runs from it. That is the whole guarantee: a process of the
    /// same user that writes into the copy after the rehash is not detected
    /// until the next use.
    fn snapshot(&self, installed_root: &Path, receipt: &ProfileReceipt) -> Result<(PathBuf, File)> {
        let snapshots = self.snapshots_dir();
        ensure_private_dir(&snapshots)?;
        let digest_hex = receipt.digest.hex();
        let profiles_dir = snapshots.join(digest_hex);
        // One lock per digest: a nested `profile activate` builds another
        // package's snapshot while its parent still runs from this one.
        let lock_path = snapshots.join(format!("{digest_hex}.lock"));
        let package = Path::new(PACKAGES_DIR_NAME)
            .join(&receipt.name)
            .join(digest_hex);
        let receipt_file = Path::new(RECEIPTS_DIR_NAME)
            .join(&receipt.name)
            .join(format!("{digest_hex}.json"));
        let current = || {
            verify_tree(&profiles_dir.join(&package), &receipt.digest).is_ok()
                && read_receipt(&profiles_dir.join(&receipt_file))
                    .is_ok_and(|stored| &stored == receipt)
        };
        loop {
            let shared = lock_file(&lock_path, false)?;
            if current() {
                return Ok((profiles_dir, shared));
            }
            drop(shared);
            // A command running from this snapshot has an ancestor holding its
            // shared lock until the command exits, so waiting for the
            // exclusive lock here would never end.
            if std::env::var_os(name::MOLDS_PROFILES_DIR)
                .is_some_and(|running_from| Path::new(&running_from).starts_with(&profiles_dir))
            {
                return Err(PackageError::Store(format!(
                    "profile snapshot {:?} was modified while this command runs from it",
                    profiles_dir.display()
                )));
            }
            let _exclusive = lock_file(&lock_path, true)?;
            if current() {
                continue;
            }
            // Build beside the live path and rename into place, so the live
            // path never holds a partial copy.
            let stage = Builder::new().prefix(".build-").tempdir_in(&snapshots)?;
            let staged = stage.path().join("profiles");
            let staged_root = staged.join(&package);
            ensure_private_dir(staged_root.parent().expect("package snapshot has a parent"))?;
            copy_tree(installed_root, &staged_root)?;
            verify_tree(&staged_root, &receipt.digest)?;
            let staged_receipt = staged.join(&receipt_file);
            ensure_private_dir(staged_receipt.parent().expect("receipt has a parent"))?;
            write_receipt(&staged_receipt, receipt)?;
            drop(lock_file(&staged.join(STORE_LOCK_FILE_NAME), false)?);
            if fs::symlink_metadata(&profiles_dir).is_ok() {
                fs::remove_dir_all(&profiles_dir)?;
            }
            fs::rename(&staged, &profiles_dir)?;
        }
    }

    /// The directory holding execution copies. A hook's nested molds command
    /// runs with one such copy as its profiles directory; it shares the
    /// host's copies instead of building another inside the copy it runs from.
    fn snapshots_dir(&self) -> PathBuf {
        if let (Some(parent), Some(name)) = (self.root.parent(), self.root.file_name())
            && parent.file_name() == Some(SNAPSHOTS_DIR_NAME.as_ref())
            && parent
                .join(format!("{}.lock", name.to_string_lossy()))
                .is_file()
        {
            return parent.to_path_buf();
        }
        self.root.join(SNAPSHOTS_DIR_NAME)
    }

    pub fn inspect_pin(&self, pin: &ProfilePin) -> Result<InstalledProfile> {
        let installed = self.inspect(&format!("{}@{}", pin.name, pin.version))?;
        if installed.receipt.digest != pin.digest {
            return Err(PackageError::Store(format!(
                "installed {}@{} does not match pinned digest {}",
                pin.name, pin.version, pin.digest
            )));
        }
        Ok(installed)
    }

    pub fn remove<F>(&self, selector: &str, force: bool, active: F) -> Result<RemoveOutcome>
    where
        F: FnOnce(&ProfilePin) -> Result<bool>,
    {
        let _lock = self.lock(true)?;
        self.sweep_stale_stages()?;
        let receipt = self.resolve_receipt(selector)?;
        if !force && active(&receipt.pin())? {
            return Err(PackageError::Store(format!(
                "profile {selector} is active in the configured installation"
            )));
        }
        let root = self.package_root(&receipt);
        let receipt_path = self.receipt_path(&receipt);
        if root.exists() {
            verify_tree(&root, &receipt.digest)?;
            fs::remove_dir_all(&root)?;
            if let Some(parent) = root.parent() {
                sync_dir(parent)?;
            }
        }
        if receipt_path.exists() {
            fs::remove_file(&receipt_path)?;
            if let Some(parent) = receipt_path.parent() {
                sync_dir(parent)?;
            }
        }
        let snapshots = self.root.join(SNAPSHOTS_DIR_NAME);
        let snapshot = snapshots.join(receipt.digest.hex());
        if snapshot.exists() {
            fs::remove_dir_all(&snapshot)?;
        }
        let snapshot_lock = snapshots.join(format!("{}.lock", receipt.digest.hex()));
        if snapshot_lock.exists() {
            fs::remove_file(&snapshot_lock)?;
        }
        Ok(RemoveOutcome {
            receipt,
            removed: true,
        })
    }

    /// Remove the staging copies that killed installs left behind. Only an
    /// install creates one, and only while it holds the exclusive store lock
    /// the caller holds now, so any that exists belongs to no live process.
    fn sweep_stale_stages(&self) -> Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(".install-")
                && entry.file_type()?.is_dir()
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    fn lock(&self, exclusive: bool) -> Result<File> {
        ensure_private_dir(&self.root)?;
        ensure_private_dir(&self.root.join(PACKAGES_DIR_NAME))?;
        ensure_private_dir(&self.root.join(RECEIPTS_DIR_NAME))?;
        lock_file(&self.root.join(STORE_LOCK_FILE_NAME), exclusive)
    }

    fn resolve_receipt(&self, selector: &str) -> Result<ProfileReceipt> {
        let (name, version) = parse_selector(selector).map_err(PackageError::Invalid)?;
        self.find_receipt(name, version)?
            .ok_or_else(|| PackageError::NotInstalled(selector.to_string()))
    }

    fn find_receipt(&self, name: &str, version: &str) -> Result<Option<ProfileReceipt>> {
        let directory = self.root.join(RECEIPTS_DIR_NAME).join(name);
        let metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(PackageError::Store(format!(
                "profile receipt directory {:?} must be a real directory",
                directory.display()
            )));
        }
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) => return Err(error.into()),
        };
        let mut found = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                return Err(PackageError::Store(format!(
                    "unexpected profile receipt residue at {:?}",
                    path.display()
                )));
            }
            let receipt = read_receipt(&path)?;
            validate_receipt(&receipt)?;
            let file_digest = path.file_stem().and_then(|value| value.to_str());
            if receipt.name != name || file_digest != Some(receipt.digest.hex()) {
                return Err(PackageError::Store(format!(
                    "profile receipt {:?} does not match its storage path",
                    path.display()
                )));
            }
            if receipt.name == name && receipt.version == version {
                found.push(receipt);
            }
        }
        match found.len() {
            0 => Ok(None),
            1 => Ok(found.pop()),
            _ => Err(PackageError::Store(format!(
                "profile {name}@{version} has multiple receipts"
            ))),
        }
    }

    fn package_root(&self, receipt: &ProfileReceipt) -> PathBuf {
        self.root
            .join(PACKAGES_DIR_NAME)
            .join(&receipt.name)
            .join(receipt.digest.hex())
    }

    fn receipt_path(&self, receipt: &ProfileReceipt) -> PathBuf {
        self.root
            .join(RECEIPTS_DIR_NAME)
            .join(&receipt.name)
            .join(format!("{}.json", receipt.digest.hex()))
    }
}

fn lock_file(path: &Path, exclusive: bool) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    options.custom_flags(libc::O_NOFOLLOW);
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(PackageError::Store(format!(
            "profile lock {:?} must be a regular file",
            path.display()
        )));
    }
    set_owner_only_file_path(&file)?;
    if exclusive {
        FileExt::lock_exclusive(&file)?;
    } else {
        FileExt::lock_shared(&file)?;
    }
    Ok(file)
}
