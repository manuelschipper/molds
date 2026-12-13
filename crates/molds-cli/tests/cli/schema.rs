use crate::support::CliTest;

#[test]
fn schema_describes_the_selected_project() {
    let test = CliTest::with_project('s');
    let schema = test.assert_success(test.run(&["schema", "--json"]));
    assert_eq!(schema["result"]["project"], test.project);
    assert_eq!(schema["result"]["profile_local"], "built_in");
    assert!(
        schema["result"]["exit_codes"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!({
                "slug": "projection_too_large", "code": 32
            }))
    );
    let result_shape = schema["result"]["json_shapes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|shape| shape["name"] == "result")
        .unwrap();
    assert!(result_shape["schema"]["$defs"].get("list_result").is_some());
}
