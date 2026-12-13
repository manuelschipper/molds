use super::*;

#[test]
fn standalone_batch_and_apply_writes_materialize_and_emit_the_same_changes() {
    let (mut store, project) = setup();
    let standalone = store
        .mold_create(&project, &mold_title("Original"), None, None, None)
        .unwrap()
        .id;
    let batched = store
        .mold_create(&project, &mold_title("Original"), None, None, None)
        .unwrap()
        .id;
    let applied = store
        .mold_create(&project, &mold_title("Original"), None, None, None)
        .unwrap()
        .id;

    store
        .section_set(
            &rid(&standalone),
            &section_name("notes"),
            "\r\nfirst\r\n",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_append(
            &rid(&standalone),
            &section_name("notes"),
            "\nsecond\n",
            None,
            None,
            None,
        )
        .unwrap();
    store
        .fields_set(
            &rid(&standalone),
            BTreeMap::from([
                (field_key("priority"), serde_json::json!("high")),
                (field_key("metadata"), serde_json::json!({"ready": true})),
            ]),
            revision(3),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .title_set(
            &rid(&standalone),
            &mold_title("Retitled"),
            revision(4),
            false,
            None,
            None,
        )
        .unwrap();

    store
        .batch_write(
            &project,
            vec![
                BatchOperation::SectionSet {
                    id: mold_ref(&batched),
                    section: section_name("notes"),
                    content: "\r\nfirst\r\n".to_string(),
                    base_revision: Some(revision(1)),
                },
                BatchOperation::SectionAppend {
                    id: mold_ref(&batched),
                    section: section_name("notes"),
                    content: "\nsecond\n".to_string(),
                    base_revision: Some(revision(1)),
                },
                BatchOperation::FieldSet {
                    id: mold_ref(&batched),
                    key: field_key("priority"),
                    value: serde_json::json!("high"),
                    base_revision: Some(revision(1)),
                },
                BatchOperation::FieldSet {
                    id: mold_ref(&batched),
                    key: field_key("metadata"),
                    value: serde_json::json!({"ready": true}),
                    base_revision: Some(revision(1)),
                },
                BatchOperation::TitleSet {
                    id: mold_ref(&batched),
                    title: mold_title("Retitled"),
                    base_revision: Some(revision(1)),
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();

    let standalone_doc = store
        .mold_show(&rid(&standalone), ReadSurface::PrivateTables)
        .unwrap()
        .0;
    let batched_doc = store
        .mold_show(&rid(&batched), ReadSurface::PrivateTables)
        .unwrap()
        .0;
    assert_eq!(standalone_doc.title, batched_doc.title);
    assert_eq!(standalone_doc.state, batched_doc.state);
    assert_eq!(standalone_doc.fields, batched_doc.fields);
    assert_eq!(standalone_doc.sections, batched_doc.sections);
    assert_eq!(standalone_doc.sections[0].content, "first\n\nsecond");
    assert_eq!(standalone_doc.revision, revision(5));
    assert_eq!(
        batched_doc.revision,
        revision(2),
        "batch transaction policy still persists all edits once"
    );

    let (mut target, meta) = store
        .mold_show(&rid(&applied), ReadSurface::PrivateTables)
        .unwrap();
    target.title = standalone_doc.title.clone();
    target.fields = standalone_doc.fields.clone();
    target.sections = standalone_doc.sections.clone();
    store
        .document_apply(
            &rid(&applied),
            &render_document(&target, &meta).unwrap(),
            None,
            None,
        )
        .unwrap();
    let applied_doc = store
        .mold_show(&rid(&applied), ReadSurface::PrivateTables)
        .unwrap()
        .0;
    assert_eq!(standalone_doc.title, applied_doc.title);
    assert_eq!(standalone_doc.fields, applied_doc.fields);
    assert_eq!(standalone_doc.sections, applied_doc.sections);

    // Every path emits one payload shape per event type: once `mold` and
    // `revision` are set aside, the three molds' events say the same thing.
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_events_match_schema(&events);
    let changes = |id: &str| {
        let mut changes = events
            .iter()
            .filter(|event| event.mold.as_deref() == Some(id) && event.event_type != "core.create")
            .map(|event| {
                let mut payload = event.payload.clone();
                let object = payload.as_object_mut().unwrap();
                assert_eq!(object.remove("mold"), Some(serde_json::json!(id)));
                assert!(object.remove("revision").is_some());
                (event.event_type.clone(), payload.to_string())
            })
            .collect::<Vec<_>>();
        changes.sort();
        changes
    };
    assert_eq!(changes(&standalone), changes(&batched));
    // Both append events carry the appended block as normalized, not the
    // whole section and not nothing.
    for id in [&standalone, &batched] {
        let append = events
            .iter()
            .find(|event| {
                event.mold.as_deref() == Some(id.as_str())
                    && event.event_type == "core.section_append"
            })
            .unwrap();
        assert_eq!(append.payload["content"], "second");
        assert_eq!(append.payload["content_bytes"], 6);
        assert_eq!(append.payload["truncated"], false);
    }
    let mut expected = changes(&standalone);
    expected.retain(|(event_type, _)| event_type != "core.section_append");
    // apply diffs against the final document, so its one section_set event
    // carries the whole section the standalone set and append built, and
    // names the one block storing it.
    let applied_set = events
        .iter()
        .find(|event| {
            event.mold.as_deref() == Some(applied.as_str())
                && event.event_type == "core.section_set"
        })
        .unwrap();
    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let applied_block = admin
        .query_one(
            "select content from api_v1.blocks where project = $1 and hash = $2",
            &[&project, &applied_set.payload["block"].as_str().unwrap()],
        )
        .unwrap()
        .get::<_, String>(0);
    assert_eq!(applied_block, "first\n\nsecond");
    for (event_type, payload) in &mut expected {
        if event_type == "core.section_set" {
            let mut value: serde_json::Value = serde_json::from_str(payload).unwrap();
            value["content"] = serde_json::json!("first\n\nsecond");
            value["content_bytes"] = serde_json::json!("first\n\nsecond".len());
            value["block"] = applied_set.payload["block"].clone();
            *payload = value.to_string();
        }
    }
    assert_eq!(changes(&applied), expected);

    // A blank append changes nothing on either path, not even by creating
    // the section it names.
    let blank = store
        .section_append(
            &rid(&standalone),
            &section_name("later"),
            "\r\n",
            None,
            None,
            None,
        )
        .unwrap();
    assert!(!blank.changed);
    let blank = store
        .batch_write(
            &project,
            vec![BatchOperation::SectionAppend {
                id: mold_ref(&batched),
                section: section_name("later"),
                content: "\r\n".to_string(),
                base_revision: Some(revision(2)),
            }],
            false,
            None,
            None,
        )
        .unwrap();
    assert!(!blank.writes[&batched].changed);
    assert_eq!(
        store
            .mold_show(&rid(&standalone), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .sections
            .len(),
        1
    );
    assert_eq!(
        store
            .mold_show(&rid(&standalone), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .sections,
        store
            .mold_show(&rid(&batched), ReadSurface::PrivateTables)
            .unwrap()
            .0
            .sections
    );
}
