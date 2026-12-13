use super::*;
use molds_contract::page_limit::QueryRowLimit;
use molds_contract::results::SqlTruncation;
use molds_store::{SqlLimits, sql_query};

#[test]
fn sql_is_read_only_single_statement_bounded_and_timed() {
    let (_store, project) = setup();
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();

    let rows = sql_query(
        &mut client,
        "select project, name, is_default from api_v1.states where project = $1 order by name",
        &[project],
        SqlLimits::default(),
    )
    .unwrap();
    assert_eq!(rows.truncation, None);
    assert_eq!(rows.rows.len(), 2);
    assert_eq!(decoded(&rows.rows[0])["name"], "closed");
    assert_eq!(decoded(&rows.rows[1])["is_default"], true);

    // Rows are PostgreSQL's own JSON text, compacted: no number is rounded and
    // no nesting is too deep to return. A trailing semicolon or comment is
    // ordinary SQL.
    let exact = sql_query(
        &mut client,
        "select 1e400::numeric + 0.5 as big, 9007199254740993.5 as fraction,
                (repeat('[', 200) || repeat(']', 200))::jsonb as deep;",
        &[],
        SqlLimits::default(),
    )
    .unwrap();
    sql_query(
        &mut client,
        "select 1 as one -- note",
        &[],
        SqlLimits::default(),
    )
    .unwrap();
    let text = exact.rows[0].get();
    assert!(
        text.contains(&format!("\"big\":1{}.5", "0".repeat(400))),
        "{text}"
    );
    assert!(text.contains("\"fraction\":9007199254740993.5"), "{text}");
    assert!(text.contains(&"[".repeat(200)), "{text}");

    // A result cannot silently lose a column.
    for refused in ["select 1 as a, 2 as a", "select 1 as \"nul\0\""] {
        assert!(
            matches!(
                sql_query(&mut client, refused, &[], SqlLimits::default()),
                Err(StoreError::Invalid(_))
            ),
            "{refused}"
        );
    }

    let row_limited = sql_query(
        &mut client,
        "select n from generate_series(1, 10) n where n > $1::integer",
        &["0".into()],
        SqlLimits {
            row_cap: 3,
            ..SqlLimits::default()
        },
    )
    .unwrap();
    assert_eq!(row_limited.rows.len(), 3);
    assert_eq!(row_limited.truncation, Some(SqlTruncation::RowCap));

    let byte_limited = sql_query(
        &mut client,
        "select $1 as value",
        &["x".repeat(100)],
        SqlLimits {
            byte_cap: 64,
            ..SqlLimits::default()
        },
    )
    .unwrap();
    assert!(byte_limited.rows.is_empty());
    assert_eq!(byte_limited.truncation, Some(SqlTruncation::ByteCap));
    assert!(serde_json::to_vec(&byte_limited).unwrap().len() <= 64);

    let oversized = sql_query(
        &mut client,
        "select repeat('x', 8 * 1024 * 1024) as value",
        &[],
        SqlLimits::default(),
    )
    .unwrap();
    assert!(oversized.rows.is_empty());
    assert_eq!(oversized.truncation, Some(SqlTruncation::ByteCap));
    assert!(serde_json::to_vec(&oversized).unwrap().len() <= SqlLimits::default().byte_cap);

    let cumulative = sql_query(
        &mut client,
        "select repeat('x', 64 * 1024) as value from generate_series(1, 100)",
        &[],
        SqlLimits::default(),
    )
    .unwrap();
    assert!(!cumulative.rows.is_empty());
    assert!(cumulative.rows.len() < 100);
    assert_eq!(cumulative.truncation, Some(SqlTruncation::ByteCap));
    assert!(serde_json::to_vec(&cumulative).unwrap().len() <= SqlLimits::default().byte_cap);

    let wrapper_escape = sql_query(
        &mut client,
        "select 1) as molds_row limit 1) select to_jsonb(repeat('x', 8 * 1024 * 1024)) --",
        &[],
        SqlLimits::default(),
    );
    assert!(
        wrapper_escape.is_err(),
        "query text must be valid before it is placed inside the bounded wrapper"
    );

    let mutation = sql_query(
        &mut client,
        "with changed as (delete from public.molds returning *) select count(*) from changed",
        &[],
        SqlLimits::default(),
    );
    assert!(mutation.is_err(), "forced read-only must reject mutations");

    let multiple = sql_query(&mut client, "select 1; select 2", &[], SqlLimits::default());
    assert!(
        multiple.is_err(),
        "the extended query must accept one statement"
    );

    let timed_out = sql_query(
        &mut client,
        "select pg_sleep($1::double precision)",
        &["0.1".into()],
        SqlLimits {
            timeout_ms: 10,
            ..SqlLimits::default()
        },
    )
    .unwrap_err();
    assert_eq!(timed_out.exit(), Exit::Environment);
    assert!(timed_out.diagnostic_message().contains("statement timeout"));
}

#[test]
fn sql_schema_gate_remains_per_operation() {
    let database_url = scratch_db(&format!("molds_sql_gate_{}", std::process::id()));
    let mut store = Store::connect(&database_url, "sql-gate").unwrap();
    let mut client = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    assert!(matches!(
        sql_query(&mut client, "select 1", &[], SqlLimits::default()),
        Err(StoreError::SchemaMissing)
    ));
    store.schema_install().unwrap();
    sql_query(&mut client, "select 1", &[], SqlLimits::default()).unwrap();

    let mut admin = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    admin
        .batch_execute("update molds_installation set schema_digest = 'sha256:' || repeat('0', 64)")
        .unwrap();
    assert!(matches!(
        sql_query(&mut client, "select 1", &[], SqlLimits::default()),
        Err(StoreError::SchemaIncompatible { .. })
    ));
    admin.batch_execute("drop view api_v1.schema").unwrap();
    assert!(matches!(
        sql_query(&mut client, "select 1", &[], SqlLimits::default()),
        Err(StoreError::SchemaMissing)
    ));
}

/// A transaction pooler drops molds's startup options, so role defaults reach
/// the server connection. `sql` and `read` must still run under the canonical
/// settings, exactly as on a direct connection.
#[test]
fn sql_and_read_pin_canonical_settings_over_role_defaults_with_and_without_startup_options() {
    let database = format!("molds_role_defaults_{}", std::process::id());
    let database_url = scratch_db(&database);
    Store::connect(&database_url, "role-defaults")
        .unwrap()
        .schema_install()
        .unwrap();
    postgres::Client::connect(&database_url, postgres::NoTls)
        .unwrap()
        .batch_execute(&format!(
            "alter role current_user in database {database} set idle_in_transaction_session_timeout = '7s';
             alter role current_user in database {database} set statement_timeout = '9s';
             alter role current_user in database {database} set lock_timeout = '3s';
             alter role current_user in database {database} set search_path = '\"$user\"';
             alter role current_user in database {database} set TimeZone = 'Asia/Tokyo';
             alter role current_user in database {database} set DateStyle = 'SQL, DMY';
             alter role current_user in database {database} set IntervalStyle = 'sql_standard';
             alter role current_user in database {database} set extra_float_digits = 0;
             alter role current_user in database {database} set bytea_output = 'escape';
             alter role current_user in database {database} set default_transaction_isolation = 'serializable'"
        ))
        .unwrap();
    let settings = "select current_setting('idle_in_transaction_session_timeout') as idle,
                           current_setting('lock_timeout') as lock,
                           current_setting('search_path') as search_path,
                           current_setting('TimeZone') as time_zone,
                           current_setting('DateStyle') as date_style,
                           current_setting('IntervalStyle') as interval_style,
                           current_setting('extra_float_digits') as extra_float_digits,
                           current_setting('bytea_output') as bytea_output,
                           current_setting('transaction_isolation') as isolation";
    let canonical = serde_json::json!({
        "idle": "0",
        "lock": "0",
        "search_path": "pg_catalog, public",
        "time_zone": "UTC",
        "date_style": "ISO, MDY",
        "interval_style": "postgres",
        "extra_float_digits": "1",
        "bytea_output": "hex",
        "isolation": "read committed",
    });

    // `read` holds one snapshot for its group.
    let mut canonical_read = canonical.clone();
    canonical_read["isolation"] = "repeatable read".into();

    let direct = molds_store::connect_postgres(&database_url).unwrap();
    // What the pooler fallback sends: a startup without options.
    let pooled = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    for (connection, mut client) in [("direct", direct), ("pooled", pooled)] {
        let rows = sql_query(&mut client, settings, &[], SqlLimits::default()).unwrap();
        assert_eq!(decoded(&rows.rows[0]), canonical, "{connection} sql");
        let read = molds_store::read_queries(&mut client, &read_request(&[("settings", settings)]))
            .unwrap();
        assert_eq!(
            decoded(&read.results[0].rows[0]),
            canonical_read,
            "{connection} read"
        );
    }
}

fn read_request(queries: &[(&str, &str)]) -> molds_contract::read::ReadRequest {
    molds_contract::read::ReadRequest {
        queries: queries
            .iter()
            .map(|(name, sql)| molds_contract::read::ReadQuery {
                name: (*name).into(),
                sql: (*sql).into(),
                limit: None,
            })
            .collect(),
    }
}

#[test]
fn read_snapshot_stays_coherent_across_concurrent_mold_and_edge_commit() {
    let (mut store, project) = setup();
    let parent = store
        .mold_create(&project, &mold_title("Before"), None, None, None)
        .unwrap()
        .id;
    let child = store
        .mold_create(&project, &mold_title("Child"), None, None, None)
        .unwrap()
        .id;
    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut reader = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let pid: i32 = reader
        .query_one("select pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let barrier = i64::from(pid);
    observer
        .execute("select pg_advisory_lock($1)", &[&barrier])
        .unwrap();
    let request = read_request(&[
        (
            "molds",
            &format!(
                "select title, pg_backend_pid() as pid, txid_current_snapshot()::text as snapshot from api_v1.molds where id = '{parent}'"
            ),
        ),
        (
            "barrier",
            &format!("select pg_advisory_xact_lock({barrier})"),
        ),
        (
            "edges",
            &format!(
                "select count(*) as count, pg_backend_pid() as pid, txid_current_snapshot()::text as snapshot from api_v1.edges where project = '{project}'"
            ),
        ),
        (
            "leases",
            &format!(
                "select count(*) as count, pg_backend_pid() as pid, txid_current_snapshot()::text as snapshot, current_setting('transaction_isolation') as isolation, current_setting('transaction_read_only') as read_only from api_v1.leases where project = '{project}'"
            ),
        ),
    ]);
    let worker = std::thread::spawn(move || molds_store::read_queries(&mut reader, &request));
    let until = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        let waiting: bool = observer.query_one(
            "select exists(select 1 from pg_stat_activity where pid = $1 and wait_event = 'advisory' and query like '%molds_serialized%')", &[&pid]
        ).unwrap().get(0);
        if waiting {
            break;
        }
        assert!(
            std::time::Instant::now() < until,
            "reader did not reach barrier"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    store
        .batch_write(
            &project,
            vec![
                molds_contract::ops::BatchOperation::TitleSet {
                    id: mold_ref(&parent),
                    title: mold_title("After"),
                    base_revision: Some(revision(1)),
                },
                molds_contract::ops::BatchOperation::EdgeAdd {
                    from: mold_ref(&parent),
                    edge_type: edge_type("blocks"),
                    to: mold_ref(&child),
                    base_revision: None,
                },
            ],
            false,
            None,
            None,
        )
        .unwrap();
    observer
        .execute("select pg_advisory_unlock($1)", &[&barrier])
        .unwrap();
    let result = worker.join().unwrap().unwrap();
    assert_eq!(decoded(&result.results[0].rows[0])["title"], "Before");
    assert_eq!(decoded(&result.results[2].rows[0])["count"], 0);
    for index in [2, 3] {
        assert_eq!(decoded(&result.results[index].rows[0])["pid"], pid);
        assert_eq!(
            decoded(&result.results[index].rows[0])["snapshot"],
            decoded(&result.results[0].rows[0])["snapshot"]
        );
    }
    assert_eq!(
        decoded(&result.results[3].rows[0])["isolation"],
        "repeatable read"
    );
    assert_eq!(decoded(&result.results[3].rows[0])["read_only"], "on");
    let next = molds_store::read_queries(
        &mut observer,
        &read_request(&[
            (
                "molds",
                &format!("select title from api_v1.molds where id = '{parent}'"),
            ),
            (
                "edges",
                &format!("select count(*) as count from api_v1.edges where project = '{project}'"),
            ),
        ]),
    )
    .unwrap();
    assert_eq!(decoded(&next.results[0].rows[0])["title"], "After");
    assert_eq!(decoded(&next.results[1].rows[0])["count"], 1);
}

#[test]
fn read_bounds_truncation_and_failed_groups_leave_connection_outside_transaction() {
    let (_store, _) = setup();
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut request = read_request(&[
        ("complete", "select 1 as one"),
        ("rows", "select n from generate_series(1, 101) n"),
        ("bytes", "select repeat('x', 8 * 1024 * 1024) as value"),
        ("limited", "select n from generate_series(1, 1001) n"),
    ]);
    request.queries[3].limit = Some(QueryRowLimit::from_i64(QueryRowLimit::MAX).unwrap());
    let result = molds_store::read_queries(&mut client, &request).unwrap();
    assert_eq!(result.results[0].truncation, None);
    assert_eq!(result.results[1].rows.len(), 100);
    assert_eq!(result.results[1].truncation, Some(SqlTruncation::RowCap));
    assert!(result.results[2].rows.is_empty());
    assert_eq!(result.results[2].truncation, Some(SqlTruncation::ByteCap));
    assert_eq!(result.results[3].rows.len(), 1000);
    assert_eq!(result.results[3].truncation, Some(SqlTruncation::RowCap));
    for sql in [
        "select 1; select 2",
        "select 1) as molds_row limit 1) select to_jsonb(repeat('x', 8000000)) --",
        "with changed as (delete from public.molds returning *) select count(*) from changed",
        "select * from missing_read_relation",
    ] {
        assert!(
            molds_store::read_queries(
                &mut client,
                &read_request(&[("first", "select 1"), ("bad", sql)])
            )
            .is_err()
        );
        assert_eq!(
            client
                .query_one("show transaction_read_only", &[])
                .unwrap()
                .get::<_, String>(0),
            "off"
        );
    }
    let mut large = read_request(&[]);
    for index in 0..16 {
        large.queries.push(molds_contract::read::ReadQuery {
            name: format!("{index}{}", "n".repeat(1024)),
            sql: "select repeat('x', 262000) as value".into(),
            limit: None,
        });
    }
    assert!(matches!(
        molds_store::read_queries(&mut client, &large),
        Err(StoreError::Invalid(_))
    ));
    assert_eq!(
        client
            .query_one("show transaction_read_only", &[])
            .unwrap()
            .get::<_, String>(0),
        "off"
    );
}

#[test]
fn read_total_deadline_and_external_cancellation_roll_back() {
    let database_url = scratch_db(&format!("molds_read_deadline_{}", std::process::id()));
    Store::connect(&database_url, "tester")
        .unwrap()
        .schema_install()
        .unwrap();
    let mut client = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    // The five-second group deadline ends these well before the bound; with
    // only per-statement limits the second query would run far past it.
    let bound = Duration::from_secs(15);
    let start = std::time::Instant::now();
    let timed_out = molds_store::read_queries(
        &mut client,
        &read_request(&[
            ("first", "select pg_sleep(3)"),
            (
                "second",
                "select set_config('statement_timeout', '0', true), pg_sleep(60)",
            ),
        ]),
    )
    .unwrap_err();
    assert_eq!(timed_out.exit(), Exit::Environment);
    assert!(start.elapsed() < bound, "deadline must be group-wide");
    assert_eq!(
        client
            .query_one("show transaction_read_only", &[])
            .unwrap()
            .get::<_, String>(0),
        "off"
    );

    let mut observer = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let cancel = client.cancel_token();
    let backend: i32 = client
        .query_one("select pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let finished = std::sync::atomic::AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            // Cancel only once the query is running: an early cancel is a
            // no-op and the sleep would then finish normally. Give up when
            // the read has returned, so a read that never sleeps fails the
            // assertion below instead of leaving this thread waiting.
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !finished.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                let running: bool = observer
                    .query_one(
                        "select exists(select from pg_stat_activity
                                       where pid = $1 and wait_event = 'PgSleep')",
                        &[&backend],
                    )
                    .unwrap()
                    .get(0);
                if running {
                    cancel.cancel_query(postgres::NoTls).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let result = molds_store::read_queries(
            &mut client,
            &read_request(&[("slow", "select pg_sleep(3)")]),
        );
        finished.store(true, Ordering::SeqCst);
        result
    });
    let canceled = result.unwrap_err();
    assert_eq!(canceled.exit(), Exit::Environment);
    assert!(canceled.diagnostic_message().contains("user request"));
    assert_eq!(
        client
            .query_one("show transaction_read_only", &[])
            .unwrap()
            .get::<_, String>(0),
        "off"
    );
}
