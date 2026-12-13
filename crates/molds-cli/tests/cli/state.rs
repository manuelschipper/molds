use crate::support::{CliTest, mold_title};

#[test]
fn state_moves_a_mold_through_the_binary() {
    let test = CliTest::with_project('m');
    let mut store = test.store();
    store
        .states_add(&test.project, None, "review", None)
        .unwrap();
    let created = store
        .mold_create(&test.project, &mold_title("State"), None, None, None)
        .unwrap();

    // A mold id from an unselected project is refused before any write;
    // the move below still succeeds from revision 1.
    let other = format!("{}x", test.project);
    store.project_register(&other).unwrap();
    test.assert_error(
        test.run(&[
            "state",
            &created.id,
            "review",
            "--base-revision",
            "1",
            "--project",
            &other,
            "--json",
        ]),
        2,
        "invalid",
    );

    test.assert_success(test.run(&[
        "state",
        &created.id,
        "review",
        "--base-revision",
        "1",
        "--json",
    ]));
    let shown = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(shown["result"]["document"]["state"], "review");
}

#[test]
fn state_vocabulary_typo_is_actionable_before_database_access() {
    let test = CliTest::bare('v');
    let error = test.assert_error(
        test.run(&["state", "add", "review", "--json"]),
        2,
        "invalid",
    );
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("molds states add"), "{message}");
    assert!(!message.contains("bad mold id"), "{message}");
}
