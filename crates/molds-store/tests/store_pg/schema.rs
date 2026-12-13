use super::*;

#[test]
fn schema_install_ignores_the_session_search_path() {
    let database_url = scratch_db(&format!("molds_search_path_{}", std::process::id()));
    let mut client = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    client
        .batch_execute(
            "create schema attacker;
             create domain attacker.text as integer;
             create table attacker.projects (sentinel text);
             set search_path = attacker, pg_catalog, public",
        )
        .unwrap();

    molds_store::schema::install_schema(&mut client).unwrap();
    assert_eq!(
        molds_store::schema::installation_id(&mut client)
            .unwrap()
            .as_str()
            .len(),
        32
    );
    assert!(
        client
            .query_one(
                "select pg_catalog.to_regclass('public.projects') is not null
                        and pg_catalog.to_regclass('public.projects')
                            <> pg_catalog.to_regclass('attacker.projects')",
                &[],
            )
            .unwrap()
            .get::<_, bool>(0)
    );
}

#[test]
fn verb_before_init_is_cleanly_refused() {
    let fresh_url = scratch_db(&format!("molds_fresh_{}", std::process::id()));
    let mut store = Store::connect(&fresh_url, "tester").unwrap();
    // Un-provisioned database: clean refusal pointing at init, never a
    // raw "relation does not exist" error.
    let err = store.project_register("freshx").unwrap_err();
    assert!(matches!(err, StoreError::SchemaMissing), "got {err:?}");
    let err = store
        .mold_create("freshx", &mold_title("Nope"), None, None, None)
        .unwrap_err();
    assert!(matches!(err, StoreError::SchemaMissing), "got {err:?}");
    // Reads pass their own spelling of the gate.
    let err = store
        .events_tail("freshx", 1, ReadSurface::PrivateTables)
        .unwrap_err();
    assert!(matches!(err, StoreError::SchemaMissing), "got {err:?}");
}

#[test]
fn schema_built_by_another_schema_file_is_incompatible() {
    let other_url = scratch_db(&format!("molds_other_schema_{}", std::process::id()));
    let mut store = Store::connect(&other_url, "tester").unwrap();
    store.schema_install().unwrap();
    store
        .schema_install()
        .expect("installing on an initialized database is a no-op");

    let mut raw = postgres::Client::connect(&other_url, postgres::NoTls).unwrap();
    raw.batch_execute("update molds_installation set schema_digest = 'sha256:' || repeat('0', 64)")
        .unwrap();
    drop(raw);

    // Every verb and a re-run of init refuse, pointing at a recreated database.
    let err = store.project_register("oldx").unwrap_err();
    assert!(
        matches!(err, StoreError::SchemaIncompatible { .. }),
        "got {err:?}"
    );
    let err = store.schema_install().unwrap_err();
    assert!(
        matches!(err, StoreError::SchemaIncompatible { .. }),
        "got {err:?}"
    );
    let err = store
        .events_tail("oldx", 1, ReadSurface::PrivateTables)
        .unwrap_err();
    assert!(
        matches!(err, StoreError::SchemaIncompatible { .. }),
        "got {err:?}"
    );

    // An installation whose view, built by another schema file, exposes no
    // digest is installed, not uninitialized: the gate refuses it.
    let mut raw = postgres::Client::connect(&other_url, postgres::NoTls).unwrap();
    raw.batch_execute(
        "drop schema api_v1 cascade;
         create schema api_v1;
         create view api_v1.schema as
             select '0123456789abcdef0123456789abcdef'::text as installation_id",
    )
    .unwrap();
    let err = molds_store::schema::assert_schema_current(&mut raw).unwrap_err();
    assert!(
        matches!(err, StoreError::SchemaIncompatible { .. }),
        "got {err:?}"
    );
}

const TEST_UPGRADE_OLD_DIGEST: &str =
    "sha256:1111111111111111111111111111111111111111111111111111111111111111";
const TEST_UPGRADE_MID_DIGEST: &str =
    "sha256:2222222222222222222222222222222222222222222222222222222222222222";

fn test_upgrade_chain(current: &str) -> [molds_store::schema::SchemaUpgrade<'_>; 2] {
    [
        molds_store::schema::SchemaUpgrade {
            from: TEST_UPGRADE_OLD_DIGEST,
            to: TEST_UPGRADE_MID_DIGEST,
            sql: "create table public.test_upgrade_probe (id integer primary key);
                  create view api_v1.test_upgrade_probe as
                      select id from public.test_upgrade_probe;",
        },
        molds_store::schema::SchemaUpgrade {
            from: TEST_UPGRADE_MID_DIGEST,
            to: current,
            sql: "drop view api_v1.test_upgrade_probe;
                  drop table public.test_upgrade_probe;",
        },
    ]
}

#[test]
fn schema_upgrade_drains_operations_and_rolls_back_failed_sql() {
    let current_digest = molds_store::schema::schema_digest();
    let upgrades = test_upgrade_chain(current_digest.as_str());

    let database_url = scratch_db(&format!("molds_upgrade_{}", std::process::id()));
    let mut store = Store::connect(&database_url, "tester").unwrap();
    store.schema_install().unwrap();
    store.project_register("kept").unwrap();
    let mut controller = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    // Leave a conflicting view so step 1 fails after creating its table,
    // proving the failed upgrade rolls back both DDL and digest updates.
    controller
        .batch_execute("create view api_v1.test_upgrade_probe as select 1 as sentinel")
        .unwrap();
    controller
        .execute(
            "update public.molds_installation set schema_digest = $1",
            &[&TEST_UPGRADE_OLD_DIGEST],
        )
        .unwrap();
    let error = molds_store::schema::check_recorded_digest_with_upgrades(
        Some(TEST_UPGRADE_OLD_DIGEST),
        &upgrades,
    )
    .unwrap_err();
    assert!(matches!(error, StoreError::SchemaUpgradeRequired { .. }));
    assert!(error.to_string().contains("molds init"));
    assert!(molds_store::schema::install_schema_with_upgrades(&mut controller, &upgrades).is_err());
    let row = controller
        .query_one(
            "select schema_digest, to_regclass('public.test_upgrade_probe') is null
               from public.molds_installation",
            &[],
        )
        .unwrap();
    assert_eq!(row.get::<_, String>(0), TEST_UPGRADE_OLD_DIGEST);
    assert!(
        row.get::<_, bool>(1),
        "failed upgrade left its table behind"
    );
    controller
        .batch_execute("drop view api_v1.test_upgrade_probe")
        .unwrap();

    // This is the old binary's gate read: its AccessShare lock must keep
    // init from changing any objects until this operation commits.
    let mut held = controller.transaction().unwrap();
    held.query_one("select schema_digest from api_v1.schema", &[])
        .unwrap();
    let installer_url = database_url.clone();
    let installer = std::thread::spawn(move || {
        let mut client = postgres::Client::connect(&installer_url, postgres::NoTls).unwrap();
        let current = molds_store::schema::schema_digest();
        let upgrades = test_upgrade_chain(current.as_str());
        molds_store::schema::install_schema_with_upgrades(&mut client, &upgrades)
    });
    let mut observer = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let waiting = (0..1000).any(|_| {
        let waiting: bool = observer
            .query_one(
                "select exists (select from pg_locks
                  where relation = 'public.molds_installation'::regclass
                    and mode = 'AccessExclusiveLock' and not granted
                    and database = (select oid from pg_database
                                     where datname = current_database()))",
                &[],
            )
            .unwrap()
            .get(0);
        if !waiting {
            std::thread::sleep(Duration::from_millis(10));
        }
        waiting
    });
    let reader = std::thread::spawn(move || {
        let mut client = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
        molds_store::schema::assert_schema_current(&mut client)
    });
    let reader_waiting = (0..1000).any(|_| {
        let waiting: bool = observer
            .query_one(
                "select exists (select from pg_locks
                  where relation = 'public.molds_installation'::regclass
                    and mode = 'AccessShareLock' and not granted
                    and database = (select oid from pg_database
                                     where datname = current_database()))",
                &[],
            )
            .unwrap()
            .get(0);
        if !waiting {
            std::thread::sleep(Duration::from_millis(10));
        }
        waiting
    });
    held.commit().unwrap();
    installer.join().unwrap().unwrap();
    assert!(waiting, "upgrade did not wait for the in-flight operation");
    assert!(reader_waiting, "later gate did not wait behind the upgrade");
    reader.join().unwrap().unwrap();
    molds_store::schema::assert_schema_current(&mut observer).unwrap();
    assert!(
        observer
            .query_one(
                "select to_regclass('public.test_upgrade_probe') is null",
                &[]
            )
            .unwrap()
            .get::<_, bool>(0),
        "second step in the test upgrade chain did not run"
    );
    assert_eq!(store.projects_list(false).unwrap(), vec!["kept"]);
    store.schema_install().unwrap();
}

#[test]
fn concurrent_installs_on_an_empty_database_install_one_schema() {
    const INSTALLERS: i64 = 4;
    let database_url = scratch_db(&format!("molds_concurrent_init_{}", std::process::id()));
    // Hold the init lock so every installer is waiting for it at once: they
    // all found the database empty, and only the lock keeps the losers from
    // installing over the winner.
    let mut controller = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let mut held = controller.transaction().unwrap();
    held.execute(
        "select pg_advisory_xact_lock($1)",
        &[&molds_store::schema::INIT_LOCK_KEY],
    )
    .unwrap();
    let installs: Vec<_> = (0..INSTALLERS)
        .map(|_| {
            let database_url = database_url.clone();
            std::thread::spawn(move || {
                let mut client = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
                molds_store::schema::install_schema(&mut client)
            })
        })
        .collect();

    let mut observer = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    // Bounded only so a missing lock fails the test instead of hanging it.
    let all_waiting = (0..3000).any(|_| {
        let waiting: i64 = observer
            .query_one(
                "select count(*) from pg_locks
                  where locktype = 'advisory' and not granted
                    and database = (select oid from pg_database
                                     where datname = current_database())",
                &[],
            )
            .unwrap()
            .get(0);
        if waiting < INSTALLERS {
            std::thread::sleep(Duration::from_millis(10));
        }
        waiting == INSTALLERS
    });
    held.rollback().unwrap();
    let results: Vec<_> = installs
        .into_iter()
        .map(|install| install.join().unwrap())
        .collect();
    assert!(all_waiting, "installers did not all wait for the init lock");
    for result in results {
        result.expect("install or no-op");
    }
    assert_eq!(
        observer
            .query_one("select count(*) from molds_installation", &[])
            .unwrap()
            .get::<_, i64>(0),
        1
    );
}
