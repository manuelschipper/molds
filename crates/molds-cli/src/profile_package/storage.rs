use super::{PackageError, ProfileReceipt, Result};
use crate::owner_only_permissions::{set_owner_only_dir, set_owner_only_file};
use molds_contract::sha256::Sha256Digest;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use tempfile::Builder;

pub(super) fn copy_tree(source: &Path, destination: &Path) -> Result<()> {
    let source_meta = fs::symlink_metadata(source)?;
    if source_meta.file_type().is_symlink() || !source_meta.is_dir() {
        return Err(PackageError::Invalid(format!(
            "profile source {:?} must be a real directory",
            source.display()
        )));
    }
    fs::create_dir(destination)?;
    fs::set_permissions(destination, installed_permissions(&source_meta))?;
    let mut entries = fs::read_dir(source)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let from = entry.path();
        let to = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&from)?;
        if metadata.file_type().is_symlink() {
            return Err(PackageError::Invalid(format!(
                "profile packages cannot contain symlink {:?}",
                from.display()
            )));
        }
        if metadata.is_dir() {
            copy_tree(&from, &to)?;
        } else if metadata.is_file() {
            fs::copy(&from, &to)?;
            fs::set_permissions(&to, installed_permissions(&metadata))?;
        } else {
            return Err(PackageError::Invalid(format!(
                "profile packages contain only regular files and directories: {:?}",
                from.display()
            )));
        }
    }
    Ok(())
}

/// A source entry's permissions without setuid, setgid, sticky, or
/// group/other write: installed code runs as the installing user and nobody
/// else may change it.
fn installed_permissions(metadata: &fs::Metadata) -> fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = metadata.permissions();
    permissions.set_mode(permissions.mode() & 0o755);
    permissions
}

/// Apply the installed permission policy to a tree that was not built by
/// [`copy_tree`]. A Git checkout takes its modes from the caller's umask, and
/// the digest covers mode bits, so without this the stored digest would not
/// match the execution copy made from the same tree.
pub(super) fn normalize_permissions(root: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(root)?;
    // Symlinks are refused when the tree is digested.
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    fs::set_permissions(root, installed_permissions(&metadata))?;
    if metadata.is_dir() {
        for entry in fs::read_dir(root)? {
            normalize_permissions(&entry?.path())?;
        }
    }
    Ok(())
}

pub(super) fn verify_tree(root: &Path, digest: &Sha256Digest) -> Result<()> {
    if !root.is_dir() {
        return Err(PackageError::TreeMissing(root.to_path_buf()));
    }
    // An installed tree that cannot be hashed, such as one holding a symlink,
    // was damaged after install: the store's fault, like changed contents.
    let actual = profile_package_digest(root).map_err(|error| match error {
        PackageError::Invalid(message) => PackageError::Store(message),
        error => error,
    })?;
    if &actual != digest {
        return Err(PackageError::Store(format!(
            "installed profile tree {:?} was modified",
            root.display()
        )));
    }
    Ok(())
}

pub(super) fn profile_package_digest(root: &Path) -> Result<Sha256Digest> {
    molds_store::profile_package_digest(root).map_err(|error| match error {
        molds_store::error::StoreError::Invalid(message) => PackageError::Invalid(message),
        _ => unreachable!("profile package digest returns only invalid-input errors"),
    })
}

pub(super) fn read_receipt(path: &Path) -> Result<ProfileReceipt> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(PackageError::Store(format!(
            "profile receipt {:?} must be a regular file",
            path.display()
        )));
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(super) fn validate_receipt(receipt: &ProfileReceipt) -> Result<()> {
    molds_contract::profiles::validate_profile_pin(&receipt.pin()).map_err(PackageError::Store)?;
    if receipt.pin().is_default() {
        return Err(PackageError::Store(
            "the built-in default profile cannot have a receipt".to_string(),
        ));
    }
    Ok(())
}

pub(super) fn write_receipt(path: &Path, receipt: &ProfileReceipt) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| PackageError::Store("receipt has no parent".to_string()))?;
    let mut temporary = Builder::new().prefix(".receipt-").tempfile_in(parent)?;
    set_owner_only_file(temporary.path())?;
    serde_json::to_writer(&mut temporary, receipt)?;
    temporary.write_all(b"\n")?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    sync_dir(parent)
}

/// Create a storage directory owner-only, or accept an existing one that
/// already is. `MOLDS_PROFILES_DIR` can name any directory, so molds never
/// changes the permissions of one it did not create.
pub(super) fn ensure_private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true);
            builder.mode(0o700);
            builder.create(path)?;
            set_owner_only_dir(path)?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(PackageError::Store(format!(
            "profile storage {:?} must be a real directory",
            path.display()
        )));
    }
    if metadata.permissions().mode() & 0o077 != 0 {
        return Err(PackageError::Store(format!(
            "profile storage {:?} is accessible to other users; run `chmod 700` on it or \
             choose another directory",
            path.display()
        )));
    }
    Ok(())
}

pub(super) fn set_owner_only_file_path(file: &File) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
    Ok(())
}

pub(super) fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}
