use super::*;

/// The database clock, as the reference point for `wait_for_first_poll`.
fn database_now(observer: &mut postgres::Client) -> String {
    observer
        .query_one("select clock_timestamp()::text", &[])
        .unwrap()
        .get(0)
}

/// Block until the connection named `application_name` has gone idle after
/// `armed`. Armed just before a follow cycle starts, that is the moment its
/// first poll has committed and the cycle is waiting for a wake-up.
fn wait_for_first_poll(observer: &mut postgres::Client, application_name: &str, armed: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !observer
        .query_one(
            "select exists(select from pg_stat_activity
                           where application_name = $1 and state = 'idle'
                             and state_change > $2::text::timestamptz)",
            &[&application_name, &armed],
        )
        .unwrap()
        .get::<_, bool>(0)
    {
        assert!(
            std::time::Instant::now() < deadline,
            "{application_name} never finished its first poll"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn follow_listens_polls_and_recovers_from_a_lost_notification() {
    let (mut follower, project) = setup();
    follower.events_follow_listen().unwrap();
    let cursor = follower
        .events_follow_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();

    let mut writer = Store::connect(&url(), "writer").unwrap();
    writer
        .mold_create(&project, &mold_title("Notified"), None, None, None)
        .unwrap();
    let notified = follower
        .events_follow_cycle(
            &project,
            &cursor,
            100,
            Duration::from_secs(1),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(notified.events.len(), 1);
    assert_eq!(notified.events[0].event_type, "core.create");

    // A connection with no LISTEN simulates a lost wake-up hint. The
    // bounded timeout must still lead to a cursor poll and recovery.
    let application_name = format!("molds-poll-{project}");
    let mut poller = Store::connect(&named_url(&application_name), "poller").unwrap();
    let cursor = notified.resume_cursor;
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let armed = database_now(&mut observer);
    let writer_project = project.clone();
    let writer = std::thread::spawn(move || {
        // Written after the first poll committed empty, the event can arrive
        // only through the poll that follows the timeout.
        wait_for_first_poll(&mut observer, &application_name, &armed);
        writer
            .mold_create(&writer_project, &mold_title("Polled"), None, None, None)
            .unwrap();
    });
    // The cycle always waits this long, since nothing wakes it. It has to
    // outlast the writer's whole wait above plus its write, or the second
    // poll runs before the event exists.
    let polled = poller
        .events_follow_cycle(
            &project,
            &cursor,
            100,
            Duration::from_secs(10),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    writer.join().unwrap();
    assert_eq!(polled.events.len(), 1);
    assert_eq!(polled.events[0].event_type, "core.create");

    let empty = poller
        .events_follow_cycle(
            &project,
            &polled.resume_cursor,
            100,
            Duration::from_millis(20),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(empty.events.is_empty());
    assert!(!empty.reset_required);
}

/// That another project's hint does not end the wait is decided by the hint
/// filter, which has its own test beside it. This one shows the wait against
/// a real database: hints for another project arrive, and the follower still
/// returns its own project's event.
#[test]
fn follow_wait_outlasts_another_projects_write() {
    let (mut writer, other) = setup();
    let (_, project) = setup();
    let application_name = format!("molds-quiet-{project}");
    let mut follower = Store::connect(&named_url(&application_name), "follower").unwrap();
    follower.events_follow_listen().unwrap();
    let cursor = follower
        .events_follow_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();

    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let armed = database_now(&mut observer);
    let followed = project.clone();
    let writer = std::thread::spawn(move || {
        // Written once the follower waits, so both hints arrive mid-wait.
        wait_for_first_poll(&mut observer, &application_name, &armed);
        writer
            .mold_create(&other, &mold_title("Elsewhere"), None, None, None)
            .unwrap();
        writer
            .mold_create(&followed, &mold_title("Awaited"), None, None, None)
            .unwrap();
    });
    // Without a hint the cycle would return the event only after the whole
    // poll timeout, which is far above any plausible write delay.
    const POLL_TIMEOUT: Duration = Duration::from_secs(120);
    let started = std::time::Instant::now();
    let cycle = follower
        .events_follow_cycle(
            &project,
            &cursor,
            100,
            POLL_TIMEOUT,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    writer.join().unwrap();
    assert_eq!(cycle.events.len(), 1);
    assert!(
        started.elapsed() < POLL_TIMEOUT / 2,
        "the followed project's hint must end the wait"
    );
}

#[test]
fn follow_reconnects_and_resumes_after_connection_loss() {
    let (_store, project) = setup();
    let mut admin = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let installation_id: String = admin
        .query_one("select installation_id from api_v1.schema", &[])
        .unwrap()
        .get(0);
    let session_principal: String = admin.query_one("select session_user", &[]).unwrap().get(0);
    let application_name = format!("molds-follow-{project}");
    let mut follower = Store::connect_bound(
        &named_url(&application_name),
        "follower",
        &installation_id,
        Some(&session_principal),
    )
    .unwrap();
    follower.events_follow_listen().unwrap();
    let cursor = follower
        .events_follow_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();

    let pid: i32 = admin
        .query_one(
            "select pid from pg_stat_activity where application_name = $1",
            &[&application_name],
        )
        .unwrap()
        .get(0);
    let terminated: bool = admin
        .query_one("select pg_terminate_backend($1)", &[&pid])
        .unwrap()
        .get(0);
    assert!(terminated);

    let mut writer = Store::connect(&url(), "writer").unwrap();
    writer
        .mold_create(
            &project,
            &mold_title("Written while disconnected"),
            None,
            None,
            None,
        )
        .unwrap();
    let recovered = follower
        .events_follow_cycle(
            &project,
            &cursor,
            100,
            Duration::from_secs(1),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert_eq!(recovered.events.len(), 1);
    assert_eq!(recovered.events[0].event_type, "core.create");

    let next_cursor = recovered.resume_cursor;
    let armed = database_now(&mut admin);
    let writer_project = project.clone();
    let writer = std::thread::spawn(move || {
        // Written after the reconnected follower's first poll committed
        // empty, the event cannot be returned by that poll.
        wait_for_first_poll(&mut admin, &application_name, &armed);
        writer
            .mold_create(
                &writer_project,
                &mold_title("Notified after reconnect"),
                None,
                None,
                None,
            )
            .unwrap();
    });
    // Without LISTEN the cycle then returns the event only after the whole
    // poll timeout, so a timeout far above any plausible write delay
    // separates the two outcomes without a tight wall-clock budget.
    const POLL_TIMEOUT: Duration = Duration::from_secs(60);
    let started = std::time::Instant::now();
    let notified = loop {
        let cycle = follower
            .events_follow_cycle(
                &project,
                &next_cursor,
                100,
                POLL_TIMEOUT,
                ReadSurface::PrivateTables,
            )
            .unwrap();
        if !cycle.events.is_empty() {
            break cycle;
        }
        // Another project's write woke the shared channel; wait again.
        assert!(
            started.elapsed() < POLL_TIMEOUT / 2,
            "target event did not arrive before the poll timeout"
        );
    };
    writer.join().unwrap();
    assert_eq!(notified.events.len(), 1);
    assert!(
        started.elapsed() < POLL_TIMEOUT / 2,
        "reconnected follower must restore LISTEN instead of waiting for the poll timeout"
    );

    let empty = follower
        .events_follow_cycle(
            &project,
            &notified.resume_cursor,
            100,
            Duration::from_millis(20),
            ReadSurface::PrivateTables,
        )
        .unwrap();
    assert!(
        empty.events.is_empty(),
        "reconnect must not replay the event"
    );
}

#[test]
fn follow_with_mold_filter_wakes_only_for_that_mold_and_filters_events() {
    let (mut writer, project) = setup();
    let m1 = rid(&writer
        .mold_create(&project, &mold_title("Watched"), None, None, None)
        .unwrap()
        .id);
    let m2 = rid(&writer
        .mold_create(&project, &mold_title("Noisy"), None, None, None)
        .unwrap()
        .id);

    let application_name = format!("molds-mold-follow-{project}");
    let mut follower = Store::connect(&named_url(&application_name), "follower").unwrap();
    follower
        .events_follow_listen_for_mold(&project, Some(m1.seq()), ReadSurface::PrivateTables)
        .unwrap();
    let cursor = follower
        .events_follow_cursor(&project, ReadSurface::PrivateTables)
        .unwrap();

    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let armed = database_now(&mut observer);
    let (m1_writer, m2_writer) = (m1.clone(), m2.clone());
    let handle = std::thread::spawn(move || {
        wait_for_first_poll(&mut observer, &application_name, &armed);
        writer
            .title_set(
                &m2_writer,
                &mold_title("Noisy updated"),
                revision(1),
                false,
                None,
                None,
            )
            .unwrap();
        writer
            .title_set(
                &m1_writer,
                &mold_title("Watched updated"),
                revision(1),
                false,
                None,
                None,
            )
            .unwrap();
    });

    const POLL_TIMEOUT: Duration = Duration::from_secs(60);
    let m1_filter = EventsFilter {
        mold_seq: Some(m1.seq()),
        event_type: None,
        section: None,
    };
    let started = std::time::Instant::now();
    let cycle = follower
        .events_follow_cycle_filtered(
            &project,
            &m1_filter,
            &cursor,
            100,
            POLL_TIMEOUT,
            ReadSurface::PrivateTables,
        )
        .unwrap();
    handle.join().unwrap();
    assert!(
        started.elapsed() < POLL_TIMEOUT / 2,
        "targeted mold notification must wake the follower"
    );
    assert_eq!(cycle.events.len(), 1);
    let m1_id = m1.to_string();
    assert_eq!(cycle.events[0].mold.as_deref(), Some(m1_id.as_str()));
    assert_eq!(cycle.events[0].event_type, "core.title_set");

    let tail = follower
        .events_tail_page_filtered(&project, &m1_filter, 100, ReadSurface::ApiV1)
        .unwrap();
    assert_eq!(tail.events.len(), 2);
    assert!(
        tail.events
            .iter()
            .all(|e| e.mold.as_deref() == Some(m1_id.as_str()))
    );
}
