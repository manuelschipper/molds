//! The run directory: the owner-only temporary directory (stdin file,
//! isolated HOME, state files) one hook or auditor run is given, and the
//! isolated HOME an external command runs with.

use std::fs::File;
use std::io::{Result, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// Create the throwaway HOME a hook, auditor, profile command, or extension
/// runs with. It is owner-only whatever the umask: under a shared temporary
/// directory, other local users could otherwise list what the subprocess
/// writes there.
pub fn isolated_home(prefix: &str) -> Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
}

/// The run directory: the private directory one hook or auditor run is
/// given, holding its `stdin` file, a throwaway `home`, and whatever else its
/// caller writes there. It is removed, with all of that, when this value is
/// dropped, which is every way a run ends that molds controls.
///
/// A process killed outright drops nothing and leaves this one directory in
/// the temp directory. molds does not look for such residue later: it cannot
/// tell a dead run's directory from one a live process still uses, so it
/// never deletes temporary files it did not create itself.
pub(crate) struct RunDirectory {
    directory: tempfile::TempDir,
    stdin: File,
}

impl RunDirectory {
    pub(crate) fn create(prefix: &str) -> Result<RunDirectory> {
        let directory = isolated_home(prefix)?;
        let (stdin, _) = owner_only_file(&directory.path().join("stdin"))?;
        std::fs::create_dir(directory.path().join("home"))?;
        Ok(RunDirectory { directory, stdin })
    }

    #[cfg(test)]
    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }

    /// The HOME the subprocess runs with. The directory around it is
    /// owner-only, so nothing in it is listable by other local users.
    pub(crate) fn home(&self) -> PathBuf {
        self.directory.path().join("home")
    }

    /// Store `input` as the subprocess's input and return its stdin.
    pub(crate) fn stdin(&mut self, input: &[u8]) -> Result<Stdio> {
        self.stdin.write_all(input)?;
        self.stdin.seek(SeekFrom::Start(0))?;
        Ok(Stdio::from(self.stdin.try_clone()?))
    }

    /// Create an owner-only file for the subprocess to read.
    pub(crate) fn file(&self, name: &str) -> Result<(File, PathBuf)> {
        owner_only_file(&self.directory.path().join(name))
    }
}

fn owner_only_file(path: &Path) -> Result<(File, PathBuf)> {
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?;
    set_file_owner_only(path)?;
    Ok((file, path.to_path_buf()))
}

pub(crate) fn set_file_owner_only(path: &Path) -> Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}
