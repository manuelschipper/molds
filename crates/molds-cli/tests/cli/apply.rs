use crate::support::{CliTest, mold_title, text};

#[test]
fn apply_accepts_a_complete_materialized_document() {
    let test = CliTest::with_project('a');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Apply"), None, None, None)
        .unwrap();
    let shown = test.run(&["show", &created.id]);
    assert!(shown.status.success(), "{}", text(&shown.stderr));
    let materialized = text(&shown.stdout).replace("# Apply", "# Applied");

    test.assert_success(test.run_with_stdin(
        &["apply", &created.id, "--stdin", "--json"],
        materialized.as_bytes(),
    ));
    let shown = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(shown["result"]["document"]["title"], "Applied");

    // Both molds are at revision 1 here, so only the header id stops one
    // mold's document from overwriting the other.
    let other = test
        .store()
        .mold_create(&test.project, &mold_title("Other"), None, None, None)
        .unwrap();
    let error = test.assert_error(
        test.run_with_stdin(
            &["apply", &other.id, "--stdin", "--json"],
            materialized
                .replace("revision: 2", "revision: 1")
                .as_bytes(),
        ),
        2,
        "invalid",
    );
    assert!(error["message"].as_str().unwrap().contains(&created.id));
    let shown = test.assert_success(test.run(&["show", &other.id, "--json"]));
    assert_eq!(shown["result"]["document"]["title"], "Other");
}

#[test]
fn file_failures_name_the_requested_path() {
    let test = CliTest::with_project('i');
    let created = test
        .store()
        .mold_create(
            &test.project,
            &mold_title("Missing input"),
            None,
            None,
            None,
        )
        .unwrap();
    let missing = test.working_dir.path().join("missing document.md");
    let output = test
        .command(&["apply", &created.id, "--file"])
        .arg(&missing)
        .arg("--json")
        .output()
        .unwrap();
    let error = test.assert_error(output, 2, "invalid");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains(&format!("--file {missing:?}"))
    );
}
