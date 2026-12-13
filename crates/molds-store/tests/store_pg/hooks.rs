use super::*;

#[test]
fn hooks_receive_proposed_state_and_post_revision() {
    let temp = tempfile::tempdir().unwrap();
    let pre_log = temp.path().join("pre.json");
    let post_log = temp.path().join("post.json");
    let body = format!(
        r#"
input=$(cat)
state_path=$(printf '%s' "$input" | sed -n 's/.*"path":"\([^"]*\)".*/\1/p')
test -f "$state_path"
grep -q '"title":"Hooked mold"' "$state_path"
case "$input" in
  *'"phase":"pre_write"'*) printf '%s' "$input" > '{}' ;;
  *'"phase":"post_write"'*) printf '%s' "$input" > '{}' ;;
  *) exit 8 ;;
esac
"#,
        pre_log.display(),
        post_log.display()
    );
    let config = HookRunner::new(vec![hook(&temp, "10-capture", &body)], url());
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    let created = store
        .mold_create(&project, &mold_title("Hooked mold"), None, None, None)
        .expect("hooked create");
    let pre: HookEnvelope = serde_json::from_slice(&fs::read(pre_log).unwrap()).unwrap();
    let post: HookEnvelope = serde_json::from_slice(&fs::read(post_log).unwrap()).unwrap();
    for envelope in [&pre, &post] {
        assert_matches_contract_schema("hook_envelope", &serde_json::to_value(envelope).unwrap());
    }
    assert_eq!(pre.phase, HookPhase::PreWrite);
    assert_eq!(post.phase, HookPhase::PostWrite);
    assert!(pre.new_revisions.is_empty());
    assert!(pre.aliases.is_empty());
    assert!(post.aliases.is_empty());
    assert_eq!(post.new_revisions[&created.id], revision(1));
    assert_eq!(pre.operations[0].op, "create");
    assert_eq!(pre.proposed_states[0].id, created.id);
    assert_eq!(pre.proposed_states[0].committed, None);
    assert!(
        !std::path::Path::new(&pre.proposed_states[0].path).exists(),
        "proposed-state files live only for the hook process"
    );
}

#[test]
fn state_admin_hooks_match_the_published_envelope_schema() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("state-hook.json");
    let body = format!("cat > '{}'", log.display());
    let config = HookRunner::new(vec![hook(&temp, "10-state", &body)], url());
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    store.states_add(&project, None, "review", None).unwrap();
    let envelope: HookEnvelope = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(envelope.operations[0].op, "states");
    assert_eq!(envelope.operations[0].payload.value["action"], "add");
    assert_matches_contract_schema("hook_envelope", &serde_json::to_value(envelope).unwrap());

    store
        .states_default(&project, None, "review", None)
        .unwrap();
    let envelope: HookEnvelope = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(
        envelope.operations[0].payload.value,
        serde_json::json!({"action": "default", "type": "mold", "state": "review"})
    );
    assert_matches_contract_schema("hook_envelope", &serde_json::to_value(envelope).unwrap());

    store
        .states_mode(
            &project,
            None,
            molds_contract::transition_mode::TransitionMode::Restricted,
            None,
        )
        .unwrap();
    let envelope: HookEnvelope = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(
        envelope.operations[0].payload.value,
        serde_json::json!({"action": "mode", "type": "mold", "mode": "restricted"})
    );
    assert_matches_contract_schema("hook_envelope", &serde_json::to_value(envelope).unwrap());

    store
        .states_initial(&project, None, "closed", true, None)
        .unwrap();
    let envelope: HookEnvelope = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(
        envelope.operations[0].payload.value,
        serde_json::json!({"action": "initial", "type": "mold", "state": "closed", "initial": true})
    );
    assert_matches_contract_schema("hook_envelope", &serde_json::to_value(envelope).unwrap());

    store.types_add(&project, "epic", None).unwrap();
    let envelope: HookEnvelope = serde_json::from_slice(&fs::read(&log).unwrap()).unwrap();
    assert_eq!(envelope.operations[0].op, "types");
    assert_eq!(
        envelope.operations[0].payload.value,
        serde_json::json!({"action": "add", "type": "epic"})
    );
    assert_matches_contract_schema("hook_envelope", &serde_json::to_value(envelope).unwrap());
}

#[test]
fn denying_a_missing_transition_is_a_no_op_that_runs_no_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let config = HookRunner::new(
        vec![hook(&temp, "10-refuse", "cat >/dev/null\nexit 99")],
        url(),
    );
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    let denied = store
        .states_deny(&project, None, "open", "closed", None)
        .unwrap();
    assert!(!denied.changed && !denied.reused);
}

#[test]
fn batch_post_write_hooks_receive_aliases_and_final_edge_states() {
    let temp = tempfile::tempdir().unwrap();
    let post_log = temp.path().join("batch-post.json");
    let states_log = temp.path().join("batch-states.txt");
    let body = format!(
        r#"
input=$(cat)
case "$input" in
  *'"phase":"post_write"'*)
    printf '%s' "$input" > '{}'
    printf '%s' "$input" | grep -o '"path":"[^"]*"' | cut -d'"' -f4 | while IFS= read -r path; do cat "$path"; done > '{}'
    ;;
esac
"#,
        post_log.display(),
        states_log.display()
    );
    let config = HookRunner::new(vec![hook(&temp, "10-batch-capture", &body)], url());
    let (mut store, project) = setup();
    let parent = store
        .mold_create(&project, &mold_title("Parent"), None, None, None)
        .unwrap()
        .id;
    let mut store = store.with_hooks(config);
    let result = store
        .batch_write(
            &project,
            vec![
                BatchOperation::Create {
                    title: mold_title("Draft"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("child")),
                },
                BatchOperation::TitleSet {
                    id: mold_ref("$child"),
                    title: mold_title("Child"),
                    base_revision: None,
                },
                BatchOperation::State {
                    id: mold_ref("$child"),
                    state: state_name("closed"),
                    base_revision: None,
                },
                BatchOperation::SectionSet {
                    id: mold_ref("$child"),
                    section: section_name("notes"),
                    content: "body".to_string(),
                    base_revision: None,
                },
                BatchOperation::FieldSet {
                    id: mold_ref("$child"),
                    key: field_key("priority"),
                    value: serde_json::json!(1),
                    base_revision: None,
                },
                BatchOperation::EdgeAdd {
                    from: mold_ref("$child"),
                    edge_type: edge_type("related"),
                    to: mold_ref(&parent),
                    base_revision: None,
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();

    let post: HookEnvelope = serde_json::from_slice(&fs::read(post_log).unwrap()).unwrap();
    // Hook authors code against the published payload shapes, so each
    // operation the store really sends must satisfy them.
    assert_matches_contract_schema("hook_envelope", &serde_json::to_value(&post).unwrap());
    assert_eq!(post.aliases, result.aliases);
    // The edge revises only its `from` mold, so the parent it points to has
    // no proposed state of its own.
    assert_eq!(post.proposed_states.len(), 1);
    assert_eq!(post.proposed_states[0].id, result.aliases["child"]);
    let states = fs::read_to_string(states_log).unwrap();
    assert!(states.contains(r#""title":"Child""#));
    assert!(states.contains(r#""edge_type":"related""#));
}

#[test]
fn edge_hook_states_equal_show_before_and_after_the_commit() {
    let temp = tempfile::tempdir().unwrap();
    let pre_log = temp.path().join("edge-pre.json");
    let states_log = temp.path().join("edge-final-states.txt");
    let body = format!(
        r#"
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*)
    printf '%s' "$input" > '{}'
    printf '%s' "$input" | grep -o '"path":"[^"]*"' | cut -d'"' -f4 | while IFS= read -r path; do cat "$path"; done > '{}'
    ;;
esac
"#,
        pre_log.display(),
        states_log.display()
    );
    let (mut setup_store, project) = setup();
    let from = rid(&setup_store
        .mold_create(&project, &mold_title("From"), None, None, None)
        .unwrap()
        .id);
    let to = rid(&setup_store
        .mold_create(&project, &mold_title("To"), None, None, None)
        .unwrap()
        .id);
    drop(setup_store);
    let config = HookRunner::new(vec![hook(&temp, "10-edge-final", &body)], url());
    let mut store = Store::connect(&url(), "edge-writer")
        .unwrap()
        .with_hooks(config);

    // Adding and removing take different paths to the proposed edge list.
    for add in [true, false] {
        let shown = |store: &mut Store| {
            let (document, meta) = store.mold_show(&from, ReadSurface::PrivateTables).unwrap();
            serde_json::to_string(&molds_contract::results::ShowResult { document, meta }).unwrap()
        };
        let before = shown(&mut store);
        let blocks = edge_type("blocks");
        if add {
            store
                .edge_add(&from, &blocks, &to, None, None, None)
                .unwrap();
        } else {
            store
                .edge_remove(&from, &blocks, &to, None, None, None)
                .unwrap();
        }
        let pre: HookEnvelope = serde_json::from_slice(&fs::read(&pre_log).unwrap()).unwrap();
        assert_matches_contract_schema("hook_envelope", &serde_json::to_value(&pre).unwrap());
        // The edge revises only its `from` mold.
        assert_eq!(pre.proposed_states.len(), 1);
        assert_eq!(pre.proposed_states[0].id, from.to_string());
        // The hook printed the proposed state, then the committed one.
        let captured = fs::read_to_string(&states_log).unwrap();
        let committed = pre.proposed_states[0].committed.as_ref().unwrap();
        let (proposed, committed) =
            captured.split_at(captured.len() - usize::try_from(committed.bytes).unwrap());
        assert_eq!(committed, before, "committed state diverged for {from}");
        assert_eq!(
            proposed,
            shown(&mut store),
            "hook state diverged for {from}"
        );
        let proposed: molds_contract::results::ShowResult = serde_json::from_str(proposed).unwrap();
        assert_eq!(proposed.meta.edges.len(), usize::from(add));
    }
}

#[test]
fn each_hook_gets_a_fresh_proposed_state_file() {
    let temp = tempfile::tempdir().unwrap();
    let poison = r#"
input=$(cat)
state_path=$(printf '%s' "$input" | sed -n 's/.*"path":"\([^"]*\)".*/\1/p')
printf 'corrupted by earlier hook' > "$state_path"
"#;
    let check = r#"
input=$(cat)
state_path=$(printf '%s' "$input" | sed -n 's/.*"path":"\([^"]*\)".*/\1/p')
grep -q '"title":"Fresh state"' "$state_path"
"#;
    let config = HookRunner::new(
        vec![
            hook(&temp, "10-poison", poison),
            hook(&temp, "20-check", check),
        ],
        url(),
    );
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    store
        .mold_create(&project, &mold_title("Fresh state"), None, None, None)
        .expect("later hook must not observe an earlier hook's edit");
    assert!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .iter()
            .all(|event| event.event_type != "core.hook_failed")
    );
}

#[test]
fn idempotent_replay_runs_no_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("runs");
    let body = format!("cat >/dev/null\necho run >> '{}'", log.display());
    let config = HookRunner::new(vec![hook(&temp, "10-count", &body)], url());
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    let first = store
        .mold_create(
            &project,
            &mold_title("Once"),
            None,
            None,
            Some(&idempotency_key("hook-idem")),
        )
        .unwrap();
    let replay = store
        .mold_create(
            &project,
            &mold_title("Once"),
            None,
            None,
            Some(&idempotency_key("hook-idem")),
        )
        .unwrap();
    assert_eq!(first.id, replay.id);
    assert!(replay.reused);
    assert_eq!(fs::read_to_string(log).unwrap().lines().count(), 2);
}

#[test]
fn no_op_writes_run_no_hooks() {
    let temp = tempfile::tempdir().unwrap();
    let log = temp.path().join("runs");
    let body = format!("cat >/dev/null\necho run >> '{}'", log.display());
    let config = HookRunner::new(vec![hook(&temp, "10-count", &body)], url());
    let (store, project) = setup();
    let mut store = store.with_hooks(config);
    let created = store
        .mold_create(&project, &mold_title("Steady"), None, None, None)
        .unwrap();
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 2);

    let standalone = store
        .title_set(
            &rid(&created.id),
            &mold_title("Steady"),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    assert!(!standalone.changed);
    let batch = store
        .batch_write(
            &project,
            vec![BatchOperation::TitleSet {
                id: mold_ref(&created.id),
                title: mold_title("Steady"),
                base_revision: Some(revision(1)),
            }],
            false,
            None,
            None,
        )
        .unwrap();
    assert!(!batch.writes[&created.id].changed);
    let canceled = store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&created.id),
                    title: mold_title("Temporary"),
                    base_revision: Some(revision(1)),
                },
                BatchOperation::TitleSet {
                    id: mold_ref(&created.id),
                    title: mold_title("Steady"),
                    base_revision: Some(revision(1)),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();
    assert!(!canceled.writes[&created.id].changed);
    assert_eq!(fs::read_to_string(log).unwrap().lines().count(), 2);
}

#[test]
fn pre_write_hook_veto_rolls_back_the_write() {
    let temp = tempfile::tempdir().unwrap();
    let body = r#"
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*'"op":"section_set"'*) echo 'section is forbidden' >&2; exit 7 ;;
  *) exit 0 ;;
esac
"#;
    let config = HookRunner::new(vec![hook(&temp, "10-veto", body)], url());
    let (store, project) = setup();
    let mut store = store.with_hooks(config);
    let id = rid(&store
        .mold_create(&project, &mold_title("Blocked"), None, None, None)
        .unwrap()
        .id);

    let err = store
        .section_set(
            &id,
            &section_name("Notes"),
            "must not land",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::HookVeto { .. }));
    assert_eq!(err.exit(), Exit::PolicyVeto);
    let (doc, _) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.revision, revision(1));
    assert!(doc.sections.is_empty());
}

#[test]
fn hook_runner_failures_are_generic_not_policy_vetoes() {
    let config = HookRunner::new(
        vec![HookCommand::path(
            "missing",
            "/definitely/missing/molds-hook",
        )],
        url(),
    );
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    let error = store
        .mold_create(&project, &mold_title("Must roll back"), None, None, None)
        .unwrap_err();
    assert!(matches!(error, StoreError::HookExecution { .. }));
    assert_eq!(error.exit(), Exit::Environment);

    // A hook that a signal ended returned no verdict either.
    {
        let temp = tempfile::tempdir().unwrap();
        let config = HookRunner::new(vec![hook(&temp, "10-killed", "kill -KILL $$")], url());
        let (store, project) = setup();
        let error = store
            .with_hooks(config)
            .mold_create(&project, &mold_title("Must roll back"), None, None, None)
            .unwrap_err();
        assert!(
            matches!(error, StoreError::HookExecution { .. }),
            "got {error:?}"
        );
    }
}

/// Connect to an initialized scratch database holding one registered project.
fn setup_scratch(name: &str) -> (Store, String) {
    let database_url = scratch_db(&format!("molds_{name}_{}", std::process::id()));
    let mut store = Store::connect(&database_url, "tester").unwrap();
    store.schema_install().unwrap();
    let project = "slowhook";
    assert!(store.project_register(project).unwrap().registered);
    (store, project.to_string())
}

#[test]
fn pre_write_hooks_share_one_phase_budget_and_exceeding_it_rolls_back() {
    let temp = tempfile::tempdir().unwrap();
    // A hook reports that it is running, then blocks until the test creates
    // its release file. How long a hook takes is therefore decided here, not
    // by how fast the machine starts a process.
    let slow = |name: &str| {
        let body = format!(
            r#"
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*)
    : > '{0}.started'
    while [ ! -e '{0}.release' ]; do sleep 0.05; done
    : > '{0}.done' ;;
  *) exit 0 ;;
esac
"#,
            temp.path().join(name).display()
        );
        hook(&temp, name, &body)
    };
    // The first hook is released halfway through the phase budget, measured
    // from before the write starts, so it has half the budget to start up and
    // the second hook has the other half to do the same. The second hook is
    // never released: only a deadline can end it. The phase budget bounds how
    // long the project lock is held.
    let hold = Duration::from_secs(10);
    let budgets = HookBudgets {
        per_hook: Duration::from_secs(120),
        pre_total: hold * 2,
        post_total: Duration::from_secs(1),
    };
    let config =
        HookRunner::new(vec![slow("10-slow"), slow("20-slow")], url()).with_budgets(budgets);
    let (store, project) = setup_scratch("hook_phase_budget");
    let mut store = store.with_hooks(config);

    let started = std::time::Instant::now();
    let err = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(hold);
            fs::write(temp.path().join("10-slow.release"), "").unwrap();
        });
        store
            .mold_create(&project, &mold_title("Must roll back"), None, None, None)
            .unwrap_err()
    });
    let elapsed = started.elapsed();
    assert!(matches!(err, StoreError::BudgetExceeded));
    assert_eq!(err.exit(), Exit::BudgetExceeded);
    // The budget ran out in the second hook, not the first: a hook cut off
    // alone would say nothing about the budget being shared.
    let reached = |marker: &str| temp.path().join(marker).exists();
    assert!(reached("10-slow.done"), "the first hook did not finish");
    assert!(reached("20-slow.started"), "the second hook never ran");
    // The second hook cannot start before the first is released. A budget of
    // its own would keep it alive for a full phase budget after that.
    assert!(
        elapsed < hold + budgets.pre_total,
        "the second hook got its own budget: {elapsed:?}"
    );
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(events.len(), 1, "only project.registered may remain");
}

/// A batch whose operations are each within the per-operation payload bound
/// can add up to far more than one of them. The hook is still handed every
/// operation: a hook profile must not cap the size of a batch, and a partial
/// envelope would hide operations from policy.
#[test]
fn a_large_batch_reaches_the_hook_whole() {
    let temp = tempfile::tempdir().unwrap();
    let seen = temp.path().join("envelope.json");
    let config = HookRunner::new(
        vec![hook(
            &temp,
            "10-capture",
            &format!("cat > '{}'", seen.display()),
        )],
        url(),
    );
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    let content = "x".repeat(molds_contract::hooks::HOOK_PAYLOAD_MAX_BYTES - 1024);
    let appends = 512 * 1024 / content.len();
    let mut operations = vec![BatchOperation::Create {
        title: mold_title("More than one envelope used to hold"),
        mold_type: None,
        state: None,
        alias: Some(batch_alias("mold")),
    }];
    operations.extend((0..appends).map(|_| BatchOperation::SectionAppend {
        id: mold_ref("$mold"),
        section: section_name("notes"),
        content: content.clone(),
        base_revision: None,
    }));
    store
        .batch_write(&project, operations, false, None, None)
        .unwrap();
    let envelope: HookEnvelope = serde_json::from_slice(&fs::read(seen).unwrap()).unwrap();
    assert_eq!(envelope.operations.len(), appends + 1);
    assert!(envelope.operations.iter().all(|op| !op.payload.truncated));
}

/// Waits for the process whose id a hook wrote to `pid_file` to disappear.
fn assert_process_is_gone(pid_file: &std::path::Path, message: &str) {
    let pid = fs::read_to_string(pid_file).expect("the hook started its child");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        assert!(std::time::Instant::now() < deadline, "{message}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn hook_timeout_terminates_the_entire_process_group() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("child.pid");
    let body = format!(
        r#"
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*) sleep 60 >/dev/null 2>&1 & echo $! > '{}'; wait ;;
  *) exit 0 ;;
esac
"#,
        child.display()
    );
    // per_hook leaves the shell time to start its child before the cut-off,
    // even on a machine busy enough to take seconds to start a process.
    // The child lets go of the hook's stderr: a survivor holding that pipe
    // would stall the write until it exited, and then pass for dead.
    let budgets = HookBudgets {
        per_hook: Duration::from_secs(10),
        pre_total: Duration::from_secs(120),
        post_total: Duration::from_secs(1),
    };
    let config = HookRunner::new(vec![hook(&temp, "10-tree", &body)], url()).with_budgets(budgets);
    let (store, project) = setup_scratch("hook_group_kill");
    let mut store = store.with_hooks(config);

    assert!(matches!(
        store.mold_create(&project, &mold_title("Must roll back"), None, None, None),
        Err(StoreError::BudgetExceeded)
    ));
    assert_process_is_gone(&child, "a timed-out hook child survived");
}

#[test]
fn hook_success_does_not_leave_background_descendants() {
    let temp = tempfile::tempdir().unwrap();
    let child = temp.path().join("child.pid");
    let body = format!(
        r#"
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*) sleep 60 & echo $! > '{}' ;;
  *) exit 0 ;;
esac
"#,
        child.display()
    );
    let config = HookRunner::new(vec![hook(&temp, "10-detach", &body)], url());
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    store
        .mold_create(&project, &mold_title("Committed"), None, None, None)
        .unwrap();
    assert_process_is_gone(&child, "a hook descendant outlived its parent");
}

#[test]
fn hooks_receive_only_the_credentials_for_their_phase() {
    if let Some(ran) = std::env::var_os("MOLDS_TEST_HOOK_ENV_CHILD") {
        let temp = tempfile::tempdir().unwrap();
        let body = r#"
input=$(cat)
test -z "${MOLDS_ADMIN_URL+x}"
test -z "${MOLDS_EXT_URL+x}"
case "$input" in
  *'"phase":"pre_write"'*)
    test -z "${MOLDS_RO_URL+x}"
    test "$MOLDS_DATABASE_URL" = "postgres://read-only"
    ;;
  *'"phase":"post_write"'*)
    test "$MOLDS_RO_URL" = "postgres://read-only"
    test "$MOLDS_DATABASE_URL" = "postgres://app"
    ;;
esac
"#;
        let command = hook(&temp, "10-env", body);
        let config = HookRunner::from_phases(
            vec![command.clone()],
            vec![command],
            "postgres://read-only",
            "postgres://app",
        );
        let (store, project) = setup();
        let mut store = store.with_hooks(config);
        store
            .mold_create(&project, &mold_title("Environment"), None, None, None)
            .unwrap();
        // A failing post-write hook does not fail the write, so its checks
        // count only if no failure was reported.
        assert_eq!(store.take_post_write_hook_diagnostics(), vec![]);
        fs::write(ran, "").unwrap();
        return;
    }

    // The child proves it ran by creating this file: a filter that matches no
    // test also exits successfully.
    let ran = tempfile::tempdir().unwrap();
    let ran = ran.path().join("ran");
    let status = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("hooks::hooks_receive_only_the_credentials_for_their_phase")
        .arg("--nocapture")
        .env("MOLDS_TEST_HOOK_ENV_CHILD", &ran)
        .env("MOLDS_ADMIN_URL", "postgres://admin-secret")
        .env("MOLDS_DATABASE_URL", "postgres://app-secret")
        .env("MOLDS_EXT_URL", "postgres://ext-secret")
        .env("MOLDS_RO_URL", "postgres://inherited-ro-secret")
        .status()
        .unwrap();
    assert!(
        status.success() && ran.exists(),
        "hook environment child failed"
    );
}

#[test]
fn post_write_hook_failure_is_evented_without_failing_the_write() {
    let temp = tempfile::tempdir().unwrap();
    let body = r#"
input=$(cat)
case "$input" in
  *'"phase":"post_write"'*) echo 'post processing failed' >&2; exit 9 ;;
  *) exit 0 ;;
esac
"#;
    let config = HookRunner::new(vec![hook(&temp, "10-post-fail", body)], url());
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    let created = store
        .mold_create(&project, &mold_title("Committed"), None, None, None)
        .expect("post failure cannot roll back the write");
    assert_eq!(
        store.take_post_write_hook_diagnostics(),
        vec![molds_store::PostWriteHookDiagnostic {
            hook: "10-post-fail".to_string(),
            failure_event_recorded: true,
        }]
    );
    assert_eq!(
        store
            .mold_show(&rid(&created.id), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .revision,
        revision(1)
    );
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let failure = events
        .iter()
        .find(|event| event.event_type == "core.hook_failed")
        .expect("post failure event");
    assert_eq!(failure.payload["hook"], "10-post-fail");
    assert_eq!(failure.payload["exit_code"], 9);
    assert_eq!(failure.payload["stderr"], "post processing failed");
}

#[test]
fn hook_stderr_is_scrubbed_before_it_is_persisted_or_vetoes() {
    let temp = tempfile::tempdir().unwrap();
    let body = r#"
input=$(cat)
case "$input" in
  *'"phase":"post_write"'*)
    echo "connect failed: $MOLDS_DATABASE_URL" >&2
    # Client libraries also print a password outside any URL, and JSON
    # logging or a quoted DSN escapes its backslash and quote.
    printf '%s\n' 'dsn: user=molds_x_ro password=hun\ter"2' >&2
    printf '%s\n' '{"password": "hun\\ter\"2"}' >&2
    printf '%s\n' "dsn: password='hun\\\\ter\"2'" >&2
    exit 9 ;;
  *) echo "connect failed: $MOLDS_DATABASE_URL" >&2; exit 0 ;;
esac
"#;
    let config = HookRunner::new(
        vec![hook(&temp, "10-leaky", body)],
        "postgres://molds_x_ro:hun%5Cter%222@127.0.0.1:5432/molds",
    );
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    store
        .mold_create(&project, &mold_title("Leaky hook"), None, None, None)
        .unwrap();
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let failure = events
        .iter()
        .find(|event| event.event_type == "core.hook_failed")
        .expect("post failure event");
    let stderr = failure.payload["stderr"].as_str().unwrap();
    assert_eq!(
        stderr,
        "connect failed: postgres://molds_x_ro:***@127.0.0.1:5432/molds\n\
         dsn: user=molds_x_ro password=***\n\
         {\"password\": \"***\"}\n\
         dsn: password='***'"
    );

    let veto = HookRunner::new(
        vec![hook(
            &temp,
            "10-leaky-veto",
            "cat >/dev/null\necho \"failed: $MOLDS_DATABASE_URL\" >&2\nexit 1",
        )],
        "postgres://molds_x_ro:hunter2@127.0.0.1:5432/molds",
    );
    let mut store = store.with_hooks(veto);
    let error = store
        .mold_create(&project, &mold_title("Vetoed"), None, None, None)
        .expect_err("the hook vetoes");
    assert!(!error.to_string().contains("hunter2"), "{error}");
    assert!(error.to_string().contains("***"), "{error}");
}

#[test]
fn post_write_hook_timeout_is_bounded_and_evented() {
    let temp = tempfile::tempdir().unwrap();
    let body = r#"
input=$(cat)
case "$input" in
  *'"phase":"post_write"'*) while :; do :; done ;;
  *) exit 0 ;;
esac
"#;
    // per_hook and pre_total must not race process-spawn latency: they also
    // bound this hook's pre-write run, and a timed-out pre phase fails the
    // write before the post phase under test ever runs. The post hook never
    // exits by itself, so only the 50ms phase deadline, which is min-ed with
    // per_hook, can end it long before per_hook would.
    let budgets = HookBudgets {
        per_hook: Duration::from_secs(120),
        pre_total: Duration::from_secs(120),
        post_total: Duration::from_millis(50),
    };
    let config =
        HookRunner::new(vec![hook(&temp, "10-post-timeout", body)], url()).with_budgets(budgets);
    let (store, project) = setup();
    let mut store = store.with_hooks(config);

    let started = std::time::Instant::now();
    store
        .mold_create(
            &project,
            &mold_title("Committed before timeout"),
            None,
            None,
            None,
        )
        .expect("post timeout cannot fail a committed write");
    let elapsed = started.elapsed();
    assert!(
        elapsed < budgets.per_hook / 2,
        "the post phase budget did not bound the hook: {elapsed:?}"
    );
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let failure = events
        .iter()
        .find(|event| event.event_type == "core.hook_failed")
        .expect("post timeout event");
    assert_eq!(failure.payload["hook"], "10-post-timeout");
    assert_eq!(failure.payload["timed_out"], true);
}

#[test]
fn write_guard_refuses_pre_write_hook_reentry() {
    if let Some(ran) = std::env::var_os("MOLDS_TEST_WRITE_GUARD_CHILD") {
        let mut store = Store::connect(&url(), "guard-test").unwrap();
        assert!(matches!(
            store.schema_install(),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.project_register("guarded"),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            store.mold_create("guarded", &mold_title("Refused"), None, None, None),
            Err(StoreError::Invalid(_))
        ));
        fs::write(ran, "").unwrap();
        return;
    }

    // The child proves it ran by creating this file: a filter that matches no
    // test also exits successfully.
    let ran = tempfile::tempdir().unwrap();
    let ran = ran.path().join("ran");
    let status = Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("hooks::write_guard_refuses_pre_write_hook_reentry")
        .arg("--nocapture")
        .env("MOLDS_TEST_WRITE_GUARD_CHILD", &ran)
        .env("MOLDS_IN_HOOK", "1")
        .status()
        .unwrap();
    assert!(status.success() && ran.exists(), "guard child failed");
}
