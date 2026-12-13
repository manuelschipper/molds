use crate::support::{CliTest, text};
use serde_json::json;

#[test]
fn read_uses_one_read_role_connection_and_reports_named_truncation() {
    let test = CliTest::with_project('r');
    let queries = json!({"queries": [
        {"name": "molds", "sql": format!("select count(*) as count, pg_backend_pid() as pid, session_user as role, txid_current_snapshot()::text as snapshot from api_v1.molds where project = '{}'", test.project)},
        {"name": "edges", "sql": format!("select count(*) as count, pg_backend_pid() as pid, session_user as role, txid_current_snapshot()::text as snapshot from api_v1.edges where project = '{}'", test.project)},
        {"name": "leases", "sql": format!("select count(*) as count, pg_backend_pid() as pid, session_user as role, txid_current_snapshot()::text as snapshot from api_v1.leases where project = '{}'", test.project)},
        {"name": "truncated", "sql": "select n from generate_series(1, 101) n"}
    ]});
    let input = serde_json::to_vec(&queries).unwrap();
    let result = test.assert_success(test.run_with_stdin(&["read", "--stdin", "--json"], &input));
    let results = result["result"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 4);
    for (index, name) in ["molds", "edges", "leases"].iter().enumerate() {
        assert_eq!(results[index]["name"], *name);
        assert_eq!(results[index]["truncation"], serde_json::Value::Null);
        assert_eq!(
            results[index]["rows"][0]["pid"],
            results[0]["rows"][0]["pid"]
        );
        assert_eq!(
            results[index]["rows"][0]["snapshot"],
            results[0]["rows"][0]["snapshot"]
        );
        assert_eq!(
            results[index]["rows"][0]["role"],
            format!("molds_{}_ro", test.role_urls().installation_id)
        );
    }
    assert_eq!(results[3]["truncation"], "row_cap");
    let path = test.working_dir.path().join("queries.json");
    std::fs::write(&path, &input).unwrap();
    let rendered = test.run(&["read", "--file", path.to_str().unwrap()]);
    assert!(rendered.status.success(), "{}", text(&rendered.stderr));
    let lines: Vec<serde_json::Value> = text(&rendered.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[3]["truncation"], "row_cap");

    // PostgreSQL refusing the caller's own statement, or a bind parameter no
    // value can fill, is the request's fault, not the environment's.
    for sql in [
        "delete from public.molds",
        "delete from api_v1.states",
        "select $1::integer as n",
    ] {
        let bad =
            json!({"queries": [queries["queries"][0].clone(), {"name": "refused", "sql": sql}]});
        let failed = test.run_with_stdin(
            &["read", "--stdin", "--json"],
            &serde_json::to_vec(&bad).unwrap(),
        );
        assert!(failed.stdout.is_empty());
        test.assert_error(failed, 2, "invalid");
    }
    let slow = json!({"queries": [queries["queries"][0].clone(),
        {"name": "slow", "sql": "select pg_sleep(6)"}]});
    let failed = test.run_with_stdin(
        &["read", "--stdin", "--json"],
        &serde_json::to_vec(&slow).unwrap(),
    );
    assert!(failed.stdout.is_empty());
    let timed_out = test.assert_error(failed, 1, "environment");
    let message = timed_out["message"].as_str().unwrap();
    assert!(message.contains("timed out"), "{message}");
    assert!(message.contains("project_id"), "{message}");
}

#[test]
fn read_rejects_invalid_sources_and_groups_before_database_access() {
    let mut test = CliTest::bare('r');
    // Nothing listens here, so a command that connected first would fail
    // with a database error instead of `invalid`.
    test.database_url = "postgresql://bad:bad@127.0.0.1:1/molds?connect_timeout=1".to_string();
    for input in [
        json!({"queries": []}),
        json!({"queries": [{"name":"a", "sql":"select 1"}, {"name":"a", "sql":"select 2"}]}),
        json!({"queries": [{"name":"", "sql":"select 1"}]}),
        json!({"queries": vec![json!({"name":"a", "sql":"select 1"}); 17]}),
        json!({"queries": [{"name":"a", "sql":"select 1", "op":"create"}]}),
    ] {
        let output = test.run_with_stdin(
            &["read", "--stdin", "--json"],
            &serde_json::to_vec(&input).unwrap(),
        );
        assert!(output.stdout.is_empty());
        test.assert_error(output, 2, "invalid");
    }
    // A valid request padded one byte past the input cap: without the cap it
    // would parse and reach the database, failing as exit 1 instead.
    let path = test.working_dir.path().join("too-large.json");
    let mut oversized = br#"{"queries":[{"name":"one","sql":"select 1"}]}"#.to_vec();
    oversized.resize(256 * 1024 + 1, b' ');
    std::fs::write(&path, oversized).unwrap();
    let output = test.run(&["read", "--file", path.to_str().unwrap(), "--json"]);
    assert!(output.stdout.is_empty());
    test.assert_error(output, 2, "invalid");
    for args in [
        vec!["read", "--json"],
        vec!["read", "--stdin", "--file", "queries.json", "--json"],
        vec!["read", "--stdin", "--project", "work", "--json"],
    ] {
        let output = test.run(&args);
        assert!(output.stdout.is_empty());
        test.assert_error(output, 2, "invalid");
    }
}
