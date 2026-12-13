use super::*;

#[test]
fn project_register_is_idempotent() {
    let (mut store, project) = setup();
    assert!(
        !store
            .project_register(&project)
            .expect("re-register")
            .registered,
        "re-registering must be a no-op returning false"
    );
}

#[test]
fn concurrent_project_register_is_idempotent_not_racy() {
    let _ = setup(); // ensure the schema is installed
    let project = format!(
        "r{}x{}",
        std::process::id() % 100_000,
        PROJECT_N.fetch_add(1, Ordering::SeqCst)
    );
    let results: Vec<bool> = (0..8)
        .map(|_| {
            let url = url();
            let project = project.clone();
            std::thread::spawn(move || {
                Store::connect(&url, "racer")
                    .unwrap()
                    .project_register(&project)
                    .expect("racing register must not surface a raw constraint error")
                    .registered
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(
        results.iter().filter(|created| **created).count(),
        1,
        "exactly one thread creates; the rest see idempotent false"
    );
    // Seeded exactly once.
    let mut store = Store::connect(&url(), "tester").unwrap();
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "project.registered")
            .count(),
        1
    );
}

/// A write that looked its project up before a `projects archive` and then
/// queued behind it must be refused, though it read the project unarchived.
#[test]
fn a_write_queued_behind_project_archive_is_refused() {
    use molds_store::schema::PROJECT_LOCK_CLASS;

    let (_store, project) = setup();
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    holder
        .execute(
            "select pg_advisory_lock($1, id) from projects where name = $2",
            &[&PROJECT_LOCK_CLASS, &project],
        )
        .unwrap();
    // Queue the archive, then the write, so the archive gets the lock first.
    let wait_for_waiters = |holder: &mut postgres::Client, count: i64| {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while holder
            .query_one(
                "select count(*) from pg_locks l join projects p on p.id = l.objid::bigint
                  where p.name = $1 and l.locktype = 'advisory' and not l.granted",
                &[&project],
            )
            .unwrap()
            .get::<_, i64>(0)
            < count
        {
            assert!(std::time::Instant::now() < deadline, "waiters never queued");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let archiver = {
        let (url, project) = (url(), project.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "archiver")
                .unwrap()
                .project_archive_set(&project, true, None)
        })
    };
    wait_for_waiters(&mut holder, 1);
    let writer = {
        let (url, project) = (url(), project.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "writer").unwrap().mold_create(
                &project,
                &mold_title("Too late"),
                None,
                None,
                None,
            )
        })
    };
    wait_for_waiters(&mut holder, 2);
    drop(holder);

    assert!(archiver.join().unwrap().unwrap().changed);
    let error = writer.join().unwrap().unwrap_err();
    assert!(
        matches!(&error, StoreError::ProjectArchived { project: archived } if *archived == project),
        "{error:?}"
    );
}

/// A renewal queued behind an archive, on a lease that expires while both
/// wait, must not leave a live lease in the archived project.
#[test]
fn a_renewal_queued_behind_project_archive_leaves_no_live_lease() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Leased"), None, None, None)
        .unwrap()
        .id);
    let lease = store
        .lease_claim(&id, Some("race"), lease_ttl(1), None, None)
        .unwrap();
    // Hold the lease row, so archive and then the renewal queue behind it
    // while the lease is still live.
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut held = holder.transaction().unwrap();
    held.execute(
        "select from leases where token = $1::text::uuid for update",
        &[&lease.token],
    )
    .unwrap();
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let wait_for_waiter = |observer: &mut postgres::Client, pattern: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while observer
            .query_one(
                "select count(*) from pg_stat_activity
                  where wait_event_type = 'Lock' and query like $1",
                &[&pattern],
            )
            .unwrap()
            .get::<_, i64>(0)
            == 0
        {
            assert!(std::time::Instant::now() < deadline, "waiter never queued");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let archiver = {
        let (url, project) = (url(), project.clone());
        std::thread::spawn(move || {
            Store::connect(&url, "archiver")
                .unwrap()
                .project_archive_set(&project, true, None)
        })
    };
    wait_for_waiter(&mut observer, "%leases where project_id%");
    let renewer = {
        let (url, token) = (url(), lease.token.clone());
        std::thread::spawn(move || Store::connect(&url, "renewer").unwrap().lease_beat(&token))
    };
    wait_for_waiter(&mut observer, "%leases%where token%");
    std::thread::sleep(Duration::from_millis(1100));
    held.commit().unwrap();

    assert!(archiver.join().unwrap().unwrap().changed);
    let error = renewer.join().unwrap().unwrap_err();
    assert!(
        matches!(
            error,
            StoreError::ProjectArchived { .. } | StoreError::LeaseStale
        ),
        "{error:?}"
    );
    let live: bool = observer
        .query_one(
            "select exists(select from leases where token = $1::text::uuid
                            and deadline > clock_timestamp())",
            &[&lease.token],
        )
        .unwrap()
        .get(0);
    assert!(!live);
}
