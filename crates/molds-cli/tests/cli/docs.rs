use crate::support::{molds_command, text};
use molds_contract::results::WIRE_SCHEMA_VERSION;
use serde_json::Value;

#[test]
fn docs_and_usage_do_not_require_database_configuration() {
    let home = tempfile::tempdir().unwrap();
    let docs = molds_command()
        .args(["docs", "setup", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(docs.status.success(), "{}", text(&docs.stderr));
    let docs_json: Value = serde_json::from_slice(&docs.stdout).unwrap();
    assert_eq!(docs_json["result"]["name"], "setup");

    let journey = molds_command()
        .args(["docs", "journey", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(journey.status.success(), "{}", text(&journey.stderr));
    let journey: Value = serde_json::from_slice(&journey.stdout).unwrap();
    assert_eq!(journey["result"]["name"], "journey");

    // The grant recipe is rendered from the store's SQL and appended at run
    // time, so only the command output shows it reached the topic.
    let extending = molds_command()
        .args(["docs", "extending", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(extending.status.success(), "{}", text(&extending.stderr));
    let extending: Value = serde_json::from_slice(&extending.stdout).unwrap();
    assert!(
        extending["result"]["contents"]
            .as_str()
            .unwrap()
            .contains("## Exact extension grant recipe")
    );

    let status_docs = molds_command()
        .args(["docs", "status", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(
        status_docs.status.success(),
        "{}",
        text(&status_docs.stderr)
    );
    let status_docs: Value = serde_json::from_slice(&status_docs.stdout).unwrap();
    assert_eq!(status_docs["result"]["name"], "status");

    let index = molds_command()
        .args(["docs", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(index.status.success(), "{}", text(&index.stderr));
    let index: Value = serde_json::from_slice(&index.stdout).unwrap();
    assert!(!index["result"].as_array().unwrap().is_empty());

    let agent = molds_command()
        .args(["docs", "agent"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(agent.status.success(), "{}", text(&agent.stderr));

    let missing = molds_command()
        .args(["docs", "missing-topic", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    let missing: Value = serde_json::from_slice(&missing.stderr).unwrap();
    assert!(
        missing["message"]
            .as_str()
            .unwrap()
            .contains("run `molds docs`")
    );

    let usage = molds_command()
        .args(["unknown", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert_eq!(usage.status.code(), Some(1));
    let usage_json: Value = serde_json::from_slice(&usage.stderr).unwrap();
    assert_eq!(usage_json["schema_version"], WIRE_SCHEMA_VERSION);
    assert_eq!(usage_json["error"], "environment");
    assert_eq!(usage_json["exit_code"], 1);
    let message = usage_json["message"].as_str().unwrap();
    assert!(message.contains("MOLDS_DATABASE_URL"), "{message}");

    let selected = molds_command()
        .args(["docs", "--project", "work", "--json"])
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(selected.status.success(), "{}", text(&selected.stderr));
    let selected: Value = serde_json::from_slice(&selected.stdout).unwrap();
    assert!(
        selected["result"]
            .as_array()
            .unwrap()
            .iter()
            .any(|topic| topic["name"] == "start")
    );

    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join(".molds/docs")).unwrap();
    std::fs::write(
        directory.path().join(".molds/docs/workflow.md"),
        "obsolete teaching",
    )
    .unwrap();
    std::fs::write(directory.path().join(".molds-project"), "malformed").unwrap();
    let ignored = molds_command()
        .args(["docs", "workflow", "--json"])
        .current_dir(directory.path())
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert_eq!(ignored.status.code(), Some(2));
    let ignored: Value = serde_json::from_slice(&ignored.stderr).unwrap();
    assert!(ignored["message"].as_str().unwrap().contains("not found"));

    let builtin = molds_command()
        .args(["docs", "setup", "--json"])
        .current_dir(directory.path())
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(builtin.status.success(), "{}", text(&builtin.stderr));
}
