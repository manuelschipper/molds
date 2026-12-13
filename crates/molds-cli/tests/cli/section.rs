use crate::support::{CliTest, mold_title};

#[test]
fn section_set_accepts_stdin_and_append_accepts_files() {
    let test = CliTest::with_project('n');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Sections"), None, None, None)
        .unwrap();

    // Bytes that are not UTF-8 are refused, never stored lossily; the write
    // below still succeeds from revision 1.
    test.assert_error(
        test.run_with_stdin(
            &[
                "section",
                "set",
                &created.id,
                "notes",
                "--stdin",
                "--base-revision",
                "1",
                "--json",
            ],
            b"not utf-8: \xff\n",
        ),
        2,
        "invalid",
    );

    test.assert_success(test.run_with_stdin(
        &[
            "section",
            "set",
            &created.id,
            "notes",
            "--stdin",
            "--base-revision",
            "1",
            "--json",
        ],
        b"section from stdin\n<!-- molds:end -->\n",
    ));
    // A marker-like line is stored as written; only the rendered document
    // escapes it.
    let section =
        test.assert_success(test.run(&["show", &created.id, "--section", "notes", "--json"]));
    assert_eq!(section["result"], "section from stdin\n<!-- molds:end -->");
    let shown = test.run(&["show", &created.id]);
    assert!(shown.status.success());
    assert!(String::from_utf8_lossy(&shown.stdout).contains("\n<!-- molds\\:end -->\n"));

    let section_file = test.working_dir.path().join("section.txt");
    std::fs::write(&section_file, "section from file\n").unwrap();
    test.assert_success(test.run(&[
        "section",
        "append",
        &created.id,
        "notes",
        "--file",
        section_file.to_str().unwrap(),
        "--json",
    ]));
    let section =
        test.assert_success(test.run(&["show", &created.id, "--section", "notes", "--json"]));
    assert_eq!(
        section["result"],
        "section from stdin\n<!-- molds:end -->\n\nsection from file"
    );
}

#[test]
fn section_set_and_remove_require_a_base_revision_that_append_does_not() {
    let test = CliTest::with_project('o');
    let created = test
        .store()
        .mold_create(
            &test.project,
            &mold_title("Guarded sections"),
            None,
            None,
            None,
        )
        .unwrap();

    let error = test.assert_error(
        test.run_with_stdin(
            &["section", "set", &created.id, "notes", "--stdin", "--json"],
            b"unguarded",
        ),
        2,
        "invalid",
    );
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("--base-revision"), "{message}");

    test.assert_success(test.run_with_stdin(
        &[
            "section",
            "append",
            &created.id,
            "notes",
            "--stdin",
            "--json",
        ],
        b"appended",
    ));
    let section =
        test.assert_success(test.run(&["show", &created.id, "--section", "notes", "--json"]));
    assert_eq!(section["result"], "appended");

    test.assert_error(
        test.run(&["section", "remove", &created.id, "notes", "--json"]),
        2,
        "invalid",
    );
    let removed = test.assert_success(test.run(&[
        "section",
        "remove",
        &created.id,
        "notes",
        "--base-revision",
        "2",
        "--json",
    ]));
    assert_eq!(removed["result"]["revision"], 3);
    test.assert_error(
        test.run(&["show", &created.id, "--section", "notes", "--json"]),
        30,
        "not_found",
    );
}

#[test]
fn cas_conflict_reports_the_current_revision_and_changed_sections() {
    let test = CliTest::with_project('c');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Conflicted"), None, None, None)
        .unwrap();

    test.assert_success(test.run_with_stdin(
        &[
            "section",
            "set",
            &created.id,
            "Findings",
            "--stdin",
            "--base-revision",
            "1",
            "--json",
        ],
        b"first pass",
    ));
    test.assert_success(test.run_with_stdin(
        &[
            "section",
            "set",
            &created.id,
            "Log",
            "--stdin",
            "--base-revision",
            "2",
            "--json",
        ],
        b"another writer",
    ));

    // A writer still on revision 2 learns that only a disjoint section moved,
    // so it can retry without rereading the mold.
    let disjoint = test.assert_error(
        test.run_with_stdin(
            &[
                "section",
                "set",
                &created.id,
                "Findings",
                "--stdin",
                "--base-revision",
                "2",
                "--json",
            ],
            b"second pass",
        ),
        20,
        "cas_conflict",
    );
    assert_eq!(disjoint["current_revision"], 3);
    assert_eq!(disjoint["changed"]["title"], false);
    assert_eq!(disjoint["changed"]["state"], false);
    assert_eq!(disjoint["changed"]["fields"], serde_json::json!([]));
    assert_eq!(disjoint["changed"]["sections"], serde_json::json!(["Log"]));
    assert_eq!(disjoint["target_changed"], false);

    // `--rebase` makes that retry part of the write.
    let retried = test.assert_success(test.run_with_stdin(
        &[
            "section",
            "set",
            &created.id,
            "Findings",
            "--stdin",
            "--base-revision",
            "2",
            "--rebase",
            "--json",
        ],
        b"second pass",
    ));
    assert_eq!(retried["result"]["revision"], 4);

    // The same-scope collision still names the caller's own target, which is
    // the signal to reread instead of retrying.
    let collision = test.assert_error(
        test.run_with_stdin(
            &[
                "section",
                "set",
                &created.id,
                "Findings",
                "--stdin",
                "--base-revision",
                "3",
                "--json",
            ],
            b"third pass",
        ),
        20,
        "cas_conflict",
    );
    assert_eq!(collision["current_revision"], 4);
    assert_eq!(
        collision["changed"]["sections"],
        serde_json::json!(["Findings"])
    );
    assert_eq!(collision["target_changed"], true);

    // A base revision that never existed carries no diff, only the revision.
    let unknown = test.assert_error(
        test.run_with_stdin(
            &[
                "section",
                "set",
                &created.id,
                "Findings",
                "--stdin",
                "--base-revision",
                "99",
                "--json",
            ],
            b"fourth pass",
        ),
        20,
        "cas_conflict",
    );
    assert_eq!(unknown["current_revision"], 4);
    assert!(unknown.get("changed").is_none());

    // Rendered output states the same recovery in prose, and offers the
    // revision to retry at only when that retry cannot overwrite the winner.
    let rendered = test.run_with_stdin(
        &[
            "section",
            "set",
            &created.id,
            "Findings",
            "--stdin",
            "--base-revision",
            "3",
        ],
        b"fifth pass",
    );
    assert_eq!(rendered.status.code(), Some(20));
    let message = crate::support::text(&rendered.stderr);
    assert!(message.contains("current revision 4"), "{message}");
    assert!(message.contains("sections [Findings]"), "{message}");
    assert!(!message.contains("--base-revision"), "{message}");
}
