use crate::support::{CliTest, molds_command, text};
use molds_contract::name;
use std::net::TcpListener;
use std::process::Command;
use std::time::{Duration, Instant};

fn with_database(base: &str, database: &str) -> String {
    let mut url = url::Url::parse(base).unwrap();
    url.set_path(&format!("/{database}"));
    url.into()
}

#[test]
fn status_reports_external_database_and_environment_selection() {
    let test = CliTest::with_project('z');
    let status = test.assert_success(test.run(&["status", "--json"]));
    let result = &status["result"];
    assert_eq!(result["issues"], serde_json::json!([]));
    assert!(result.get("health").is_none());
    assert!(result.get("recovery_actions").is_none());
    assert_eq!(result["database_reachable"], true);
    assert_eq!(result["supported_public_api_version"], 1);
    assert_eq!(result["compatibility"], "compatible");
    assert_eq!(result["project"], test.project);
    assert_eq!(result["project_source"], "environment");
    assert_eq!(result["database_url_source"], "environment");
    assert_eq!(result["project_readable"], true);
    assert_eq!(result["profile_local"], "built_in");
    assert!(result["binding_file"].is_null());
    assert_eq!(result["extensions_enumerable"], false);
    assert!(!test.working_dir.path().join(".molds-project").exists());
    let human = test.run(&["status"]);
    assert!(human.status.success(), "{}", text(&human.stderr));
    assert!(text(&human.stdout).starts_with("health: healthy\n"));
    assert!(text(&human.stdout).contains("write ready: yes"));
}

#[test]
fn status_reports_explicit_and_inherited_directory_project_sources() {
    let test = CliTest::with_project('y');
    let alternate = format!("{}x", test.project);
    test.store().project_register(&alternate).unwrap();

    let explicit = test.assert_success(test.run(&["status", "--project", &alternate, "--json"]));
    assert_eq!(explicit["result"]["project"], alternate);
    assert_eq!(explicit["result"]["project_source"], "explicit");
    assert_eq!(explicit["result"]["project_readable"], true);

    let binding = test.working_dir.path().join(".molds-project");
    std::fs::write(&binding, format!("{}\n", test.project)).unwrap();
    let nested = tempfile::tempdir_in(test.working_dir.path()).unwrap();
    let directory = test
        .command_in(&["status", "--json"], nested.path())
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    let directory = test.assert_success(directory);
    assert_eq!(directory["result"]["project_source"], "directory");
    assert_eq!(
        directory["result"]["binding_file"],
        binding.canonicalize().unwrap().display().to_string()
    );
}

#[test]
fn status_keeps_partial_facts_for_missing_project_and_unreachable_database() {
    let test = CliTest::with_project('x');
    let missing = test.assert_success(test.run(&["status", "--project", "missing", "--json"]));
    assert_eq!(missing["result"]["project"], "missing");
    assert_eq!(missing["result"]["project_readable"], false);
    assert!(
        missing["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("project_missing"))
    );
    assert!(missing["result"].get("health").is_none());
    assert!(missing["result"].get("recovery_actions").is_none());
    let missing_human = test.run(&["status", "--project", "missing"]);
    assert!(
        missing_human.status.success(),
        "{}",
        text(&missing_human.stderr)
    );
    let missing_human = text(&missing_human.stdout);
    assert!(missing_human.starts_with("health: unhealthy\n"));
    let recovery = missing_human
        .lines()
        .find_map(|line| line.strip_prefix("- project_missing: "))
        .unwrap_or_else(|| panic!("no project_missing recovery line: {missing_human}"));
    assert!(recovery.contains("`molds projects list`"), "{recovery}");
    assert!(
        recovery.contains("`molds projects create <project>`"),
        "{recovery}"
    );

    let invalid =
        test.assert_success(test.run(&["status", "--project", "NOT-A-PROJECT", "--json"]));
    assert_eq!(invalid["result"]["project"], "NOT-A-PROJECT");
    assert_eq!(invalid["result"]["configuration_valid"], false);
    assert!(invalid["result"]["project_readable"].is_null());
    assert!(
        invalid["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("project_invalid"))
    );

    let secret = "status-password-must-not-leak";
    let unreachable = test
        .command(&["status", "--json"])
        .env(
            "MOLDS_DATABASE_URL",
            format!("postgres://user:{secret}@127.0.0.1:1/molds?sslmode=disable"),
        )
        .output()
        .unwrap();
    assert!(
        unreachable.status.success(),
        "{}",
        text(&unreachable.stderr)
    );
    let combined = format!("{}{}", text(&unreachable.stdout), text(&unreachable.stderr));
    assert!(!combined.contains(secret));
    assert!(!combined.contains("postgres://"));
    let unreachable: serde_json::Value = serde_json::from_slice(&unreachable.stdout).unwrap();
    assert_eq!(unreachable["result"]["database_reachable"], false);
    assert_eq!(unreachable["result"]["project"], test.project);
    assert!(
        unreachable["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("database_unreachable"))
    );

    let malformed = test
        .command(&["status", "--json"])
        .env("MOLDS_DATABASE_URL", "postgres://user:secret@[invalid")
        .output()
        .unwrap();
    let malformed = test.assert_success(malformed);
    assert_eq!(malformed["result"]["configuration_valid"], false);
    assert!(malformed["result"]["database_reachable"].is_null());
    assert!(
        malformed["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("configuration_invalid"))
    );
}

#[test]
fn status_reports_a_malformed_binding_without_exposing_it() {
    let test = CliTest::with_project('w');
    let secret = "binding-secret-must-not-leak";
    let binding = test.working_dir.path().join(".molds-project");
    std::fs::write(&binding, format!("{secret}\nextra\n")).unwrap();

    let output = test.run(&["status", "--json"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let combined = format!("{}{}", text(&output.stdout), text(&output.stderr));
    assert!(!combined.contains(secret));
    assert!(!combined.contains("postgres://"));
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["result"]["configuration_valid"], false);
    assert_eq!(status["result"]["database_reachable"], true);
    assert_eq!(
        status["result"]["binding_file"],
        binding.canonicalize().unwrap().display().to_string()
    );
    assert!(
        status["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("binding_invalid"))
    );

    // A planted binding must not redirect the read through a symlink or
    // block the command on a FIFO.
    {
        let valid = test.working_dir.path().join("valid-binding");
        std::fs::write(&valid, format!("{}\n", test.project)).unwrap();
        std::fs::remove_file(&binding).unwrap();
        std::os::unix::fs::symlink(&valid, &binding).unwrap();
        assert_binding_invalid(&test);

        std::fs::remove_file(&binding).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg(&binding)
                .status()
                .unwrap()
                .success()
        );
        assert_binding_invalid(&test);
    }
}

fn assert_binding_invalid(test: &CliTest) {
    let mut child = test
        .command(&["status", "--json"])
        .env_remove("MOLDS_PROJECT")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("status blocked on the binding file");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = test.assert_success(child.wait_with_output().unwrap());
    assert!(
        status["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("binding_invalid"))
    );
}

#[test]
fn status_ignores_obsolete_public_installation_configuration() {
    let test = CliTest::with_project('v');
    let status = test
        .command(&["status", "--json"])
        .env("MOLDS_INSTALLATION_ID", "00000000000000000000000000000000")
        .output()
        .unwrap();
    let status = test.assert_success(status);
    assert_eq!(status["result"]["database_reachable"], true);
    assert_eq!(status["result"]["compatibility"], "compatible");
    assert_eq!(status["result"]["issues"], serde_json::json!([]));
}

#[test]
fn status_distinguishes_missing_and_incompatible_database_schemas() {
    let mut test = CliTest::bare('u');
    let base = test.database_url.clone();
    let database = format!("molds_cli_status_schema_{}", std::process::id());
    let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("drop database if exists {database} with (force)"))
        .unwrap();
    admin
        .batch_execute(&format!("create database {database}"))
        .unwrap();
    test.database_url = with_database(&base, &database);
    test.use_managed_roles();

    // Reachable but never initialized: the state every installation starts
    // in, where status must point at `molds init`.
    let empty = test
        .command(&["status", "--json"])
        .env("MOLDS_DATABASE_URL", &test.database_url)
        .output()
        .unwrap();
    let empty = test.assert_success(empty);
    assert_eq!(empty["result"]["compatibility"], "missing");
    assert_eq!(
        empty["result"]["issues"],
        serde_json::json!(["schema_missing"])
    );

    let initialized = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .output()
        .unwrap();
    let initialized = test.assert_success(initialized);
    let app_url = initialized["result"]["database_url"]
        .as_str()
        .unwrap()
        .to_string();
    test.set_app_url(&app_url);
    let created = test
        .command(&["projects", "create", &test.project, "--json"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{}", text(&created.stderr));

    let mut database_client =
        postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    database_client
        .batch_execute(
            "update public.molds_installation set schema_digest = 'sha256:' || repeat('0', 64)",
        )
        .unwrap();
    let rewritten = test.assert_success(test.run(&["status", "--json"]));
    assert_eq!(rewritten["result"]["compatibility"], "incompatible");
    assert!(
        rewritten["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("schema_incompatible"))
    );
    let gated = test.assert_error(test.run(&["list", "--json"]), 1, "environment");
    let message = gated["message"].as_str().unwrap();
    assert!(
        message.contains("MOLDS_DATABASE_URL from the environment"),
        "{message}"
    );

    drop(database_client);
    let installation_id = &test.role_urls().installation_id;
    admin
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
    for role in ["app", "ext", "ro"] {
        admin
            .batch_execute(&format!(
                "drop role if exists {}",
                name::role_name(installation_id, role)
            ))
            .unwrap();
    }
}

#[test]
fn status_uses_the_read_only_authority_and_needs_no_project() {
    let mut test = CliTest::bare('t');
    let base = test.database_url.clone();
    let database = format!("molds_cli_status_managed_{}", std::process::id());
    let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("drop database if exists {database} with (force)"))
        .unwrap();
    admin
        .batch_execute(&format!("create database {database}"))
        .unwrap();
    test.database_url = with_database(&base, &database);
    test.use_managed_roles();

    let initialized = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .output()
        .unwrap();
    let initialized = test.assert_success(initialized);
    let app_url = initialized["result"]["database_url"]
        .as_str()
        .unwrap()
        .to_string();
    test.set_app_url(&app_url);
    let status = test
        .command(&["status", "--json"])
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    let status = test.assert_success(status);
    assert_eq!(status["result"]["issues"], serde_json::json!([]));
    assert!(status["result"]["project"].is_null());
    assert!(status["result"]["project_source"].is_null());
    assert!(status["result"]["project_readable"].is_null());

    let wrong_authority = test
        .command(&["status", "--json"])
        .env("MOLDS_DATABASE_URL", &test.database_url)
        .output()
        .unwrap();
    let wrong_authority = test.assert_success(wrong_authority);
    assert!(
        wrong_authority["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("authority_mismatch"))
    );

    // An authority that cannot connect for a reason other than its
    // credential is a reachability fact, not drift for `init` to repair.
    let read_only = name::role_name(&test.role_urls().installation_id, "ro");
    admin
        .batch_execute(&format!("alter role {read_only} connection limit 0"))
        .unwrap();
    let refused = test.assert_success(test.command(&["status", "--json"]).output().unwrap());
    assert_eq!(
        refused["result"]["issues"],
        serde_json::json!(["database_unreachable"]),
        "{refused}"
    );
    assert!(refused["result"]["managed_roles_valid"].is_null());
    admin
        .batch_execute(&format!("alter role {read_only} connection limit -1"))
        .unwrap();

    // So is a database that refuses every connection, whatever SQLSTATE
    // the refusal carries.
    admin
        .batch_execute(&format!(
            "alter database {database} allow_connections false"
        ))
        .unwrap();
    let closed = test.assert_success(test.command(&["status", "--json"]).output().unwrap());
    assert_eq!(
        closed["result"]["issues"],
        serde_json::json!(["database_unreachable"]),
        "{closed}"
    );
    assert_eq!(closed["result"]["database_reachable"], false);
    admin
        .batch_execute(&format!("alter database {database} allow_connections true"))
        .unwrap();

    // A managed role sitting on a project write lock fails every writer
    // behind it. The holder must be named, or the operator has nothing to
    // act on.
    let mut holder = postgres::Client::connect(&test.role_urls().app_url, postgres::NoTls).unwrap();
    holder
        .execute(
            "select pg_advisory_lock($1, 1)",
            &[&molds_store::schema::PROJECT_LOCK_CLASS],
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(
        molds_store::schema::LOCK_WAIT_TIMEOUT_MS + 1_000,
    ));
    let stalled = test.assert_success(test.command(&["status", "--json"]).output().unwrap());
    assert!(
        stalled["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("write_lock_held")),
        "{stalled}"
    );
    drop(holder);

    let installation_id = test.role_urls().installation_id.clone();
    let mut target_admin = postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    target_admin
        .batch_execute(&format!(
            "revoke insert on public.molds from {};
             revoke execute on function api_v1.emit(text,text,jsonb,text,text) from {}",
            name::role_name(&installation_id, "app"),
            name::role_name(&installation_id, "ext")
        ))
        .unwrap();
    let drift = test.command(&["status", "--json"]).output().unwrap();
    let drift = test.assert_success(drift);
    assert_eq!(drift["result"]["managed_roles_valid"], false);
    assert!(
        drift["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("authority_mismatch"))
    );
    // A statement that fails on a working connection for any other reason
    // leaves the database reachable and unreadable.
    let schema_view: String = target_admin
        .query_one("select pg_get_viewdef('api_v1.schema'::regclass)", &[])
        .unwrap()
        .get(0);
    let schema_view = schema_view.trim_end_matches(';');
    target_admin
        .batch_execute(&format!(
            "create or replace view api_v1.schema as
             select * from ({schema_view}) intact where 1 / (select 0) = 1"
        ))
        .unwrap();
    let failing = test.assert_success(test.command(&["status", "--json"]).output().unwrap());
    assert_eq!(
        failing["result"]["issues"],
        serde_json::json!(["database_unreadable"]),
        "{failing}"
    );
    assert_eq!(failing["result"]["database_reachable"], true);
    target_admin
        .batch_execute(&format!(
            "create or replace view api_v1.schema as {schema_view}"
        ))
        .unwrap();
    // A privilege the first app probe itself needs is the same kind of
    // fact: the authority is wrong, not the database unreadable.
    target_admin
        .batch_execute(&format!(
            "revoke select on api_v1.schema from {}",
            name::role_name(&installation_id, "app")
        ))
        .unwrap();
    let denied = test.assert_success(test.command(&["status", "--json"]).output().unwrap());
    assert_eq!(
        denied["result"]["issues"],
        serde_json::json!(["authority_mismatch"]),
        "{denied}"
    );
    assert_eq!(denied["result"]["managed_roles_valid"], false);
    admin
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
    for role in ["app", "ext", "ro"] {
        admin
            .batch_execute(&format!(
                "drop role if exists {}",
                name::role_name(&installation_id, role)
            ))
            .unwrap();
    }
}

#[test]
fn a_stalled_server_cannot_hold_status_or_an_ordinary_command() {
    let test = CliTest::with_project('h');
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    // The server accepts and then says nothing until the test is done, so
    // only the client's own bound can end the probe.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (_connection, _) = listener.accept().unwrap();
        let _ = held.recv();
    });
    // The server never answers, so a command without its own bound would
    // wait forever. The watchdog ends that child instead of hanging the suite.
    let run_stalled = |args: &[&str]| {
        let started = Instant::now();
        let mut child = test
            .command(args)
            .env(
                "MOLDS_DATABASE_URL",
                format!("postgres://stall:stall@127.0.0.1:{port}/molds?sslmode=disable"),
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let watchdog = started + Duration::from_secs(60);
        let mut bounded = true;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= watchdog {
                let _ = child.kill();
                bounded = false;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(bounded, "{args:?} waited on a stalled server");
        child.wait_with_output().unwrap()
    };
    let output = run_stalled(&["status", "--json"]);
    // Nothing accepts this connection: the kernel completes the TCP
    // handshake from the listen backlog, and the startup message is never
    // answered.
    let listed = run_stalled(&["list", "--json"]);
    let listed = test.assert_error(listed, 1, "environment");
    let message = listed["message"].as_str().unwrap();
    assert!(message.contains("MOLDS_DATABASE_URL"), "{message}");
    drop(release);
    server.join().unwrap();
    let status = test.assert_success(output);
    assert_eq!(status["result"]["database_reachable"], false);
    assert!(status["result"]["managed_roles_valid"].is_null());
    assert!(
        status["result"]["issues"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("database_unreachable"))
    );
}

#[test]
fn status_without_database_configuration_returns_an_aggregate_result() {
    let home = tempfile::tempdir().unwrap();
    let working_dir = tempfile::tempdir().unwrap();
    let output = molds_command()
        .args(["status", "--project", "work", "--json"])
        .current_dir(working_dir.path())
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    let status: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["result"]["configuration_valid"], false);
    assert_eq!(status["result"]["project"], "work");
    assert_eq!(status["result"]["project_source"], "explicit");
    assert_eq!(
        status["result"]["issues"],
        serde_json::json!(["configuration_invalid"])
    );

    let unresolved = molds_command()
        .args(["status", "--json"])
        .current_dir(working_dir.path())
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(unresolved.status.success(), "{}", text(&unresolved.stderr));
    let unresolved: serde_json::Value = serde_json::from_slice(&unresolved.stdout).unwrap();
    assert!(unresolved["result"]["database_reachable"].is_null());
    assert!(unresolved["result"]["database_url_source"].is_null());
    assert_eq!(
        unresolved["result"]["issues"],
        serde_json::json!(["configuration_invalid"])
    );

    let old = working_dir.path().join(".molds");
    std::fs::create_dir(&old).unwrap();
    std::fs::write(old.join("config"), "project = 'ignored'\n").unwrap();
    std::fs::write(working_dir.path().join(".molds-project"), "directory\n").unwrap();
    let directory = molds_command()
        .args(["status", "--json"])
        .current_dir(working_dir.path())
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(directory.status.success(), "{}", text(&directory.stderr));
    let directory: serde_json::Value = serde_json::from_slice(&directory.stdout).unwrap();
    assert_eq!(directory["result"]["project"], "directory");
    assert_eq!(directory["result"]["project_source"], "directory");
    assert_eq!(
        directory["result"]["issues"],
        serde_json::json!(["configuration_invalid"])
    );
}

/// A stale `MOLDS_DATABASE_URL` silently overrides the credential file, so
/// status and every failure a wrong URL causes say which one was used.
#[test]
fn status_and_unreachable_database_errors_name_the_database_url_source() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let working_dir = tempfile::tempdir().unwrap();
    let config_dir = home.path().join(name::CONFIG_DOT_DIR);
    std::fs::create_dir(&config_dir).unwrap();
    let file = config_dir.join(name::DATABASE_URL_FILE);
    let secret = "source-password-must-not-leak";
    std::fs::write(
        &file,
        format!("postgres://user:{secret}@127.0.0.1:1/molds?sslmode=disable\n"),
    )
    .unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let run = |args: &[&str], database_url: Option<&str>| {
        let mut command = molds_command();
        command
            .args(args)
            .current_dir(working_dir.path())
            .env("HOME", home.path())
            .env("MOLDS_PROJECT", "work");
        if let Some(url) = database_url {
            command.env("MOLDS_DATABASE_URL", url);
        }
        command.output().unwrap()
    };
    let environment_url = format!("postgres://user:{secret}@127.0.0.1:2/molds?sslmode=disable");
    for (database_url, source, named) in [
        (None, "credential_file", "~/.molds/database-url"),
        (
            Some(environment_url.as_str()),
            "environment",
            "MOLDS_DATABASE_URL",
        ),
    ] {
        let status = run(&["status", "--json"], database_url);
        assert!(status.status.success(), "{}", text(&status.stderr));
        assert!(!text(&status.stdout).contains(secret));
        let status: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
        assert_eq!(status["result"]["database_url_source"], source);
        assert_eq!(status["result"]["database_reachable"], false);

        // Active-profile docs connect outside the ordinary command dispatch.
        for args in [
            &["list", "--json"][..],
            &["docs", "missing-profile-topic", "--json"],
        ] {
            let failed = run(args, database_url);
            assert_eq!(failed.status.code(), Some(1), "{args:?}");
            let error: serde_json::Value = serde_json::from_slice(&failed.stderr).unwrap();
            assert_eq!(error["error"], "environment");
            let message = error["message"].as_str().unwrap();
            assert!(message.contains(named), "{args:?}: {message}");
            assert!(!message.contains(secret), "{message}");
        }
    }
}
