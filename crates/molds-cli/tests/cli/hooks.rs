use crate::support::activate_hook_profile;
use crate::support::{CliTest, text};
use serde_json::Value;
use std::process::Stdio;

#[test]
fn hook_veto_maps_to_the_stable_policy_exit() {
    let test = CliTest::with_project('v');
    activate_hook_profile(
        &test,
        &[(
            "veto",
            "#!/bin/sh\ncat >/dev/null\necho deliberate-veto >&2\nexit 9\n",
            None,
        )],
        &[],
    );

    let blocked = test.assert_error(
        test.run(&["create", "Blocked", "--json"]),
        10,
        "policy_veto",
    );
    assert!(
        blocked["message"]
            .as_str()
            .unwrap()
            .contains("deliberate-veto")
    );
}

#[test]
fn hook_timeout_maps_to_the_stable_budget_exit() {
    let test = CliTest::with_project('t');
    activate_hook_profile(
        &test,
        &[("slow", "#!/bin/sh\ncat >/dev/null\nsleep 30\n", Some(1))],
        &[],
    );

    test.assert_error(
        test.run(&["create", "Times out", "--json"]),
        11,
        "budget_exceeded",
    );
}

#[test]
fn post_write_hook_failure_warns_without_changing_the_committed_result() {
    let test = CliTest::with_project('p');
    activate_hook_profile(
        &test,
        &[],
        &[(
            "post-fail",
            // The failure is recorded whatever the project's profile is by
            // the time the hook ends, so the hook changes it first.
            r#"#!/bin/sh
input=$(cat)
"$MOLDS_BIN" profile activate default --json >/dev/null || exit 0
case "$input" in
  *'"phase":"post_write"'*) echo post-failed >&2; exit 9 ;;
  *) exit 0 ;;
esac
"#,
            None,
        )],
    );

    let output = test.run(&["create", "Committed", "--json"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["result"]["revision"], 1);
    let warning: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(warning["schema_version"], 1);
    assert_eq!(warning["warning"], "post_write_hook_failed");
    assert_eq!(warning["hook"], "post-fail");
    assert_eq!(warning["write_committed"], true);
    assert_eq!(warning["failure_event_recorded"], true);

    let id = result["result"]["id"].as_str().unwrap();
    let shown = test.assert_success(test.run(&["show", id, "--json"]));
    assert_eq!(shown["result"]["document"]["title"], "Committed");
}

/// A writer told to stop while its hook runs takes the hook with it. Left
/// running, the hook would keep the database URL it was handed, and the
/// files molds wrote for it would stay behind.
#[test]
fn stopping_a_writer_stops_its_hook_and_removes_its_files() {
    use std::os::unix::process::ExitStatusExt;

    let test = CliTest::with_project('s');
    let started = test.working_dir.path().join("hook.pid");
    // The hook runs after commit, so no transaction is held while it waits.
    let hook = format!(
        "#!/bin/sh\ncat >/dev/null\necho $$ > '{0}.new'\nmv '{0}.new' '{0}'\nsleep 600\n",
        started.display()
    );
    activate_hook_profile(&test, &[], &[("wait", &hook, None)]);
    let temp = tempfile::tempdir().unwrap();
    let mut writer = test
        .command(&["create", "Stopped", "--json"])
        .env("TMPDIR", temp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let hook_pid = loop {
        if let Ok(pid) = std::fs::read_to_string(&started) {
            break pid.trim().to_string();
        }
        assert!(writer.try_wait().unwrap().is_none(), "the hook never ran");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };

    let signal = |signal: &str, pid: &str| {
        std::process::Command::new("kill")
            .args([signal, pid])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    assert!(signal("-TERM", &writer.id().to_string()));
    // The writer still ends by the signal, as its caller expects.
    assert_eq!(writer.wait().unwrap().signal(), Some(15));
    assert!(!signal("-0", &hook_pid), "the hook outlived its writer");
    let left = std::fs::read_dir(temp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    assert!(left.is_empty(), "hook files were left behind: {left:?}");
}

#[test]
fn pre_write_hook_can_show_its_own_project_without_deadlocking() {
    let test = CliTest::with_project('r');
    let created = test.assert_success(test.run(&["create", "Before", "--json"]));
    let id = created["result"]["id"].as_str().unwrap();
    let observed = test.working_dir.path().join("hook-show.json");
    let observed_revision = test.working_dir.path().join("hook-revision.json");
    let observed_revisions = test.working_dir.path().join("hook-revisions.json");
    let observed_states = test.working_dir.path().join("hook-states.json");
    let observed_schema = test.working_dir.path().join("hook-schema.json");
    let missing =
        test.assert_success(test.run(&["events", "emit", "ext.hook.missing", "null", "--json"]));
    test.assert_success(test.run(&[
        "events",
        "emit",
        "ext.hook.visible",
        "{\"ok\":true}",
        "--json",
    ]));
    postgres::Client::connect(&test.database_url, postgres::NoTls)
        .unwrap()
        .execute(
            "delete from events where project_id = (
                 select id from projects where name = $1
             ) and event_type = 'ext.hook.missing'",
            &[&test.project],
        )
        .unwrap();
    let event_script = test.working_dir.path().join("hook-events.sh");
    let api_script = test.working_dir.path().join("hook-api.sh");
    let hook = format!(
        r#"#!/bin/sh
set -eu
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*)
    state_path=$(printf '%s' "$input" | sed -n 's/.*"proposed_states":\[{{"id":"[^"]*","path":"\([^"]*\)".*/\1/p')
    grep -q '"title":"After"' "$state_path"
    test -z "${{MOLDS_RO_URL-}}"
    '{bin}' show '{id}' --json > '{show}'
    '{bin}' show '{id}' --revision 1 --json > '{revision}'
    '{bin}' show '{id}' --revisions --json > '{revisions}'
    '{bin}' states list --json > '{states}'
    '{bin}' schema --json > '{schema}'
    sh '{events}'
    sh '{api}' pre
    ;;
  *'"phase":"post_write"'*)
    test -n "${{MOLDS_RO_URL-}}"
    sh '{api}' post
    ;;
esac
"#,
        bin = env!("CARGO_BIN_EXE_molds"),
        id = id,
        show = observed.display(),
        revision = observed_revision.display(),
        revisions = observed_revisions.display(),
        states = observed_states.display(),
        schema = observed_schema.display(),
        events = event_script.display(),
        api = api_script.display(),
    );
    activate_hook_profile(
        &test,
        &[("read-own-project", &hook, None)],
        &[("read-own-project", &hook, None)],
    );
    let query =
        format!("select id, title, session_user as role from api_v1.molds where id = '{id}'");
    let read_input = test.working_dir.path().join("hook-read.json");
    std::fs::write(
        &read_input,
        serde_json::json!({"queries": [{"name": "mold", "sql": query}]}).to_string(),
    )
    .unwrap();
    let session_input = test.working_dir.path().join("hook-session.jsonl");
    let requests = [
        serde_json::json!({"id": "list", "argv": ["list"]}),
        serde_json::json!({"id": "sql", "argv": ["sql", query]}),
        serde_json::json!({"id": "profile", "argv": ["profile", "show"]}),
        serde_json::json!({"id": "ext", "argv": ["events", "emit", "ext.hook.forbidden", "null"]}),
        serde_json::json!({"id": "sql-again", "argv": ["sql", query]}),
        serde_json::json!({"id": "status", "argv": ["status"]}),
    ];
    std::fs::write(
        &session_input,
        requests
            .iter()
            .map(|request| format!("{request}\n"))
            .collect::<String>(),
    )
    .unwrap();
    std::fs::write(
        &api_script,
        format!(
            r#"set -eu
phase=$1
"$MOLDS_BIN" sql "{query}" --json > '{dir}/'$phase'-sql.json'
"$MOLDS_BIN" read --file '{read}' --json > '{dir}/'$phase'-read.json'
"$MOLDS_BIN" profile show --json > '{dir}/'$phase'-profile.json'
"$MOLDS_BIN" status --json > '{dir}/'$phase'-status.json'
"$MOLDS_BIN" session < '{session}' > '{dir}/'$phase'-session.jsonl'
code=0
"$MOLDS_BIN" events emit ext.hook.forbidden null --json > '{dir}/'$phase'-ext.out' 2> '{dir}/'$phase'-ext.err' || code=$?
test "$code" -eq 2
if test "$phase" = post; then
    code=0
    (unset MOLDS_RO_URL; "$MOLDS_BIN" sql 'select 1' --json > '{dir}/missing-ro.out' 2> '{dir}/missing-ro.err') || code=$?
    test "$code" -eq 1
fi
"#,
            query = query,
            dir = test.working_dir.path().display(),
            read = read_input.display(),
            session = session_input.display(),
        ),
    )
    .unwrap();
    let expected_profile = test.assert_success(test.run(&["profile", "show", "--json"]));
    let initial = test.assert_success(test.run(&["events", "--from-start", "--json"]));
    let first_cursor = initial["result"]["events"][0]["cursor"].as_str().unwrap();
    let tail_cursor = initial["result"]["resume_cursor"].as_str().unwrap();
    let epoch = tail_cursor.split(':').next().unwrap();
    let stale_cursor = format!("obsolete:{}:0", test.project);
    let future_cursor = format!("{epoch}:{}:{}", test.project, i64::MAX);
    let wrong_project = format!("{epoch}:other:0");
    let event_reads = [
        vec!["events", "--from-start", "--json"],
        vec!["events", "--from-start", "--limit", "1", "--json"],
        vec!["events", "--json"],
        vec!["events", "--limit", "1", "--json"],
        vec!["events", "--since", first_cursor, "--limit", "1", "--json"],
        vec!["events", "--since", tail_cursor, "--json"],
        vec!["events", "--since", &stale_cursor, "--json"],
        vec!["events", "--since", &future_cursor, "--json"],
        vec![
            "events",
            "--since",
            missing["result"]["cursor"].as_str().unwrap(),
            "--json",
        ],
        vec!["events", "--since", &wrong_project, "--json"],
    ];
    let mut event_commands = String::new();
    for (index, args) in event_reads.iter().enumerate() {
        let path = test.working_dir.path().join(format!("hook-events-{index}"));
        event_commands.push_str(&format!(
            "    code=0\n    '{}' {} > '{}.out' 2> '{}.err' || code=$?\n    printf '%s' \"$code\" > '{}.code'\n",
            env!("CARGO_BIN_EXE_molds"),
            args.iter().map(|arg| format!("'{arg}'")).collect::<Vec<_>>().join(" "),
            path.display(),
            path.display(),
            path.display(),
        ));
    }
    std::fs::write(event_script, event_commands).unwrap();
    let expected_events = event_reads
        .iter()
        .map(|args| test.run(args))
        .collect::<Vec<_>>();

    test.assert_success(test.run(&["title", id, "After", "--base-revision", "1", "--json"]));
    let seen: Value = serde_json::from_slice(&std::fs::read(observed).unwrap()).unwrap();
    assert_eq!(seen["result"]["document"]["title"], "Before");
    assert_eq!(seen["result"]["document"]["revision"], 1);
    let revision: Value =
        serde_json::from_slice(&std::fs::read(observed_revision).unwrap()).unwrap();
    assert_eq!(revision["result"]["document"]["title"], "Before");
    let revisions: Value =
        serde_json::from_slice(&std::fs::read(observed_revisions).unwrap()).unwrap();
    assert_eq!(revisions["result"].as_array().unwrap().len(), 1);
    let states: Value = serde_json::from_slice(&std::fs::read(observed_states).unwrap()).unwrap();
    assert_eq!(states["result"]["states"].as_array().unwrap().len(), 2);
    let schema: Value = serde_json::from_slice(&std::fs::read(observed_schema).unwrap()).unwrap();
    assert_eq!(schema["result"]["project"], test.project);
    for (index, (args, expected)) in event_reads.iter().zip(expected_events).enumerate() {
        let path = test.working_dir.path().join(format!("hook-events-{index}"));
        let stdout = std::fs::read(path.with_extension("out")).unwrap();
        let stderr = std::fs::read(path.with_extension("err")).unwrap();
        assert_eq!(
            std::fs::read_to_string(path.with_extension("code")).unwrap(),
            expected.status.code().unwrap().to_string(),
            "{args:?}: {}",
            text(&stderr),
        );
        assert_eq!(stdout, expected.stdout, "{args:?}");
        assert_eq!(stderr, expected.stderr, "{args:?}");
    }
    let expected_role = molds_contract::name::role_name(&test.role_urls().installation_id, "ro");
    for (phase, title) in [("pre", "Before"), ("post", "After")] {
        let captured = |suffix: &str| {
            std::fs::read(test.working_dir.path().join(format!("{phase}-{suffix}"))).unwrap()
        };
        let sql: Value = serde_json::from_slice(&captured("sql.json")).unwrap();
        assert_eq!(sql["result"]["rows"][0]["title"], title);
        assert_eq!(sql["result"]["rows"][0]["role"], expected_role);
        let read: Value = serde_json::from_slice(&captured("read.json")).unwrap();
        assert_eq!(read["result"]["results"][0]["rows"], sql["result"]["rows"]);
        let profile: Value = serde_json::from_slice(&captured("profile.json")).unwrap();
        assert_eq!(profile, expected_profile);
        let status: Value = serde_json::from_slice(&captured("status.json")).unwrap();
        assert_eq!(status["result"]["issues"], serde_json::json!([]));
        assert_eq!(status["result"]["managed_roles_valid"], true);
        assert!(captured("ext.out").is_empty());
        let refusal: Value = serde_json::from_slice(&captured("ext.err")).unwrap();
        assert_eq!(refusal["error"], "invalid");
        assert_eq!(refusal["exit_code"], 2);
        assert!(
            refusal["message"]
                .as_str()
                .unwrap()
                .contains("extension authority")
        );
        let frames = text(&captured("session.jsonl"))
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(frames.len(), requests.len());
        for (index, frame) in frames.iter().enumerate() {
            assert_eq!(frame["terminal"], false, "{frame}");
            assert_eq!(
                frame["exit_code"],
                if index == 3 { 2 } else { 0 },
                "{frame}"
            );
        }
        assert_eq!(frames[1]["envelope"], sql);
        assert_eq!(frames[2]["envelope"], profile);
        assert_eq!(frames[3]["envelope"], refusal);
        assert_eq!(frames[4]["envelope"], sql);
        assert_eq!(frames[5]["envelope"], status);
    }
    assert!(
        std::fs::read(test.working_dir.path().join("missing-ro.out"))
            .unwrap()
            .is_empty()
    );
    let missing_ro: Value = serde_json::from_slice(
        &std::fs::read(test.working_dir.path().join("missing-ro.err")).unwrap(),
    )
    .unwrap();
    assert_eq!(missing_ro["error"], "environment");
    assert_eq!(missing_ro["exit_code"], 1);

    let after = test.assert_success(test.run(&["show", id, "--json"]));
    assert_eq!(after["result"]["document"]["title"], "After");
    assert_eq!(after["result"]["document"]["revision"], 2);
}

#[test]
fn pre_write_hook_can_page_list_in_its_own_project_without_deadlocking() {
    let test = CliTest::with_project('d');
    test.assert_success(test.run(&["create", "Before", "--json"]));
    let observed = test.working_dir.path().join("hook-molds.json");
    let hook = format!(
        r#"#!/bin/sh
set -eu
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*)
    test -z "${{MOLDS_RO_URL-}}"
    '{}' list --fields --limit 20 --json > '{}'
    ;;
esac
"#,
        env!("CARGO_BIN_EXE_molds"),
        observed.display()
    );
    activate_hook_profile(&test, &[("read-molds", &hook, None)], &[]);

    test.assert_success(test.run(&["create", "Proposed", "--json"]));
    let seen: Value = serde_json::from_slice(&std::fs::read(observed).unwrap()).unwrap();
    let molds = seen["result"]["molds"].as_array().unwrap();
    assert_eq!(molds.len(), 1, "the hook sees committed state only");
    assert_eq!(molds[0]["title"], "Before");
    assert!(molds[0]["fields"].is_object());
}

#[test]
fn post_write_hooks_can_chain_beyond_the_old_depth_limit() {
    let test = CliTest::with_project('c');
    let marker = test.working_dir.path().join("post-chain");
    let hook = format!(
        r#"#!/bin/sh
set -eu
cat >/dev/null
if test -f '{}'; then count=$(wc -l < '{}'); else count=0; fi
printf 'run\n' >> '{}'
if test "$count" -lt 3; then
  '{}' create "Nested $count" --json >/dev/null
fi
"#,
        marker.display(),
        marker.display(),
        marker.display(),
        env!("CARGO_BIN_EXE_molds"),
    );
    activate_hook_profile(&test, &[], &[("chain", &hook, None)]);

    test.assert_success(test.run(&["create", "Root", "--json"]));
    let molds = test.assert_success(test.run(&["list", "--json"]));
    assert_eq!(molds["result"]["molds"].as_array().unwrap().len(), 4);
    assert_eq!(std::fs::read_to_string(marker).unwrap().lines().count(), 4);
    // Every level ran from the host's one execution copy. A copy built inside
    // the copy it runs from would lengthen the path with each level until
    // the filesystem refused it.
    let snapshots = test.home.path().join(".molds/profiles/snapshots");
    for snapshot in std::fs::read_dir(snapshots).unwrap() {
        assert!(!snapshot.unwrap().path().join("snapshots").exists());
    }
}

/// A hook that reacts to its own writes, such as one that stamps a line on
/// a mold after every write to it, would go on for ever. molds stops it at
/// a fixed nesting depth, and records the hook's writes under the hook's
/// name, not the name of whoever made the first write.
#[test]
fn a_self_triggering_post_write_hook_stops_at_the_nesting_bound() {
    use molds_contract::hooks::HOOK_NESTING_MAX;

    let test = CliTest::with_project('n');
    let runs = test.working_dir.path().join("runs");
    // The hook gives up by itself well past the bound, so that a molds which
    // did not stop it fails this test instead of running on.
    let hook = format!(
        r#"#!/bin/sh
input=$(cat)
printf '%s\n' "$MOLDS_HOOK_DEPTH" >> '{0}'
test "$(wc -l < '{0}')" -lt 20 || exit 0
id=$(printf '%s' "$input" | sed -E 's/.*"id":"([a-z0-9-]+)".*/\1/')
printf stamped | "$MOLDS_BIN" section append "$id" Audit --stdin --json >/dev/null
"#,
        runs.display(),
    );
    activate_hook_profile(&test, &[], &[("stamp", &hook, None)]);

    let created = test.assert_success(test.run(&["create", "Stamped", "--json"]));
    let depths = std::fs::read_to_string(runs).unwrap();
    assert_eq!(
        depths.lines().collect::<Vec<_>>(),
        (1..=HOOK_NESTING_MAX)
            .map(|depth| depth.to_string())
            .collect::<Vec<_>>()
    );
    // The deepest hook's write was refused; every one above it committed.
    let id = created["result"]["id"].as_str().unwrap();
    let shown = test.assert_success(test.run(&["show", id, "--json"]));
    assert_eq!(shown["result"]["document"]["revision"], HOOK_NESTING_MAX);

    let events = test.assert_success(test.run(&["events", "--from-start", "--json"]));
    let actors = events["result"]["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["mold"] == id)
        .map(|event| event["actor"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(actors[0], "cli-test");
    assert_eq!(actors[1], "hook:stamp for cli-test");
    assert_eq!(actors[2], "hook:stamp for hook:stamp for cli-test");
}

/// A nested write must not start its hooks on a fresh budget: the hook it
/// runs inside is stopped at a known time, which that hook's environment
/// carries, and the nested write's hooks get no longer.
#[test]
fn a_nested_write_inherits_what_is_left_of_its_hooks_time() {
    let test = CliTest::with_project('i');
    let seen = test.working_dir.path().join("deadlines");
    let hook = format!(
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' \"$MOLDS_HOOK_DEADLINE\" >> '{}'\n",
        seen.display()
    );
    // The hook's own limit, like the phase's, is longer than the time
    // inherited below, so that time is what bounds the hook.
    activate_hook_profile(&test, &[("observe", &hook, Some(7200))], &[]);

    test.assert_success(test.run(&["create", "Outermost", "--json"]));
    let deadline = std::fs::read_to_string(&seen).unwrap();
    assert!(deadline.trim().parse::<u64>().is_ok(), "got {deadline:?}");

    // A write nested in a hook with time left hands its own hook no later a
    // time, however long the files of a batch take to write first.
    let inherited = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + 100_000;
    let batch = (0..300)
        .map(|index| serde_json::json!({"op": "create", "title": format!("Nested {index}")}))
        .collect::<Vec<_>>();
    let mut nested = test
        .command(&["batch", "--stdin", "--json"])
        .env("MOLDS_HOOK_DEADLINE", inherited.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(nested.stdin.take().unwrap(), &batch).unwrap();
    test.assert_success(nested.wait_with_output().unwrap());
    let seen_deadlines = std::fs::read_to_string(&seen).unwrap();
    let handed_on: u64 = seen_deadlines.lines().last().unwrap().parse().unwrap();
    assert!(
        handed_on <= inherited,
        "the nested hook was given {} ms more than its write inherited",
        handed_on - inherited
    );

    // The time of a hook this write is nested in ran out long ago.
    let nested = test
        .command(&["create", "Nested", "--json"])
        .env("MOLDS_HOOK_DEADLINE", "1")
        .output()
        .unwrap();
    test.assert_error(nested, 11, "budget_exceeded");
    assert_eq!(
        std::fs::read_to_string(seen).unwrap().lines().count(),
        2,
        "a hook ran past the time it inherited"
    );
}

/// A hook that ends while a write it started in the background is still in
/// that write's own hook must not leave that hook running. The nested hook
/// is in a process group of its own, which only the nested molds command can
/// stop, so that command is told to stop before the group it is in is killed.
#[test]
fn a_hook_that_ends_takes_a_background_writes_hook_with_it() {
    let test = CliTest::with_project('b');
    let started = test.working_dir.path().join("nested-hook.pid");
    let hook = format!(
        r#"#!/bin/sh
cat >/dev/null
if test "$MOLDS_HOOK_DEPTH" -eq 1; then
  "$MOLDS_BIN" create Background --json >/dev/null 2>&1 &
  while test ! -f '{0}'; do sleep 0.01; done
  exit 0
fi
echo $$ > '{0}.new'
mv '{0}.new' '{0}'
exec sleep 600
"#,
        started.display()
    );
    activate_hook_profile(&test, &[], &[("background", &hook, None)]);

    test.assert_success(test.run(&["create", "Outermost", "--json"]));
    let nested_hook = std::fs::read_to_string(started).unwrap();
    let signal = |signal: &str| {
        std::process::Command::new("kill")
            .args([signal, nested_hook.trim()])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let outlived = signal("-0");
    signal("-KILL");
    assert!(
        !outlived,
        "the nested hook outlived the hook that started it"
    );
}

#[test]
fn pre_write_hook_cannot_opt_out_of_read_only_authority() {
    let test = CliTest::with_project('u');
    let refusal = test.working_dir.path().join("refusal");
    // The first nested write keeps the marker and must get the documented
    // refusal, not a permission error from the read-only role.
    let hook = format!(
        "#!/bin/sh\ncat >/dev/null\n'{0}' create Marked --json 2>'{1}'\nunset MOLDS_IN_HOOK\n'{0}' create Nested --json >/dev/null\n",
        env!("CARGO_BIN_EXE_molds"),
        refusal.display(),
    );
    activate_hook_profile(&test, &[("nested-write", &hook, None)], &[]);

    test.assert_error(test.run(&["create", "Outer", "--json"]), 10, "policy_veto");
    let molds = test.assert_success(test.run(&["list", "--json"]));
    assert!(molds["result"]["molds"].as_array().unwrap().is_empty());
    let refusal: Value = serde_json::from_slice(&std::fs::read(refusal).unwrap()).unwrap();
    assert_eq!(refusal["error"], "invalid");
}

/// Hooks run as children of molds under the same OS user, who can read any
/// of their processes' environment blocks. The pre-write hook is handed only
/// the read-only URL, so molds must not leave the app URL in its own.
#[test]
fn a_hook_cannot_read_the_app_credential_from_its_parent_environment() {
    let test = CliTest::with_project('e');
    let dump = test.working_dir.path().join("parent-environment");
    let hook = format!(
        "#!/bin/sh\ncat >/dev/null\nif test -r /proc/$PPID/environ; then tr '\\0' '\\n' < /proc/$PPID/environ; else ps eww -p $PPID; fi > '{}' 2>&1\n",
        dump.display(),
    );
    activate_hook_profile(&test, &[("peek", &hook, None)], &[]);

    test.assert_success(test.run(&["create", "Observed", "--json"]));
    let dump = std::fs::read_to_string(dump).unwrap();
    assert!(dump.contains("PATH="), "no environment was read: {dump}");
    let app_url = url::Url::parse(&test.role_urls().app_url).unwrap();
    assert!(!dump.contains(app_url.password().unwrap()));
}

#[test]
fn concurrent_same_idempotency_key_executes_hooks_once() {
    let test = CliTest::with_project('y');
    let log = test.working_dir.path().join("hook-runs");
    let hook = format!(
        "#!/bin/sh\ncat >/dev/null\nprintf 'run\\n' >> '{}'\nsleep 0.1\n",
        log.display()
    );
    activate_hook_profile(&test, &[("count", &hook, None)], &[("count", &hook, None)]);

    let arguments = [
        "create",
        "Exactly once",
        "--idempotency-key",
        "concurrent-key",
        "--json",
    ];
    let first = test
        .command(&arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let second = test
        .command(&arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    let first = test.assert_success(first);
    let second = test.assert_success(second);
    assert_eq!(first["result"]["id"], second["result"]["id"]);
    assert_ne!(first["result"]["reused"], second["result"]["reused"]);
    assert_eq!(
        std::fs::read_to_string(log).unwrap().lines().count(),
        2,
        "one pre-write and one post-write hook invocation are expected"
    );
}

#[test]
fn full_proposed_states_guard_large_apply_and_multi_mold_batch() {
    let test = CliTest::with_project('v');
    let first = test.assert_success(test.run(&["create", "First", "--json"]))["result"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let second = test.assert_success(test.run(&["create", "Second", "--json"]))["result"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let hook = r#"#!/usr/bin/env python3
import json
import pathlib
import sys

envelope = json.load(sys.stdin)
if envelope["phase"] == "pre_write":
    for proposed in envelope["proposed_states"]:
        state = json.loads(pathlib.Path(proposed["path"]).read_text())
        if any("FORBIDDEN" in section["content"]
               for section in state["document"]["sections"]):
            print("forbidden content", file=sys.stderr)
            raise SystemExit(9)
"#;
    activate_hook_profile(&test, &[("content-invariant", hook, None)], &[]);

    let shown = test.run(&["show", &first]);
    assert!(shown.status.success());
    let shown = String::from_utf8(shown.stdout).unwrap();
    let large = format!("FORBIDDEN{}", "x".repeat(300_000));
    let materialized = shown.replace(
        "<!-- molds:end -->",
        &format!("<!-- molds:section \"large\" -->\n{large}\n\n<!-- molds:end -->"),
    );
    test.assert_error(
        test.run_with_stdin(
            &["apply", &first, "--stdin", "--json"],
            materialized.as_bytes(),
        ),
        10,
        "policy_veto",
    );
    let unchanged = test.assert_success(test.run(&["show", &first, "--json"]));
    assert_eq!(unchanged["result"]["document"]["revision"], 1);

    let operations = serde_json::json!([
        {"op":"section_set", "id":first.clone(), "section":"ok", "content":"allowed", "base_revision":1},
        {"op":"section_set", "id":second.clone(), "section":"bad", "content":"FORBIDDEN", "base_revision":1}
    ]);
    test.assert_error(
        test.run_with_stdin(
            &["batch", "--stdin", "--json"],
            serde_json::to_vec(&operations).unwrap().as_slice(),
        ),
        10,
        "policy_veto",
    );
    for id in [&first, &second] {
        let value: Value = test.assert_success(test.run(&["show", id, "--json"]));
        assert_eq!(value["result"]["document"]["revision"], 1);
    }
}

#[test]
fn pre_write_hook_events_follow_reads_through_api_v1() {
    let test = CliTest::with_project('f');
    let created = test.assert_success(test.run(&["create", "Seed", "--json"]));
    let id = created["result"]["id"].as_str().unwrap();
    let dir = test.working_dir.path();
    let stale_cursor = format!("obsolete:{}:0", test.project);

    let hook = format!(
        r#"#!/bin/sh
set -eu
cat >/dev/null
# Follow from start emits the first page immediately over api_v1; stop once the
# full JSON line arrives instead of waiting for future writes.
"$MOLDS_BIN" events --follow --from-start --json > '{dir}/follow-project.out' 2> '{dir}/follow-project.err' &
pid=$!
i=0
while ! grep -q '"resume_cursor"' '{dir}/follow-project.out' 2>/dev/null && [ "$i" -lt 100 ]; do
  sleep 0.05
  i=$((i + 1))
done
kill "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true

# Per-mold follow resolves project_id via api_v1.projects before LISTEN.
"$MOLDS_BIN" events --mold '{id}' --follow --from-start --json > '{dir}/follow-mold.out' 2> '{dir}/follow-mold.err' &
pid=$!
i=0
while ! grep -q '"resume_cursor"' '{dir}/follow-mold.out' 2>/dev/null && [ "$i" -lt 100 ]; do
  sleep 0.05
  i=$((i + 1))
done
kill "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true

# Bare --follow resolves the tail cursor via api_v1 (events_follow_cursor) and
# stays alive waiting on LISTEN rather than failing on private tables.
"$MOLDS_BIN" events --follow --json > '{dir}/follow-tail.out' 2> '{dir}/follow-tail.err' &
pid=$!
sleep 0.3
kill -0 "$pid"
kill "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true

# A stale cursor under --follow returns reset_required (exit 24), not a raw
# relation "projects" does not exist error.
code=0
"$MOLDS_BIN" events --follow --since '{stale}' --json > '{dir}/follow-stale.out' 2> '{dir}/follow-stale.err' || code=$?
printf '%s' "$code" > '{dir}/follow-stale.code'
"#,
        dir = dir.display(),
        id = id,
        stale = stale_cursor,
    );
    activate_hook_profile(&test, &[("follow-probe", &hook, None)], &[]);

    test.assert_success(test.run(&["title", id, "Updated", "--base-revision", "1", "--json"]));

    for (name, expected_type) in [
        ("follow-project", "project.registered"),
        ("follow-mold", "core.create"),
    ] {
        let err = std::fs::read_to_string(dir.join(format!("{name}.err"))).unwrap();
        assert!(err.is_empty(), "{name} stderr: {err}");
        let out = std::fs::read_to_string(dir.join(format!("{name}.out"))).unwrap();
        let line = out.lines().next().expect("follow emitted a page");
        let page: Value = serde_json::from_str(line).unwrap();
        let events = page["result"]["events"].as_array().unwrap();
        assert!(!events.is_empty(), "{name}: {page}");
        assert_eq!(events[0]["event_type"], expected_type, "{name}: {page}");
    }
    let tail_err = std::fs::read_to_string(dir.join("follow-tail.err")).unwrap();
    assert!(tail_err.is_empty(), "follow-tail stderr: {tail_err}");

    assert_eq!(
        std::fs::read_to_string(dir.join("follow-stale.code")).unwrap(),
        "24"
    );
    let stale_err: Value =
        serde_json::from_slice(&std::fs::read(dir.join("follow-stale.err")).unwrap()).unwrap();
    assert_eq!(stale_err["error"], "reset_required", "{stale_err}");
}
