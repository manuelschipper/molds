use crate::app::{ensure_trailing_lf, render_result};
use crate::args::{EventsArgs, EventsCommand};
use crate::cli_error::CliError;
use crate::commands::input;
use crate::config::RuntimeConfig;
use molds_contract::EventsPageLimit;
use molds_contract::events::{EXTENSION_EVENT_PAYLOAD_MAX_BYTES, EventCursor};
use molds_contract::json_value::parse_json_value;
use molds_contract::results::EventsResult;
use molds_store::{EventsFilter, ReadSurface, Store};
use serde_json::Value;
use std::io::{self, IsTerminal, Write};
use std::time::Duration;

const FOLLOW_POLL: Duration = Duration::from_secs(5);

pub(crate) fn prepare_emit_payload(args: &EventsArgs) -> Result<Option<Value>, CliError> {
    let Some(EventsCommand::Emit(args)) = &args.command else {
        return Ok(None);
    };
    if let Some(payload) = &args.payload {
        return parse_argument_payload(payload).map(Some);
    }
    let bytes = input::read_input_bytes(
        args.stdin,
        args.file.as_deref(),
        EXTENSION_EVENT_PAYLOAD_MAX_BYTES,
        "event JSON",
    )?;
    let source = input::input_source_label(args.stdin, args.file.as_deref());
    parse_payload(&bytes, &source).map(Some)
}

fn parse_argument_payload(payload: &str) -> Result<Value, CliError> {
    input::reject_oversized_input(
        payload.len(),
        EXTENSION_EVENT_PAYLOAD_MAX_BYTES,
        "event JSON",
        "argument",
    )?;
    parse_payload(payload.as_bytes(), "argument")
}

fn parse_payload(bytes: &[u8], source: &str) -> Result<Value, CliError> {
    let invalid = |error: &dyn std::fmt::Display| {
        CliError::invalid(format!(
            "invalid event JSON from {source} (expected one JSON value): {error}"
        ))
    };
    let text = std::str::from_utf8(bytes).map_err(|error| invalid(&error))?;
    parse_json_value(text).map_err(|error| invalid(&error))
}

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: &EventsArgs,
    prepared_payload: Option<Value>,
    json: bool,
) -> Result<String, CliError> {
    if let Some(EventsCommand::Emit(args)) = &args.command {
        let project = config.require_selected_project(explicit_project)?;
        let payload = prepared_payload.expect("event payload is prepared before database work");
        let result = store.events_emit(
            &project,
            &args.event_type,
            payload,
            args.idempotency.idempotency_key.as_ref(),
        )?;
        let human = format!("{}\t{}\n", result.cursor, result.seq);
        return render_result(json, &result, human);
    }
    let (project, mold_seq) = match &args.mold {
        Some(mold) => {
            config.assert_mold_project(mold.project(), explicit_project)?;
            (mold.project().to_string(), Some(mold.seq()))
        }
        None => (config.require_selected_project(explicit_project)?, None),
    };
    let filter = EventsFilter {
        mold_seq,
        event_type: args.event_type.clone(),
        section: args.section.clone(),
    };
    let surface = config.read_surface();
    if args.follow {
        follow(
            store,
            &project,
            &filter,
            args.since.as_ref(),
            args.from_start,
            args.limit,
            surface,
            json,
        )?;
        return Ok(String::new());
    }
    match (&args.since, args.from_start) {
        (Some(cursor), _) => {
            let result = store.events_since_filtered(
                &project,
                &filter,
                cursor,
                args.limit.as_i64(),
                surface,
            )?;
            refuse_reset(&result)?;
            let human = render_events(&result);
            render_result(json, &result, human)
        }
        (None, true) => {
            let cursor = store.events_start_cursor(&project, surface)?;
            let result = store.events_since_filtered(
                &project,
                &filter,
                &cursor,
                args.limit.as_i64(),
                surface,
            )?;
            let human = render_events(&result);
            render_result(json, &result, human)
        }
        (None, false) => {
            let result =
                store.events_tail_page_filtered(&project, &filter, args.limit.as_i64(), surface)?;
            let human = render_events(&result);
            render_result(json, &result, human)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn follow(
    store: &mut Store,
    project: &str,
    filter: &EventsFilter,
    since: Option<&EventCursor>,
    from_start: bool,
    limit: EventsPageLimit,
    surface: ReadSurface,
    json: bool,
) -> Result<(), CliError> {
    store.events_follow_listen_for_mold(project, filter.mold_seq, surface)?;
    let mut cursor = match since {
        Some(cursor) => cursor.clone(),
        None if from_start => store.events_start_cursor(project, surface)?,
        None => store.events_follow_cursor(project, surface)?,
    };
    loop {
        let result = store.events_follow_cycle_filtered(
            project,
            filter,
            &cursor,
            limit.as_i64(),
            FOLLOW_POLL,
            surface,
        )?;
        refuse_reset(&result)?;
        let mut output = if json {
            render_result(true, &result, String::new())?
        } else {
            render_events(&result)
        };
        if !output.is_empty() && !result.events.is_empty() {
            let mut stdout = io::stdout().lock();
            if !json && stdout.is_terminal() {
                output = crate::terminal::sanitize(&output);
            }
            stdout.write_all(output.as_bytes())?;
            stdout.flush()?;
        }
        cursor = result.resume_cursor;
    }
}

fn refuse_reset(result: &molds_contract::results::EventsResult) -> Result<(), CliError> {
    if result.reset_required {
        return Err(CliError::reset_required(result.start_cursor.clone()));
    }
    Ok(())
}

fn render_events(result: &EventsResult) -> String {
    let mut lines = result
        .events
        .iter()
        .map(|event| {
            // The actor is a label any writer chooses; the principal is the
            // database role that wrote the event, which tells an app write
            // from an `ext.*` emit. The label is escaped so that it cannot
            // pass for further columns, rows, or that principal.
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                event.cursor,
                event.event_type,
                event.mold.as_deref().unwrap_or("-"),
                render_actor(&event.actor),
                event.session_principal,
                event.payload
            )
        })
        .collect::<Vec<_>>();
    lines.push(format!("resume_cursor\t{}", result.resume_cursor));
    lines.push(format!("has_earlier\t{}", result.has_earlier));
    lines.push(format!("has_more\t{}", result.has_more));
    ensure_trailing_lf(lines.join("\n"))
}

/// An actor label as one rendered column: a JSON string, in which a tab, a
/// newline, and every other control character is an escape. JSON leaves DEL
/// and the C1 controls raw, and a terminal obeys those too, so they are
/// escaped the same way. The stored label is unchanged.
fn render_actor(actor: &str) -> String {
    let mut rendered = String::new();
    for character in Value::from(actor).to_string().chars() {
        if character.is_control() {
            rendered.push_str(&format!("\\u{:04x}", u32::from(character)));
        } else {
            rendered.push(character);
        }
    }
    rendered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_payload_enforces_the_exact_raw_byte_boundary() {
        let exact = format!("\"{}\"", "x".repeat(EXTENSION_EVENT_PAYLOAD_MAX_BYTES - 2));
        assert_eq!(exact.len(), EXTENSION_EVENT_PAYLOAD_MAX_BYTES);
        assert_eq!(
            parse_argument_payload(&exact)
                .unwrap()
                .as_str()
                .unwrap()
                .len(),
            EXTENSION_EVENT_PAYLOAD_MAX_BYTES - 2
        );

        let oversized = format!("\"{}\"", "x".repeat(EXTENSION_EVENT_PAYLOAD_MAX_BYTES - 1));
        let error = parse_argument_payload(&oversized).unwrap_err();
        let rendered = error.render(false);
        assert!(rendered.contains("argument"));
        assert!(rendered.contains("256 KiB"));
    }
}
