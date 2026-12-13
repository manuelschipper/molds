use crate::support::CliTest;

#[test]
fn create_is_idempotent_and_does_not_write_a_binding() {
    let test = CliTest::with_project('p');
    let other = format!("{}x", test.project);

    let created_output = test
        .command(&["projects", "create", &other, "--json"])
        .env("MOLDS_ADMIN_URL", &test.database_url)
        .output()
        .unwrap();
    assert!(created_output.stderr.is_empty());
    let created = test.assert_success(created_output);
    assert_eq!(created["result"]["project"], other);
    assert_eq!(created["result"]["registered"], true);
    assert!(!test.working_dir.path().join(".molds-project").exists());

    let repeated = test.assert_success(
        test.command(&["projects", "create", &other, "--json"])
            .env("MOLDS_ADMIN_URL", &test.database_url)
            .output()
            .unwrap(),
    );
    assert_eq!(repeated["result"]["registered"], false);
}

#[test]
fn list_returns_registered_names_in_order() {
    let test = CliTest::with_project('v');
    let later = format!("{}z", test.project);
    test.store().project_register(&later).unwrap();

    let listed_output = test.run(&["projects", "list", "--json"]);
    assert!(listed_output.stderr.is_empty());
    let listed = test.assert_success(listed_output);
    let names = listed["result"].as_array().unwrap();
    let first = names.iter().position(|name| name == &test.project).unwrap();
    let second = names.iter().position(|name| name == &later).unwrap();
    assert!(first < second);
}

#[test]
fn archive_keeps_reads_and_refuses_writes_until_unarchive() {
    let test = CliTest::with_project('q');
    let project = test.project.clone();
    let created = test.assert_success(test.run(&["create", "Kept", "--json"]));
    let id = created["result"]["id"].as_str().unwrap().to_string();
    let other = test.assert_success(test.run(&["create", "Other", "--json"]));
    let other = other["result"]["id"].as_str().unwrap().to_string();
    let retitle = [
        "title",
        id.as_str(),
        "Before archive",
        "--base-revision",
        "1",
        "--idempotency-key",
        "before-archive",
        "--json",
    ];
    test.assert_success(test.run(&retitle));

    // A live lease is a run in progress, so archive waits for it.
    let claimed = test.assert_success(test.run(&["lease", "claim", &id, "--json"]));
    let token = claimed["result"]["token"].as_str().unwrap().to_string();
    let held = test.assert_error(
        test.run(&["projects", "archive", &project, "--json"]),
        21,
        "lease_held",
    );
    assert_eq!(held["holder"], "cli-test");
    test.assert_success(test.run(&["lease", "release", &token, "--json"]));
    let short =
        test.assert_success(test.run(&["lease", "claim", &id, "short", "--ttl", "1", "--json"]));
    std::thread::sleep(std::time::Duration::from_millis(1100));

    let archive = [
        "projects",
        "archive",
        &project,
        "--idempotency-key",
        "retire",
        "--json",
    ];
    let archived = test.assert_success(test.run(&archive));
    assert_eq!(
        archived["result"],
        serde_json::json!({"project": project, "archived": true, "changed": true, "reused": false})
    );
    let again = test.assert_success(test.run(&["projects", "archive", &project, "--json"]));
    assert_eq!(again["result"]["changed"], false);
    let listed = |archived: bool| {
        let mut args = vec!["projects", "list", "--json"];
        if archived {
            args.push("--archived");
        }
        let names = test.assert_success(test.run(&args))["result"].clone();
        names.as_array().unwrap().contains(&project.clone().into())
    };
    assert!(!listed(false));
    assert!(listed(true));

    // Every read works; the stream ends with the archive event.
    test.assert_success(test.run(&["show", &id, "--json"]));
    test.assert_success(test.run(&["show", &id, "--revisions", "--json"]));
    test.assert_success(test.run(&["list", "--json"]));
    let events = test.assert_success(test.run(&["events", "--from-start", "--json"]));
    let last = events["result"]["events"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(last["event_type"], "core.project_archived");
    let query = format!("select archived_at from api_v1.projects where project = '{project}'");
    let row = test.assert_success(test.run(&["sql", &query, "--json"]));
    assert!(!row["result"]["rows"][0]["archived_at"].is_null(), "{row}");
    let status = test.assert_success(test.run(&["status", "--json"]));
    assert_eq!(
        status["result"]["issues"],
        serde_json::json!(["project_archived"])
    );

    // Every write is refused, naming the way back; a key stored before the
    // archive still replays.
    let replayed = test.assert_success(test.run(&retitle));
    assert_eq!(replayed["result"]["reused"], true);
    let short_token = short["result"]["token"].as_str().unwrap();
    for args in [
        &[
            "title",
            &id,
            "After archive",
            "--base-revision",
            "2",
            "--json",
        ][..],
        &["states", "add", "review", "--json"],
        &["edge", "add", &id, "blocks", &other, "--json"],
        &["profile", "activate", "default", "--json"],
        &["lease", "claim", &id, "--json"],
        &["lease", "beat", short_token, "--json"],
        &["projects", "create", &project, "--json"],
    ] {
        let refused = test.assert_error(test.run(args), 33, "project_archived");
        let message = refused["message"].as_str().unwrap();
        assert!(
            message.contains(&format!("molds projects unarchive {project}")),
            "{message}"
        );
    }
    let batch = br#"[{"op":"create","title":"Batched"}]"#;
    test.assert_error(
        test.run_with_stdin(&["batch", "--stdin", "--json"], batch),
        33,
        "project_archived",
    );
    test.assert_error(
        test.run_with_stdin(
            &["events", "emit", "ext.cli.frozen", "--stdin", "--json"],
            b"{}",
        ),
        33,
        "project_archived",
    );

    let unarchived = test.assert_success(test.run(&["projects", "unarchive", &project, "--json"]));
    assert_eq!(unarchived["result"]["changed"], true);
    assert!(listed(false));
    // The old archive's key answers from its receipt and archives nothing.
    let replayed = test.assert_success(test.run(&archive));
    assert_eq!(replayed["result"]["reused"], true);
    assert!(listed(false));
    test.assert_success(test.run(&[
        "title",
        &id,
        "After archive",
        "--base-revision",
        "2",
        "--json",
    ]));
    let events = test.assert_success(test.run(&["events", "--from-start", "--json"]));
    let types: Vec<_> = events["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["event_type"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        types[types.len() - 3..],
        [
            "core.project_archived",
            "core.project_unarchived",
            "core.title_set"
        ]
    );
}
