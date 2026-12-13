use crate::support::{CliTest, mold_title};

#[test]
fn title_writes_and_preserves_cas_conflicts() {
    let test = CliTest::with_project('t');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Original"), None, None, None)
        .unwrap();

    test.assert_success(test.run(&[
        "title",
        &created.id,
        "Revision two",
        "--base-revision",
        "1",
        "--json",
    ]));
    test.assert_error(
        test.run(&[
            "title",
            &created.id,
            "Stale writer",
            "--base-revision",
            "1",
            "--json",
        ]),
        20,
        "cas_conflict",
    );
    let shown = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(shown["result"]["document"]["title"], "Revision two");
}
