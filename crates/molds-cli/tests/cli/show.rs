use crate::support::{CliTest, mold_title, revision, section_name};
use molds_contract::mold_id::MoldId;

#[test]
fn show_returns_materialized_section_revision_and_not_found_results() {
    let test = CliTest::with_project('r');
    let mut store = test.store();
    let created = store
        .mold_create(
            &test.project,
            &mold_title("From the CLI test"),
            None,
            None,
            None,
        )
        .unwrap();
    let id = MoldId::parse(&created.id).unwrap();
    store
        .section_set(
            &id,
            &section_name("notes"),
            "evidence",
            revision(1),
            false,
            None,
            None,
        )
        .unwrap();
    store
        .section_append(&id, &section_name("notes"), "more", None, None, None)
        .unwrap();
    store
        .section_set(
            &id,
            &section_name("empty"),
            "",
            revision(3),
            false,
            None,
            None,
        )
        .unwrap();

    let show = test.assert_success(test.run(&["show", &created.id, "--json"]));
    assert_eq!(show["result"]["document"]["title"], "From the CLI test");

    let section =
        test.assert_success(test.run(&["show", &created.id, "--section", "notes", "--json"]));
    assert_eq!(section["result"], "evidence\n\nmore");

    let raw_section = test.run(&["show", &created.id, "--section", "notes"]);
    assert!(raw_section.status.success());
    assert_eq!(raw_section.stdout, b"evidence\n\nmore");

    let empty_section = test.run(&["show", &created.id, "--section", "empty"]);
    assert!(empty_section.status.success());
    assert_eq!(empty_section.stdout, b"");

    let historical_section = test.assert_success(test.run(&[
        "show",
        &created.id,
        "--revision",
        "2",
        "--section",
        "notes",
        "--json",
    ]));
    assert_eq!(historical_section["result"], "evidence");

    test.assert_error(
        test.run(&["show", &created.id, "--section", "absent", "--json"]),
        30,
        "not_found",
    );

    let revision_out =
        test.assert_success(test.run(&["show", &created.id, "--revision", "1", "--json"]));
    assert_eq!(revision_out["result"]["document"]["revision"], 1);

    let revisions = test.assert_success(test.run(&["show", &created.id, "--revisions", "--json"]));
    assert_eq!(revisions["result"].as_array().unwrap().len(), 4);

    store.mold_delete(&id, revision(4), None, None).unwrap();
    let deleted_err = test.assert_error(
        test.run(&["show", &created.id, "--section", "notes", "--json"]),
        30,
        "not_found",
    );
    assert!(
        deleted_err["message"]
            .as_str()
            .unwrap()
            .contains("deleted at revision 5"),
        "{deleted_err}"
    );
    let deleted_historical = test.assert_success(test.run(&[
        "show",
        &created.id,
        "--revision",
        "5",
        "--section",
        "notes",
        "--json",
    ]));
    assert_eq!(deleted_historical["result"], "evidence\n\nmore");

    let missing = format!("{}-999999", test.project);
    test.assert_error(test.run(&["show", &missing, "--json"]), 30, "not_found");
}
