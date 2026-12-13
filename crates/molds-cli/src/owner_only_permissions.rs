//! Owner-only file and directory permissions for the local profile package
//! store (`profile_package/storage.rs`).

use std::io::Result;
use std::path::Path;

pub(crate) fn set_owner_only_dir(path: &Path) -> Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub(crate) fn set_owner_only_file(path: &Path) -> Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}
