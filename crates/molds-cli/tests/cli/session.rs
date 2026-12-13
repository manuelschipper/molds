use crate::support::{CliTest, section_name};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdout, Stdio};
use std::time::{Duration, Instant};

struct Session {
    child: Child,
    output: BufReader<ChildStdout>,
    next: usize,
}

impl Session {
    fn start(command: &mut std::process::Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            output,
            next: 0,
        }
    }
    fn send(&mut self, argv: &[&str], stdin: Option<String>) {
        self.next += 1;
        let mut frame = json!({"id": self.next.to_string(), "argv": argv});
        if let Some(stdin) = stdin {
            frame["stdin"] = json!(stdin);
        }
        writeln!(self.child.stdin.as_mut().unwrap(), "{frame}").unwrap();
    }
    fn line(&mut self) -> String {
        let mut line = String::new();
        assert_ne!(self.output.read_line(&mut line).unwrap(), 0);
        line
    }
    fn receive(&mut self) -> Value {
        let line = self.line();
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["id"], self.next.to_string());
        static RESPONSE_SCHEMA: std::sync::OnceLock<jsonschema::Validator> =
            std::sync::OnceLock::new();
        let validator = RESPONSE_SCHEMA.get_or_init(|| {
            let schema = molds_contract::schema::contract_schema();
            let registry = schema
                .json_shapes
                .iter()
                .fold(jsonschema::Registry::new(), |registry, shape| {
                    registry
                        .add(shape.schema["$id"].as_str().unwrap(), &shape.schema)
                        .unwrap()
                })
                .prepare()
                .unwrap();
            let response = schema
                .json_shapes
                .iter()
                .find(|shape| shape.name == "session_response")
                .unwrap();
            jsonschema::options()
                .with_registry(&registry)
                .build(&response.schema)
                .unwrap()
        });
        assert!(validator.is_valid(&frame), "{frame}");
        frame
    }
    fn request(&mut self, argv: &[&str], stdin: Option<String>) -> Value {
        self.send(argv, stdin);
        self.receive()
    }
    fn finish(&mut self) {
        self.child.stdin.take();
        assert!(self.child.wait().unwrap().success());
        let mut rest = String::new();
        assert_eq!(self.output.read_line(&mut rest).unwrap(), 0);
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn session_reuses_roles_and_cleans_failed_queries_and_request_context() {
    let test = CliTest::with_project('s');
    let mut command = test.command(&["session"]);
    command.env(
        "MOLDS_DATABASE_URL",
        format!(
            "{}&application_name={}",
            test.role_urls().app_url,
            test.project
        ),
    );
    let mut session = Session::start(&mut command);
    let query = "select pg_backend_pid() as pid, session_user as role, current_setting('application_name') as name";
    let first = session.request(&["sql", query], None);
    assert_eq!(first["exit_code"], 0);
    let pid = first["envelope"]["result"]["rows"][0]["pid"].clone();
    assert_eq!(
        first["envelope"]["result"]["rows"][0]["role"],
        format!("molds_{}_ro", test.role_urls().installation_id)
    );
    // PostgreSQL refusing the query is the caller's error, as one-shot.
    assert_eq!(
        session.request(&["sql", "select 1/0"], None)["exit_code"],
        2
    );
    for query in [
        "select * from public.molds",
        "delete from api_v1.states",
        "select $1::integer as n",
    ] {
        let refused = session.request(&["sql", query], None);
        assert_eq!(refused["envelope"]["error"], "invalid", "{refused}");
        assert_eq!(refused["terminal"], false);
    }
    let group = json!({"queries":[{"name":"bound","sql":"select $1::integer as n"}]});
    assert_eq!(
        session.request(&["read", "--stdin"], Some(group.to_string()))["exit_code"],
        2
    );
    assert_eq!(
        session.request(
            &[
                "sql",
                "select set_config('application_name', 'leaked', false)"
            ],
            None
        )["exit_code"],
        0
    );
    // A result no 64-bit reader can decode still gets its frame, unaltered,
    // and the session goes on.
    session.send(
        &[
            "sql",
            "select 1e400::numeric as n, (repeat('[', 200) || repeat(']', 200))::jsonb as j",
        ],
        None,
    );
    let frame = session.line();
    assert!(
        frame.contains(&format!("\"n\":1{}}}", "0".repeat(400))),
        "{frame}"
    );
    assert!(frame.ends_with("\"terminal\":false}\n"), "{frame}");
    assert_eq!(
        session.request(&["sql", "select 1\0"], None)["exit_code"],
        2
    );
    let after = session.request(&["sql", query], None);
    assert_eq!(after["envelope"]["result"]["rows"][0]["pid"], pid);
    assert_eq!(
        after["envelope"]["result"]["rows"][0]["name"],
        first["envelope"]["result"]["rows"][0]["name"]
    );
    let group = json!({"queries":[{"name":"pid","sql":query}]}).to_string();
    let read = session.request(&["read", "--stdin"], Some(group));
    assert_eq!(
        read["envelope"]["result"]["results"][0]["rows"][0]["pid"],
        pid
    );
    let operations = json!([{"op":"create","title":"session"}]).to_string();
    let created = session.request(
        &["batch", "--stdin", "--idempotency-key", "create"],
        Some(operations.clone()),
    );
    assert_eq!(created["exit_code"], 0, "{created}");
    assert_eq!(
        session.request(
            &["batch", "--stdin", "--idempotency-key", "create"],
            Some(operations)
        )["envelope"]["result"]["results"],
        created["envelope"]["result"]["results"]
    );
    let id = created["envelope"]["result"]["results"][0]["id"]
        .as_str()
        .unwrap();
    // Ordinary write verbs run in sessions too, with `--stdin` content taken
    // from the frame.
    let single = session.request(&["create", "single verb"], None);
    assert_eq!(single["envelope"]["result"]["revision"], 1, "{single}");
    let single = single["envelope"]["result"]["id"].as_str().unwrap();
    let appended = session.request(
        &["section", "append", single, "Notes", "--stdin"],
        Some("from the frame".to_string()),
    );
    assert_eq!(appended["envelope"]["result"]["revision"], 2, "{appended}");
    assert_eq!(
        session.request(&["show", single, "--section", "Notes"], None)["envelope"]["result"],
        "from the frame"
    );
    let stale = json!([{"op":"title_set","id":id,"title":"wrong","base_revision":99}]);
    assert_eq!(
        session.request(&["batch", "--stdin"], Some(stale.to_string()))["envelope"]["error"],
        "cas_conflict"
    );
    assert_ne!(
        session.request(&["--project", "missing", "show", id], None)["exit_code"],
        0
    );
    assert_eq!(session.request(&["show", id], None)["exit_code"], 0);
    let events = session.request(&["events", "--from-start"], None);
    for event in events["envelope"]["result"]["events"].as_array().unwrap() {
        assert_eq!(event["actor"], "cli-test");
    }
    assert_eq!(session.request(&["status"], None)["exit_code"], 0);
    assert_eq!(session.request(&["profile", "show"], None)["exit_code"], 0);
    assert_eq!(
        session.request(&["sql", query], None)["envelope"]["result"]["rows"][0]["pid"],
        pid
    );
    for _ in 0..2 {
        assert_eq!(
            session.request(&["events", "emit", "ext.session.probe", "{}"], None)["exit_code"],
            0
        );
    }
    let alternate = format!("{}b", test.project);
    test.assert_success(test.run(&["projects", "create", &alternate, "--json"]));
    assert_eq!(
        session.request(&["list", "--project", &alternate], None)["envelope"]["result"]["molds"],
        json!([])
    );
    assert_eq!(
        session.request(&["list"], None)["envelope"]["result"]["molds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut admin = molds_store::connect_postgres(&test.database_url).unwrap();
    assert_eq!(
        admin
            .query_one(
                "select count(*) from pg_stat_activity where application_name=$1",
                &[&test.project]
            )
            .unwrap()
            .get::<_, i64>(0),
        3
    );
    let schema = session.request(&["schema"], None);
    assert!(
        schema["envelope"]["result"]["session_commands"]
            .as_array()
            .unwrap()
            .contains(&json!("read"))
    );
    session.finish();
    let mut admin = molds_store::connect_postgres(&test.database_url).unwrap();
    assert!(
        !admin
            .query_one(
                "select exists(select 1 from pg_stat_activity where pid=$1)",
                &[&(pid.as_i64().unwrap() as i32)]
            )
            .unwrap()
            .get::<_, bool>(0)
    );
}

#[test]
fn session_connection_setup_failure_preserves_errors_status_and_later_requests() {
    // Use an independent installation so denying LOGIN cannot affect other tests.
    let mut test = CliTest::bare('s');
    let database = format!("molds_cli_session_connect_{}", std::process::id());
    let mut admin = molds_store::connect_postgres(&test.database_url).unwrap();
    admin
        .batch_execute(&format!("create database {database}"))
        .unwrap();
    let mut url = url::Url::parse(&test.database_url).unwrap();
    url.set_path(&format!("/{database}"));
    test.database_url = url.into();
    test.use_managed_roles();
    let initialized = test.assert_success(
        test.command(&["init", "--json"])
            .env("MOLDS_ADMIN_URL", &test.database_url)
            .output()
            .unwrap(),
    );
    test.set_app_url(initialized["result"]["database_url"].as_str().unwrap());
    test.assert_success(test.run(&["projects", "create", &test.project, "--json"]));

    for role in ["ro", "ext"] {
        let role_name = molds_contract::name::role_name(&test.role_urls().installation_id, role);
        let mut session = Session::start(&mut test.command(&["session"]));
        admin
            .batch_execute(&format!("alter role {role_name} nologin"))
            .unwrap();
        if role == "ro" {
            let expected = test.run(&["sql", "select 1", "--json"]);
            let failure = session.request(&["sql", "select 1"], None);
            assert_eq!(failure["terminal"], false, "{failure}");
            assert_ne!(failure["exit_code"], 0);
            assert_eq!(failure["exit_code"], expected.status.code().unwrap());
            assert_eq!(
                failure["envelope"],
                serde_json::from_slice::<Value>(&expected.stderr).unwrap()
            );
        }
        let expected = test.assert_success(test.run(&["status", "--json"]));
        let status = session.request(&["status"], None);
        assert_eq!(status["terminal"], false, "{status}");
        assert_eq!(status["exit_code"], 0);
        assert_eq!(status["envelope"], expected);
        assert_eq!(status["envelope"]["result"]["database_reachable"], true);
        assert_eq!(status["envelope"]["result"]["managed_roles_valid"], false);
        assert!(
            status["envelope"]["result"]["issues"]
                .as_array()
                .unwrap()
                .contains(&json!("authority_mismatch"))
        );
        // App-authority work remains usable even while another role cannot connect.
        assert_eq!(session.request(&["list"], None)["exit_code"], 0);
        admin
            .batch_execute(&format!("alter role {role_name} login"))
            .unwrap();
        assert_eq!(session.request(&["sql", "select 1"], None)["exit_code"], 0);
        let recovered = session.request(&["status"], None);
        assert_eq!(recovered["exit_code"], 0);
        assert_eq!(recovered["envelope"]["result"]["issues"], json!([]));
        session.finish();
    }
    admin
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
}

#[test]
fn session_rejects_malformed_frames_and_unsupported_commands_without_dispatch() {
    let test = CliTest::bare('s');
    let mut session = Session::start(&mut test.command(&["session"]));
    session
        .child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"not json\n")
        .unwrap();
    let mut line = String::new();
    session.output.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["id"],
        Value::Null
    );
    for (frame, id) in [
        (json!({"id":"é".repeat(65), "argv":["status"]}), Value::Null),
        (json!({"id":"", "argv":["status"]}), Value::Null),
        (
            json!({"id":"null-stdin", "argv":["batch", "--stdin"], "stdin":null}),
            json!("null-stdin"),
        ),
        (
            json!({"id":"actor", "argv":["status"], "actor":"other"}),
            json!("actor"),
        ),
    ] {
        writeln!(session.child.stdin.as_mut().unwrap(), "{frame}").unwrap();
        let mut line = String::new();
        session.output.read_line(&mut line).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], id);
        assert_ne!(response["exit_code"], 0);
    }
    // The id of a refused frame is spent: reusing it is a duplicate.
    let reused = json!({"id":"actor", "argv":["status"]});
    writeln!(session.child.stdin.as_mut().unwrap(), "{reused}").unwrap();
    let response: Value = serde_json::from_str(&session.line()).unwrap();
    assert_eq!(response["envelope"]["error"], "invalid");
    for argv in [
        vec!["session"],
        vec!["init"],
        vec!["events", "--follow"],
        vec!["unknown-executable"],
        vec!["sql", "--help"],
        vec!["batch", "--stdin"],
    ] {
        let response = session.request(&argv, None);
        assert_ne!(response["exit_code"], 0);
        assert_eq!(response["terminal"], false);
    }
    assert_eq!(
        session.request(&["batch", "--stdin", "--idempotency-key", ""], None)["envelope"]["error"],
        "invalid"
    );
    let duplicate = json!({"id":session.next.to_string(), "argv":["status"]});
    writeln!(session.child.stdin.as_mut().unwrap(), "{duplicate}").unwrap();
    assert_ne!(session.receive()["exit_code"], 0);
    session.finish();
    let output = test.run_with_stdin(&["session"], &vec![b' '; 4 * 1024 * 1024 + 1]);
    assert!(!output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["terminal"], true);
}

#[test]
fn session_profile_authority_cannot_emit_extension_events() {
    let test = CliTest::with_project('s');
    let role_urls = test.role_urls();
    let mut command = test.command(&["session"]);
    command
        .env("MOLDS_INTERNAL_PROFILE_COMMAND", "1")
        .env("MOLDS_INSTALLATION_ID", &role_urls.installation_id)
        .env("MOLDS_RO_URL", &role_urls.ro_url)
        .env("MOLDS_EXT_URL", &role_urls.ext_url)
        .env("MOLDS_ADMIN_URL", &test.database_url);
    let mut session = Session::start(&mut command);
    let event = session.request(&["events", "emit", "ext.session.probe", "{}"], None);
    assert_eq!(event["exit_code"], 2, "{event}");
    assert_eq!(event["envelope"]["error"], "invalid", "{event}");
    assert_eq!(event["terminal"], false, "{event}");
    assert_eq!(
        session.request(&["sql", "select session_user as role"], None)["envelope"]["result"]["rows"]
            [0]["role"],
        format!("molds_{}_ro", role_urls.installation_id)
    );
    assert_eq!(session.request(&["list"], None)["exit_code"], 0);
    session.finish();
}

#[test]
fn separate_session_lane_renews_leases_during_slow_reads_and_disconnect_is_terminal() {
    // A private database: the table lock below would stall every other test
    // in the shared one.
    let mut test = CliTest::bare('s');
    let base = test.database_url.clone();
    let database = format!("molds_cli_session_lane_{}", std::process::id());
    let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("drop database if exists {database} with (force)"))
        .unwrap();
    admin
        .batch_execute(&format!("create database {database}"))
        .unwrap();
    let mut url = url::Url::parse(&base).unwrap();
    url.set_path(&format!("/{database}"));
    test.database_url = url.into();
    test.use_managed_roles();
    let initialized = test
        .command(&["init", "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .output()
        .unwrap();
    let app_url = test.assert_success(initialized)["result"]["database_url"]
        .as_str()
        .unwrap()
        .to_string();
    test.set_app_url(&app_url);
    test.assert_success(test.run(&["projects", "create", &test.project, "--json"]));

    let created = test.assert_success(test.run(&["create", "lease", "--json"]));
    let id = created["result"]["id"].as_str().unwrap();
    let mut control = Session::start(&mut test.command(&["session"]));
    let claim = control.request(&["lease", "claim", id, "test", "--ttl", "30"], None);
    let token = claim["envelope"]["result"]["token"].as_str().unwrap();
    let mut slow = Session::start(&mut test.command(&["session"]));

    // The slow read is a historical show held behind a table lock the test
    // owns, so it stays blocked until the test ends it, however long the
    // steps in between take.
    let mut locker = postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    let mut lock = locker.transaction().unwrap();
    lock.batch_execute("lock table public.documents in access exclusive mode")
        .unwrap();
    slow.send(&["show", id, "--revision", "1"], None);
    let mut observer = postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let pid = loop {
        let blocked = observer
            .query(
                "select pid from pg_stat_activity
                 where datname = current_database() and wait_event_type = 'Lock'",
                &[],
            )
            .unwrap();
        if let Some(row) = blocked.first() {
            break row.get::<_, i32>(0);
        }
        assert!(Instant::now() < deadline, "the slow read never blocked");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        control.request(&["lease", "beat", token], None)["exit_code"],
        0
    );
    // Even if the caller has already written its next frame to the pipe, a
    // lost connection must end this lane before that mutation is dispatched.
    writeln!(
        slow.child.stdin.as_mut().unwrap(),
        "{}",
        json!({
            "id":"queued-write", "argv":["batch","--stdin"],
            "stdin":json!([{"op":"create","title":"must not run"}]).to_string()
        })
    )
    .unwrap();
    observer
        .execute("select pg_terminate_backend($1)", &[&pid])
        .unwrap();
    let failure = slow.receive();
    assert_eq!(failure["terminal"], true);
    // A lost connection is the environment failing, never a bad request.
    assert_eq!(failure["envelope"]["error"], "environment");
    assert_eq!(failure["exit_code"], 1);
    assert!(!slow.child.wait().unwrap().success());
    lock.rollback().unwrap();
    let listed = test.assert_success(test.run(&["list", "--json"]));
    assert_eq!(listed["result"]["molds"].as_array().unwrap().len(), 1);
    assert_eq!(
        control.request(&["lease", "release", token], None)["exit_code"],
        0
    );
    control.finish();

    drop(locker);
    drop(observer);
    let installation_id = test.role_urls().installation_id.clone();
    admin
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
    for role in ["app", "ext", "ro"] {
        admin
            .batch_execute(&format!(
                "drop role if exists {}",
                molds_contract::name::role_name(&installation_id, role)
            ))
            .unwrap();
    }
}

#[test]
fn session_enforces_hooks_and_separates_post_commit_warnings() {
    use crate::support::activate_hook_profile;
    let test = CliTest::with_project('s');
    activate_hook_profile(
        &test,
        &[("veto", "#!/bin/sh\ncat >/dev/null\nexit 9\n", None)],
        &[],
    );
    let mut session = Session::start(&mut test.command(&["session"]));
    let operations = json!([{"op":"create","title":"hooked"}]).to_string();
    assert_eq!(
        session.request(&["batch", "--stdin"], Some(operations.clone()))["envelope"]["error"],
        "policy_veto"
    );
    assert_eq!(
        session.request(&["profile", "activate", "default"], None)["exit_code"],
        0
    );
    assert_eq!(
        session.request(&["batch", "--stdin"], Some(operations.clone()))["exit_code"],
        0
    );
    session.finish();
    let test = CliTest::with_project('s');
    activate_hook_profile(
        &test,
        &[],
        &[("warn", "#!/bin/sh\ncat >/dev/null\nexit 9\n", None)],
    );
    let mut session = Session::start(&mut test.command(&["session"]));
    let result = session.request(&["batch", "--stdin"], Some(operations));
    assert_eq!(result["exit_code"], 0, "{result}");
    assert_eq!(result["warnings"][0]["warning"], "post_write_hook_failed");
    assert_eq!(session.request(&["list"], None)["warnings"], json!([]));
    session.finish();
}

/// While a hook runs, a termination signal is held for the loop that waits
/// on the hook. A hook that never started has no such loop, and a session
/// that went on holding signals after one could no longer be stopped.
#[test]
fn a_session_can_be_stopped_after_a_hook_failed_to_start() {
    use crate::support::activate_hook_profile;
    use std::os::unix::process::ExitStatusExt;

    let test = CliTest::with_project('s');
    activate_hook_profile(
        &test,
        &[("absent", "#!/nonexistent/interpreter\n", None)],
        &[],
    );
    let mut session = Session::start(&mut test.command(&["session"]));
    let operations = json!([{"op":"create","title":"hooked"}]).to_string();
    let refused = session.request(&["batch", "--stdin"], Some(operations));
    assert_eq!(refused["envelope"]["error"], "environment", "{refused}");

    let stopped = std::process::Command::new("kill")
        .args(["-TERM", &session.child.id().to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());
    // A session that is still serving answers this; one that stopped has
    // closed its output, whether or not the request reached it.
    let _ = writeln!(
        session.child.stdin.as_mut().unwrap(),
        r#"{{"id":"after","argv":["list"]}}"#
    );
    let mut answer = String::new();
    session.output.read_line(&mut answer).unwrap();
    let _ = session.child.kill();
    assert_eq!(answer, "", "the session went on serving");
    assert_eq!(session.child.wait().unwrap().signal(), Some(15));
}

/// A session given `--lifetime-fd` lives no longer than its owner: when the
/// owner's pipe closes mid-request, the session ends at once, takes the hook
/// it is running with that hook's whole process group and the process the
/// hook moved to a session of its own, and the write waiting on the hook
/// never commits. Until then, bytes the owner writes and a nonblocking pipe
/// leave the session running. Any descriptor but the request stream is
/// accepted, here 2; one it cannot read fails at startup.
#[test]
fn closing_the_lifetime_pipe_stops_a_session_mid_request() {
    use crate::support::activate_hook_profile;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let test = CliTest::with_project('s');
    let directory = std::fs::File::open(test.working_dir.path()).unwrap();
    let directory_fd = directory.as_raw_fd();
    for fd in [97, 0, directory_fd] {
        let mut command = test.command(&["session", "--lifetime-fd", &fd.to_string(), "--json"]);
        // Every descriptor this test opens is close-on-exec; the directory
        // is handed down as an owner's pipe would be.
        unsafe {
            command.pre_exec(move || {
                libc::fcntl(directory_fd, libc::F_SETFD, 0);
                Ok(())
            });
        }
        let refused = command.stdin(Stdio::null()).output().unwrap();
        test.assert_error(refused, 2, "invalid");
    }

    let started = test.working_dir.path().join("hook.pgid");
    let escaped_file = test.working_dir.path().join("escaped.pid");
    // A hook leads its own session, so its PID is its process group, which
    // also holds the sleeper it starts in the background. The Python sleeper
    // leaves both for a session of its own.
    let hook = format!(
        "#!/bin/sh\ncat >/dev/null\nsleep 600 &\n\
         python3 -c 'import os, sys, time\nos.setsid()\nopen(sys.argv[1] + \".new\", \"w\").write(str(os.getpid()))\nos.rename(sys.argv[1] + \".new\", sys.argv[1])\ntime.sleep(600)' '{1}' </dev/null >/dev/null 2>&1 &\n\
         while [ ! -s '{1}' ]; do sleep 0.01; done\n\
         echo $$ > '{0}.new'\nmv '{0}.new' '{0}'\nsleep 600\n",
        started.display(),
        escaped_file.display()
    );
    activate_hook_profile(&test, &[("wait", &hook, None)], &[]);

    let mut ends = [0; 2];
    assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
    let (read_end, write_end) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    // Only the session gets the read end; no child of this test, the session
    // included, may hold the write end, or it would never close.
    for end in ends {
        assert_ne!(
            unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) },
            -1
        );
    }
    let read_fd = read_end.as_raw_fd();
    let flags = unsafe { libc::fcntl(read_fd, libc::F_GETFL) };
    assert_ne!(
        unsafe { libc::fcntl(read_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
        -1
    );
    let mut command = test.command(&["session", "--lifetime-fd", "2"]);
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(read_fd, 2) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut session = Session::start(&mut command);
    drop(read_end);
    let mut owner = std::fs::File::from(write_end);
    owner.write_all(b"still here\n").unwrap();
    assert_eq!(session.request(&["list"], None)["exit_code"], 0);
    session.send(&["create", "Blocked"], None);
    let group: libc::pid_t = loop {
        if let Ok(pid) = std::fs::read_to_string(&started) {
            break pid.trim().parse().unwrap();
        }
        assert!(
            session.child.try_wait().unwrap().is_none(),
            "the session ended before its hook ran"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let escaped: libc::pid_t = std::fs::read_to_string(&escaped_file)
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(unsafe { libc::getpgid(escaped) }, group);

    drop(owner);
    let closed = Instant::now();
    while session.child.try_wait().unwrap().is_none() {
        assert!(
            closed.elapsed() < Duration::from_secs(10),
            "the session outlived its owner"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The hook, its sleeper, and the escaped process are killed before the
    // session ends; orphaned, they may take a moment longer to be reaped.
    while unsafe { libc::killpg(group, 0) } == 0 || unsafe { libc::kill(escaped, 0) } == 0 {
        if closed.elapsed() >= Duration::from_secs(10) {
            unsafe { libc::kill(escaped, libc::SIGKILL) };
            panic!("the hook's processes outlived the session");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut response = String::new();
    assert_eq!(session.output.read_line(&mut response).unwrap(), 0);
    let listed = test.assert_success(test.run(&["list", "--json"]));
    assert_eq!(
        listed["result"]["molds"],
        json!([]),
        "the blocked write committed"
    );
}

#[test]
fn lost_session_response_reports_failure_and_explicit_idempotency_resolves_one_write() {
    let test = CliTest::with_project('s');
    let operations = json!([{"op":"create","title":"unacknowledged"}]).to_string();
    let mut child = test
        .command(&["session"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Close the reader before dispatch: the database can commit but cannot
    // acknowledge it. The child must fail rather than report a successful exit.
    drop(child.stdout.take());
    writeln!(child.stdin.take().unwrap(), "{}", json!({"id":"write", "argv":["batch","--stdin","--idempotency-key","uncertain"], "stdin":operations})).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let replay = test.assert_success(test.run_with_stdin(
        &[
            "batch",
            "--stdin",
            "--idempotency-key",
            "uncertain",
            "--json",
        ],
        operations.as_bytes(),
    ));
    assert_eq!(replay["result"]["reused"], true);
    let listed = test.assert_success(test.run(&["list", "--json"]));
    assert_eq!(listed["result"]["molds"].as_array().unwrap().len(), 1);
}

#[test]
fn session_response_overflow_is_terminal() {
    let test = CliTest::with_project('s');
    let created = test.assert_success(test.run(&["create", "large", "--json"]));
    let id = created["result"]["id"].as_str().unwrap();
    // A document holds at most 4 MiB, so the content reaches its 16 MiB less
    // 300 bytes of JSON through control characters, each escaped to 6 bytes.
    let json_bytes = 16 * 1024 * 1024 - 300;
    let content = format!(
        "{}{}",
        "\u{1}".repeat(json_bytes / 6),
        "x".repeat(json_bytes % 6)
    );
    test.store()
        .section_set(
            &molds_contract::mold_id::MoldId::parse(id).unwrap(),
            &section_name("Large"),
            &content,
            molds_contract::Revision::from_i64(1).unwrap(),
            false,
            None,
            None,
        )
        .unwrap();
    let mut session = Session::start(&mut test.command(&["session"]));
    // The result envelope fits, but escaping a valid 128-byte correlation id
    // pushes the complete response over its limit during serialization.
    let request = json!({"id":"\0".repeat(128), "argv":["show",id,"--section","Large"]});
    writeln!(session.child.stdin.as_mut().unwrap(), "{request}").unwrap();
    let mut line = String::new();
    session.output.read_line(&mut line).unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], request["id"]);
    assert_ne!(response["exit_code"], 0);
    assert_eq!(response["terminal"], true);
    assert!(!session.child.wait().unwrap().success());
}
