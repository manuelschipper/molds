use crate::support::{CliTest, mold_title};

#[test]
fn set_parses_json_fields_and_writes_them() {
    let test = CliTest::with_project('f');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Fields"), None, None, None)
        .unwrap();

    test.assert_success(test.run(&[
        "set",
        &created.id,
        "priority=3",
        "meta={\"ok\":true}",
        "--base-revision",
        "1",
        "--json",
    ]));
    let shown = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(shown["result"]["document"]["fields"]["priority"], 3);
    assert_eq!(shown["result"]["document"]["fields"]["meta"]["ok"], true);

    let error = test.assert_error(
        test.run(&[
            "set",
            &created.id,
            "owner=dana",
            "--base-revision",
            "2",
            "--json",
        ]),
        2,
        "invalid",
    );
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("invalid JSON for field \"owner\""));
    assert!(message.contains("'KEY=\"text\"'"));
}

#[test]
fn values_that_would_not_read_back_unchanged_are_refused() {
    let test = CliTest::with_project('j');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Values"), None, None, None)
        .unwrap();
    let max_depth = molds_contract::json_value::JSON_VALUE_MAX_DEPTH;
    let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));

    let too_deep = format!("k={}", nested(max_depth + 1));
    for field in [
        too_deep.as_str(),
        "k=12345678901234567890123",
        "k=1e-400",
        "k=\"a\\u0000b\"",
    ] {
        test.assert_error(
            test.run(&["set", &created.id, field, "--base-revision", "1", "--json"]),
            2,
            "invalid",
        );
    }
    test.assert_error(
        test.run(&[
            "events",
            "emit",
            "ext.deep",
            &nested(max_depth + 1),
            "--json",
        ]),
        2,
        "invalid",
    );
    test.assert_error(
        test.run_with_stdin(
            &[
                "section",
                "set",
                &created.id,
                "Notes",
                "--stdin",
                "--base-revision",
                "1",
                "--json",
            ],
            b"a\0b",
        ),
        2,
        "invalid",
    );
    let document = String::from_utf8(test.run(&["show", &created.id]).stdout).unwrap();
    for edited in [
        document.replace(
            "state: \"open\"\n",
            "state: \"open\"\nfield \"k\": 9007199254740993.5\n",
        ),
        document.replace("state: \"open\"", "state: \"op\\u0000en\""),
    ] {
        assert_ne!(edited, document);
        test.assert_error(
            test.run_with_stdin(
                &["apply", &created.id, "--stdin", "--json"],
                edited.as_bytes(),
            ),
            2,
            "invalid",
        );
    }

    // The deepest accepted value and numbers PostgreSQL spells differently
    // are stored, read back through the mold and its events, and hashed as
    // stored; writing them again changes nothing.
    let deepest = format!("deep={}", nested(max_depth));
    let fields = [deepest.as_str(), "zero=-0.0", "big=1e19"];
    for (base_revision, changed) in [("1", true), ("2", false)] {
        let mut arguments = vec!["set", created.id.as_str()];
        arguments.extend(fields);
        arguments.extend(["--base-revision", base_revision, "--json"]);
        let written = test.assert_success(test.run(&arguments));
        assert_eq!(written["result"]["changed"], changed);
        assert_eq!(written["result"]["revision"], 2);
    }
    let shown = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(shown["result"]["document"]["revision"], 2);
    assert_eq!(
        shown["result"]["document"]["fields"]["zero"].to_string(),
        "0.0"
    );
    assert_eq!(
        shown["result"]["document"]["fields"]["big"].to_string(),
        "10000000000000000000"
    );
    test.assert_success(test.run(&["events", "--from-start", "--json"]));
    let rendered = String::from_utf8(test.run(&["show", &created.id]).stdout).unwrap();
    let revisions = test.assert_success(test.run(&["show", &created.id, "--revisions", "--json"]));
    let stored_hash = revisions["result"][1]["content_hash"].as_str().unwrap();
    assert!(
        rendered.contains(&format!("hash: \"{stored_hash}\"")),
        "{rendered}"
    );
}

#[test]
fn cas_conflict_reports_changed_field_keys() {
    let test = CliTest::with_project('h');
    let created = test
        .store()
        .mold_create(
            &test.project,
            &mold_title("Contended fields"),
            None,
            None,
            None,
        )
        .unwrap();

    test.assert_success(test.run(&[
        "set",
        &created.id,
        "priority=1",
        "--base-revision",
        "1",
        "--json",
    ]));
    test.assert_success(test.run(&[
        "set",
        &created.id,
        "attempts=2",
        "--base-revision",
        "2",
        "--json",
    ]));

    let conflict = test.assert_error(
        test.run(&[
            "set",
            &created.id,
            "priority=5",
            "--base-revision",
            "2",
            "--json",
        ]),
        20,
        "cas_conflict",
    );
    assert_eq!(conflict["current_revision"], 3);
    assert_eq!(
        conflict["changed"]["fields"],
        serde_json::json!(["attempts"])
    );
    assert_eq!(conflict["changed"]["sections"], serde_json::json!([]));
    assert_eq!(conflict["changed"]["title"], false);
    assert_eq!(conflict["changed"]["state"], false);
}
