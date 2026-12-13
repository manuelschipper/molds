use crate::support::{CliTest, mold_title};
use serde_json::json;

#[test]
fn edge_add_and_remove_update_the_materialized_mold() {
    let test = CliTest::with_project('e');
    let mut store = test.store();
    let first = store
        .mold_create(&test.project, &mold_title("First"), None, None, None)
        .unwrap();
    let second = store
        .mold_create(&test.project, &mold_title("Second"), None, None, None)
        .unwrap();

    // Both endpoints must belong to the selected project.
    let other = format!("{}x", test.project);
    store.project_register(&other).unwrap();
    let foreign = store
        .mold_create(&other, &mold_title("Foreign"), None, None, None)
        .unwrap();
    test.assert_error(
        test.run(&["edge", "add", &first.id, "blocks", &foreign.id, "--json"]),
        2,
        "invalid",
    );
    for id in [&first.id, &foreign.id] {
        let shown = test.assert_success(test.run(&[
            "show",
            id,
            "--project",
            id.rsplit_once('-').unwrap().0,
            "--json",
        ]));
        assert_eq!(shown["result"]["meta"]["edges"], json!([]));
    }

    // An edge belongs to its `from` mold, whose revision it advances and
    // whose current revision guards it.
    let edge = [
        "edge",
        "add",
        &first.id,
        "blocks",
        &second.id,
        "--base-revision",
        "1",
        "--json",
    ];
    let added = test.assert_success(test.run(&edge));
    let write = |revision: i64, changed: bool| json!({"id": &first.id, "revision": revision, "changed": changed, "reused": false});
    assert_eq!(added["result"], write(2, true));
    test.assert_error(test.run(&edge), 20, "cas_conflict");
    // A keyless retry of an edge that already holds succeeds as a no-op.
    let edge = ["edge", "add", &first.id, "blocks", &second.id, "--json"];
    let again = test.assert_success(test.run(&edge));
    assert_eq!(again["result"], write(2, false));
    let shown = test.assert_success(test.run(&["show", &first.id, "--json"]));
    assert_eq!(shown["result"]["meta"]["edges"][0]["edge_type"], "blocks");
    assert_eq!(shown["result"]["meta"]["edges"][0]["other"], second.id);

    let edge = ["edge", "remove", &first.id, "blocks", &second.id, "--json"];
    let removed = test.assert_success(test.run(&edge));
    assert_eq!(removed["result"], write(3, true));
    let again = test.assert_success(test.run(&edge));
    assert_eq!(again["result"], write(3, false));
    let shown = test.assert_success(test.run(&["show", &first.id, "--json"]));
    assert!(
        shown["result"]["meta"]["edges"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
