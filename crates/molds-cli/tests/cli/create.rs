use crate::support::{CliTest, text};

#[test]
fn create_returns_an_id_and_preserves_idempotency_conflicts() {
    let test = CliTest::with_project('c');
    let created = test.assert_success(test.run(&[
        "create",
        "First request",
        "--idempotency-key",
        "same-key",
        "--json",
    ]));
    assert_eq!(created["result"]["id"], format!("{}-1", test.project));
    assert_eq!(created["result"]["revision"], 1);
    assert_eq!(created["result"]["changed"], true);

    let rendered = test.run(&["create", "Rendered"]);
    assert!(rendered.status.success(), "{}", text(&rendered.stderr));
    assert_eq!(
        text(&rendered.stdout),
        format!("{}-2\t1\tchanged\n", test.project)
    );

    test.assert_error(
        test.run(&[
            "create",
            "Different request",
            "--idempotency-key",
            "same-key",
            "--json",
        ]),
        23,
        "key_mismatch",
    );
    test.assert_error(
        test.run(&["create", "Empty key", "--idempotency-key", "", "--json"]),
        2,
        "invalid",
    );
}

/// `MOLDS_ACTOR` is optional: an unset or empty one records the
/// operating-system username instead of refusing the write.
#[test]
fn writes_without_a_declared_actor_record_the_os_username() {
    let test = CliTest::with_project('c');
    for actor in [None, Some("")] {
        let mut command = test.command(&["create", "Anonymous", "--json"]);
        match actor {
            Some(actor) => command.env("MOLDS_ACTOR", actor),
            None => command.env_remove("MOLDS_ACTOR"),
        };
        let created = test.assert_success(command.output().unwrap());
        let id = created["result"]["id"].as_str().unwrap();
        let revisions = test.assert_success(test.run(&["show", id, "--revisions", "--json"]));
        let recorded = revisions["result"][0]["actor"].as_str().unwrap();
        assert!(
            !recorded.is_empty() && recorded != "cli-test",
            "{revisions}"
        );
    }
}
