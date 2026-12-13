//! Event append: transactional insertion of every event a write produces
//! (core, lease, hook-failed, and staged extension events) and the wake-up
//! notification for followers.

use crate::error::Result;
use crate::store::stored_json::{STATEMENT_JSON_WEIGHT, json_weight, runs_within};
use crate::store::transaction::ProjectCtx;
use molds_contract::name;
use postgres::Transaction;
use postgres::types::Type;
use serde_json::Value;

/// One event a write appends to its project's stream.
pub(super) struct NewEvent<'a> {
    pub(super) event_type: &'a str,
    pub(super) mold_seq: Option<i64>,
    pub(super) payload: &'a Value,
}

/// Append `events` to the project's stream in the given order and return the
/// sequence of the first; the rest follow it without gaps. One statement
/// takes the whole sequence range, inserts the rows, and notifies followers,
/// so a write costs the same round trip for one event as for a thousand.
/// Only events too heavy to send together, see [`STATEMENT_JSON_WEIGHT`], go
/// on in further statements, which insert into the range already taken.
/// The caller holds at least the shared project lock. This function acquires
/// the late per-project commit latch (`EVENT_LOCK_CLASS`) if not already held,
/// stamping an authoritative monotonic `ctx.changed_at` and ensuring the
/// allocated event range commits strictly in sequence order. The same
/// statement records the write's change time as the project's `last_change_at`.
///
/// PostgreSQL delivers one notification per transaction for a repeated
/// channel and payload, and delivers it at commit, so followers are woken
/// exactly as they were when every event notified on its own.
pub(super) fn append_events(
    txn: &mut Transaction<'_>,
    ctx: &mut ProjectCtx,
    actor: &str,
    events: &[NewEvent<'_>],
) -> Result<i64> {
    ctx.acquire_event_latch(txn)?;
    let count = events.len() as i64;
    let mut runs = runs_within(
        events
            .iter()
            .map(|event| event.event_type.len() + json_weight(event.payload)),
        STATEMENT_JSON_WEIGHT,
    )
    .into_iter();
    let columns = |run: std::ops::Range<usize>| {
        let events = &events[run];
        let event_types: Vec<&str> = events.iter().map(|event| event.event_type).collect();
        let mold_seqs: Vec<Option<i64>> = events.iter().map(|event| event.mold_seq).collect();
        let payloads: Vec<&Value> = events.iter().map(|event| event.payload).collect();
        (event_types, mold_seqs, payloads)
    };
    let (event_types, mold_seqs, payloads) = columns(runs.next().unwrap_or_default());
    let row = txn.query_typed_one(
        "with allocated as (
             update projects set next_event_seq = next_event_seq + $2,
                                 last_change_at = $7::timestamptz
              where id = $1 returning next_event_seq - $2 as first_seq
         ), inserted as (
             insert into events
               (project_id, seq, event_type, mold_seq, payload, actor, session_principal,
                created_at)
             select $1::integer, allocated.first_seq + event.position - 1, event.event_type,
                    event.mold_seq, event.payload, $6::text, session_user, $7::timestamptz
               from allocated,
                    unnest($3::text[], $4::bigint[], $5::jsonb[])
                      with ordinality as event(event_type, mold_seq, payload, position)
         ), mold_hints as (
             select pg_catalog.pg_notify(
                        'molds_mold_' || $1::text || '_' || touched.seq::text,
                        $9::text
                    )
               from (
                   select distinct seq
                     from unnest($4::bigint[]) as u(seq)
                    where seq is not null
               ) as touched
         )
         select first_seq,
                pg_catalog.pg_notify($8::text, $9::text),
                (select count(*) from mold_hints)
           from allocated",
        &[
            (&ctx.project_id, Type::INT4),
            (&count, Type::INT8),
            (&event_types, Type::TEXT_ARRAY),
            (&mold_seqs, Type::INT8_ARRAY),
            (&payloads, Type::JSONB_ARRAY),
            (&actor, Type::TEXT),
            (&ctx.changed_at, Type::TIMESTAMPTZ),
            (&name::EVENTS_CHANNEL, Type::TEXT),
            (&ctx.project, Type::TEXT),
        ],
    )?;
    let first_seq: i64 = row.get(0);
    for run in runs {
        let run_first_seq = first_seq + run.start as i64;
        let (event_types, mold_seqs, payloads) = columns(run);
        txn.query_typed_one(
            "with inserted as (
                 insert into events
                   (project_id, seq, event_type, mold_seq, payload, actor, session_principal,
                    created_at)
                 select $1::integer, $2::bigint + event.position - 1, event.event_type,
                        event.mold_seq, event.payload, $6::text, session_user, $7::timestamptz
                   from unnest($3::text[], $4::bigint[], $5::jsonb[])
                          with ordinality as event(event_type, mold_seq, payload, position)
             ), mold_hints as (
                 select pg_catalog.pg_notify(
                            'molds_mold_' || $1::text || '_' || touched.seq::text,
                            $8::text
                        )
                   from (
                       select distinct seq
                         from unnest($4::bigint[]) as u(seq)
                        where seq is not null
                   ) as touched
             )
             select count(*) from mold_hints",
            &[
                (&ctx.project_id, postgres::types::Type::INT4),
                (&run_first_seq, postgres::types::Type::INT8),
                (&event_types, postgres::types::Type::TEXT_ARRAY),
                (&mold_seqs, postgres::types::Type::INT8_ARRAY),
                (&payloads, postgres::types::Type::JSONB_ARRAY),
                (&actor, postgres::types::Type::TEXT),
                (&ctx.changed_at, postgres::types::Type::TIMESTAMPTZ),
                (&ctx.project, postgres::types::Type::TEXT),
            ],
        )?;
    }
    Ok(first_seq)
}

/// Append one event; see [`append_events`].
pub(super) fn append_event(
    txn: &mut Transaction<'_>,
    ctx: &mut ProjectCtx,
    event_type: &str,
    mold_seq: Option<i64>,
    payload: &Value,
    actor: &str,
) -> Result<i64> {
    append_events(
        txn,
        ctx,
        actor,
        &[NewEvent {
            event_type,
            mold_seq,
            payload,
        }],
    )
}
