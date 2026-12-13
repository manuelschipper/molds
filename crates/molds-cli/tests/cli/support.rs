use molds_contract::name;
use molds_contract::results::WIRE_SCHEMA_VERSION;
use molds_store::Store;
use serde_json::Value;
use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_PROJECT: AtomicU64 = AtomicU64::new(0);
static MANAGED_ROLE_URLS: OnceLock<Mutex<Option<ManagedRoleUrls>>> = OnceLock::new();

#[derive(Clone)]
pub struct ManagedRoleUrls {
    pub app_url: String,
    pub ext_url: String,
    pub ro_url: String,
    pub installation_id: String,
}

pub struct CliTest {
    pub database_url: String,
    pub project: String,
    pub config_home: tempfile::TempDir,
    pub home: tempfile::TempDir,
    pub working_dir: tempfile::TempDir,
    managed: bool,
    role_urls: Option<ManagedRoleUrls>,
}

impl CliTest {
    pub fn bare(tag: char) -> CliTest {
        CliTest {
            database_url: test_database_url(),
            project: unique_project(tag),
            config_home: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
            working_dir: tempfile::tempdir().unwrap(),
            managed: false,
            role_urls: None,
        }
    }

    /// An initialized database (init runs once per test binary) with this
    /// test's own project registered.
    pub fn with_project(tag: char) -> CliTest {
        let mut test = Self::bare(tag);
        test.managed = true;
        let shared = MANAGED_ROLE_URLS.get_or_init(|| Mutex::new(None));
        let mut shared = shared.lock().unwrap();
        // Init runs once per test binary; every test shares its roles.
        if shared.is_none() {
            let output = test
                .command(&["init", "--json"])
                .env(name::MOLDS_ADMIN_URL, &test.database_url)
                .env_remove(name::MOLDS_DATABASE_URL)
                .output()
                .unwrap();
            let initialized = test.assert_success(output);
            let app_url = initialized["result"]["database_url"]
                .as_str()
                .expect("fresh init returns database URL");
            *shared = Some(managed_role_urls(&test.database_url, app_url));
        }
        test.role_urls = shared.clone();
        drop(shared);
        let mut create = test.command(&["projects", "create", &test.project, "--json"]);
        let output = create.output().unwrap();
        test.assert_success(output);
        test
    }

    pub fn store(&self) -> Store {
        Store::connect(&self.database_url, "cli-test").unwrap()
    }

    pub fn use_managed_roles(&mut self) {
        self.managed = true;
        self.role_urls = None;
    }

    pub fn set_app_url(&mut self, app_url: &str) {
        self.managed = true;
        self.role_urls = Some(managed_role_urls(&self.database_url, app_url));
    }

    pub fn command(&self, args: &[&str]) -> Command {
        self.command_in(args, self.working_dir.path())
    }

    pub fn command_in(&self, args: &[&str], cwd: &Path) -> Command {
        let mut command = molds_command();
        command
            .args(args)
            .current_dir(cwd)
            .env(name::MOLDS_PROJECT, &self.project)
            .env(name::MOLDS_ACTOR, "cli-test")
            .env("XDG_CONFIG_HOME", self.config_home.path())
            .env("HOME", self.home.path());
        if self.managed {
            if let Some(role_urls) = &self.role_urls {
                command.env(name::MOLDS_DATABASE_URL, &role_urls.app_url);
            }
        } else {
            command.env(name::MOLDS_DATABASE_URL, &self.database_url);
        }
        command
    }

    pub fn role_urls(&self) -> &ManagedRoleUrls {
        self.role_urls.as_ref().expect("managed role URLs")
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    pub fn run_in(&self, args: &[&str], cwd: &Path) -> Output {
        self.command_in(args, cwd).output().unwrap()
    }

    pub fn run_with_stdin(&self, args: &[&str], input: &[u8]) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap()
    }

    pub fn assert_success(&self, output: Output) -> Value {
        assert!(output.status.success(), "{}", text(&output.stderr));
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            value.as_object().unwrap().keys().collect::<Vec<_>>(),
            vec!["result", "schema_version"]
        );
        assert_eq!(value["schema_version"], WIRE_SCHEMA_VERSION);
        value
    }

    pub fn assert_error(&self, output: Output, exit_code: i32, slug: &str) -> Value {
        assert_eq!(output.status.code(), Some(exit_code), "unexpected success");
        let value: Value = serde_json::from_slice(&output.stderr).unwrap();
        // Every envelope carries exactly these keys; `cas_conflict` adds its
        // reconciliation detail, and `changed` with `target_changed` only
        // when a diff exists; `lease_held` adds `note` only when the holder
        // gave one.
        let mut expected = vec!["error", "exit_code", "message", "schema_version"];
        if slug == "cas_conflict" {
            expected.push("current_revision");
            if value.get("changed").is_some() {
                expected.push("changed");
                expected.push("target_changed");
            }
        } else if slug == "projection_too_large" {
            expected.push("mold");
        } else if slug == "lease_held" {
            expected.extend(["deadline", "holder"]);
            if value.get("note").is_some() {
                expected.push("note");
            }
        }
        expected.sort_unstable();
        assert_eq!(
            value.as_object().unwrap().keys().collect::<Vec<_>>(),
            expected
        );
        assert_eq!(value["schema_version"], WIRE_SCHEMA_VERSION);
        assert_eq!(value["error"], slug);
        assert_eq!(value["exit_code"], exit_code);
        value
    }
}

pub fn revision(value: i64) -> molds_contract::Revision {
    molds_contract::Revision::from_i64(value).unwrap()
}

pub fn mold_title(value: &str) -> molds_contract::doc::MoldTitle {
    molds_contract::doc::MoldTitle::parse(value).unwrap()
}

pub fn state_name(value: &str) -> molds_contract::state_name::StateName {
    molds_contract::state_name::StateName::parse(value).unwrap()
}

pub fn section_name(value: &str) -> molds_contract::doc::SectionName {
    molds_contract::doc::SectionName::parse(value).unwrap()
}

pub fn field_key(value: &str) -> molds_contract::doc::WritableFieldKey {
    molds_contract::doc::WritableFieldKey::parse(value).unwrap()
}

pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn activate_hook_profile(
    test: &CliTest,
    pre_write_hooks: &[(&str, &str, Option<u64>)],
    post_write_hooks: &[(&str, &str, Option<u64>)],
) {
    use std::os::unix::fs::PermissionsExt;

    let source = test.working_dir.path().join("hook-profile");
    let hooks_dir = source.join("hooks");
    std::fs::create_dir_all(&hooks_dir).unwrap();
    let build_hooks = |hooks: &[(&str, &str, Option<u64>)]| {
        hooks
            .iter()
            .map(|(name, body, timeout)| {
                let relative = format!("hooks/{name}");
                let path = source.join(&relative);
                std::fs::write(&path, body).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
                // A hook that is not about timing gets a limit far above any
                // run time under load, so the budget is not what its test
                // asserts.
                serde_json::json!({
                    "name": name,
                    "command": [relative],
                    "timeout_seconds": timeout.unwrap_or(60)
                })
            })
            .collect::<Vec<_>>()
    };
    let manifest = serde_json::json!({
        "name": "test-hooks",
        "version": "1",
        "compatibility": {"core": ">=0.1.0,<0.2.0"},
        "profile": {
            "types": [{
                "name": "mold", "is_default": true, "transition_mode": "open",
                "states": [
                    {"name": "open", "is_default": true, "is_initial": true},
                    {"name": "closed", "is_default": false, "is_initial": false}
                ]
            }],
            "hooks": {
                "pre_write": build_hooks(pre_write_hooks),
                "post_write": build_hooks(post_write_hooks)
            }
        }
    });
    std::fs::write(
        source.join("molds-package.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));
    let activated = test.assert_success(test.run(&[
        "profile",
        "activate",
        "test-hooks@1",
        "--pre-write-budget-seconds",
        "120",
        "--post-write-budget-seconds",
        "120",
        "--json",
    ]));
    // The profile declares no audit command, so activation runs none.
    assert_eq!(activated["result"]["audited"], false);
}

/// Builds a command for `program` with every inherited `MOLDS_*` variable
/// removed, so a test never reads or writes the caller's molds state: a swarmr
/// worker's `MOLDS_PROFILES_DIR` profile store, or the caller's database,
/// project, or actor. Callers set the molds variables a test means to use.
pub fn command_without_molds_environment(program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    for (variable, _) in std::env::vars_os() {
        if variable.as_encoded_bytes().starts_with(b"MOLDS_") {
            command.env_remove(variable);
        }
    }
    command
}

/// Builds a command for this crate's `molds` binary with no inherited
/// `MOLDS_*` variables.
pub fn molds_command() -> Command {
    command_without_molds_environment(env!("CARGO_BIN_EXE_molds"))
}

fn test_database_url() -> String {
    std::env::var("MOLDS_TEST_DATABASE_URL").expect(
        "set MOLDS_TEST_DATABASE_URL to a disposable Postgres (see conformance/README.md); \
         never an existing molds database",
    )
}

fn managed_role_urls(admin_url: &str, app_url: &str) -> ManagedRoleUrls {
    let mut admin = postgres::Client::connect(admin_url, postgres::NoTls).unwrap();
    let installation_id: String = admin
        .query_one(
            "select installation_id from public.molds_installation where singleton",
            &[],
        )
        .unwrap()
        .get(0);
    let parsed: postgres::Config = app_url.parse().unwrap();
    let app_password = std::str::from_utf8(parsed.get_password().unwrap()).unwrap();
    let passwords = molds_store::derive_role_passwords(&installation_id, app_password).unwrap();
    let role_url = |role: &str, password: &str| {
        let mut url = url::Url::parse(app_url).unwrap();
        url.set_username(&name::role_name(&installation_id, role))
            .unwrap();
        url.set_password(Some(password)).unwrap();
        String::from(url)
    };
    ManagedRoleUrls {
        app_url: app_url.to_string(),
        ext_url: role_url("ext", &passwords.ext),
        ro_url: role_url("ro", &passwords.ro),
        installation_id,
    }
}

/// A project name no other test in this binary, and no other test binary
/// sharing the database, will produce: a namespace fixed when the binary first
/// asks, then a sequence number. 14 characters, so a test may append two more
/// within the 16-character project-name bound.
fn unique_project(tag: char) -> String {
    static NAMESPACE: OnceLock<String> = OnceLock::new();
    let namespace = NAMESPACE.get_or_init(|| {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        format!(
            "{}{}",
            base36(millis, 8),
            base36(u64::from(std::process::id()), 2)
        )
    });
    let sequence = NEXT_PROJECT.fetch_add(1, Ordering::Relaxed);
    assert!(sequence < 36_u64.pow(3), "project sequence exhausted");
    format!("{tag}{namespace}{}", base36(sequence, 3))
}

/// The low `width` base-36 digits of `value`, zero padded.
fn base36(mut value: u64, width: usize) -> String {
    let mut digits = vec![b'0'; width];
    for digit in digits.iter_mut().rev() {
        *digit = b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize];
        value /= 36;
    }
    String::from_utf8(digits).unwrap()
}
