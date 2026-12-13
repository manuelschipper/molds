use super::*;
use molds_contract::name;
use molds_store::{
    EXTENSION_TIMEOUT, RolePasswords, SqlLimits, derive_role_passwords,
    extension_schema_uninstall_sql, isolated_extension_schema_sql, provision_roles,
    provision_roles_once, reset_roles, shared_extension_schema_sql, sql_query,
};

fn url_as(database_url: &str, role: &str, password: &str) -> String {
    let (_, address) = database_url
        .rsplit_once('@')
        .expect("disposable test URL has userinfo");
    format!("postgres://{role}:{password}@{address}")
}

fn role_names(installation_id: &str) -> [String; 3] {
    [
        name::role_name(installation_id, "app"),
        name::role_name(installation_id, "ext"),
        name::role_name(installation_id, "ro"),
    ]
}

fn installed_extensions(client: &mut postgres::Client) -> Vec<String> {
    client
        .query(
            "select extname from pg_catalog.pg_extension order by extname",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect()
}

#[test]
fn provisioned_roles_enforce_the_four_authority_boundary() {
    let database_url = scratch_db(&format!("molds_roles_{}", std::process::id()));
    let mut admin = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let extensions_before = installed_extensions(&mut admin);

    let mut store = Store::connect(&database_url, "admin-test").unwrap();
    store.schema_install().unwrap();
    let installation_id = store.installation_id().unwrap();
    let app_role = name::role_name(installation_id.as_str(), "app");
    let ext_role = name::role_name(installation_id.as_str(), "ext");
    let ro_role = name::role_name(installation_id.as_str(), "ro");
    assert_eq!(
        installed_extensions(&mut admin),
        extensions_before,
        "the molds schema must not install PostgreSQL extensions"
    );
    let hash: String = admin
        .query_one("select molds_internal.sha256('abc')", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        hash,
        "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    let helper_safety = admin
        .query(
            "select procedure.proname,
                    not procedure.prosecdef,
                    coalesce(
                        procedure.proconfig
                            @> array['search_path=pg_catalog']::text[],
                        false
                    ),
                    not exists (
                        select 1
                          from pg_catalog.aclexplode(
                              coalesce(
                                  procedure.proacl,
                                  pg_catalog.acldefault('f', procedure.proowner)
                              )
                          ) acl
                         where acl.grantee = 0
                           and acl.privilege_type = 'EXECUTE'
                    )
               from pg_catalog.pg_proc procedure
               join pg_catalog.pg_namespace namespace
                 on namespace.oid = procedure.pronamespace
              where namespace.nspname = 'molds_internal'
                and procedure.proname = any($1)
              order by procedure.proname",
            &[&vec![
                "installation_role",
                "prepare_isolated_extension_role",
                "provision_extension_schema",
                "revoke_extension_defaults",
            ]],
        )
        .unwrap();
    assert_eq!(helper_safety.len(), 4);
    assert!(
        helper_safety
            .iter()
            .all(|row| { row.get::<_, bool>(1) && row.get::<_, bool>(2) && row.get::<_, bool>(3) }),
        "internal helpers must be invoker functions with a fixed search path and no PUBLIC execute"
    );

    let project = "rolesx";
    assert!(store.project_register(project).unwrap().registered);
    store
        .mold_create(project, &mold_title("Role boundary"), None, None, None)
        .unwrap();

    let passwords = RolePasswords {
        app: "molds-test-app-v1".to_string(),
        ext: "molds-test-ext-v1".to_string(),
        ro: "molds-test-ro-v1".to_string(),
    };
    let rogue_role = "molds_review_rogue";
    let rogue_password = "molds-review-rogue-v1";
    provision_roles(&mut admin, &passwords).unwrap();
    let app_connection: postgres::Config = url_as(&database_url, &app_role, &passwords.app)
        .parse()
        .unwrap();
    let reused = Store::from_connected_bound(
        connect_as(&database_url, &app_role, &passwords.app),
        app_connection.clone(),
        "reused-app",
        installation_id.as_str(),
        Some(&app_role),
    );
    assert!(reused.is_ok());
    for role in [&ext_role, &ro_role] {
        let password = if role == &ext_role {
            &passwords.ext
        } else {
            &passwords.ro
        };
        assert!(matches!(
            Store::from_connected_bound(
                connect_as(&database_url, role, password),
                app_connection.clone(),
                "wrong-role",
                installation_id.as_str(),
                Some(&app_role),
            ),
            Err(StoreError::Environment(_))
        ));
    }
    assert!(matches!(
        Store::from_connected_bound(
            connect_as(&database_url, &app_role, &passwords.app),
            app_connection,
            "wrong-installation",
            "00000000000000000000000000000000",
            Some(&app_role),
        ),
        Err(StoreError::InstallationMismatch { .. })
    ));

    let app_password_hash = |admin: &mut postgres::Client| -> String {
        admin
            .query_one(
                "select rolpassword from pg_catalog.pg_authid where rolname = $1",
                &[&app_role],
            )
            .unwrap()
            .get(0)
    };
    let app_password_hash_before = app_password_hash(&mut admin);

    // PostgreSQL lets every role change its own password and session
    // defaults, so the least trusted credential can sabotage its own role.
    let database: String = admin
        .query_one("select current_database()", &[])
        .unwrap()
        .get(0);
    let mut saboteur = connect_as(&database_url, &ro_role, &passwords.ro);
    saboteur
        .batch_execute("set default_transaction_read_only = off")
        .unwrap();
    saboteur
        .batch_execute(&format!(
            "alter role current_user set idle_in_transaction_session_timeout = '1ms';
             alter role current_user in database {database} set lock_timeout = '1ms';
             alter role current_user password 'self-chosen'"
        ))
        .unwrap();
    // A molds session does not inherit those defaults.
    let inherited: String =
        molds_store::connect_postgres(&url_as(&database_url, &ro_role, "self-chosen"))
            .unwrap()
            .query_one(
                "select current_setting('idle_in_transaction_session_timeout')
                        || ' ' || current_setting('lock_timeout')",
                &[],
            )
            .unwrap()
            .get(0);
    assert_eq!(inherited, "0 0");

    // Provisioning repairs drift, including what a role did to itself, but
    // never rotates an existing app password.
    admin
        .batch_execute(&format!(
            "do $$ begin
                 if not exists (select from pg_catalog.pg_roles where rolname = '{rogue_role}') then
                     create role {rogue_role} login password '{rogue_password}';
                 end if;
             end $$;
             alter role {rogue_role} login password '{rogue_password}';
             grant select on public.molds to {};
             grant usage on schema api_v1 to {};
             grant pg_write_all_data to {};
             grant pg_read_all_data to {};
             grant {} to {rogue_role};
             grant execute on function api_v1.emit(text, text, jsonb, text, text) to public;
             grant execute on all functions in schema molds_internal to public",
            ro_role, app_role, ext_role, ro_role, app_role,
        ))
        .unwrap();
    provision_roles(
        &mut admin,
        &RolePasswords {
            app: "must-not-replace-app".to_string(),
            ext: passwords.ext.clone(),
            ro: passwords.ro.clone(),
        },
    )
    .unwrap();
    assert_eq!(app_password_hash(&mut admin), app_password_hash_before);
    let ro_settings: (Vec<String>, i64) = {
        let row = connect_as(&database_url, &ro_role, &passwords.ro)
            .query_one(
                "select rolconfig,
                        (select count(*) from pg_catalog.pg_db_role_setting stored
                          where stored.setrole = role.oid and stored.setdatabase <> 0)
                   from pg_catalog.pg_roles role where rolname = current_user",
                &[],
            )
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(
        ro_settings,
        (
            vec![
                "search_path=pg_catalog, public".to_string(),
                "default_transaction_read_only=on".to_string()
            ],
            0
        )
    );
    let public_execute: bool = admin
        .query_one(
            "select exists (
                 select 1
                   from pg_catalog.pg_proc procedure
                   join pg_catalog.pg_namespace namespace
                     on namespace.oid = procedure.pronamespace
                  cross join lateral pg_catalog.aclexplode(
                      coalesce(
                          procedure.proacl,
                          pg_catalog.acldefault('f', procedure.proowner)
                      )
                  ) acl
                  where namespace.nspname in ('api_v1', 'molds_internal')
                    and acl.grantee = 0
                    and acl.privilege_type = 'EXECUTE'
             )",
            &[],
        )
        .unwrap()
        .get(0);
    assert!(!public_execute, "provisioning left PUBLIC function access");
    let memberships = admin
        .query(
            "select granted.rolname, member.rolname
               from pg_catalog.pg_auth_members auth
               join pg_catalog.pg_roles granted on granted.oid = auth.roleid
               join pg_catalog.pg_roles member on member.oid = auth.member
              where member.rolname = any($1) or granted.rolname = any($1)
              order by 1, 2",
            &[&vec![app_role.clone(), ext_role.clone(), ro_role.clone()]],
        )
        .unwrap()
        .into_iter()
        .map(|row| (row.get::<_, String>(0), row.get::<_, String>(1)))
        .collect::<Vec<_>>();
    assert_eq!(memberships, vec![(ro_role.clone(), app_role.clone())]);

    // Exercise the ordinary write kernel through the app LOGIN, not
    // merely through catalog privilege inspection.
    let mut app_store = Store::connect(
        &url_as(&database_url, &app_role, &passwords.app),
        "app-test",
    )
    .unwrap();
    assert!(app_store.project_register("rolesy").unwrap().registered);
    let first = rid(&app_store
        .mold_create(
            project,
            &mold_title("Written as app"),
            None,
            None,
            Some(&idempotency_key("app-create-1")),
        )
        .unwrap()
        .id);
    let second = rid(&app_store
        .mold_create(
            project,
            &mold_title("Linked as app"),
            None,
            None,
            Some(&idempotency_key("app-create-2")),
        )
        .unwrap()
        .id);
    app_store
        .section_set(
            &first,
            &section_name("Notes"),
            "least privilege",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    app_store
        .edge_add(&first, &edge_type("checks"), &second, None, None, None)
        .unwrap();
    app_store
        .edge_remove(&first, &edge_type("checks"), &second, None, None, None)
        .unwrap();
    app_store
        .states_add(project, None, "temporary", None)
        .unwrap();
    app_store
        .states_allow(project, None, "open", "temporary", None)
        .unwrap();
    app_store
        .states_deny(project, None, "open", "temporary", None)
        .unwrap();
    app_store
        .states_remove(project, None, "temporary", None)
        .unwrap();
    let lease = app_store
        .lease_claim(&first, Some("role-test"), lease_ttl(60), None, None)
        .unwrap();
    app_store.lease_beat(&lease.token).unwrap();
    app_store.lease_release(&lease.token, None).unwrap();
    let app_event_type = ExtensionEventType::parse("ext.roles.app").unwrap();
    assert!(
        app_store
            .events_emit(project, &app_event_type, serde_json::json!({}), None)
            .is_err(),
        "app must not bypass the extension emit authority"
    );

    let mut app = connect_as(&database_url, &app_role, &passwords.app);
    assert_eq!(
        app.query_one("select count(*) from public.molds", &[])
            .unwrap()
            .get::<_, i64>(0),
        3
    );
    app.execute("update public.molds set title = title where false", &[])
        .unwrap();
    assert!(
        app.query_one("select count(*) from api_v1.molds", &[])
            .is_err()
    );
    assert!(
        app.batch_execute("create table public.app_escape(id integer)")
            .is_err()
    );
    let mut ext = connect_as(&database_url, &ext_role, &passwords.ext);
    assert!(ext.batch_execute("set role pg_write_all_data").is_err());
    assert_eq!(
        ext.query_one("select count(*) from api_v1.molds", &[])
            .unwrap()
            .get::<_, i64>(0),
        3
    );
    let emitted = ext
        .query_one(
            "select seq, reused from api_v1.emit($1, $2, $3, $4, $5)",
            &[
                &project,
                &"ext.roles.checked",
                &serde_json::json!({"ok": true}),
                &"role-test",
                &"role-operation",
            ],
        )
        .unwrap();
    assert!(emitted.get::<_, i64>(0) > 0);
    assert!(!emitted.get::<_, bool>(1));
    let mut ext_store = Store::connect(
        &url_as(&database_url, &ext_role, &passwords.ext),
        "role-store-test",
    )
    .unwrap();
    let store_event_type = ExtensionEventType::parse("ext.roles.store_checked").unwrap();
    let store_emitted = ext_store
        .events_emit(
            project,
            &store_event_type,
            serde_json::json!({"ok": true}),
            Some(&idempotency_key("role-store-operation")),
        )
        .unwrap();
    assert!(!store_emitted.reused);
    assert_eq!(
        ext.query_one("select current_setting('statement_timeout')", &[])
            .unwrap()
            .get::<_, String>(0),
        EXTENSION_TIMEOUT
    );
    assert_eq!(
        ext.query_one(
            "select current_setting('idle_in_transaction_session_timeout')",
            &[],
        )
        .unwrap()
        .get::<_, String>(0),
        EXTENSION_TIMEOUT
    );
    assert!(
        ext.query_one("select count(*) from public.molds", &[])
            .is_err()
    );
    assert!(
        ext.batch_execute("create table public.ext_escape(id integer)")
            .is_err()
    );
    let mut ro = connect_as(&database_url, &ro_role, &passwords.ro);
    assert_eq!(
        ro.query_one("select count(*) from api_v1.molds", &[])
            .unwrap()
            .get::<_, i64>(0),
        3
    );
    assert_eq!(
        ro.query_one(
            "select current_setting('default_transaction_read_only')",
            &[]
        )
        .unwrap()
        .get::<_, String>(0),
        "on"
    );
    assert_eq!(
        decoded(
            &sql_query(
                &mut ro,
                "select count(*) as molds from api_v1.molds",
                &[],
                SqlLimits::default(),
            )
            .unwrap()
            .rows[0]
        )["molds"],
        3
    );
    assert!(
        ro.query_one("select count(*) from public.molds", &[])
            .is_err()
    );
    assert!(
        ro.query_one(
            "select * from api_v1.emit($1, $2, $3, $4)",
            &[&project, &"ext.ro.fake", &serde_json::json!({}), &"ro"],
        )
        .is_err()
    );
}

#[test]
fn role_creation_is_single_winner_and_reset_repairs_partial_state() {
    let suffix = std::process::id();
    let database = format!("molds_role_reset_{suffix}");
    let database_url = scratch_db(&database);
    let mut store = Store::connect(&database_url, "reset-test").unwrap();
    store.schema_install().unwrap();
    let installation_id = store.installation_id().unwrap();
    let roles = role_names(installation_id.as_str());
    let first = derive_role_passwords(installation_id.as_str(), "first-app-password").unwrap();
    let second = derive_role_passwords(installation_id.as_str(), "second-app-password").unwrap();
    let mut admin = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();

    provision_roles_once(&mut admin, &first).unwrap();
    assert!(matches!(
        provision_roles_once(&mut admin, &second),
        Err(StoreError::RolesAlreadyProvisioned)
    ));
    provision_roles(&mut admin, &second).unwrap();
    connect_as_result(&database_url, &roles[0], &first.app).unwrap();
    assert!(connect_as_result(&database_url, &roles[0], &second.app).is_err());

    admin
        .batch_execute(&format!(
            "drop owned by {}; drop role {}",
            roles[1], roles[1]
        ))
        .unwrap();
    assert!(matches!(
        provision_roles(&mut admin, &second),
        Err(StoreError::RolesPartiallyProvisioned)
    ));
    let mut open_session = connect_as_result(&database_url, &roles[0], &first.app).unwrap();
    // A login already exchanging authentication messages when the passwords
    // change is checked against the old one, and is not yet listed among the
    // sessions. This proxy holds such a login's final message until the
    // reset has ended the sessions it can see, then lets it complete. The
    // server drops the held login at its `authentication_timeout`, so the
    // test server's value (5 s, set where `conformance/` starts it) must
    // leave time for the reset's first pass.
    let server: postgres::Config = database_url.parse().unwrap();
    let postgres::config::Host::Tcp(server_host) = server.get_hosts()[0].clone() else {
        panic!("disposable test URL names a TCP host");
    };
    let server_address = (server_host, server.get_ports()[0]);
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut held_login = postgres::Config::new();
    held_login
        .host("127.0.0.1")
        .port(listener.local_addr().unwrap().port())
        .dbname(server.get_dbname().unwrap())
        .user(&roles[0])
        .password(&first.app);
    let watchdog = std::time::Duration::from_secs(120);
    let (holding, held) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let proxy = std::thread::spawn(move || {
        use std::io::{Read, Write};
        let (mut client, _) = listener.accept().unwrap();
        let mut server = std::net::TcpStream::connect(server_address).unwrap();
        let (mut answers, mut to_client) =
            (server.try_clone().unwrap(), client.try_clone().unwrap());
        let answering = std::thread::spawn(move || {
            let _ = std::io::copy(&mut answers, &mut to_client);
            // The server ended the session; the client must see that too.
            let _ = to_client.shutdown(std::net::Shutdown::Both);
        });
        // One whole frontend message: the startup packet is a length and a
        // body, every later one a type byte, a length, and a body. The
        // length counts itself.
        let mut frame = |typed: bool| -> Option<Vec<u8>> {
            let mut frame = vec![0; if typed { 5 } else { 4 }];
            client.read_exact(&mut frame).ok()?;
            let length = frame.len() - 4;
            let body = u32::from_be_bytes(frame[length..].try_into().unwrap()) as usize - 4;
            frame.resize(frame.len() + body, 0);
            client.read_exact(&mut frame[length + 4..]).ok()?;
            Some(frame)
        };
        let mut password_messages = 0;
        let mut typed = false;
        while let Some(frame) = frame(typed) {
            // 'p' carries each SCRAM message; the second is the final one,
            // sent after the server chose the verifier to check it against.
            if typed && frame[0] == b'p' {
                password_messages += 1;
                if password_messages == 2 {
                    holding.send(()).unwrap();
                    let _ = released.recv_timeout(watchdog);
                }
            }
            typed = true;
            if server.write_all(&frame).is_err() {
                break;
            }
        }
        let _ = server.shutdown(std::net::Shutdown::Both);
        answering.join().unwrap();
    });
    let late_login = std::thread::spawn(move || held_login.connect(postgres::NoTls));
    held.recv_timeout(watchdog)
        .expect("the proxy holds the login's final message");
    let releaser = {
        let (database_url, role) = (database_url.clone(), roles[0].clone());
        std::thread::spawn(move || {
            let mut watcher = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
            // The reset has ended what it can see once the open session is gone.
            let started = std::time::Instant::now();
            while watcher
                .query_one(
                    "select count(*) from pg_stat_activity
                      where usename = $1 and datname = current_database()",
                    &[&role],
                )
                .unwrap()
                .get::<_, i64>(0)
                > 0
            {
                assert!(
                    started.elapsed() < watchdog,
                    "the reset never ended the open session"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            release.send(()).unwrap();
        })
    };
    reset_roles(&mut admin, &second).unwrap();
    releaser.join().unwrap();
    assert!(open_session.batch_execute("select 1").is_err());
    let mut late_login = late_login
        .join()
        .unwrap()
        .expect("the held login completes against the old password");
    assert!(late_login.batch_execute("select 1").is_err());
    drop(late_login);
    proxy.join().unwrap();
    assert!(connect_as_result(&database_url, &roles[0], &first.app).is_err());
    for (role, password) in roles.iter().zip([&second.app, &second.ext, &second.ro]) {
        connect_as_result(&database_url, role, password).unwrap();
    }

    drop(admin);
    drop(store);
    let base = url();
    let mut cluster = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    cluster
        .batch_execute(&format!("drop database {database} with (force)"))
        .unwrap();
    for role in roles {
        cluster
            .batch_execute(&format!("drop role if exists {role}"))
            .unwrap();
    }
}

#[test]
fn managed_roles_are_scoped_to_one_database_installation() {
    let suffix = std::process::id();
    let first_database = format!("molds_roles_first_{suffix}");
    let second_database = format!("molds_roles_second_{suffix}");
    let first_url = scratch_db(&first_database);
    let second_url = scratch_db(&second_database);
    let first_passwords = RolePasswords {
        app: "first-app-password".to_string(),
        ext: "first-ext-password".to_string(),
        ro: "first-ro-password".to_string(),
    };
    let second_passwords = RolePasswords {
        app: "second-app-password".to_string(),
        ext: "second-ext-password".to_string(),
        ro: "second-ro-password".to_string(),
    };

    let mut first_store = Store::connect(&first_url, "first").unwrap();
    let mut second_store = Store::connect(&second_url, "second").unwrap();
    first_store.schema_install().unwrap();
    second_store.schema_install().unwrap();
    let first_id = first_store.installation_id().unwrap();
    let second_id = second_store.installation_id().unwrap();
    assert_ne!(first_id, second_id);
    let first_roles = role_names(first_id.as_str());
    let second_roles = role_names(second_id.as_str());
    assert_ne!(first_roles, second_roles);

    let mut first_admin = postgres::Client::connect(&first_url, postgres::NoTls).unwrap();
    let mut second_admin = postgres::Client::connect(&second_url, postgres::NoTls).unwrap();
    provision_roles(&mut first_admin, &first_passwords).unwrap();
    provision_roles(&mut second_admin, &second_passwords).unwrap();
    let isolated_role = name::role_name(first_id.as_str(), "ext_cross_database");
    let isolated_password = "isolated-cross-database-password";
    first_admin
        .batch_execute(
            &isolated_extension_schema_sql("ext_cross_database", &isolated_role, isolated_password)
                .unwrap(),
        )
        .unwrap();
    let second_install = second_admin.batch_execute(
        &isolated_extension_schema_sql("ext_cross_database", &isolated_role, isolated_password)
            .unwrap(),
    );
    assert!(
        second_install.is_err(),
        "one isolated extension principal was installed into two molds databases"
    );
    second_admin.batch_execute("rollback").unwrap();
    second_admin
        .batch_execute(&shared_extension_schema_sql("ext_cross_database").unwrap())
        .unwrap();
    let second_uninstall = second_admin.batch_execute(
        &extension_schema_uninstall_sql("ext_cross_database", Some(&isolated_role)).unwrap(),
    );
    assert!(
        second_uninstall.is_err(),
        "one installation could uninstall another installation's isolated role"
    );
    second_admin.batch_execute("rollback").unwrap();
    assert!(
        second_admin
            .query_one(
                "select pg_catalog.to_regnamespace('ext_cross_database') is not null",
                &[],
            )
            .unwrap()
            .get::<_, bool>(0),
        "cross-install uninstall touched the local extension schema"
    );
    assert!(
        connect_as_result(&second_url, &first_roles[0], &first_passwords.app).is_err(),
        "an app role from one installation connected to another database"
    );
    assert!(
        connect_as_result(&second_url, &isolated_role, isolated_password).is_err(),
        "an isolated extension role from one installation connected to another database"
    );
    connect_as_result(&first_url, &isolated_role, isolated_password).unwrap();
    connect_as_result(&first_url, &first_roles[0], &first_passwords.app).unwrap();
    connect_as_result(&second_url, &second_roles[0], &second_passwords.app).unwrap();
    drop(first_admin);
    drop(second_admin);
    drop(first_store);
    drop(second_store);

    let base = url();
    let mut cluster = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    cluster
        .batch_execute(&format!("drop database {first_database} with (force)"))
        .unwrap();
    cluster
        .batch_execute(&format!("drop database {second_database} with (force)"))
        .unwrap();
    for role in first_roles
        .into_iter()
        .chain(second_roles)
        .chain(std::iter::once(isolated_role))
    {
        cluster
            .batch_execute(&format!("drop role if exists {role}"))
            .unwrap();
    }
}

fn connect_as_result(
    database_url: &str,
    role: &str,
    password: &str,
) -> Result<postgres::Client, postgres::Error> {
    let mut config: postgres::Config = database_url.parse().unwrap();
    config.user(role).password(password);
    config.connect(postgres::NoTls)
}
