use crate::support::{CliTest, command_without_molds_environment, text};
use molds_contract::name;
use molds_store::Store;
use serde_json::Value;
use std::process::Stdio;

fn with_database(base: &str, database: &str) -> String {
    let mut url = url::Url::parse(base).unwrap();
    url.set_path(&format!("/{database}"));
    url.into()
}

fn dedicated_database(tag: char, label: &str) -> (CliTest, postgres::Client, String) {
    let mut test = CliTest::bare(tag);
    let base = test.database_url.clone();
    let database = format!("molds_cli_{label}_{}", std::process::id());
    let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("drop database if exists {database} with (force)"))
        .unwrap();
    admin
        .batch_execute(&format!("create database {database}"))
        .unwrap();
    test.database_url = with_database(&base, &database);
    (test, admin, database)
}

fn remove_database(admin: &mut postgres::Client, database: &str, installation_id: &str) {
    admin
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
    drop_managed_roles(admin, installation_id);
}

#[test]
fn external_init_prepares_the_database_without_creating_a_project() {
    let (mut test, mut admin, database) = dedicated_database('i', "no_project");
    let output = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    let initialized = test.assert_success(output);
    let app_url = initialized["result"]["database_url"]
        .as_str()
        .expect("fresh init returns app URL")
        .to_string();
    let app_password = url::Url::parse(&app_url)
        .unwrap()
        .password()
        .unwrap()
        .to_string();
    assert_eq!(app_password.len(), 64);
    assert!(
        app_password
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    test.set_app_url(&app_url);
    assert!(!test.working_dir.path().join(".molds-project").exists());

    let projects = test
        .command(&["projects", "list", "--json"])
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    let projects = test.assert_success(projects);
    assert!(projects["result"].as_array().unwrap().is_empty());

    let created = test
        .command(&["projects", "create", "work", "--json"])
        .output()
        .unwrap();
    assert_eq!(test.assert_success(created)["result"]["project"], "work");
    let installation_id = test.role_urls().installation_id.clone();
    remove_database(&mut admin, &database, &installation_id);
}

#[test]
fn fresh_human_init_prints_a_copy_pasteable_export() {
    let (test, mut admin, database) = dedicated_database('h', "human");
    let output = test
        .command(&["init"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(output.stderr.is_empty());
    let stdout = text(&output.stdout);
    let lines = stdout.lines().collect::<Vec<_>>();
    assert!(lines[0].starts_with("export MOLDS_DATABASE_URL='postgres"));
    assert!(lines[0].ends_with('\''));

    let mut shell = command_without_molds_environment("sh")
        .arg("-s")
        .current_dir(test.working_dir.path())
        .env("MOLDS_BIN", env!("CARGO_BIN_EXE_molds"))
        .env("MOLDS_ACTOR", "cli-test")
        .env("XDG_CONFIG_HOME", test.config_home.path())
        .env("HOME", test.home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    writeln!(
        shell.stdin.as_mut().unwrap(),
        "{}\nexec \"$MOLDS_BIN\" projects create work --json",
        lines[0]
    )
    .unwrap();
    let created = shell.wait_with_output().unwrap();
    assert!(created.status.success(), "{}", text(&created.stderr));
    let created: Value = serde_json::from_slice(&created.stdout).unwrap();
    assert_eq!(created["result"]["project"], "work");

    let installation_id: String = postgres::Client::connect(&test.database_url, postgres::NoTls)
        .unwrap()
        .query_one(
            "select installation_id from public.molds_installation where singleton",
            &[],
        )
        .unwrap()
        .get(0);
    remove_database(&mut admin, &database, &installation_id);
}

#[test]
fn database_url_does_not_substitute_for_admin_authority() {
    let test = CliTest::bare('d');
    let output = test.run(&["init", "--json"]);
    let error = test.assert_error(output, 1, "environment");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("MOLDS_ADMIN_URL"), "{message}");
    // An app URL names the database to initialize, so it never falls back to
    // creating a local PostgreSQL.
    assert!(!test.home.path().join(".molds/postgres").exists());
}

#[test]
fn external_init_is_repeatable_and_admin_credentials_stay_external() {
    let (mut test, mut admin, database) = dedicated_database('r', "repeat");
    let first_output = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    let first = test.assert_success(first_output);
    let app_url = first["result"]["database_url"]
        .as_str()
        .unwrap()
        .to_string();
    let missing_app = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .output()
        .unwrap();
    let error = test.assert_error(missing_app, 1, "environment");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("managed roles already exist")
    );
    test.set_app_url(&app_url);
    // Only the app URL may be adopted: role passwords derive from its
    // password, so another role's URL must not re-key the managed roles. The
    // repeat init below proves all three still authenticate.
    let foreign_role = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env("MOLDS_DATABASE_URL", &test.role_urls().ro_url)
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    test.assert_error(foreign_role, 1, "environment");
    // Neither may an app URL with the wrong password, which would re-derive
    // the ext and read-only passwords from a secret nobody holds.
    let mut wrong_password = url::Url::parse(&app_url).unwrap();
    wrong_password
        .set_password(Some("not-the-password"))
        .unwrap();
    let mistyped = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env("MOLDS_DATABASE_URL", wrong_password.as_str())
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    test.assert_error(mistyped, 1, "environment");
    // The correct URL reconciles even when the grants it normally reads
    // its own identity through are among the drift to repair.
    let app_role = molds_contract::name::role_name(&test.role_urls().installation_id, "app");
    postgres::Client::connect(&test.database_url, postgres::NoTls)
        .unwrap()
        .batch_execute(&format!("revoke usage on schema api_v1 from {app_role}"))
        .unwrap();
    let second_output = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    let second = test.assert_success(second_output);
    assert!(second["result"]["database_url"].is_null());
    remove_database(&mut admin, &database, &test.role_urls().installation_id);
}

#[test]
fn credential_reset_replaces_the_app_url_and_keeps_data() {
    let (mut test, mut admin, database) = dedicated_database('c', "reset");
    let initialized = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .output()
        .unwrap();
    let initialized = test.assert_success(initialized);
    let old_url = initialized["result"]["database_url"]
        .as_str()
        .unwrap()
        .to_string();
    test.set_app_url(&old_url);
    test.assert_success(test.run(&["projects", "create", "work", "--json"]));
    // A session opened with the credential about to be replaced.
    let mut open_session = postgres::Client::connect(&old_url, postgres::NoTls).unwrap();

    let reset = test
        .command(&["init", "--reset-credentials", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .output()
        .unwrap();
    let reset = test.assert_success(reset);
    let new_url = reset["result"]["database_url"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(new_url, old_url);
    assert!(!test.run(&["projects", "list", "--json"]).status.success());
    // PostgreSQL checks a password only at login, so the reset itself must
    // end what the old credential already holds.
    assert!(open_session.batch_execute("select 1").is_err());
    // The server answers and refuses the login: a credential fact, with the
    // credential recovery, not an unreachable database.
    let refused = test.assert_success(test.run(&["status", "--json"]));
    assert_eq!(
        refused["result"]["issues"],
        serde_json::json!(["authority_mismatch"]),
        "{refused}"
    );
    assert_eq!(refused["result"]["database_reachable"], true);

    test.set_app_url(&new_url);
    let projects = test.assert_success(test.run(&["projects", "list", "--json"]));
    assert_eq!(projects["result"][0], "work");
    let installation_id = test.role_urls().installation_id.clone();
    remove_database(&mut admin, &database, &installation_id);
}

#[test]
fn concurrent_fresh_initializers_have_one_credential_winner() {
    let (test, mut admin, database) = dedicated_database('w', "concurrent");
    let spawn = || {
        test.command(&["init", "--json"])
            .env("MOLDS_ADMIN_URL", &test.database_url)
            .env_remove("MOLDS_DATABASE_URL")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let first = spawn();
    let second = spawn();
    let outputs = [
        first.wait_with_output().unwrap(),
        second.wait_with_output().unwrap(),
    ];
    assert_eq!(
        outputs
            .iter()
            .filter(|output| output.status.success())
            .count(),
        1
    );
    let winner = outputs
        .iter()
        .find(|output| output.status.success())
        .unwrap();
    let winner: Value = serde_json::from_slice(&winner.stdout).unwrap();
    assert!(winner["result"]["database_url"].is_string());
    let loser = outputs
        .iter()
        .find(|output| !output.status.success())
        .unwrap();
    // The loser fails on the existing roles; one credential winner is the
    // invariant.
    assert!(loser.stdout.is_empty());
    assert_eq!(loser.status.code(), Some(1));

    let installation_id: String = postgres::Client::connect(&test.database_url, postgres::NoTls)
        .unwrap()
        .query_one(
            "select installation_id from public.molds_installation where singleton",
            &[],
        )
        .unwrap()
        .get(0);
    remove_database(&mut admin, &database, &installation_id);
}

#[test]
fn partial_managed_roles_require_and_accept_explicit_reset() {
    let (test, mut admin, database) = dedicated_database('p', "partial");
    let mut store = Store::connect(&test.database_url, "partial-test").unwrap();
    store.schema_install().unwrap();
    let installation_id = store.installation_id().unwrap();
    drop(store);
    admin
        .batch_execute(&format!(
            "create role {} login password 'partial-test-password'",
            name::role_name(installation_id.as_str(), "app")
        ))
        .unwrap();

    let refused = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .output()
        .unwrap();
    let refused = test.assert_error(refused, 1, "environment");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("managed roles are only partially provisioned")
    );
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("--reset-credentials")
    );

    let reset = test
        .command(&["init", "--reset-credentials", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .output()
        .unwrap();
    let reset = test.assert_success(reset);
    assert!(reset["result"]["database_url"].is_string());

    remove_database(&mut admin, &database, installation_id.as_str());
}

#[test]
fn shared_database_is_refused_unless_explicitly_allowed() {
    let mut test = CliTest::bare('s');
    let base = test.database_url.clone();
    let database = format!("molds_cli_shared_{}", std::process::id());
    let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("drop database if exists {database} with (force)"))
        .unwrap();
    admin
        .batch_execute(&format!("create database {database}"))
        .unwrap();
    test.database_url = with_database(&base, &database);
    let mut tenant = postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    tenant
        .batch_execute(
            "create table public.other_app_orders (id integer primary key);
             create schema billing;
             create table billing.invoices (id integer primary key)",
        )
        .unwrap();

    let refused = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .output()
        .unwrap();
    let error = test.assert_error(refused, 2, "invalid");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("public.other_app_orders"), "{message}");
    assert!(message.contains("billing.invoices"), "{message}");
    assert!(message.contains("--allow-shared-database"), "{message}");
    assert!(
        !tenant
            .query_one("select to_regclass('public.projects') is not null", &[])
            .unwrap()
            .get::<_, bool>(0)
    );

    let allowed = test
        .command(&["init", "--allow-shared-database", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .output()
        .unwrap();
    let allowed = test.assert_success(allowed);

    let app_url = allowed["result"]["database_url"].as_str().unwrap();
    test.set_app_url(app_url);
    let installation_id = installation_id_of(&test);
    drop(tenant);
    admin
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
    drop_managed_roles(&mut admin, &installation_id);
}

#[test]
fn incompatible_schema_is_actionable_and_preserved() {
    let mut test = CliTest::bare('x');
    let base = test.database_url.clone();
    let database = format!("molds_cli_legacy_{}", std::process::id());
    let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("drop database if exists {database} with (force)"))
        .unwrap();
    admin
        .batch_execute(&format!("create database {database}"))
        .unwrap();
    test.database_url = with_database(&base, &database);

    let mut legacy = postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    legacy
        .batch_execute(
            "create schema api_v1;
             create view api_v1.schema as
                 select 1 as schema_version,
                        'sha256:' || repeat('0', 64) as schema_digest,
                        repeat('0', 32) as installation_id;
             create table mold_records (sentinel text primary key);
             insert into mold_records (sentinel) values ('keep-me')",
        )
        .unwrap();

    // The recreate diagnosis wins over the shared-database refusal that the
    // foreign table would otherwise earn.
    let output = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .env_remove("MOLDS_DATABASE_URL")
        .output()
        .unwrap();
    let error = test.assert_error(output, 1, "environment");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("incompatible"), "{message}");
    assert_eq!(
        legacy
            .query_one("select sentinel from mold_records", &[])
            .unwrap()
            .get::<_, String>(0),
        "keep-me"
    );
    assert!(
        !legacy
            .query_one("select to_regclass('public.projects') is not null", &[])
            .unwrap()
            .get::<_, bool>(0)
    );
    drop(legacy);
    admin
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
}

fn installation_id_of(test: &CliTest) -> String {
    test.role_urls().installation_id.clone()
}

fn drop_managed_roles(admin: &mut postgres::Client, installation_id: &str) {
    for role in ["app", "ext", "ro"] {
        admin
            .batch_execute(&format!(
                "drop role if exists {}",
                name::role_name(installation_id, role)
            ))
            .unwrap();
    }
}
