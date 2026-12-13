use super::*;

#[test]
fn events_are_commit_ordered_with_cursor_tokens() {
    let (mut store, project) = setup();
    let id = store
        .mold_create(&project, &mold_title("Evented"), None, None, None)
        .unwrap()
        .id;
    store
        .section_set(
            &rid(&id),
            &section_name("Notes"),
            "hello",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .state_move(
            &rid(&id),
            &state_name("closed"),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();

    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let types: Vec<&str> = events
        .iter()
        .map(|event| event.event_type.as_str())
        .collect();
    assert_eq!(
        types,
        vec![
            "project.registered",
            "core.create",
            "core.section_set",
            "core.state"
        ]
    );
    // Ascending, gapless sequence values agree with their typed cursors.
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, index as i64 + 1);
        assert!(!event.cursor.epoch().is_empty(), "epoch present");
        assert_eq!(event.cursor.project(), project);
        assert_eq!(event.cursor.sequence(), event.seq);
    }
    assert_eq!(events[3].payload["from"], "open");
    assert_eq!(events[3].payload["to"], "closed");
}

#[test]
fn rotating_one_project_epoch_does_not_reset_other_projects() {
    let (mut store, project) = setup();
    let other = format!("{project}z");
    assert!(store.project_register(&other).unwrap().registered);
    let cursor = store
        .events_tail(&project, 10, ReadSurface::PrivateTables)
        .unwrap()[0]
        .cursor
        .clone();
    let other_cursor = store
        .events_tail(&other, 10, ReadSurface::PrivateTables)
        .unwrap()[0]
        .cursor
        .clone();
    assert_ne!(
        cursor.epoch(),
        other_cursor.epoch(),
        "each project starts with an independent epoch"
    );

    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    admin
        .execute(
            "update projects
             set stream_epoch = replace(gen_random_uuid()::text, '-', '')
             where name = $1",
            &[&project],
        )
        .unwrap();

    let reset = store
        .events_since(&project, &cursor, 10, ReadSurface::PrivateTables)
        .unwrap();
    assert!(reset.reset_required);
    assert!(!reset.has_more);
    assert_ne!(reset.start_cursor.epoch(), cursor.epoch());
    let unaffected = store
        .events_since(&other, &other_cursor, 10, ReadSurface::PrivateTables)
        .unwrap();
    assert!(!unaffected.reset_required);
    assert_eq!(unaffected.resume_cursor, other_cursor);
    assert!(!unaffected.has_more);
}

#[test]
fn event_cursors_are_scoped_and_resettable() {
    let (mut store, project) = setup();
    assert!(
        store
            .events_tail(&project, 0, ReadSurface::PrivateTables)
            .is_err()
    );
    assert!(
        store
            .events_tail(&project, 101, ReadSurface::PrivateTables)
            .is_err()
    );
    let start = store
        .events_tail(&project, 10, ReadSurface::PrivateTables)
        .unwrap()[0]
        .cursor
        .clone();
    store
        .mold_create(&project, &mold_title("After cursor"), None, None, None)
        .unwrap();
    let observed_type = ExtensionEventType::parse("ext.test.observed").unwrap();
    let emitted = store
        .events_emit(
            &project,
            &observed_type,
            serde_json::json!({ "value": 1 }),
            Some(&idempotency_key("emit-one")),
        )
        .unwrap();
    let replay = store
        .events_emit(
            &project,
            &observed_type,
            serde_json::json!({ "value": 1 }),
            Some(&idempotency_key("emit-one")),
        )
        .unwrap();
    assert!(replay.reused);
    assert_eq!(replay.cursor, emitted.cursor);
    // Emit keys have a namespace of their own. Under the key, another event
    // type is a different request and the same event from another actor is
    // the same request, as for every other write; a core write under the
    // same key is unaffected, so the ext role cannot take an app writer's key.
    let key = idempotency_key("emit-one");
    let other_type = ExtensionEventType::parse("ext.test.other").unwrap();
    let retyped = store
        .events_emit(
            &project,
            &other_type,
            serde_json::json!({ "value": 1 }),
            Some(&key),
        )
        .unwrap_err();
    assert!(matches!(retyped, StoreError::KeyMismatch), "{retyped:?}");
    let core = store
        .states_add(&project, None, "open", Some(&key))
        .unwrap();
    assert!(!core.reused);
    let relabeled = Store::connect(&url(), "another-actor")
        .unwrap()
        .events_emit(
            &project,
            &observed_type,
            serde_json::json!({ "value": 1 }),
            Some(&key),
        )
        .unwrap();
    assert!(relabeled.reused);
    // api_v1.emit's own rejection reason survives, not the driver's "db error".
    let empty_actor = Store::connect(&url(), "")
        .unwrap()
        .events_emit(&project, &observed_type, serde_json::json!({}), None)
        .unwrap_err();
    assert!(
        matches!(&empty_actor, StoreError::Invalid(message) if message.contains("actor")),
        "got {empty_actor:?}"
    );

    let page = store
        .events_since(&project, &start, 10, ReadSurface::PrivateTables)
        .unwrap();
    assert!(!page.reset_required);
    assert_eq!(
        page.events
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>(),
        vec!["core.create", "ext.test.observed"]
    );
    assert_eq!(page.resume_cursor, emitted.cursor);
    assert!(!page.has_more);
    let tail = store
        .events_tail(&project, 10, ReadSurface::PrivateTables)
        .unwrap();
    let resumed_create = &page.events[0];
    let tailed_create = tail
        .iter()
        .find(|event| event.seq == resumed_create.seq)
        .unwrap();
    assert_eq!(tailed_create.created_at, resumed_create.created_at);
    let wrong_project = EventCursor::new(start.epoch(), "other", start.sequence()).unwrap();
    assert!(
        store
            .events_since(&project, &wrong_project, 10, ReadSurface::PrivateTables)
            .is_err()
    );
    let obsolete = EventCursor::new("wrong", &project, 1).unwrap();
    let reset = store
        .events_since(&project, &obsolete, 10, ReadSurface::PrivateTables)
        .unwrap();
    assert!(reset.reset_required);
    assert!(!reset.has_more);
    assert_eq!(reset.start_cursor.sequence(), 0);
    assert_eq!(reset.resume_cursor.project(), project);
    let future = EventCursor::new(start.epoch(), &project, i64::MAX).unwrap();
    assert!(
        store
            .events_since(&project, &future, 10, ReadSurface::PrivateTables)
            .unwrap()
            .reset_required
    );

    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    admin
        .execute(
            "delete from events where project_id = (
                 select id from projects where name = $1
             ) and seq = 2",
            &[&project],
        )
        .unwrap();
    let missing = EventCursor::new(start.epoch(), &project, 2).unwrap();
    let impossible = store
        .events_since(&project, &missing, 10, ReadSurface::PrivateTables)
        .unwrap();
    assert!(impossible.reset_required);
}

#[test]
fn event_pages_report_forward_and_tail_completeness() {
    let (mut store, project) = setup();
    let page_type = ExtensionEventType::parse("ext.test.page").unwrap();
    for index in 0..105 {
        store
            .events_emit(
                &project,
                &page_type,
                serde_json::json!({"index": index}),
                None,
            )
            .unwrap();
    }

    let start = store
        .events_start_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();
    let first = store
        .events_since(&project, &start, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(first.events.len(), 100);
    assert!(first.has_more);
    assert!(!first.has_earlier);

    let second = store
        .events_since(
            &project,
            &first.resume_cursor,
            100,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(second.events.len(), 6);
    assert!(!second.has_more);
    assert!(second.has_earlier);
    let sequences = first
        .events
        .iter()
        .chain(&second.events)
        .map(|event| event.seq)
        .collect::<Vec<_>>();
    assert_eq!(sequences, (1..=106).collect::<Vec<_>>());

    let complete = store
        .events_since(
            &project,
            &second.resume_cursor,
            100,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(complete.events.is_empty());
    assert!(!complete.has_more);

    let caught_up_type = ExtensionEventType::parse("ext.test.after_caught_up").unwrap();
    store
        .events_emit(&project, &caught_up_type, serde_json::json!({}), None)
        .unwrap();
    let after_caught_up = store
        .events_since(
            &project,
            &complete.resume_cursor,
            100,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(after_caught_up.events.len(), 1);
    assert_eq!(
        after_caught_up.events[0].event_type,
        "ext.test.after_caught_up"
    );
    assert!(!after_caught_up.has_more);

    let tail = store
        .events_tail_page(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(tail.events.len(), 100);
    assert!(tail.has_earlier);
    assert!(!tail.has_more);
    let one = store
        .events_tail_page(&project, 1, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(one.events.len(), 1);
    assert!(one.has_earlier);
    assert!(!one.has_more);
    let followed = store
        .events_follow_cycle(
            &project,
            &start,
            1,
            std::time::Duration::from_millis(1),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(followed.events.len(), 1);
    assert!(followed.has_more);
    assert!(
        store
            .events_since(&project, &start, 101, ReadSurface::PrivateTables)
            .is_err()
    );

    let exact_project = format!("{project}e");
    assert!(store.project_register(&exact_project).unwrap().registered);
    let exact_page_type = ExtensionEventType::parse("ext.test.exact_page").unwrap();
    for index in 0..99 {
        store
            .events_emit(
                &exact_project,
                &exact_page_type,
                serde_json::json!({"index": index}),
                None,
            )
            .unwrap();
    }
    let exact_start = store
        .events_start_cursor(&exact_project, ReadSurface::PrivateTables)
        .unwrap();
    let exact = store
        .events_since(
            &exact_project,
            &exact_start,
            100,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(exact.events.len(), 100);
    assert!(!exact.has_more);
}

#[test]
fn event_has_more_uses_the_page_statement_snapshot() {
    let database_url = scratch_db(&format!("molds_event_page_snapshot_{}", std::process::id()));
    let project = "eventsnapshot";
    let mut store = Store::connect(&database_url, "tester").unwrap();
    store.schema_install().unwrap();
    assert!(store.project_register(project).unwrap().registered);
    let start = store
        .events_start_cursor(project, ReadSurface::PrivateTables)
        .unwrap();
    drop(store);

    // Hold the tail statement after its snapshot is fixed, then let the page
    // statement observe a later commit. The gate recognizes that statement by
    // its text, `select seq from ... order by seq desc limit 1` in `stream_tail`
    // (src/store/events.rs); if that is reworded, update the two matches
    // below, or this fails with "tail lookup did not reach the gate".
    let gate = 4_234_567_890_i64;
    let mut admin = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    admin
        .batch_execute(
            "alter table public.events rename to events_base;
             create function public.molds_test_tail_gate() returns boolean
             language plpgsql volatile as $$
             begin
                 if position('order by seq desc limit 1' in current_query()) > 0 then
                     perform pg_advisory_lock(4234567890);
                     perform pg_advisory_unlock(4234567890);
                 end if;
                 return true;
             end
             $$;
             create view public.events as
             select * from public.events_base where public.molds_test_tail_gate();",
        )
        .unwrap();
    admin
        .query_one("select pg_advisory_lock($1)", &[&gate])
        .unwrap();

    let reader_url = database_url.clone();
    let reader_start = start.clone();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut store = Store::connect(&reader_url, "reader").unwrap();
        sender
            .send(store.events_since(project, &reader_start, 1, ReadSurface::PrivateTables))
            .unwrap();
    });

    let mut observer = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let blocked: bool = observer
            .query_one(
                "select exists(
                     select 1 from pg_stat_activity
                     where datname = current_database()
                       and pid <> pg_backend_pid()
                       and query like '%order by seq desc limit 1%'
                       and wait_event = 'advisory'
                 )",
                &[],
            )
            .unwrap()
            .get(0);
        if blocked {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "tail lookup did not reach the gate"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let mut writer = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let mut transaction = writer.transaction().unwrap();
    let row = transaction
        .query_one(
            "update projects set next_event_seq = next_event_seq + 1
             where name = $1 returning id, next_event_seq - 1",
            &[&project],
        )
        .unwrap();
    let project_id: i32 = row.get(0);
    let seq: i64 = row.get(1);
    transaction
        .execute(
            "insert into events_base
             (project_id, seq, event_type, payload, actor, session_principal, created_at)
             values ($1, $2, 'ext.test.concurrent', '{}'::jsonb, 'writer', 'writer',
                     clock_timestamp())",
            &[&project_id, &seq],
        )
        .unwrap();
    transaction.commit().unwrap();
    admin
        .query_one("select pg_advisory_unlock($1)", &[&gate])
        .unwrap();

    let page = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap()
        .unwrap();
    reader.join().unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].seq, 1);
    assert!(page.has_more);
}

#[test]
fn emit_refuses_schema_digest_mismatch_without_inserting_event() {
    let gate_url = scratch_db(&format!("molds_emit_gate_{}", std::process::id()));
    let project = "emitgate";
    let mut store = Store::connect(&gate_url, "tester").unwrap();
    store.schema_install().unwrap();
    store.project_register(project).unwrap();

    let mut raw = postgres::Client::connect(&gate_url, postgres::NoTls).unwrap();
    raw.batch_execute("update molds_installation set schema_digest = 'sha256:' || repeat('0', 64)")
        .unwrap();

    let blocked_type = ExtensionEventType::parse("ext.test.blocked").unwrap();
    let error = store
        .events_emit(
            project,
            &blocked_type,
            serde_json::json!({"must": "not be inserted"}),
            None,
        )
        .unwrap_err();
    assert!(
        matches!(error, StoreError::SchemaIncompatible { .. }),
        "got {error:?}"
    );
    let inserted: i64 = raw
        .query_one(
            "select count(*) from events where event_type = 'ext.test.blocked'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(inserted, 0);
}

/// A type-filtered reader sees only its type, and every page's
/// `resume_cursor` covers the other types' events it skipped, so resuming
/// never rescans them; an empty page still moves the cursor.
#[test]
fn type_filtered_reads_return_one_type_and_resume_past_skipped_events() {
    let (mut store, project) = setup();
    let journal = ExtensionEventType::parse("ext.test.journal").unwrap();
    let other = ExtensionEventType::parse("ext.test.other").unwrap();
    let emit = |store: &mut Store, event_type: &ExtensionEventType| {
        store
            .events_emit(&project, event_type, serde_json::json!({}), None)
            .unwrap()
            .seq
    };
    let first_journal = emit(&mut store, &journal);
    let watched = rid(&store
        .mold_create(&project, &mold_title("Watched"), None, None, None)
        .unwrap()
        .id);
    let second_journal = emit(&mut store, &journal);
    store
        .mold_create(&project, &mold_title("Noisy"), None, None, None)
        .unwrap();
    store
        .title_set(
            &watched,
            &mold_title("Watched updated"),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    let tail = emit(&mut store, &other);
    let journal_filter = EventsFilter {
        mold_seq: None,
        event_type: Some(EventType::parse("ext.test.journal").unwrap()),
        section: None,
    };
    let seqs = |result: &molds_contract::results::EventsResult| {
        result
            .events
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>()
    };

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let start = store.events_start_cursor(&project, surface).unwrap();
        let replay = store
            .events_since_filtered(&project, &journal_filter, &start, 100, surface)
            .unwrap();
        assert_eq!(seqs(&replay), vec![first_journal, second_journal]);
        assert!(!replay.has_more);
        assert_eq!(replay.resume_cursor.sequence(), tail);

        // A full page that is not the last stops at its last event.
        let paged = store
            .events_since_filtered(&project, &journal_filter, &start, 1, surface)
            .unwrap();
        assert_eq!(seqs(&paged), vec![first_journal]);
        assert!(paged.has_more);
        assert_eq!(paged.resume_cursor.sequence(), first_journal);

        let recent = store
            .events_tail_page_filtered(&project, &journal_filter, 1, surface)
            .unwrap();
        assert_eq!(seqs(&recent), vec![second_journal]);
        assert!(recent.has_earlier);
        assert_eq!(recent.resume_cursor.sequence(), tail);
    }

    // Caught up, then only other types are written: the page is empty and
    // its cursor still moves to the new tail.
    let epoch = store
        .events_start_cursor(&project, ReadSurface::PrivateTables)
        .unwrap()
        .epoch()
        .to_string();
    let at_tail = EventCursor::new(&epoch, &project, tail).unwrap();
    let caught_up = store
        .events_since_filtered(
            &project,
            &journal_filter,
            &at_tail,
            100,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(caught_up.events.is_empty());
    assert_eq!(caught_up.resume_cursor.sequence(), tail);
    let new_tail = emit(&mut store, &other);
    let skipped = store
        .events_follow_cycle_filtered(
            &project,
            &journal_filter,
            &caught_up.resume_cursor,
            100,
            std::time::Duration::from_millis(1),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(skipped.events.is_empty());
    assert!(!skipped.reset_required);
    assert_eq!(skipped.resume_cursor.sequence(), new_tail);

    // Combined with a mold, both filters apply: the watched mold's title
    // change, not its creation or the other mold's events.
    let watched_titles = EventsFilter {
        mold_seq: Some(watched.seq()),
        event_type: Some(EventType::parse("core.title_set").unwrap()),
        section: None,
    };
    let start = store
        .events_start_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();
    let titles = store
        .events_since_filtered(
            &project,
            &watched_titles,
            &start,
            100,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(titles.events.len(), 1);
    assert_eq!(titles.events[0].event_type, "core.title_set");
    assert_eq!(titles.resume_cursor.sequence(), new_tail);
}

/// A section-filtered reader sees only the section events that wrote its
/// section name, in every mold, and each page's `resume_cursor` covers the
/// events it skipped. `--type` beside it narrows to one section event type;
/// any other type is refused.
#[test]
fn section_filtered_reads_return_one_sections_writes_and_resume_past_skipped_events() {
    let (mut store, project) = setup();
    let review = section_name("Review");
    let first = rid(&store
        .mold_create(&project, &mold_title("First"), None, None, None)
        .unwrap()
        .id);
    let second = rid(&store
        .mold_create(&project, &mold_title("Second"), None, None, None)
        .unwrap()
        .id);
    let written = store
        .section_set(
            &first,
            &review,
            "Looks right.\n",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    // Another section name, then a non-section event: both are skipped.
    let written = store
        .section_append(
            &first,
            &section_name("Notes"),
            "n\n",
            Some(written.revision),
            None,
            None,
        )
        .unwrap();
    store
        .section_append(&second, &review, "Second look.\n", None, None, None)
        .unwrap();
    store
        .title_set(
            &second,
            &mold_title("Second retitled"),
            revision(2),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_remove(&first, &review, written.revision, false, None, None)
        .unwrap();
    let noise = ExtensionEventType::parse("ext.test.noise").unwrap();
    let tail = store
        .events_emit(&project, &noise, serde_json::json!({}), None)
        .unwrap()
        .seq;
    let review_filter = EventsFilter {
        mold_seq: None,
        event_type: None,
        section: Some(review.clone()),
    };
    let written_by = |result: &molds_contract::results::EventsResult| {
        result
            .events
            .iter()
            .map(|event| {
                assert_eq!(event.payload["section"], "Review", "{event:?}");
                (event.event_type.clone(), event.mold.clone().unwrap())
            })
            .collect::<Vec<_>>()
    };
    let expected = vec![
        ("core.section_set".to_string(), first.to_string()),
        ("core.section_append".to_string(), second.to_string()),
        ("core.section_remove".to_string(), first.to_string()),
    ];

    for surface in [ReadSurface::PrivateTables, ReadSurface::ApiV1] {
        let start = store.events_start_cursor(&project, surface).unwrap();
        let replay = store
            .events_since_filtered(&project, &review_filter, &start, 100, surface)
            .unwrap();
        assert_eq!(written_by(&replay), expected);
        assert!(!replay.has_more);
        assert_eq!(replay.resume_cursor.sequence(), tail);

        // A full page that is not the last stops at its last event.
        let paged = store
            .events_since_filtered(&project, &review_filter, &start, 1, surface)
            .unwrap();
        assert_eq!(written_by(&paged), expected[..1]);
        assert!(paged.has_more);
        assert_eq!(paged.resume_cursor, paged.events[0].cursor);

        let recent = store
            .events_tail_page_filtered(&project, &review_filter, 1, surface)
            .unwrap();
        assert_eq!(written_by(&recent), expected[2..]);
        assert!(recent.has_earlier);
        assert_eq!(recent.resume_cursor.sequence(), tail);
    }

    // Caught up, then only other events are written: the follow page is
    // empty and its cursor still moves to the new tail.
    let epoch = store
        .events_start_cursor(&project, ReadSurface::PrivateTables)
        .unwrap()
        .epoch()
        .to_string();
    let at_tail = EventCursor::new(&epoch, &project, tail).unwrap();
    let new_tail = store
        .events_emit(&project, &noise, serde_json::json!({}), None)
        .unwrap()
        .seq;
    let skipped = store
        .events_follow_cycle_filtered(
            &project,
            &review_filter,
            &at_tail,
            100,
            std::time::Duration::from_millis(1),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(skipped.events.is_empty());
    assert!(!skipped.reset_required);
    assert_eq!(skipped.resume_cursor.sequence(), new_tail);

    // With a mold and with a section event type, every filter applies.
    let start = store
        .events_start_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();
    let read = |store: &mut Store, mold_seq, event_type: &str| {
        let filter = EventsFilter {
            mold_seq,
            event_type: (!event_type.is_empty()).then(|| EventType::parse(event_type).unwrap()),
            section: Some(review.clone()),
        };
        store.events_since_filtered(&project, &filter, &start, 100, ReadSurface::PrivateTables)
    };
    let first_review = read(&mut store, Some(first.seq()), "").unwrap();
    assert_eq!(
        written_by(&first_review),
        vec![expected[0].clone(), expected[2].clone()]
    );
    let appends = read(&mut store, None, "core.section_append").unwrap();
    assert_eq!(written_by(&appends), expected[1..2]);
    assert_eq!(appends.resume_cursor.sequence(), new_tail);
    let refused = read(&mut store, None, "core.title_set").unwrap_err();
    assert!(matches!(refused, StoreError::Invalid(_)), "{refused:?}");
}
