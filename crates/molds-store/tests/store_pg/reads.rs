use super::*;
use molds_contract::doc::EdgeDirection;

#[test]
fn schema_reports_project_vocabulary_and_observed_edge_types() {
    let (mut store, project) = setup();
    let first = rid(&store
        .mold_create(&project, &mold_title("First"), None, None, None)
        .unwrap()
        .id);
    let second = rid(&store
        .mold_create(&project, &mold_title("Second"), None, None, None)
        .unwrap()
        .id);
    store.states_add(&project, None, "review", None).unwrap();
    store
        .states_allow(&project, None, "open", "review", None)
        .unwrap();
    store
        .edge_add(&first, &edge_type("blocks"), &second, None, None, None)
        .unwrap();
    store
        .edge_add(&second, &edge_type("relates"), &first, None, None, None)
        .unwrap();

    let schema = store
        .project_vocabulary(&project, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(schema.installation_id.as_str().len(), 32);
    assert_eq!(schema.project, project);
    let [mold_type] = schema.types.as_slice() else {
        panic!("a new project has one type: {:?}", schema.types);
    };
    assert_eq!(
        (mold_type.name.as_str(), mold_type.is_default),
        ("mold", true)
    );
    assert_eq!(
        mold_type
            .states
            .iter()
            .map(|state| state.name.as_str())
            .collect::<Vec<_>>(),
        vec!["closed", "open", "review"]
    );
    assert_eq!(mold_type.transitions.len(), 1);
    assert_eq!(schema.edge_types, vec!["blocks", "relates"]);
}

#[test]
fn schema_does_not_wait_for_the_project_writer_lock() {
    let (_store, project) = setup();
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let project_id: i32 = holder
        .query_one("select id from projects where name = $1", &[&project])
        .unwrap()
        .get(0);
    let mut held = holder.transaction().unwrap();
    held.execute(
        "select pg_advisory_xact_lock($1, $2)",
        &[&molds_store::schema::PROJECT_LOCK_CLASS, &project_id],
    )
    .unwrap();

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let worker_url = url();
    let worker_project = project.clone();
    let worker = std::thread::spawn(move || {
        let mut store = Store::connect(&worker_url, "schema-reader").unwrap();
        ready_tx.send(()).unwrap();
        result_tx
            .send(store.project_vocabulary(&worker_project, ReadSurface::PrivateTables))
            .unwrap();
    });
    ready_rx.recv().unwrap();
    let schema = result_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("schema read must not wait for the writer's project lock")
        .unwrap();
    held.rollback().unwrap();
    worker.join().unwrap();
    assert_eq!(schema.project, project);
}

fn projected_values(page: &molds_store::RawListPage) -> Vec<serde_json::Value> {
    page.molds
        .iter()
        .map(|mold| serde_json::from_str(mold).unwrap())
        .collect()
}

fn list_envelope(molds: &[String], has_more: bool, next_after: Option<&str>) -> String {
    format!(
        "{{\"schema_version\":1,\"result\":{{\"molds\":[{}],\"has_more\":{},\"next_after\":{}}}}}",
        molds.join(","),
        has_more,
        next_after.map_or_else(
            || "null".to_string(),
            |id| serde_json::to_string(id).unwrap()
        )
    )
}

#[test]
fn list_traverses_exact_keyset_pages_and_composes_filters() {
    let (mut store, project) = setup();
    let since = std::time::SystemTime::now();
    let closed = state_name("closed");
    for index in 1..=205 {
        store
            .mold_create(
                &project,
                &mold_title(&format!("Mold {index}")),
                None,
                (index % 2 == 0).then_some(&closed),
                None,
            )
            .unwrap();
    }

    for limit in [1, 20, 100, 1000] {
        let mut after = None;
        let mut ids = Vec::new();
        loop {
            let page = store
                .molds_list(
                    &project,
                    None,
                    None,
                    None,
                    after,
                    limit,
                    false,
                    &[],
                    ReadSurface::PrivateTables,
                )
                .unwrap();
            let values = projected_values(&page);
            ids.extend(
                values
                    .iter()
                    .map(|mold| mold["id"].as_str().unwrap().to_string()),
            );
            if !page.has_more {
                assert_eq!(page.next_after, None);
                break;
            }
            let cursor = page.next_after.as_deref().unwrap();
            assert_eq!(cursor, ids.last().unwrap());
            after = Some(rid(cursor).seq());
        }
        assert_eq!(
            ids,
            (1..=205)
                .map(|seq| format!("{project}-{seq}"))
                .collect::<Vec<_>>()
        );
    }

    let closed = store
        .molds_list(
            &project,
            None,
            Some("closed"),
            Some(&since),
            Some(198),
            3,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(
        projected_values(&closed)
            .iter()
            .map(|mold| mold["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            format!("{project}-200"),
            format!("{project}-202"),
            format!("{project}-204")
        ]
    );
    assert!(!closed.has_more, "an exact-full final page is complete");
    let tail = store
        .molds_list(
            &project,
            None,
            None,
            None,
            Some(205),
            20,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(tail.molds.is_empty());
    assert!(!tail.has_more);
    assert_eq!(tail.next_after, None);
}

#[test]
fn list_pages_reflect_later_inserts_and_updates_without_reordering_sequences() {
    let (mut store, project) = setup();
    let first = rid(&store
        .mold_create(
            &project,
            &mold_title("First"),
            None,
            Some(&state_name("closed")),
            None,
        )
        .unwrap()
        .id);
    let second = rid(&store
        .mold_create(&project, &mold_title("Second"), None, None, None)
        .unwrap()
        .id);
    let page = store
        .molds_list(
            &project,
            None,
            Some("closed"),
            None,
            None,
            1,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(projected_values(&page)[0]["id"], first.to_string());
    assert!(!page.has_more);

    store
        .state_move(
            &second,
            &state_name("closed"),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    let third = store
        .mold_create(
            &project,
            &mold_title("Third"),
            None,
            Some(&state_name("closed")),
            None,
        )
        .unwrap();
    let later = store
        .molds_list(
            &project,
            None,
            Some("closed"),
            None,
            Some(first.seq()),
            20,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(
        projected_values(&later)
            .iter()
            .map(|mold| mold["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [second.to_string(), third.id]
    );
}

#[test]
fn list_projection_is_opt_in_exact_and_in_stored_section_order() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Attempt"), None, None, None)
        .unwrap()
        .id);
    store
        .fields_set(
            &id,
            BTreeMap::from([(field_key("campaign"), serde_json::json!("nahr-71"))]),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("Input"),
            &"x".repeat(80_000),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("Output"),
            "decision",
            revision(3),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("Evidence"),
            "facts",
            revision(4),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .mold_create(&project, &mold_title("Empty"), None, None, None)
        .unwrap();

    let metadata = projected_values(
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
    assert!(metadata[0].get("fields").is_none());
    assert!(metadata[0].get("sections").is_none());

    let selected = store
        .molds_list(
            &project,
            None,
            None,
            None,
            None,
            100,
            true,
            &[
                "Evidence".into(),
                "Output".into(),
                "Output".into(),
                "Missing".into(),
            ],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    let selected = projected_values(&selected);
    assert_eq!(selected[0]["fields"]["campaign"], "nahr-71");
    assert_eq!(
        selected[0]["sections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|section| section["name"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["Output", "Evidence"]
    );
    assert!(!selected[0].to_string().contains(&"x".repeat(1_000)));
    assert_eq!(selected[1]["fields"], serde_json::json!({}));
    assert_eq!(selected[1]["sections"], serde_json::json!([]));

    let missing = projected_values(
        &store
            .molds_list(
                &project,
                None,
                None,
                None,
                None,
                100,
                true,
                &["Missing".into()],
                ReadSurface::PrivateTables,
            )
            .unwrap(),
    );
    assert_eq!(missing[0]["sections"], serde_json::json!([]));
    assert!(missing[0]["fields"].is_object());
}

#[test]
fn list_byte_gate_returns_the_longest_complete_prefix_and_oversize_is_typed() {
    let (mut store, project) = setup();
    for index in 1..=30 {
        let id = rid(&store
            .mold_create(
                &project,
                &mold_title(&format!("Attempt {index}")),
                None,
                None,
                None,
            )
            .unwrap()
            .id);
        store
            .section_set(
                &id,
                &section_name("Output"),
                &format!("{index}:{}", "o".repeat(11_000)),
                revision(1),
                false,
                None,
                None,
            )
            .unwrap();
    }
    let page = store
        .molds_list(
            &project,
            None,
            None,
            None,
            None,
            1000,
            false,
            &["Output".into()],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(page.has_more);
    assert!(!page.molds.is_empty());
    let envelope = list_envelope(&page.molds, true, page.next_after.as_deref());
    assert!(envelope.len() <= molds_contract::results::LIST_PAGE_MAX_BYTES);
    let cursor = rid(page.next_after.as_deref().unwrap()).seq();
    let omitted = store
        .molds_list(
            &project,
            None,
            None,
            None,
            Some(cursor),
            1,
            false,
            &["Output".into()],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    let mut speculative = page.molds.clone();
    speculative.push(omitted.molds[0].clone());
    let omitted_id = serde_json::from_str::<serde_json::Value>(&omitted.molds[0]).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        list_envelope(&speculative, true, Some(&omitted_id)).len()
            > molds_contract::results::LIST_PAGE_MAX_BYTES,
        "the next complete mold must be the first one that does not fit"
    );

    let huge = rid(&store
        .mold_create(&project, &mold_title("Huge"), None, None, None)
        .unwrap()
        .id);
    store
        .section_set(
            &huge,
            &section_name("Transcript"),
            &"z".repeat(300_000),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    let error = store
        .molds_list(
            &project,
            None,
            None,
            None,
            Some(huge.seq() - 1),
            100,
            false,
            &["Transcript".into()],
            ReadSurface::PrivateTables,
        )
        .unwrap_err();
    assert!(matches!(
        error,
        StoreError::ProjectionTooLarge { mold } if mold == huge.to_string()
    ));
    let same = store
        .molds_list(
            &project,
            None,
            None,
            None,
            Some(huge.seq() - 1),
            1,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(projected_values(&same)[0]["id"], huge.to_string());
}

#[test]
fn api_v1_list_matches_private_tables_without_waiting_for_the_project_lock() {
    let (mut store, project) = setup();
    store
        .mold_create(&project, &mold_title("Committed"), None, None, None)
        .unwrap();
    let private = store
        .molds_list(
            &project,
            None,
            None,
            None,
            None,
            20,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();

    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let project_id: i32 = holder
        .query_one("select id from projects where name = $1", &[&project])
        .unwrap()
        .get(0);
    let mut held = holder.transaction().unwrap();
    held.execute(
        "select pg_advisory_xact_lock($1, $2)",
        &[&molds_store::schema::PROJECT_LOCK_CLASS, &project_id],
    )
    .unwrap();

    let (sender, receiver) = std::sync::mpsc::channel();
    let worker_project = project.clone();
    let worker = std::thread::spawn(move || {
        let mut reader = Store::connect(&url(), "api-reader").unwrap();
        sender
            .send(reader.molds_list(
                &worker_project,
                None,
                None,
                None,
                None,
                20,
                false,
                &[],
                ReadSurface::ApiV1,
            ))
            .unwrap();
    });
    let api = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("API list read must not wait for the writer lock")
        .unwrap();
    held.rollback().unwrap();
    worker.join().unwrap();
    assert_eq!(api, private);
}

#[test]
fn historical_show_uses_snapshot_state_and_outgoing_edges() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Version one"), None, None, None)
        .unwrap()
        .id);
    let other = rid(&store
        .mold_create(&project, &mold_title("Related"), None, None, None)
        .unwrap()
        .id);
    store
        .fields_set(
            &id,
            BTreeMap::from([(field_key("version"), serde_json::json!(2))]),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .title_set(
            &id,
            &mold_title("Version three"),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .edge_add(&id, &edge_type("parent"), &other, None, None, None)
        .unwrap();

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let (first, meta) = store.mold_show_revision(&id, revision(1), surface).unwrap();
        assert_eq!(first.title, "Version one");
        assert!(first.fields.is_empty());
        assert!(meta.edges.is_empty());
        let second = store
            .mold_show_revision(&id, revision(2), surface)
            .unwrap()
            .0;
        assert_eq!(second.fields["version"], 2);
        assert_eq!(second.title, "Version one");
        // The edge is part of its `from` mold's revision that added it.
        let (fourth, meta) = store.mold_show_revision(&id, revision(4), surface).unwrap();
        assert_eq!(fourth.title, "Version three");
        assert_eq!(meta.edges.len(), 1);
        assert_eq!(meta.edges[0].direction, EdgeDirection::Out);
        assert_eq!(meta.edges[0].other, other.to_string());
        // A revision records outgoing edges only: the target's history never
        // shows the edge, although its current state does.
        assert!(
            store
                .mold_show_revision(&other, revision(1), surface)
                .unwrap()
                .1
                .edges
                .is_empty()
        );
        let revisions = store.mold_revisions(&id, surface).unwrap();
        assert_eq!(
            revisions
                .iter()
                .map(|revision| revision.revision)
                .collect::<Vec<_>>(),
            vec![revision(1), revision(2), revision(3), revision(4)]
        );
        // Snapshots that differ only in outgoing edges hash differently, and
        // the rendered header computes the stored hash.
        assert_ne!(revisions[2].content_hash, revisions[3].content_hash);
        let rendered = render_document(&fourth, &meta).unwrap();
        assert!(rendered.contains(&format!("hash: \"{}\"", revisions[3].content_hash)));
    }
    assert_eq!(
        store
            .mold_show(&other, ReadSurface::PrivateTables)
            .unwrap()
            .1
            .edges
            .len(),
        1
    );
}

#[test]
fn molds_with_redacted_content_stay_readable_and_writable() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Sensitive"), None, None, None)
        .unwrap()
        .id);
    let notes = section_name("Notes");
    store
        .section_set(&id, &notes, "secret", revision(1), false, None, None)
        .unwrap();
    store
        .section_append(&id, &notes, "kept", None, None, None)
        .unwrap();
    // The redaction procedure is administrative SQL: it stores each block
    // whose chain held the text again under the hash of its new content,
    // points the revisions at it, and replaces the stored hashes of those
    // revisions with a sentinel that is not a digest and can never be undone.
    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let project_id = "(select id from projects where name = $1)";
    let moved = admin
        .execute(
            &format!(
                "with old as (
                     select root.hash as root, child.hash as child
                       from blocks root join blocks child
                         on child.project_id = root.project_id and child.prev = root.hash
                      where root.content = 'secret' and root.project_id = {project_id}
                 ), new as (
                     select molds_internal.sha256(E'\\n[redacted]') as root
                 ), new_chain as (
                     select new.root, molds_internal.sha256(new.root || E'\\nkept') as child
                       from new
                 ), inserted as (
                     insert into blocks (project_id, hash, prev, content)
                     select {project_id}, root, null, '[redacted]' from new_chain
                     union all
                     select {project_id}, child, root, 'kept' from new_chain
                 )
                 update documents d
                    set section_blocks = replace(replace(d.section_blocks::text,
                            old.root, new_chain.root), old.child, new_chain.child)::jsonb
                   from old, new_chain
                  where d.project_id = {project_id} and d.revision > 1"
            ),
            &[&project],
        )
        .unwrap();
    assert_eq!(moved, 2);
    admin
        .execute(
            &format!(
                "delete from blocks
                  where project_id = {project_id}
                    and (content = 'secret' or prev in (
                             select hash from blocks where content = 'secret'))"
            ),
            &[&project],
        )
        .unwrap();
    for (table, filter) in [
        ("molds", "seq = $2"),
        ("documents", "mold_seq = $2 and revision > 1"),
    ] {
        admin
            .execute(
                &format!(
                    "update {table} set content_hash = 'redacted'
                      where {filter} and project_id = {project_id}"
                ),
                &[&project, &id.seq()],
            )
            .unwrap();
    }

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let (doc, _) = store.mold_show(&id, surface).unwrap();
        assert_eq!(doc.sections[0].content, "[redacted]\n\nkept");
        assert_eq!(
            store.mold_show_section(&id, &notes, surface).unwrap(),
            doc.sections[0].content
        );
        assert_eq!(
            store
                .mold_show_revision(&id, revision(2), surface)
                .unwrap()
                .0
                .sections[0]
                .content,
            "[redacted]"
        );
        assert_eq!(
            store
                .mold_show_section_revision(&id, revision(2), &notes, surface)
                .unwrap(),
            "[redacted]"
        );
        let revisions = store.mold_revisions(&id, surface).unwrap();
        assert_eq!(revisions.len(), 3);
        assert_eq!(revisions[2].content_hash, "redacted");
        let page = store
            .molds_list(&project, None, None, None, None, 10, false, &[], surface)
            .unwrap();
        assert_eq!(page.molds.len(), 1);
    }

    let written = store
        .section_append(&id, &notes, "after", None, None, None)
        .unwrap();
    assert_eq!(written.revision, revision(4));
    let (doc, meta) = store.mold_show(&id, ReadSurface::PrivateTables).unwrap();
    assert_eq!(doc.sections[0].content, "[redacted]\n\nkept\n\nafter");
    assert_eq!(
        store
            .mold_show_section(&id, &notes, ReadSurface::PrivateTables)
            .unwrap(),
        doc.sections[0].content
    );
    let revisions = store
        .mold_revisions(&id, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(revisions[2].content_hash, "redacted");
    let rendered = render_document(&doc, &meta).unwrap();
    assert!(rendered.contains(&format!("hash: \"{}\"", revisions[3].content_hash)));
}

#[test]
fn focused_section_read_matches_full_show_across_revisions_and_surfaces() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Multi-section"), None, None, None)
        .unwrap()
        .id);
    let summary = section_name("Summary");
    let log = section_name("Log");
    let empty = section_name("Empty");
    let special = section_name(r#"TL;DR "quoted" $name \ 问题"#);
    let transient = section_name("Transient");
    let missing = section_name("Missing");

    // Rev 2: single-block section with normalization (CRLF + leading/trailing blank lines).
    store
        .section_set(
            &id,
            &summary,
            "\r\nfirst line\r\nsecond line\r\n\r\n",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    // Rev 3..5: multi-block appended chain alongside a large unrelated section.
    store
        .section_set(&id, &log, "entry one", revision(2), false, None, None)
        .unwrap();
    store
        .section_append(&id, &log, "entry two", None, None, None)
        .unwrap();
    store
        .section_append(&id, &log, &"z".repeat(40_000), None, None, None)
        .unwrap();
    // Rev 6: empty section (null block head in section_blocks).
    store
        .section_set(&id, &empty, "", revision(5), false, None, None)
        .unwrap();
    // Rev 7: section name with quotes, dollar, backslash, and non-ASCII.
    store
        .section_set(
            &id,
            &special,
            "special value",
            revision(6),
            false,
            None,
            None,
        )
        .unwrap();
    // Rev 8..9: section added then removed, so it exists at rev 8 only.
    store
        .section_set(
            &id,
            &transient,
            "gone later",
            revision(7),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_remove(&id, &transient, revision(8), false, None, None)
        .unwrap();

    let all_sections = [&summary, &log, &empty, &special, &transient, &missing];
    let full_section = |doc: &molds_contract::doc::Document,
                        name: &molds_contract::doc::SectionName| {
        doc.sections
            .iter()
            .find(|candidate| candidate.name == name.as_str())
            .map(|section| section.content.clone())
    };

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        // Current revision parity across every present, empty, special, removed, and missing section.
        let (current_doc, _) = store.mold_show(&id, surface).unwrap();
        for name in all_sections {
            let expected = full_section(&current_doc, name);
            let actual = store.mold_show_section(&id, name, surface);
            match expected {
                Some(content) => assert_eq!(
                    actual.unwrap(),
                    content,
                    "surface={surface:?} current section={name}"
                ),
                None => {
                    let err = actual.unwrap_err();
                    assert_eq!(err.exit(), Exit::NotFound);
                    assert_eq!(
                        err.to_string(),
                        StoreError::NotFound(format!("section {:?}", name.as_str())).to_string(),
                        "surface={surface:?} missing current section={name}"
                    );
                }
            }
        }

        // Historical revision parity across revisions 1..=9 and a missing revision 99.
        for rev in 1..=9 {
            let rev = revision(rev);
            let (rev_doc, _) = store.mold_show_revision(&id, rev, surface).unwrap();
            for name in all_sections {
                let expected = full_section(&rev_doc, name);
                let actual = store.mold_show_section_revision(&id, rev, name, surface);
                match expected {
                    Some(content) => assert_eq!(
                        actual.unwrap(),
                        content,
                        "surface={surface:?} rev={rev} section={name}"
                    ),
                    None => {
                        let err = actual.unwrap_err();
                        assert_eq!(err.exit(), Exit::NotFound);
                        assert_eq!(
                            err.to_string(),
                            StoreError::NotFound(format!("section {:?}", name.as_str()))
                                .to_string(),
                            "surface={surface:?} rev={rev} missing section={name}"
                        );
                    }
                }
            }
        }

        let missing_rev_full = store
            .mold_show_revision(&id, revision(99), surface)
            .unwrap_err();
        let missing_rev_focused = store
            .mold_show_section_revision(&id, revision(99), &summary, surface)
            .unwrap_err();
        assert_eq!(missing_rev_focused.exit(), missing_rev_full.exit());
        assert_eq!(
            missing_rev_focused.to_string(),
            missing_rev_full.to_string()
        );

        let missing_mold = rid(&format!("{project}-999999"));
        let missing_mold_full = store.mold_show(&missing_mold, surface).unwrap_err();
        let missing_mold_focused = store
            .mold_show_section(&missing_mold, &summary, surface)
            .unwrap_err();
        assert_eq!(missing_mold_focused.exit(), missing_mold_full.exit());
        assert_eq!(
            missing_mold_focused.to_string(),
            missing_mold_full.to_string()
        );

        let missing_project_mold = rid("nosuchproject-1");
        let missing_project_full = store.mold_show(&missing_project_mold, surface).unwrap_err();
        let missing_project_focused = store
            .mold_show_section(&missing_project_mold, &summary, surface)
            .unwrap_err();
        assert_eq!(missing_project_focused.exit(), missing_project_full.exit());
        assert_eq!(
            missing_project_focused.to_string(),
            missing_project_full.to_string()
        );
    }

    // Deleted mold: current focused read fails with the same tombstone error as
    // `mold_show` (even when asking for a missing section), while historical and
    // tombstone revisions stay readable.
    let deleted = store.mold_delete(&id, revision(9), None, None).unwrap();
    assert_eq!(deleted.revision, revision(10));

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let full_err = store.mold_show(&id, surface).unwrap_err();
        for name in [&summary, &missing] {
            let focused_err = store.mold_show_section(&id, name, surface).unwrap_err();
            assert_eq!(focused_err.exit(), full_err.exit());
            assert_eq!(focused_err.to_string(), full_err.to_string());
        }

        for rev in [revision(8), revision(10)] {
            let (rev_doc, _) = store.mold_show_revision(&id, rev, surface).unwrap();
            for name in [&summary, &empty, &transient, &missing] {
                let expected = full_section(&rev_doc, name);
                let actual = store.mold_show_section_revision(&id, rev, name, surface);
                match expected {
                    Some(content) => assert_eq!(actual.unwrap(), content),
                    None => assert_eq!(
                        actual.unwrap_err().to_string(),
                        StoreError::NotFound(format!("section {:?}", name.as_str())).to_string()
                    ),
                }
            }
        }
    }
}
