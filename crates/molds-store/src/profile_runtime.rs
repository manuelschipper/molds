//! Construction of non-forgeable custom profile runtimes from exact package bytes.

use crate::error::{Result, StoreError};
use crate::hooks::{HookCommand, HookRunner};
use molds_contract::hooks::HookPhase;
use molds_contract::name::PACKAGE_MANIFEST_FILE;
use molds_contract::profiles::{
    PackageManifest, ProfileHookBudgets, ProfilePin, default_profile_pin, hook_timeout_key,
    validate_timeout,
};
use molds_contract::sha256::Sha256Digest;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Exact locally verified policy supplied for writes to one project.
#[derive(Debug, Clone)]
pub struct ProfileRuntime {
    pub(crate) pin: ProfilePin,
    pub(crate) config: Value,
    pub(crate) hook_budgets: ProfileHookBudgets,
    pub(crate) hooks: Option<HookRunner>,
    verified: bool,
}

impl Default for ProfileRuntime {
    fn default() -> Self {
        ProfileRuntime {
            pin: default_profile_pin(),
            config: json!({}),
            hook_budgets: ProfileHookBudgets::default(),
            hooks: None,
            verified: false,
        }
    }
}

impl ProfileRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn from_package(
        root: &Path,
        profiles_dir: &Path,
        pin: ProfilePin,
        config: Value,
        hook_budgets: ProfileHookBudgets,
        read_only_url: &str,
        app_url: &str,
        installation_id: &str,
    ) -> Result<ProfileRuntime> {
        let actual_digest = profile_package_digest(root)?;
        if actual_digest != pin.digest {
            return Err(StoreError::ProfileUnavailable {
                expected: format!("{}@{} ({})", pin.name, pin.version, pin.digest),
                supplied: format!("package tree ({actual_digest})"),
            });
        }
        let manifest_bytes = fs::read(root.join(PACKAGE_MANIFEST_FILE)).map_err(invalid_io)?;
        let manifest = serde_json::from_slice::<PackageManifest>(&manifest_bytes)
            .map_err(|error| StoreError::Invalid(format!("invalid profile manifest: {error}")))?;
        let profile = manifest.validate_profile().map_err(StoreError::Invalid)?;
        if manifest.name != pin.name || manifest.version != pin.version {
            return Err(StoreError::ProfileUnavailable {
                expected: format!("{}@{} ({})", pin.name, pin.version, pin.digest),
                supplied: format!("{}@{} ({actual_digest})", manifest.name, manifest.version),
            });
        }
        validate_timeout(
            hook_budgets.pre_write_budget_seconds,
            "pre-write phase budget",
        )
        .map_err(StoreError::Invalid)?;
        validate_timeout(
            hook_budgets.post_write_budget_seconds,
            "post-write phase budget",
        )
        .map_err(StoreError::Invalid)?;

        let expected_keys = profile
            .hooks
            .by_phase()
            .into_iter()
            .flat_map(|(phase, hooks)| {
                hooks
                    .iter()
                    .map(move |hook| hook_timeout_key(phase, &hook.name))
            })
            .collect::<BTreeSet<_>>();
        if hook_budgets.hook_timeouts.keys().collect::<BTreeSet<_>>()
            != expected_keys.iter().collect::<BTreeSet<_>>()
        {
            return Err(StoreError::Invalid(
                "profile hook budgets must name every declared hook exactly once".to_string(),
            ));
        }
        for timeout in hook_budgets.hook_timeouts.values() {
            validate_timeout(*timeout, "hook timeout").map_err(StoreError::Invalid)?;
        }
        let commands = |phase: HookPhase, hooks: &[molds_contract::profiles::ProfileHook]| {
            hooks
                .iter()
                .map(|hook| {
                    let timeout = hook_budgets.hook_timeouts[&hook_timeout_key(phase, &hook.name)];
                    HookCommand::argv(
                        &hook.name,
                        root.join(&hook.command[0]),
                        hook.command[1..].to_vec(),
                    )
                    .with_timeout(Duration::from_secs(timeout))
                    .with_scope(hook.effective_scope())
                    .with_filter(hook.filter.clone())
                })
                .collect::<Vec<_>>()
        };
        let hooks = HookRunner::from_phases(
            commands(HookPhase::PreWrite, &profile.hooks.pre_write),
            commands(HookPhase::PostWrite, &profile.hooks.post_write),
            read_only_url,
            app_url,
        )
        .with_installation_id(installation_id)
        .with_profiles_dir(profiles_dir)
        .with_phase_budgets(
            Duration::from_secs(hook_budgets.pre_write_budget_seconds),
            Duration::from_secs(hook_budgets.post_write_budget_seconds),
        );
        Ok(ProfileRuntime {
            pin,
            config,
            hook_budgets,
            hooks: (!hooks.is_empty()).then_some(hooks),
            verified: true,
        })
    }

    pub fn pin(&self) -> &ProfilePin {
        &self.pin
    }

    pub fn config(&self) -> &Value {
        &self.config
    }

    pub fn hook_budgets(&self) -> &ProfileHookBudgets {
        &self.hook_budgets
    }

    pub(crate) fn is_verified(&self) -> bool {
        self.verified
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn set_test_hooks(&mut self, hooks: HookRunner) {
        self.hooks = (!hooks.is_empty()).then_some(hooks);
        self.verified = false;
    }
}

/// What the file system reports about one package entry without reading it:
/// device, inode, size, and modification and status-change times.
type EntryStamp = [i64; 7];

/// How long an entry must have been unchanged before its stamp is trusted. A
/// write landing in the same timestamp tick as the walk would leave the stamp
/// unchanged, and file systems tick as coarsely as tens of milliseconds.
const STAMP_SETTLE: Duration = Duration::from_secs(2);

/// Return the canonical SHA-256 digest for a profile package tree, rejecting
/// symlinks and non-file entries.
///
/// One command verifies the same tree several times and a session verifies it
/// for every request, so file contents are read once per process and tree.
/// Every call still walks the tree, and reuses the digest only while each
/// entry's name, kind, mode, and stamp are what they were when it was hashed.
pub fn profile_package_digest(root: &Path) -> Result<Sha256Digest> {
    type Hashed = (Vec<(String, u8, u32, EntryStamp)>, Sha256Digest);
    static HASHED: Mutex<BTreeMap<PathBuf, Hashed>> = Mutex::new(BTreeMap::new());

    let walked_at = SystemTime::now();
    let mut entries = Vec::new();
    collect_profile_package_entries(root, root, &mut entries)?;
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    // `None` when an entry changed too recently to trust its stamp.
    let stamps = entries
        .iter()
        .map(|(relative, _, kind, mode, stamp)| {
            let settled = |seconds: i64| {
                UNIX_EPOCH + Duration::from_secs(seconds.max(0) as u64) + STAMP_SETTLE < walked_at
            };
            (settled(stamp[3]) && settled(stamp[5]))
                .then(|| (relative.clone(), *kind, *mode, *stamp))
        })
        .collect::<Option<Vec<_>>>();
    if let Some(stamps) = &stamps
        && let Some((hashed, digest)) = HASHED.lock().expect("package digest lock").get(root)
        && hashed == stamps
    {
        return Ok(digest.clone());
    }
    #[cfg(test)]
    tests::CONTENT_PASSES.with(|passes| passes.set(passes.get() + 1));
    let mut hasher = Sha256::new();
    for (relative, path, kind, mode, _) in entries {
        hasher.update([kind]);
        hasher.update((relative.len() as u64).to_be_bytes());
        hasher.update(relative.as_bytes());
        hasher.update(mode.to_be_bytes());
        if kind == b'f' {
            let mut file = File::open(path).map_err(invalid_io)?;
            let length = file.metadata().map_err(invalid_io)?.len();
            hasher.update(length.to_be_bytes());
            let mut buffer = [0_u8; 32 * 1024];
            loop {
                let read = file.read(&mut buffer).map_err(invalid_io)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
        }
    }
    let digest: [u8; 32] = hasher.finalize().into();
    let digest = Sha256Digest::from_sha256_bytes(digest);
    if let Some(stamps) = stamps {
        HASHED
            .lock()
            .expect("package digest lock")
            .insert(root.to_path_buf(), (stamps, digest.clone()));
    }
    Ok(digest)
}

fn collect_profile_package_entries(
    root: &Path,
    path: &Path,
    output: &mut Vec<(String, PathBuf, u8, u32, EntryStamp)>,
) -> Result<()> {
    let metadata = fs::symlink_metadata(path).map_err(invalid_io)?;
    if metadata.file_type().is_symlink() {
        return Err(StoreError::Invalid(format!(
            "profile tree contains symlink {:?}",
            path.display()
        )));
    }
    if path != root {
        let relative = path
            .strip_prefix(root)
            .expect("walk stays below root")
            .to_string_lossy()
            .into_owned();
        output.push((
            relative,
            path.to_path_buf(),
            if metadata.is_dir() { b'd' } else { b'f' },
            profile_package_entry_mode(&metadata),
            profile_package_entry_stamp(&metadata),
        ));
    }
    if metadata.is_dir() {
        let mut entries = fs::read_dir(path)
            .map_err(invalid_io)?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(invalid_io)?;
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for entry in entries {
            collect_profile_package_entries(root, &entry.path(), output)?;
        }
    } else if !metadata.is_file() {
        return Err(StoreError::Invalid(format!(
            "profile tree contains non-file entry {:?}",
            path.display()
        )));
    }
    Ok(())
}

fn profile_package_entry_mode(metadata: &fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o777
}

fn profile_package_entry_stamp(metadata: &fs::Metadata) -> EntryStamp {
    use std::os::unix::fs::MetadataExt;
    [
        metadata.dev() as i64,
        metadata.ino() as i64,
        metadata.size() as i64,
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ]
}

fn invalid_io(error: std::io::Error) -> StoreError {
    StoreError::Invalid(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        /// Times this thread read a tree's file contents to hash them.
        pub(super) static CONTENT_PASSES: std::cell::Cell<usize> =
            const { std::cell::Cell::new(0) };
    }

    #[test]
    fn an_unchanged_tree_is_hashed_once_and_a_changed_one_again() {
        let passes = || CONTENT_PASSES.with(std::cell::Cell::get);
        let settle = || std::thread::sleep(STAMP_SETTLE + Duration::from_millis(200));
        let tree = tempfile::tempdir().unwrap();
        let file = tree.path().join("hook");
        fs::write(&file, "exit 0\n").unwrap();
        // Only a tree unchanged for longer than the settle window is reused.
        settle();
        let original = profile_package_digest(tree.path()).unwrap();
        assert_eq!(profile_package_digest(tree.path()).unwrap(), original);
        assert_eq!(passes(), 1, "an unchanged tree was read again");

        // Same name, size, mode, and modification time: nothing but the
        // status-change time tells this tree from the hashed one, and that is
        // too recent to trust, so each use reads the contents.
        let modified = fs::metadata(&file).unwrap().modified().unwrap();
        fs::write(&file, "exit 1\n").unwrap();
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let changed = profile_package_digest(tree.path()).unwrap();
        assert_ne!(changed, original);
        assert_eq!(profile_package_digest(tree.path()).unwrap(), changed);
        assert_eq!(passes(), 3);

        // Settled again, the stamp alone separates it from the hashed tree.
        settle();
        assert_eq!(profile_package_digest(tree.path()).unwrap(), changed);
        assert_eq!(profile_package_digest(tree.path()).unwrap(), changed);
        assert_eq!(passes(), 4, "a settled tree was not reused");
    }

    #[test]
    fn a_backslash_in_a_file_name_is_not_a_path_separator() {
        // Same entry kinds, modes, and bytes: only the names tell a file
        // named `a\b` beside directory `a` from a file `b` inside it.
        let named = tempfile::tempdir().unwrap();
        fs::create_dir(named.path().join("a")).unwrap();
        fs::write(named.path().join("a\\b"), "exit 0\n").unwrap();
        let nested = tempfile::tempdir().unwrap();
        fs::create_dir(nested.path().join("a")).unwrap();
        fs::write(nested.path().join("a").join("b"), "exit 0\n").unwrap();
        assert_ne!(
            profile_package_digest(named.path()).unwrap(),
            profile_package_digest(nested.path()).unwrap()
        );
    }
}
