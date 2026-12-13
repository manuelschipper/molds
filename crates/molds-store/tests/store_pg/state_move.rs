use super::*;
use molds_contract::transition_mode::TransitionMode;

#[test]
fn transition_mode_decides_whether_rules_apply() {
    let (mut store, project) = setup();
    let id = store
        .mold_create(&project, &mold_title("Ruled"), None, None, None)
        .unwrap()
        .id;
    let id = rid(&id);

    // Open mode: a stored allow rule does not restrict any move.
    store
        .states_allow(&project, None, "open", "closed", None)
        .unwrap();
    store
        .state_move(&id, &state_name("closed"), revision(1), false, None, None)
        .expect("open->closed");
    store
        .state_move(&id, &state_name("open"), revision(2), false, None, None)
        .expect("closed->open is not listed but open mode allows it");

    let unchanged = store
        .state_move(&id, &state_name("open"), revision(3), false, None, None)
        .unwrap();
    assert_eq!(unchanged.revision, revision(3));
    assert!(!unchanged.changed);
    let stale = store
        .state_move(&id, &state_name("open"), revision(2), false, None, None)
        .unwrap_err();
    assert!(matches!(stale, StoreError::CasConflict { .. }));

    // Restricted mode enforces the allowlist.
    store
        .states_mode(&project, None, TransitionMode::Restricted, None)
        .unwrap();
    store
        .state_move(&id, &state_name("closed"), revision(3), false, None, None)
        .expect("allowed pair");
    let err = store
        .state_move(&id, &state_name("open"), revision(4), false, None, None)
        .unwrap_err();
    assert!(matches!(err, StoreError::TransitionDenied { .. }));
    assert_eq!(err.exit(), Exit::PolicyVeto, "denial = policy_veto class");

    // Unknown state is invalid input, not policy.
    let err = store
        .state_move(
            &id,
            &state_name("nonexistent"),
            revision(4),
            false,
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)));

    // Restricted mode creates only in initial states; the default is one.
    let err = store
        .mold_create(
            &project,
            &mold_title("Born closed"),
            None,
            Some(&state_name("closed")),
            None,
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::InitialStateDenied { .. }));
    assert_eq!(err.exit(), Exit::PolicyVeto);
    store
        .mold_create(&project, &mold_title("Born open"), None, None, None)
        .unwrap();
    store
        .states_initial(&project, None, "closed", true, None)
        .unwrap();
    store
        .mold_create(
            &project,
            &mold_title("Born closed"),
            None,
            Some(&state_name("closed")),
            None,
        )
        .unwrap();

    // A restricted project with an empty allowlist permits no move.
    store
        .states_deny(&project, None, "open", "closed", None)
        .unwrap();
    let other = rid(&store
        .mold_create(&project, &mold_title("Stuck"), None, None, None)
        .unwrap()
        .id);
    let err = store
        .state_move(
            &other,
            &state_name("closed"),
            revision(1),
            false,
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(err, StoreError::TransitionDenied { .. }));

    // Back to open: every move and create state is allowed again.
    store
        .states_mode(&project, None, TransitionMode::Open, None)
        .unwrap();
    store
        .state_move(
            &other,
            &state_name("closed"),
            revision(1),
            false,
            None,
            None,
        )
        .expect("open mode");
}
