use super::*;

#[test]
fn lease_claim_beat_release_and_replays() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Lease me"), None, None, None)
        .unwrap()
        .id);
    let note = LeaseNote::parse("runner pid 4242 on build-3").unwrap();

    let claim = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            Some(&note),
            Some(&idempotency_key("claim-a")),
        )
        .unwrap();
    assert_eq!(claim.claimed_revision, revision(1));
    assert_eq!(claim.purpose, "runner.build");
    let replay = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            Some(&note),
            Some(&idempotency_key("claim-a")),
        )
        .unwrap();
    assert!(replay.reused);
    assert_eq!(replay.token, claim.token);
    assert_eq!(replay.deadline, claim.deadline, "replay never renews");
    assert!(claim.live && replay.live);
    assert_eq!(replay.note.as_deref(), Some(note.as_str()));
    let err = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            Some(&LeaseNote::parse("another note").unwrap()),
            Some(&idempotency_key("claim-a")),
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::KeyMismatch), "got {err:?}");
    // The key replays the token only to the actor that claimed with it:
    // another worker reusing a task-derived key must not receive the lease.
    let err = Store::connect(&url(), "another-worker")
        .unwrap()
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            Some(&note),
            Some(&idempotency_key("claim-a")),
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::KeyMismatch), "got {err:?}");

    let err = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            None,
            Some(&idempotency_key("claim-held")),
        )
        .unwrap_err();
    assert!(
        matches!(&err, StoreError::LeaseHeld { holder, deadline, note: held_note }
            if holder == "tester" && *deadline == claim.deadline
                && held_note.as_deref() == Some(note.as_str())),
        "got {err:?}"
    );
    assert_eq!(err.exit(), Exit::LeaseHeld);

    let beat = store.lease_beat(&claim.token).unwrap();
    assert_eq!(beat.ttl_seconds, lease_ttl(60));
    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let listed: Option<String> = admin
        .query_one(
            "select note from api_v1.leases where project = $1",
            &[&project],
        )
        .unwrap()
        .get(0);
    assert_eq!(
        listed.as_deref(),
        Some(note.as_str()),
        "beat keeps the note"
    );
    assert!(
        !store
            .lease_release(&claim.token, Some(&idempotency_key("release-a")))
            .unwrap()
            .reused
    );

    let replacement = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            None,
            Some(&idempotency_key("claim-b")),
        )
        .unwrap();
    assert_ne!(replacement.token, claim.token);
    assert!(
        store
            .lease_release(&claim.token, Some(&idempotency_key("release-a")))
            .unwrap()
            .reused
    );
    store
        .lease_beat(&replacement.token)
        .expect("release replay must not delete the replacement lease");

    // A claim replayed after its lease is gone still returns the original
    // token, marked dead so a caller resolving an uncertain claim does not
    // take it for a held lease.
    let dead = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            Some(&note),
            Some(&idempotency_key("claim-a")),
        )
        .unwrap();
    assert_eq!(dead.token, claim.token);
    assert!(dead.reused && !dead.live);
    assert_eq!(dead.note.as_deref(), Some(note.as_str()));

    // A receipt that no longer decodes fails loudly instead of replaying a
    // lease without its token.
    admin
        .execute(
            "update idempotency_keys set result = result - 'token'
             where key = 'claim-a'
               and project_id = (select id from projects where name = $1)",
            &[&project],
        )
        .unwrap();
    let err = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            Some(&note),
            Some(&idempotency_key("claim-a")),
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Environment(_)), "got {err:?}");
}

#[test]
fn expired_lease_is_reclaimed_and_old_token_is_fenced() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("ABA"), None, None, None)
        .unwrap()
        .id);
    let old = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(1),
            Some(&LeaseNote::parse("first holder").unwrap()),
            Some(&idempotency_key("aba-a")),
        )
        .unwrap();
    let completed = store
        .section_set(
            &id,
            &section_name("Result"),
            "first",
            revision(1),
            false,
            Some(&idempotency_key("aba-result")),
            Some(&old.token),
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1_100));

    let completed_replay = store
        .section_set(
            &id,
            &section_name("Result"),
            "first",
            revision(1),
            false,
            Some(&idempotency_key("aba-result")),
            Some(&old.token),
        )
        .expect("idempotency lookup precedes stale lease and CAS checks");
    assert_eq!(completed_replay.revision, completed.revision);
    assert!(completed_replay.reused);

    let replay = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(1),
            Some(&LeaseNote::parse("first holder").unwrap()),
            Some(&idempotency_key("aba-a")),
        )
        .unwrap();
    assert_eq!(replay.token, old.token);
    assert_eq!(
        replay.deadline, old.deadline,
        "replay must not renew expiry"
    );
    assert!(matches!(
        store.lease_beat(&old.token),
        Err(StoreError::LeaseStale)
    ));

    let current = store
        .lease_claim(
            &id,
            Some("runner.build"),
            lease_ttl(60),
            None,
            Some(&idempotency_key("aba-b")),
        )
        .unwrap();
    assert_ne!(current.token, old.token);
    let held = store
        .lease_claim(&id, Some("runner.build"), lease_ttl(60), None, None)
        .unwrap_err();
    assert!(
        matches!(held, StoreError::LeaseHeld { note: None, .. }),
        "a reclaim must not keep the expired holder's note: {held:?}"
    );
    let err = store
        .section_set(
            &id,
            &section_name("Result"),
            "stale",
            revision(2),
            false,
            None,
            Some(&old.token),
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::LeaseStale));
    assert_eq!(err.exit(), Exit::LeaseStale);

    store
        .section_set(
            &id,
            &section_name("Result"),
            "current",
            revision(2),
            false,
            None,
            Some(&current.token),
        )
        .expect("current holder may write");
    assert_eq!(
        store
            .mold_show(&id, ReadSurface::PrivateTables)
            .unwrap()
            .0
            .sections[0]
            .content,
        "current"
    );
}

#[test]
fn asserted_lease_is_bound_to_its_mold() {
    let (mut store, project) = setup();
    let leased = rid(&store
        .mold_create(&project, &mold_title("Leased"), None, None, None)
        .unwrap()
        .id);
    let other = rid(&store
        .mold_create(&project, &mold_title("Other"), None, None, None)
        .unwrap()
        .id);
    let claim = store
        .lease_claim(&leased, Some("runner.build"), lease_ttl(60), None, None)
        .unwrap();

    let error = store
        .title_set(
            &other,
            &mold_title("Must not change"),
            revision(1),
            false,
            None,
            Some(&claim.token),
        )
        .unwrap_err();
    assert!(matches!(error, StoreError::LeaseStale));
    assert_eq!(
        store
            .mold_show(&other, ReadSurface::PrivateTables)
            .unwrap()
            .0
            .title,
        "Other"
    );
}

/// A pre-write hook that creates the first returned file, then parks until
/// the second exists, vetoing its write if that never happens.
fn parking_hook(temp: &tempfile::TempDir) -> (HookRunner, std::path::PathBuf, std::path::PathBuf) {
    let entered = temp.path().join("entered");
    let release = temp.path().join("release");
    let body = format!(
        r#"
input=$(cat)
case "$input" in
  *'"phase":"pre_write"'*)
    : > '{}'
    i=0
    while ! test -f '{}'; do
      i=$((i + 1)); test "$i" -lt 3000 || exit 9; sleep 0.01
    done ;;
esac
"#,
        entered.display(),
        release.display()
    );
    let config = HookRunner::new(vec![hook(temp, "10-park", &body)], url());
    (config, entered, release)
}

fn wait_for_file(path: &std::path::Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "{} was never created",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The lease is asserted before the pre-write hooks and again before commit.
/// A hook can outlast the lease, and only the second assertion keeps a holder
/// that lost it meanwhile from committing.
#[test]
fn a_lease_that_expires_during_a_pre_write_hook_refuses_the_commit() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Before"), None, None, None)
        .unwrap()
        .id);
    let claim = store
        .lease_claim(&id, Some("runner.build"), lease_ttl(60), None, None)
        .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let (config, entered, release) = parking_hook(&temp);
    let worker_id = id.clone();
    let worker_token = claim.token.clone();
    let worker = std::thread::spawn(move || {
        let mut store = Store::connect(&url(), "lease-worker")
            .unwrap()
            .with_hooks(config);
        store.title_set(
            &worker_id,
            &mold_title("After"),
            revision(1),
            false,
            None,
            Some(&worker_token),
        )
    });
    wait_for_file(&entered);
    postgres::Client::connect(&url(), postgres::NoTls)
        .unwrap()
        .execute(
            "update leases set deadline = clock_timestamp() - interval '1 second'
             where token = $1::text::uuid",
            &[&claim.token],
        )
        .unwrap();
    fs::write(&release, b"").unwrap();

    let error = worker.join().unwrap().unwrap_err();
    assert!(matches!(error, StoreError::LeaseStale), "got {error:?}");
    let document = store.mold_show(&id, ReadSurface::PrivateTables).unwrap().0;
    assert_eq!(document.title, "Before");
    assert_eq!(document.revision, revision(1));
}

/// Block until the connection named `application_name` waits on a lock.
fn wait_for_lock_wait(observer: &mut postgres::Client, application_name: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let waiting: bool = observer
            .query_one(
                "select exists(select from pg_stat_activity
                               where wait_event_type = 'Lock' and application_name = $1)",
                &[&application_name],
            )
            .unwrap()
            .get(0);
        if waiting {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{application_name} did not reach a lock wait"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn lease_beat_completes_during_a_create_hook() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Held"), None, None, None)
        .unwrap()
        .id);
    let claim = store
        .lease_claim(&id, Some("runner.build"), lease_ttl(60), None, None)
        .unwrap();

    // A create allocates its mold number on the projects row and holds
    // the project lock before its pre-write hook runs.
    let temp = tempfile::tempdir().unwrap();
    let (config, entered, release) = parking_hook(&temp);
    let creator_project = project.clone();
    let creator = std::thread::spawn(move || {
        let mut store = Store::connect(&url(), "creator")
            .unwrap()
            .with_hooks(config);
        store.mold_create(&creator_project, &mold_title("Slow"), None, None, None)
    });
    wait_for_file(&entered);

    let beat = store.lease_beat(&claim.token).unwrap();
    assert!(beat.deadline > claim.deadline);

    // A renewal that queued behind the project lock returns only once the
    // hook has given up, which fails the create.
    fs::write(&release, b"").unwrap();
    creator
        .join()
        .unwrap()
        .expect("renewal queued behind the create hook");
}

#[test]
fn lease_beat_waits_only_on_the_lease_row() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Fenced"), None, None, None)
        .unwrap()
        .id);
    let database_url = url();
    let mut blocker = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let mut observer = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let project_id: i32 = blocker
        .query_one("select id from projects where name = $1", &[&project])
        .unwrap()
        .get(0);

    // Release and reclaim both lock the lease row first and the projects
    // row afterwards when they emit their event. Replaying that order
    // uncommitted proves renewal blocks on the lease row alone, so it can
    // neither deadlock against them nor commit a stale renewal.
    for lease_statement in [
        "delete from leases where token = $1::text::uuid",
        "update leases set token = gen_random_uuid(),
             deadline = clock_timestamp() + interval '60 seconds'
         where token = $1::text::uuid",
    ] {
        let claim = store
            .lease_claim(&id, Some("runner.build"), lease_ttl(60), None, None)
            .unwrap();
        let mut held = blocker.transaction().unwrap();
        held.execute(lease_statement, &[&claim.token]).unwrap();
        held.execute(
            "update projects set next_event_seq = next_event_seq + 1 where id = $1",
            &[&project_id],
        )
        .unwrap();
        let worker_token = claim.token.clone();
        let worker_name = format!("molds-lease-beat-{project}");
        let worker_url = named_url(&worker_name);
        let worker = std::thread::spawn(move || {
            let mut store = Store::connect(&worker_url, "lease-worker").unwrap();
            store.lease_beat(&worker_token)
        });
        wait_for_lock_wait(&mut observer, &worker_name);
        assert!(!worker.is_finished());
        held.commit().unwrap();
        let error = worker.join().unwrap().unwrap_err();
        assert!(matches!(error, StoreError::LeaseStale));
        // The rotated lease row must not block the next claim.
        blocker
            .execute(
                "delete from leases where project_id = $1 and mold_seq = $2",
                &[&project_id, &id.seq()],
            )
            .unwrap();
    }
}

#[test]
fn lease_purposes_are_independent() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Two activities"), None, None, None)
        .unwrap()
        .id);
    let build = store
        .lease_claim(&id, Some("runner.build"), lease_ttl(60), None, None)
        .unwrap();
    let review = store
        .lease_claim(&id, Some("runner.review"), lease_ttl(60), None, None)
        .unwrap();
    assert_ne!(build.token, review.token);
}

#[test]
fn malformed_lease_tokens_are_classified_without_a_lookup() {
    let (mut store, _) = setup();
    assert!(matches!(
        store.lease_beat("not-a-uuid"),
        Err(StoreError::InvalidLeaseToken)
    ));
    assert!(matches!(
        store.lease_release("not-a-uuid", None),
        Err(StoreError::InvalidLeaseToken)
    ));
}

#[test]
fn lease_events_do_not_expose_bearer_tokens() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Private lease"), None, None, None)
        .unwrap()
        .id);
    let claim = store
        .lease_claim(&id, Some("runner.build"), lease_ttl(60), None, None)
        .unwrap();
    store.lease_release(&claim.token, None).unwrap();

    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    let lease_events: Vec<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event.event_type.as_str(),
                "core.lease_claim" | "core.lease_release"
            )
        })
        .collect();
    assert_eq!(lease_events.len(), 2);
    for event in lease_events {
        assert!(event.payload.get("token").is_none());
        assert!(!event.payload.to_string().contains(&claim.token));
    }
}

#[test]
fn lease_claim_next_claims_distinct_molds_in_parallel_without_contention() {
    let (mut store, project) = setup();
    let mut open_ids = std::collections::BTreeSet::new();
    for i in 1..=8 {
        let created = store
            .mold_create(
                &project,
                &mold_title(&format!("Open {i}")),
                None,
                None,
                None,
            )
            .unwrap();
        open_ids.insert(created.id);
    }
    for i in 1..=4 {
        let created = store
            .mold_create(
                &project,
                &mold_title(&format!("Closed {i}")),
                None,
                Some(&state_name("closed")),
                None,
            )
            .unwrap();
        assert!(!open_ids.contains(&created.id));
    }

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(10));
    let threads: Vec<_> = (0..10)
        .map(|worker| {
            let (url, project, barrier) = (url(), project.clone(), barrier.clone());
            std::thread::spawn(move || {
                let mut store = Store::connect(&url, &format!("claimer-{worker}")).unwrap();
                barrier.wait();
                store
                    .lease_claim_next(
                        &project,
                        Some("runner.work"),
                        None,
                        Some("open"),
                        lease_ttl(60),
                        None,
                        None,
                    )
                    .unwrap()
            })
        })
        .collect();

    let mut claimed_ids = std::collections::BTreeSet::new();
    let mut empty = 0;
    for thread in threads {
        match thread.join().unwrap().claim {
            Some(claim) => {
                assert!(
                    claimed_ids.insert(claim.id.clone()),
                    "duplicate claim on {}",
                    claim.id
                );
                assert!(open_ids.contains(&claim.id));
            }
            None => empty += 1,
        }
    }
    assert_eq!(claimed_ids, open_ids);
    assert_eq!(empty, 2);

    // Idempotency replay on claim-next returns the same claim and refreshes `live`.
    let extra = store
        .mold_create(&project, &mold_title("Retryable"), None, None, None)
        .unwrap();
    let key = IdempotencyKey::parse("claim-next-idem-1").unwrap();
    let first = store
        .lease_claim_next(
            &project,
            Some("runner.work"),
            None,
            Some("open"),
            lease_ttl(60),
            None,
            Some(&key),
        )
        .unwrap()
        .claim
        .expect("claims extra mold");
    assert_eq!(first.id, extra.id);
    assert!(!first.reused);
    assert!(first.live);

    store.lease_release(&first.token, None).unwrap();
    let replay = store
        .lease_claim_next(
            &project,
            Some("runner.work"),
            None,
            Some("open"),
            lease_ttl(60),
            None,
            Some(&key),
        )
        .unwrap()
        .claim
        .expect("replays prior claim");
    assert_eq!(replay.token, first.token);
    assert!(replay.reused);
    assert!(!replay.live, "replay refreshes liveness after release");
}

/// Open a transaction on `holder` that holds `project`'s late commit latch
/// (`EVENT_LOCK_CLASS`) until it ends.
fn hold_commit_latch<'a>(
    holder: &'a mut postgres::Client,
    project: &str,
) -> postgres::Transaction<'a> {
    let mut held = holder.transaction().unwrap();
    held.execute(
        "select pg_advisory_xact_lock($1, id) from projects where name = $2",
        &[&molds_store::schema::EVENT_LOCK_CLASS, &project],
    )
    .unwrap();
    held
}

/// A leased write checks its lease before it queues for the commit latch.
/// Its lease can expire during that wait, and the write must then fail
/// `lease_stale` rather than commit on a lease it no longer holds. Delete
/// ends the mold's leases before the latch, so it covers the case where the
/// lease row is already gone when the recheck runs.
#[test]
fn a_lease_that_expires_waiting_on_the_commit_latch_refuses_the_write() {
    let (mut store, project) = setup();
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    for delete in [false, true] {
        let id = rid(&store
            .mold_create(&project, &mold_title("Before"), None, None, None)
            .unwrap()
            .id);
        let claim = store
            .lease_claim(&id, Some("runner.build"), lease_ttl(2), None, None)
            .unwrap();
        let held = hold_commit_latch(&mut holder, &project);

        let worker_name = format!("molds-latch-write-{project}-{delete}");
        let worker_url = named_url(&worker_name);
        let (worker_id, worker_token) = (id.clone(), claim.token.clone());
        let worker = std::thread::spawn(move || {
            let mut store = Store::connect(&worker_url, "lease-worker").unwrap();
            if delete {
                store.mold_delete(&worker_id, revision(1), None, Some(&worker_token))
            } else {
                store.title_set(
                    &worker_id,
                    &mold_title("After"),
                    revision(1),
                    false,
                    None,
                    Some(&worker_token),
                )
            }
        });
        wait_for_lock_wait(&mut observer, &worker_name);
        // A plain read does not wait on the worker's lease row lock.
        while !observer
            .query_one(
                "select deadline <= clock_timestamp() from leases where token = $1::text::uuid",
                &[&claim.token],
            )
            .unwrap()
            .get::<_, bool>(0)
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        held.commit().unwrap();

        let error = worker.join().unwrap().unwrap_err();
        assert!(matches!(error, StoreError::LeaseStale), "got {error:?}");
        let document = store.mold_show(&id, ReadSurface::PrivateTables).unwrap().0;
        assert_eq!(document.title, "Before");
        assert_eq!(document.revision, revision(1));
    }
}

/// A claim locks its lease row before it queues for the commit latch, and
/// the wait can outlast a short TTL. The lease it commits, its event, its
/// result, and its idempotency receipt must all carry one deadline counted
/// from after the wait, so the claim is live when it returns `live: true`.
#[test]
fn a_claim_that_waits_on_the_commit_latch_counts_its_ttl_from_the_latch() {
    let (mut store, project) = setup();
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    for next in [false, true] {
        let id = rid(&store
            .mold_create(&project, &mold_title("Queued"), None, None, None)
            .unwrap()
            .id);
        let key = idempotency_key(&format!("latch-claim-{next}"));
        let claim_once = {
            let (project, id, key) = (project.clone(), id.clone(), key.clone());
            move |store: &mut Store| {
                if next {
                    store
                        .lease_claim_next(
                            &project,
                            Some("runner.build"),
                            None,
                            None,
                            lease_ttl(1),
                            None,
                            Some(&key),
                        )
                        .map(|result| result.claim.expect("claims the queued mold"))
                } else {
                    store.lease_claim(&id, Some("runner.build"), lease_ttl(1), None, Some(&key))
                }
            }
        };
        let mut held = hold_commit_latch(&mut holder, &project);

        let worker_name = format!("molds-latch-claim-{project}-{next}");
        let worker_url = named_url(&worker_name);
        let worker_claim = claim_once.clone();
        let worker = std::thread::spawn(move || {
            let mut store = Store::connect(&worker_url, "lease-worker").unwrap();
            worker_claim(&mut store)
        });
        wait_for_lock_wait(&mut observer, &worker_name);
        // Outlast the one-second TTL the claim stamped before it queued.
        std::thread::sleep(Duration::from_millis(1_200));
        let released_at: String = held
            .query_one(
                "select to_char(clock_timestamp() at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')",
                &[],
            )
            .unwrap()
            .get(0);
        held.commit().unwrap();

        let claim = worker.join().unwrap().unwrap();
        assert_eq!(claim.id, id.to_string());
        assert!(claim.live);
        assert!(
            claim.deadline > released_at,
            "deadline {} precedes the latch release at {released_at}",
            claim.deadline
        );
        let stored = observer
            .query_one(
                "select to_char(l.deadline at time zone 'utc', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        (select e.payload ->> 'deadline' from events e
                          where e.project_id = l.project_id and e.mold_seq = l.mold_seq
                            and e.event_type = 'core.lease_claim'
                          order by e.seq desc limit 1)
                   from leases l where l.token = $1::text::uuid",
                &[&claim.token],
            )
            .unwrap();
        assert_eq!(stored.get::<_, String>(0), claim.deadline);
        assert_eq!(stored.get::<_, String>(1), claim.deadline);
        // A claim's key belongs to its actor, so replay as the worker.
        let mut worker_store = Store::connect(&url(), "lease-worker").unwrap();
        let replay = claim_once(&mut worker_store).unwrap();
        assert!(replay.reused);
        assert_eq!(replay.token, claim.token);
        assert_eq!(replay.deadline, claim.deadline);
    }
}
