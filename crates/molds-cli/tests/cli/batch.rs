use crate::support::{CliTest, text};
use molds_contract::mold_id::MoldId;
use molds_contract::results::WIRE_SCHEMA_VERSION;
use molds_store::ReadSurface;
use std::process::Output;

fn assert_operation_error(output: Output, operation_index: usize) -> serde_json::Value {
    assert_eq!(output.status.code(), Some(2), "unexpected success");
    let value: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(
        value.as_object().unwrap().keys().collect::<Vec<_>>(),
        vec![
            "error",
            "exit_code",
            "message",
            "operation_index",
            "schema_version"
        ]
    );
    assert_eq!(value["schema_version"], WIRE_SCHEMA_VERSION);
    assert_eq!(value["error"], "invalid");
    assert_eq!(value["exit_code"], 2);
    assert_eq!(value["operation_index"], operation_index);
    value
}

#[test]
fn batch_accepts_atomic_operations_from_stdin() {
    let test = CliTest::with_project('b');
    let result = test.assert_success(test.run_with_stdin(
        &["batch", "--stdin", "--json"],
        br#"[{"op":"create","title":"From batch","as":"child"}]"#,
    ));
    assert_eq!(
        result["result"]["aliases"]["child"],
        format!("{}-1", test.project)
    );
    let child = format!("{}-1", test.project);
    assert_eq!(result["result"]["writes"][&child]["revision"], 1);
    assert_eq!(result["result"]["writes"][&child]["changed"], true);
    assert_eq!(result["result"]["results"][0]["revision"], 1);
    assert_eq!(result["result"]["results"][0]["changed"], true);

    let rendered = test.run_with_stdin(
        &["batch", "--stdin"],
        br#"[{"op":"create","title":"Rendered batch"}]"#,
    );
    assert!(rendered.status.success(), "{}", text(&rendered.stderr));
    assert_eq!(
        text(&rendered.stdout),
        format!("{}-2\t1\tchanged\n", test.project)
    );

    let molds = test.assert_success(test.run(&["list", "--json"]));
    assert_eq!(molds["result"]["molds"][0]["title"], "From batch");
}

#[test]
fn batch_rejects_a_pre_existing_document_operation_without_a_base_revision() {
    let test = CliTest::with_project('g');
    let id = test.assert_success(test.run(&["create", "Guarded", "--json"]))["result"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // The unguarded operation is second, so the whole batch must roll back
    // rather than committing the create that precedes it.
    let operations = serde_json::json!([
        {"op": "create", "title": "Must roll back"},
        {"op": "title_set", "id": id, "title": "Renamed"}
    ]);
    let error = assert_operation_error(
        test.run_with_stdin(
            &["batch", "--stdin", "--json"],
            &serde_json::to_vec(&operations).unwrap(),
        ),
        1,
    );
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("$[1] (title_set)"), "{message}");
    assert!(message.contains("title_set"), "{message}");
    assert!(message.contains(&id), "{message}");
    assert!(message.contains("base_revision"), "{message}");

    let molds = test.assert_success(test.run(&["list", "--json"]));
    let molds = molds["result"]["molds"].as_array().unwrap();
    assert_eq!(molds.len(), 1, "the rolled-back create must not persist");
    assert_eq!(molds[0]["title"], "Guarded");

    // The same batch succeeds once the guard names the mold's revision.
    let guarded = serde_json::json!([
        {"op": "create", "title": "Committed"},
        {"op": "title_set", "id": id, "title": "Renamed", "base_revision": 1}
    ]);
    test.assert_success(test.run_with_stdin(
        &["batch", "--stdin", "--json"],
        &serde_json::to_vec(&guarded).unwrap(),
    ));
    assert_eq!(
        test.assert_success(test.run(&["show", &id, "--json"]))["result"]["document"]["title"],
        "Renamed"
    );
}

#[test]
fn batch_reports_the_operation_with_invalid_document_input() {
    let test = CliTest::with_project('i');
    let operations = serde_json::json!([
        {"op": "create", "title": "Must roll back"},
        {"op": "create", "title": " Padded"}
    ]);
    let error = assert_operation_error(
        test.run_with_stdin(
            &["batch", "--stdin", "--json"],
            &serde_json::to_vec(&operations).unwrap(),
        ),
        1,
    );
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("$[1] (create)"), "{message}");

    let molds = test.assert_success(test.run(&["list", "--json"]));
    assert!(molds["result"]["molds"].as_array().unwrap().is_empty());
}

#[test]
fn write_results_chain_revisions_and_expose_true_no_ops() {
    let test = CliTest::with_project('w');
    test.store()
        .states_add(&test.project, None, "review", None)
        .unwrap();

    let created = test.assert_success(test.run(&[
        "create",
        "Original",
        "--idempotency-key",
        "create-once",
        "--json",
    ]));
    let id = created["result"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["result"]["revision"], 1);
    assert_eq!(created["result"]["changed"], true);
    assert_eq!(created["result"]["reused"], false);
    let replay = test.assert_success(test.run(&[
        "create",
        "Original",
        "--idempotency-key",
        "create-once",
        "--json",
    ]));
    assert_eq!(replay["result"]["revision"], 1);
    assert_eq!(replay["result"]["changed"], true);
    assert_eq!(replay["result"]["reused"], true);

    let title = test.assert_success(test.run(&[
        "title",
        &id,
        "Retitled",
        "--base-revision",
        "1",
        "--json",
    ]));
    assert_eq!(title["result"]["revision"], 2);
    assert_eq!(title["result"]["changed"], true);

    let fields = test.assert_success(test.run(&[
        "set",
        &id,
        "priority=1",
        "--base-revision",
        "2",
        "--json",
    ]));
    assert_eq!(fields["result"]["revision"], 3);
    let section = test.assert_success(test.run_with_stdin(
        &[
            "section",
            "set",
            &id,
            "notes",
            "--stdin",
            "--base-revision",
            "3",
            "--json",
        ],
        b"steady",
    ));
    assert_eq!(section["result"]["revision"], 4);
    let state =
        test.assert_success(test.run(&["state", &id, "review", "--base-revision", "4", "--json"]));
    assert_eq!(state["result"]["revision"], 5);

    let no_op = test.assert_success(test.run(&[
        "title",
        &id,
        "Retitled",
        "--base-revision",
        "5",
        "--idempotency-key",
        "same-title",
        "--json",
    ]));
    assert_eq!(no_op["result"]["revision"], 5);
    assert_eq!(no_op["result"]["changed"], false);
    assert_eq!(no_op["result"]["reused"], false);
    let no_op_replay = test.assert_success(test.run(&[
        "title",
        &id,
        "Retitled",
        "--base-revision",
        "5",
        "--idempotency-key",
        "same-title",
        "--json",
    ]));
    assert_eq!(no_op_replay["result"]["revision"], 5);
    assert_eq!(no_op_replay["result"]["changed"], false);
    assert_eq!(no_op_replay["result"]["reused"], true);

    test.assert_error(
        test.run(&["title", &id, "Retitled", "--base-revision", "4", "--json"]),
        20,
        "cas_conflict",
    );

    let shown = test.run(&["show", &id]);
    assert!(shown.status.success());
    let applied = test
        .assert_success(test.run_with_stdin(&["apply", &id, "--stdin", "--json"], &shown.stdout));
    assert_eq!(applied["result"]["revision"], 5);
    assert_eq!(applied["result"]["changed"], false);

    // Revision 4 is stale only in state, which this batch does not write, so
    // `--rebase` applies it at revision 5, where it changes nothing.
    let batch = serde_json::json!([
        {"op":"title_set", "id":id, "title":"Retitled", "base_revision":4},
        {"op":"field_set", "id":id, "key":"priority", "value":1, "base_revision":4}
    ]);
    let batch = test.assert_success(test.run_with_stdin(
        &["batch", "--stdin", "--rebase", "--json"],
        &serde_json::to_vec(&batch).unwrap(),
    ));
    assert_eq!(batch["result"]["writes"][&id]["revision"], 5);
    assert_eq!(batch["result"]["writes"][&id]["changed"], false);
    assert!(
        batch["result"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|result| result["revision"] == 5 && result["changed"] == false)
    );

    let canceled = serde_json::json!([
        {"op":"title_set", "id":id, "title":"Temporary", "base_revision":5},
        {"op":"title_set", "id":id, "title":"Retitled", "base_revision":5}
    ]);
    let canceled = test.assert_success(test.run_with_stdin(
        &["batch", "--stdin", "--json"],
        &serde_json::to_vec(&canceled).unwrap(),
    ));
    assert_eq!(canceled["result"]["writes"][&id]["revision"], 5);
    assert_eq!(canceled["result"]["writes"][&id]["changed"], false);
    assert!(
        canceled["result"]["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|result| result["revision"] == 5 && result["changed"] == true)
    );

    let mut store = test.store();
    assert_eq!(
        store
            .mold_revisions(&MoldId::parse(&id).unwrap(), ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        5
    );
    let document_events = store
        .events_tail(&test.project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .into_iter()
        .filter(|event| {
            matches!(
                event.event_type.as_str(),
                "core.create"
                    | "core.title_set"
                    | "core.field_set"
                    | "core.section_set"
                    | "core.state"
            )
        })
        .count();
    assert_eq!(document_events, 5);
}
