//! Caller-owned sequential JSON Lines session framing. Bounds count UTF-8 bytes.
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

/// Session request frame bound in bytes (4 MiB): one JSON Lines request.
pub const SESSION_MAX_INPUT_BYTES: usize = 4 * 1024 * 1024;
/// Session response bound in bytes (16 MiB): the standard output and standard
/// error of one session command.
pub const SESSION_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Session request id bound in bytes.
pub const SESSION_MAX_ID_BYTES: usize = 128;
/// Session commands: the command paths a `molds session` frame may run,
/// published as `session_commands` in `molds schema --json`. This list is not
/// what refuses a command: `Command::allowed_in_session` in
/// `molds-cli/src/args.rs` is, and a unit test in
/// `molds-cli/src/commands/session.rs` keeps the two equal.
pub const SESSION_COMMANDS: &[&str] = &[
    "schema",
    "status",
    "sql",
    "read",
    "show",
    "list",
    "create",
    "title",
    "state",
    "set",
    "unset",
    "section set",
    "section append",
    "section remove",
    "apply",
    "edge add",
    "edge remove",
    "delete",
    "events",
    "events emit",
    "lease claim",
    "lease claim-next",
    "lease beat",
    "lease release",
    "batch",
    "profile show",
    "profile inspect",
    "profile audit",
    "profile activate",
];

/// Literal CLI arguments; ids must be unique for the lifetime of the child.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRequest {
    pub id: String,
    pub argv: Vec<String>,
    #[serde(default, deserialize_with = "session_stdin")]
    pub stdin: Option<String>,
}

/// Null ids identify malformed frames without a usable correlation id.
/// A terminal response ends the session; writes may already have committed.
/// The envelope is the command's own JSON text, so a frame carries exactly
/// what the one-shot command prints.
#[derive(Debug, Serialize)]
pub struct SessionResponse {
    pub id: Option<String>,
    pub exit_code: i32,
    pub envelope: Box<RawValue>,
    pub warnings: Vec<crate::results::PostWriteHookWarning>,
    pub terminal: bool,
}

fn session_stdin<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}
