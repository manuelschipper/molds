use super::*;

#[test]
fn create_show_roundtrip_through_grammar() {
    let (mut store, project) = setup();
    let created = store
        .mold_create(&project, &mold_title("First mold"), None, None, None)
        .expect("create");
    assert_eq!(created.id, format!("{project}-1"));
    assert_eq!(created.revision, revision(1));
    assert!(created.changed);
    assert!(!created.reused);

    let (doc, meta) = store
        .mold_show(&rid(&created.id), ReadSurface::PrivateTables)
        .expect("show");
    assert_eq!(doc.title, "First mold");
    assert_eq!(doc.state, "open", "default seed state");
    assert_eq!(doc.revision, revision(1));
    assert_eq!(meta.id, created.id);
    assert_eq!(meta.actor, "tester");

    // The store's materialized output must round-trip the grammar.
    let rendered = render_document(&doc, &meta).expect("render");
    assert_eq!(parse_document(&rendered).unwrap(), doc);
}

#[test]
fn idempotent_create_replays_and_key_mismatch_fails() {
    let (mut store, project) = setup();
    let first = store
        .mold_create(
            &project,
            &mold_title("Once"),
            None,
            None,
            Some(&idempotency_key("job-42")),
        )
        .expect("create");
    assert!(!first.reused);

    let replay = store
        .mold_create(
            &project,
            &mold_title("Once"),
            None,
            None,
            Some(&idempotency_key("job-42")),
        )
        .expect("replay");
    assert!(replay.reused);
    assert!(replay.changed);
    assert_eq!(replay.revision, first.revision);
    assert_eq!(replay.id, first.id);

    // Same key, materially different request: loud failure.
    let err = store
        .mold_create(
            &project,
            &mold_title("Different title"),
            None,
            None,
            Some(&idempotency_key("job-42")),
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::KeyMismatch));
    assert_eq!(err.exit(), Exit::KeyMismatch);

    // Keys are scoped to a project: the same key and request elsewhere is a
    // fresh write there, not this project's receipt.
    let (_, other_project) = setup();
    let elsewhere = store
        .mold_create(
            &other_project,
            &mold_title("Once"),
            None,
            None,
            Some(&idempotency_key("job-42")),
        )
        .expect("create in a second project");
    assert!(!elsewhere.reused);
    assert_eq!(elsewhere.id, format!("{other_project}-1"));

    // A state the project does not define is caller input, not a database
    // failure, and nothing is written.
    let err = store
        .mold_create(
            &project,
            &mold_title("Nowhere"),
            None,
            Some(&state_name("undefined")),
            None,
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)), "got {err:?}");

    // The replay executed nothing: still exactly one mold.
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert!(
        events
            .iter()
            .all(|event| !event.session_principal.is_empty())
    );
    let creates = events
        .iter()
        .filter(|event| event.event_type == "core.create")
        .count();
    assert_eq!(creates, 1);
}
