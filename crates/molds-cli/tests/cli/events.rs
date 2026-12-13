use crate::support::{CliTest, text};
use molds_contract::events::EXTENSION_EVENT_PAYLOAD_MAX_BYTES;
use molds_contract::results::WIRE_SCHEMA_VERSION;
use molds_store::ReadSurface;
use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn emitted_payload(test: &CliTest, event_type: &str) -> Value {
    test.store()
        .events_tail_page(&test.project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .events
        .into_iter()
        .find(|event| event.event_type == event_type)
        .unwrap()
        .payload
}

#[test]
fn emit_accepts_json_from_the_positional_source() {
    let test = CliTest::with_project('v');
    for (suffix, source, expected) in [
        ("null", "null", serde_json::json!(null)),
        ("object", r#"{"ok":true}"#, serde_json::json!({"ok": true})),
    ] {
        let event_type = format!("ext.cli.{suffix}");
        test.assert_success(test.run(&["events", "emit", &event_type, source, "--json"]));
        assert_eq!(emitted_payload(&test, &event_type), expected);
    }
}

#[test]
fn emit_reads_shell_sized_payloads_from_stdin_and_files() {
    let test = CliTest::with_project('i');
    let expected = serde_json::json!({"body": "x".repeat(200 * 1024)});
    let source = serde_json::to_vec(&expected).unwrap();

    test.assert_success(test.run_with_stdin(
        &["events", "emit", "ext.cli.stdin", "--stdin", "--json"],
        &source,
    ));
    assert_eq!(emitted_payload(&test, "ext.cli.stdin"), expected);

    let path = test.working_dir.path().join("payload.json");
    fs::write(&path, &source).unwrap();
    test.assert_success(test.run(&[
        "events",
        "emit",
        "ext.cli.file",
        "--file",
        path.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(emitted_payload(&test, "ext.cli.file"), expected);
}

#[test]
fn emit_enforces_the_raw_input_boundary_for_stdin_and_files() {
    let test = CliTest::with_project('b');
    let exact = format!("\"{}\"", "x".repeat(EXTENSION_EVENT_PAYLOAD_MAX_BYTES - 2)).into_bytes();
    assert_eq!(exact.len(), EXTENSION_EVENT_PAYLOAD_MAX_BYTES);
    test.assert_success(test.run_with_stdin(
        &["events", "emit", "ext.cli.exact", "--stdin", "--json"],
        &exact,
    ));
    assert_eq!(
        emitted_payload(&test, "ext.cli.exact")
            .as_str()
            .unwrap()
            .len(),
        EXTENSION_EVENT_PAYLOAD_MAX_BYTES - 2
    );

    let oversized =
        format!("\"{}\"", "x".repeat(EXTENSION_EVENT_PAYLOAD_MAX_BYTES - 1)).into_bytes();
    let stdin_error = test.assert_error(
        test.run_with_stdin(
            &[
                "events",
                "emit",
                "ext.cli.too_large_stdin",
                "--stdin",
                "--json",
            ],
            &oversized,
        ),
        2,
        "invalid",
    );
    assert!(stdin_error["message"].as_str().unwrap().contains("--stdin"));
    assert!(stdin_error["message"].as_str().unwrap().contains("256 KiB"));

    let path = test.working_dir.path().join("oversized.json");
    fs::write(&path, &oversized).unwrap();
    let file_error = test.assert_error(
        test.run(&[
            "events",
            "emit",
            "ext.cli.too_large_file",
            "--file",
            path.to_str().unwrap(),
            "--json",
        ]),
        2,
        "invalid",
    );
    assert!(
        file_error["message"]
            .as_str()
            .unwrap()
            .contains(path.to_str().unwrap())
    );
    assert!(file_error["message"].as_str().unwrap().contains("256 KiB"));
    assert_eq!(
        test.store()
            .events_tail_page(&test.project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .events
            .into_iter()
            .filter(|event| event.event_type.starts_with("ext.cli.too_large"))
            .count(),
        0
    );
}

#[test]
fn emit_rejects_bad_json_without_mutating_the_stream() {
    let test = CliTest::with_project('j');
    let before = test
        .store()
        .events_tail_page(&test.project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .events
        .len();
    for (event_type, input) in [
        ("ext.cli.empty", &b""[..]),
        ("ext.cli.malformed", &b"{"[..]),
        ("ext.cli.multiple", &b"{}[]"[..]),
        ("ext.cli.utf8", &b"\xff"[..]),
    ] {
        let error = test.assert_error(
            test.run_with_stdin(&["events", "emit", event_type, "--stdin", "--json"], input),
            2,
            "invalid",
        );
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("--stdin"));
        assert!(message.contains("one JSON value"));
    }
    assert_eq!(
        test.store()
            .events_tail_page(&test.project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .events
            .len(),
        before
    );
}

#[test]
fn emit_source_failures_precede_database_connection() {
    let test = CliTest::bare('p');
    let bad_database = "postgresql://127.0.0.1:1/molds?connect_timeout=1";

    let malformed = test
        .command(&["events", "emit", "ext.cli.bad", "{", "--json"])
        .env("MOLDS_DATABASE_URL", bad_database)
        .output()
        .unwrap();
    let malformed = test.assert_error(malformed, 2, "invalid");
    assert!(malformed["message"].as_str().unwrap().contains("argument"));

    let missing = test.working_dir.path().join("missing.json");
    let unreadable = test
        .command(&[
            "events",
            "emit",
            "ext.cli.missing",
            "--file",
            missing.to_str().unwrap(),
            "--json",
        ])
        .env("MOLDS_DATABASE_URL", bad_database)
        .output()
        .unwrap();
    let unreadable = test.assert_error(unreadable, 2, "invalid");
    assert!(
        unreadable["message"]
            .as_str()
            .unwrap()
            .contains(missing.to_str().unwrap())
    );

    let oversized = test.working_dir.path().join("too-large.json");
    fs::write(
        &oversized,
        vec![b' '; EXTENSION_EVENT_PAYLOAD_MAX_BYTES + 1],
    )
    .unwrap();
    let too_large = test
        .command(&[
            "events",
            "emit",
            "ext.cli.oversized",
            "--file",
            oversized.to_str().unwrap(),
            "--json",
        ])
        .env("MOLDS_DATABASE_URL", bad_database)
        .output()
        .unwrap();
    let too_large = test.assert_error(too_large, 2, "invalid");
    assert!(too_large["message"].as_str().unwrap().contains("256 KiB"));
}

#[test]
fn invalid_emit_event_types_fail_before_database_connection() {
    let test = CliTest::bare('n');
    let unreachable = "postgresql://127.0.0.1:1/molds?connect_timeout=1";
    let oversized = format!("ext.{}", "a".repeat(197));

    for event_type in ["ext.", "core.test", "ext.bad/slash", &oversized] {
        let output = test
            .command(&["events", "emit", event_type, "{}", "--json"])
            .env("MOLDS_DATABASE_URL", unreachable)
            .output()
            .unwrap();
        let error = test.assert_error(output, 2, "invalid");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("ext.[A-Za-z0-9._-]+"), "{message}");
        assert!(message.contains("200 bytes"), "{message}");
    }
}

#[test]
fn emit_source_conflicts_use_json_parser_errors_and_file_dash_is_literal() {
    let test = CliTest::with_project('d');
    let conflict = test.assert_error(
        test.run(&[
            "events",
            "emit",
            "ext.cli.conflict",
            "{}",
            "--stdin",
            "--json",
        ]),
        2,
        "invalid",
    );
    assert!(
        conflict["message"]
            .as_str()
            .unwrap()
            .contains("cannot be used")
    );

    fs::write(test.working_dir.path().join("-"), b"true").unwrap();
    test.assert_success(test.run(&["events", "emit", "ext.cli.dash", "--file", "-", "--json"]));
    assert_eq!(
        emitted_payload(&test, "ext.cli.dash"),
        serde_json::json!(true)
    );
}

#[test]
fn emit_tail_and_follow_cross_the_real_process_boundary() {
    let test = CliTest::with_project('e');
    let seed = test.assert_success(test.run(&[
        "events",
        "emit",
        "ext.cli.seed",
        "{\"seed\":true}",
        "--json",
    ]));
    let cursor = seed["result"]["cursor"].as_str().unwrap().to_string();

    let tail = test.assert_success(test.run(&["events", "--json"]));
    assert!(
        tail["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| { event["event_type"] == "ext.cli.seed" })
    );
    assert!(
        tail["result"]["start_cursor"]
            .as_str()
            .unwrap()
            .ends_with(":0")
    );
    assert_eq!(tail["result"]["reset_required"], false);
    assert_eq!(tail["result"]["has_more"], false);

    let mut child = test
        .command(&[
            "events", "--follow", "--since", &cursor, "--limit", "1", "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
        let _ = sender.send(result);
    });

    std::thread::sleep(Duration::from_millis(100));
    test.assert_success(test.run(&[
        "events",
        "emit",
        "ext.cli.followed",
        "{\"ok\":true}",
        "--json",
    ]));

    let followed = receiver.recv_timeout(Duration::from_secs(10));
    let _ = child.kill();
    let output = child.wait_with_output().unwrap();
    reader.join().unwrap();
    let line = followed
        .expect("follower did not produce an event")
        .unwrap();
    assert!(!line.is_empty(), "{}", text(&output.stderr));
    let envelope: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(envelope["schema_version"], WIRE_SCHEMA_VERSION);
    assert!(
        envelope["result"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|event| event["event_type"] == "ext.cli.followed")
    );
    assert_eq!(envelope["result"]["events"].as_array().unwrap().len(), 1);
    assert_eq!(envelope["result"]["has_more"], false);
}

#[test]
fn rendered_events_label_resume_metadata_distinctly() {
    let test = CliTest::with_project('m');
    test.assert_success(test.run(&["events", "emit", "ext.cli.rendered", "{}", "--json"]));

    let rendered = test.run(&["events"]);
    assert!(rendered.status.success(), "{}", text(&rendered.stderr));
    let output = text(&rendered.stdout);
    assert!(output.contains("\nresume_cursor\t"));
    assert!(output.contains("\nhas_earlier\t"));
    assert!(output.contains("\nhas_more\t"));
    assert!(!output.contains("\ncursor\t"));

    // An actor label is whatever a SQL caller of `api_v1.emit()` says; only
    // the CLI refuses control characters in its own. Rendered beside the
    // principal, the label must stay one column of one line and carry no
    // control byte, or it could forge a row or hide the role that really wrote.
    let hostile = "forged\tmolds_app\nrow\u{1b}[2J\u{7}\u{9b}";
    postgres::Client::connect(&test.database_url, postgres::NoTls)
        .unwrap()
        .execute(
            "select api_v1.emit($1, 'ext.cli.hostile', '{}', $2)",
            &[&test.project, &hostile],
        )
        .unwrap();
    let rendered = test.run(&["events", "--limit", "1"]);
    assert!(rendered.status.success(), "{}", text(&rendered.stderr));
    let output = text(&rendered.stdout);
    let event = output.lines().next().unwrap();
    assert_eq!(output.lines().count(), 4, "{output:?}");
    assert!(!event.contains(|c: char| c.is_control() && c != '\t'));
    let columns: Vec<&str> = event.split('\t').collect();
    assert_eq!(columns.len(), 6, "{event:?}");
    assert_eq!(serde_json::from_str::<String>(columns[3]).unwrap(), hostile);
    let stored = test.assert_success(test.run(&["events", "--limit", "1", "--json"]));
    let stored = &stored["result"]["events"][0];
    assert_eq!(stored["actor"], hostile);
    assert_eq!(columns[4], stored["session_principal"]);
}

#[test]
fn reset_required_is_a_structured_nonzero_error() {
    let test = CliTest::with_project('r');
    let seed = test.assert_success(test.run(&[
        "events",
        "emit",
        "ext.cli.before_restore",
        "{}",
        "--json",
    ]));
    let old_cursor = seed["result"]["cursor"].as_str().unwrap();
    let mut database = postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    database
        .execute(
            "update projects set stream_epoch = $2 where name = $1",
            &[&test.project, &"restoredstream"],
        )
        .unwrap();

    let one_shot = test.run(&["events", "--since", old_cursor, "--json"]);
    assert_eq!(one_shot.status.code(), Some(24));
    assert!(one_shot.stdout.is_empty());
    let one_shot_error: Value = serde_json::from_slice(&one_shot.stderr).unwrap();
    assert_eq!(one_shot_error["error"], "reset_required");
    assert_eq!(one_shot_error["exit_code"], 24);
    assert!(
        one_shot_error["start_cursor"]
            .as_str()
            .unwrap()
            .starts_with("restoredstream:")
    );

    let rendered = test.run(&["events", "--since", old_cursor]);
    assert_eq!(rendered.status.code(), Some(24));
    assert!(rendered.stdout.is_empty());
    let rendered_error = text(&rendered.stderr);
    assert!(rendered_error.contains("discard derived state"));
    assert!(rendered_error.contains("restoredstream:"));

    let mut child = test
        .command(&["events", "--follow", "--since", old_cursor, "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The follower must exit by itself. The ceiling only ends a follower
    // that kept streaming, and is far above any startup time under load.
    let deadline = Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("follower did not exit after reset_required");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(24));
    assert!(output.stdout.is_empty());
    let envelope: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(envelope["error"], "reset_required");
    assert_eq!(envelope["exit_code"], 24);
    assert!(
        envelope["start_cursor"]
            .as_str()
            .unwrap()
            .starts_with("restoredstream:")
    );
}

#[test]
fn from_start_pages_without_silently_treating_the_tail_as_history() {
    let test = CliTest::with_project('h');
    let operations = (0..120)
        .map(|index| {
            serde_json::json!({
                "op": "emit",
                "event_type": "ext.cli.history",
                "payload": {"index": index}
            })
        })
        .collect::<Vec<_>>();
    test.assert_success(test.run_with_stdin(
        &["batch", "--stdin", "--json"],
        &serde_json::to_vec(&operations).unwrap(),
    ));

    let tail = test.assert_success(test.run(&["events", "--json"]));
    assert_eq!(tail["result"]["events"].as_array().unwrap().len(), 100);
    assert_eq!(tail["result"]["has_earlier"], true);
    assert_eq!(tail["result"]["has_more"], false);

    let first = test.assert_success(test.run(&["events", "--from-start", "--json"]));
    assert_eq!(first["result"]["events"].as_array().unwrap().len(), 100);
    assert_eq!(
        first["result"]["events"][0]["event_type"],
        "project.registered"
    );
    assert_eq!(first["result"]["has_earlier"], false);
    assert_eq!(first["result"]["has_more"], true);
    let cursor = first["result"]["resume_cursor"].as_str().unwrap();

    let second = test.assert_success(test.run(&["events", "--since", cursor, "--json"]));
    assert_eq!(second["result"]["events"].as_array().unwrap().len(), 21);
    assert_eq!(second["result"]["has_earlier"], true);
    assert_eq!(second["result"]["has_more"], false);
}

#[test]
fn event_limits_fail_before_database_connection_and_conflict_with_emit() {
    let test = CliTest::bare('l');
    let unreachable = "postgresql://127.0.0.1:1/molds?connect_timeout=1";
    for limit in ["0", "-1", "101", "nope"] {
        let output = test
            .command(&["events", "--limit", limit, "--json"])
            .env("MOLDS_DATABASE_URL", unreachable)
            .output()
            .unwrap();
        let error = test.assert_error(output, 2, "invalid");
        assert!(error["message"].as_str().unwrap().contains("events limit"));
    }

    let conflict = test.assert_error(
        test.run(&[
            "events",
            "--limit",
            "1",
            "emit",
            "ext.cli.conflict",
            "{}",
            "--json",
        ]),
        2,
        "invalid",
    );
    assert!(
        conflict["message"]
            .as_str()
            .unwrap()
            .contains("cannot be used")
    );
}

#[test]
fn events_mold_filters_by_mold_and_selects_project_from_mold_id() {
    let test = CliTest::with_project('f');
    let m1 = test.assert_success(test.run(&["create", "First", "--json"]));
    let m1_id = m1["result"]["id"].as_str().unwrap().to_string();
    let m2 = test.assert_success(test.run(&["create", "Second", "--json"]));
    let m2_id = m2["result"]["id"].as_str().unwrap().to_string();
    test.assert_success(test.run(&[
        "title",
        &m1_id,
        "First updated",
        "--base-revision",
        "1",
        "--json",
    ]));
    test.assert_success(test.run(&[
        "title",
        &m2_id,
        "Second updated",
        "--base-revision",
        "1",
        "--json",
    ]));

    // Mismatched --project is rejected before touching PostgreSQL.
    let unreachable = "postgresql://app:pw@127.0.0.1:1/molds?connect_timeout=1&sslmode=disable";
    let mismatch = test
        .command(&["--project", "other", "events", "--mold", &m1_id, "--json"])
        .env("MOLDS_DATABASE_URL", unreachable)
        .output()
        .unwrap();
    test.assert_error(mismatch, 2, "invalid");

    // A malformed .molds-project is ignored because --mold selects the project.
    fs::write(test.working_dir.path().join(".molds-project"), "BAD\n").unwrap();
    let filtered = test.assert_success(test.run(&["events", "--mold", &m1_id, "--json"]));
    let events = filtered["result"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event["mold"] == m1_id));
}

#[test]
fn events_type_reads_one_type_in_the_cli_and_sessions_and_refuses_unknown_types() {
    let test = CliTest::with_project('y');
    let unreachable = "postgresql://app:pw@127.0.0.1:1/molds?connect_timeout=1&sslmode=disable";
    for invalid in ["core.bogus", "journal", "ext."] {
        let output = test
            .command(&["events", "--type", invalid, "--json"])
            .env("MOLDS_DATABASE_URL", unreachable)
            .output()
            .unwrap();
        test.assert_error(output, 2, "invalid");
    }

    test.assert_success(test.run(&["events", "emit", "ext.cli.journal", "{\"n\":1}", "--json"]));
    test.assert_success(test.run(&["create", "Noise", "--json"]));
    test.assert_success(test.run(&["events", "emit", "ext.cli.other", "{}", "--json"]));
    let replay = test.assert_success(test.run(&[
        "events",
        "--type",
        "ext.cli.journal",
        "--from-start",
        "--json",
    ]));
    let events = replay["result"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["payload"]["n"], 1);
    // The cursor moves past the trailing events of other types.
    let resume = replay["result"]["resume_cursor"].as_str().unwrap();
    assert!(resume.ends_with(":4"), "{resume}");

    // In a session the same arguments give the same page.
    let frame = serde_json::json!({
        "id": "typed",
        "argv": ["events", "--type", "ext.cli.journal", "--since", resume],
    })
    .to_string();
    let output = test.run_with_stdin(&["session"], format!("{frame}\n").as_bytes());
    assert!(output.status.success(), "{}", text(&output.stderr));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["exit_code"], 0, "{response}");
    let page = &response["envelope"]["result"];
    assert_eq!(page["events"].as_array().unwrap().len(), 0);
    assert_eq!(page["resume_cursor"], resume);
}

#[test]
fn events_section_reads_one_sections_writes_in_the_cli_and_sessions() {
    let test = CliTest::with_project('o');
    let unreachable = "postgresql://app:pw@127.0.0.1:1/molds?connect_timeout=1&sslmode=disable";
    // A malformed name, and a type --section can never return, fail before
    // any database work.
    for refused in [
        &["--section", " Review"][..],
        &["--section", "Review", "--type", "core.title_set"][..],
    ] {
        let mut args = vec!["events"];
        args.extend_from_slice(refused);
        args.push("--json");
        let output = test
            .command(&args)
            .env("MOLDS_DATABASE_URL", unreachable)
            .output()
            .unwrap();
        test.assert_error(output, 2, "invalid");
    }

    let first = test.assert_success(test.run(&["create", "First", "--json"]));
    let first = first["result"]["id"].as_str().unwrap().to_string();
    let second = test.assert_success(test.run(&["create", "Second", "--json"]));
    let second = second["result"]["id"].as_str().unwrap().to_string();
    for (mold, section) in [(&first, "Review"), (&second, "Notes"), (&second, "Review")] {
        let output = test.run_with_stdin(
            &["section", "append", mold, section, "--stdin", "--json"],
            b"text",
        );
        test.assert_success(output);
    }
    test.assert_success(test.run(&["events", "emit", "ext.cli.other", "{}", "--json"]));

    let replay =
        test.assert_success(test.run(&["events", "--section", "Review", "--from-start", "--json"]));
    let events = replay["result"]["events"].as_array().unwrap();
    let molds = events
        .iter()
        .map(|event| event["mold"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(molds, [first.as_str(), second.as_str()]);
    assert!(
        events
            .iter()
            .all(|event| event["payload"]["section"] == "Review")
    );
    // The cursor moves past the trailing events it skipped.
    let resume = replay["result"]["resume_cursor"].as_str().unwrap();
    assert!(resume.ends_with(":7"), "{resume}");

    let one_mold = test.assert_success(test.run(&[
        "events",
        "--section",
        "Review",
        "--mold",
        &second,
        "--type",
        "core.section_append",
        "--json",
    ]));
    let events = one_mold["result"]["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["mold"], second.as_str());

    // In a session the same arguments give the same page.
    let frame = serde_json::json!({
        "id": "section",
        "argv": ["events", "--section", "Review", "--since", resume],
    })
    .to_string();
    let output = test.run_with_stdin(&["session"], format!("{frame}\n").as_bytes());
    assert!(output.status.success(), "{}", text(&output.stderr));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["exit_code"], 0, "{response}");
    let page = &response["envelope"]["result"];
    assert_eq!(page["events"].as_array().unwrap().len(), 0);
    assert_eq!(page["resume_cursor"], resume);
}
