use super::*;

fn batch_operation_error(error: &StoreError) -> (usize, &str, &StoreError) {
    let StoreError::BatchOperation {
        index,
        operation,
        source,
    } = error
    else {
        panic!("expected a batch operation error, got {error:?}");
    };
    (*index, operation, source)
}

#[test]
fn batch_resolves_aliases_and_persists_once_per_mold() {
    let (mut store, project) = setup();
    let parent = store
        .mold_create(&project, &mold_title("Parent"), None, None, None)
        .unwrap()
        .id;
    let operations = vec![
        BatchOperation::Create {
            title: mold_title("Child"),
            mold_type: None,
            state: None,
            alias: Some(batch_alias("child")),
        },
        BatchOperation::SectionSet {
            id: mold_ref("$child"),
            section: section_name("Problem"),
            content: "Found during work".to_string(),
            base_revision: None,
        },
        BatchOperation::FieldSet {
            id: mold_ref("$child"),
            key: field_key("priority"),
            value: serde_json::json!("high"),
            base_revision: None,
        },
        BatchOperation::State {
            id: mold_ref("$child"),
            state: state_name("closed"),
            base_revision: None,
        },
        BatchOperation::TitleSet {
            id: mold_ref(&parent),
            title: mold_title("Retitled parent"),
            base_revision: Some(revision(1)),
        },
        BatchOperation::EdgeAdd {
            from: mold_ref("$child"),
            edge_type: edge_type("discovered-from"),
            to: mold_ref(&parent),
            base_revision: None,
        },
        BatchOperation::Emit {
            event_type: ExtensionEventType::parse("ext.runner.completed").unwrap(),
            payload: serde_json::json!({ "ok": true }),
        },
    ];
    let result = store
        .batch_write(
            &project,
            operations.clone(),
            false,
            Some(&idempotency_key("batch-one")),
            None,
        )
        .unwrap();
    assert_matches_contract_schema("batch_result", &serde_json::to_value(&result).unwrap());
    let child = result.aliases["child"].clone();
    assert_eq!(result.writes[&child].revision, revision(1));
    assert!(result.writes[&child].changed);
    assert_eq!(result.writes[&parent].revision, revision(2));
    assert!(result.writes[&parent].changed);

    let (child_doc, child_meta) = store
        .mold_show(&rid(&child), ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(
        child_doc.revision,
        revision(1),
        "create + mutations persist once"
    );
    assert_eq!(child_doc.state, "closed");
    assert_eq!(child_doc.fields["priority"], "high");
    assert_eq!(child_doc.sections[0].content, "Found during work");
    assert_eq!(child_meta.edges[0].edge_type, "discovered-from");
    assert_eq!(
        store
            .mold_show(&rid(&parent), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .title,
        "Retitled parent"
    );

    let before_replay = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_events_match_schema(&before_replay);
    let replay = store
        .batch_write(
            &project,
            operations,
            false,
            Some(&idempotency_key("batch-one")),
            None,
        )
        .unwrap();
    assert!(replay.reused);
    assert_eq!(replay.aliases, result.aliases);
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_replay.len()
    );
    let types: Vec<&str> = before_replay
        .iter()
        .skip(2) // project.registered + the standalone parent create
        .map(|event| event.event_type.as_str())
        .collect();
    assert_eq!(
        types,
        vec![
            "core.create",
            "core.section_set",
            "core.field_set",
            "core.state",
            "core.title_set",
            "core.edge_add",
            "ext.runner.completed",
        ]
    );
}

/// A batch reserves its mold and event sequences as ranges and writes its
/// rows together, so what one operation is given must still be what a write
/// of that operation alone would have been given.
#[test]
fn batch_numbers_molds_and_events_in_operation_order_without_gaps() {
    let (mut store, project) = setup();
    let from = store
        .mold_create(&project, &mold_title("From"), None, None, None)
        .unwrap()
        .id;
    let to = store
        .mold_create(&project, &mold_title("To"), None, None, None)
        .unwrap()
        .id;
    store
        .edge_add(
            &rid(&from),
            &edge_type("blocks"),
            &rid(&to),
            None,
            None,
            None,
        )
        .unwrap();
    let before = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();

    let emit = |name: &str| BatchOperation::Emit {
        event_type: ExtensionEventType::parse(name).unwrap(),
        payload: serde_json::json!({}),
    };
    let create = |alias: &str| BatchOperation::Create {
        title: mold_title(alias),
        mold_type: None,
        state: None,
        alias: Some(batch_alias(alias)),
    };
    let edge = |add: bool, from: &str, edge: &str, to: &str| {
        let (from, edge_type, to) = (mold_ref(from), edge_type(edge), mold_ref(to));
        if add {
            BatchOperation::EdgeAdd {
                from,
                edge_type,
                to,
                base_revision: None,
            }
        } else {
            BatchOperation::EdgeRemove {
                from,
                edge_type,
                to,
                base_revision: None,
            }
        }
    };
    let result = store
        .batch_write(
            &project,
            vec![
                // Already stored: a result with no event, so operations and
                // events are not numbered alike.
                edge(true, &from, "blocks", &to),
                emit("ext.test.first"),
                create("one"),
                create("two"),
                emit("ext.test.second"),
                // A stored edge removed and added again is a net no-op on its
                // `from` mold: no revision and no events. A new mold's edge
                // added and removed again is an event per change, since the
                // mold changes anyway.
                edge(false, &from, "blocks", &to),
                edge(true, &from, "blocks", &to),
                edge(true, "$one", "follows", "$two"),
                edge(false, "$one", "follows", "$two"),
                emit("ext.test.third"),
            ],
            false,
            None,
            None,
        )
        .unwrap();

    let last_before = rid(&to).seq();
    assert_eq!(rid(&result.aliases["one"]).seq(), last_before + 1);
    assert_eq!(rid(&result.aliases["two"]).seq(), last_before + 2);

    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let written = &events[before..];
    let types: Vec<&str> = written
        .iter()
        .map(|event| event.event_type.as_str())
        .collect();
    assert_eq!(
        types,
        [
            "ext.test.first",
            "core.create",
            "core.create",
            "ext.test.second",
            "core.edge_add",
            "core.edge_remove",
            "ext.test.third",
        ]
    );
    assert!(!result.writes[&from].changed);
    for (position, event) in written.iter().enumerate() {
        assert_eq!(event.seq, (before + position) as i64 + 1);
    }
    // Each emit reports the sequence of its own event.
    for (operation, position) in [(1, 0), (4, 3), (9, 6)] {
        assert_eq!(
            result.results[operation]["seq"], written[position].seq,
            "emit at operation {operation}"
        );
    }

    let edges = |store: &mut Store, id: &str| {
        store
            .mold_show(&rid(id), ReadSurface::PrivateTables)
            .unwrap()
            .1
            .edges
    };
    assert_eq!(edges(&mut store, &from).len(), 1);
    assert!(edges(&mut store, &result.aliases["one"]).is_empty());

    // The ranges were exactly as long as the batch: the next write continues
    // both sequences.
    let next = store
        .mold_create(&project, &mold_title("Next"), None, None, None)
        .unwrap()
        .id;
    assert_eq!(rid(&next).seq(), last_before + 3);
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(
        events.last().unwrap().seq,
        (before + written.len()) as i64 + 1
    );
}

#[test]
fn batch_is_atomic_and_cas_uses_the_pre_batch_revision() {
    let (mut store, project) = setup();
    let id = store
        .mold_create(&project, &mold_title("Before"), None, None, None)
        .unwrap()
        .id;
    let result = store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&id),
                    title: mold_title("Middle"),
                    base_revision: Some(revision(1)),
                },
                BatchOperation::TitleSet {
                    id: mold_ref(&id),
                    title: mold_title("After"),
                    base_revision: Some(revision(1)),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(result.writes[&id].revision, revision(2));
    assert!(result.writes[&id].changed);
    let doc = store
        .mold_show(&rid(&id), ReadSurface::PrivateTables)
        .unwrap()
        .0;
    assert_eq!(doc.title, "After");
    assert_eq!(doc.revision, revision(2));

    let before = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();
    let err = store
        .batch_write(
            &project,
            vec![
                BatchOperation::Create {
                    title: mold_title("Must roll back"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("new")),
                },
                BatchOperation::EdgeAdd {
                    from: mold_ref("$new"),
                    edge_type: edge_type("parent"),
                    to: mold_ref("$missing"),
                    base_revision: None,
                },
            ],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source) = batch_operation_error(&err);
    assert_eq!((index, operation), (1, "edge_add"));
    assert!(matches!(source, StoreError::Invalid(_)));
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before
    );
}

#[test]
fn batch_reports_no_op_writes_without_revisions_or_events() {
    let (mut store, project) = setup();
    let id = store
        .mold_create(&project, &mold_title("Same"), None, None, None)
        .unwrap()
        .id;
    let mold_id = rid(&id);
    store
        .section_set(
            &mold_id,
            &section_name("notes"),
            "steady",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .fields_set(
            &mold_id,
            BTreeMap::from([(field_key("priority"), serde_json::json!(1))]),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    let before_events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();
    let before_revisions = store
        .mold_revisions(&mold_id, ReadSurface::PrivateTables)
        .unwrap()
        .len();
    let operations = vec![
        BatchOperation::TitleSet {
            id: mold_ref(&id),
            title: mold_title("Same"),
            base_revision: Some(revision(3)),
        },
        BatchOperation::State {
            id: mold_ref(&id),
            state: state_name("open"),
            base_revision: Some(revision(3)),
        },
        BatchOperation::SectionSet {
            id: mold_ref(&id),
            section: section_name("notes"),
            content: "steady".to_string(),
            base_revision: Some(revision(3)),
        },
        BatchOperation::FieldSet {
            id: mold_ref(&id),
            key: field_key("priority"),
            value: serde_json::json!(1),
            base_revision: Some(revision(3)),
        },
    ];

    let result = store
        .batch_write(
            &project,
            operations.clone(),
            false,
            Some(&idempotency_key("no-op-batch")),
            None,
        )
        .unwrap();
    assert_eq!(result.writes[&id].revision, revision(3));
    assert!(!result.writes[&id].changed);
    assert!(result.results.iter().all(|operation| {
        operation["id"] == id && operation["revision"] == 3 && operation["changed"] == false
    }));
    assert_eq!(
        store
            .mold_revisions(&mold_id, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_revisions
    );
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_events
    );

    let replay = store
        .batch_write(
            &project,
            operations,
            false,
            Some(&idempotency_key("no-op-batch")),
            None,
        )
        .unwrap();
    assert!(replay.reused);
    assert_eq!(replay.writes, result.writes);
    assert_eq!(replay.results, result.results);

    let emitted = store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&id),
                    title: mold_title("Same"),
                    base_revision: Some(revision(3)),
                },
                BatchOperation::Emit {
                    event_type: ExtensionEventType::parse("ext.test.after_no_op").unwrap(),
                    payload: serde_json::json!({"ok": true}),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(emitted.results[0]["changed"], false);
    assert!(emitted.results[1]["seq"].as_i64().is_some());
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_events + 1
    );

    let canceled = store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&id),
                    title: mold_title("Temporary"),
                    base_revision: Some(revision(3)),
                },
                BatchOperation::TitleSet {
                    id: mold_ref(&id),
                    title: mold_title("Same"),
                    base_revision: Some(revision(3)),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(canceled.writes[&id].revision, revision(3));
    assert!(!canceled.writes[&id].changed);
    assert!(
        canceled
            .results
            .iter()
            .all(|operation| { operation["revision"] == 3 && operation["changed"] == true })
    );
    assert_eq!(
        store
            .mold_revisions(&mold_id, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_revisions
    );
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_events + 1
    );

    let stale = store
        .batch_write(
            &project,
            vec![BatchOperation::TitleSet {
                id: mold_ref(&id),
                title: mold_title("Same"),
                base_revision: Some(revision(2)),
            }],
            false,
            None,
            None,
        )
        .unwrap_err();
    // Batch conflicts carry the same enriched detail as single-mold writes.
    let (index, operation, source) = batch_operation_error(&stale);
    assert_eq!((index, operation), (0, "title_set"));
    let StoreError::CasConflict {
        base: 2,
        current: 3,
        changed: Some(changed),
        target_changed: false,
    } = source
    else {
        panic!("expected an enriched conflict, got {stale:?}");
    };
    assert!(!changed.title);
    assert!(!changed.state);
    assert_eq!(changed.fields, ["priority"]);
    assert!(changed.sections.is_empty());

    // A retry resends the whole batch, so a later operation on the changed
    // field makes the conflict a collision even though the operation that
    // met the stale base is disjoint; a rebase does not apply it.
    let collision = store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&id),
                    title: mold_title("Same"),
                    base_revision: Some(revision(2)),
                },
                BatchOperation::FieldSet {
                    id: mold_ref(&id),
                    key: field_key("priority"),
                    value: serde_json::json!("low"),
                    base_revision: Some(revision(2)),
                },
            ],
            true,
            None,
            None,
        )
        .unwrap_err();
    let (index, _, source) = batch_operation_error(&collision);
    assert_eq!(index, 0);
    assert!(matches!(
        source,
        StoreError::CasConflict {
            target_changed: true,
            ..
        }
    ));

    // The disjoint batch rebased applies at the current revision.
    let rebased = store
        .batch_write(
            &project,
            vec![BatchOperation::TitleSet {
                id: mold_ref(&id),
                title: mold_title("Rebased"),
                base_revision: Some(revision(2)),
            }],
            true,
            None,
            None,
        )
        .unwrap();
    assert_eq!(rebased.writes[&id].revision, revision(4));
    let (document, _) = store
        .mold_show(&mold_id, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(document.title, "Rebased");
    assert_eq!(document.fields["priority"], 1);
}

#[test]
fn lease_asserted_batch_targets_one_existing_mold_plus_emits() {
    let (mut store, project) = setup();
    let leased = store
        .mold_create(&project, &mold_title("Leased"), None, None, None)
        .unwrap()
        .id;
    let other = store
        .mold_create(&project, &mold_title("Other"), None, None, None)
        .unwrap()
        .id;
    let claim = store
        .lease_claim(
            &rid(&leased),
            Some("runner.build"),
            lease_ttl(60),
            None,
            None,
        )
        .unwrap();

    store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&leased),
                    title: mold_title("Allowed"),
                    base_revision: Some(revision(1)),
                },
                BatchOperation::Emit {
                    event_type: ExtensionEventType::parse("ext.runner.completed").unwrap(),
                    payload: serde_json::json!({"ok": true}),
                },
            ],
            false,
            None,
            Some(&claim.token),
        )
        .unwrap();

    let wrong_mold = store
        .batch_write(
            &project,
            vec![BatchOperation::TitleSet {
                id: mold_ref(&other),
                title: mold_title("Wrong lease"),
                base_revision: Some(revision(1)),
            }],
            false,
            None,
            Some(&claim.token),
        )
        .unwrap_err();
    assert!(matches!(wrong_mold, StoreError::LeaseStale));

    let two_molds = store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&leased),
                    title: mold_title("Must roll back"),
                    base_revision: Some(revision(2)),
                },
                BatchOperation::TitleSet {
                    id: mold_ref(&other),
                    title: mold_title("Must roll back"),
                    base_revision: Some(revision(1)),
                },
            ],
            false,
            None,
            Some(&claim.token),
        )
        .unwrap_err();
    assert!(
        matches!(two_molds, StoreError::Invalid(message) if message.contains("exactly one existing mold"))
    );

    // An edge changes no document, but it does touch both of its molds.
    let edge_to_another = store
        .batch_write(
            &project,
            vec![
                BatchOperation::TitleSet {
                    id: mold_ref(&leased),
                    title: mold_title("Must roll back"),
                    base_revision: Some(revision(2)),
                },
                BatchOperation::EdgeAdd {
                    from: mold_ref(&leased),
                    edge_type: edge_type("blocks"),
                    to: mold_ref(&other),
                    base_revision: None,
                },
            ],
            false,
            None,
            Some(&claim.token),
        )
        .unwrap_err();
    assert!(
        matches!(edge_to_another, StoreError::Invalid(message) if message.contains("exactly one existing mold"))
    );

    let emit_only = store
        .batch_write(
            &project,
            vec![BatchOperation::Emit {
                event_type: ExtensionEventType::parse("ext.runner.completed").unwrap(),
                payload: serde_json::json!({"ok": true}),
            }],
            false,
            None,
            Some(&claim.token),
        )
        .unwrap_err();
    assert!(
        matches!(emit_only, StoreError::Invalid(message) if message.contains("exactly one existing mold"))
    );

    assert_eq!(
        store
            .mold_show(&rid(&leased), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .title,
        "Allowed"
    );
    assert_eq!(
        store
            .mold_show(&rid(&other), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .title,
        "Other"
    );
}

#[test]
fn batch_rejects_duplicate_aliases_and_cas_assertions() {
    let (mut store, project) = setup();
    let id = store
        .mold_create(&project, &mold_title("Existing"), None, None, None)
        .unwrap()
        .id;

    let duplicate = store
        .batch_write(
            &project,
            vec![
                BatchOperation::Create {
                    title: mold_title("First"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("same")),
                },
                BatchOperation::Create {
                    title: mold_title("Second"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("same")),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source) = batch_operation_error(&duplicate);
    assert_eq!((index, operation), (1, "create"));
    assert!(
        matches!(source, StoreError::Invalid(message) if message.contains("duplicate batch alias"))
    );

    let stale = store
        .batch_write(
            &project,
            vec![BatchOperation::TitleSet {
                id: mold_ref(&id),
                title: mold_title("Stale"),
                base_revision: Some(revision(2)),
            }],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source) = batch_operation_error(&stale);
    assert_eq!((index, operation), (0, "title_set"));
    assert!(matches!(
        source,
        StoreError::CasConflict {
            base: 2,
            current: 1,
            changed: None,
            target_changed: false
        }
    ));

    let created_with_cas = store
        .batch_write(
            &project,
            vec![
                BatchOperation::Create {
                    title: mold_title("Created"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("created")),
                },
                BatchOperation::TitleSet {
                    id: mold_ref("$created"),
                    title: mold_title("Changed"),
                    base_revision: Some(revision(1)),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source) = batch_operation_error(&created_with_cas);
    assert_eq!((index, operation), (1, "title_set"));
    assert!(
        matches!(source, StoreError::Invalid(message) if message.contains("batch-created molds"))
    );

    // A target in another project shares its sequence number with a mold
    // here, so only the project comparison keeps the write off `id`.
    let (_, other_project) = setup();
    let foreign = store
        .mold_create(&other_project, &mold_title("Foreign"), None, None, None)
        .unwrap()
        .id;
    assert_eq!(rid(&foreign).seq(), rid(&id).seq());
    let cross_project = store
        .batch_write(
            &project,
            vec![BatchOperation::TitleSet {
                id: mold_ref(&foreign),
                title: mold_title("Hijacked"),
                base_revision: Some(revision(1)),
            }],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source) = batch_operation_error(&cross_project);
    assert_eq!((index, operation), (0, "title_set"));
    assert!(matches!(source, StoreError::Invalid(_)), "got {source:?}");
    for (mold, title) in [(&id, "Existing"), (&foreign, "Foreign")] {
        let (document, _) = store
            .mold_show(&rid(mold), ReadSurface::PrivateTables)
            .unwrap();
        assert_eq!(
            (document.title.as_str(), document.revision),
            (title, revision(1))
        );
    }
}

#[test]
fn batch_requires_a_base_revision_for_pre_existing_document_operations() {
    let (mut store, project) = setup();
    let id = store
        .mold_create(&project, &mold_title("Guarded"), None, None, None)
        .unwrap()
        .id;
    let before_events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();

    // Every guarded operation kind is refused without the guard, and the
    // refusal names both the operation and the mold so a caller can fix it.
    let unguarded = [
        BatchOperation::State {
            id: mold_ref(&id),
            state: state_name("closed"),
            base_revision: None,
        },
        BatchOperation::SectionSet {
            id: mold_ref(&id),
            section: section_name("notes"),
            content: "text".to_string(),
            base_revision: None,
        },
        BatchOperation::SectionRemove {
            id: mold_ref(&id),
            section: section_name("notes"),
            base_revision: None,
        },
        BatchOperation::FieldSet {
            id: mold_ref(&id),
            key: field_key("priority"),
            value: serde_json::json!(1),
            base_revision: None,
        },
        BatchOperation::FieldUnset {
            id: mold_ref(&id),
            key: field_key("priority"),
            base_revision: None,
        },
        BatchOperation::TitleSet {
            id: mold_ref(&id),
            title: mold_title("Renamed"),
            base_revision: None,
        },
    ];
    for (operation, name) in unguarded.into_iter().zip([
        "state",
        "section_set",
        "section_remove",
        "field_set",
        "field_unset",
        "title_set",
    ]) {
        let error = store
            .batch_write(&project, vec![operation], false, None, None)
            .unwrap_err();
        let (index, operation, source) = batch_operation_error(&error);
        assert_eq!((index, operation), (0, name));
        let StoreError::Invalid(message) = source else {
            panic!("expected an invalid batch for {name}, got {error:?}");
        };
        assert!(message.contains(name), "{message}");
        assert!(message.contains(&id), "{message}");
        assert!(message.contains("base_revision"), "{message}");
    }

    // A guarded operation later in the array still rolls the whole batch back.
    let mixed = store
        .batch_write(
            &project,
            vec![
                BatchOperation::Create {
                    title: mold_title("Must roll back"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("new")),
                },
                BatchOperation::TitleSet {
                    id: mold_ref(&id),
                    title: mold_title("Renamed"),
                    base_revision: None,
                },
            ],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source) = batch_operation_error(&mixed);
    assert_eq!((index, operation), (1, "title_set"));
    assert!(matches!(source, StoreError::Invalid(_)));
    assert_eq!(
        store
            .mold_show(&rid(&id), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .title,
        "Guarded"
    );
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before_events
    );

    // section_append mirrors the CLI's lock-free append path and stays exempt.
    store
        .batch_write(
            &project,
            vec![BatchOperation::SectionAppend {
                id: mold_ref(&id),
                section: section_name("notes"),
                content: "appended".to_string(),
                base_revision: None,
            }],
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        store
            .mold_show(&rid(&id), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .sections[0]
            .content,
        "appended"
    );

    // Molds created in this batch are exempt through their alias and through
    // the literal id the batch assigns them.
    store
        .batch_write(
            &project,
            vec![
                BatchOperation::Create {
                    title: mold_title("Fresh"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("fresh")),
                },
                BatchOperation::FieldSet {
                    id: mold_ref("$fresh"),
                    key: field_key("priority"),
                    value: serde_json::json!(1),
                    base_revision: None,
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();
}

#[test]
fn batch_emit_shares_the_events_emit_payload_bound() {
    let (mut store, project) = setup();
    let emit = |bytes| {
        vec![BatchOperation::Emit {
            event_type: ExtensionEventType::parse("ext.test.large").unwrap(),
            payload: serde_json::Value::String("x".repeat(bytes)),
        }]
    };
    // Hooks never see extension events, so the hook-visible limit does not
    // apply; the bound is the one `events emit` enforces.
    store
        .batch_write(
            &project,
            emit(molds_contract::hooks::HOOK_PAYLOAD_MAX_BYTES),
            false,
            None,
            None,
        )
        .unwrap();
    let error = store
        .batch_write(
            &project,
            emit(molds_contract::events::EXTENSION_EVENT_PAYLOAD_MAX_BYTES),
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source) = batch_operation_error(&error);
    assert_eq!((index, operation), (0, "emit"));
    assert!(matches!(source, StoreError::Invalid(_)));
}

#[test]
fn batch_dispatches_remove_operations_and_persists_once() {
    let (mut store, project) = setup();
    let source = store
        .mold_create(&project, &mold_title("Source"), None, None, None)
        .unwrap()
        .id;
    let target = store
        .mold_create(&project, &mold_title("Target"), None, None, None)
        .unwrap()
        .id;
    let source_id = rid(&source);
    let target_id = rid(&target);
    store
        .section_set(
            &source_id,
            &section_name("notes"),
            "first",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .fields_set(
            &source_id,
            std::collections::BTreeMap::from([(field_key("temporary"), serde_json::json!(true))]),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .edge_add(
            &source_id,
            &edge_type("related"),
            &target_id,
            None,
            None,
            None,
        )
        .unwrap();

    let result = store
        .batch_write(
            &project,
            vec![
                BatchOperation::SectionAppend {
                    id: mold_ref(&source),
                    section: section_name("notes"),
                    content: "second".to_string(),
                    base_revision: Some(revision(4)),
                },
                BatchOperation::SectionRemove {
                    id: mold_ref(&source),
                    section: section_name("notes"),
                    base_revision: Some(revision(4)),
                },
                BatchOperation::FieldUnset {
                    id: mold_ref(&source),
                    key: field_key("temporary"),
                    base_revision: Some(revision(4)),
                },
                BatchOperation::EdgeRemove {
                    from: mold_ref(&source),
                    edge_type: edge_type("related"),
                    to: mold_ref(&target),
                    base_revision: Some(revision(4)),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();

    assert_eq!(result.writes[&source].revision, revision(5));
    assert!(result.writes[&source].changed);
    let (document, meta) = store
        .mold_show(&source_id, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(document.revision, revision(5));
    assert!(document.sections.is_empty());
    assert!(!document.fields.contains_key("temporary"));
    assert!(meta.edges.is_empty());

    // Removing something already absent holds the requested end state: the
    // operation reports no change and the rest of the batch still commits.
    let absent = store
        .batch_write(
            &project,
            vec![
                BatchOperation::SectionRemove {
                    id: mold_ref(&source),
                    section: section_name("notes"),
                    base_revision: Some(revision(5)),
                },
                BatchOperation::FieldUnset {
                    id: mold_ref(&source),
                    key: field_key("temporary"),
                    base_revision: Some(revision(5)),
                },
                BatchOperation::Create {
                    title: mold_title("Still created"),
                    mold_type: None,
                    state: None,
                    alias: None,
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(absent.writes[&source].revision, revision(5));
    assert!(!absent.writes[&source].changed);
    assert_eq!(absent.results[0]["changed"], false);
    assert_eq!(absent.results[1]["changed"], false);
    assert_eq!(absent.results[2]["changed"], true);
}

#[test]
fn batch_delete_judges_edges_as_the_batch_leaves_them() {
    let (mut store, project) = setup();
    let create = |store: &mut Store, title: &str| {
        store
            .mold_create(&project, &mold_title(title), None, None, None)
            .unwrap()
            .id
    };
    let target = create(&mut store, "Target");
    let source = create(&mut store, "Source");
    let delete = |id: &str, base: i64| BatchOperation::Delete {
        id: mold_ref(id),
        base_revision: Some(revision(base)),
    };
    let edge = |add: bool| {
        let (from, edge_type, to) = (mold_ref(&source), edge_type("blocks"), mold_ref(&target));
        let base_revision = None;
        if add {
            BatchOperation::EdgeAdd {
                from,
                edge_type,
                to,
                base_revision,
            }
        } else {
            BatchOperation::EdgeRemove {
                from,
                edge_type,
                to,
                base_revision,
            }
        }
    };

    // An edge the batch adds before the deletion counts as one stored.
    let error = store
        .batch_write(
            &project,
            vec![edge(true), delete(&target, 1)],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, operation, source_error) = batch_operation_error(&error);
    assert_eq!((index, operation), (1, "delete"));
    assert_eq!(source_error.exit(), Exit::Invalid);

    // A later operation finds the mold gone, and nothing commits.
    let error = store
        .batch_write(
            &project,
            vec![delete(&target, 1), edge(true)],
            false,
            None,
            None,
        )
        .unwrap_err();
    let (index, _, source_error) = batch_operation_error(&error);
    assert_eq!(index, 1);
    assert_eq!(source_error.exit(), Exit::NotFound);
    assert!(
        store
            .mold_show(&rid(&target), ReadSurface::PrivateTables)
            .is_ok()
    );

    // An edge removed earlier in the batch no longer holds the target.
    store
        .edge_add(
            &rid(&source),
            &edge_type("blocks"),
            &rid(&target),
            None,
            None,
            None,
        )
        .unwrap();
    let result = store
        .batch_write(
            &project,
            vec![edge(false), delete(&target, 1)],
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(result.writes[&target].revision, revision(2));
}
