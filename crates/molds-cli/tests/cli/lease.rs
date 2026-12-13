use crate::support::{CliTest, mold_title};

#[test]
fn lease_claim_beat_release_and_conflict_exits_cross_the_binary() {
    let test = CliTest::with_project('k');
    let created = test
        .store()
        .mold_create(&test.project, &mold_title("Lease"), None, None, None)
        .unwrap();

    let claim = test.assert_success(test.run(&[
        "lease",
        "claim",
        &created.id,
        "review",
        "--ttl",
        "30",
        "--json",
    ]));
    let token = claim["result"]["token"].as_str().unwrap().to_string();
    test.assert_error(
        test.run(&["lease", "claim", &created.id, "review", "--json"]),
        21,
        "lease_held",
    );
    // A token is bound to its project just as a mold id is.
    let other = format!("{}x", test.project);
    test.store().project_register(&other).unwrap();
    test.assert_error(
        test.run(&["lease", "beat", &token, "--project", &other, "--json"]),
        2,
        "invalid",
    );
    test.assert_success(test.run(&["lease", "beat", &token, "--json"]));
    test.assert_success(test.run(&["lease", "release", &token, "--json"]));
    test.assert_error(
        test.run(&["lease", "beat", &token, "--json"]),
        22,
        "lease_stale",
    );

    test.assert_error(
        test.run(&["lease", "beat", "not-a-uuid", "--json"]),
        22,
        "lease_stale",
    );

    let unknown = "00000000-0000-0000-0000-000000000001";
    let stale = test.assert_error(
        test.run(&["lease", "beat", unknown, "--json"]),
        22,
        "lease_stale",
    );
    let message = stale["message"].as_str().unwrap();
    assert!(!message.contains(unknown));
}

#[test]
fn lease_claim_next_claims_filtered_molds_and_validates_project_before_db() {
    let test = CliTest::with_project('q');
    let m1 = test
        .store()
        .mold_create(&test.project, &mold_title("Queue 1"), None, None, None)
        .unwrap();
    let m2 = test
        .store()
        .mold_create(&test.project, &mold_title("Queue 2"), None, None, None)
        .unwrap();

    // Invalid project selection fails before attempting a database connection.
    let unreachable = "postgresql://app:pw@127.0.0.1:1/molds?connect_timeout=1&sslmode=disable";
    let bad_project = test
        .command(&["--project", "INVALID", "lease", "claim-next", "--json"])
        .env("MOLDS_DATABASE_URL", unreachable)
        .output()
        .unwrap();
    test.assert_error(bad_project, 2, "invalid");

    let first = test.assert_success(test.run(&[
        "lease",
        "claim-next",
        "worker",
        "--state",
        "open",
        "--ttl",
        "60",
        "--idempotency-key",
        "cn-1",
        "--json",
    ]));
    assert_eq!(first["result"]["claim"]["id"], m1.id);
    assert_eq!(first["result"]["claim"]["reused"], false);

    // Replay returns the same token and id.
    let replay = test.assert_success(test.run(&[
        "lease",
        "claim-next",
        "worker",
        "--state",
        "open",
        "--ttl",
        "60",
        "--idempotency-key",
        "cn-1",
        "--json",
    ]));
    assert_eq!(
        replay["result"]["claim"]["token"],
        first["result"]["claim"]["token"]
    );
    assert_eq!(replay["result"]["claim"]["reused"], true);

    let second = test.assert_success(test.run(&[
        "lease",
        "claim-next",
        "worker",
        "--state",
        "open",
        "--ttl",
        "60",
        "--json",
    ]));
    assert_eq!(second["result"]["claim"]["id"], m2.id);

    let empty = test.assert_success(test.run(&[
        "lease",
        "claim-next",
        "worker",
        "--state",
        "open",
        "--ttl",
        "60",
        "--json",
    ]));
    assert!(empty["result"]["claim"].is_null());

    let empty_human = test.run(&["lease", "claim-next", "worker", "--state", "open"]);
    assert!(empty_human.status.success());
    assert_eq!(String::from_utf8_lossy(&empty_human.stdout), "empty\n");
}
