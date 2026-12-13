//! Project selection across verbs: `--project`, `MOLDS_PROJECT`, the directory
//! binding, and the commands that refuse `--project`. `status.rs` covers how
//! `status` reports the selection.

use crate::support::{CliTest, mold_title};

#[test]
fn invalid_project_sources_fail_before_database_connection() {
    let test = CliTest::with_project('v');
    let unreachable = "postgres://molds:molds@127.0.0.1:1/molds?sslmode=disable";
    let assert_invalid = |output: std::process::Output| {
        test.assert_error(output, 2, "invalid");
    };

    assert_invalid(
        test.command(&["list", "--project", "NOT_VALID", "--json"])
            .env("MOLDS_DATABASE_URL", unreachable)
            .output()
            .unwrap(),
    );
    assert_invalid(
        test.command(&["list", "--json"])
            .env("MOLDS_PROJECT", "NOT_VALID")
            .env("MOLDS_DATABASE_URL", unreachable)
            .output()
            .unwrap(),
    );
}

/// A mold id names its project, so an id-addressed command must not run in
/// (or fail for) whatever `MOLDS_PROJECT` selects; only a conflicting
/// `--project` is a caller error.
#[test]
fn a_mold_id_selects_its_project_over_the_environment() {
    let test = CliTest::with_project('x');
    let other = format!("{}z", test.project);
    let mut store = test.store();
    store.project_register(&other).unwrap();
    let created = store
        .mold_create(&other, &mold_title("Other project"), None, None, None)
        .unwrap();

    // The fixture selects `test.project` through MOLDS_PROJECT.
    let shown = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(shown["result"]["document"]["title"], "Other project");

    // A batch naming an id writes in its project, creates included.
    let batch = serde_json::json!([
        {"op": "create", "title": "Sibling"},
        {"op": "title_set", "id": created.id, "title": "Renamed", "base_revision": 1},
    ]);
    let written = test.assert_success(test.run_with_stdin(
        &["batch", "--stdin", "--json"],
        &serde_json::to_vec(&batch).unwrap(),
    ));
    assert_eq!(written["result"]["results"][0]["id"], format!("{other}-2"));

    let error = test.assert_error(
        test.run(&["show", &created.id, "--project", &test.project, "--json"]),
        2,
        "invalid",
    );
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("mold project {other:?}")),
        "{message}"
    );
    assert!(message.contains("omit --project"), "{message}");
}

#[test]
fn lifecycle_commands_reject_the_project_option() {
    let test = CliTest::with_project('w');
    let output = test.run(&[
        "projects",
        "create",
        "other",
        "--project",
        &test.project,
        "--json",
    ]);
    let error = test.assert_error(output, 2, "invalid");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("does not accept --project")
    );

    // Without the refusal each of these would run unscoped: `sql` and
    // `session` would exit 0 and `init` would exit 1 for its missing
    // administrator URL.
    for arguments in [
        vec!["sql", "select 1", "--project", &test.project, "--json"],
        vec!["init", "--project", &test.project, "--json"],
        vec!["session", "--project", &test.project, "--json"],
    ] {
        let output = test
            .command(&arguments)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        test.assert_error(output, 2, "invalid");
    }
}
