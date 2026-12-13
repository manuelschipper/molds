use crate::support::{CliTest, field_key, mold_title, revision, section_name, state_name, text};
use molds_contract::mold_id::MoldId;
use molds_contract::results::LIST_PAGE_MAX_BYTES;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[test]
fn invalid_values_and_foreign_cursors_fail_before_database_connection() {
    let test = CliTest::bare('g');
    let unreachable = "postgresql://bad:bad@127.0.0.1:1/molds?connect_timeout=1";
    let output = test
        .command(&["list", "--limit", "0", "--json"])
        .env("MOLDS_DATABASE_URL", unreachable)
        .output()
        .unwrap();
    test.assert_error(output, 2, "invalid");
    let mismatch = test
        .command(&["list", "--project", "work", "--after", "other-1", "--json"])
        .env("MOLDS_DATABASE_URL", unreachable)
        .output()
        .unwrap();
    let mismatch = test.assert_error(mismatch, 2, "invalid");
    assert!(
        mismatch["message"]
            .as_str()
            .unwrap()
            .contains("omit --project")
    );
}

#[test]
fn list_returns_stable_rows_and_state_filters() {
    let test = CliTest::with_project('l');
    let mut store = test.store();
    let first = store
        .mold_create(
            &test.project,
            &mold_title("First"),
            None,
            Some(&state_name("open")),
            None,
        )
        .unwrap();
    store
        .mold_create(
            &test.project,
            &mold_title("Second"),
            None,
            Some(&state_name("closed")),
            None,
        )
        .unwrap();

    let all = test.assert_success(test.run(&["list", "--json"]));
    assert_eq!(all["result"]["molds"].as_array().unwrap().len(), 2);
    assert_eq!(all["result"]["molds"][0]["id"], first.id);
    assert_eq!(all["result"]["has_more"], false);
    assert_eq!(all["result"]["next_after"], Value::Null);

    let closed = test.assert_success(test.run(&["list", "--state", "closed", "--json"]));
    assert_eq!(closed["result"]["molds"].as_array().unwrap().len(), 1);
    assert_eq!(closed["result"]["molds"][0]["state"], "closed");

    // A state outside the vocabulary is a mistake, not an empty backlog.
    test.assert_error(
        test.run(&["list", "--state", "closd", "--json"]),
        2,
        "invalid",
    );

    // `--type` filters alone and with `--state`, which then names a state
    // of that type.
    test.assert_success(test.run(&["types", "add", "epic", "--json"]));
    test.assert_success(test.run(&["states", "add", "review", "--type", "epic", "--json"]));
    let epic = test.assert_success(test.run(&[
        "create", "Epic", "--type", "epic", "--state", "closed", "--json",
    ]));
    let epics = test.assert_success(test.run(&["list", "--type", "epic", "--json"]));
    assert_eq!(epics["result"]["molds"].as_array().unwrap().len(), 1);
    assert_eq!(epics["result"]["molds"][0]["type"], "epic");
    let closed =
        test.assert_success(test.run(&["list", "--type", "mold", "--state", "closed", "--json"]));
    assert_eq!(closed["result"]["molds"].as_array().unwrap().len(), 1);
    assert_ne!(closed["result"]["molds"][0]["id"], epic["result"]["id"]);
    for filter in [
        &["list", "--type", "story", "--json"][..],
        &["list", "--type", "mold", "--state", "review", "--json"],
    ] {
        test.assert_error(test.run(filter), 2, "invalid");
    }
}

#[test]
fn human_list_is_empty_when_the_project_has_no_molds() {
    let test = CliTest::with_project('z');
    let output = test.run(&["list"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(output.stdout.is_empty());
    assert!(!text(&output.stderr).contains("more molds"));
}

#[test]
fn list_without_a_selected_project_is_invalid() {
    let test = CliTest::with_project('u');
    let output = test
        .command(&["list", "--json"])
        .env_remove("MOLDS_PROJECT")
        .output()
        .unwrap();
    let error = test.assert_error(output, 2, "invalid");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("no project selected")
    );
}

#[test]
fn since_is_inclusive_and_independent_of_the_database_timezone() {
    let test = CliTest::with_project('t');
    let mut store = test.store();
    store
        .mold_create(&test.project, &mold_title("Before"), None, None, None)
        .unwrap();
    store
        .mold_create(&test.project, &mold_title("Boundary"), None, None, None)
        .unwrap();
    drop(store);

    let mut database = postgres::Client::connect(&test.database_url, postgres::NoTls).unwrap();
    database
        .execute(
            "update molds
                set updated_at = case seq
                    when 1 then '2026-08-01T09:59:59Z'::timestamptz
                    when 2 then '2026-08-01T10:00:00Z'::timestamptz
                end
              where project_id = (select id from projects where name = $1)",
            &[&test.project],
        )
        .unwrap();

    let mut database_url = url::Url::parse(&test.role_urls().app_url).unwrap();
    database_url
        .query_pairs_mut()
        .append_pair("options", "-ctimezone=Pacific/Honolulu");
    let run = |since: &str| {
        let output = test
            .command(&["list", "--since", since, "--json"])
            .env("MOLDS_DATABASE_URL", database_url.as_str())
            .output()
            .unwrap();
        test.assert_success(output)
    };
    let utc = run("2026-08-01T10:00:00Z");
    let offset = run("2026-08-01T12:00:00+02:00");
    let submicrosecond = run("2026-08-01T10:00:00.0000009Z");
    assert_eq!(utc["result"], offset["result"]);
    assert_eq!(utc["result"]["molds"].as_array().unwrap().len(), 1);
    assert_eq!(utc["result"]["molds"][0]["title"], "Boundary");
    assert!(
        submicrosecond["result"]["molds"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn list_emits_only_requested_projection_in_stored_order() {
    let test = CliTest::with_project('j');
    let mut store = test.store();
    let created = store
        .mold_create(&test.project, &mold_title("Attempt"), None, None, None)
        .unwrap();
    let id = MoldId::parse(&created.id).unwrap();
    store
        .fields_set(
            &id,
            BTreeMap::from([(field_key("campaign"), serde_json::json!("nahr-71"))]),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("Input"),
            &"i".repeat(100_000),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("Output"),
            "decision",
            revision(3),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("Evidence"),
            "facts\nline two",
            revision(4),
            false,
            None,
            None,
        )
        .unwrap();
    drop(store);

    let metadata = test.assert_success(test.run(&["list", "--json"]));
    let mold = &metadata["result"]["molds"][0];
    assert_eq!(
        mold.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<HashSet<_>>(),
        [
            "id",
            "title",
            "type",
            "state",
            "revision",
            "created_at",
            "updated_at"
        ]
        .map(str::to_string)
        .into_iter()
        .collect()
    );

    let selected = test.assert_success(test.run(&[
        "list",
        "--section",
        "Evidence",
        "--fields",
        "--section",
        "Output",
        "--section",
        "Output",
        "--section",
        "Missing",
        "--json",
    ]));
    let mold = &selected["result"]["molds"][0];
    assert_eq!(mold["fields"]["campaign"], "nahr-71");
    assert_eq!(
        mold["sections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|section| section["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Output", "Evidence"]
    );
    assert!(
        !serde_json::to_string(mold)
            .unwrap()
            .contains(&"i".repeat(1_000))
    );

    let missing =
        test.assert_success(test.run(&["list", "--fields", "--section", "Missing", "--json"]));
    assert!(missing["result"]["molds"][0]["fields"].is_object());
    assert_eq!(
        missing["result"]["molds"][0]["sections"],
        serde_json::json!([])
    );
}

#[test]
fn list_jsonl_and_json_channels_preserve_complete_pages() {
    let test = CliTest::with_project('h');
    let mut store = test.store();
    for index in 1..=3 {
        store
            .mold_create(
                &test.project,
                &mold_title(&format!("Mold {index}")),
                None,
                None,
                None,
            )
            .unwrap();
    }
    drop(store);

    let human = test.run(&["list", "--limit", "2"]);
    assert!(human.status.success(), "{}", text(&human.stderr));
    let lines = text(&human.stdout)
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    for line in lines {
        let mold: Value = serde_json::from_str(&line).unwrap();
        assert!(mold["id"].is_string());
    }
    let notice = text(&human.stderr);
    assert_eq!(notice.lines().count(), 1);
    assert!(notice.contains("continue with --after"));

    let complete = test.run(&[
        "list",
        "--after",
        &format!("{}-2", test.project),
        "--limit",
        "2",
    ]);
    assert!(complete.status.success(), "{}", text(&complete.stderr));
    assert_eq!(text(&complete.stdout).lines().count(), 1);
    assert!(complete.stderr.is_empty());

    let json = test.run(&["list", "--limit", "2", "--json"]);
    assert!(json.status.success(), "{}", text(&json.stderr));
    assert!(json.stderr.is_empty());
    let envelope: Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(envelope["result"]["molds"].as_array().unwrap().len(), 2);
}

#[test]
fn list_byte_pages_resume_and_oversized_first_projection_exits_32() {
    let test = CliTest::with_project('b');
    let mut store = test.store();
    for index in 1..=30 {
        let created = store
            .mold_create(
                &test.project,
                &mold_title(&format!("Attempt {index}")),
                None,
                None,
                None,
            )
            .unwrap();
        store
            .section_set(
                &MoldId::parse(&created.id).unwrap(),
                &section_name("Output"),
                &format!("{index}:{}", "o".repeat(11_000)),
                revision(1),
                false,
                None,
                None,
            )
            .unwrap();
    }
    let huge = store
        .mold_create(&test.project, &mold_title("Huge"), None, None, None)
        .unwrap();
    store
        .section_set(
            &MoldId::parse(&huge.id).unwrap(),
            &section_name("Transcript"),
            &"z".repeat(300_000),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    drop(store);

    let mut after: Option<String> = None;
    let mut ids = Vec::new();
    loop {
        let mut arguments = vec![
            "list".to_string(),
            "--section".to_string(),
            "Output".to_string(),
            "--limit".to_string(),
            "1000".to_string(),
            "--json".to_string(),
        ];
        if let Some(cursor) = &after {
            arguments.extend(["--after".to_string(), cursor.clone()]);
        }
        let refs = arguments.iter().map(String::as_str).collect::<Vec<_>>();
        let output = test.run(&refs);
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(output.stdout.len() - 1 <= LIST_PAGE_MAX_BYTES);
        let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
        ids.extend(
            envelope["result"]["molds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|mold| mold["id"].as_str().unwrap().to_string()),
        );
        if !envelope["result"]["has_more"].as_bool().unwrap() {
            assert_eq!(envelope["result"]["next_after"], Value::Null);
            break;
        }
        after = Some(
            envelope["result"]["next_after"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    assert_eq!(ids.len(), 31);
    assert_eq!(ids.last().unwrap(), &huge.id);

    let error = test.assert_error(
        test.run(&[
            "list",
            "--after",
            &format!("{}-30", test.project),
            "--section",
            "Transcript",
            "--json",
        ]),
        32,
        "projection_too_large",
    );
    assert_eq!(error["mold"], huge.id);
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("omit --fields"));
    assert!(message.contains("fewer --section"));
    assert!(message.contains("molds show"));
    assert!(!message.contains("--after"));
}
