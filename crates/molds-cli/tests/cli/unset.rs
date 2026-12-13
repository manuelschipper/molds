use crate::support::{CliTest, mold_title};

#[test]
fn unset_removes_keys_in_one_revision_and_rebases_past_other_keys() {
    let test = CliTest::with_project('u');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Fields"), None, None, None)
        .unwrap();
    test.assert_success(test.run(&[
        "set",
        &created.id,
        "a=1",
        "b=2",
        "c=3",
        "--base-revision",
        "1",
        "--json",
    ]));

    let unset = test.assert_success(test.run(&[
        "unset",
        &created.id,
        "a",
        "b",
        "absent",
        "--base-revision",
        "2",
        "--json",
    ]));
    assert_eq!(unset["result"]["revision"], 3);
    // A stale base whose changes miss the key applies with --rebase.
    test.assert_error(
        test.run(&["unset", &created.id, "c", "--base-revision", "2", "--json"]),
        20,
        "cas_conflict",
    );
    test.assert_success(test.run(&[
        "unset",
        &created.id,
        "c",
        "--base-revision",
        "2",
        "--rebase",
        "--json",
    ]));
    let shown = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(shown["result"]["document"]["revision"], 4);
    assert_eq!(shown["result"]["document"]["fields"], serde_json::json!({}));
}
