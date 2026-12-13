use super::*;
use molds_contract::name;
use molds_store::{
    RolePasswords, extension_schema_uninstall_sql, isolated_extension_schema_sql, provision_roles,
    shared_extension_schema_sql,
};

#[test]
fn extension_schema_recipes_preserve_authority_and_retract_residue() {
    let database_url = scratch_db(&format!("molds_extension_provision_{}", std::process::id()));
    let mut admin = postgres::Client::connect(&database_url, postgres::NoTls).unwrap();
    let mut store = Store::connect(&database_url, "extension-provision-test").unwrap();
    store.schema_install().unwrap();
    let installation_id = store.installation_id().unwrap();
    let ext_role = name::role_name(installation_id.as_str(), "ext");
    let ro_role = name::role_name(installation_id.as_str(), "ro");
    let project = "extprovx";
    assert!(store.project_register(project).unwrap().registered);
    let passwords = RolePasswords {
        app: "molds-test-app-v1".to_string(),
        ext: "molds-test-ext-v1".to_string(),
        ro: "molds-test-ro-v1".to_string(),
    };
    provision_roles(&mut admin, &passwords).unwrap();
    let mut ext = connect_as(&database_url, &ext_role, &passwords.ext);
    let mut ro = connect_as(&database_url, &ro_role, &passwords.ro);

    let mismatched_role = name::role_name(installation_id.as_str(), "ext_other");
    assert!(
        admin
            .execute(
                "select molds_internal.provision_extension_schema(
                    'ext_expected',
                    $1
                )",
                &[&mismatched_role],
            )
            .is_err(),
        "the database helper accepted an isolated role named for another schema"
    );
    assert!(
        admin
            .query_one(
                "select pg_catalog.to_regnamespace('ext_expected') is null",
                &[],
            )
            .unwrap()
            .get::<_, bool>(0)
    );

    let rollback_role = name::role_name(installation_id.as_str(), "ext_recipe_rollback");
    admin
        .batch_execute("create schema ext_recipe_rollback")
        .unwrap();
    let failed_recipe = admin.batch_execute(
        &isolated_extension_schema_sql("ext_recipe_rollback", &rollback_role, "rollback-password")
            .unwrap(),
    );
    assert!(
        failed_recipe.is_err(),
        "isolated install accepted an existing schema with the wrong owner"
    );
    admin.batch_execute("rollback").unwrap();
    assert!(
        admin
            .batch_execute(&extension_schema_uninstall_sql("ext_recipe_rollback", None).unwrap(),)
            .is_err(),
        "shared uninstall accepted a schema with the wrong owner"
    );
    admin.batch_execute("rollback").unwrap();
    assert!(
        admin
            .batch_execute(
                &extension_schema_uninstall_sql("ext_recipe_rollback", Some(&rollback_role))
                    .unwrap(),
            )
            .is_err(),
        "isolated uninstall accepted a schema with the wrong owner"
    );
    admin.batch_execute("rollback").unwrap();
    let rollback_shape = admin
        .query_one(
            "select not exists (
                        select from pg_catalog.pg_roles where rolname = $1
                    ),
                    pg_catalog.pg_get_userbyid(namespace.nspowner) = current_user
               from pg_catalog.pg_namespace namespace
              where namespace.nspname = 'ext_recipe_rollback'",
            &[&rollback_role],
        )
        .unwrap();
    assert!(
        rollback_shape.get::<_, bool>(0),
        "a failed isolated install leaked its cluster role"
    );
    assert!(
        rollback_shape.get::<_, bool>(1),
        "a failed isolated install changed the existing schema owner"
    );
    admin
        .batch_execute("drop schema ext_recipe_rollback")
        .unwrap();

    // Exercise both extension-schema recipes, including default
    // privileges on objects created after the DBA applied the recipe.
    admin
        .batch_execute(&shared_extension_schema_sql("ext_recipe_shared").unwrap())
        .unwrap();
    ext.batch_execute(
        "create table ext_recipe_shared.future_rows(id bigint primary key); \
         insert into ext_recipe_shared.future_rows values (1)",
    )
    .unwrap();
    assert_eq!(
        ro.query_one("select count(*) from ext_recipe_shared.future_rows", &[])
            .unwrap()
            .get::<_, i64>(0),
        1
    );

    let isolated_role = name::role_name(installation_id.as_str(), "ext_recipe_isolated");
    let isolated_password = "molds-test-isolated-v1";
    admin
        .batch_execute(
            &isolated_extension_schema_sql(
                "ext_recipe_isolated",
                &isolated_role,
                isolated_password,
            )
            .unwrap(),
        )
        .unwrap();
    let mut isolated = connect_as(&database_url, &isolated_role, isolated_password);
    isolated
        .batch_execute(
            "create table ext_recipe_isolated.future_rows(id bigint primary key); \
             insert into ext_recipe_isolated.future_rows values (1)",
        )
        .unwrap();
    assert_eq!(
        ro.query_one("select count(*) from ext_recipe_isolated.future_rows", &[])
            .unwrap()
            .get::<_, i64>(0),
        1
    );
    assert!(
        ext.query_one("select count(*) from ext_recipe_isolated.future_rows", &[])
            .is_err(),
        "the shared extension role must not enter an isolated schema"
    );
    isolated
        .query_one(
            "select * from api_v1.emit($1, $2, $3, $4, $5)",
            &[
                &project,
                &"ext.recipe.isolated",
                &serde_json::json!({}),
                &"recipe-test",
                &"recipe-isolated-emit",
            ],
        )
        .unwrap();
    drop(isolated);

    let isolated_uninstall =
        extension_schema_uninstall_sql("ext_recipe_isolated", Some(&isolated_role)).unwrap();
    admin.batch_execute(&isolated_uninstall).unwrap();
    admin
        .batch_execute(&isolated_uninstall)
        .expect("isolated uninstall must be replay-safe");
    admin
        .batch_execute(&extension_schema_uninstall_sql("ext_recipe_shared", None).unwrap())
        .unwrap();
    let residue: i64 = admin
        .query_one(
            "select count(*) from pg_catalog.pg_namespace where nspname in \
             ('ext_recipe_shared', 'ext_recipe_isolated')",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(residue, 0);
}
