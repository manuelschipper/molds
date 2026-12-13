use crate::support::{CliTest, text};
use serde_json::json;

/// One project holds kinds of molds with their own lifecycles: each type
/// scopes `states`, a mold keeps the type it was created with, and every read
/// of a mold reports it.
#[test]
fn types_give_molds_of_one_project_their_own_lifecycles() {
    let test = CliTest::with_project('v');
    let types = test.assert_success(test.run(&["types", "list", "--json"]));
    assert_eq!(types["result"]["types"][0]["name"], "mold");
    assert_eq!(types["result"]["types"][0]["is_default"], true);

    test.assert_success(test.run(&["types", "add", "epic", "--json"]));
    let again = test.assert_success(test.run(&["types", "add", "epic", "--json"]));
    assert_eq!(again["result"], json!({"changed": false, "reused": false}));
    // `--type` scopes every `states` subcommand, `mode` included.
    test.assert_success(test.run(&["states", "--type", "epic", "add", "review", "--json"]));
    test.assert_success(test.run(&[
        "states", "allow", "open", "review", "--type", "epic", "--json",
    ]));
    test.assert_success(test.run(&["states", "mode", "restricted", "--type", "epic", "--json"]));
    let epic_states =
        test.assert_success(test.run(&["states", "list", "--type", "epic", "--json"]));
    assert_eq!(epic_states["result"]["type"], "epic");
    assert_eq!(epic_states["result"]["transition_mode"], "restricted");
    let default_states = test.assert_success(test.run(&["states", "list", "--json"]));
    assert_eq!(default_states["result"]["type"], "mold");
    assert_eq!(default_states["result"]["transition_mode"], "open");
    test.assert_error(
        test.run(&["states", "list", "--type", "story", "--json"]),
        30,
        "not_found",
    );

    let task = test.assert_success(test.run(&["create", "Task", "--json"]));
    let task_id = task["result"]["id"].as_str().unwrap();
    let batch = test.run_with_stdin(
        &["batch", "--stdin", "--json"],
        br#"[{"op":"create","title":"Epic","type":"epic","as":"epic"}]"#,
    );
    assert!(batch.status.success(), "{}", text(&batch.stderr));
    let batch: serde_json::Value = serde_json::from_slice(&batch.stdout).unwrap();
    let epic_id = batch["result"]["aliases"]["epic"].as_str().unwrap();

    // Moves are checked against the mold's own type and mode.
    test.assert_success(test.run(&["state", task_id, "closed", "--base-revision", "1", "--json"]));
    test.assert_error(
        test.run(&["state", epic_id, "closed", "--base-revision", "1", "--json"]),
        10,
        "policy_veto",
    );
    test.assert_success(test.run(&["state", epic_id, "review", "--base-revision", "1", "--json"]));

    // `show` reports the type in JSON and in the document grammar, and
    // `apply` refuses a document whose type was changed.
    let shown = test.assert_success(test.run(&["show", epic_id, "--json"]));
    assert_eq!(shown["result"]["meta"]["type"], "epic");
    let document = test.run(&["show", epic_id]);
    let document = text(&document.stdout);
    assert!(document.contains("\ntype: \"epic\"\n"), "{document}");
    let retyped = document.replace("type: \"epic\"", "type: \"mold\"");
    test.assert_error(
        test.run_with_stdin(&["apply", epic_id, "--stdin", "--json"], retyped.as_bytes()),
        2,
        "invalid",
    );
    test.assert_success(test.run_with_stdin(
        &["apply", epic_id, "--stdin", "--json"],
        document.as_bytes(),
    ));

    // `remove` refuses the default type and a type molds have.
    test.assert_success(test.run(&["types", "default", "epic", "--json"]));
    for mold_type in ["epic", "mold"] {
        test.assert_error(
            test.run(&["types", "remove", mold_type, "--json"]),
            2,
            "invalid",
        );
    }
    let defaulted = test.assert_success(test.run(&["create", "Defaulted", "--json"]));
    let defaulted = test.assert_success(test.run(&[
        "show",
        defaulted["result"]["id"].as_str().unwrap(),
        "--json",
    ]));
    assert_eq!(defaulted["result"]["meta"]["type"], "epic");
    let human = test.run(&["types", "list"]);
    assert_eq!(
        text(&human.stdout),
        "type\tepic\trestricted\tdefault\ntype\tmold\topen\n"
    );

    // A rename keeps the type's molds, mode, and default marker under the new
    // name without revising any mold.
    let renamed =
        test.assert_success(test.run(&["types", "rename", "epic", "initiative", "--json"]));
    assert_eq!(
        renamed["result"],
        json!({"changed": true, "reused": false, "molds": 2})
    );
    let shown = test.assert_success(test.run(&["show", epic_id, "--json"]));
    assert_eq!(shown["result"]["meta"]["type"], "initiative");
    assert_eq!(shown["result"]["document"]["revision"], 2);
    let human = test.run(&["types", "list"]);
    assert_eq!(
        text(&human.stdout),
        "type\tinitiative\trestricted\tdefault\ntype\tmold\topen\n"
    );
    test.assert_error(
        test.run(&["types", "rename", "initiative", "mold", "--json"]),
        2,
        "invalid",
    );
}

/// A restricted type's molds start only the edges its edge rules allow, by
/// `edge add` and batch alike; an open type, and an edge that already
/// exists, are not limited.
#[test]
fn edge_rules_limit_the_edges_a_restricted_type_starts() {
    let test = CliTest::with_project('v');
    for mold_type in ["task", "epic", "story"] {
        test.assert_success(test.run(&["types", "add", mold_type, "--json"]));
    }
    let create = |mold_type: &str| {
        let created =
            test.assert_success(test.run(&["create", mold_type, "--type", mold_type, "--json"]));
        created["result"]["id"].as_str().unwrap().to_string()
    };
    let (task, epic, note) = (create("task"), create("epic"), create("mold"));

    test.assert_success(test.run(&[
        "types", "edges", "allow", "task", "part-of", "epic", "--json",
    ]));
    test.assert_success(test.run(&["edge", "add", &task, "relates", &note, "--json"]));
    test.assert_success(test.run(&["states", "mode", "restricted", "--type", "task", "--json"]));
    let rules = test.assert_success(test.run(&["types", "edges", "list", "task", "--json"]));
    assert_eq!(
        rules["result"],
        json!({
            "type": "task",
            "transition_mode": "restricted",
            "edge_rules": [{"edge_type": "part-of", "target_type": "epic"}],
        })
    );
    let human = test.run(&["types", "edges", "list", "task"]);
    assert_eq!(
        text(&human.stdout),
        "type\ttask\nmode\trestricted\nallow\tpart-of\tepic\n"
    );

    // A rule matches the edge type and the target mold's type.
    for (edge_type, to) in [("part-of", &note), ("blocks", &epic)] {
        test.assert_error(
            test.run(&["edge", "add", &task, edge_type, to, "--json"]),
            10,
            "policy_veto",
        );
    }
    let batch =
        format!(r#"[{{"op":"edge_add","from":"{task}","edge_type":"part-of","to":"{note}"}}]"#);
    let refused = test.run_with_stdin(&["batch", "--stdin", "--json"], batch.as_bytes());
    assert_eq!(refused.status.code(), Some(10));
    let refused: serde_json::Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(refused["error"], "policy_veto");
    test.assert_success(test.run(&["edge", "add", &task, "part-of", &epic, "--json"]));

    // Denying a rule keeps the edges it allowed, and adding an existing edge
    // is unchanged whatever the rules say.
    test.assert_success(test.run(&[
        "types", "edges", "deny", "task", "part-of", "epic", "--json",
    ]));
    for (edge_type, to) in [("part-of", &epic), ("relates", &note)] {
        let again = test.assert_success(test.run(&["edge", "add", &task, edge_type, to, "--json"]));
        assert_eq!(again["result"]["changed"], false);
    }

    // A type another type's edge rule targets cannot be removed.
    test.assert_success(test.run(&[
        "types", "edges", "allow", "task", "part-of", "story", "--json",
    ]));
    test.assert_error(
        test.run(&["types", "remove", "story", "--json"]),
        2,
        "invalid",
    );
}
