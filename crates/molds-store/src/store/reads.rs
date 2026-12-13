//! Project schema and mold reads for `schema`, `list`, and `show`.
//! The `read` and `sql` verbs are not here: their bounded queries live in
//! `query.rs`.

use super::{RawListPage, ReadSurface, Store};
use crate::error::{Result, StoreError};
use crate::query::compact_jsonb_text;
use crate::store::profiles::{PROFILE_COLUMNS, profile_from_row};
use crate::store::snapshots::{edges_from_json, sections_from_json};
use crate::store::transaction::{begin_read, begin_repeatable_read};
use molds_contract::doc::{Document, DocumentMeta, EdgeDirection, EdgeInfo, SectionName};
use molds_contract::mold_id::MoldId;
use molds_contract::results::{
    LIST_PAGE_MAX_BYTES, ProjectSchema, RevisionInfo, TypeDefinition, list_envelope_overhead,
};
use molds_contract::{ListPageLimit, Revision};
use postgres::Transaction;
use postgres::types::{ToSql, Type};
use serde_json::Value;
use std::time::SystemTime;

/// Candidates rendered before `list` knows how large this page's molds are.
const FIRST_LIST_BATCH: usize = 8;

/// The list byte gate: admit the longest prefix of `(seq, rendered mold)`
/// candidates that fits one byte-bounded page of at most `limit` molds.
/// `fetch(n)` renders the next `n` candidates in id order and returns fewer
/// only at the end.
///
/// Candidates are rendered a batch at a time and reading stops at the byte
/// budget, so a page costs about what it returns instead of `limit` bodies.
/// A batch is never larger than the candidates already read: the sizes seen so
/// far only estimate the next ones, and a small mold can precede large ones,
/// so the bodies rendered past the page stay within those it was built from.
fn read_list_page(
    project: &str,
    limit: usize,
    mut fetch: impl FnMut(usize) -> Result<Vec<(i64, String)>>,
) -> Result<RawListPage> {
    let mut candidates: Vec<(i64, String)> = Vec::new();
    let mut body_bytes = 0;
    // The longest prefix of the candidates that fits as a continued page.
    let mut admitted = 0;
    let mut has_more = false;
    let mut first_seq = None;
    // One candidate past the limit tells a full page from the last one.
    let mut batch = FIRST_LIST_BATCH.min(limit + 1);
    'candidates: loop {
        let rows = fetch(batch)?;
        let fetched = rows.len();
        for (seq, mold) in rows {
            first_seq.get_or_insert(seq);
            body_bytes += mold.len() + usize::from(!candidates.is_empty());
            // A complete page has the smallest envelope, so a candidate
            // that overflows it ends the page however it is closed.
            if body_bytes + list_envelope_overhead(None) > LIST_PAGE_MAX_BYTES {
                has_more = true;
                break 'candidates;
            }
            candidates.push((seq, mold));
            // A continued page's envelope also carries its `next_after` ID.
            let id = format!("{project}-{seq}");
            if candidates.len() <= limit
                && body_bytes + list_envelope_overhead(Some(&id)) <= LIST_PAGE_MAX_BYTES
            {
                admitted = candidates.len();
            }
        }
        if candidates.len() > limit {
            has_more = true;
            break;
        }
        if fetched < batch {
            // Every match was read and fits as a complete page.
            admitted = candidates.len();
            break;
        }
        let fitting = (LIST_PAGE_MAX_BYTES - body_bytes) / (body_bytes / candidates.len()) + 1;
        batch = fitting
            .min(candidates.len())
            .min(limit + 1 - candidates.len());
    }
    if has_more && admitted == 0 {
        let seq = first_seq.expect("an overflowing page has a candidate");
        return Err(StoreError::ProjectionTooLarge {
            mold: format!("{project}-{seq}"),
        });
    }
    candidates.truncate(admitted);
    let next_after = has_more.then(|| {
        let (seq, _) = candidates
            .last()
            .expect("an incomplete nonempty page has a continuation");
        format!("{project}-{seq}")
    });
    Ok(RawListPage {
        molds: candidates.into_iter().map(|(_, mold)| mold).collect(),
        has_more,
        next_after,
    })
}

/// The type vocabulary: every type of a project, by name, with its
/// transition mode, states, transition rules, and edge rules, read from
/// either surface.
/// A missing project is `NotFound`.
pub(super) fn read_type_vocabulary(
    txn: &mut Transaction<'_>,
    project: &str,
    surface: ReadSurface,
) -> Result<Vec<TypeDefinition>> {
    let (project_sql, schema) = match surface {
        ReadSurface::ApiV1 => (
            "select project_id from api_v1.projects where project = $1",
            "api_v1.",
        ),
        ReadSurface::PrivateTables => ("select id from projects where name = $1", ""),
    };
    let project_id: i32 = txn
        .query_typed_opt(project_sql, &[(&project, Type::TEXT)])?
        .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?
        .get(0);
    // One statement, so one snapshot: reads take no project lock, and a
    // read committed transaction gives each statement its own snapshot, so
    // separate type, state, transition, and edge rule reads could see a
    // type's states without the type that a concurrent `types add` committed
    // in between.
    txn.query_typed(
        &format!(
            "select mold_type.name, mold_type.is_default, mold_type.transition_mode,
                    coalesce((select jsonb_agg(jsonb_build_object(
                                         'name', state.name,
                                         'is_default', state.is_default,
                                         'is_initial', state.is_initial)
                                     order by state.name)
                                from {schema}states state
                               where state.project_id = mold_type.project_id
                                 and state.type = mold_type.name), '[]'::jsonb),
                    coalesce((select jsonb_agg(jsonb_build_object(
                                         'from', transition.from_state,
                                         'to', transition.to_state)
                                     order by transition.from_state, transition.to_state)
                                from {schema}transitions transition
                               where transition.project_id = mold_type.project_id
                                 and transition.type = mold_type.name), '[]'::jsonb),
                    coalesce((select jsonb_agg(jsonb_build_object(
                                         'edge_type', rule.edge_type,
                                         'target_type', rule.target_type)
                                     order by rule.edge_type, rule.target_type)
                                from {schema}edge_rules rule
                               where rule.project_id = mold_type.project_id
                                 and rule.type = mold_type.name), '[]'::jsonb)
               from {schema}types mold_type
              where mold_type.project_id = $1
              order by mold_type.name"
        ),
        &[(&project_id, Type::INT4)],
    )?
    .into_iter()
    .map(|row| {
        let corrupt = |error: serde_json::Error| {
            StoreError::Environment(format!("corrupt type vocabulary: {error}"))
        };
        Ok(TypeDefinition {
            name: row.get(0),
            is_default: row.get(1),
            transition_mode: row
                .get::<_, &str>(2)
                .parse()
                .expect("the schema constrains transition_mode"),
            states: serde_json::from_value(row.try_get(3)?).map_err(corrupt)?,
            transitions: serde_json::from_value(row.try_get(4)?).map_err(corrupt)?,
            edge_rules: serde_json::from_value(row.try_get(5)?).map_err(corrupt)?,
        })
    })
    .collect()
}

/// SQL target list selecting `(found, content)` for one named section from
/// `d.project_id` and a lateral `section(pair)` element of `d.section_blocks`.
/// Mirrors the recursive block-chain assembly in `public.document_contents`
/// (`schema.sql`), running it only for the matching section.
const PRIVATE_SECTION_SELECT: &str = r#"
    section.pair is not null,
    case
        when section.pair is null then null
        when section.pair ->> 1 is null then ''
        else (
            with recursive chain (prev, content, depth) as (
                select b.prev, b.content, 0
                  from blocks b
                 where b.project_id = d.project_id
                   and b.hash = section.pair ->> 1
                union all
                select b.prev, b.content, chain.depth + 1
                  from chain
                  join blocks b
                    on b.project_id = d.project_id and b.hash = chain.prev
            )
            select coalesce(
                       string_agg(chain.content, E'\n\n' order by chain.depth desc),
                       '')
              from chain
        )
    end"#;

/// Decode the `(found, content)` row returned by a private-table focused section read.
fn section_from_private_row(row: postgres::Row, section: &SectionName) -> Result<String> {
    let found: bool = row.get(0);
    if !found {
        return Err(StoreError::NotFound(format!(
            "section {:?}",
            section.as_str()
        )));
    }
    row.try_get::<_, Option<String>>(1)?
        .ok_or_else(|| StoreError::Environment("corrupt sections snapshot".to_string()))
}

/// Decode the single matched `[name, content]` JSON pair returned by an
/// `api_v1` focused section read.
fn section_from_api_v1_row(row: postgres::Row, section: &SectionName) -> Result<String> {
    let pair: Option<Value> = row.try_get(0)?;
    let Some(pair) = pair else {
        return Err(StoreError::NotFound(format!(
            "section {:?}",
            section.as_str()
        )));
    };
    pair.as_array()
        .and_then(|items| items.get(1))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| StoreError::Environment("corrupt sections snapshot".to_string()))
}

/// Resolve a project name to its private primary key id, or `NotFound`.
fn private_project_id(txn: &mut Transaction<'_>, project: &str) -> Result<i32> {
    Ok(txn
        .query_typed_opt(
            "select id from projects where name = $1",
            &[(&project, Type::TEXT)],
        )?
        .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?
        .get(0))
}

/// Why mold `id` has no current document on `surface`: it was deleted, when
/// its history ends in a tombstone, or it never existed.
fn missing_mold(
    txn: &mut Transaction<'_>,
    id: &MoldId,
    surface: ReadSurface,
) -> Result<StoreError> {
    // A state rename may add tombstones after the one `delete` wrote; the
    // last is where the history ends, as a write to the mold reports.
    let tombstone_sql = match surface {
        ReadSurface::ApiV1 => {
            "select revision from api_v1.documents
             where project = $1 and mold_seq = $2 and deleted
             order by revision desc limit 1"
        }
        ReadSurface::PrivateTables => {
            "select document.revision from documents document
             join projects project on project.id = document.project_id
             where project.name = $1 and document.mold_seq = $2 and document.deleted
             order by document.revision desc limit 1"
        }
    };
    Ok(
        match txn.query_typed_opt(
            tombstone_sql,
            &[(&id.project(), Type::TEXT), (&id.seq(), Type::INT8)],
        )? {
            Some(row) => StoreError::mold_deleted(&id.to_string(), row.get(0)),
            None => StoreError::NotFound(id.to_string()),
        },
    )
}

impl Store {
    /// Read the type, state, transition, and edge rule vocabulary for `molds
    /// schema` and `molds profile show` from the given read surface.
    pub fn project_vocabulary(
        &mut self,
        project: &str,
        surface: ReadSurface,
    ) -> Result<ProjectSchema> {
        let mut txn = begin_repeatable_read(&mut self.connection)?;
        let installation_id = crate::schema::installation_id(&mut txn)?;
        let projects = match surface {
            ReadSurface::ApiV1 => "api_v1.projects where project = $1",
            ReadSurface::PrivateTables => "projects where name = $1",
        };
        let project_row = txn
            .query_typed_opt(
                &format!("select {PROFILE_COLUMNS} from {projects}"),
                &[(&project, Type::TEXT)],
            )?
            .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?;
        let profile = profile_from_row(&project_row, 0)?;
        let types = read_type_vocabulary(&mut txn, project, surface)?;
        let edges_sql = match surface {
            ReadSurface::ApiV1 => {
                "select distinct edge_type from api_v1.edges where project = $1 order by edge_type"
            }
            ReadSurface::PrivateTables => {
                "select distinct edge.edge_type from edges edge
                 join projects project on project.id = edge.project_id
                 where project.name = $1 order by edge.edge_type"
            }
        };
        let edge_types = txn
            .query_typed(edges_sql, &[(&project, Type::TEXT)])?
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        txn.commit()?;
        Ok(ProjectSchema {
            installation_id,
            project: project.to_string(),
            profile,
            types,
            edge_types,
        })
    }

    /// Read one byte-bounded list page of projected molds for `molds list`
    /// from the given read surface.
    #[allow(clippy::too_many_arguments)]
    pub fn molds_list(
        &mut self,
        project: &str,
        mold_type: Option<&str>,
        state: Option<&str>,
        since: Option<&SystemTime>,
        after_seq: Option<i64>,
        limit: i64,
        fields: bool,
        sections: &[String],
        surface: ReadSurface,
    ) -> Result<RawListPage> {
        let limit = ListPageLimit::from_i64(limit)?;
        if after_seq.is_some_and(|seq| seq <= 0) {
            return Err(StoreError::Invalid(
                "list after sequence must be positive".to_string(),
            ));
        }
        let mut txn = begin_read(&mut self.connection)?;
        // The project is resolved to its id first so the page below is an
        // index range over one project, whatever the other projects hold.
        let project_sql = match surface {
            ReadSurface::ApiV1 => "select project_id from api_v1.projects where project = $1",
            ReadSurface::PrivateTables => "select id from projects where name = $1",
        };
        let project_id: i32 = txn
            .query_typed_opt(project_sql, &[(&project, Type::TEXT)])?
            .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?
            .get(0);
        // A mold always has a type of the vocabulary and a state of its
        // type, so a filter outside them can only be a mistake; an empty page
        // would read as "no work".
        let schema = match surface {
            ReadSurface::ApiV1 => "api_v1.",
            ReadSurface::PrivateTables => "",
        };
        if let Some(mold_type) = mold_type {
            let known: bool = txn
                .query_typed_one(
                    &format!(
                        "select exists(select 1 from {schema}types
                                        where project_id = $1 and name = $2)"
                    ),
                    &[(&project_id, Type::INT4), (&mold_type, Type::TEXT)],
                )?
                .get(0);
            if !known {
                return Err(StoreError::Invalid(format!(
                    "type {mold_type:?} does not exist in project {project:?}"
                )));
            }
        }
        if let Some(state) = state {
            let known: bool = txn
                .query_typed_one(
                    &format!(
                        "select exists(select 1 from {schema}states
                                        where project_id = $1 and name = $2
                                          and ($3::text is null or type = $3))"
                    ),
                    &[
                        (&project_id, Type::INT4),
                        (&state, Type::TEXT),
                        (&mold_type, Type::TEXT),
                    ],
                )?
                .get(0);
            if !known {
                return Err(StoreError::Invalid(match mold_type {
                    Some(mold_type) => format!(
                        "state {state:?} does not exist in type {mold_type:?} of project {project:?}"
                    ),
                    None => format!("state {state:?} does not exist in project {project:?}"),
                }));
            }
        }
        // `api_v1.molds` and `api_v1.molds_meta` leave deleted molds out; the
        // private table keeps them. Skip `document_contents` assembly whenever
        // no sections were requested.
        let (from, section_source, live) = match surface {
            ReadSurface::ApiV1 if sections.is_empty() => ("api_v1.molds_meta r", "r.sections", ""),
            ReadSurface::ApiV1 => ("api_v1.molds r", "r.sections", ""),
            ReadSurface::PrivateTables if sections.is_empty() => {
                ("molds r", "d.sections", "and not r.deleted")
            }
            ReadSurface::PrivateTables => (
                "molds r
                 join document_contents d on d.project_id = r.project_id
                                 and d.mold_seq = r.seq
                                 and d.revision = r.revision",
                "d.sections",
                "and not r.deleted",
            ),
        };
        let mut body = "jsonb_build_object(
                'id', $2::text || '-' || r.seq::text,
                'title', r.title,
                'type', r.type,
                'state', r.state,
                'revision', r.revision,
                'created_at', to_char(r.created_at at time zone 'utc',
                                      'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                'updated_at', to_char(r.updated_at at time zone 'utc',
                                      'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
             )"
        .to_string();
        if fields {
            body.push_str(" || jsonb_build_object('fields', r.fields)");
        }
        if !sections.is_empty() {
            body.push_str(&format!(
                " || jsonb_build_object(
                    'sections', coalesce((
                        select jsonb_agg(
                            jsonb_build_object(
                                'name', selected.element ->> 0,
                                'content', selected.element ->> 1
                            ) order by selected.ordinality
                        )
                        from jsonb_array_elements({section_source}) with ordinality
                             as selected(element, ordinality)
                        where selected.element ->> 0 = any($8::text[])
                    ), '[]'::jsonb)
                )"
            ));
        }
        let statement = format!(
            "select r.seq, ({body})::text
             from {from}
             where r.project_id = $1 {live}
               and ($3::text is null or r.state = $3)
               and ($4::timestamptz is null or r.updated_at >= $4)
               and ($5::bigint is null or r.seq > $5)
               and ($7::text is null or r.type = $7)
             order by r.seq
             limit $6"
        );
        // One candidate past the limit tells a full page from the last one.
        let limit = limit.as_i64() as usize;
        let candidate_limit = limit as i64 + 1;
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![
            &project_id,
            &project,
            &state,
            &since,
            &after_seq,
            &candidate_limit,
        ];
        params.push(&mold_type);
        if !sections.is_empty() {
            params.push(&sections);
        }
        let portal = txn.bind(&statement, &params)?;

        let page = read_list_page(project, limit, |batch| {
            Ok(txn
                .query_portal(&portal, batch as i32)?
                .into_iter()
                .map(|row| (row.get(0), compact_jsonb_text(row.get(1))))
                .collect())
        })?;
        drop(portal);
        txn.commit()?;
        Ok(page)
    }

    /// Read one mold as writable document plus informational metadata for
    /// `molds show` from the given read surface.
    pub fn mold_show(
        &mut self,
        id: &MoldId,
        surface: ReadSurface,
    ) -> Result<(Document, DocumentMeta)> {
        let mut txn = begin_read(&mut self.connection)?;
        // The mold and its edges are read by one statement, so both come
        // from one snapshot: a write that changes a document and an edge
        // together is seen whole or not at all. Each statement is sent with
        // its parameter types, which spares it the round trip that would
        // prepare it: a hook's nested `show` pays every one of them.
        let row = match surface {
            ReadSurface::ApiV1 => txn.query_typed_opt(
                "select r.title, r.state, r.revision, r.fields, r.sections, r.updated_by,
                        r.type,
                        to_char(r.created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        to_char(r.updated_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        array(select edge.direction || ' ' || edge.other || ' ' || edge.edge_type
                              from (select 'out' as direction, edge_type, to_seq as other
                                      from api_v1.edges
                                     where project = r.project and from_seq = r.seq
                                    union all
                                    select 'in', edge_type, from_seq from api_v1.edges
                                     where project = r.project and to_seq = r.seq) as edge
                              order by edge.direction desc, edge.edge_type, edge.other)
                 from api_v1.molds r where r.project = $1 and r.seq = $2",
                &[(&id.project(), Type::TEXT), (&id.seq(), Type::INT8)],
            )?,
            ReadSurface::PrivateTables => {
                let project_id = private_project_id(&mut txn, id.project())?;
                txn.query_typed_opt(
                    "select r.title, r.state, r.revision, r.fields, d.sections, r.updated_by,
                        r.type,
                        to_char(r.created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        to_char(r.updated_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        array(select edge.direction || ' ' || edge.other || ' ' || edge.edge_type
                              from (select 'out' as direction, edge_type, to_seq as other
                                      from edges
                                     where project_id = r.project_id and from_seq = r.seq
                                    union all
                                    select 'in', edge_type, from_seq from edges
                                     where project_id = r.project_id and to_seq = r.seq) as edge
                              order by edge.direction desc, edge.edge_type, edge.other)
                 from molds r
                 join document_contents d on d.project_id = r.project_id
                                 and d.mold_seq = r.seq
                                 and d.revision = r.revision
                 where r.project_id = $1 and r.seq = $2 and not r.deleted",
                    &[(&project_id, Type::INT4), (&id.seq(), Type::INT8)],
                )?
            }
        };
        let Some(row) = row else {
            return Err(missing_mold(&mut txn, id, surface)?);
        };
        let fields: Value = row.try_get(3)?;
        let doc = Document {
            title: row.get(0),
            state: row.get(1),
            revision: Revision::from_i64(row.get(2))?,
            fields: serde_json::from_value(fields)
                .map_err(|e| StoreError::Environment(format!("corrupt fields: {e}")))?,
            sections: sections_from_json(row.try_get(4)?)?,
        };
        // Each edge is "<direction> <other mold seq> <edge type>"; only the
        // edge type, last, may itself hold a space.
        let edges = row
            .get::<_, Vec<String>>(9)
            .iter()
            .map(|edge| {
                let mut parts = edge.splitn(3, ' ');
                let direction = parts.next().expect("edge direction");
                let other = parts.next().expect("edge endpoint");
                EdgeInfo {
                    direction: if direction == "out" {
                        EdgeDirection::Out
                    } else {
                        EdgeDirection::In
                    },
                    edge_type: parts.next().expect("edge type").to_string(),
                    other: format!("{}-{other}", id.project()),
                }
            })
            .collect();
        let meta = DocumentMeta {
            id: id.to_string(),
            mold_type: row.get(6),
            actor: row.get(5),
            created_at: row.get(7),
            updated_at: row.get(8),
            edges,
        };
        txn.commit()?;
        Ok((doc, meta))
    }

    /// Read one immutable document revision for `molds show --revision` from
    /// the given read surface.
    pub fn mold_show_revision(
        &mut self,
        id: &MoldId,
        revision: Revision,
        surface: ReadSurface,
    ) -> Result<(Document, DocumentMeta)> {
        let revision_i64 = revision.as_i64();
        let mut txn = begin_read(&mut self.connection)?;
        let row = match surface {
            // The creation time is the first revision's: `api_v1.molds` no
            // longer lists a deleted mold, whose history stays readable.
            ReadSurface::ApiV1 => txn.query_typed_opt(
                "select d.title, d.state, d.fields, d.sections, d.actor,
                        to_char(r.created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        to_char(d.created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        d.edges, d.type
                 from api_v1.documents d join api_v1.documents r
                   on r.project = d.project and r.mold_seq = d.mold_seq and r.revision = 1
                 where d.project = $1 and d.mold_seq = $2 and d.revision = $3",
                &[
                    (&id.project(), Type::TEXT),
                    (&id.seq(), Type::INT8),
                    (&revision_i64, Type::INT8),
                ],
            )?,
            ReadSurface::PrivateTables => {
                let project_id = private_project_id(&mut txn, id.project())?;
                txn.query_typed_opt(
                    "select d.title, d.state, d.fields, d.sections, d.actor,
                        to_char(r.created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        to_char(d.created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        d.edges, r.type
                 from document_contents d join molds r
                   on r.project_id = d.project_id and r.seq = d.mold_seq
                 where d.project_id = $1 and d.mold_seq = $2 and d.revision = $3",
                    &[
                        (&project_id, Type::INT4),
                        (&id.seq(), Type::INT8),
                        (&revision_i64, Type::INT8),
                    ],
                )?
            }
        };
        let row = row.ok_or_else(|| StoreError::NotFound(format!("{} revision {revision}", id)))?;
        let fields: Value = row.try_get(2)?;
        let doc = Document {
            revision,
            title: row.get(0),
            state: row.get(1),
            fields: serde_json::from_value(fields)
                .map_err(|error| StoreError::Environment(format!("corrupt fields: {error}")))?,
            sections: sections_from_json(row.try_get(3)?)?,
        };
        // A revision records its outgoing edges only: incoming edges belong
        // to the revisions of the molds they leave.
        let edges = edges_from_json(row.try_get(7)?)?
            .into_iter()
            .map(|(edge_type, to)| EdgeInfo {
                direction: EdgeDirection::Out,
                edge_type,
                other: format!("{}-{to}", id.project()),
            })
            .collect();
        let meta = DocumentMeta {
            id: id.to_string(),
            mold_type: row.get(8),
            actor: row.get(4),
            created_at: row.get(5),
            updated_at: row.get(6),
            edges,
        };
        txn.commit()?;
        Ok((doc, meta))
    }

    /// Read one section's content from the current revision of a mold for
    /// `molds show --section` from the given read surface.
    pub fn mold_show_section(
        &mut self,
        id: &MoldId,
        section: &SectionName,
        surface: ReadSurface,
    ) -> Result<String> {
        let mut txn = begin_read(&mut self.connection)?;
        let row = match surface {
            // `api_v1` has no per-section view: `api_v1.molds` exposes only the
            // full `document_contents.sections` array, so PostgreSQL still
            // assembles every section before extracting the requested one here
            // (skipping fields, edges, and transfer of other sections). Adding
            // a per-section view in `api_v1` requires a schema change, upgrade,
            // and minor release, deferred until hooks need focused reads.
            ReadSurface::ApiV1 => txn.query_typed_opt(
                "select pg_catalog.jsonb_path_query_first(
                            r.sections,
                            'strict $[*] ? (@[0] == $name)',
                            pg_catalog.jsonb_build_object('name', $3::text)
                        )
                 from api_v1.molds r
                 where r.project = $1 and r.seq = $2",
                &[
                    (&id.project(), Type::TEXT),
                    (&id.seq(), Type::INT8),
                    (&section.as_str(), Type::TEXT),
                ],
            )?,
            ReadSurface::PrivateTables => {
                let project_id = private_project_id(&mut txn, id.project())?;
                txn.query_typed_opt(
                    &format!(
                        "select {PRIVATE_SECTION_SELECT}
                         from molds r
                         join documents d
                           on d.project_id = r.project_id
                          and d.mold_seq = r.seq
                          and d.revision = r.revision
                         left join lateral (
                             select section.pair
                               from jsonb_array_elements(d.section_blocks) as section(pair)
                              where section.pair ->> 0 = $3
                              limit 1
                         ) section on true
                         where r.project_id = $1 and r.seq = $2 and not r.deleted"
                    ),
                    &[
                        (&project_id, Type::INT4),
                        (&id.seq(), Type::INT8),
                        (&section.as_str(), Type::TEXT),
                    ],
                )?
            }
        };
        let Some(row) = row else {
            return Err(missing_mold(&mut txn, id, surface)?);
        };
        let content = match surface {
            ReadSurface::ApiV1 => section_from_api_v1_row(row, section)?,
            ReadSurface::PrivateTables => section_from_private_row(row, section)?,
        };
        txn.commit()?;
        Ok(content)
    }

    /// Read one section's content from an immutable document revision for
    /// `molds show --revision --section` from the given read surface.
    pub fn mold_show_section_revision(
        &mut self,
        id: &MoldId,
        revision: Revision,
        section: &SectionName,
        surface: ReadSurface,
    ) -> Result<String> {
        let revision_i64 = revision.as_i64();
        let mut txn = begin_read(&mut self.connection)?;
        let row = match surface {
            // Same `api_v1` boundary as `mold_show_section`: `api_v1.documents`
            // exposes only `document_contents.sections`, so PostgreSQL still
            // assembles every section of the revision before extracting one
            // (skipping fields, edges, the revision-1 join, and transfer of
            // other sections). Adding a per-section view in `api_v1` requires a
            // schema change, upgrade, and minor release, deferred until hooks
            // need focused reads.
            ReadSurface::ApiV1 => txn.query_typed_opt(
                "select pg_catalog.jsonb_path_query_first(
                            d.sections,
                            'strict $[*] ? (@[0] == $name)',
                            pg_catalog.jsonb_build_object('name', $4::text)
                        )
                 from api_v1.documents d
                 where d.project = $1 and d.mold_seq = $2 and d.revision = $3",
                &[
                    (&id.project(), Type::TEXT),
                    (&id.seq(), Type::INT8),
                    (&revision_i64, Type::INT8),
                    (&section.as_str(), Type::TEXT),
                ],
            )?,
            ReadSurface::PrivateTables => {
                let project_id = private_project_id(&mut txn, id.project())?;
                txn.query_typed_opt(
                    &format!(
                        "select {PRIVATE_SECTION_SELECT}
                         from documents d
                         left join lateral (
                             select section.pair
                               from jsonb_array_elements(d.section_blocks) as section(pair)
                              where section.pair ->> 0 = $4
                              limit 1
                         ) section on true
                         where d.project_id = $1 and d.mold_seq = $2 and d.revision = $3"
                    ),
                    &[
                        (&project_id, Type::INT4),
                        (&id.seq(), Type::INT8),
                        (&revision_i64, Type::INT8),
                        (&section.as_str(), Type::TEXT),
                    ],
                )?
            }
        };
        let row = row.ok_or_else(|| StoreError::NotFound(format!("{} revision {revision}", id)))?;
        let content = match surface {
            ReadSurface::ApiV1 => section_from_api_v1_row(row, section)?,
            ReadSurface::PrivateTables => section_from_private_row(row, section)?,
        };
        txn.commit()?;
        Ok(content)
    }

    /// List immutable revision metadata for `molds show --revisions` from the
    /// given read surface.
    pub fn mold_revisions(
        &mut self,
        id: &MoldId,
        surface: ReadSurface,
    ) -> Result<Vec<RevisionInfo>> {
        let mut txn = begin_read(&mut self.connection)?;
        // Every mold, deleted or not, has its first revision, so no rows
        // means no such mold.
        let rows = match surface {
            ReadSurface::ApiV1 => txn.query_typed(
                "select revision, content_hash, actor,
                        to_char(created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        deleted
                 from api_v1.documents where project = $1 and mold_seq = $2
                 order by revision",
                &[(&id.project(), Type::TEXT), (&id.seq(), Type::INT8)],
            )?,
            ReadSurface::PrivateTables => {
                let project_id = private_project_id(&mut txn, id.project())?;
                txn.query_typed(
                    "select revision, content_hash, actor,
                        to_char(created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                        deleted
                 from documents where project_id = $1 and mold_seq = $2
                 order by revision",
                    &[(&project_id, Type::INT4), (&id.seq(), Type::INT8)],
                )?
            }
        };
        if rows.is_empty() {
            return Err(StoreError::NotFound(id.to_string()));
        }
        let revisions = rows
            .into_iter()
            .map(|row| {
                Ok(RevisionInfo {
                    revision: Revision::from_i64(row.get(0))?,
                    content_hash: row.get(1),
                    actor: row.get(2),
                    created_at: row.get(3),
                    deleted: row.get(4),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        txn.commit()?;
        Ok(revisions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_of_small_then_large_molds_renders_few_candidates_past_itself() {
        // Eight small molds, then molds of which only six fit the page.
        let large = "x".repeat(LIST_PAGE_MAX_BYTES / 7);
        let mut next = 1;
        let mut rendered = 0;
        let page = read_list_page("mixed", 1000, |batch| {
            rendered += batch;
            Ok((0..batch)
                .map(|_| {
                    let seq = next;
                    next += 1;
                    let mold = if seq <= 8 { "{}".into() } else { large.clone() };
                    (seq, mold)
                })
                .collect())
        })
        .unwrap();
        assert_eq!(page.molds.len(), 14);
        assert_eq!(page.next_after.as_deref(), Some("mixed-14"));
        // The small molds say nothing about the large ones, so the limit of
        // 1000 must not decide how many large bodies are rendered.
        assert!(rendered <= 2 * page.molds.len(), "rendered {rendered}");
    }
}
