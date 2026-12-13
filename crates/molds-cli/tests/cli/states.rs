use crate::support::{CliTest, text};
use serde_json::json;

#[test]
fn states_manage_the_project_vocabulary() {
    let test = CliTest::with_project('v');
    let unchanged = json!({"changed": false, "reused": false});
    test.assert_success(test.run(&["states", "add", "review", "--json"]));
    let again = test.assert_success(test.run(&["states", "add", "review", "--json"]));
    assert_eq!(again["result"], unchanged);
    let allowed = test.assert_success(test.run(&[
        "states",
        "allow",
        "open",
        "review",
        "--idempotency-key",
        "allow-review",
        "--json",
    ]));
    assert_eq!(allowed["result"], json!({"changed": true, "reused": false}));
    let replayed = test.assert_success(test.run(&[
        "states",
        "allow",
        "open",
        "review",
        "--idempotency-key",
        "allow-review",
        "--json",
    ]));
    assert_eq!(replayed["result"], json!({"changed": true, "reused": true}));
    let reallowed = test.assert_success(test.run(&["states", "allow", "open", "review", "--json"]));
    assert_eq!(reallowed["result"], unchanged);

    let states = test.assert_success(test.run(&["states", "list", "--json"]));
    assert!(
        states["result"]["states"]
            .as_array()
            .unwrap()
            .iter()
            .any(|state| state["name"] == "review")
    );
    assert!(
        states["result"]["transitions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule["from"] == "open" && rule["to"] == "review")
    );

    let denied = test.assert_success(test.run(&[
        "states",
        "deny",
        "open",
        "review",
        "--idempotency-key",
        "deny-review",
        "--json",
    ]));
    assert_eq!(denied["result"], json!({"changed": true, "reused": false}));
    let replayed = test.assert_success(test.run(&[
        "states",
        "deny",
        "open",
        "review",
        "--idempotency-key",
        "deny-review",
        "--json",
    ]));
    assert_eq!(replayed["result"], json!({"changed": true, "reused": true}));

    // A write whose target state already holds is a no-op, not an error.
    let denied = test.assert_success(test.run(&["states", "deny", "open", "review", "--json"]));
    assert_eq!(denied["result"], unchanged);
    test.assert_success(test.run(&["states", "remove", "review", "--json"]));
    let removed = test.assert_success(test.run(&["states", "remove", "review", "--json"]));
    assert_eq!(removed["result"], unchanged);

    // A restricted project creates molds only in initial states, through
    // `create --state` and batch `create` alike.
    test.assert_success(test.run(&["states", "mode", "restricted", "--json"]));
    let states = test.assert_success(test.run(&["states", "list", "--json"]));
    assert_eq!(states["result"]["transition_mode"], "restricted");
    test.assert_error(
        test.run(&["create", "Born closed", "--state", "closed", "--json"]),
        10,
        "policy_veto",
    );
    let refused = test.run_with_stdin(
        &["batch", "--stdin", "--json"],
        br#"[{"op":"create","title":"Born closed","state":"closed"}]"#,
    );
    assert_eq!(refused.status.code(), Some(10));
    let error: serde_json::Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(error["error"], "policy_veto");
    assert_eq!(error["operation_index"], 0);
    test.assert_success(test.run(&["states", "initial", "closed", "on", "--json"]));
    let born =
        test.assert_success(test.run(&["create", "Born closed", "--state", "closed", "--json"]));
    let born = born["result"]["id"].as_str().unwrap();

    // A rename moves the state's markers and molds; each mold gets a revision.
    let renamed = test.assert_success(test.run(&["states", "rename", "closed", "done", "--json"]));
    assert_eq!(
        renamed["result"],
        json!({"changed": true, "reused": false, "molds": 1})
    );
    let shown = test.assert_success(test.run(&["show", born, "--json"]));
    assert_eq!(shown["result"]["document"]["state"], "done");
    assert_eq!(shown["result"]["document"]["revision"], 2);
    let states = test.assert_success(test.run(&["states", "list", "--json"]));
    assert!(
        states["result"]["states"]
            .as_array()
            .unwrap()
            .iter()
            .any(|state| state["name"] == "done" && state["is_initial"] == true)
    );
    let repeated = test.run(&["states", "rename", "closed", "done"]);
    assert_eq!(text(&repeated.stdout), "unchanged\nmolds\t0\n");
    test.assert_error(
        test.run(&["states", "rename", "done", "open", "--json"]),
        2,
        "invalid",
    );
    test.assert_error(
        test.run(&["states", "rename", "done", "--json"]),
        2,
        "invalid",
    );
}
