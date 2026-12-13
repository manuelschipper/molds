use super::*;
use molds_contract::list_since_timestamp::ListSinceTimestamp;
use molds_contract::transition_mode::TransitionMode;
use std::collections::BTreeSet;

#[test]
fn states_admin_validates_input() {
    let (mut store, project) = setup();
    // allow with an unknown state: clean typed error, not a raw FK blowup.
    let err = store
        .states_allow(&project, None, "open", "nonexistent", None)
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)), "got {err:?}");
    // hostile / empty state names refused before touching the table.
    let err = store
        .states_add(&project, None, "bad\nname", None)
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)), "got {err:?}");
    let err = store.states_add(&project, None, "", None).unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)), "got {err:?}");
}

#[test]
fn states_ops_replay_under_idempotency_keys() {
    let (mut store, project) = setup();
    // Fresh add under a key, then a lost-response retry: replays the
    // original outcome.
    let added = store
        .states_add(&project, None, "review", Some(&idempotency_key("k-add")))
        .unwrap();
    assert!(added.changed);
    assert!(!added.reused);
    let replayed_add = store
        .states_add(&project, None, "review", Some(&idempotency_key("k-add")))
        .unwrap();
    assert!(replayed_add.changed);
    assert!(replayed_add.reused);
    // Same key, materially different request: loud mismatch.
    let err = store
        .states_add(&project, None, "other", Some(&idempotency_key("k-add")))
        .unwrap_err();
    assert!(matches!(err, StoreError::KeyMismatch), "got {err:?}");
    // A bare keyless retry is an unchanged no-op.
    let again = store.states_add(&project, None, "review", None).unwrap();
    assert!(!again.changed && !again.reused);

    // allow: replay executes nothing and events once.
    let allowed = store
        .states_allow(
            &project,
            None,
            "open",
            "closed",
            Some(&idempotency_key("k-allow")),
        )
        .unwrap();
    assert!(allowed.changed);
    assert!(!allowed.reused);
    let replayed_allow = store
        .states_allow(
            &project,
            None,
            "open",
            "closed",
            Some(&idempotency_key("k-allow")),
        )
        .unwrap();
    assert!(replayed_allow.changed);
    assert!(replayed_allow.reused);
    // A bare keyless re-allow is an unchanged no-op.
    let again = store
        .states_allow(&project, None, "open", "closed", None)
        .unwrap();
    assert!(!again.changed && !again.reused);
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let states_events = events
        .iter()
        .filter(|event| event.event_type == "core.states")
        .count();
    assert_eq!(
        states_events, 2,
        "one add + one allow, no replay or no-op duplicates"
    );
}

#[test]
fn complete_state_administration_preserves_invariants() {
    let (mut store, project) = setup();
    store.states_add(&project, None, "review", None).unwrap();
    store
        .states_default(&project, None, "review", None)
        .unwrap();
    let id = rid(&store
        .mold_create(&project, &mold_title("Uses new default"), None, None, None)
        .unwrap()
        .id);
    assert_eq!(
        store
            .mold_show(&id, ReadSurface::PrivateTables)
            .unwrap()
            .0
            .state,
        "review"
    );
    // Refused in turn as the default, as a mold's state, and as an end of
    // a transition rule.
    let refused = |store: &mut Store, why: &str| {
        let error = store
            .states_remove(&project, None, "review", None)
            .unwrap_err();
        assert!(
            matches!(&error, StoreError::Invalid(message) if message.contains(why)),
            "got {error:?}"
        );
    };
    refused(&mut store, "default");
    store.states_default(&project, None, "open", None).unwrap();
    refused(&mut store, "referenced");
    store
        .state_move(&id, &state_name("closed"), revision(1), false, None, None)
        .unwrap();
    store
        .states_allow(&project, None, "open", "review", None)
        .unwrap();
    refused(&mut store, "referenced");
    store
        .states_deny(&project, None, "open", "review", None)
        .unwrap();
    assert!(
        store
            .states_remove(&project, None, "review", None)
            .unwrap()
            .changed
    );
    assert!(
        !store
            .states_remove(&project, None, "review", None)
            .unwrap()
            .changed
    );

    store
        .states_allow(&project, None, "open", "closed", None)
        .unwrap();
    let denied = store
        .states_deny(
            &project,
            None,
            "open",
            "closed",
            Some(&idempotency_key("deny-rule")),
        )
        .unwrap();
    assert!(denied.changed);
    assert!(!denied.reused);
    let replay = store
        .states_deny(
            &project,
            None,
            "open",
            "closed",
            Some(&idempotency_key("deny-rule")),
        )
        .unwrap();
    assert!(replay.changed);
    assert!(replay.reused);

    // The default state is always initial; any other state may be marked.
    let err = store
        .states_initial(&project, None, "open", false, None)
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)), "got {err:?}");
    assert!(
        store
            .states_initial(&project, None, "closed", true, None)
            .unwrap()
            .changed
    );
    assert!(
        !store
            .states_initial(&project, None, "closed", true, None)
            .unwrap()
            .changed
    );
    assert!(
        store
            .states_mode(&project, None, TransitionMode::Restricted, None)
            .unwrap()
            .changed
    );
    assert!(
        !store
            .states_mode(&project, None, TransitionMode::Restricted, None)
            .unwrap()
            .changed
    );

    let states = store
        .states_read(&project, None, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(states.transition_mode, TransitionMode::Restricted);
    assert_eq!(
        states
            .states
            .iter()
            .map(|state| (state.name.as_str(), state.is_default, state.is_initial))
            .collect::<Vec<_>>(),
        vec![("closed", false, true), ("open", true, true)]
    );
    assert!(states.transitions.is_empty());

    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let default_payloads = events
        .iter()
        .filter(|event| event.event_type == "core.states" && event.payload["action"] == "default")
        .map(|event| event.payload.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        default_payloads,
        vec![
            serde_json::json!({"action": "default", "type": "mold", "state": "review"}),
            serde_json::json!({"action": "default", "type": "mold", "state": "open"}),
        ]
    );
    assert_events_match_schema(&events);
}

/// Types let one project hold kinds of molds with different lifecycles: each
/// type's states, rules, and mode are its own, and a mold keeps its type.
#[test]
fn types_scope_states_rules_and_mode_to_their_molds() {
    let (mut store, project) = setup();
    let epic = Some("epic");
    assert!(store.types_add(&project, "epic", None).unwrap().changed);
    assert!(!store.types_add(&project, "epic", None).unwrap().changed);
    // The same state name lives in both types; `review` only in `epic`,
    // whose mode is restricted with one allowed move.
    store.states_add(&project, epic, "review", None).unwrap();
    store
        .states_allow(&project, epic, "open", "review", None)
        .unwrap();
    store
        .states_mode(&project, epic, TransitionMode::Restricted, None)
        .unwrap();
    assert!(matches!(
        store.states_add(&project, Some("missing"), "x", None),
        Err(StoreError::NotFound(_))
    ));

    let task = rid(&store
        .mold_create(&project, &mold_title("Task"), None, None, None)
        .unwrap()
        .id);
    let big = rid(&store
        .mold_create(
            &project,
            &mold_title("Epic"),
            Some(&type_name("epic")),
            None,
            None,
        )
        .unwrap()
        .id);
    // A state of another type is not a state of this mold's type.
    assert!(matches!(
        store.mold_create(
            &project,
            &mold_title("No review here"),
            None,
            Some(&state_name("review")),
            None
        ),
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        store.mold_create(
            &project,
            &mold_title("Unknown"),
            Some(&type_name("missing")),
            None,
            None
        ),
        Err(StoreError::Invalid(_))
    ));
    // `mold` stays open while `epic` is restricted.
    store
        .state_move(&task, &state_name("closed"), revision(1), false, None, None)
        .unwrap();
    assert!(matches!(
        store.state_move(&big, &state_name("closed"), revision(1), false, None, None),
        Err(StoreError::TransitionDenied { .. })
    ));
    store
        .state_move(&big, &state_name("review"), revision(1), false, None, None)
        .unwrap();
    assert!(matches!(
        store.state_move(&task, &state_name("review"), revision(2), false, None, None),
        Err(StoreError::Invalid(_))
    ));
    let (_, meta) = store.mold_show(&big, ReadSurface::PrivateTables).unwrap();
    assert_eq!(meta.mold_type, "epic");
    // A document naming another type is refused; a mold's type never changes.
    let (doc, meta) = store.mold_show(&task, ReadSurface::PrivateTables).unwrap();
    let rendered = render_document(&doc, &meta).unwrap();
    let error = store
        .document_apply(
            &task,
            &rendered.replace("type: \"mold\"", "type: \"epic\""),
            None,
            None,
        )
        .unwrap_err();
    assert!(
        matches!(&error, StoreError::Invalid(message) if message.contains("type")),
        "got {error:?}"
    );

    let types = store
        .types_read(&project, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(
        types
            .types
            .iter()
            .map(|definition| (
                definition.name.as_str(),
                definition.is_default,
                definition.transition_mode,
                definition.states.len(),
            ))
            .collect::<Vec<_>>(),
        vec![
            ("epic", false, TransitionMode::Restricted, 3),
            ("mold", true, TransitionMode::Open, 2),
        ]
    );

    // The default type decides what `create` without a type is, and is
    // never removed; a type a mold has is never removed either.
    assert!(store.types_default(&project, "epic", None).unwrap().changed);
    let defaulted = rid(&store
        .mold_create(&project, &mold_title("Defaulted"), None, None, None)
        .unwrap()
        .id);
    assert_eq!(
        store
            .mold_show(&defaulted, ReadSurface::PrivateTables)
            .unwrap()
            .1
            .mold_type,
        "epic"
    );
    assert_eq!(
        store
            .states_read(&project, None, ReadSurface::PrivateTables)
            .unwrap()
            .mold_type,
        "epic"
    );
    for (mold_type, why) in [("epic", "default"), ("mold", "referenced")] {
        let error = store.types_remove(&project, mold_type, None).unwrap_err();
        assert!(
            matches!(&error, StoreError::Invalid(message) if message.contains(why)),
            "got {error:?}"
        );
    }
    assert!(matches!(
        store.types_default(&project, "missing", None),
        Err(StoreError::NotFound(_))
    ));
    store.types_add(&project, "spare", None).unwrap();
    store
        .states_allow(&project, Some("spare"), "open", "closed", None)
        .unwrap();
    assert!(store.types_remove(&project, "spare", None).unwrap().changed);
    assert!(!store.types_remove(&project, "spare", None).unwrap().changed);
    // A deleted mold keeps its type and last state, so both stay referenced,
    // and the refusal names the deleted mold as the reason.
    store.types_add(&project, "slip", None).unwrap();
    store
        .states_add(&project, Some("slip"), "wip", None)
        .unwrap();
    let slipped = rid(&store
        .mold_create(
            &project,
            &mold_title("Mistake"),
            Some(&type_name("slip")),
            Some(&state_name("wip")),
            None,
        )
        .unwrap()
        .id);
    store
        .mold_delete(&slipped, revision(1), None, None)
        .unwrap();
    for error in [
        store
            .states_remove(&project, Some("slip"), "wip", None)
            .unwrap_err(),
        store.types_remove(&project, "slip", None).unwrap_err(),
    ] {
        assert!(
            matches!(&error, StoreError::Invalid(message) if message.contains("deleted molds")),
            "got {error:?}"
        );
    }

    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let create = events
        .iter()
        .find(|event| {
            event.event_type == "core.create" && event.mold.as_deref() == Some(&big.to_string())
        })
        .unwrap();
    assert_eq!(create.payload["type"], "epic");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "core.types")
            .map(|event| event.payload.clone())
            .collect::<Vec<_>>(),
        vec![
            serde_json::json!({"action": "add", "type": "epic"}),
            serde_json::json!({"action": "default", "type": "epic"}),
            serde_json::json!({"action": "add", "type": "spare"}),
            serde_json::json!({"action": "remove", "type": "spare"}),
            serde_json::json!({"action": "add", "type": "slip"}),
        ]
    );
    assert_events_match_schema(&events);
}

#[test]
fn renames_move_vocabulary_markers_rules_and_molds() {
    let (mut store, project) = setup();
    let epic = Some("epic");
    store.types_add(&project, "epic", None).unwrap();
    store
        .types_edges_allow(&project, "mold", "part-of", "epic", None)
        .unwrap();
    store
        .types_edges_allow(&project, "epic", "part-of", "epic", None)
        .unwrap();
    store.states_add(&project, None, "review", None).unwrap();
    store
        .states_allow(&project, None, "open", "review", None)
        .unwrap();
    store
        .states_allow(&project, None, "review", "review", None)
        .unwrap();
    store
        .states_default(&project, None, "review", None)
        .unwrap();
    let big = rid(&store
        .mold_create(
            &project,
            &mold_title("Epic"),
            Some(&type_name("epic")),
            None,
            None,
        )
        .unwrap()
        .id);
    let open = rid(&store
        .mold_create(
            &project,
            &mold_title("Open"),
            None,
            Some(&state_name("open")),
            None,
        )
        .unwrap()
        .id);
    let reviewed = rid(&store
        .mold_create(&project, &mold_title("Reviewed"), None, None, None)
        .unwrap()
        .id);
    store
        .edge_add(&reviewed, &edge_type("part-of"), &big, None, None, None)
        .unwrap();
    let gone = rid(&store
        .mold_create(&project, &mold_title("Gone"), None, None, None)
        .unwrap()
        .id);
    store.mold_delete(&gone, revision(1), None, None).unwrap();

    // A state rename gives every mold in it, deleted ones included, one
    // revision and a core.state event after the core.states event.
    let renamed = store
        .states_rename(
            &project,
            None,
            "review",
            "check",
            Some(&idempotency_key("rename")),
        )
        .unwrap();
    assert_eq!((renamed.changed, renamed.molds), (true, 2));
    let (doc, meta) = store
        .mold_show(&reviewed, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!((doc.state.as_str(), doc.revision), ("check", revision(3)));
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let stored_hash: String = client
        .query_one(
            "select content_hash from api_v1.molds where id = $1",
            &[&reviewed.to_string()],
        )
        .unwrap()
        .get(0);
    let out_edges = meta
        .edges
        .iter()
        .map(|edge| (edge.edge_type.as_str(), edge.other.as_str()));
    assert_eq!(
        stored_hash,
        molds_contract::doc::content_hash(&doc, out_edges).to_string()
    );
    let (open_doc, _) = store.mold_show(&open, ReadSurface::PrivateTables).unwrap();
    assert_eq!(open_doc.revision, revision(1));
    // The deleted mold stays deleted, its history ending in a new tombstone.
    assert!(matches!(
        store.mold_show(&gone, ReadSurface::ApiV1),
        Err(StoreError::NotFound(message)) if message.contains("deleted at revision 3")
    ));
    let history = store.mold_revisions(&gone, ReadSurface::ApiV1).unwrap();
    assert_eq!(
        history
            .iter()
            .map(|revision| revision.deleted)
            .collect::<Vec<_>>(),
        [false, true, true]
    );
    let events = store
        .events_tail(&project, 3, ReadSurface::PrivateTables)
        .unwrap();
    assert_events_match_schema(&events);
    assert_eq!(
        events
            .iter()
            .map(|event| (event.event_type.as_str(), event.mold.as_deref()))
            .collect::<Vec<_>>(),
        [
            ("core.states", None),
            ("core.state", Some(reviewed.to_string().as_str())),
            ("core.state", Some(gone.to_string().as_str())),
        ]
    );
    assert_eq!(
        events[1].payload,
        serde_json::json!({
            "mold": reviewed.to_string(), "from": "review", "to": "check", "revision": 3
        })
    );
    let states = store
        .states_read(&project, None, ReadSurface::PrivateTables)
        .unwrap();
    let check = states
        .states
        .iter()
        .find(|state| state.name == "check")
        .unwrap();
    assert!(check.is_default && check.is_initial);
    assert!(!states.states.iter().any(|state| state.name == "review"));
    assert_eq!(
        states
            .transitions
            .iter()
            .map(|rule| (rule.from.as_str(), rule.to.as_str()))
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([("check", "check"), ("open", "check")])
    );
    // A replay, a repeat, a taken name, and a missing name.
    assert!(
        store
            .states_rename(
                &project,
                None,
                "review",
                "check",
                Some(&idempotency_key("rename"))
            )
            .unwrap()
            .reused
    );
    let repeated = store
        .states_rename(&project, None, "review", "check", None)
        .unwrap();
    assert_eq!((repeated.changed, repeated.molds), (false, 0));
    assert!(matches!(
        store.states_rename(&project, None, "check", "open", None),
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        store.states_rename(&project, epic, "review", "done", None),
        Err(StoreError::NotFound(_))
    ));

    // A type rename moves its vocabulary, the rules that target it, its
    // default marker, and its molds, without a revision or a state event.
    let before = store
        .events_tail(&project, 1, ReadSurface::PrivateTables)
        .unwrap()[0]
        .seq;
    let renamed = store
        .types_rename(&project, "epic", "initiative", None)
        .unwrap();
    assert_eq!((renamed.changed, renamed.molds), (true, 1));
    let renamed_default = store.types_rename(&project, "mold", "task", None).unwrap();
    assert_eq!(renamed_default.molds, 3);
    let (doc, meta) = store.mold_show(&big, ReadSurface::PrivateTables).unwrap();
    assert_eq!(
        (meta.mold_type.as_str(), doc.revision),
        ("initiative", revision(1))
    );
    let (_, meta) = store.mold_show(&reviewed, ReadSurface::ApiV1).unwrap();
    assert_eq!(meta.mold_type, "task");
    let types = store
        .types_read(&project, ReadSurface::PrivateTables)
        .unwrap();
    let summary = types
        .types
        .iter()
        .map(|definition| {
            (
                definition.name.as_str(),
                definition.is_default,
                definition
                    .edge_rules
                    .iter()
                    .map(|rule| rule.target_type.as_str())
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [
            ("initiative", false, vec!["initiative"]),
            ("task", true, vec!["initiative"]),
        ]
    );
    let task = store
        .states_read(&project, Some("task"), ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(task.transitions.len(), 2);
    assert!(
        task.states
            .iter()
            .any(|state| state.name == "check" && state.is_default)
    );
    let events = store
        .events_tail(&project, 10, ReadSurface::PrivateTables)
        .unwrap()
        .into_iter()
        .filter(|event| event.seq > before)
        .collect::<Vec<_>>();
    assert_events_match_schema(&events);
    assert_eq!(
        events
            .iter()
            .map(|event| event.payload.clone())
            .collect::<Vec<_>>(),
        [
            serde_json::json!({"action": "rename", "type": "epic", "to": "initiative"}),
            serde_json::json!({"action": "rename", "type": "mold", "to": "task"}),
        ]
    );
    // The new name works as the type of a new mold; the old one is gone.
    store
        .mold_create(
            &project,
            &mold_title("New"),
            Some(&type_name("initiative")),
            None,
            None,
        )
        .unwrap();
    assert!(matches!(
        store.mold_create(
            &project,
            &mold_title("Old"),
            Some(&type_name("epic")),
            None,
            None
        ),
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        store.types_rename(&project, "initiative", "task", None),
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        store.types_rename(&project, "epic", "other", None),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn list_since_watermark_sees_molds_moved_by_type_and_state_renames() {
    let (mut store, project) = setup();
    store.types_add(&project, "epic", None).unwrap();

    let moved = rid(&store
        .mold_create(&project, &mold_title("Moved"), None, None, None)
        .unwrap()
        .id);
    std::thread::sleep(Duration::from_millis(2));
    let other = rid(&store
        .mold_create(
            &project,
            &mold_title("Other"),
            Some(&type_name("epic")),
            None,
            None,
        )
        .unwrap()
        .id);

    let parse_page = |page: &molds_store::RawListPage| -> Vec<serde_json::Value> {
        page.molds
            .iter()
            .map(|mold| serde_json::from_str(mold).unwrap())
            .collect()
    };

    // Baseline scan: the page's greatest `updated_at` is `other`'s, strictly
    // after `moved`'s, so polling from that watermark skips `moved`.
    let baseline = parse_page(
        &store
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
            .unwrap(),
    );
    let moved_initial_updated_at = baseline[0]["updated_at"].as_str().unwrap().to_string();
    let watermark_str = baseline
        .iter()
        .map(|mold| mold["updated_at"].as_str().unwrap())
        .max()
        .unwrap()
        .to_string();
    assert!(
        watermark_str > moved_initial_updated_at,
        "expected watermark {watermark_str} > {moved_initial_updated_at}"
    );
    let watermark = ListSinceTimestamp::parse(&watermark_str).unwrap();
    let before_rename = store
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
        .unwrap();
    assert!(before_rename.molds.is_empty());

    // A type rename moves `moved` without creating a revision, yet advances
    // `updated_at` to the write's change time so `list --since` sees it.
    std::thread::sleep(Duration::from_millis(2));
    let renamed = store.types_rename(&project, "mold", "task", None).unwrap();
    assert_eq!((renamed.changed, renamed.molds), (true, 1));
    let type_event = store
        .events_tail(&project, 1, ReadSurface::PrivateTables)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(type_event.event_type, "core.types");

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let after_type_rename = parse_page(
            &store
                .molds_list(
                    &project,
                    Some("task"),
                    None,
                    Some(watermark.as_system_time()),
                    None,
                    100,
                    false,
                    &[],
                    surface,
                )
                .unwrap(),
        );
        assert_eq!(after_type_rename.len(), 1, "{surface:?}");
        assert_eq!(after_type_rename[0]["id"], moved.to_string());
        assert_eq!(after_type_rename[0]["type"], "task");
        assert_eq!(after_type_rename[0]["revision"], 1);
        assert_eq!(after_type_rename[0]["updated_at"], type_event.created_at);
    }
    assert_eq!(
        store
            .mold_revisions(&moved, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        1
    );
    let (_, other_meta) = store.mold_show(&other, ReadSurface::PrivateTables).unwrap();
    assert_eq!(other_meta.updated_at, watermark_str);

    // Advance the watermark with a newer mold, then verify `states rename`
    // also advances `updated_at` (and increments the revision) past it.
    std::thread::sleep(Duration::from_millis(2));
    let later = rid(&store
        .mold_create(
            &project,
            &mold_title("Later"),
            Some(&type_name("epic")),
            None,
            None,
        )
        .unwrap()
        .id);
    let (_, later_meta) = store.mold_show(&later, ReadSurface::PrivateTables).unwrap();
    let watermark2 = ListSinceTimestamp::parse(&later_meta.updated_at).unwrap();
    assert!(
        store
            .molds_list(
                &project,
                Some("task"),
                None,
                Some(watermark2.as_system_time()),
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
    let state_renamed = store
        .states_rename(&project, Some("task"), "open", "active", None)
        .unwrap();
    assert_eq!((state_renamed.changed, state_renamed.molds), (true, 1));
    let state_events = store
        .events_tail(&project, 2, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(state_events[0].event_type, "core.states");
    let after_state_rename = parse_page(
        &store
            .molds_list(
                &project,
                Some("task"),
                None,
                Some(watermark2.as_system_time()),
                None,
                100,
                false,
                &[],
                ReadSurface::PrivateTables,
            )
            .unwrap(),
    );
    assert_eq!(after_state_rename.len(), 1);
    assert_eq!(after_state_rename[0]["id"], moved.to_string());
    assert_eq!(after_state_rename[0]["state"], "active");
    assert_eq!(after_state_rename[0]["revision"], 2);
    assert_eq!(
        after_state_rename[0]["updated_at"],
        state_events[0].created_at
    );
    let (_, other_meta_after) = store.mold_show(&other, ReadSurface::PrivateTables).unwrap();
    assert_eq!(other_meta_after.updated_at, watermark_str);
}
