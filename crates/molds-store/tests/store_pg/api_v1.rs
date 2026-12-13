use super::*;

fn columns(client: &mut postgres::Client, view: &str) -> Vec<(String, String, bool)> {
    client
        .query(
            "select column_name, data_type, is_nullable = 'YES'
             from information_schema.columns
             where table_schema = 'api_v1' and table_name = $1
             order by ordinal_position",
            &[&view],
        )
        .unwrap()
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

#[test]
fn api_v1_view_shapes_are_pinned() {
    let (mut store, project) = setup();
    let id = rid(&store
        .mold_create(&project, &mold_title("Visible"), None, None, None)
        .unwrap()
        .id);
    store
        .section_set(
            &id,
            &section_name("Notes"),
            "through the API",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();

    let actual_views = client
        .query(
            "select table_name from information_schema.views
             where table_schema = 'api_v1' order by table_name",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|row| row.get::<_, String>(0))
        .collect::<Vec<_>>();
    let mut expected_views = molds_contract::schema::API_V1_VIEWS
        .iter()
        .map(|view| view.name.to_string())
        .collect::<Vec<_>>();
    expected_views.sort();
    assert_eq!(actual_views, expected_views);

    for view in molds_contract::schema::API_V1_VIEWS {
        let expected = view
            .columns
            .iter()
            .map(|column| {
                (
                    column.name.to_string(),
                    column.sql_type.to_string(),
                    column.nullable,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(columns(&mut client, view.name), expected, "{}", view.name);
    }

    let row = client
        .query_one(
            "select title, revision, sections from api_v1.molds where id = $1",
            &[&id.to_string()],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>(0), "Visible");
    assert_eq!(row.get::<_, i64>(1), 2);
    assert_eq!(
        row.get::<_, serde_json::Value>(2),
        serde_json::json!([["Notes", "through the API"]])
    );
    let epoch: String = client
        .query_one(
            "select epoch from api_v1.projects where project = $1",
            &[&project],
        )
        .unwrap()
        .get(0);
    let cursor: String = client
        .query_one(
            "select cursor from api_v1.events
             where project = $1 order by seq desc limit 1",
            &[&project],
        )
        .unwrap()
        .get(0);
    assert!(cursor.starts_with(&format!("{epoch}:{project}:")));
}

#[test]
fn api_v1_privileges_and_function_shape_are_pinned() {
    let (_store, _project) = setup();
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();

    let row = client
        .query_one(
            "select p.prosecdef,
                    p.proconfig @> array['search_path=pg_catalog'],
                    p.proowner = (select c.relowner from pg_catalog.pg_class c
                                   where c.oid = 'public.projects'::regclass),
                    not exists (
                        select from pg_catalog.aclexplode(p.proacl)
                        where grantee = 0 and privilege_type = 'EXECUTE'
                    )
             from pg_catalog.pg_proc p
             where p.oid = 'api_v1.emit(text,text,jsonb,text,text)'::regprocedure",
            &[],
        )
        .unwrap();
    assert!(row.get::<_, bool>(0), "emit must be SECURITY DEFINER");
    assert!(row.get::<_, bool>(1), "emit must pin its search_path");
    assert!(
        row.get::<_, bool>(2),
        "emit must be owned by the schema owner"
    );
    assert!(row.get::<_, bool>(3), "PUBLIC must not execute emit");

    let actual_functions = client
        .query(
            "select p.proname, pg_get_function_identity_arguments(p.oid)
             from pg_catalog.pg_proc p
             join pg_catalog.pg_namespace n on n.oid = p.pronamespace
             where n.nspname = 'api_v1'
             order by p.proname, pg_get_function_identity_arguments(p.oid)",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
        .collect::<Vec<_>>();
    let mut expected_functions = molds_contract::schema::API_V1_FUNCTIONS
        .iter()
        .map(|function| {
            (
                function.name.to_string(),
                function.identity_arguments.to_string(),
            )
        })
        .collect::<Vec<_>>();
    expected_functions.sort();
    assert_eq!(actual_functions, expected_functions);

    for function in molds_contract::schema::API_V1_FUNCTIONS {
        let qualified_name = format!("api_v1.{}", function.name);
        let row = client
            .query_one(
                "select pg_get_function_identity_arguments(p.oid),
                        pg_get_function_arguments(p.oid),
                        pg_get_function_result(p.oid),
                        p.pronargdefaults
                 from pg_catalog.pg_proc p
                 join pg_catalog.pg_namespace n on n.oid = p.pronamespace
                 where n.nspname = 'api_v1' and p.proname = $1",
                &[&function.name],
            )
            .unwrap();
        assert_eq!(row.get::<_, String>(0), function.identity_arguments);
        assert_eq!(row.get::<_, String>(1), function.arguments);
        assert_eq!(row.get::<_, String>(2), function.returns);
        assert_eq!(
            row.get::<_, i16>(3),
            function.default_arguments as i16,
            "{qualified_name}"
        );
    }

    let public_has_api_privileges: bool = client
        .query_one(
            "select exists (
                 select from pg_catalog.pg_namespace n,
                      lateral pg_catalog.aclexplode(n.nspacl) acl
                 where n.nspname in ('api_v1', 'molds_internal')
                   and acl.grantee = 0
             ) or exists (
                 select from pg_catalog.pg_class c
                 join pg_catalog.pg_namespace n on n.oid = c.relnamespace,
                      lateral pg_catalog.aclexplode(c.relacl) acl
                 where n.nspname = 'api_v1' and c.relkind = 'v'
                   and acl.grantee = 0
             )",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(!public_has_api_privileges, "PUBLIC must not see the API");
}

#[test]
fn api_v1_emit_is_transactional_idempotent_and_attributed() {
    let (mut store, project) = setup();
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let principal: String = client
        .query_one("select session_user::text", &[])
        .unwrap()
        .get(0);

    let first = client
        .query_one(
            "select cursor, seq, reused
             from api_v1.emit($1, $2, $3, $4, $5)",
            &[
                &project,
                &"ext.test.completed",
                &serde_json::json!({"ok": true}),
                &"extension-test",
                &"operation-1",
            ],
        )
        .unwrap();
    let cursor: String = first.get(0);
    let seq: i64 = first.get(1);
    assert!(!first.get::<_, bool>(2));

    let replay = client
        .query_one(
            "select cursor, seq, reused
             from api_v1.emit($1, $2, $3, $4, $5)",
            &[
                &project,
                &"ext.test.completed",
                &serde_json::json!({"ok": true}),
                &"extension-test",
                &"operation-1",
            ],
        )
        .unwrap();
    assert_eq!(replay.get::<_, String>(0), cursor);
    assert_eq!(replay.get::<_, i64>(1), seq);
    assert!(replay.get::<_, bool>(2));

    let mismatch = client.query_one(
        "select * from api_v1.emit($1, $2, $3, $4, $5)",
        &[
            &project,
            &"ext.test.completed",
            &serde_json::json!({"ok": false}),
            &"extension-test",
            &"operation-1",
        ],
    );
    assert_eq!(
        mismatch.unwrap_err().code(),
        Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
    );
    let empty_key = client.query_one(
        "select * from api_v1.emit($1, $2, $3, $4, $5)",
        &[
            &project,
            &"ext.test.completed",
            &serde_json::json!({}),
            &"extension-test",
            &"",
        ],
    );
    assert_eq!(
        empty_key.unwrap_err().code(),
        Some(&postgres::error::SqlState::INVALID_PARAMETER_VALUE)
    );

    let row = client
        .query_one(
            "select cursor, actor, session_principal
             from api_v1.events where project = $1 and seq = $2",
            &[&project, &seq],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>(0), cursor);
    assert_eq!(row.get::<_, String>(1), "extension-test");
    assert_eq!(row.get::<_, String>(2), principal);
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .iter()
            .filter(|event| event.event_type == "ext.test.completed")
            .count(),
        1
    );

    let before = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap()
        .len();
    let mut transaction = client.transaction().unwrap();
    transaction
        .query_one(
            "select * from api_v1.emit($1, $2, $3, $4)",
            &[
                &project,
                &"ext.test.rolled_back",
                &serde_json::json!({}),
                &"extension-test",
            ],
        )
        .unwrap();
    transaction.rollback().unwrap();
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        before
    );
}

#[test]
fn api_v1_emit_enforces_event_type_and_payload_cap() {
    let (_store, project) = setup();
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();

    let exact_type = format!("ext.{}", "a".repeat(196));
    assert_eq!(exact_type.len(), 200);
    client
        .query_one(
            "select * from api_v1.emit($1, $2, $3, $4)",
            &[&project, &exact_type, &serde_json::json!({}), &"test"],
        )
        .unwrap();

    let oversized_type = format!("ext.{}", "a".repeat(197));
    assert_eq!(oversized_type.len(), 201);
    for event_type in [&oversized_type[..], "ext.", "core.fake", "ext.\n"] {
        assert!(
            client
                .query_one(
                    "select * from api_v1.emit($1, $2, $3, $4)",
                    &[&project, &event_type, &serde_json::json!({}), &"test"],
                )
                .is_err(),
            "{event_type:?}"
        );
    }
    assert!(
        client
            .query_one(
                "select * from api_v1.emit($1, $2, $3, $4)",
                &[
                    &project,
                    &"ext.too_large",
                    &serde_json::Value::String(
                        "x".repeat(molds_contract::events::EXTENSION_EVENT_PAYLOAD_MAX_BYTES)
                    ),
                    &"test",
                ],
            )
            .is_err()
    );
    // A SQL emitter is held to the nesting bound the CLI enforces, so it
    // cannot store a payload that readers of the stream fail to decode.
    let nested = |depth: usize| -> serde_json::Value {
        serde_json::from_str(&format!("{}{}", "[".repeat(depth), "]".repeat(depth))).unwrap()
    };
    let max_depth = molds_contract::json_value::JSON_VALUE_MAX_DEPTH;
    for (depth, accepted) in [(max_depth, true), (max_depth + 1, false)] {
        assert_eq!(
            client
                .query_one(
                    "select * from api_v1.emit($1, $2, $3, $4)",
                    &[&project, &"ext.nested", &nested(depth), &"test"],
                )
                .is_ok(),
            accepted,
            "depth {depth}"
        );
    }
    // PostgreSQL would keep each refused number exactly and a reader would
    // return a different one, so emit applies the rule the CLI applies,
    // whatever float format the calling session chose.
    client
        .batch_execute("set extra_float_digits = -15")
        .unwrap();
    for (payload, accepted) in [
        (
            r#"{"a":[0.1, 1.50, 100.0, 1e19, 1e20, 5e-324, 18446744073709551615]}"#,
            true,
        ),
        (
            "[-9223372036854775808, 1.7976931348623157e308, 0.30000000000000004]",
            true,
        ),
        ("[1e400]", false),
        ("[1e-400]", false),
        (r#"{"a":{"b":9007199254740993.5}}"#, false),
        ("0.1234567890123456789", false),
        ("18446744073709551616", false),
        ("9007199254740993.0", false),
    ] {
        assert_eq!(
            client
                .query_one(
                    "select * from api_v1.emit($1, 'ext.number', $2::text::jsonb, 'test')",
                    &[&project, &payload],
                )
                .is_ok(),
            accepted,
            "{payload}"
        );
    }
    client.batch_execute("reset extra_float_digits").unwrap();
}

#[test]
fn api_v1_emit_reads_the_epoch_after_acquiring_the_project_lock() {
    let (_store, project) = setup();
    let mut holder = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let project_id: i32 = holder
        .query_one("select id from projects where name = $1", &[&project])
        .unwrap()
        .get(0);
    let mut rotation = holder.transaction().unwrap();
    rotation
        .execute(
            "select pg_advisory_xact_lock($1, $2)",
            &[&molds_store::schema::PROJECT_LOCK_CLASS, &project_id],
        )
        .unwrap();
    let epoch: String = rotation
        .query_one(
            "update projects
             set stream_epoch = replace(gen_random_uuid()::text, '-', '')
             where id = $1 returning stream_epoch",
            &[&project_id],
        )
        .unwrap()
        .get(0);

    let waiter_url = url();
    let waiter_project = project.clone();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let mut client = postgres::Client::connect(&waiter_url, postgres::NoTls).unwrap();
        client
            .batch_execute("set application_name = 'molds_epoch_waiter'")
            .unwrap();
        started_tx.send(()).unwrap();
        client
            .query_one(
                "select cursor from api_v1.emit($1, $2, $3, $4)",
                &[
                    &waiter_project,
                    &"ext.test.after_epoch_rotation",
                    &serde_json::json!({}),
                    &"extension-test",
                ],
            )
            .unwrap()
            .get::<_, String>(0)
    });
    started_rx.recv().unwrap();

    let mut observer = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let blocked = (0..3000).any(|_| {
        let waiting: bool = observer
            .query_one(
                "select exists(
                     select from pg_stat_activity
                     where application_name = 'molds_epoch_waiter'
                       and wait_event_type = 'Lock'
                       and wait_event = 'advisory'
                 )",
                &[],
            )
            .unwrap()
            .get(0);
        if !waiting {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        waiting
    });
    assert!(blocked, "emit did not reach the held project lock");
    rotation.commit().unwrap();

    let cursor = waiter.join().unwrap();
    assert!(cursor.starts_with(&format!("{epoch}:{project}:")));
}

#[test]
fn api_v1_emit_reinstates_transaction_timeout_bounds() {
    let (mut store, project) = setup();
    let mut client = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut transaction = client.transaction().unwrap();
    transaction
        .batch_execute(
            "set local statement_timeout = 0;
             set local lock_timeout = 0;
             set local idle_in_transaction_session_timeout = 0",
        )
        .unwrap();
    transaction
        .query_one(
            "select * from api_v1.emit($1, $2, $3, $4)",
            &[
                &project,
                &"ext.test.timeout_override",
                &serde_json::json!({}),
                &"extension-test",
            ],
        )
        .unwrap();
    let settings = transaction
        .query_one(
            "select current_setting('statement_timeout'),
                    current_setting('lock_timeout'),
                    current_setting('idle_in_transaction_session_timeout')",
            &[],
        )
        .unwrap();
    assert_eq!(settings.get::<_, String>(0), "30s");
    assert_eq!(settings.get::<_, String>(1), "30s");
    assert_eq!(settings.get::<_, String>(2), "30s");
    transaction.rollback().unwrap();

    let mut stalled = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut stalled_transaction = stalled.transaction().unwrap();
    stalled_transaction
        .batch_execute(
            "set local statement_timeout = 0;
             set local lock_timeout = 0;
             set local idle_in_transaction_session_timeout = '300ms'",
        )
        .unwrap();
    stalled_transaction
        .query_one(
            "select * from api_v1.emit($1, $2, $3, $4)",
            &[
                &project,
                &"ext.test.stalled",
                &serde_json::json!({}),
                &"extension-test",
            ],
        )
        .unwrap();
    let idle_timeout: String = stalled_transaction
        .query_one(
            "select current_setting('idle_in_transaction_session_timeout')",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(idle_timeout, "300ms", "stricter settings must survive");

    std::thread::sleep(std::time::Duration::from_millis(700));
    assert!(
        stalled_transaction.query_one("select 1", &[]).is_err(),
        "an idle transaction holding the project lock must be terminated"
    );
    drop(stalled_transaction);

    store
        .mold_create(
            &project,
            &mold_title("Writer proceeds after timeout"),
            None,
            None,
            None,
        )
        .unwrap();
    assert!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .iter()
            .all(|event| event.event_type != "ext.test.stalled"),
        "the terminated transaction must roll back its event"
    );
}
