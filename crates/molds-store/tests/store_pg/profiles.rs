use super::*;
use molds_contract::installation_id::InstallationId;
use molds_contract::list_since_timestamp::ListSinceTimestamp;
use molds_contract::profiles::{
    PROFILE_AUDIT_VERSION, ProfileAuditEnvelope, ProfileAuditResult, ProfileHookBudgets,
    ProfilePin, ProfileRenames, default_profile_pin,
};
use molds_contract::results::{
    EdgeRuleDefinition, StateDefinition, TransitionDefinition, TypeDefinition,
};
use molds_contract::sha256::Sha256Digest;
use molds_contract::transition_mode::TransitionMode;
use molds_store::ProfileRuntime;
use serde_json::json;
use std::fs;
use std::sync::mpsc;
use std::time::Duration;

fn package() -> (tempfile::TempDir, ProfilePin) {
    let package = tempfile::tempdir().unwrap();
    fs::write(
        package.path().join("molds-package.json"),
        r#"{
  "name":"test-profile",
  "version":"1",
  "compatibility":{"core":">=0.1.0,<0.2.0"},
  "profile":{
    "types":[{"name":"mold","is_default":true,"transition_mode":"open",
      "states":[{"name":"open","is_default":true,"is_initial":true},{"name":"closed","is_default":false,"is_initial":false}]}],
    "audit":{"command":["audit"]}
  }
}"#,
    )
    .unwrap();
    fs::write(package.path().join("audit"), "unused").unwrap();
    let pin = ProfilePin {
        name: "test-profile".to_string(),
        version: "1".to_string(),
        digest: molds_store::profile_package_digest(package.path()).unwrap(),
    };
    (package, pin)
}

fn runtime(
    package: &tempfile::TempDir,
    pin: ProfilePin,
    hook_budgets: ProfileHookBudgets,
) -> Result<ProfileRuntime, StoreError> {
    ProfileRuntime::from_package(
        package.path(),
        package.path(),
        pin,
        json!({}),
        hook_budgets,
        &url(),
        &url(),
        "019c017705e77cc29ab9bd39aad01cb4",
    )
}

fn verified_runtime() -> (tempfile::TempDir, ProfilePin, ProfileRuntime) {
    let (package, pin) = package();
    let runtime = runtime(&package, pin.clone(), ProfileHookBudgets::default()).unwrap();
    (package, pin, runtime)
}

fn candidate() -> ProfilePin {
    ProfilePin {
        name: "test-profile".to_string(),
        version: "1".to_string(),
        digest: Sha256Digest::parse(&format!("sha256:{}", "a".repeat(64))).unwrap(),
    }
}

fn states() -> Vec<StateDefinition> {
    vec![
        StateDefinition {
            name: "open".to_string(),
            is_default: true,
            is_initial: true,
        },
        StateDefinition {
            name: "closed".to_string(),
            is_default: false,
            is_initial: false,
        },
    ]
}

/// The starter vocabulary: one open default type with the starter states.
fn types() -> Vec<TypeDefinition> {
    vec![TypeDefinition {
        name: "mold".to_string(),
        is_default: true,
        transition_mode: TransitionMode::Open,
        states: states(),
        transitions: Vec::new(),
        edge_rules: Vec::new(),
    }]
}

fn passing_audit() -> Option<ProfileAuditResult> {
    Some(ProfileAuditResult::new(vec![]))
}

/// A runtime is what marks a writer as running the pinned package, so it must
/// not be built from a tree or budgets other than the ones pinned.
#[test]
fn runtime_refuses_a_package_that_differs_from_its_pin() {
    let (package, pin) = package();
    assert!(matches!(
        runtime(&package, candidate(), ProfileHookBudgets::default()),
        Err(StoreError::ProfileUnavailable { .. })
    ));
    let undeclared = ProfileHookBudgets {
        hook_timeouts: BTreeMap::from([("pre_write:undeclared".to_string(), 1)]),
        ..ProfileHookBudgets::default()
    };
    assert!(matches!(
        runtime(&package, pin.clone(), undeclared),
        Err(StoreError::Invalid(_))
    ));
    // The tree is hashed when the runtime is built: one that matched its pin
    // when the pin was taken, and was changed since, is refused.
    fs::write(package.path().join("audit"), "changed").unwrap();
    assert!(matches!(
        runtime(&package, pin, ProfileHookBudgets::default()),
        Err(StoreError::ProfileUnavailable { .. })
    ));
}

/// The auditor is handed a database URL, so a failing client is the likeliest
/// thing to land on its stderr, which is then shown to the operator.
#[test]
fn a_failing_auditor_reports_its_stderr_without_the_database_password() {
    let envelope = ProfileAuditEnvelope {
        audit_version: PROFILE_AUDIT_VERSION,
        project: "test".to_string(),
        installation_id: InstallationId::parse("019c017705e77cc29ab9bd39aad01cb4").unwrap(),
        candidate: candidate(),
        config: json!({}),
        types: types(),
        renames: None,
        timeout_seconds: 30,
        output_limit_bytes: 1024,
    };
    let error = molds_store::run_profile_audit(
        std::path::Path::new("/bin/sh"),
        &[
            "-c".to_string(),
            r#"echo "connect failed: $MOLDS_DATABASE_URL" >&2; exit 1"#.to_string(),
        ],
        &envelope,
        "postgres://molds_x_ro:hunter2@127.0.0.1:5432/molds",
        "tester",
        None,
    )
    .unwrap_err();
    assert!(matches!(error, StoreError::Environment(_)), "got {error:?}");
    let message = error.to_string();
    assert!(!message.contains("hunter2"), "{message}");
    assert!(message.contains("molds_x_ro:***@"), "{message}");
}

#[test]
fn active_profile_is_atomic_and_required_by_every_writer() {
    let (mut store, project) = setup();
    // Vocabulary the profile does not declare, which activation must replace.
    store
        .states_add(
            &project,
            None,
            "review",
            Some(&idempotency_key("add-review")),
        )
        .unwrap();
    store
        .states_allow(&project, None, "open", "review", None)
        .unwrap();
    assert_eq!(
        store
            .project_profile(&project, ReadSurface::PrivateTables)
            .unwrap()
            .pin,
        default_profile_pin()
    );
    // An edge the open default profile let a `mold` start.
    let [from, to] = ["from", "to"].map(|title| {
        rid(&store
            .mold_create(&project, &mold_title(title), None, None, None)
            .unwrap()
            .id)
    });
    store
        .edge_add(&from, &edge_type("blocks"), &to, None, None, None)
        .unwrap();

    let (_package, pin, runtime) = verified_runtime();
    let budgets = ProfileHookBudgets::default();
    // `mold` is restricted, and its former default `open` is no longer
    // initial; the new `note` type keeps its own open vocabulary and becomes
    // the default type.
    let vocabulary = vec![
        TypeDefinition {
            name: "mold".to_string(),
            is_default: false,
            transition_mode: TransitionMode::Restricted,
            states: vec![
                StateDefinition {
                    name: "closed".to_string(),
                    is_default: true,
                    is_initial: true,
                },
                StateDefinition {
                    name: "open".to_string(),
                    is_default: false,
                    is_initial: false,
                },
            ],
            transitions: vec![TransitionDefinition {
                from: "closed".to_string(),
                to: "open".to_string(),
            }],
            edge_rules: Vec::new(),
        },
        TypeDefinition {
            name: "note".to_string(),
            is_default: true,
            transition_mode: TransitionMode::Open,
            states: vec![StateDefinition {
                name: "open".to_string(),
                is_default: true,
                is_initial: true,
            }],
            transitions: Vec::new(),
            edge_rules: Vec::new(),
        },
    ];
    // Restricted `mold` declares no rule for the existing edge, so both the
    // audit preview and activation refuse it.
    let violations = store
        .profile_edge_violations(&project, &vocabulary)
        .unwrap();
    assert_eq!(violations.len(), 1);
    assert_eq!(violations[0].rule, "core.profile_edge");
    assert_eq!(violations[0].mold.as_deref(), Some(&*from.to_string()));
    assert!(matches!(
        store.profile_activate(
            &project,
            pin.clone(),
            json!({}),
            budgets.clone(),
            &vocabulary,
            None,
            None,
            Duration::ZERO,
            |_| panic!("a profile its edges violate must not run the audit"),
        ),
        Err(StoreError::ProfileAuditFailed { violations: 1 })
    ));
    let mut vocabulary = vocabulary;
    vocabulary[0].edge_rules = vec![EdgeRuleDefinition {
        edge_type: "blocks".to_string(),
        target_type: "mold".to_string(),
    }];
    assert!(
        store
            .profile_edge_violations(&project, &vocabulary)
            .unwrap()
            .is_empty()
    );
    let activated = store
        .profile_activate(
            &project,
            pin.clone(),
            json!({}),
            budgets.clone(),
            &vocabulary,
            None,
            Some(&idempotency_key("activate-profile")),
            Duration::ZERO,
            |_| Ok(passing_audit()),
        )
        .unwrap();
    assert!(activated.changed && activated.audited);
    assert_eq!(
        store
            .types_read(&project, ReadSurface::PrivateTables)
            .unwrap()
            .types,
        vocabulary
    );
    assert_eq!(
        store
            .project_profile(&project, ReadSurface::PrivateTables)
            .unwrap()
            .pin,
        pin
    );
    assert!(matches!(
        store.mold_create(&project, &mold_title("wrong runtime"), None, None, None),
        Err(StoreError::ProfileUnavailable { .. })
    ));
    // Extension events are outside profile policy, so the same caller emits.
    store
        .events_emit(
            &project,
            &ExtensionEventType::parse("ext.test.ungoverned").unwrap(),
            json!({}),
            None,
        )
        .unwrap();

    let mut governed = Store::connect(&url(), "profile-writer")
        .unwrap()
        .with_profile_runtime(runtime.clone());
    governed
        .mold_create(
            &project,
            &mold_title("governed"),
            Some(&type_name("mold")),
            Some(&state_name("closed")),
            None,
        )
        .unwrap();
    assert!(matches!(
        governed.mold_create(
            &project,
            &mold_title("not initial"),
            Some(&type_name("mold")),
            Some(&state_name("open")),
            None
        ),
        Err(StoreError::InitialStateDenied { .. })
    ));
    // `open` is not initial in `mold`, but `note` is open and is the default.
    let note = rid(&governed
        .mold_create(
            &project,
            &mold_title("a note"),
            None,
            Some(&state_name("open")),
            None,
        )
        .unwrap()
        .id);
    // The profile's edge rules let a `mold` block only another `mold`.
    assert!(matches!(
        governed.edge_add(&from, &edge_type("blocks"), &note, None, None, None),
        Err(StoreError::EdgeDenied { .. })
    ));
    let before_events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();
    let mut replaced_hooks = Store::connect(&url(), "profile-writer")
        .unwrap()
        .with_profile_runtime(runtime)
        .with_hooks(HookRunner::new(Vec::new(), url()));
    assert!(matches!(
        replaced_hooks.mold_create(
            &project,
            &mold_title("unverified hooks"),
            None,
            Some(&state_name("open")),
            None
        ),
        Err(StoreError::ProfileUnavailable { .. })
    ));
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_events
    );
    assert!(matches!(
        governed.states_add(&project, None, "review", None),
        Err(StoreError::ProfileOwnsVocabulary { .. })
    ));
    // A vocabulary write that committed before the activation still replays
    // its receipt: the retry of a lost response must not read as a refusal.
    let replayed = governed
        .states_add(
            &project,
            None,
            "review",
            Some(&idempotency_key("add-review")),
        )
        .unwrap();
    assert!(replayed.changed && replayed.reused);

    let replay = store
        .profile_activate(
            &project,
            pin.clone(),
            json!({}),
            ProfileHookBudgets::default(),
            &vocabulary,
            None,
            Some(&idempotency_key("activate-profile")),
            Duration::ZERO,
            |_| panic!("idempotent activation must not rerun the audit"),
        )
        .unwrap();
    assert!(replay.reused);

    // Activating what is already active changes nothing and announces nothing.
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();
    let repeated = store
        .profile_activate(
            &project,
            pin.clone(),
            json!({}),
            ProfileHookBudgets::default(),
            &vocabulary,
            None,
            None,
            Duration::ZERO,
            |_| panic!("an unchanged activation must not rerun the audit"),
        )
        .unwrap();
    assert!(!repeated.changed && !repeated.reused);
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        events
    );

    store
        .profile_activate(
            &project,
            default_profile_pin(),
            json!({}),
            ProfileHookBudgets::default(),
            &[],
            None,
            None,
            Duration::ZERO,
            |_| panic!("default has no external audit"),
        )
        .unwrap();
    store.states_add(&project, None, "review", None).unwrap();
}

#[test]
fn failed_audit_rolls_back_profile_vocabulary_and_event() {
    let (mut store, project) = setup();
    let before_events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();
    let error = store
        .profile_activate(
            &project,
            candidate(),
            json!({}),
            ProfileHookBudgets::default(),
            &types(),
            None,
            None,
            Duration::ZERO,
            |_| {
                Ok(Some(ProfileAuditResult::new(vec![
                    molds_contract::profiles::ProfileViolation {
                        rule: "test.failure".to_string(),
                        mold: None,
                        message: "not compliant".to_string(),
                    },
                ])))
            },
        )
        .unwrap_err();
    assert!(matches!(
        error,
        StoreError::ProfileAuditFailed { violations: 1 }
    ));
    assert_eq!(
        store
            .project_profile(&project, ReadSurface::PrivateTables)
            .unwrap()
            .pin,
        default_profile_pin()
    );
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_events
    );
}

#[test]
fn activation_lock_fences_a_writer_that_resolved_the_old_profile() {
    let (mut activation_store, project) = setup();
    let activation_project = project.clone();
    let pin = candidate();
    let (audit_entered_tx, audit_entered_rx) = mpsc::channel();
    let (release_audit_tx, release_audit_rx) = mpsc::channel();
    let activation = std::thread::spawn(move || {
        activation_store.profile_activate(
            &activation_project,
            pin,
            json!({}),
            ProfileHookBudgets::default(),
            &types(),
            None,
            None,
            Duration::ZERO,
            |_| {
                audit_entered_tx.send(()).unwrap();
                release_audit_rx.recv().unwrap();
                Ok(passing_audit())
            },
        )
    });
    audit_entered_rx.recv().unwrap();

    let writer_project = project.clone();
    let (writer_started_tx, writer_started_rx) = mpsc::channel();
    let (writer_result_tx, writer_result_rx) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        let mut writer = Store::connect(&url(), "old-profile-writer").unwrap();
        writer_started_tx.send(()).unwrap();
        let result = writer.mold_create(
            &writer_project,
            &mold_title("must be fenced"),
            None,
            None,
            None,
        );
        writer_result_tx.send(result).unwrap();
    });
    writer_started_rx.recv().unwrap();
    assert!(
        writer_result_rx
            .recv_timeout(Duration::from_millis(100))
            .is_err(),
        "writer passed the project lock while the authoritative audit was running"
    );

    release_audit_tx.send(()).unwrap();
    assert!(activation.join().unwrap().unwrap().changed);
    let error = writer_result_rx.recv().unwrap().unwrap_err();
    assert!(matches!(error, StoreError::ProfileUnavailable { .. }));
    writer.join().unwrap();
}

/// Resolving a profile's runtime reads its whole package from disk, however
/// large. A transaction left open meanwhile would be ended by its idle
/// timeout and fail the write, so the store must hold none: each operation
/// that resolves is observed from another connection while its resolver runs.
#[test]
fn a_profile_runtime_is_resolved_with_no_transaction_open() {
    let (mut store, project) = setup();
    let (_package, pin, runtime) = verified_runtime();
    store
        .profile_activate(
            &project,
            pin,
            json!({}),
            ProfileHookBudgets::default(),
            &types(),
            None,
            None,
            Duration::ZERO,
            |_| Ok(passing_audit()),
        )
        .unwrap();
    let application_name = format!("molds-resolve-{project}");
    let (observed_tx, observed_rx) = mpsc::channel();
    let resolving_store = || {
        let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
        let (application_name, runtime) = (application_name.clone(), runtime.clone());
        let observed_tx = observed_tx.clone();
        Store::connect(&named_url(&application_name), "writer")
            .unwrap()
            .with_profile_resolver(move |_| {
                let state: String = observer
                    .query_one(
                        "select state from pg_stat_activity where application_name = $1",
                        &[&application_name],
                    )
                    .unwrap()
                    .get(0);
                observed_tx.send(state).unwrap();
                Ok(runtime.clone())
            })
    };
    let created = resolving_store()
        .mold_create(&project, &mold_title("Resolved"), None, None, None)
        .unwrap();
    let claim = store
        .with_profile_runtime(runtime.clone())
        .lease_claim(
            &created.id.parse().unwrap(),
            None,
            lease_ttl(60),
            None,
            None,
        )
        .unwrap();
    resolving_store().lease_beat(&claim.token).unwrap();
    resolving_store().lease_release(&claim.token, None).unwrap();
    assert_eq!(
        observed_rx.try_iter().collect::<Vec<_>>(),
        ["idle", "idle", "idle"]
    );
}

#[test]
fn activation_applies_renames_from_the_active_version_before_auditing() {
    let (mut store, project) = setup();
    store.states_add(&project, None, "review", None).unwrap();
    store.types_add(&project, "epic", None).unwrap();
    let create = |store: &mut Store, mold_type: Option<&str>, state: &str| {
        rid(&store
            .mold_create(
                &project,
                &mold_title("Mold"),
                mold_type.map(type_name).as_ref(),
                Some(&state_name(state)),
                None,
            )
            .unwrap()
            .id)
    };
    let reviewed = create(&mut store, None, "review");
    let open = create(&mut store, None, "open");
    std::thread::sleep(Duration::from_millis(2));
    let big = create(&mut store, Some("epic"), "open");
    let gone = create(&mut store, None, "review");
    store.mold_delete(&gone, revision(1), None, None).unwrap();
    let vocabulary = |default: &str, extra: &str| {
        let mut states = states();
        states.push(StateDefinition {
            name: extra.to_string(),
            is_default: false,
            is_initial: false,
        });
        [default, "epic"]
            .into_iter()
            .map(|name| TypeDefinition {
                name: name.to_string(),
                is_default: name == default,
                states: if name == default {
                    states.clone()
                } else {
                    self::states()
                },
                ..types()[0].clone()
            })
            .collect::<Vec<_>>()
    };
    let pin = |version: &str| ProfilePin {
        version: version.to_string(),
        ..candidate()
    };
    store
        .profile_activate(
            &project,
            pin("1"),
            json!({}),
            ProfileHookBudgets::default(),
            &vocabulary("mold", "review"),
            None,
            None,
            Duration::ZERO,
            |_| Ok(passing_audit()),
        )
        .unwrap();

    // Version 2 renames type mold to task and its state review to check.
    let v2 = vocabulary("task", "check");
    let renames: ProfileRenames = serde_json::from_value(json!({
        "from_version": "1",
        "types": {"mold": "task"},
        "states": {"task": {"review": "check"}}
    }))
    .unwrap();
    let plan = store.profile_rename_plan(&project, &renames).unwrap();
    assert_eq!(
        plan.iter()
            .map(|rename| (
                rename.mold_type.as_str(),
                rename.state.as_deref(),
                rename.molds
            ))
            .collect::<Vec<_>>(),
        [("mold", None, 3), ("task", Some("review"), 2)]
    );
    assert!(
        !store
            .profile_state_violations(&project, &v2)
            .unwrap()
            .is_empty()
    );
    let preimage = renames.preimage(&v2);
    assert!(
        store
            .profile_state_violations(&project, &preimage)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .profile_edge_violations(&project, &preimage)
            .unwrap()
            .is_empty()
    );

    // A failing audit rolls the renames back with the activation.
    let before = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    // Renames that leave a mold on an undeclared name are refused by the core
    // checks, as the audit reports them, before any mold moves.
    let incomplete: ProfileRenames = serde_json::from_value(json!({
        "from_version": "1",
        "types": {"mold": "task"}
    }))
    .unwrap();
    assert_eq!(
        store
            .profile_state_violations(&project, &incomplete.preimage(&v2))
            .unwrap()
            .len(),
        2
    );
    assert!(matches!(
        store.profile_activate(
            &project,
            pin("2"),
            json!({}),
            ProfileHookBudgets::default(),
            &v2,
            Some(&incomplete),
            None,
            Duration::ZERO,
            |_| panic!("a candidate the core checks refuse must not run the audit"),
        ),
        Err(StoreError::ProfileAuditFailed { violations: 2 })
    ));
    let error = store
        .profile_activate(
            &project,
            pin("2"),
            json!({}),
            ProfileHookBudgets::default(),
            &v2,
            Some(&renames),
            None,
            Duration::ZERO,
            |_| {
                Ok(Some(ProfileAuditResult::new(vec![
                    molds_contract::profiles::ProfileViolation {
                        rule: "test.failure".to_string(),
                        mold: None,
                        message: "not compliant".to_string(),
                    },
                ])))
            },
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::ProfileAuditFailed { .. }));
    let (doc, meta) = store
        .mold_show(&reviewed, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(
        (meta.mold_type.as_str(), doc.state.as_str(), doc.revision),
        ("mold", "review", revision(1))
    );
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap(),
        before
    );

    let baseline = store
        .molds_list(
            &project,
            None,
            None,
            None,
            None,
            100,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    let baseline_values: Vec<serde_json::Value> = baseline
        .molds
        .iter()
        .map(|mold| serde_json::from_str(mold).unwrap())
        .collect();
    let watermark_str = baseline_values
        .iter()
        .map(|mold| mold["updated_at"].as_str().unwrap())
        .max()
        .unwrap()
        .to_string();
    let watermark = ListSinceTimestamp::parse(&watermark_str).unwrap();
    assert!(
        store
            .molds_list(
                &project,
                Some("mold"),
                None,
                Some(watermark.as_system_time()),
                None,
                100,
                false,
                &[],
                ReadSurface::PrivateTables,
            )
            .unwrap()
            .molds
            .is_empty()
    );

    std::thread::sleep(Duration::from_millis(2));
    let activated = store
        .profile_activate(
            &project,
            pin("2"),
            json!({}),
            ProfileHookBudgets::default(),
            &v2,
            Some(&renames),
            None,
            Duration::ZERO,
            |applied| {
                assert_eq!(applied, Some(&renames));
                Ok(passing_audit())
            },
        )
        .unwrap();
    assert!(activated.changed && activated.audited);
    let (doc, meta) = store
        .mold_show(&reviewed, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(
        (meta.mold_type.as_str(), doc.state.as_str(), doc.revision),
        ("task", "check", revision(2))
    );
    let (doc, meta) = store.mold_show(&open, ReadSurface::PrivateTables).unwrap();
    assert_eq!(
        (meta.mold_type.as_str(), doc.revision),
        ("task", revision(1))
    );
    let (_, big_meta) = store.mold_show(&big, ReadSurface::PrivateTables).unwrap();
    assert_eq!(big_meta.mold_type, "epic");
    assert_eq!(big_meta.updated_at, watermark_str);
    let events = store
        .events_tail(&project, 3, ReadSurface::PrivateTables)
        .unwrap();
    assert_events_match_schema(&events);
    assert_eq!(
        events
            .iter()
            .map(|event| (event.event_type.as_str(), event.mold.clone()))
            .collect::<Vec<_>>(),
        [
            ("core.profile_activated", None),
            ("core.state", Some(reviewed.to_string())),
            ("core.state", Some(gone.to_string())),
        ]
    );
    assert_eq!(events[0].payload["renames"], json!(renames));
    // Both the state-revised mold and the type-only moved mold appear in
    // `list --since` at the activation's change time.
    let since_activation: Vec<serde_json::Value> = store
        .molds_list(
            &project,
            Some("task"),
            None,
            Some(watermark.as_system_time()),
            None,
            100,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap()
        .molds
        .iter()
        .map(|mold| serde_json::from_str(mold).unwrap())
        .collect();
    assert_eq!(
        since_activation
            .iter()
            .map(|mold| (
                mold["id"].as_str().unwrap(),
                mold["revision"].as_i64().unwrap(),
                mold["updated_at"].as_str().unwrap(),
            ))
            .collect::<Vec<_>>(),
        [
            (
                reviewed.to_string().as_str(),
                2,
                events[0].created_at.as_str()
            ),
            (open.to_string().as_str(), 1, events[0].created_at.as_str()),
        ]
    );
    // Nothing is left of the old names, and a later audit of version 2
    // itself finds every mold, deleted ones included, declared.
    let types = store
        .types_read(&project, ReadSurface::PrivateTables)
        .unwrap();
    let names = |types: &[TypeDefinition]| {
        types
            .iter()
            .flat_map(|definition| {
                definition
                    .states
                    .iter()
                    .map(|state| (definition.name.clone(), state.name.clone()))
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(names(&types.types), names(&v2));
    assert!(
        store
            .profile_state_violations(&project, &v2)
            .unwrap()
            .is_empty()
    );
}
