use crate::support::{CliTest, text};

#[test]
fn extension_commands_read_with_ext_authority() {
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('q');
    test.assert_success(test.run(&["create", "Extension read", "--json"]));
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-queryprobe");
    std::fs::write(
        &extension,
        "#!/bin/sh\nset -eu\ntest -z \"${MOLDS_RO_URL-}${MOLDS_ADMIN_URL-}\"\nexec \"$MOLDS_BIN\" \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();
    let run = |args: &[&str]| {
        test.command(args)
            .env("PATH", &joined_path)
            .output()
            .unwrap()
    };
    let query = format!(
        "select current_user as principal, current_setting('transaction_read_only') as read_only, \
         pg_backend_pid() as pid, \
         (select count(*) from api_v1.molds where project = '{}') as molds, \
         (select count(*) from api_v1.edges where project = '{}') as edges",
        test.project, test.project
    );
    let ext_role = molds_contract::name::role_name(&test.role_urls().installation_id, "ext");
    let assert_row = |row: &Value| {
        assert_eq!(row["principal"], ext_role);
        assert_eq!(row["read_only"], "on");
        assert_eq!(row["molds"], 1);
        assert_eq!(row["edges"], 0);
    };
    let sql = test.assert_success(run(&["queryprobe", "sql", &query, "--json"]));
    assert_row(&sql["result"]["rows"][0]);

    let group = json!({"queries": [{"name": "probe", "sql": query}]}).to_string();
    let queries = path_bin.path().join("queries.json");
    std::fs::write(&queries, &group).unwrap();
    let read = test.assert_success(run(&[
        "queryprobe",
        "read",
        "--file",
        queries.to_str().unwrap(),
        "--json",
    ]));
    assert_row(&read["result"]["results"][0]["rows"][0]);

    for query in [
        "select * from public.molds".to_string(),
        format!(
            "select * from api_v1.emit('{}', 'ext.probe.forbidden', '{{}}', 'probe')",
            test.project
        ),
    ] {
        assert!(
            !run(&["queryprobe", "sql", &query, "--json"])
                .status
                .success()
        );
        std::fs::write(
            &queries,
            json!({"queries": [{"name": "forbidden", "sql": query}]}).to_string(),
        )
        .unwrap();
        assert!(
            !run(&[
                "queryprobe",
                "read",
                "--file",
                queries.to_str().unwrap(),
                "--json"
            ])
            .status
            .success()
        );
    }

    let frames = [
        json!({"id":"1", "argv":["sql", query]}),
        json!({"id":"2", "argv":["list"]}),
        json!({"id":"3", "argv":["read", "--stdin"], "stdin":group}),
        json!({"id":"4", "argv":["events", "emit", "ext.probe.allowed", "{}"]}),
        json!({"id":"5", "argv":["sql", query]}),
    ];
    let input = path_bin.path().join("session.jsonl");
    std::fs::write(&input, frames.map(|frame| format!("{frame}\n")).concat()).unwrap();
    let output = test
        .command(&["queryprobe", "session"])
        .env("PATH", &joined_path)
        .stdin(std::fs::File::open(input).unwrap())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    let responses: Vec<Value> = text(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 5);
    for response in &responses {
        assert_eq!(response["exit_code"], 0, "{response}");
    }
    let first = &responses[0]["envelope"]["result"]["rows"][0];
    for row in [
        first,
        &responses[2]["envelope"]["result"]["results"][0]["rows"][0],
        &responses[4]["envelope"]["result"]["rows"][0],
    ] {
        assert_row(row);
        assert_eq!(row["pid"], first["pid"]);
    }
}

#[test]
fn extension_commands_cross_the_external_boundary() {
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('x');
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-hello");
    std::fs::write(
        &extension,
        "#!/bin/sh\nset -eu\ntest -n \"${MOLDS_EXT_URL-}\"\ntest -z \"${MOLDS_ADMIN_URL-}\"\ntest -z \"${MOLDS_RO_URL-}\"\ntest -n \"${MOLDS_DATABASE_URL-}\"\ntest -n \"${MOLDS_PROFILES_DIR-}\"\nprintf '%s\\t%s\\n%s\\n' \"$MOLDS_PROJECT\" \"$*\" \"$MOLDS_EXTENSION_STATE_DIR\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();
    // An extension is handed the app credential, so the caller's current
    // directory is never searched, however PATH names it.
    // The lookup fails before anything is run, so PATH holds only what is
    // under test: no inherited directory can supply a `molds-hello`.
    let relative_path = format!("{}:.:", test.working_dir.path().display());
    let from_cwd = test
        .command_in(&["hello", "--json"], path_bin.path())
        .env("PATH", relative_path)
        .output()
        .unwrap();
    test.assert_error(from_cwd, 2, "invalid");
    let external = test
        .command(&["hello", "argument", "--json"])
        .env("PATH", joined_path)
        .output()
        .unwrap();
    assert!(external.status.success(), "{}", text(&external.stderr));
    let stdout = text(&external.stdout);
    let (first, state_dir) = stdout.trim_end().split_once('\n').unwrap();
    assert_eq!(first, format!("{}\targument --json", test.project));
    // Extension state must outlive the command, so it lives under the
    // caller's home, not the throwaway HOME the extension runs with.
    assert!(
        std::path::Path::new(state_dir).starts_with(test.home.path()),
        "{state_dir}"
    );
}

#[test]
fn extension_commands_pin_explicit_project_for_recursive_molds() {
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('r');
    let other = format!("{}x", test.project);
    test.store().project_register(&other).unwrap();
    std::fs::write(
        test.working_dir.path().join(".molds-project"),
        format!("{}\n", test.project),
    )
    .unwrap();
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-projectprobe");
    std::fs::write(
        &extension,
        "#!/bin/sh\nset -eu\n\"$MOLDS_BIN\" status --json\n",
    )
    .unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();
    let output = test
        .command(&["projectprobe", "--project", &other])
        .env("PATH", joined_path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    let nested: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(nested["result"]["project"], other);
    assert_eq!(nested["result"]["project_source"], "environment");
}

#[test]
fn extension_commands_receive_standard_input() {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let test = CliTest::with_project('i');
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-input");
    std::fs::write(
        &extension,
        "#!/bin/sh\nset -eu\nIFS= read -r value\nprintf '%s\\n' \"$value\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();
    let mut child = test
        .command(&["input"])
        .env("PATH", joined_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"from parent\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "from parent\n");
}

#[test]
fn long_running_extension_commands_stream_both_output_channels() {
    use std::io::{BufRead, BufReader, Read};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;

    let test = CliTest::with_project('s');
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-stream");
    std::fs::write(
        &extension,
        "#!/bin/sh\nprintf 'ready\\n'\nprintf 'warning\\n' >&2\nwhile ! test -e \"$TEST_STREAM_RELEASE\"; do sleep 0.05; done\nprintf 'done\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();
    let release = path_bin.path().join("release");
    let mut child = test
        .command(&["stream"])
        .env("PATH", joined_path)
        .env("TEST_STREAM_RELEASE", &release)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let (stdout_sender, stdout_receiver) = mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let stdout_reader = std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        stdout_sender.send(first.clone()).unwrap();
        reader.read_to_string(&mut first).unwrap();
        first
    });
    let (stderr_sender, stderr_receiver) = mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    let stderr_reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(stderr).read_line(&mut line).unwrap();
        stderr_sender.send(line).unwrap();
    });

    // The extension blocks until released, so both first lines can only
    // arrive while it is still running. The ceiling covers the whole molds
    // startup under full parallel-suite load.
    let stdout_first = stdout_receiver.recv_timeout(Duration::from_secs(20));
    let stderr_first = stderr_receiver.recv_timeout(Duration::from_secs(20));
    // Release and reap before any assertion: a panic would remove the release
    // file with its directory and leave the extension looping forever.
    std::fs::write(&release, "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let status = child.wait().unwrap();
    let stdout_all = stdout_reader.join();
    let _ = stderr_reader.join();

    assert_eq!(stdout_first.unwrap(), "ready\n");
    assert_eq!(stderr_first.unwrap(), "warning\n");
    assert!(status.success());
    assert_eq!(stdout_all.unwrap(), "ready\ndone\n");
}

#[test]
fn extension_command_exit_and_signal_statuses_are_propagated() {
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('e');
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-exitprobe");
    std::fs::write(
        &extension,
        "#!/bin/sh\ncase \"$1\" in exit) exit 17 ;; signal) kill -TERM $$ ;; esac\n",
    )
    .unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();

    let exited = test
        .command(&["exitprobe", "exit"])
        .env("PATH", &joined_path)
        .output()
        .unwrap();
    assert_eq!(exited.status.code(), Some(17));
    let signaled = test
        .command(&["exitprobe", "signal"])
        .env("PATH", joined_path)
        .output()
        .unwrap();
    assert_eq!(signaled.status.code(), Some(143));
}

#[test]
fn parent_termination_signal_is_forwarded_to_the_extension_command() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let test = CliTest::with_project('t');
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-signalprobe");
    let ready = path_bin.path().join("ready");
    let received = path_bin.path().join("received");
    std::fs::write(
        &extension,
        "#!/bin/sh\ntrap 'printf received >\"$TEST_SIGNAL_RECEIVED\"; exit 42' TERM\nprintf ready >\"$TEST_SIGNAL_READY\"\nwhile :; do sleep 0.05; done\n",
    )
    .unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();
    let mut parent = test
        .command(&["signalprobe"])
        .env("PATH", joined_path)
        .env("TEST_SIGNAL_READY", &ready)
        .env("TEST_SIGNAL_RECEIVED", &received)
        .spawn()
        .unwrap();

    // Generous ceiling: this waits out the whole molds startup under full
    // parallel-suite load, and a passing run never sleeps it through.
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ready.exists(), "extension did not become ready");
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &parent.id().to_string()])
            .status()
            .unwrap()
            .success()
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = parent.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            parent.kill().unwrap();
            parent.wait().unwrap();
            panic!("molds did not exit after forwarding SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(status.code(), Some(42));
    assert_eq!(std::fs::read_to_string(received).unwrap(), "received");
}

/// The README's example is a `molds-ready` PATH extension that calls
/// `molds sql`; installing the published script and running `molds ready`
/// must print the README's queue before and after the blocker closes.
#[test]
fn readme_ready_extension_runs_as_published() {
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('y');
    let readme = include_str!("../../../../README.md");
    let (_, rest) = readme.split_once("```sh\n#!/bin/sh\n").unwrap();
    let (body, _) = rest.split_once("```\n").unwrap();
    let path_bin = tempfile::tempdir().unwrap();
    let script = path_bin.path().join("molds-ready");
    std::fs::write(&script, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    // The script calls `molds` by name, so the binary under test joins PATH.
    let molds_dir = std::path::Path::new(env!("CARGO_BIN_EXE_molds"))
        .parent()
        .unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        [path_bin.path(), molds_dir]
            .into_iter()
            .map(std::path::Path::to_path_buf)
            .chain(std::env::split_paths(&old_path)),
    )
    .unwrap();
    let ready = || {
        let output = test
            .command(&["ready"])
            .env("PATH", &joined_path)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output.stderr));
        text(&output.stdout)
    };

    let first = format!("{}-1", test.project);
    let second = format!("{}-2", test.project);
    test.assert_success(test.run(&["create", "add dark mode", "--json"]));
    test.assert_success(test.run(&["create", "ship the settings redesign", "--json"]));
    test.assert_success(test.run(&["edge", "add", &second, "blocked-by", &first, "--json"]));
    // Matching sequence numbers in another project must not affect this queue.
    let other = CliTest::with_project('z');
    other.assert_success(other.run(&["create", "other first mold", "--json"]));
    other.assert_success(other.run(&["create", "other second mold", "--json"]));
    other.assert_success(other.run(&[
        "edge",
        "add",
        &format!("{}-1", other.project),
        "blocked-by",
        &format!("{}-2", other.project),
        "--json",
    ]));
    assert_eq!(
        ready(),
        format!("{{\"id\":\"{first}\",\"title\":\"add dark mode\"}}\n")
    );
    test.assert_success(test.run(&["state", &first, "closed", "--base-revision", "1", "--json"]));
    assert_eq!(
        ready(),
        format!("{{\"id\":\"{second}\",\"title\":\"ship the settings redesign\"}}\n")
    );
}

#[test]
fn unknown_commands_are_named_without_a_selected_project() {
    let test = CliTest::with_project('u');
    let external = test
        .command(&["definitelynotaverb"])
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    assert_eq!(external.status.code(), Some(2));
    let stderr = text(&external.stderr);
    assert!(stderr.contains("unknown command"), "{stderr}");
    assert!(!stderr.contains("no project selected"), "{stderr}");
}

#[test]
fn installed_extension_commands_still_require_a_selected_project() {
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('q');
    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-needsproject");
    std::fs::write(&extension, "#!/bin/sh\nprintf 'external\\n'\n").unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();

    let external = test
        .command(&["needsproject"])
        .env("PATH", joined_path)
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    assert_eq!(external.status.code(), Some(2));
    assert!(
        text(&external.stderr).contains("no project selected"),
        "{}",
        text(&external.stderr)
    );
}

#[test]
fn obsolete_repository_commands_are_inert() {
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('p');
    let repo = tempfile::tempdir().unwrap();
    let repo_dot = repo.path().join(".molds");
    let repo_bin = repo_dot.join("bin");
    std::fs::create_dir_all(&repo_bin).unwrap();
    let extension = repo_bin.join("molds-choose");
    std::fs::write(&extension, "#!/bin/sh\nprintf 'external\\n'\n").unwrap();
    std::fs::set_permissions(&extension, std::fs::Permissions::from_mode(0o700)).unwrap();

    let external = test.run_in(&["choose"], repo.path());
    assert_eq!(external.status.code(), Some(2));
    assert!(text(&external.stderr).contains("unknown command"));
}

#[test]
fn extension_started_write_profile_command_and_audit_hand_children_documented_roles() {
    use serde_json::Value;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('c');
    let dir = test.working_dir.path();
    let capture = dir.join("capture");
    fs::create_dir_all(&capture).unwrap();
    let cap = capture.display();

    // Install a profile with pre-write hook, post-write hook, auditor, and a
    // profile command. Each child records the exact URLs it received and runs
    // nested molds reads so both raw SQL authentication and nested CLI checks
    // are proven end to end when started from an extension command.
    let package = dir.join("extcred-profile");
    fs::create_dir_all(&package).unwrap();
    fs::write(
        package.join("molds-package.json"),
        r#"{
  "name": "extcred",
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
    "audit": {"command": ["audit"]},
    "hooks": {
      "pre_write": [{"name": "pre", "command": ["pre-hook"]}],
      "post_write": [{"name": "post", "command": ["post-hook"]}]
    },
    "commands": {"childcmd": ["child-cmd"]}
  }
}"#,
    )
    .unwrap();
    fs::write(
        package.join("pre-hook"),
        format!(
            r#"#!/bin/sh
set -eu
cat >/dev/null
test -z "${{MOLDS_EXT_URL-}}${{MOLDS_RO_URL-}}${{MOLDS_ADMIN_URL-}}"
test "${{MOLDS_IN_HOOK-}}" = 1
printf '%s' "$MOLDS_DATABASE_URL" > '{cap}/pre.db_url'
"$MOLDS_BIN" list --json > '{cap}/pre.list.json'
"$MOLDS_BIN" sql 'select current_user as principal' --json > '{cap}/pre.sql.json'
code=0
"$MOLDS_BIN" events emit ext.pre.forbidden '{{}}' --json > '{cap}/pre.emit.out' 2> '{cap}/pre.emit.err' || code=$?
test "$code" -eq 2
"#
        ),
    )
    .unwrap();
    fs::write(
        package.join("post-hook"),
        format!(
            r#"#!/bin/sh
set -eu
cat >/dev/null
test -z "${{MOLDS_EXT_URL-}}${{MOLDS_ADMIN_URL-}}${{MOLDS_IN_HOOK-}}"
printf '%s' "$MOLDS_DATABASE_URL" > '{cap}/post.db_url'
printf '%s' "$MOLDS_RO_URL" > '{cap}/post.ro_url'
"$MOLDS_BIN" sql 'select current_user as principal' --json > '{cap}/post.sql.json'
"#
        ),
    )
    .unwrap();
    fs::write(
        package.join("audit"),
        format!(
            r#"#!/bin/sh
set -eu
cat >/dev/null
test -z "${{MOLDS_EXT_URL-}}${{MOLDS_RO_URL-}}${{MOLDS_ADMIN_URL-}}"
printf '%s' "$MOLDS_DATABASE_URL" > '{cap}/audit.db_url'
"$MOLDS_BIN" sql 'select current_user as principal' --json > '{cap}/audit.sql.json'
printf '%s\n' '{{"audit_version":1,"compliant":true,"violations":[]}}'
"#
        ),
    )
    .unwrap();
    fs::write(
        package.join("child-cmd"),
        format!(
            r#"#!/bin/sh
set -eu
test -z "${{MOLDS_EXT_URL-}}${{MOLDS_ADMIN_URL-}}"
printf '%s' "$MOLDS_DATABASE_URL" > '{cap}/profile.db_url'
printf '%s' "$MOLDS_RO_URL" > '{cap}/profile.ro_url'
"$MOLDS_BIN" sql 'select current_user as principal' --json > '{cap}/profile.sql.json'
"#
        ),
    )
    .unwrap();
    for script in ["pre-hook", "post-hook", "audit", "child-cmd"] {
        fs::set_permissions(package.join(script), fs::Permissions::from_mode(0o700)).unwrap();
    }
    test.assert_success(test.run(&["profile", "install", package.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&["profile", "activate", "extcred@1", "--json"]));

    // Clear the auditor capture from activation so only the extension-started
    // audit writes it below.
    fs::remove_file(capture.join("audit.db_url")).unwrap();
    fs::remove_file(capture.join("audit.sql.json")).unwrap();

    let path_bin = tempfile::tempdir().unwrap();
    let extension = path_bin.path().join("molds-extdriver");
    fs::write(
        &extension,
        format!(
            r#"#!/bin/sh
set -eu
test -z "${{MOLDS_RO_URL-}}${{MOLDS_ADMIN_URL-}}"
printf '%s' "$MOLDS_DATABASE_URL" > '{cap}/ext.db_url'
printf '%s' "$MOLDS_EXT_URL" > '{cap}/ext.ext_url'
"$MOLDS_BIN" create 'From extension' --json > '{cap}/ext.create.json'
"$MOLDS_BIN" childcmd
"$MOLDS_BIN" profile audit extcred@1 --json > '{cap}/ext.audit.json'
"#
        ),
    )
    .unwrap();
    fs::set_permissions(&extension, fs::Permissions::from_mode(0o700)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let joined_path = std::env::join_paths(
        std::iter::once(path_bin.path().to_path_buf()).chain(std::env::split_paths(&old_path)),
    )
    .unwrap();

    let output = test
        .command(&["extdriver"])
        .env("PATH", &joined_path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        text(&output.stdout),
        text(&output.stderr)
    );

    let installation_id = &test.role_urls().installation_id;
    let app_role = molds_contract::name::role_name(installation_id, "app");
    let ext_role = molds_contract::name::role_name(installation_id, "ext");
    let ro_role = molds_contract::name::role_name(installation_id, "ro");

    let current_user = |file: &str| -> String {
        let url = fs::read_to_string(capture.join(file)).unwrap();
        let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
        client
            .query_one("select current_user::text", &[])
            .unwrap()
            .get(0)
    };
    let sql_principal = |file: &str| -> String {
        let value: Value = serde_json::from_slice(&fs::read(capture.join(file)).unwrap()).unwrap();
        value["result"]["rows"][0]["principal"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // Extension itself received app and ext.
    assert_eq!(current_user("ext.db_url"), app_role);
    assert_eq!(current_user("ext.ext_url"), ext_role);

    // Pre-write hook started by the extension's write received the real ro role
    // (never ext), its nested reads succeeded, and PostgreSQL refuses api_v1.emit.
    assert_eq!(current_user("pre.db_url"), ro_role);
    assert_eq!(sql_principal("pre.sql.json"), ro_role);
    let pre_url = fs::read_to_string(capture.join("pre.db_url")).unwrap();
    let emit_err = postgres::Client::connect(&pre_url, postgres::NoTls)
        .unwrap()
        .query(
            "select * from api_v1.emit($1, 'ext.pre.sql', '{}'::jsonb, 'probe')",
            &[&test.project],
        )
        .unwrap_err();
    assert_eq!(
        emit_err.code(),
        Some(&postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
        "{emit_err:?}"
    );
    let pre_refusal: Value =
        serde_json::from_slice(&fs::read(capture.join("pre.emit.err")).unwrap()).unwrap();
    assert_eq!(pre_refusal["error"], "invalid");

    // Post-write hook started by the extension's write received real app and ro.
    assert_eq!(current_user("post.db_url"), app_role);
    assert_eq!(current_user("post.ro_url"), ro_role);
    assert_eq!(sql_principal("post.sql.json"), ro_role);

    // Profile command started by the extension received real app and ro.
    assert_eq!(current_user("profile.db_url"), app_role);
    assert_eq!(current_user("profile.ro_url"), ro_role);
    assert_eq!(sql_principal("profile.sql.json"), ro_role);

    // Auditor started by the extension received real ro.
    assert_eq!(current_user("audit.db_url"), ro_role);
    assert_eq!(sql_principal("audit.sql.json"), ro_role);

    let created: Value =
        serde_json::from_slice(&fs::read(capture.join("ext.create.json")).unwrap()).unwrap();
    assert_eq!(created["result"]["id"], format!("{}-1", test.project));
    let audited: Value =
        serde_json::from_slice(&fs::read(capture.join("ext.audit.json")).unwrap()).unwrap();
    assert_eq!(audited["result"]["compliant"], true);
}
