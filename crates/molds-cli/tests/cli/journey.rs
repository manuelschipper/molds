use crate::support::CliTest;
use crate::support::activate_hook_profile;
use crate::support::command_without_molds_environment;
use crate::support::text;
use serde_json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write;
use std::process::Output;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn published_multi_agent_journey_is_executable() {
    let test = CliTest::with_project('d');
    let mut script = String::new();
    let mut in_shell_block = false;
    for line in include_str!("../../../../docs/journey.md").lines() {
        if line == "```sh" {
            assert!(!in_shell_block, "nested shell block");
            in_shell_block = true;
        } else if line == "```" && in_shell_block {
            in_shell_block = false;
            script.push('\n');
        } else if in_shell_block {
            script.push_str(line);
            script.push('\n');
        }
    }
    assert!(!in_shell_block, "unterminated shell block");
    let selected_project = format!("PROJECT={}\n", test.project);
    let replaced = script.replacen("PROJECT=work\n", &selected_project, 1);
    assert_ne!(replaced, script, "journey must declare its example project");
    script = replaced;

    let binary = std::path::Path::new(env!("CARGO_BIN_EXE_molds"));
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(binary.parent().unwrap().to_path_buf())
            .chain(std::env::split_paths(&old_path)),
    )
    .unwrap();

    for run in 1..=2 {
        let mut child = command_without_molds_environment("sh")
            .current_dir(test.working_dir.path())
            .env("PATH", &path)
            .env("MOLDS_PROJECT", &test.project)
            .env("XDG_CONFIG_HOME", test.config_home.path())
            .env("HOME", test.home.path())
            .env("MOLDS_DATABASE_URL", &test.role_urls().app_url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "journey run {run} failed\nstdout:\n{}\nstderr:\n{}",
            text(&output.stdout),
            text(&output.stderr),
        );
    }
}

/// A pre-write hook that lets a mold enter `closed` only when its proposed
/// document carries `"verified": true`. molds writes each proposed state as
/// compact JSON, so plain `grep` is enough and the hook costs no interpreter.
const CLOSE_GATE: &str = r#"#!/bin/sh
for path in $(grep -o '"id":"[^"]*","path":"[^"]*"' | cut -d'"' -f8); do
  if grep -q '"state":"closed"' "$path" && ! grep -q '"verified":true' "$path"; then
    echo "close gate: set verified=true before closing" >&2
    exit 3
  fi
done
"#;

/// Runs molds as named agents, checks every envelope against the JSON Schemas
/// the binary itself publishes, and records each process's wall time.
struct Journey<'a> {
    test: &'a CliTest,
    result: jsonschema::Validator,
    error: jsonschema::Validator,
    event: jsonschema::Validator,
    timings: RefCell<Vec<(String, Duration)>>,
}

impl<'a> Journey<'a> {
    /// Returns the journey and the `schema --json` result it validates against.
    fn start(test: &'a CliTest) -> (Self, Value) {
        let schema = test.assert_success(test.run(&["schema", "--json"]))["result"].take();
        let (result, error, event) = {
            let shapes = schema["json_shapes"].as_array().unwrap();
            let registry = shapes
                .iter()
                .fold(jsonschema::Registry::new(), |registry, shape| {
                    registry
                        .add(shape["schema"]["$id"].as_str().unwrap(), &shape["schema"])
                        .unwrap()
                })
                .prepare()
                .unwrap();
            let validator = |name: &str| {
                let shape = shapes.iter().find(|shape| shape["name"] == name).unwrap();
                jsonschema::options()
                    .with_registry(&registry)
                    .build(&shape["schema"])
                    .unwrap()
            };
            (validator("result"), validator("error"), validator("event"))
        };
        let journey = Journey {
            test,
            result,
            error,
            event,
            timings: RefCell::new(Vec::new()),
        };
        (journey, schema)
    }

    fn run(&self, actor: &str, args: &[&str], stdin: Option<&[u8]>) -> Output {
        let label = match args[0] {
            "section" | "lease" => format!("{} {}", args[0], args[1]),
            verb => verb.to_string(),
        };
        let mut command = self.test.command(args);
        command
            .env("MOLDS_ACTOR", actor)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let mut child = command.spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.unwrap_or_default())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        self.timings.borrow_mut().push((label, started.elapsed()));
        output
    }

    /// Asserts one schema-valid success envelope on stdout and returns its result.
    fn succeeded(&self, args: &[&str], output: Output) -> Value {
        assert!(
            output.status.success(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert!(
            output.stderr.is_empty(),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert_eq!(
            output.stdout.iter().filter(|byte| **byte == b'\n').count(),
            1
        );
        let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(self.result.is_valid(&envelope), "{args:?}: {envelope}");
        assert_eq!(keys(&envelope), ["result", "schema_version"]);
        envelope["result"].clone()
    }

    /// Asserts one schema-valid error envelope on stderr with exactly the base
    /// keys plus `extra`, and returns it.
    fn failed(
        &self,
        args: &[&str],
        output: Output,
        code: i32,
        slug: &str,
        extra: &[&str],
    ) -> Value {
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}: {}",
            text(&output.stderr)
        );
        assert!(
            output.stdout.is_empty(),
            "{args:?}: {}",
            text(&output.stdout)
        );
        let envelope: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert!(self.error.is_valid(&envelope), "{args:?}: {envelope}");
        assert_eq!(envelope["error"], slug);
        let mut expected = ["error", "exit_code", "message", "schema_version"].to_vec();
        expected.extend_from_slice(extra);
        expected.sort_unstable();
        assert_eq!(keys(&envelope), expected);
        envelope
    }

    fn ok(&self, actor: &str, args: &[&str], stdin: Option<&[u8]>) -> Value {
        self.succeeded(args, self.run(actor, args, stdin))
    }

    fn fails(
        &self,
        actor: &str,
        args: &[&str],
        stdin: Option<&[u8]>,
        code: i32,
        slug: &str,
        extra: &[&str],
    ) -> Value {
        self.failed(args, self.run(actor, args, stdin), code, slug, extra)
    }

    /// Prints per-operation timings as a table and one `MOLDS_E2E_TIMINGS`
    /// JSON line. They are a benchmark signal, never an assertion.
    fn report(&self, setup: Duration, total: Duration) {
        let millis = |duration: &Duration| duration.as_secs_f64() * 1000.0;
        let timings = self.timings.borrow();
        let mut operations: BTreeMap<&str, Vec<Duration>> = BTreeMap::new();
        for (label, elapsed) in timings.iter() {
            operations.entry(label).or_default().push(*elapsed);
        }
        let mut summary = serde_json::Map::new();
        println!(
            "capability journey: setup {:.0} ms, total {:.0} ms, {} molds processes",
            millis(&setup),
            millis(&total),
            timings.len()
        );
        for (label, samples) in &mut operations {
            samples.sort_unstable();
            let sum: Duration = samples.iter().sum();
            let median = samples[samples.len() / 2];
            let max = samples[samples.len() - 1];
            println!(
                "  {label:<14} n={:<3} median={:>6.1} ms max={:>6.1} ms sum={:>7.1} ms",
                samples.len(),
                millis(&median),
                millis(&max),
                millis(&sum)
            );
            summary.insert(
                label.to_string(),
                json!({"n": samples.len(), "median_ms": millis(&median),
                       "max_ms": millis(&max), "sum_ms": millis(&sum)}),
            );
        }
        println!(
            "MOLDS_E2E_TIMINGS {}",
            json!({"setup_ms": millis(&setup), "total_ms": millis(&total), "operations": summary})
        );
    }
}

fn keys(value: &Value) -> Vec<&str> {
    let mut keys = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    keys
}

/// One realistic multi-agent run through every core guarantee the README
/// promises: a planner splits work atomically, a builder works under a lease
/// and loses a compare-and-swap race, dies, and is fenced after a rescuer
/// reclaims its lease; a lost response is replayed; a newly adopted profile
/// hook vetoes an early close; an event consumer pages and resumes; a report
/// reads SQL.
/// Every envelope, error slug, exit code, and event is asserted, so contract
/// churn fails here. Timings are printed, never asserted.
#[test]
fn multi_agent_capability_journey_holds_every_core_guarantee() {
    let started = Instant::now();
    let test = CliTest::with_project('c');
    let (journey, schema) = Journey::start(&test);
    let setup = started.elapsed();
    let project = test.project.as_str();

    // Automation branches on exit codes, so renumbering one must fail here.
    assert_eq!(
        schema["exit_codes"],
        json!([
            {"slug": "ok", "code": 0}, {"slug": "environment", "code": 1},
            {"slug": "invalid", "code": 2},
            {"slug": "policy_veto", "code": 10}, {"slug": "budget_exceeded", "code": 11},
            {"slug": "cas_conflict", "code": 20}, {"slug": "lease_held", "code": 21},
            {"slug": "lease_stale", "code": 22}, {"slug": "key_mismatch", "code": 23},
            {"slug": "reset_required", "code": 24}, {"slug": "not_found", "code": 30},
            {"slug": "profile_unavailable", "code": 31},
            {"slug": "projection_too_large", "code": 32},
            {"slug": "project_archived", "code": 33}
        ])
    );

    let created = journey.ok(
        "human",
        &[
            "create",
            "Make the importer retry-safe",
            "--idempotency-key",
            "plan",
            "--json",
        ],
        None,
    );
    assert_eq!(keys(&created), ["changed", "id", "reused", "revision"]);
    let parent = created["id"].as_str().unwrap().to_string();
    assert_eq!(parent, format!("{project}-1"));
    assert_eq!(created["revision"], 1);

    // The planner's first split names a missing mold in its last operation.
    // The whole transaction rolls back, including the creates before it.
    let split = |last_edge_target: &str| {
        serde_json::to_vec(&json!([
            {"op": "create", "title": "Parse input", "as": "parse"},
            {"op": "create", "title": "Write output", "as": "write"},
            {"op": "edge_add", "from": "$parse", "edge_type": "part-of", "to": parent},
            {"op": "edge_add", "from": "$write", "edge_type": "part-of", "to": last_edge_target},
            {"op": "section_set", "id": parent, "section": "Specification",
             "content": "Preserve section order and retry safely.", "base_revision": 1}
        ]))
        .unwrap()
    };
    let broken = journey.fails(
        "planner",
        &["batch", "--stdin", "--json"],
        Some(&split(&format!("{project}-999"))),
        30,
        "not_found",
        &["operation_index"],
    );
    assert_eq!(broken["operation_index"], 3);
    let listed = journey.ok("planner", &["list", "--json"], None);
    assert_eq!(keys(&listed), ["has_more", "molds", "next_after"]);
    assert_eq!(listed["molds"].as_array().unwrap().len(), 1);

    // The corrected split's response is lost, and the retry replays it.
    let batch = ["batch", "--stdin", "--idempotency-key", "split", "--json"];
    let applied = journey.ok("planner", &batch, Some(&split(&parent)));
    assert_eq!(keys(&applied), ["aliases", "results", "reused", "writes"]);
    let parse = applied["aliases"]["parse"].as_str().unwrap().to_string();
    let write = applied["aliases"]["write"].as_str().unwrap().to_string();
    assert_eq!(
        applied["writes"],
        json!({
            &parent: {"revision": 2, "changed": true},
            &parse: {"revision": 1, "changed": true},
            &write: {"revision": 1, "changed": true}
        })
    );
    assert_eq!(applied["results"].as_array().unwrap().len(), 5);
    assert_eq!(applied["reused"], false);
    let replayed = journey.ok("planner", &batch, Some(&split(&parent)));
    assert_eq!(replayed["reused"], true);
    assert_eq!(replayed["aliases"], applied["aliases"]);
    assert_eq!(replayed["writes"], applied["writes"]);

    // The builder claims the work, saying which process holds it; a rival is
    // refused while the lease lives.
    let claim = journey.ok(
        "builder",
        &[
            "lease",
            "claim",
            &parent,
            "build",
            "--ttl",
            "60",
            "--note",
            "build runner pid 4242",
            "--json",
        ],
        None,
    );
    assert_eq!(
        keys(&claim),
        [
            "claimed_revision",
            "deadline",
            "id",
            "live",
            "note",
            "purpose",
            "reused",
            "token",
            "ttl_seconds"
        ]
    );
    assert_eq!(claim["claimed_revision"], 2);
    assert_eq!(claim["note"], "build runner pid 4242");
    let builder_token = claim["token"].as_str().unwrap().to_string();
    // The refusal names the holder, its note, and when to come back.
    let held = journey.fails(
        "rival",
        &["lease", "claim", &parent, "build", "--json"],
        None,
        21,
        "lease_held",
        &["deadline", "holder", "note"],
    );
    assert_eq!(held["holder"], "builder");
    assert_eq!(held["note"], claim["note"]);
    assert_eq!(held["deadline"], claim["deadline"]);
    let decided = journey.ok(
        "builder",
        &[
            "section",
            "set",
            &parent,
            "Decisions",
            "--stdin",
            "--base-revision",
            "2",
            "--lease",
            &builder_token,
            "--json",
        ],
        Some(b"One guarded write per section."),
    );
    assert_eq!(decided["revision"], 3);

    // Leases fence their holder, not other writers: the reviewer needs none.
    let reviewed = journey.ok(
        "reviewer",
        &[
            "section",
            "set",
            &parent,
            "Review",
            "--stdin",
            "--base-revision",
            "3",
            "--json",
        ],
        Some(b"Reject duplicate input."),
    );
    assert_eq!(reviewed["revision"], 4);

    // The builder's write from revision 3 is stale. `changed` names only the
    // Review section, so it retries its Outcome at the current revision.
    let beat = journey.ok(
        "builder",
        &["lease", "beat", &builder_token, "--json"],
        None,
    );
    assert_eq!(keys(&beat), ["deadline", "token", "ttl_seconds"]);
    let outcome = |base: &'static str| {
        [
            "section",
            "set",
            &parent,
            "Outcome",
            "--stdin",
            "--base-revision",
            base,
            "--lease",
            &builder_token,
            "--json",
        ]
    };
    let conflict = journey.fails(
        "builder",
        &outcome("3"),
        Some(b"Importer complete."),
        20,
        "cas_conflict",
        &["changed", "current_revision", "target_changed"],
    );
    assert_eq!(conflict["current_revision"], 4);
    assert_eq!(
        conflict["changed"],
        json!({"title": false, "state": false, "fields": [], "sections": ["Review"], "edges": []})
    );
    assert_eq!(conflict["target_changed"], false);
    let built = journey.ok("builder", &outcome("4"), Some(b"Importer complete."));
    assert_eq!(built["revision"], 5);
    assert_eq!(built["changed"], true);
    // Identical content is a no-op: no revision, event, or hook run.
    let same = journey.ok("builder", &outcome("5"), Some(b"Importer complete."));
    assert_eq!(
        same,
        json!({"id": &parent, "revision": 5, "changed": false, "reused": false})
    );

    // The builder dies. Its lease lapses by the database clock, and the
    // rescuer's claims are refused until then. The deadline is moved into the
    // past here so only the product, not the test, waits on wall time.
    let reclaim = ["lease", "claim", &parent, "build", "--ttl", "30", "--json"];
    journey.fails(
        "rescuer",
        &reclaim,
        None,
        21,
        "lease_held",
        &["deadline", "holder", "note"],
    );
    let lapsed = postgres::Client::connect(&test.database_url, postgres::NoTls)
        .unwrap()
        .execute(
            "update leases set deadline = clock_timestamp() - interval '1 second'
             where token = $1::text::uuid",
            &[&builder_token],
        )
        .unwrap();
    assert_eq!(lapsed, 1);
    let reclaimed = journey.ok("rescuer", &reclaim, None);
    assert_eq!(reclaimed["claimed_revision"], 5);
    let rescuer_token = reclaimed["token"].as_str().unwrap().to_string();
    assert_ne!(rescuer_token, builder_token);

    // The dead builder's late write is fenced even on the lock-free path.
    journey.fails(
        "builder",
        &[
            "section",
            "append",
            &parent,
            "Log",
            "--stdin",
            "--lease",
            &builder_token,
            "--json",
        ],
        Some(b"late"),
        22,
        "lease_stale",
        &[],
    );

    // The rescuer's corrected write loses its response. Resending the same
    // request replays the receipt; changing the intent under that key fails.
    let retry = [
        "section",
        "set",
        &parent,
        "Outcome",
        "--stdin",
        "--base-revision",
        "5",
        "--lease",
        &rescuer_token,
        "--idempotency-key",
        "outcome",
        "--json",
    ];
    let corrected: &[u8] = b"Importer complete; duplicates are rejected.";
    let first = journey.ok("rescuer", &retry, Some(corrected));
    assert_eq!(
        first,
        json!({"id": &parent, "revision": 6, "changed": true, "reused": false})
    );
    let again = journey.ok("rescuer", &retry, Some(corrected));
    assert_eq!(
        again,
        json!({"id": &parent, "revision": 6, "changed": true, "reused": true})
    );
    journey.fails(
        "rescuer",
        &retry,
        Some(b"Something else."),
        23,
        "key_mismatch",
        &[],
    );

    // Before shipping, the project adopts a profile whose hook vetoes closing
    // unverified work. It is adopted late because macOS assesses each fresh
    // hook executable, which costs about a second per hooked write there.
    let adopting = Instant::now();
    activate_hook_profile(&test, &[("close-gate", CLOSE_GATE, None)], &[]);
    journey
        .timings
        .borrow_mut()
        .push(("(profile adopt)".to_string(), adopting.elapsed()));
    journey.fails(
        "human",
        &["state", &parent, "closed", "--base-revision", "6", "--json"],
        None,
        10,
        "policy_veto",
        &[],
    );

    // Verify and close the parent and both children in one transaction, then
    // hand the lease back.
    let mut finish = Vec::new();
    for (id, base) in [(&parent, 6), (&parse, 1), (&write, 1)] {
        finish.push(
            json!({"op": "field_set", "id": id, "key": "verified", "value": true,
                           "base_revision": base}),
        );
        finish.push(json!({"op": "state", "id": id, "state": "closed", "base_revision": base}));
    }
    let finished = journey.ok(
        "rescuer",
        &["batch", "--stdin", "--json"],
        Some(&serde_json::to_vec(&finish).unwrap()),
    );
    assert_eq!(
        finished["writes"],
        json!({
            &parent: {"revision": 7, "changed": true},
            &parse: {"revision": 2, "changed": true},
            &write: {"revision": 2, "changed": true}
        })
    );
    let released = journey.ok(
        "rescuer",
        &["lease", "release", &rescuer_token, "--json"],
        None,
    );
    assert_eq!(released, json!({"released": true, "reused": false}));

    // Every change is kept: the next agent sees who wrote what, and any
    // earlier revision is readable.
    let revisions = journey.ok("auditor", &["show", &parent, "--revisions", "--json"], None);
    let revisions = revisions.as_array().unwrap();
    assert_eq!(
        keys(&revisions[0]),
        ["actor", "content_hash", "created_at", "deleted", "revision"]
    );
    assert_eq!(
        revisions
            .iter()
            .map(|revision| revision["actor"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "human", "planner", "builder", "reviewer", "builder", "rescuer", "rescuer"
        ]
    );
    let section_names = |document: &Value| {
        document["sections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|section| section["name"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let before_outcome = journey.ok(
        "auditor",
        &["show", &parent, "--revision", "4", "--json"],
        None,
    );
    assert_eq!(
        section_names(&before_outcome["document"]),
        ["Specification", "Decisions", "Review"]
    );
    let current = journey.ok("auditor", &["show", &parent, "--json"], None);
    assert_eq!(keys(&current), ["document", "meta"]);
    let document = &current["document"];
    assert_eq!(
        keys(document),
        ["fields", "revision", "sections", "state", "title"]
    );
    assert_eq!(document["revision"], 7);
    assert_eq!(document["state"], "closed");
    assert_eq!(document["fields"], json!({"verified": true}));
    assert_eq!(
        section_names(document),
        ["Specification", "Decisions", "Review", "Outcome"]
    );
    assert_eq!(document["sections"][3]["content"], text(corrected));
    assert_eq!(current["meta"]["edges"].as_array().unwrap().len(), 2);

    // A consumer pages the stream from the start, resuming each page from the
    // cursor it saved, until it is caught up.
    let mut events = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = match &cursor {
            None => journey.ok(
                "watcher",
                &["events", "--from-start", "--limit", "4", "--json"],
                None,
            ),
            Some(cursor) => journey.ok(
                "watcher",
                &["events", "--since", cursor, "--limit", "4", "--json"],
                None,
            ),
        };
        assert_eq!(
            keys(&page),
            [
                "events",
                "has_earlier",
                "has_more",
                "reset_required",
                "resume_cursor",
                "start_cursor"
            ]
        );
        events.extend(page["events"].as_array().unwrap().iter().cloned());
        cursor = Some(page["resume_cursor"].as_str().unwrap().to_string());
        if page["has_more"] == false {
            break;
        }
    }
    let cursor = cursor.unwrap();
    let caught_up = journey.ok("watcher", &["events", "--since", &cursor, "--json"], None);
    assert_eq!(caught_up["events"], json!([]));
    assert_eq!(caught_up["has_more"], false);
    assert_eq!(caught_up["resume_cursor"], cursor.as_str());
    for (index, event) in events.iter().enumerate() {
        assert!(journey.event.is_valid(event), "{event}");
        assert_eq!(
            keys(event),
            [
                "actor",
                "created_at",
                "cursor",
                "event_type",
                "mold",
                "payload",
                "seq",
                "session_principal"
            ]
        );
        assert_eq!(event["seq"], index + 1, "gap or duplicate at {event}");
    }
    // Refused, failed, replayed, and no-op writes and heartbeats emit nothing.
    let parent = parent.as_str();
    let (parse, write) = (parse.as_str(), write.as_str());
    assert_eq!(
        events
            .iter()
            .map(|event| (
                event["event_type"].as_str().unwrap(),
                event["mold"].as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("project.registered", None),
            ("core.create", Some(parent)),
            ("core.create", Some(parse)),
            ("core.create", Some(write)),
            ("core.edge_add", Some(parse)),
            ("core.edge_add", Some(write)),
            ("core.section_set", Some(parent)),
            ("core.lease_claim", Some(parent)),
            ("core.section_set", Some(parent)),
            ("core.section_set", Some(parent)),
            ("core.section_set", Some(parent)),
            ("core.lease_claim", Some(parent)),
            ("core.section_set", Some(parent)),
            ("core.profile_activated", None),
            ("core.field_set", Some(parent)),
            ("core.state", Some(parent)),
            ("core.field_set", Some(parse)),
            ("core.state", Some(parse)),
            ("core.field_set", Some(write)),
            ("core.state", Some(write)),
            ("core.lease_release", Some(parent)),
        ]
    );
    // Event consumers filter `core.state` events on these payload keys.
    let closes = events
        .iter()
        .filter(|event| event["event_type"] == "core.state" && event["payload"]["to"] == "closed")
        .collect::<Vec<_>>();
    assert_eq!(
        keys(&closes[0]["payload"]),
        ["from", "mold", "revision", "to"]
    );
    assert_eq!(
        closes
            .iter()
            .map(|event| event["payload"]["mold"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [parent, parse, write]
    );

    // Reports are SQL over the public api_v1 views.
    let report = journey.ok(
        "reporter",
        &[
            "sql",
            &format!(
                "select state, count(*) as molds from api_v1.molds \
                 where project = '{project}' group by state order by state"
            ),
            "--json",
        ],
        None,
    );
    assert_eq!(
        report,
        json!({"rows": [{"molds": 3, "state": "closed"}], "truncation": null})
    );
    let snapshot = json!({"queries": [
        {"name": "children", "sql": format!(
            "select from_id from api_v1.edges where project = '{project}' \
             and to_id = '{parent}' and edge_type = 'part-of' order by from_seq")},
        {"name": "leases", "sql": format!(
            "select count(*) as held from api_v1.leases where project = '{project}'")}
    ]});
    let read = journey.ok(
        "reporter",
        &["read", "--stdin", "--json"],
        Some(&serde_json::to_vec(&snapshot).unwrap()),
    );
    assert_eq!(
        read,
        json!({"results": [
            {"name": "children", "rows": [{"from_id": parse}, {"from_id": write}], "truncation": null},
            {"name": "leases", "rows": [{"held": 0}], "truncation": null}
        ]})
    );

    journey.report(setup, started.elapsed());
}
