use super::*;

#[test]
fn edges_belong_to_their_from_molds_revisions() {
    let (mut store, project) = setup();
    let from = rid(&store
        .mold_create(&project, &mold_title("From"), None, None, None)
        .unwrap()
        .id);
    let to = rid(&store
        .mold_create(&project, &mold_title("To"), None, None, None)
        .unwrap()
        .id);
    let mut sql = postgres::Client::connect(&url(), postgres::NoTls).unwrap();
    let mut touched = |after: &str| -> Vec<(String, String)> {
        sql.query(
            "select updated_at::text, updated_by from api_v1.molds
             where project = $1 and updated_at > $2::text::timestamptz order by seq",
            &[&project, &after],
        )
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
    };
    let created = touched("-infinity").pop().unwrap().0;
    let mut linker = Store::connect(&url(), "linker").unwrap();
    let added = linker
        .edge_add(&from, &edge_type("blocks"), &to, None, None, None)
        .unwrap();
    assert!(added.changed && !added.reused);
    assert_eq!(
        (added.id.as_str(), added.revision),
        (&*from.to_string(), revision(2))
    );
    // The edge revises its `from` mold only; the `to` mold is not touched.
    let actors = touched(&created).into_iter().map(|row| row.1);
    assert_eq!(actors.collect::<Vec<_>>(), ["linker"]);
    let events = store
        .events_tail(&project, 100, ReadSurface::PrivateTables)
        .unwrap();
    assert_eq!(events.last().unwrap().payload["revision"], 2);
    // An edge already in the requested state is a no-op, not an error.
    let again = store
        .edge_add(&from, &edge_type("blocks"), &to, None, None, None)
        .unwrap();
    assert!(!again.changed && !again.reused);
    assert_eq!(again.revision, revision(2));
    assert_eq!(
        store
            .events_tail(&project, 100, ReadSurface::PrivateTables)
            .unwrap()
            .len(),
        events.len()
    );
    let (from_doc, from_meta) = store.mold_show(&from, ReadSurface::PrivateTables).unwrap();
    let (to_doc, to_meta) = store.mold_show(&to, ReadSurface::PrivateTables).unwrap();
    assert_eq!(from_doc.revision, revision(2));
    assert_eq!(to_doc.revision, revision(1));
    assert_eq!(from_meta.edges[0].other, to.to_string());
    assert_eq!(to_meta.edges[0].other, from.to_string());
    assert!(
        store
            .edge_add(&from, &edge_type("self"), &from, None, None, None)
            .is_err()
    );
    let (_, other_project) = setup();
    let foreign = rid(&store
        .mold_create(&other_project, &mold_title("Foreign"), None, None, None)
        .unwrap()
        .id);
    assert!(matches!(
        store.edge_add(&from, &edge_type("blocks"), &foreign, None, None, None),
        Err(StoreError::Invalid(_))
    ));

    // An optional base revision guards the `from` mold, and an edge's target
    // in the conflict is its edge type.
    for (edge, target_changed) in [("relates", false), ("blocks", true)] {
        let stale = store
            .edge_remove(&from, &edge_type(edge), &to, Some(revision(1)), None, None)
            .unwrap_err();
        let StoreError::CasConflict {
            current: 2,
            changed: Some(changed),
            target_changed: actual,
            ..
        } = &stale
        else {
            panic!("expected an enriched conflict, got {stale:?}");
        };
        assert_eq!(changed.edges, ["blocks"]);
        assert_eq!(*actual, target_changed, "{edge}");
    }

    // `apply` carries no edges and keeps the current ones.
    let applied = store
        .document_apply(
            &from,
            &render_document(&from_doc, &from_meta)
                .unwrap()
                .replace("# From", "# Renamed"),
            None,
            None,
        )
        .unwrap();
    assert_eq!(applied.revision, revision(3));
    let (applied_doc, applied_meta) = store.mold_show(&from, ReadSurface::PrivateTables).unwrap();
    assert_eq!(applied_meta.edges, from_meta.edges);

    let removed = store
        .edge_remove(
            &from,
            &edge_type("blocks"),
            &to,
            Some(revision(3)),
            Some(&idempotency_key("remove-edge")),
            None,
        )
        .unwrap();
    assert!(removed.changed && !removed.reused);
    assert_eq!(removed.revision, revision(4));
    let replayed = store
        .edge_remove(
            &from,
            &edge_type("blocks"),
            &to,
            Some(revision(3)),
            Some(&idempotency_key("remove-edge")),
            None,
        )
        .unwrap();
    assert!(replayed.changed && replayed.reused);
    let absent = store
        .edge_remove(&from, &edge_type("blocks"), &to, None, None, None)
        .unwrap();
    assert!(!absent.changed && !absent.reused);
    assert!(
        store
            .mold_show(&from, ReadSurface::PrivateTables)
            .unwrap()
            .1
            .edges
            .is_empty()
    );
    // A document read before the edge changed is stale for `apply`.
    let stale = store
        .document_apply(
            &from,
            &render_document(&applied_doc, &applied_meta).unwrap(),
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(
        stale,
        StoreError::CasConflict {
            current: 4,
            changed: Some(ref changed),
            target_changed: true,
            ..
        } if changed.edges == ["blocks"]
    ));
}
