use super::*;

#[test]
fn section_writes_bump_revisions_and_cas_guards() {
    let (mut store, project) = setup();
    let id = store
        .mold_create(&project, &mold_title("Sectioned"), None, None, None)
        .unwrap()
        .id;
    let id = rid(&id);

    let write = store
        .section_set(
            &id,
            &section_name("Problem"),
            "It races.\r\n",
            revision(1),
            false,
            None,
            None,
        )
        .expect("section set");
    assert_eq!(write.revision, revision(2));
    assert!(write.changed);

    // Stale CAS base refused with the conflict exit class, and the conflict
    // names the revision to retry at, how the document differs from the
    // base, and that the difference is in the section this write targets.
    let err = store
        .section_set(
            &id,
            &section_name("Problem"),
            "other",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap_err();
    let StoreError::CasConflict {
        base: 1,
        current: 2,
        changed: Some(changed),
        target_changed: true,
    } = &err
    else {
        panic!("expected an enriched conflict, got {err:?}");
    };
    assert!(!changed.title);
    assert!(!changed.state);
    assert!(changed.fields.is_empty());
    assert_eq!(changed.sections, ["Problem"]);
    assert_eq!(err.exit(), Exit::CasConflict);

    // A base revision that never existed leaves nothing to diff.
    let ahead = store
        .section_set(
            &id,
            &section_name("Problem"),
            "other",
            revision(9),
            false,
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(
        ahead,
        StoreError::CasConflict {
            base: 9,
            current: 2,
            changed: None,
            target_changed: false
        }
    ));

    // Correct base proceeds; append composes with a blank line.
    let same = store
        .section_set(
            &id,
            &section_name("Problem"),
            "It races.",
            revision(2),
            false,
            None,
            None,
        )
        .expect("cas ok");
    assert_eq!(same.revision, revision(2));
    assert!(!same.changed);
    let appended = store
        .section_append(
            &id,
            &section_name("Problem"),
            "Also flaky.",
            None,
            None,
            None,
        )
        .expect("append");
    assert_eq!(appended.revision, revision(3));
    assert!(appended.changed);
    let (doc, _) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.revision, revision(3));
    assert_eq!(doc.sections.len(), 1);
    assert_eq!(doc.sections[0].content, "It races.\n\nAlso flaky.");

    // An empty append changes neither content nor revision.
    let empty = store
        .section_append(&id, &section_name("Problem"), "\r\n", None, None, None)
        .expect("empty append");
    assert_eq!(empty.revision, revision(3));
    assert!(!empty.changed);
    let (doc, meta) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.revision, revision(3));
    assert_eq!(doc.sections[0].content, "It races.\n\nAlso flaky.");
    assert_eq!(
        parse_document(&render_document(&doc, &meta).unwrap()).unwrap(),
        doc
    );

    // A rebase applies a stale base at the current revision when what changed
    // since misses the write's target, and fails like any stale write when it
    // overlaps or the base never existed.
    let rebased = store
        .section_set(
            &id,
            &section_name("Findings"),
            "Disjoint.",
            revision(1),
            true,
            Some(&idempotency_key("rebased")),
            None,
        )
        .expect("rebase");
    assert_eq!((rebased.revision, rebased.changed), (revision(4), true));
    let (doc, _) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.sections[0].content, "It races.\n\nAlso flaky.");
    for (section, base) in [("Problem", 1), ("Other", 9)] {
        let refused = store
            .section_set(
                &id,
                &section_name(section),
                "x",
                revision(base),
                true,
                None,
                None,
            )
            .unwrap_err();
        assert!(
            matches!(refused, StoreError::CasConflict { current: 4, .. }),
            "{refused:?}"
        );
    }
    // The flag is part of the request a key identifies.
    let unrebased = store
        .section_set(
            &id,
            &section_name("Findings"),
            "Disjoint.",
            revision(1),
            false,
            Some(&idempotency_key("rebased")),
            None,
        )
        .unwrap_err();
    assert!(matches!(unrebased, StoreError::KeyMismatch));
}

#[test]
fn sections_store_appended_content_once_and_read_back_whole() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Log"), None, None, None)
        .unwrap()
        .id);
    let log = section_name("Log");
    let large = "x".repeat(256 * 1024);
    store
        .section_set(&id, &log, &large, revision(1), false, None, None)
        .unwrap();
    // The content each revision holds, from revision 2 on, and the text each
    // section event wrote, None for a set that empties the section.
    let mut expected = vec![large.clone()];
    let mut written = vec![Some(large.clone())];
    for line in 0..5 {
        store
            .section_append(&id, &log, &format!("line {line}"), None, None, None)
            .unwrap();
        expected.push(format!("{}\n\nline {line}", expected.last().unwrap()));
        written.push(Some(format!("line {line}")));
    }
    // Each append stored only what it appended.
    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let project_id = "(select id from projects where name = $1)";
    let stored_bytes = |admin: &mut postgres::Client| -> i64 {
        admin
            .query_one(
                &format!(
                    "select sum(octet_length(content))::bigint from blocks
                      where project_id = {project_id}"
                ),
                &[&project],
            )
            .unwrap()
            .get(0)
    };
    let appended = stored_bytes(&mut admin);
    assert!(
        appended < (large.len() + 1024) as i64,
        "{appended} bytes stored"
    );

    // A replacement, by `section set` or by `apply`, is stored as one block
    // of its whole content even when it begins with the old content.
    let replaced = format!("{}\n\nset", expected.last().unwrap());
    store
        .section_set(&id, &log, &replaced, revision(7), false, None, None)
        .unwrap();
    written.push(Some(replaced.clone()));
    expected.push(replaced);
    let (mut target, meta) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    target.sections[0].content = format!("{}\n\napplied", expected.last().unwrap());
    expected.push(target.sections[0].content.clone());
    written.push(Some(target.sections[0].content.clone()));
    store
        .document_apply(&id, &render_document(&target, &meta).unwrap(), None, None)
        .unwrap();
    for revision in [8_i64, 9] {
        let head = admin
            .query_one(
                &format!(
                    "select b.prev is null, b.content
                       from documents d
                       join blocks b on b.project_id = d.project_id
                                    and b.hash = d.section_blocks -> 0 ->> 1
                      where d.project_id = {project_id}
                        and d.mold_seq = $2 and d.revision = $3"
                ),
                &[&project, &id.seq(), &revision],
            )
            .unwrap();
        assert!(
            head.get::<_, bool>(0),
            "revision {revision} extends a chain"
        );
        assert_eq!(head.get::<_, String>(1), expected[revision as usize - 2]);
    }
    // Another mold holding the same content shares its block.
    let shared = expected.last().unwrap().clone();
    let before_copy = stored_bytes(&mut admin);
    let other = rid(&store
        .mold_create(&project, &mold_title("Copy"), None, None, None)
        .unwrap()
        .id);
    store
        .section_set(&other, &log, &shared, revision(1), false, None, None)
        .unwrap();
    assert_eq!(stored_bytes(&mut admin), before_copy);
    // Emptying a section and appending to it again starts its content over.
    store
        .section_set(&id, &log, "", revision(9), false, None, None)
        .unwrap();
    expected.push(String::new());
    written.push(None);
    store
        .section_append(&id, &log, "fresh", None, None, None)
        .unwrap();
    expected.push("fresh".to_string());
    written.push(Some("fresh".to_string()));
    // One write appending twice stores a block for each append, and one
    // replacing what it appended keeps the block its append event names.
    let append = |content: &str| BatchOperation::SectionAppend {
        id: mold_ref(&id.to_string()),
        section: log.clone(),
        content: content.to_string(),
        base_revision: None,
    };
    store
        .batch_write(
            &project,
            vec![append("one"), append("two")],
            false,
            None,
            None,
        )
        .unwrap();
    expected.push("fresh\n\none\n\ntwo".to_string());
    let set = BatchOperation::SectionSet {
        id: mold_ref(&id.to_string()),
        section: log.clone(),
        content: "kept".to_string(),
        base_revision: Some(revision(12)),
    };
    store
        .batch_write(&project, vec![append("lost"), set], false, None, None)
        .unwrap();
    expected.push("kept".to_string());
    written.extend(["one", "two", "lost", "kept"].map(|text| Some(text.to_string())));

    // Each section event names the block holding exactly the text it wrote,
    // whether or not its content was cut off, read by hash from api_v1.blocks.
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let section_events = events
        .iter()
        .filter(|event| {
            event.mold.as_deref() == Some(id.to_string().as_str())
                && matches!(
                    event.event_type.as_str(),
                    "core.section_set" | "core.section_append"
                )
        })
        .collect::<Vec<_>>();
    assert_eq!(section_events[0].payload["truncated"], true);
    assert_eq!(
        section_events[0].payload["content"],
        serde_json::Value::Null
    );
    let blocks_written = section_events
        .iter()
        .map(|event| {
            let block = event.payload["block"].as_str()?;
            Some(
                admin
                    .query_one(
                        "select content from api_v1.blocks where project = $1 and hash = $2",
                        &[&project, &block],
                    )
                    .unwrap()
                    .get::<_, String>(0),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(blocks_written, written);

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let revisions = store.mold_revisions(&id, surface).unwrap();
        for (index, content) in expected.iter().enumerate() {
            let (doc, meta) = store
                .mold_show_revision(&id, revision(index as i64 + 2), surface)
                .unwrap();
            assert_eq!(doc.sections.len(), 1);
            assert_eq!(&doc.sections[0].content, content);
            // The hash each write stored is the hash of what reads assemble.
            let rendered = render_document(&doc, &meta).unwrap();
            let hash = &revisions[index + 1].content_hash;
            assert!(rendered.contains(&format!("hash: \"{hash}\"")));
        }
        let (doc, _) = store.mold_show(&id, surface).unwrap();
        assert_eq!(doc.sections[0].content, "kept");
        let (doc, _) = store.mold_show(&other, surface).unwrap();
        assert_eq!(doc.sections[0].content, shared);
    }
}

#[test]
fn writes_refuse_documents_over_the_size_cap() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Big"), None, None, None)
        .unwrap()
        .id);
    // The title, the empty fields as `{}`, and the section name take 8 bytes.
    let full = "x".repeat(molds_contract::doc::DOCUMENT_MAX_BYTES - 8);
    store
        .section_set(
            &id,
            &section_name("Log"),
            &full,
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    let error = store
        .section_append(&id, &section_name("Log"), "y", None, None, None)
        .unwrap_err();
    assert_eq!(error.exit(), Exit::Invalid, "{error:?}");
    // In a batch the refusal names the operation that last changed the
    // oversized mold, and nothing the batch staged is written.
    let error = store
        .batch_write(
            &project,
            vec![
                BatchOperation::Create {
                    title: mold_title("Also big"),
                    mold_type: None,
                    state: None,
                    alias: Some(batch_alias("big")),
                },
                BatchOperation::SectionSet {
                    id: mold_ref("$big"),
                    section: section_name("Log"),
                    content: full.clone(),
                    base_revision: None,
                },
                BatchOperation::SectionAppend {
                    id: MoldRef::Id(id.clone()),
                    section: section_name("Log"),
                    content: "y".to_string(),
                    base_revision: Some(revision(2)),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap_err();
    assert!(
        matches!(&error, StoreError::BatchOperation { index: 2, operation, .. }
            if operation == "section_append"),
        "{error:?}"
    );
    assert_eq!(error.exit(), Exit::Invalid);
    let page = store
        .molds_list(
            &project,
            None,
            None,
            None,
            None,
            10,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(page.molds.len(), 1);
    let (doc, _) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.revision, revision(2));
}

#[test]
fn title_and_field_writes_share_the_document_write_guards() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Original title"), None, None, None)
        .unwrap()
        .id);
    let fields = BTreeMap::from([
        (field_key("priority"), serde_json::json!("high")),
        (field_key("nullable"), serde_json::Value::Null),
    ]);
    let set = store
        .fields_set(
            &id,
            fields,
            revision(1),
            false,
            Some(&idempotency_key("set-fields")),
            None,
        )
        .unwrap();
    assert_eq!(set.revision, revision(2));
    assert!(set.changed);
    let title = store
        .title_set(
            &id,
            &mold_title("Retitled"),
            revision(2),
            false,
            Some(&idempotency_key("set-title")),
            None,
        )
        .unwrap();
    assert_eq!(title.revision, revision(3));
    assert!(title.changed);
    assert_events_match_schema(
        &store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap(),
    );

    let replay = store
        .title_set(
            &id,
            &mold_title("Retitled"),
            revision(2),
            false,
            Some(&idempotency_key("set-title")),
            None,
        )
        .unwrap();
    assert!(replay.reused);
    assert!(replay.changed);
    let same_title = store
        .title_set(&id, &mold_title("Retitled"), revision(3), false, None, None)
        .unwrap();
    assert_eq!(same_title.revision, revision(3));
    assert!(!same_title.changed);
    let same_fields = store
        .fields_set(
            &id,
            BTreeMap::from([(field_key("priority"), serde_json::json!("high"))]),
            revision(3),
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(same_fields.revision, revision(3));
    assert!(!same_fields.changed);
    let err = store
        .title_set(&id, &mold_title("Stale"), revision(2), false, None, None)
        .unwrap_err();
    assert!(matches!(err, StoreError::CasConflict { .. }));

    let (doc, _) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.title, "Retitled");
    assert_eq!(doc.fields["priority"], "high");
    assert_eq!(doc.fields["nullable"], serde_json::Value::Null);
}

#[test]
fn apply_diffs_the_whole_document_into_one_revision() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Original"), None, None, None)
        .unwrap()
        .id);
    store
        .section_set(
            &id,
            &section_name("A"),
            "remove me",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("B"),
            "old",
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .fields_set(
            &id,
            BTreeMap::from([
                (field_key("drop"), serde_json::json!(true)),
                (field_key("keep"), serde_json::json!(1)),
            ]),
            revision(3),
            false,
            None,
            None,
        )
        .unwrap();
    let (mut target, meta) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(target.revision, revision(4));
    target.title = "Applied".to_string();
    target.state = "closed".to_string();
    target.fields.remove("drop");
    target
        .fields
        .insert("keep".to_string(), serde_json::json!(2));
    target
        .fields
        .insert("null".to_string(), serde_json::Value::Null);
    target.sections = vec![
        molds_contract::doc::Section {
            name: "C".to_string(),
            content: "new".to_string(),
        },
        molds_contract::doc::Section {
            name: "B".to_string(),
            content: "changed".to_string(),
        },
    ];
    let materialized = render_document(&target, &meta).unwrap();

    let applied = store
        .document_apply(
            &id,
            &materialized,
            Some(&idempotency_key("apply-all")),
            None,
        )
        .unwrap();
    assert_eq!(
        applied.revision,
        revision(5),
        "all derived ops share one revision"
    );
    assert!(applied.changed);
    // What the document left out was deleted, and the result says so; a
    // replay of the same request reports the same deletions.
    assert_eq!(applied.removed.fields, ["drop"]);
    assert_eq!(applied.removed.sections, ["A"]);
    let replayed = store
        .document_apply(
            &id,
            &materialized,
            Some(&idempotency_key("apply-all")),
            None,
        )
        .unwrap();
    assert!(replayed.reused);
    assert_eq!(replayed.removed, applied.removed);
    let (doc, meta) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.title, "Applied");
    assert_eq!(doc.state, "closed");
    assert_eq!(doc.fields, target.fields);
    assert_eq!(
        doc.sections
            .iter()
            .map(|section| section.name.as_str())
            .collect::<Vec<_>>(),
        vec!["B", "C"],
        "input order is not diffable; existing order is retained"
    );
    assert_eq!(doc.sections[0].content, "changed");

    let current = render_document(&doc, &meta).unwrap();
    let no_op = store.document_apply(&id, &current, None, None).unwrap();
    assert_eq!(
        no_op.revision,
        revision(5),
        "an empty diff creates no revision"
    );
    assert!(!no_op.changed);
    assert_eq!(no_op.removed, Default::default());
    let err = store
        .document_apply(&id, &materialized, None, None)
        .unwrap_err();
    assert!(matches!(err, StoreError::CasConflict { .. }));
    let mut reserved = doc.clone();
    reserved
        .fields
        .insert("core.private".to_string(), serde_json::json!(1));
    assert!(matches!(
        store.document_apply(&id, &render_document(&reserved, &meta).unwrap(), None, None),
        Err(StoreError::Invalid(message)) if message.contains("reserved core. prefix")
    ));
    let truncated = current.replace("<!-- molds:end -->", "");
    assert!(matches!(
        store.document_apply(&id, &truncated, None, None),
        Err(StoreError::Invalid(_))
    ));

    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let apply_events = events
        .iter()
        .filter(|event| event.payload["revision"] == 5)
        .count();
    assert_eq!(apply_events, 8, "one event per derived operation");
}

#[test]
fn delete_leaves_a_readable_tombstone_and_ends_the_mold() {
    let (mut store, project) = setup();
    let create = |store: &mut Store, title: &str| {
        rid(&store
            .mold_create(&project, &mold_title(title), None, None, None)
            .unwrap()
            .id)
    };
    let doomed = create(&mut store, "Duplicate");
    let child = create(&mut store, "Child");
    let other = create(&mut store, "Other");
    store
        .edge_add(&doomed, &edge_type("blocks"), &other, None, None, None)
        .unwrap();
    store
        .edge_add(&child, &edge_type("part-of"), &doomed, None, None, None)
        .unwrap();
    let lease = store
        .lease_claim(&doomed, None, lease_ttl(60), None, None)
        .unwrap();

    // Deleting a mold another mold still points at would leave that edge
    // dangling; the refusal names it.
    let refused = store
        .mold_delete(&doomed, revision(2), None, None)
        .unwrap_err();
    assert_eq!(refused.exit(), Exit::Invalid);
    assert!(
        refused
            .to_string()
            .contains(&format!("{child} part-of {doomed}")),
        "{refused}"
    );
    store
        .edge_remove(&child, &edge_type("part-of"), &doomed, None, None, None)
        .unwrap();

    // Any change since the base is in a deletion's way, so a stale base
    // always overlaps it.
    store
        .fields_set(
            &doomed,
            BTreeMap::from([(field_key("note"), serde_json::json!(1))]),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    assert!(matches!(
        store.mold_delete(&doomed, revision(2), None, None),
        Err(StoreError::CasConflict {
            target_changed: true,
            ..
        })
    ));
    let deleted = store
        .mold_delete(&doomed, revision(3), None, Some(&lease.token))
        .unwrap();
    assert_eq!(deleted.revision, revision(4));
    assert!(deleted.changed);

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let missing = store.mold_show(&doomed, surface).unwrap_err();
        assert_eq!(missing.exit(), Exit::NotFound);
        assert!(
            missing.to_string().contains("deleted at revision 4"),
            "{missing}"
        );
        // History stays readable: the tombstone keeps the document and drops
        // the outgoing edges.
        let (tombstone, meta) = store
            .mold_show_revision(&doomed, revision(4), surface)
            .unwrap();
        assert_eq!(tombstone.title, "Duplicate");
        assert_eq!(tombstone.fields["note"], 1);
        assert!(meta.edges.is_empty());
        let revisions = store.mold_revisions(&doomed, surface).unwrap();
        assert_eq!(
            revisions
                .iter()
                .map(|revision| revision.deleted)
                .collect::<Vec<_>>(),
            [false, false, false, true]
        );
        let page = store
            .molds_list(&project, None, None, None, None, 10, false, &[], surface)
            .unwrap();
        assert_eq!(page.molds.len(), 2);
        assert!(
            page.molds
                .iter()
                .all(|mold| !mold.contains(&doomed.to_string()))
        );
        assert!(store.mold_show(&other, surface).unwrap().1.edges.is_empty());
    }

    // Every write to it fails, from either end of an edge, and its leases
    // ended with it.
    for result in [
        store.title_set(&doomed, &mold_title("Back"), revision(4), false, None, None),
        store.edge_add(&other, &edge_type("blocks"), &doomed, None, None, None),
    ] {
        let error = result.unwrap_err();
        assert_eq!(error.exit(), Exit::NotFound, "{error}");
    }
    assert_eq!(
        store
            .lease_claim(&doomed, None, lease_ttl(60), None, None)
            .unwrap_err()
            .exit(),
        Exit::NotFound
    );
    assert!(matches!(
        store.lease_beat(&lease.token),
        Err(StoreError::LeaseStale)
    ));

    let events = store
        .events_tail(&project, 2, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(events[0].event_type, "core.edge_remove");
    assert_eq!(events[0].payload["revision"], 4);
    assert_eq!(events[1].event_type, "core.delete");
    assert_eq!(
        events[1].payload,
        serde_json::json!({ "mold": doomed.to_string(), "revision": 4 })
    );
    // The id is never reused.
    assert_eq!(create(&mut store, "Next").seq(), other.seq() + 1);
}
