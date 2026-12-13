use super::*;

#[test]
fn concurrent_writers_serialize_under_the_project_lock() {
    let (mut store, project) = setup();
    let threads: Vec<_> = (0..8)
        .map(|thread| {
            let url = url();
            let project = project.clone();
            std::thread::spawn(move || {
                let mut store = Store::connect(&url, &format!("w{thread}")).unwrap();
                for item in 0..5 {
                    store
                        .mold_create(
                            &project,
                            &mold_title(&format!("worker {thread} item {item}")),
                            None,
                            None,
                            None,
                        )
                        .unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }

    // 40 molds with distinct ascending seqs; the event stream is
    // gapless — sequence order equals visibility order.
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let creates = events
        .iter()
        .filter(|event| event.event_type == "core.create")
        .count();
    assert_eq!(creates, 40);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, index as i64 + 1, "gapless commit-ordered stream");
    }
    let last = store
        .mold_show(&rid(&format!("{project}-40")), ReadSurface::PrivateTables)
        .expect("all 40 molds exist");
    assert_eq!(last.0.revision, revision(1));
}

/// Advisory locks need no privilege and a writer can stop while holding one,
/// so a held project lock must cost other writers a bounded wait and a
/// retryable error, and `status` must be able to point at the holder. Most
/// writes take the lock shared, so a stalled shared holder must be reported
/// too, while the commit latch, held for an instant at the end of a write
/// that may have run long, must not be.
#[test]
fn a_held_project_lock_fails_writers_after_a_bounded_wait() {
    use molds_store::schema::{EVENT_LOCK_CLASS, LOCK_WAIT_TIMEOUT_MS, PROJECT_LOCK_CLASS};

    let (mut store, project) = setup();
    // Its transaction starts now and outlives the wait below.
    let mut latch_session = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut latch_txn = latch_session.transaction().unwrap();
    let project_id: i32 = latch_txn
        .query_one("select id from projects where name = $1", &[&project])
        .unwrap()
        .get(0);
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    holder
        .execute(
            "select pg_advisory_lock_shared($1, $2)",
            &[&PROJECT_LOCK_CLASS, &project_id],
        )
        .unwrap();
    latch_txn
        .execute(
            "select pg_advisory_xact_lock($1, $2)",
            &[&EVENT_LOCK_CLASS, &project_id],
        )
        .unwrap();

    // `events_emit` takes the project lock shared (compatible with `holder`),
    // then blocks on the commit latch `latch_txn` holds, sharing this wait so
    // its 55P03 -> `WriteLockBusy` mapping costs no extra timeout. Wait until
    // it is already queued on the latch before starting `mold_create`, or its
    // shared project-lock request would queue behind `mold_create`'s exclusive
    // request and wait a second full timeout once `mold_create` gives up.
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let emit_waiter = {
        let (url, project) = (url(), project.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "emit-waiter").unwrap().events_emit(
                &project,
                &ExtensionEventType::parse("ext.test.blocked").unwrap(),
                serde_json::json!({}),
                None,
            )
        })
    };
    let queue_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let waiting: bool = observer
            .query_one(
                "select exists (
                     select 1 from pg_locks
                     where locktype = 'advisory'
                       and classid = $1::oid and objid = $2::oid and not granted
                 )",
                &[&(EVENT_LOCK_CLASS as u32), &(project_id as u32)],
            )
            .unwrap()
            .get(0);
        if waiting {
            break;
        }
        assert!(
            std::time::Instant::now() < queue_deadline,
            "events_emit did not queue on the event latch"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // `create` takes the project lock exclusively, so a shared holder blocks it.
    let started = std::time::Instant::now();
    let error = store
        .mold_create(&project, &mold_title("Blocked"), None, None, None)
        .unwrap_err();
    assert!(matches!(error, StoreError::WriteLockBusy), "{error:?}");
    assert_eq!(error.exit(), Exit::Environment);
    assert!(started.elapsed() < Duration::from_millis(LOCK_WAIT_TIMEOUT_MS + 20_000));

    let emit_error = emit_waiter.join().unwrap().unwrap_err();
    assert!(
        matches!(emit_error, StoreError::WriteLockBusy),
        "{emit_error:?}"
    );
    assert_eq!(emit_error.exit(), Exit::Environment);

    // Sessions show their timing only to their own role; this observer and
    // the holders all connect as the test administrator.
    assert!(molds_store::write_lock_held(&mut observer).unwrap());

    drop(holder);
    assert!(!molds_store::write_lock_held(&mut observer).unwrap());
    latch_txn.commit().unwrap();

    store
        .mold_create(&project, &mold_title("Unblocked"), None, None, None)
        .unwrap();
    store
        .events_emit(
            &project,
            &ExtensionEventType::parse("ext.test.unblocked").unwrap(),
            serde_json::json!({}),
            None,
        )
        .unwrap();
}

/// A poller follows changes by passing `list --since` the newest change time
/// it has seen, which works only if a mold's change time is read after its
/// writer gets the project lock. A time from before the wait predates changes
/// the poller already saw, and the write would never be reported.
#[test]
fn a_write_that_waited_for_the_project_lock_is_stamped_after_the_wait() {
    use molds_store::schema::PROJECT_LOCK_CLASS;

    let (mut store, project) = setup();
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    holder
        .execute(
            "select pg_advisory_lock($1, id) from projects where name = $2",
            &[&PROJECT_LOCK_CLASS, &project],
        )
        .unwrap();
    let writer = {
        let (url, project) = (url(), project.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "waiter")
                .unwrap()
                .mold_create(&project, &mold_title("Queued"), None, None, None)
                .unwrap()
        })
    };
    // Release only once the writer is queued, and note the time of release.
    // A writer that ends or never queues must fail this test, not hang it.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !holder
        .query_one(
            "select exists(select 1 from pg_locks l join projects p on p.id = l.objid::bigint
              where p.name = $1 and l.locktype = 'advisory' and not l.granted)",
            &[&project],
        )
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(!writer.is_finished(), "the writer ended without queueing");
        assert!(
            std::time::Instant::now() < deadline,
            "the writer never queued"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let released: std::time::SystemTime = holder
        .query_one("select clock_timestamp()", &[])
        .unwrap()
        .get(0);
    drop(holder);
    let created = writer.join().unwrap();

    let page = store
        .molds_list(
            &project,
            None,
            None,
            Some(&released),
            None,
            10,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(page.molds.len(), 1, "{:?}", page.molds);
    assert!(page.molds[0].contains(&created.id));
}

/// A `list --since` poller resumes from the newest change time it has seen,
/// so a change stamped earlier than that is never reported. A change time
/// therefore never precedes the project's previous one, whatever the database
/// clock does: every writer records its change time as the project's last,
/// and the next holds its own to that. The backwards step is made here by
/// moving the project's last change time ahead of the clock.
#[test]
fn change_times_never_decrease_when_the_clock_steps_back() {
    let (mut store, project) = setup();
    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let stepped = ExtensionEventType::parse("ext.test.stepped").unwrap();

    // A core write, then an extension event, each move the last change time
    // up to their own event.
    for write in 0..2 {
        if write == 0 {
            store
                .mold_create(&project, &mold_title("Before the step"), None, None, None)
                .unwrap();
        } else {
            store
                .events_emit(&project, &stepped, serde_json::json!({}), None)
                .unwrap();
        }
        let recorded: bool = admin
            .query_one(
                "select p.last_change_at = (select e.created_at from events e
                                             where e.project_id = p.id
                                             order by e.seq desc limit 1)
                   from projects p where p.name = $1",
                &[&project],
            )
            .unwrap()
            .get(0);
        assert!(recorded, "write {write} left the last change time behind");
    }
    let last_change: std::time::SystemTime = admin
        .query_one(
            "update projects set last_change_at = clock_timestamp() + interval '1 hour'
              where name = $1 returning last_change_at",
            &[&project],
        )
        .unwrap()
        .get(0);

    let created = store
        .mold_create(&project, &mold_title("After the step"), None, None, None)
        .unwrap();
    store
        .events_emit(&project, &stepped, serde_json::json!({}), None)
        .unwrap();

    let page = store
        .molds_list(
            &project,
            None,
            None,
            Some(&last_change),
            None,
            10,
            false,
            &[],
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(page.molds.len(), 1, "{:?}", page.molds);
    assert!(page.molds[0].contains(&created.id));
    // The core write and the extension event both took the held time.
    let held: i64 = admin
        .query_one(
            "select count(*) from api_v1.events where project = $1 and created_at = $2",
            &[&project, &last_change],
        )
        .unwrap()
        .get(0);
    assert_eq!(held, 2);
}

#[test]
fn mold_scoped_pre_write_hooks_overlap_while_project_scoped_hooks_serialize() {
    use molds_contract::profiles::HookScope;

    let (mut store, project) = setup();
    let m1 = rid(&store
        .mold_create(&project, &mold_title("One"), None, None, None)
        .unwrap()
        .id);
    let m2 = rid(&store
        .mold_create(&project, &mold_title("Two"), None, None, None)
        .unwrap()
        .id);

    // Phase A: two `scope = "mold"` pre-write hooks on distinct molds enter at
    // the same time and release each other via a two-file barrier. If they
    // serialized, both would time out.
    let temp = tempfile::tempdir().unwrap();
    let entered_dir = temp.path().join("entered");
    fs::create_dir(&entered_dir).unwrap();
    let barrier_body = format!(
        r#"
touch '{0}/'"writer-$$"
i=0
while [ "$(ls -1 '{0}' | wc -l | tr -d ' ')" -lt 2 ]; do
  i=$((i + 1))
  test "$i" -lt 1000 || exit 9
  sleep 0.01
done
"#,
        entered_dir.display()
    );
    let mold_hook = hook(&temp, "10-barrier", &barrier_body).with_scope(HookScope::Mold);
    let mold_runner = HookRunner::from_phases(vec![mold_hook], Vec::new(), url(), url());

    let t1 = {
        let (url, id, runner) = (url(), m1.clone(), mold_runner.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "w1")
                .unwrap()
                .with_hooks(runner)
                .title_set(
                    &id,
                    &mold_title("One updated"),
                    revision(1),
                    false,
                    None,
                    None,
                )
                .unwrap()
        })
    };
    let t2 = {
        let (url, id, runner) = (url(), m2.clone(), mold_runner);
        std::thread::spawn(move || {
            Store::connect(&url, "w2")
                .unwrap()
                .with_hooks(runner)
                .title_set(
                    &id,
                    &mold_title("Two updated"),
                    revision(1),
                    false,
                    None,
                    None,
                )
                .unwrap()
        })
    };
    t1.join().unwrap();
    t2.join().unwrap();

    // Phase B: `scope = "project"` hooks serialize under the exclusive project
    // lock: writer 2 waits on the lock while writer 1 is parked in its hook.
    let entered = temp.path().join("project-entered");
    let release = temp.path().join("project-release");
    let park_body = format!(
        r#"
touch '{}'
i=0
while ! test -f '{}'; do
  i=$((i + 1)); test "$i" -lt 3000 || exit 9; sleep 0.01
done
"#,
        entered.display(),
        release.display()
    );
    let project_hook = hook(&temp, "20-park", &park_body).with_scope(HookScope::Project);
    let project_runner = HookRunner::from_phases(vec![project_hook], Vec::new(), url(), url());

    let p1 = {
        let (url, id, runner) = (url(), m1.clone(), project_runner.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "p1")
                .unwrap()
                .with_hooks(runner)
                .title_set(
                    &id,
                    &mold_title("One serial"),
                    revision(2),
                    false,
                    None,
                    None,
                )
                .unwrap()
        })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !entered.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "p1 never entered hook"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let waiter_name = format!("molds-proj-hook-{project}");
    let p2 = {
        let (url, id, runner) = (named_url(&waiter_name), m2.clone(), project_runner);
        std::thread::spawn(move || {
            Store::connect(&url, "p2")
                .unwrap()
                .with_hooks(runner)
                .title_set(
                    &id,
                    &mold_title("Two serial"),
                    revision(2),
                    false,
                    None,
                    None,
                )
                .unwrap()
        })
    };
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !observer
        .query_one(
            "select exists(select from pg_stat_activity
                           where wait_event_type = 'Lock' and application_name = $1)",
            &[&waiter_name],
        )
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(
            std::time::Instant::now() < wait_deadline,
            "p2 did not block on the exclusive project lock"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!p2.is_finished(), "p2 must wait behind project-scoped hook");
    fs::write(&release, b"").unwrap();
    p1.join().unwrap();
    p2.join().unwrap();

    // Events remain gapless and timestamps never decrease.
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, index as i64 + 1);
        if index > 0 {
            assert!(event.created_at >= events[index - 1].created_at);
        }
    }
}

#[test]
fn concurrent_opposing_batches_and_edges_do_not_deadlock() {
    let (mut store, project) = setup();
    let ids: Vec<MoldId> = (1..=4)
        .map(|i| {
            rid(&store
                .mold_create(
                    &project,
                    &mold_title(&format!("Mold {i}")),
                    None,
                    None,
                    None,
                )
                .unwrap()
                .id)
        })
        .collect();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|thread| {
            let (url, project, ids, barrier) =
                (url(), project.clone(), ids.clone(), barrier.clone());
            std::thread::spawn(move || {
                let mut store = Store::connect(&url, &format!("edge-w{thread}")).unwrap();
                let reverse = thread % 2 == 1;
                barrier.wait();
                for iter in 0..8 {
                    let (a, b) = if reverse {
                        (&ids[3], &ids[0])
                    } else {
                        (&ids[0], &ids[3])
                    };
                    let (c, d) = if reverse {
                        (&ids[2], &ids[1])
                    } else {
                        (&ids[1], &ids[2])
                    };
                    let ops = vec![
                        BatchOperation::SectionAppend {
                            id: MoldRef::Id(a.clone()),
                            section: section_name("log"),
                            content: format!("t{thread}-i{iter}\n"),
                            base_revision: None,
                        },
                        BatchOperation::SectionAppend {
                            id: MoldRef::Id(b.clone()),
                            section: section_name("log"),
                            content: format!("t{thread}-i{iter}\n"),
                            base_revision: None,
                        },
                        BatchOperation::EdgeAdd {
                            from: MoldRef::Id(c.clone()),
                            edge_type: edge_type("relates_to"),
                            to: MoldRef::Id(d.clone()),
                            base_revision: None,
                        },
                        BatchOperation::EdgeRemove {
                            from: MoldRef::Id(c.clone()),
                            edge_type: edge_type("relates_to"),
                            to: MoldRef::Id(d.clone()),
                            base_revision: None,
                        },
                    ];
                    store.batch_write(&project, ops, false, None, None).unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }

    let mut cursor = store
        .events_start_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();
    let mut events = Vec::new();
    loop {
        let page = store
            .events_since(&project, &cursor, 100, ReadSurface::PrivateTables)
            .unwrap();
        events.extend(page.events);
        cursor = page.resume_cursor;
        if !page.has_more {
            break;
        }
    }
    assert!(
        events.len() > 100,
        "expected >100 events, got {}",
        events.len()
    );
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq, index as i64 + 1, "gapless event stream");
        if index > 0 {
            assert!(
                event.created_at >= events[index - 1].created_at,
                "monotonic event timestamps"
            );
        }
    }
}

#[test]
fn concurrent_idempotency_key_under_shared_lock_commits_once() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Idempotent"), None, None, None)
        .unwrap()
        .id);
    let key = IdempotencyKey::parse("shared-lock-race-key").unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
    let threads: Vec<_> = (0..16)
        .map(|thread| {
            let (url, id, key, barrier) = (url(), id.clone(), key.clone(), barrier.clone());
            std::thread::spawn(move || {
                let mut store = Store::connect(&url, &format!("idem-{thread}")).unwrap();
                barrier.wait();
                let mut fields = BTreeMap::new();
                fields.insert(field_key("owner"), serde_json::json!("swarm"));
                store
                    .fields_set(&id, fields, revision(1), false, Some(&key), None)
                    .unwrap()
            })
        })
        .collect();
    let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    let fresh = results.iter().filter(|r| !r.reused).count();
    let reused = results.iter().filter(|r| r.reused).count();
    assert_eq!(fresh, 1, "exactly one caller commits");
    assert_eq!(reused, 15, "all other callers replay");
    for result in &results {
        assert_eq!(result.revision, revision(2));
    }

    let doc = store.mold_show(&id, ReadSurface::PrivateTables).unwrap().0;
    assert_eq!(doc.revision, revision(2));
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let field_sets = events
        .iter()
        .filter(|e| e.event_type == "core.field_set")
        .count();
    assert_eq!(field_sets, 1);
}

#[test]
fn concurrent_identical_section_blocks_in_opposite_order_do_not_deadlock() {
    let (mut store, project) = setup();
    let ids: Vec<MoldId> = (0..8)
        .map(|i| {
            rid(&store
                .mold_create(
                    &project,
                    &mold_title(&format!("Block {i}")),
                    None,
                    None,
                    None,
                )
                .unwrap()
                .id)
        })
        .collect();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = ids
        .into_iter()
        .enumerate()
        .map(|(thread, id)| {
            let (url, project, barrier) = (url(), project.clone(), barrier.clone());
            std::thread::spawn(move || {
                let mut store = Store::connect(&url, &format!("blk-{thread}")).unwrap();
                let reverse = thread % 2 == 1;
                barrier.wait();
                for iter in 0..8 {
                    let alpha = format!("shared-alpha-{iter}\n");
                    let beta = format!("shared-beta-{iter}\n");
                    let (first, second) = if reverse {
                        (beta, alpha)
                    } else {
                        (alpha, beta)
                    };
                    let ops = vec![
                        BatchOperation::SectionAppend {
                            id: MoldRef::Id(id.clone()),
                            section: section_name("s1"),
                            content: first,
                            base_revision: None,
                        },
                        BatchOperation::SectionAppend {
                            id: MoldRef::Id(id.clone()),
                            section: section_name("s2"),
                            content: second,
                            base_revision: None,
                        },
                    ];
                    store.batch_write(&project, ops, false, None, None).unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
}

/// Two writes store the same new block, but only one also stages the block
/// it follows: the other mold's section already ends there. Blocks are
/// inserted in one global order whatever ancestry a write staged, so this
/// interleaving, which deadlocked when the order came from the chain depth
/// each write could see, commits both writes.
#[test]
fn shared_block_with_different_staged_ancestry_does_not_deadlock() {
    let (mut store, project) = setup();
    let mut create = |title: &str| {
        rid(&store
            .mold_create(&project, &mold_title(title), None, None, None)
            .unwrap()
            .id)
    };
    let (staging, extending) = (create("Stages parent"), create("Extends parent"));
    // An append to an empty section starts its chain with a root block.
    let append = |id: &MoldId, section: &str, content: &str| BatchOperation::SectionAppend {
        id: MoldRef::Id(id.clone()),
        section: section_name(section),
        content: content.to_string(),
        base_revision: None,
    };
    // Both logs start with the same block; only `extending` already holds
    // the parent block `p` after it.
    store
        .batch_write(
            &project,
            vec![
                append(&staging, "log", "h"),
                append(&extending, "log", "h"),
                append(&extending, "log", "p"),
            ],
            false,
            None,
            None,
        )
        .unwrap();

    // Pick contents whose block hashes order shared < held < later, so the
    // old depth order had `staging` insert `later` before `shared` and
    // `extending` insert `shared` before `later`.
    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut block_hash = |prev: Option<&str>, content: &str| -> String {
        admin
            .query_one(
                "select molds_internal.sha256(coalesce($1, '') || E'\\n' || $2)",
                &[&prev, &content],
            )
            .unwrap()
            .get(0)
    };
    let parent = block_hash(None, "h");
    let parent = block_hash(Some(&parent), "p");
    let pick = |stem: &str, accept: &mut dyn FnMut(&str) -> bool| {
        (0..)
            .map(|i| format!("{stem}-{i}"))
            .find(|content| accept(content))
            .unwrap()
    };
    let shared = pick("shared", &mut |c| {
        block_hash(Some(&parent), c).as_str() < "sha256:8"
    });
    let shared_hash = block_hash(Some(&parent), &shared);
    let held = pick("held", &mut |c| {
        let hash = block_hash(None, c);
        hash > shared_hash && hash.as_str() < "sha256:c"
    });
    let held_hash = block_hash(None, &held);
    let later = pick("later", &mut |c| block_hash(None, c) > held_hash);

    // Hold `held` uncommitted so `extending` stops after inserting `shared`.
    let mut blocker = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut blocker = blocker.transaction().unwrap();
    blocker
        .execute(
            "insert into blocks (project_id, hash, prev, content)
             values ((select id from projects where name = $1), $2, null, $3)",
            &[&project, &held_hash, &held],
        )
        .unwrap();
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut spawn_waiting_write = |name: &str, ops: Vec<BatchOperation>| {
        let application_name = format!("molds-{name}-{project}");
        let (url, project) = (named_url(&application_name), project.clone());
        let write = std::thread::spawn(move || {
            Store::connect(&url, "writer")
                .unwrap()
                .batch_write(&project, ops, false, None, None)
                .map(|_| ())
                .map_err(|error| error.to_string())
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !observer
            .query_one(
                "select exists(select from pg_stat_activity
                               where wait_event_type = 'Lock' and application_name = $1)",
                &[&application_name],
            )
            .unwrap()
            .get::<_, bool>(0)
        {
            assert!(
                std::time::Instant::now() < deadline,
                "{name} never waited on a block lock"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        write
    };
    let extend = spawn_waiting_write(
        "extend",
        vec![
            append(&extending, "log", &shared),
            append(&extending, "held", &held),
            append(&extending, "later", &later),
        ],
    );
    // `staging` waits on `shared`, which `extending` holds.
    let stage = spawn_waiting_write(
        "stage",
        vec![
            append(&staging, "log", "p"),
            append(&staging, "log", &shared),
            append(&staging, "later", &later),
        ],
    );
    blocker.rollback().unwrap();
    assert_eq!(
        [extend.join().unwrap(), stage.join().unwrap()],
        [Ok(()), Ok(())]
    );

    let log = |store: &mut Store, id: &MoldId| {
        let doc = store.mold_show(id, ReadSurface::PrivateTables).unwrap().0;
        let section = doc.sections.into_iter().find(|s| s.name == "log").unwrap();
        section.content
    };
    let expected = format!("h\n\np\n\n{shared}");
    assert_eq!(log(&mut store, &staging), expected);
    assert_eq!(log(&mut store, &extending), expected);
}

#[test]
fn delete_with_edge_remove_project_hook_serializes_exclusively() {
    use molds_contract::profiles::{HookFilter, HookScope};

    let (mut store, project) = setup();
    let from = rid(&store
        .mold_create(&project, &mold_title("From"), None, None, None)
        .unwrap()
        .id);
    let to = rid(&store
        .mold_create(&project, &mold_title("To"), None, None, None)
        .unwrap()
        .id);
    let unrelated = rid(&store
        .mold_create(&project, &mold_title("Unrelated"), None, None, None)
        .unwrap()
        .id);
    store
        .edge_add(&from, &edge_type("blocks"), &to, None, None, None)
        .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let entered = temp.path().join("edge-remove-entered");
    let release = temp.path().join("edge-remove-release");
    let park_body = format!(
        r#"
touch '{}'
i=0
while ! test -f '{}'; do
  i=$((i + 1)); test "$i" -lt 3000 || exit 9; sleep 0.01
done
"#,
        entered.display(),
        release.display()
    );
    let hook = hook(&temp, "10-edge-remove-project", &park_body)
        .with_scope(HookScope::Project)
        .with_filter(Some(HookFilter {
            ops: Some(vec!["edge_remove".to_string()]),
            types: None,
            to_states: None,
        }));
    let runner = HookRunner::from_phases(vec![hook], Vec::new(), url(), url());

    let deleter = {
        let (url, id, runner) = (url(), from.clone(), runner.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "deleter")
                .unwrap()
                .with_hooks(runner)
                .mold_delete(&id, revision(2), None, None)
                .unwrap()
        })
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !entered.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "delete hook never started"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Because `delete` stages `edge_remove` and the matching hook is project-scoped,
    // an unrelated write must wait on the exclusive project lock until delete finishes.
    let waiter_name = format!("molds-del-hook-{project}");
    let concurrent = {
        let (url, id, runner) = (named_url(&waiter_name), unrelated.clone(), runner);
        std::thread::spawn(move || {
            Store::connect(&url, "concurrent")
                .unwrap()
                .with_hooks(runner)
                .title_set(
                    &id,
                    &mold_title("Unrelated updated"),
                    revision(1),
                    false,
                    None,
                    None,
                )
                .unwrap()
        })
    };
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !observer
        .query_one(
            "select exists(select from pg_stat_activity
                           where wait_event_type = 'Lock' and application_name = $1)",
            &[&waiter_name],
        )
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(
            std::time::Instant::now() < wait_deadline,
            "unrelated write did not block behind delete's exclusive edge_remove hook"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!concurrent.is_finished());
    fs::write(&release, b"").unwrap();
    deleter.join().unwrap();
    concurrent.join().unwrap();
}
