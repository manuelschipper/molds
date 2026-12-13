use crate::support::{CliTest, mold_title, text};

#[test]
fn sql_reports_truncation_on_the_correct_channel() {
    let test = CliTest::with_project('t');
    test.store()
        .mold_create(
            &test.project,
            &mold_title("Large query result"),
            None,
            None,
            None,
        )
        .unwrap();
    let query = "select repeat(title, 300000) as title from api_v1.molds limit 1";

    let rendered = test.run(&["sql", query]);
    assert!(rendered.status.success(), "{}", text(&rendered.stderr));
    assert!(!text(&rendered.stdout).contains("truncated"));
    assert!(
        text(&rendered.stderr).contains("truncated; add a LIMIT to the query"),
        "{}",
        text(&rendered.stderr)
    );

    let json = test.run(&["sql", query, "--json"]);
    assert!(!text(&json.stderr).contains("truncated; add a LIMIT"));
    let json = test.assert_success(json);
    assert!(json["result"].get("truncated").is_none());
    assert_eq!(json["result"]["truncation"], "byte_cap");

    let rows = "select n from generate_series(1, 1001) n";
    let limited = test.assert_success(test.run(&["sql", rows, "--limit", "1000", "--json"]));
    assert_eq!(limited["result"]["rows"].as_array().unwrap().len(), 1000);
    assert_eq!(limited["result"]["truncation"], "row_cap");
    test.assert_error(
        test.run(&["sql", rows, "--limit", "1001", "--json"]),
        2,
        "invalid",
    );
}

#[test]
fn standalone_and_profile_sql_keep_the_read_only_authority() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let test = CliTest::with_project('q');
    let source = test.working_dir.path().join("sql-profile");
    fs::create_dir(&source).unwrap();
    fs::write(
        source.join("molds-package.json"),
        r#"{
          "name":"sqltest","version":"1",
          "compatibility":{"core":">=0.1.0,<0.2.0"},
          "profile":{
            "types":[{"name":"mold","is_default":true,"transition_mode":"open",
              "states":[{"name":"open","is_default":true,"is_initial":true},{"name":"closed","is_default":false,"is_initial":false}]}],
            "audit":{"command":["audit"]},
            "commands":{"sqlchild":["child"]}
          }
        }"#,
    )
    .unwrap();
    fs::write(
        source.join("audit"),
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\n' '{\"audit_version\":1,\"compliant\":true,\"violations\":[]}'\n",
    ).unwrap();
    fs::write(
        source.join("child"),
        "#!/bin/sh\nexec \"$MOLDS_BIN\" sql \"$@\"\n",
    )
    .unwrap();
    for name in ["audit", "child"] {
        fs::set_permissions(source.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
    test.assert_success(test.run(&["profile", "install", source.to_str().unwrap(), "--json"]));
    test.assert_success(test.run(&["profile", "activate", "sqltest@1", "--json"]));

    for verb in ["sql", "sqlchild"] {
        let value = test.assert_success(test.run(&[
            verb,
            "select session_user as principal, current_setting('transaction_read_only') as read_only",
            "--json",
        ]));
        assert_eq!(
            value["result"]["rows"][0]["principal"],
            molds_contract::name::role_name(&test.role_urls().installation_id, "ro")
        );
        assert_eq!(value["result"]["rows"][0]["read_only"], "on");
        let user_text = "O'Brien'); select pg_sleep(6); -- $2 \\ %_\n雪";
        let bound = test.assert_success(test.run(&[
            verb,
            "select $2 as empty, $1 as value, $1 as repeated, $3::integer as n, pg_typeof($3)::text as parameter_type, $4 as flag, '$5' as literal /* $6 */",
            "--param", user_text,
            "--param", "",
            "--param", "42",
            "--param=--json",
            "--json",
        ]));
        assert_eq!(
            bound["result"]["rows"],
            serde_json::json!([{
                "empty": "", "value": user_text, "repeated": user_text,
                "n": 42, "parameter_type": "text", "flag": "--json", "literal": "$5"
            }])
        );
        for (query, params) in [
            ("select $1 as value", vec![]),
            ("select $1 as value, $2 as other", vec!["one"]),
            ("select 1 as n", vec!["extra"]),
            ("select $1 as value", vec!["one", "extra"]),
        ] {
            let mut args = vec![verb, query, "--json"];
            for param in params {
                args.extend(["--param", param]);
            }
            let failed = test.run(&args);
            assert!(failed.stdout.is_empty());
            let failed = test.assert_error(failed, 2, "invalid");
            assert!(
                failed["message"]
                    .as_str()
                    .unwrap()
                    .contains("bind parameters")
            );
        }
        // PostgreSQL itself must refuse these, so the refusal text is its
        // own and an unrelated failure cannot stand in for it.
        for (query, refusal) in [
            ("select * from public.molds", "permission denied"),
            (
                "with changed as (delete from public.molds returning *) select count(*) from changed",
                "permission denied",
            ),
            ("select 1; select 2", "multiple commands"),
            ("selec 1", "syntax error"),
            ("delete from api_v1.states", "cannot delete from view"),
        ] {
            // The caller's query is at fault, not the database connection.
            let refused = test.assert_error(test.run(&[verb, query, "--json"]), 2, "invalid");
            let message = refused["message"].as_str().unwrap();
            assert!(message.contains(refusal), "{message}");
        }
        let bounded =
            test.assert_success(test.run(&[verb, "select repeat('x', 300000) as value", "--json"]));
        assert_eq!(bounded["result"]["truncation"], "byte_cap");
        let timed_out = test.run(&[verb, "select pg_sleep(6)", "--json"]);
        assert!(timed_out.stdout.is_empty());
        let timed_out = test.assert_error(timed_out, 1, "environment");
        let message = timed_out["message"].as_str().unwrap();
        assert!(message.contains("timed out"), "{message}");
        assert!(message.contains("project_id"), "{message}");
    }

    let wrong_installation = test
        .command(&["sql", "select 1", "--json"])
        .env("MOLDS_INTERNAL_PROFILE_COMMAND", "1")
        .env("MOLDS_INSTALLATION_ID", "00000000000000000000000000000000")
        .env("MOLDS_RO_URL", &test.role_urls().ro_url)
        .output()
        .unwrap();
    test.assert_error(wrong_installation, 1, "environment");
    let wrong_role = test
        .command(&["sql", "select 1", "--json"])
        .env("MOLDS_INTERNAL_PROFILE_COMMAND", "1")
        .env("MOLDS_INSTALLATION_ID", &test.role_urls().installation_id)
        .env("MOLDS_RO_URL", &test.role_urls().app_url)
        .output()
        .unwrap();
    test.assert_error(wrong_role, 1, "environment");
}
