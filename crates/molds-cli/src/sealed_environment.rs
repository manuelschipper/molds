//! Environment sealing: molds's variables are captured once, then the database
//! URLs are erased from the live process environment before any child spawns.

use molds_contract::name;
use std::collections::BTreeMap;
use std::sync::OnceLock;

/// molds's variables as this process received them, once [`seal_environment`]
/// has erased the credentials from the live environment.
static SEALED_ENVIRONMENT: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Capture molds's variables, then erase the database URLs from this process's
/// own environment. Hooks, auditors, profile commands, and extensions are
/// children of this process under the same OS user, and that user can read a
/// process's environment block (`ps eww`, `/proc/<pid>/environ`); a URL left
/// there is readable by a child that was handed only a weaker one. The value
/// is overwritten in place because unsetting a variable leaves its original
/// bytes in the block those tools read.
///
/// Must be called before the process starts a second thread.
pub fn seal_environment() {
    let environment = read_environment();
    for variable in [
        name::MOLDS_ADMIN_URL,
        name::MOLDS_DATABASE_URL,
        name::MOLDS_EXT_URL,
        name::MOLDS_RO_URL,
    ] {
        let key = std::ffi::CString::new(variable).expect("variable names contain no NUL");
        // SAFETY: no other thread exists to read or change the
        // environment. `getenv` points at the NUL-terminated value, which
        // is overwritten without changing its length.
        unsafe {
            let value = libc::getenv(key.as_ptr());
            if !value.is_null() {
                std::ptr::write_bytes(value, b'x', libc::strlen(value));
            }
        }
        // SAFETY: no other thread exists to read or change the environment.
        unsafe { std::env::remove_var(variable) };
    }
    let _ = SEALED_ENVIRONMENT.set(environment);
}

pub(crate) fn molds_environment() -> BTreeMap<String, String> {
    SEALED_ENVIRONMENT
        .get()
        .cloned()
        .unwrap_or_else(read_environment)
}

fn read_environment() -> BTreeMap<String, String> {
    [
        name::MOLDS_ADMIN_URL,
        name::MOLDS_DATABASE_URL,
        name::MOLDS_EXT_URL,
        name::MOLDS_RO_URL,
        name::MOLDS_INSTALLATION_ID,
        name::MOLDS_PROJECT,
        name::MOLDS_ACTOR,
        name::MOLDS_IN_HOOK,
        name::MOLDS_INTERNAL_EXTENSION,
        name::MOLDS_INTERNAL_PROFILE_COMMAND,
        name::MOLDS_INTERNAL_HOOK,
    ]
    .into_iter()
    .filter_map(|variable| {
        std::env::var(variable)
            .ok()
            .map(|value| (variable.to_string(), value))
    })
    .collect()
}
