use crate::support::{CliTest, mold_title, text};

#[test]
fn delete_tombstones_a_mold_that_no_edge_still_reaches() {
    let test = CliTest::with_project('d');
    let mut store = test.store();
    let mut create = |title: &str| {
        store
            .mold_create(&test.project, &mold_title(title), None, None, None)
            .unwrap()
            .id
    };
    let duplicate = create("Duplicate");
    let keeper = create("Keeper");
    let edge = |action: &str| {
        test.assert_success(test.run(&[
            "edge",
            action,
            &keeper,
            "duplicates",
            &duplicate,
            "--json",
        ]));
    };
    edge("add");

    let error = test.assert_error(test.run(&["delete", &duplicate, "--json"]), 2, "invalid");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("--base-revision")
    );
    let error = test.assert_error(
        test.run(&["delete", &duplicate, "--base-revision", "1", "--json"]),
        2,
        "invalid",
    );
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("{keeper} duplicates {duplicate}")),
        "{message}"
    );

    edge("remove");
    let deleted =
        test.assert_success(test.run(&["delete", &duplicate, "--base-revision", "1", "--json"]));
    assert_eq!(deleted["result"]["revision"], 2);
    assert_eq!(deleted["result"]["changed"], true);

    let error = test.assert_error(test.run(&["show", &duplicate, "--json"]), 30, "not_found");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("deleted at revision 2"), "{message}");
    test.assert_error(
        test.run(&["unset", &duplicate, "k", "--base-revision", "2", "--json"]),
        30,
        "not_found",
    );
    let revisions = test.run(&["show", &duplicate, "--revisions"]);
    assert!(revisions.status.success());
    assert!(text(&revisions.stdout).trim_end().ends_with("\tdeleted"));
    let listed = test.assert_success(test.run(&["list", "--json"]));
    let ids = listed["result"]["molds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|mold| mold["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, [keeper.as_str()]);
}
