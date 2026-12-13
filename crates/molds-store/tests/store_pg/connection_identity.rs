use super::*;

#[test]
fn expected_principal_rejects_a_different_login() {
    let (mut store, _) = setup();
    let installation_id = store.installation_id().unwrap();
    let error = match Store::connect_bound(
        &url(),
        "principal-test",
        installation_id.as_str(),
        Some("not-the-session-login"),
    ) {
        Ok(_) => panic!("wrong session principal was accepted"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        StoreError::Environment(message) if message.contains("expected managed role")
    ));
}

/// A store accepts a connection for what the connection reports about itself
/// when the store takes it. An administrator's connection can change its
/// login, so a reading taken before the connection was last used says nothing
/// about it and must not be what the store compares against.
#[test]
fn a_login_changed_after_its_identity_was_read_is_not_accepted() {
    let (mut store, project) = setup();
    let installation_id = store.installation_id().unwrap();
    let role = format!("molds_switched_{project}");
    let mut connection: molds_store::OperationConnection =
        postgres::Client::connect(&url(), postgres::NoTls)
            .unwrap()
            .into();
    let login = connection.identity().unwrap().1.clone();
    connection
        .batch_execute(&format!(
            "create role {role}; set session authorization {role}"
        ))
        .unwrap();
    let bound = Store::from_connected_bound(
        connection,
        url().parse().unwrap(),
        "tester",
        installation_id.as_str(),
        Some(&login),
    );
    postgres::Client::connect(&url(), postgres::NoTls)
        .unwrap()
        .batch_execute(&format!("drop role {role}"))
        .unwrap();
    assert!(
        bound.is_err(),
        "accepted as {login:?} while logged in as {role:?}"
    );
}

#[test]
fn bound_connect_rejects_an_invalid_or_missing_installation_identity() {
    let corrupt_url = scratch_db(&format!("molds_identity_null_{}", std::process::id()));
    let mut store = Store::connect(&corrupt_url, "tester").unwrap();
    store.schema_install().unwrap();

    let mut raw = postgres::Client::connect(&corrupt_url, postgres::NoTls).unwrap();
    raw.batch_execute(
        "drop view api_v1.schema;
         create view api_v1.schema as
             select null::text as installation_id",
    )
    .unwrap();
    drop(raw);

    let error = match Store::connect_bound(
        &corrupt_url,
        "tester",
        "00000000000000000000000000000000",
        None,
    ) {
        Ok(_) => panic!("null installation identity was accepted"),
        Err(error) => error,
    };
    assert!(
        matches!(error, StoreError::SchemaIncompatible { .. }),
        "got {error:?}"
    );

    let mut raw = postgres::Client::connect(&corrupt_url, postgres::NoTls).unwrap();
    raw.batch_execute(
        "drop view api_v1.schema;
         create view api_v1.schema as
             select 'not-an-id'::text as installation_id",
    )
    .unwrap();
    drop(raw);
    let error = match Store::connect_bound(
        &corrupt_url,
        "tester",
        "00000000000000000000000000000000",
        None,
    ) {
        Ok(_) => panic!("malformed installation identity was accepted"),
        Err(error) => error,
    };
    assert!(
        matches!(error, StoreError::SchemaIncompatible { .. }),
        "got {error:?}"
    );

    let mut raw = postgres::Client::connect(&corrupt_url, postgres::NoTls).unwrap();
    raw.batch_execute("drop view api_v1.schema").unwrap();
    drop(raw);
    let error = match Store::connect_bound(
        &corrupt_url,
        "tester",
        "00000000000000000000000000000000",
        None,
    ) {
        Ok(_) => panic!("missing identity view was accepted"),
        Err(error) => error,
    };
    assert!(matches!(error, StoreError::SchemaMissing), "got {error:?}");
}
