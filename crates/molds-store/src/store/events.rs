//! Event stream reads, follow polling, and extension event emission.
//!
//! `emit` always means an extension (`ext.*`) event; core events are appended
//! by `store/event_append.rs`.

use super::{ReadSurface, Store};
use crate::error::{Result, StoreError};
use crate::store::stored_json::storable_json;
use crate::store::transaction::{begin_gated_write, begin_read};
use molds_contract::EventsPageLimit;
use molds_contract::doc::SectionName;
use molds_contract::events::{
    EXTENSION_EVENT_PAYLOAD_MAX_BYTES, EventCursor, EventType, ExtensionEventType,
    SECTION_EVENT_TYPES,
};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::name;
use molds_contract::results::{EmitResult, Event, EventsResult};
use postgres::error::SqlState;
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{ToSql, Type};
use postgres::{Row, Transaction};
use serde_json::Value;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// Which events a read returns. The default returns the whole project stream.
#[derive(Debug, Clone, Default)]
pub struct EventsFilter {
    /// Only events of this mold, named by its sequence within the project.
    pub mold_seq: Option<i64>,
    /// Only events of this type. A type-filtered page answers for every event
    /// up to the stream tail it read, matching or not: once no matching event
    /// is left, its `resume_cursor` is that tail, so a reader resuming from it
    /// never rescans the other types' events it skipped.
    pub event_type: Option<EventType>,
    /// Only the section events ([`SECTION_EVENT_TYPES`]) that wrote this
    /// section name, read through the `events_by_section` index. Bounded by
    /// the stream tail like `event_type`; with `event_type`, that type must
    /// be a section event type.
    pub section: Option<SectionName>,
}

impl EventsFilter {
    /// Whether the filter can skip events between two that it returns, so a
    /// page is bounded by the stream tail it read and resumes past it. A mold
    /// filter alone keeps the cursor at the last returned event.
    fn bounded_by_tail(&self) -> bool {
        self.event_type.is_some() || self.section.is_some()
    }

    fn validate_events_filter(&self) -> Result<()> {
        if self.section.is_some()
            && let Some(event_type) = &self.event_type
            && !event_type.is_section_event()
        {
            return Err(StoreError::Invalid(format!(
                "a section filter returns only {} events, not {}",
                SECTION_EVENT_TYPES.join(", "),
                event_type.as_str()
            )));
        }
        Ok(())
    }
}

/// `event_type in (...)` over [`SECTION_EVENT_TYPES`], written exactly as the
/// `events_by_section` partial index predicate in `schema.sql`: PostgreSQL
/// uses a partial index only when the query states its predicate.
fn section_event_type_predicate() -> String {
    let types = SECTION_EVENT_TYPES
        .iter()
        .map(|event_type| format!("'{event_type}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("event_type in ({types})")
}

pub(super) fn validate_extension_event_payload(payload: &Value) -> Result<()> {
    if serde_json::to_vec(payload)
        .expect("JSON values serialize")
        .len()
        > EXTENSION_EVENT_PAYLOAD_MAX_BYTES
    {
        return Err(StoreError::Invalid(
            "extension event payload exceeds 256 KiB".to_string(),
        ));
    }
    Ok(())
}

/// The project's id and stream epoch. Event reads filter on the id, which
/// leads the events key on both surfaces, never on the project name.
fn project_stream(
    txn: &mut Transaction<'_>,
    project: &str,
    surface: ReadSurface,
) -> Result<(i32, String)> {
    let sql = match surface {
        ReadSurface::ApiV1 => "select project_id, epoch from api_v1.projects where project = $1",
        ReadSurface::PrivateTables => "select id, stream_epoch from projects where name = $1",
    };
    let row = txn
        .query_typed_opt(sql, &[(&project, Type::TEXT)])?
        .ok_or_else(|| StoreError::NotFound(format!("project {project:?}")))?;
    Ok((row.get(0), row.get(1)))
}

fn events_source(surface: ReadSurface) -> &'static str {
    match surface {
        ReadSurface::ApiV1 => "api_v1.events where project_id = $1",
        ReadSurface::PrivateTables => "events where project_id = $1",
    }
}

/// Sequence of the newest event, or 0 for an empty stream. Spelled as a
/// one-row backward read because `max(seq)` over the `api_v1` view walks the
/// whole project stream.
fn stream_tail(txn: &mut Transaction<'_>, project_id: i32, surface: ReadSurface) -> Result<i64> {
    let source = events_source(surface);
    Ok(txn
        .query_typed_opt(
            &format!("select seq from {source} order by seq desc limit 1"),
            &[(&project_id, Type::INT4)],
        )?
        .map_or(0, |row| row.get(0)))
}

/// One filtered page query over a project's events. Conditions are added only
/// for the filters in use, so PostgreSQL sees plain equalities and picks
/// `events_by_mold`, `events_by_type`, or `events_by_section` for them.
struct EventsPageQuery {
    sql: String,
    params: Vec<(Box<dyn ToSql + Sync>, Type)>,
}

impl EventsPageQuery {
    /// Callers validate `filter` first (`validate_events_filter`).
    fn new(surface: ReadSurface, project_id: i32, filter: &EventsFilter) -> EventsPageQuery {
        let mut query = EventsPageQuery {
            sql: format!(
                "select seq, event_type, mold_seq, payload, actor, session_principal,
                        to_char(created_at at time zone 'utc',
                                'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                 from {}",
                events_source(surface)
            ),
            params: vec![(Box::new(project_id), Type::INT4)],
        };
        if let Some(mold_seq) = filter.mold_seq {
            query.and("mold_seq =", mold_seq, Type::INT8);
        }
        if let Some(event_type) = &filter.event_type {
            query.and("event_type =", event_type.as_str().to_string(), Type::TEXT);
        }
        if let Some(section) = &filter.section {
            write!(query.sql, " and {}", section_event_type_predicate()).expect("String writes");
            query.and(
                "payload ->> 'section' =",
                section.as_str().to_string(),
                Type::TEXT,
            );
        }
        query
    }

    /// Add `and <condition> $n` with `value` bound as the next parameter.
    fn and(&mut self, condition: &str, value: impl ToSql + Sync + 'static, ty: Type) {
        self.params.push((Box::new(value), ty));
        write!(self.sql, " and {condition} ${}", self.params.len()).expect("String writes");
    }

    /// Run the query in `order` (`asc` or `desc` by sequence), returning at
    /// most `limit` rows.
    fn fetch(mut self, txn: &mut Transaction<'_>, order: &str, limit: i64) -> Result<Vec<Row>> {
        self.params.push((Box::new(limit), Type::INT8));
        write!(
            self.sql,
            " order by seq {order} limit ${}",
            self.params.len()
        )
        .expect("String writes");
        let params = self
            .params
            .iter()
            .map(|(value, ty)| (value.as_ref() as &(dyn ToSql + Sync), ty.clone()))
            .collect::<Vec<_>>();
        Ok(txn.query_typed(&self.sql, &params)?)
    }
}

fn event_from_row(row: Row, epoch: &str, project: &str) -> Result<Event> {
    let seq: i64 = row.get(0);
    Ok(Event {
        cursor: EventCursor::new(epoch, project, seq)?,
        seq,
        event_type: row.get(1),
        mold: row
            .get::<_, Option<i64>>(2)
            .map(|mold| format!("{project}-{mold}")),
        payload: row.try_get(3)?,
        actor: row.get(4),
        session_principal: row.get(5),
        created_at: row.get(6),
    })
}

fn mold_events_channel(project_id: i32, mold_seq: i64) -> String {
    format!("molds_mold_{project_id}_{mold_seq}")
}

impl Store {
    /// Establish the session-level wake-up hint used by follow mode.
    /// Polls still carry correctness; LISTEN only reduces latency.
    pub fn events_follow_listen(&mut self) -> Result<()> {
        let txn = begin_read(&mut self.connection)?;
        txn.commit()?;
        self.connection
            .batch_execute(&format!("listen {}", name::EVENTS_CHANNEL))?;
        Ok(())
    }

    /// Establish either the project-wide follow hint (`mold_seq == None`) or a
    /// targeted per-mold follow channel (`mold_seq == Some(seq)`) that wakes
    /// only when that specific mold receives an event.
    pub fn events_follow_listen_for_mold(
        &mut self,
        project: &str,
        mold_seq: Option<i64>,
        surface: ReadSurface,
    ) -> Result<()> {
        let Some(mold_seq) = mold_seq else {
            return self.events_follow_listen();
        };
        let mut txn = begin_read(&mut self.connection)?;
        let (project_id, _) = project_stream(&mut txn, project, surface)?;
        txn.commit()?;
        let channel = mold_events_channel(project_id, mold_seq);
        self.connection
            .batch_execute(&format!("listen {channel}"))?;
        Ok(())
    }

    /// Cursor at the current tail, used when `--follow` omits `--since`.
    pub fn events_follow_cursor(
        &mut self,
        project: &str,
        surface: ReadSurface,
    ) -> Result<EventCursor> {
        let mut txn = begin_read(&mut self.connection)?;
        let (project_id, epoch) = project_stream(&mut txn, project, surface)?;
        let tail = stream_tail(&mut txn, project_id, surface)?;
        txn.commit()?;
        Ok(EventCursor::new(&epoch, project, tail)?)
    }

    /// Stable beginning of the current project stream.
    pub fn events_start_cursor(
        &mut self,
        project: &str,
        surface: ReadSurface,
    ) -> Result<EventCursor> {
        let mut txn = begin_read(&mut self.connection)?;
        let (_, epoch) = project_stream(&mut txn, project, surface)?;
        txn.commit()?;
        Ok(EventCursor::new(&epoch, project, 0)?)
    }

    /// One follow iteration: poll, bounded wait for this project's hint,
    /// then poll again. No transaction is held across the wait.
    pub fn events_follow_cycle(
        &mut self,
        project: &str,
        cursor: &EventCursor,
        limit: i64,
        poll_timeout: Duration,
        surface: ReadSurface,
    ) -> Result<EventsResult> {
        self.events_follow_cycle_filtered(
            project,
            &EventsFilter::default(),
            cursor,
            limit,
            poll_timeout,
            surface,
        )
    }

    /// One follow iteration returning only events that match `filter`. The
    /// wait is woken per mold when the filter names one, otherwise by any
    /// write to the project; event types and sections never narrow the
    /// wake-up.
    pub fn events_follow_cycle_filtered(
        &mut self,
        project: &str,
        filter: &EventsFilter,
        cursor: &EventCursor,
        limit: i64,
        poll_timeout: Duration,
        surface: ReadSurface,
    ) -> Result<EventsResult> {
        if poll_timeout.is_zero() {
            return Err(StoreError::Invalid(
                "events follow poll timeout must be positive".to_string(),
            ));
        }
        match self.events_follow_cycle_connected(
            project,
            filter,
            cursor,
            limit,
            poll_timeout,
            surface,
        ) {
            Err(error) if self.connection.is_closed() || is_connection_loss(&error) => {
                let mut replacement =
                    crate::connection::connect_config(&self.connection_config)?.into();
                Self::assert_connection(
                    &mut replacement,
                    self.installation_id.as_deref(),
                    self.session_principal.as_deref(),
                )?;
                self.connection = replacement;
                self.events_follow_listen_for_mold(project, filter.mold_seq, surface)?;
                self.events_since_filtered(project, filter, cursor, limit, surface)
            }
            result => result,
        }
    }

    fn events_follow_cycle_connected(
        &mut self,
        project: &str,
        filter: &EventsFilter,
        cursor: &EventCursor,
        limit: i64,
        poll_timeout: Duration,
        surface: ReadSurface,
    ) -> Result<EventsResult> {
        // Hints already received are answered by the poll below; left queued,
        // each would end the wait at once and cost another pair of polls.
        while self.connection.notifications().iter().next()?.is_some() {}
        let first = self.events_since_filtered(project, filter, cursor, limit, surface)?;
        if first.reset_required || !first.events.is_empty() {
            return Ok(first);
        }
        wait_for_hint(project, poll_timeout, |remaining| {
            Ok(self
                .connection
                .notifications()
                .timeout_iter(remaining)
                .next()?
                .map(|hint| hint.payload().to_string()))
        })?;
        self.events_since_filtered(project, filter, cursor, limit, surface)
    }

    /// Bounded recent tail, ascending, with a resume cursor on every event.
    /// Test entry point; production calls [`Store::events_tail_page`].
    pub fn events_tail(
        &mut self,
        project: &str,
        limit: i64,
        surface: ReadSurface,
    ) -> Result<Vec<Event>> {
        Ok(self.events_tail_page(project, limit, surface)?.events)
    }

    /// Return a bounded recent page with its stream metadata.
    pub fn events_tail_page(
        &mut self,
        project: &str,
        limit: i64,
        surface: ReadSurface,
    ) -> Result<EventsResult> {
        self.events_tail_page_filtered(project, &EventsFilter::default(), limit, surface)
    }

    /// Return a bounded recent page of the events that match `filter`.
    pub fn events_tail_page_filtered(
        &mut self,
        project: &str,
        filter: &EventsFilter,
        limit: i64,
        surface: ReadSurface,
    ) -> Result<EventsResult> {
        let limit = EventsPageLimit::from_i64(limit)?;
        filter.validate_events_filter()?;
        let mut txn = begin_read(&mut self.connection)?;
        let (project_id, epoch) = project_stream(&mut txn, project, surface)?;
        let mut query = EventsPageQuery::new(surface, project_id, filter);
        // A type- or section-filtered page is bounded by the tail it read, so
        // the page answers for exactly the events up to that tail and can
        // resume there.
        let scanned_through = if filter.bounded_by_tail() {
            let tail = stream_tail(&mut txn, project_id, surface)?;
            query.and("seq <=", tail, Type::INT8);
            Some(tail)
        } else {
            None
        };
        let rows = query.fetch(&mut txn, "desc", limit.as_i64() + 1)?;
        let mut events = rows
            .into_iter()
            .map(|row| event_from_row(row, &epoch, project))
            .collect::<Result<Vec<_>>>()?;
        txn.commit()?;
        let has_earlier = events.len() > limit.as_i64() as usize;
        events.truncate(limit.as_i64() as usize);
        events.reverse();
        let start_cursor = EventCursor::new(&epoch, project, 0)?;
        let resume_cursor = match scanned_through {
            Some(tail) => EventCursor::new(&epoch, project, tail)?,
            None => events
                .last()
                .map(|event| event.cursor.clone())
                .unwrap_or_else(|| start_cursor.clone()),
        };
        Ok(EventsResult {
            events,
            start_cursor,
            resume_cursor,
            reset_required: false,
            has_earlier,
            has_more: false,
        })
    }

    /// Resume exclusively after a cursor or request a projection reset.
    pub fn events_since(
        &mut self,
        project: &str,
        cursor: &EventCursor,
        limit: i64,
        surface: ReadSurface,
    ) -> Result<EventsResult> {
        self.events_since_filtered(project, &EventsFilter::default(), cursor, limit, surface)
    }

    /// Resume exclusively after a cursor, returning only events that match
    /// `filter`.
    pub fn events_since_filtered(
        &mut self,
        project: &str,
        filter: &EventsFilter,
        cursor: &EventCursor,
        limit: i64,
        surface: ReadSurface,
    ) -> Result<EventsResult> {
        let limit = EventsPageLimit::from_i64(limit)?;
        filter.validate_events_filter()?;
        if cursor.project() != project {
            return Err(StoreError::Invalid(format!(
                "cursor belongs to project {:?}, not {project:?}",
                cursor.project()
            )));
        }
        let cursor_seq = cursor.sequence();
        let mut txn = begin_read(&mut self.connection)?;
        let (project_id, epoch) = project_stream(&mut txn, project, surface)?;
        let source = events_source(surface);
        let tail = stream_tail(&mut txn, project_id, surface)?;
        let cursor_exists = cursor_seq == 0
            || txn
                .query_typed_one(
                    &format!("select exists(select 1 from {source} and seq = $2)"),
                    &[(&project_id, Type::INT4), (&cursor_seq, Type::INT8)],
                )?
                .get(0);
        let start_cursor = EventCursor::new(&epoch, project, 0)?;
        if cursor.epoch() != epoch || cursor_seq > tail || !cursor_exists {
            let resume_cursor = EventCursor::new(&epoch, project, tail)?;
            txn.commit()?;
            return Ok(EventsResult {
                events: Vec::new(),
                start_cursor,
                resume_cursor,
                reset_required: true,
                has_earlier: tail > 0,
                has_more: false,
            });
        }
        let mut query = EventsPageQuery::new(surface, project_id, filter);
        query.and("seq >", cursor_seq, Type::INT8);
        // Bounded by the tail read above, a type- or section-filtered page
        // answers for every event through it; see `EventsFilter::event_type`.
        let scanned_through = filter.bounded_by_tail().then_some(tail);
        if let Some(tail) = scanned_through {
            query.and("seq <=", tail, Type::INT8);
        }
        let rows = query.fetch(&mut txn, "asc", limit.as_i64() + 1)?;
        let mut events = rows
            .into_iter()
            .map(|row| event_from_row(row, &epoch, project))
            .collect::<Result<Vec<_>>>()?;
        let has_more = events.len() > limit.as_i64() as usize;
        events.truncate(limit.as_i64() as usize);
        let resume_cursor = match scanned_through {
            Some(tail) if !has_more => EventCursor::new(&epoch, project, tail)?,
            _ => events
                .last()
                .map(|event| event.cursor.clone())
                .unwrap_or_else(|| cursor.clone()),
        };
        txn.commit()?;
        Ok(EventsResult {
            events,
            start_cursor,
            resume_cursor,
            reset_required: false,
            has_earlier: cursor_seq > 0,
            has_more,
        })
    }

    /// Emit an idempotent `ext.*` event, as exposed by `molds events emit`.
    pub fn events_emit(
        &mut self,
        project: &str,
        event_type: &ExtensionEventType,
        payload: Value,
        idempotency_key: Option<&IdempotencyKey>,
    ) -> Result<EmitResult> {
        let payload = storable_json(&payload)?;
        validate_extension_event_payload(&payload)?;
        let event_type = event_type.as_str();
        let idempotency_key = idempotency_key.map(IdempotencyKey::as_str);
        let actor = self.actor.clone();
        // Extension events are outside profile policy: SQL callers of
        // api_v1.emit cannot be governed, so this path neither verifies the
        // profile runtime nor runs hooks.
        let mut txn = begin_gated_write(&mut self.connection)?;
        let row = txn
            .query_typed_one(
                "select cursor, seq, reused from api_v1.emit($1, $2, $3, $4, $5)",
                &[
                    (&project, Type::TEXT),
                    (&event_type, Type::TEXT),
                    (&payload, Type::JSONB),
                    (&actor, Type::TEXT),
                    (&idempotency_key, Type::TEXT),
                ],
            )
            .map_err(|error| match error.code() {
                Some(code) if *code == SqlState::LOCK_NOT_AVAILABLE => StoreError::WriteLockBusy,
                Some(code) if *code == SqlState::UNIQUE_VIOLATION => StoreError::KeyMismatch,
                Some(code) if *code == SqlState::NO_DATA_FOUND => {
                    StoreError::NotFound(format!("project {project:?}"))
                }
                // api_v1.emit raises this SQLSTATE only for an archived project.
                Some(code) if *code == SqlState::OBJECT_NOT_IN_PREREQUISITE_STATE => {
                    StoreError::ProjectArchived {
                        project: project.to_string(),
                    }
                }
                // api_v1.emit raises this SQLSTATE with its own safe message.
                Some(code) if *code == SqlState::INVALID_PARAMETER_VALUE => StoreError::Invalid(
                    error
                        .as_db_error()
                        .expect("SQLSTATE errors come from the server")
                        .message()
                        .to_string(),
                ),
                _ => StoreError::Db(error),
            })?;
        let cursor_text: String = row.get(0);
        let seq = row.get(1);
        let cursor = EventCursor::parse(&cursor_text)
            .map_err(|error| StoreError::Environment(error.to_string()))?;
        if cursor.project() != project || cursor.sequence() != seq {
            return Err(StoreError::Environment(
                "api_v1.emit returned a cursor inconsistent with its project or sequence"
                    .to_string(),
            ));
        }
        let result = EmitResult {
            cursor,
            seq,
            reused: row.get(2),
        };
        txn.commit()?;
        Ok(result)
    }
}

/// Wait until a wake-up hint for `project` arrives or `timeout` has passed.
/// `next_hint` waits up to the time it is given for the next notification on
/// the events channel and returns its payload, or `None` when that time ran
/// out. Every project notifies the one channel with its name as the payload,
/// so a hint for another project must leave the wait running: a follower
/// that it ended would poll in step with the whole installation's writes.
fn wait_for_hint(
    project: &str,
    timeout: Duration,
    mut next_hint: impl FnMut(Duration) -> Result<Option<String>>,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        if next_hint(remaining)?.is_none_or(|hint| hint == project) {
            return Ok(());
        }
    }
}

fn is_connection_loss(error: &StoreError) -> bool {
    let StoreError::Db(error) = error else {
        return false;
    };
    error.is_closed()
        || error.code().is_none()
        || matches!(
            error.code(),
            Some(code)
                if *code == SqlState::ADMIN_SHUTDOWN
                    || *code == SqlState::CRASH_SHUTDOWN
                    || *code == SqlState::CANNOT_CONNECT_NOW
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hints arrive from a script instead of a database, so what ends the
    /// wait is decided by the filter alone and not by how fast anything ran.
    #[test]
    fn only_the_followed_projects_hint_or_the_timeout_ends_a_follow_wait() {
        let asked_until_done = |hints: &[Option<&str>]| {
            let mut hints = hints.iter();
            let mut asked = 0;
            wait_for_hint("followed", Duration::from_secs(3600), |_| {
                asked += 1;
                Ok(hints
                    .next()
                    .expect("the wait went on past its last scripted hint")
                    .map(str::to_string))
            })
            .unwrap();
            asked
        };
        // Other projects' hints are passed over; the followed project's ends
        // the wait, and so does a wait for the next hint that times out.
        assert_eq!(
            asked_until_done(&[Some("other"), Some("followed-too"), Some("followed")]),
            3
        );
        assert_eq!(asked_until_done(&[Some("other"), None]), 2);
        assert_eq!(asked_until_done(&[Some("followed"), Some("other")]), 1);
    }

    /// A section read uses `events_by_section` only while its type predicate
    /// is the index's partial predicate; reordering either side makes every
    /// section read scan the project's events.
    #[test]
    fn section_reads_state_the_events_by_section_index_predicate() {
        let schema = include_str!("../schema.sql");
        let index = &schema[schema
            .find("create index events_by_section")
            .expect("schema.sql defines events_by_section")..];
        let index = &index[..index.find(';').expect("the index statement ends")];
        assert!(
            index.contains(&format!("where {}", section_event_type_predicate())),
            "{index}"
        );
    }
}
