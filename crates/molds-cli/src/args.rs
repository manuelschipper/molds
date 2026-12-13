use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{
    Arg, Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum, error::ErrorKind,
};
use molds_contract::doc::{MoldTitle, SectionName, WritableFieldKey};
use molds_contract::docs_topic::DocsTopicName;
use molds_contract::edge_type::EdgeType;
use molds_contract::events::{EventCursor, EventType, ExtensionEventType, SECTION_EVENT_TYPES};
use molds_contract::git_ref::GitRef;
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::lease_note::LeaseNote;
use molds_contract::lease_purpose::LeasePurpose;
use molds_contract::list_since_timestamp::ListSinceTimestamp;
use molds_contract::mold_id::MoldId;
use molds_contract::page_limit::QueryRowLimit;
use molds_contract::project_name::ProjectName;
use molds_contract::state_name::StateName;
use molds_contract::transition_mode::TransitionMode;
use molds_contract::type_name::TypeName;
use molds_contract::{EventsPageLimit, LeaseTtl, ListPageLimit, Revision};
use std::ffi::OsString;
use std::path::PathBuf;

const ABOUT: &str = "a programmable coordination layer for agents, built on Postgres";

const LONG_ABOUT: &str = "molds is a programmable coordination layer for agents, built on Postgres, and how swarms of agents share their work. It solves idempotency, concurrency, and history: retries with the same key replay their first result, stale writes fail, a late write carrying an expired lease token is refused, and every change is kept and streamed. Add states, rules, hooks, and commands to build what you want, or let your swarm decide how it self-organizes.";
const AFTER_HELP: &str = "Run `molds <command> --help` for exact syntax, `molds docs start` for setup, or `molds schema --json` for the machine contract.";

#[derive(Debug, Parser)]
#[command(
    name = "molds",
    version,
    about = ABOUT,
    long_about = LONG_ABOUT,
    after_help = AFTER_HELP
)]
pub struct Cli {
    /// Emit the versioned JSON result or error envelope.
    #[arg(long, global = true)]
    pub json: bool,

    /// The explicit project: the `--project` value from argv, never
    /// `MOLDS_PROJECT` or the directory binding.
    #[arg(skip)]
    pub project: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

/// Whether argv requests `--json` output before `--` (ignoring values consumed
/// by `--project`).
pub fn requests_json<I, T>(arguments: I) -> bool
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut arguments = arguments.into_iter().map(Into::into);
    let _program = arguments.next();
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            return false;
        }
        if argument == "--json" {
            return true;
        }
        if argument == "--project" {
            let _ = arguments.next();
        }
    }
    false
}

/// Parses argv. Global flags (`--json`, `--project`) are accepted anywhere
/// before `--` and moved to the root parser; everything after `--` is data.
pub fn parse_from<I, T>(arguments: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut arguments = arguments.into_iter().map(Into::into);
    let program = arguments.next().unwrap_or_else(|| OsString::from("molds"));
    let mut globals = Vec::new();
    let mut rest = Vec::new();
    let mut after_delimiter = false;
    while let Some(argument) = arguments.next() {
        if after_delimiter {
            rest.push(argument);
        } else if argument == "--" {
            after_delimiter = true;
            rest.push(argument);
        } else if argument == "--json" {
            globals.push(argument);
        } else if argument == "--project" {
            globals.push(argument);
            if let Some(value) = arguments.next() {
                globals.push(value);
            }
        } else if argument
            .to_str()
            .is_some_and(|value| value.starts_with("--project="))
        {
            globals.push(argument);
        } else {
            rest.push(argument);
        }
    }
    if rest.first().and_then(|value| value.to_str()) == Some("state")
        && rest
            .get(1)
            .and_then(|value| value.to_str())
            .is_some_and(|value| {
                matches!(
                    value,
                    "add"
                        | "remove"
                        | "rename"
                        | "list"
                        | "allow"
                        | "deny"
                        | "default"
                        | "initial"
                        | "mode"
                )
            })
    {
        let action = rest[1].to_string_lossy();
        return Err(parser_command().error(
            ErrorKind::InvalidSubcommand,
            format!(
                "`molds state` moves one mold; to manage the state vocabulary, use `molds states {action}`"
            ),
        ));
    }
    let mut matches = parser_command()
        .try_get_matches_from(std::iter::once(program).chain(globals).chain(rest))?;
    let project = matches.remove_one("__project");
    let mut cli = Cli::from_arg_matches_mut(&mut matches)?;
    cli.project = project;
    if let Command::Events(args) = &cli.command
        && args.section.is_some()
        && let Some(event_type) = &args.event_type
        && !event_type.is_section_event()
    {
        return Err(parser_command().error(
            ErrorKind::ArgumentConflict,
            format!(
                "`--section` returns only {} events; `--type {}` is none of them",
                SECTION_EVENT_TYPES.join(", "),
                event_type.as_str()
            ),
        ));
    }
    Ok(cli)
}

/// Built-in commands that do not accept `--project`, by clap name. Keep equal
/// to [`Command::accepts_project_option`], which states the same rule for a
/// parsed command.
const NO_PROJECT_OPTION_COMMANDS: &[&str] =
    &["init", "local", "projects", "sql", "read", "session"];

/// `profile` subcommands that act on the local package store rather than a
/// project, and so do not accept `--project`.
const NO_PROJECT_OPTION_PROFILE_COMMANDS: &[&str] = &["install", "inspect", "remove"];

impl Command {
    /// Whether the command accepts `--project`. `init`, `projects`,
    /// `local`, `sql`, `read`, `session`, and `profile install/inspect/remove` do not.
    pub(crate) fn accepts_project_option(&self) -> bool {
        if let Command::Profile(args) = self {
            return matches!(
                args.command,
                ProfileCommand::Show | ProfileCommand::Audit(_) | ProfileCommand::Activate(_)
            );
        }
        !matches!(
            self,
            Command::Session(_)
                | Command::Init(_)
                | Command::Local(_)
                | Command::Projects(_)
                | Command::Read(_)
                | Command::Sql(_)
        )
    }

    /// Whether the command may run inside `molds session`: the enforced form
    /// of the published `SESSION_COMMANDS`; a unit test in
    /// `commands/session.rs` keeps the two equal.
    pub(crate) fn allowed_in_session(&self) -> bool {
        match self {
            Command::Schema
            | Command::Status
            | Command::Sql(_)
            | Command::Read(_)
            | Command::Show(_)
            | Command::List(_)
            | Command::Create(_)
            | Command::Title(_)
            | Command::State(_)
            | Command::Set(_)
            | Command::Unset(_)
            | Command::Section(_)
            | Command::Apply(_)
            | Command::Edge(_)
            | Command::Delete(_)
            | Command::Lease(_)
            | Command::Batch(_) => true,
            Command::Events(args) => !args.follow,
            Command::Profile(args) => matches!(
                args.command,
                ProfileCommand::Show
                    | ProfileCommand::Inspect(_)
                    | ProfileCommand::Audit(_)
                    | ProfileCommand::Activate(_)
            ),
            _ => false,
        }
    }
}

fn parser_command() -> clap::Command {
    Cli::command()
        .arg(project_option())
        .mut_subcommands(|command| {
            if command.get_name() == "profile" {
                command.mut_subcommands(|subcommand| {
                    if NO_PROJECT_OPTION_PROFILE_COMMANDS.contains(&subcommand.get_name()) {
                        subcommand
                    } else {
                        add_project_option(subcommand)
                    }
                })
            } else if NO_PROJECT_OPTION_COMMANDS.contains(&command.get_name()) {
                command
            } else {
                add_project_option(command)
            }
        })
}

fn add_project_option(command: clap::Command) -> clap::Command {
    command
        .arg(project_option())
        .mut_subcommands(add_project_option)
}

fn project_option() -> Arg {
    Arg::new("__project")
        .long("project")
        .value_name("PROJECT")
        .help("Select a project without relying on directory configuration")
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Keep a caller-owned JSON Lines session on stdin/stdout.
    ///
    /// Requests run sequentially and reuse authenticated connections. Use separate
    /// children for lease/control and slow reads or hooks. Input frames are at most
    /// 4 MiB, ids 128 UTF-8 bytes, and responses 16 MiB (including LF). EOF completes
    /// the last request; cancellation closes connections. A lost response can hide
    /// a committed write: no reconnect or replay occurs. With --lifetime-fd, the
    /// session also ends at once, mid-request, when that descriptor reaches EOF.
    /// See `molds docs operations`.
    #[command(after_long_help = r#"Examples:
  echo '{"id":"1","argv":["sql","select 1"]}' | molds session
  echo '{"id":"2","argv":["batch","--file","ops.json","--rebase"]}' | molds session"#)]
    Session(SessionArgs),
    /// Initialize or upgrade the database and reconcile runtime roles.
    ///
    /// Set MOLDS_ADMIN_URL to a PostgreSQL superuser URL for your own database.
    /// A fresh installation prints the MOLDS_DATABASE_URL used by ordinary
    /// commands. With neither URL set, downloads, creates, and starts a local
    /// PostgreSQL under ~/.molds/postgres and saves the app URL to
    /// ~/.molds/database-url. Known older schema digests are upgraded in place;
    /// unknown digests are refused. See `molds docs setup` and `molds docs operations`.
    #[command(after_long_help = r#"Examples:
  molds init
  MOLDS_ADMIN_URL='<admin-url>' molds init
  MOLDS_ADMIN_URL='<admin-url>' MOLDS_DATABASE_URL='<app-url>' molds init --json"#)]
    Init(InitArgs),
    /// Back up, stop, or prune upgrade backups of the local PostgreSQL.
    ///
    /// Operates on ~/.molds/postgres without connecting or starting it first;
    /// injected database URLs do not select a server. `backup` and `stop` fail if no
    /// local cluster exists. No project is selected. See `molds docs operations` and
    /// `molds docs restore`.
    Local(LocalArgs),
    /// Create, archive, unarchive, or list projects.
    ///
    /// `create` registers one project without installing the schema or changing local
    /// selection. `archive` retires a project without destroying anything: its reads keep
    /// working and its writes are refused until `unarchive`. `list` reads the registered
    /// projects through the read-only API.
    #[command(after_long_help = r#"Examples:
  molds projects create other
  molds projects archive other
  molds projects list --archived --json"#)]
    Projects(ProjectsArgs),
    /// Manage project policy profiles.
    Profile(ProfileArgs),
    /// Create a mold.
    ///
    /// The mold has the project's default type unless `--type` names another,
    /// and keeps it for good. It starts in its type's default state unless
    /// `--state` names another.
    /// An idempotency key makes retries return the first result. Reusing it for
    /// different input fails.
    #[command(after_long_help = r#"Examples:
  molds create "Investigate flaky test"
  molds create "Ship the importer" --type epic
  molds create "Retry-safe work" --idempotency-key job-7-create --json"#)]
    Create(CreateArgs),
    /// Show a mold or its revision history.
    ///
    /// Prints round-trippable markdown you can edit and feed back to `apply`.
    /// `--revision N` prints a historical snapshot, `--revisions` lists them,
    /// `--section NAME` prints one section's raw content. See the exact format
    /// in `molds docs grammar`.
    ///
    /// With `--json`, a mold is `{document: {revision, title, state, fields,
    /// sections}, meta: {id, type, actor, created_at, updated_at, edges}}`
    /// (`show_result` in `molds schema --json`); `document.revision` is the
    /// next `--base-revision`.
    #[command(after_long_help = r#"Examples:
  molds show work-1
  molds show work-1 --section Findings
  molds show work-1 --revisions"#)]
    Show(ShowArgs),
    /// List molds in stable id order.
    ///
    /// Fields and exact named sections are opt-in. Pages default to 100
    /// molds, cap at 1000 molds and 256 KiB, and contain only complete
    /// molds. Repeat unchanged filters and the returned `next_after` value.
    #[command(after_long_help = r#"Examples:
  molds list --fields --section Output --limit 20 --json
  molds list --state open --after work-20 --section Evidence --json
  molds list --type task --state open"#)]
    List(ListArgs),
    /// Move a mold to another state.
    ///
    /// The target must be a state of the mold's type. When that type is
    /// restricted only allowed moves are legal; pre-write hooks apply in
    /// either mode (a denied move exits `policy_veto`).
    /// Required `--base-revision` guards against concurrent edits; `--rebase`
    /// applies a stale one when only other parts of the mold changed, which is
    /// right only if the decision behind the write still holds given the
    /// reported changes. Naming the current state succeeds unchanged without a
    /// new revision or event.
    #[command(after_long_help = r#"Examples:
  molds state work-1 review --base-revision 3
  molds state work-1 closed --base-revision 4 --idempotency-key job-7-close --json"#)]
    State(StateArgs),
    /// Manage one type's states and transitions.
    ///
    /// States are per-type rows; `--type` names the type, the project's
    /// default type when omitted. `add`/`remove`/`default`/`initial`
    /// change the vocabulary; `allow`/`deny` edit the transition allowlist.
    /// `mode` chooses whether rules apply: `open` (the default) allows every
    /// move and create state; `restricted` allows only listed moves (none
    /// when the allowlist is empty) and creates only in initial states.
    /// `remove` refuses a referenced or default-marked state. `rename OLD NEW`
    /// moves a state's markers, rules, and molds to a new name in one
    /// transaction: each mold in it, deleted ones included, gets one revision
    /// and a `core.state` event after the `core.states` event. A change that
    /// already holds, such as adding an existing state, denying an absent
    /// rule, or repeating a rename, succeeds as unchanged.
    #[command(after_long_help = r#"Examples:
  molds states add review
  molds states allow open review
  molds states initial review on
  molds states mode restricted
  molds states rename review check --type task --json
  molds states list --type epic"#)]
    States(StatesArgs),
    /// Manage project mold types.
    ///
    /// A type is a kind of mold with its own states, transition rules, and
    /// transition mode (see `molds states --type`). Every mold has one type,
    /// chosen at create and kept: renaming the type renames it. `create`
    /// without `--type` uses the default type. `add` gives a new type the
    /// starter states `open` (default) and `closed` in `open` mode. `remove`
    /// refuses a referenced or default type, or one another type's edge rule
    /// targets. `edges` edits a type's edge allowlist: which edges its molds
    /// may start, by edge type and target mold type, enforced like
    /// transitions only while the type is restricted. `rename OLD NEW` moves
    /// a type's states, rules, default marker, the edge rules that target it,
    /// and its molds to a new name in one transaction; no mold gets a
    /// revision, because the type is not part of a mold's document. A change
    /// that already holds succeeds as unchanged.
    #[command(after_long_help = r#"Examples:
  molds types add epic
  molds types default epic
  molds types edges allow task part-of epic
  molds types edges list task
  molds types list --json
  molds types rename epic initiative"#)]
    Types(TypesArgs),
    /// Set, append, or remove a text section.
    ///
    /// `set` replaces a section's content; `append` adds a separate Markdown
    /// block; `remove` deletes the section. After normalization, two non-empty
    /// bodies are joined with exactly one empty line. Any section name is
    /// allowed — the core ships no section vocabulary. Every content change
    /// creates one revision; identical content or removing an absent section
    /// is unchanged. `set` and `remove` require
    /// `--base-revision` and offer `--rebase`; `append` is the lock-free path
    /// and only offers the guard.
    #[command(after_long_help = r#"Examples:
  printf 'Fails under concurrent writes.' |
    molds section set work-1 Findings --stdin --base-revision 2
  molds section append work-1 Log --file notes.md --json
  molds section remove work-1 Draft --base-revision 3"#)]
    Section(SectionArgs),
    /// Apply a complete mold document.
    ///
    /// Applies a document produced by `show` in one transaction. Its revision
    /// rejects stale writes, and a header `id` naming another mold or a
    /// header `type` naming another type is refused. Missing fields and sections are deleted; missing
    /// `<!-- molds:end -->` refuses a truncated file. Edges change only through
    /// `edge`. See `molds docs grammar`.
    #[command(after_long_help = r#"Examples:
  molds show work-1 >work-1.md    # edit the file, then:
  molds apply work-1 --file work-1.md --json"#)]
    Apply(ApplyArgs),
    /// Set free-form JSON fields.
    ///
    /// Each argument is `key=<json>`; changed pairs share one revision and
    /// values already present are unchanged.
    /// `k=null` sets JSON null, distinct from removing the key with
    /// `unset`. A number that a 64-bit reader would
    /// alter, nesting past 64 levels, and NUL are refused; quote a large
    /// number as a string. Keys under the reserved `core.` prefix
    /// are refused; namespace extension keys as `ext.<name>.<key>`. Required
    /// `--base-revision` guards against concurrent edits; `--rebase` applies a
    /// stale one when none of these keys changed since, which is right only if
    /// the decision behind the write still holds given the reported changes.
    #[command(after_long_help = r#"Examples:
  molds set work-1 ext.ci.attempts=3 ext.ci.flaky=true --base-revision 3
  molds set work-1 ext.triage.owner='"dana"' --base-revision 4"#)]
    Set(SetArgs),
    /// Remove JSON fields.
    ///
    /// Each argument is a field key; removed keys share one revision and keys
    /// already absent are unchanged. Required `--base-revision` guards against
    /// concurrent edits; `--rebase` applies a stale one when none of these
    /// keys changed since, which is right only if the decision behind the write
    /// still holds given the reported changes.
    #[command(after_long_help = r#"Examples:
  molds unset work-1 ext.ci.attempts ext.ci.flaky --base-revision 4"#)]
    Unset(UnsetArgs),
    /// Add or remove a typed directed edge.
    ///
    /// Both endpoints must exist and be in the same project; `(from, type, to)`
    /// is unique; self-edges are refused. Edge types are free-form strings
    /// with no registry. An edge belongs to `<from>`: a change gives it a new
    /// revision, which optional `--base-revision` guards. Edges read back via
    /// `show`/`sql`. Adding an existing edge or removing an absent one succeeds
    /// as unchanged.
    /// `--lease` asserts a lease on `<from>`; a token for `<to>` fails
    /// `lease_stale`.
    #[command(after_long_help = r#"Examples:
  molds edge add work-2 blocks work-1
  molds edge remove work-2 blocks work-1 --json"#)]
    Edge(EdgeArgs),
    /// Delete a mold.
    ///
    /// Writes a tombstone revision. The mold leaves `list`, `show`,
    /// `api_v1.molds`, and `api_v1.molds_meta`; every later write to it fails `not_found`, though
    /// renaming its state revises it with another tombstone; its id is never
    /// reused. The tombstone and all history keep the mold's content,
    /// readable with `show --revisions` and `show --revision N`; only an
    /// administrator erases it (`molds docs redaction`). Its outgoing edges
    /// are removed and its leases end.
    /// A mold that other molds still have edges to is refused until those
    /// edges are removed. Any change since `--base-revision` conflicts.
    #[command(after_long_help = r#"Examples:
  molds delete work-7 --base-revision 3
  molds delete work-7 --base-revision 3 --idempotency-key cleanup-7 --json"#)]
    Delete(DeleteArgs),
    /// Claim, renew, or release work leases.
    ///
    /// `claim` atomically acquires `(mold, purpose)` and returns an opaque
    /// token plus a deadline; `claim-next` claims the next unleased matching
    /// mold (`{"claim": ... | null}`); `beat` renews a token (heartbeat about
    /// every TTL/3); `release` frees it. Stale leases are reclaimed lazily at
    /// the next claim — there is no sweeper. Pass the token as `--lease` on
    /// completion writes.
    #[command(after_long_help = r#"Examples:
  molds lease claim work-1 runner.build --ttl 120 --note "pid 4242 on build-3" --json
  molds lease claim-next runner.build --type task --state open --ttl 120 --json
  molds lease beat "$TOKEN"
  molds state work-1 closed --base-revision 9 --lease "$TOKEN""#)]
    Lease(LeaseArgs),
    /// Read or emit events.
    ///
    /// One commit-ordered, resumable per-project stream; cursors are
    /// `<epoch>:<project>:<seq>`. Bare `events` prints a bounded recent tail;
    /// `--from-start` begins a replay; `--since <cursor>` resumes exclusively
    /// after the last processed event; `--mold <id>` scopes reads and
    /// `--follow` wake-ups to one mold; `--type <type>` returns only events
    /// of one type and `--section <name>` only the section events that wrote
    /// one section name, and their `resume_cursor` moves past the events they
    /// skipped, even on an empty page; `--follow` tails via
    /// LISTEN/NOTIFY with a polling backstop. `emit` publishes an `ext.*`
    /// event. On `reset_required`, discard derived state and rebuild from
    /// `start_cursor`.
    #[command(after_long_help = r#"Examples:
  molds events --from-start --json
  molds events --since "$CURSOR" --follow
  molds events --mold work-1 --follow
  molds events --type ext.ci.finished --since "$CURSOR" --json
  molds events --section Review --from-start --json
  molds events emit ext.ci.finished '{"mold":"work-1"}'
  printf '%s' '{"mold":"work-1"}' | molds events emit ext.ci.finished --stdin
  molds events emit ext.ci.finished --file payload.json"#)]
    Events(EventsArgs),
    /// Apply one atomic JSON batch.
    ///
    /// Applies a JSON operation array in one transaction. Aliases let later
    /// operations refer to molds created earlier in the batch. Existing
    /// molds require one repeated `base_revision`; `section_append` and edges
    /// do not. Failures report a zero-based `operation_index` and `$[INDEX]`.
    /// `--lease` requires the batch to touch exactly one existing mold and
    /// create none, so it also excludes an edge to a second mold; moldless
    /// `emit` operations may accompany it. `--rebase` applies every stale
    /// `base_revision` whose mold changed only outside the batch's guarded
    /// writes, which is right only if the decision behind the write still holds
    /// given the reported changes.
    /// Run `molds schema --json` for the operation and result shapes.
    #[command(after_long_help = r#"Examples:
  molds batch --stdin --idempotency-key job-7-batch <<'EOF'
  [{"op":"create","title":"Subtask","as":"child"},
   {"op":"edge_add","from":"$child","edge_type":"part-of","to":"work-1"}]
  EOF
  molds batch --stdin <<'EOF'
  [{"op":"state","id":"work-1","state":"closed","base_revision":4},
   {"op":"field_set","id":"work-1","key":"done","value":true,"base_revision":4}]
  EOF"#)]
    Batch(BatchArgs),
    /// Run one bounded read-only query.
    ///
    /// Runs exactly one database-wide read-only statement as the ro role over
    /// the `api_v1.*` views. It has no selected-project context; filter
    /// `project_id` explicitly (see `molds docs cli`). Capped at `--limit` rows
    /// (default 100, at most 1000), 256 KiB, and a 5-second timeout;
    /// truncation is reported explicitly — add your own LIMIT, page with
    /// keyset conditions, or use a direct ro/ext connection for bulk reads. Rows are PostgreSQL jsonb
    /// text with exact numbers; see `molds docs cli`.
    #[command(after_long_help = r#"Examples:
  molds sql 'select id, title from api_v1.molds where project_id = (select project_id from api_v1.projects where project = $1) order by id limit 20' --param work --json"#)]
    Sql(SqlArgs),
    /// Run named read-only queries in one database snapshot.
    #[command(
        long_about = "Run 1–16 named queries on one read-role connection and one read-only REPEATABLE READ transaction. Like sql, this is database-wide: filter project_id explicitly.

Input: {\"queries\":[{\"name\":\"molds\",\"sql\":\"select * from api_v1.molds\",\"limit\":500}]}. Names must be nonempty and unique. Input is at most 256 KiB; each query returns at most its optional limit of rows (default 100, at most 1000) and 256 KiB with explicit truncation. The complete response is at most 4 MiB. The whole group has a five-second deadline, including lock waits. Any failure produces no partial group.

Separate requests never share a snapshot. Rendered output is one named result JSON object per line. See molds docs cli for the row format and molds docs operations for bounds.

Example:
  molds read --file queries.json --json"
    )]
    Read(ReadArgs),
    /// Read built-in or profile documentation.
    ///
    /// With no topic, lists the main built-ins and docs from the active profile.
    /// Main topics link narrower built-ins. Begin with `start` or `cli`.
    Docs(DocsArgs),
    /// Report health and resolved configuration.
    ///
    /// Returns what it can when a later check fails. Scripts should read
    /// typed `issues`; empty means healthy. This command writes nothing.
    #[command(after_long_help = r#"Examples:
  molds status
  molds status --project work --json"#)]
    Status,
    /// Print the machine contract and project vocabulary.
    ///
    /// `--json` prints verbs, operation, result, and event shapes, exits,
    /// environment, `api_v1` views, and the selected project's profile and
    /// vocabulary.
    Schema,
    /// Change a mold title.
    ///
    /// Sugar over the `title_set` batch operation. A changed title creates one
    /// revision; the current title succeeds unchanged. Required
    /// `--base-revision` is checked before either outcome; `--rebase` applies
    /// a stale one when the title did not change since, which is right only if
    /// the decision behind the write still holds given the reported changes.
    #[command(after_long_help = r#"Examples:
  molds title work-1 "Investigate flaky auth test" --base-revision 5"#)]
    Title(TitleArgs),
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Debug, Args)]
pub struct SessionArgs {
    /// Tie the session's life to its owner's: an inherited, readable file
    /// descriptor, normally the read end of a pipe whose write end only the
    /// owner holds.
    ///
    /// When it reaches EOF or fails to read, the owner is gone: the session
    /// stops at once, even mid-request, terminates every hook and auditor it
    /// started with its process group and the descendants that left it by
    /// `setsid`, and exits. Uncommitted work rolls back; a write that already
    /// committed stays committed, and its lost response is resolved with the
    /// original idempotency key. Bytes written to it are ignored. No child
    /// inherits it. A descriptor that is not open or not readable, or 0,
    /// which carries requests, fails `invalid` before any request is read.
    #[arg(long, value_name = "FD")]
    pub lifetime_fd: Option<std::os::fd::RawFd>,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Provision into a database that already holds objects molds does not
    /// own, accepting that `init` revokes PUBLIC privileges database-wide.
    #[arg(long)]
    pub allow_shared_database: bool,
    /// Replace all managed role passwords and print (or, locally, save) a new
    /// MOLDS_DATABASE_URL.
    ///
    /// Also ends the managed roles' running sessions on this database.
    /// Takes the server's `authentication_timeout` plus 5 s, to also end
    /// logins that were in progress with an old password. This is not a
    /// hard fence: for a credential believed compromised, block its network
    /// path until the reset returns. See `molds docs credentials`.
    #[arg(long)]
    pub reset_credentials: bool,
}

#[derive(Debug, Args)]
pub struct LocalArgs {
    #[command(subcommand)]
    pub command: LocalCommand,
}

#[derive(Debug, Subcommand)]
pub enum LocalCommand {
    /// Write an owner-only cold archive, refusing an existing FILE.
    ///
    /// Holds the server-start lock, stops PostgreSQL, and archives data/ and
    /// admin-url in an uncompressed tar. Restarts only if it was running,
    /// including after a copy failure. A fast stop ends in-flight commands.
    /// The archive is published atomically. Stop other callers first; the next
    /// ordinary command can start the server again. See `molds docs restore`.
    #[command(after_long_help = "Example:\n  molds local backup molds-local.tar --json")]
    Backup {
        /// New archive path, outside the PostgreSQL data directory.
        #[arg(value_name = "FILE")]
        file: PathBuf,
    },
    /// Stop PostgreSQL, succeeding when it is already stopped.
    ///
    /// Takes the server-start lock and performs a fast shutdown, ending other
    /// clients' in-flight commands. Never starts the server. A later ordinary
    /// command can start it again.
    #[command(after_long_help = "Example:\n  molds local stop --json")]
    Stop,
    /// List or prune the backup files local init writes before a schema upgrade.
    Backups(LocalBackupsArgs),
}

#[derive(Debug, Args)]
pub struct LocalBackupsArgs {
    #[command(subcommand)]
    pub command: LocalBackupsCommand,
}

#[derive(Debug, Subcommand)]
pub enum LocalBackupsCommand {
    /// List the backup files local init wrote to ~/.molds/backups/, oldest first.
    ///
    /// Init writes `<UTC time>-<source digest>.tar` and, beside it, a
    /// `.receipt.json` recording its size and SHA-256. Only archives with their
    /// receipt and its size are listed; any other file, such as a
    /// `molds local backup FILE` archive, is not, whatever its name. Links are
    /// not followed. A missing directory lists nothing.
    #[command(after_long_help = "Example:\n  molds local backups list --json")]
    List,
    /// Delete all but the newest N pre-upgrade backup files.
    ///
    /// Considers exactly the files `local backups list` shows and deletes the
    /// older ones with their receipts, oldest first; it never touches another
    /// file. First it checks each one's SHA-256 against its receipt, and if
    /// any differs, it deletes nothing and fails `environment`; --dry-run
    /// checks too. Deletion is permanent. Run with --dry-run first to see what
    /// would go. A failure while deleting stops at the file it names; files
    /// already deleted stay deleted, and running it again continues. See
    /// `molds docs operations`.
    #[command(
        after_long_help = "Examples:\n  molds local backups prune --keep 2 --dry-run --json\n  molds local backups prune --keep 2 --json"
    )]
    Prune {
        /// Number of newest backup files to keep; 0 deletes them all.
        #[arg(long, value_name = "N")]
        keep: usize,
        /// Report what would be deleted and delete nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Args)]
pub struct ProjectsArgs {
    #[command(subcommand)]
    pub command: ProjectsCommand,
}

#[derive(Debug, Subcommand)]
pub enum ProjectsCommand {
    /// Register a project without installing the schema or changing local selection.
    Create(ProjectsCreateArgs),
    /// Archive a project: keep every read working and refuse every write.
    ///
    /// Every write but `lease release` then fails `project_archived`, the project leaves
    /// `projects list`, and its name stays taken. It keeps pinning its profile package, so
    /// `profile remove` refuses that package; activate `default` before archiving to free
    /// it. Refused with `lease_held` while any lease in the project is live. Runs no profile
    /// hooks. Archiving an archived project reports `changed: false`.
    Archive(ProjectsArchiveArgs),
    /// Unarchive a project so it takes writes again.
    ///
    /// Runs no profile hooks. Unarchiving a project that is not archived reports
    /// `changed: false`.
    Unarchive(ProjectsArchiveArgs),
    /// List registered project names, leaving out archived projects.
    List(ProjectsListArgs),
}

#[derive(Debug, Args)]
pub struct ProjectsCreateArgs {
    /// Unique name matching [a-z][a-z0-9]{0,15}.
    pub project: ProjectName,
}

#[derive(Debug, Args)]
pub struct ProjectsArchiveArgs {
    /// The project to archive or unarchive.
    pub project: ProjectName,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct ProjectsListArgs {
    /// List only the archived projects instead.
    #[arg(long)]
    pub archived: bool,
}

#[derive(Debug, Args)]
pub struct CreateArgs {
    /// The mold title (its leading H1).
    pub title: MoldTitle,
    /// The mold's type; defaults to the project's default type.
    #[arg(long = "type", value_name = "TYPE")]
    pub mold_type: Option<TypeName>,
    /// Initial state; defaults to the type's default state.
    #[arg(long)]
    pub state: Option<StateName>,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// The mold id, e.g. `work-1`.
    pub id: MoldId,
    /// Print only this section's raw content.
    #[arg(long, value_name = "NAME", conflicts_with = "revisions")]
    pub section: Option<SectionName>,
    /// Print the stored snapshot as of revision N (no live metadata).
    #[arg(long, value_name = "N", conflicts_with = "revisions")]
    pub revision: Option<Revision>,
    /// List the mold's revisions instead of its content.
    #[arg(long, conflicts_with_all = ["section", "revision"])]
    pub revisions: bool,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only molds of this type.
    #[arg(long = "type", value_name = "TYPE")]
    pub mold_type: Option<TypeName>,
    /// Only molds in this state.
    #[arg(long)]
    pub state: Option<StateName>,
    /// Only molds updated at or after this RFC 3339 time (inclusive).
    /// Sub-microsecond boundaries round upward to database precision.
    #[arg(long, value_name = "RFC3339")]
    pub since: Option<ListSinceTimestamp>,
    /// Resume exclusively after this canonical mold id; its project is listed.
    #[arg(long, value_name = "ID")]
    pub after: Option<MoldId>,
    /// Maximum molds to return in id-ascending order (maximum 1000).
    #[arg(
        long,
        value_name = "N",
        default_value_t = ListPageLimit::DEFAULT,
        allow_hyphen_values = true
    )]
    pub limit: ListPageLimit,
    /// Include each mold's fields object, including an empty object.
    #[arg(long)]
    pub fields: bool,
    /// Include sections with this exact name; repeat for more names.
    #[arg(long, value_name = "NAME")]
    pub section: Vec<SectionName>,
}

#[derive(Debug, Args)]
pub struct StateArgs {
    /// The mold id.
    pub id: MoldId,
    /// Target state; must be a state of the mold's type.
    pub state: StateName,
    #[command(flatten)]
    pub write: GuardedWriteArgs,
}

#[derive(Debug, Args)]
pub struct StatesArgs {
    /// The type whose states to manage; defaults to the project's default type.
    #[arg(long = "type", value_name = "TYPE", global = true)]
    pub mold_type: Option<TypeName>,
    #[command(subcommand)]
    pub command: StatesCommand,
}

#[derive(Debug, Subcommand)]
pub enum StatesCommand {
    /// Add a state to the vocabulary.
    Add(StateNameArgs),
    /// Remove a state; refused while referenced or default-marked.
    Remove(StateNameArgs),
    /// List states and transition rules.
    List,
    /// Allow a `<from> <to>` transition (enforced only in restricted mode).
    Allow(StatePairArgs),
    /// Deny a transition by deleting its allow rule.
    Deny(StatePairArgs),
    /// Move the default-state marker to this state, which becomes initial.
    Default(StateNameArgs),
    /// Mark (`on`) or unmark (`off`) a state as initial; the default stays on.
    Initial(StateInitialArgs),
    /// Set whether the type's transition rules and initial markers are enforced.
    Mode(StatesModeArgs),
    /// Rename a state with its markers, rules, and molds; each mold gets a revision.
    Rename(StateRenameArgs),
}

#[derive(Debug, Args)]
pub struct TypesArgs {
    #[command(subcommand)]
    pub command: TypesCommand,
}

#[derive(Debug, Subcommand)]
pub enum TypesCommand {
    /// Add a type with the starter states.
    Add(TypeNameArgs),
    /// Remove a type with its states; refused while referenced or default.
    Remove(TypeNameArgs),
    /// List types with their states and transition rules.
    List,
    /// Make this type the project's default type.
    Default(TypeNameArgs),
    /// Manage which edges a type's molds may start.
    Edges(TypesEdgesArgs),
    /// Rename a type with its states, rules, and molds; no mold gets a revision.
    Rename(TypeRenameArgs),
}

#[derive(Debug, Args)]
pub struct TypesEdgesArgs {
    #[command(subcommand)]
    pub command: TypesEdgesCommand,
}

#[derive(Debug, Subcommand)]
pub enum TypesEdgesCommand {
    /// List a type's edge rules and transition mode.
    List(TypeArgs),
    /// Allow `<edge type> <target type>` edges from the type's molds
    /// (enforced only in restricted mode).
    Allow(EdgeRuleArgs),
    /// Deny edges by deleting their allow rule; existing edges stay.
    Deny(EdgeRuleArgs),
}

#[derive(Debug, Args)]
pub struct TypeArgs {
    /// Type name.
    pub name: TypeName,
}

#[derive(Debug, Args)]
pub struct EdgeRuleArgs {
    /// The type whose molds start the edges.
    #[arg(value_name = "TYPE")]
    pub name: TypeName,
    /// Edge type.
    pub edge_type: EdgeType,
    /// The type of the molds the edges end at.
    pub target_type: TypeName,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct TypeNameArgs {
    /// Type name.
    pub name: TypeName,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct TypeRenameArgs {
    /// Current type name.
    pub from: TypeName,
    /// New type name; must not exist yet.
    pub to: TypeName,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct StateRenameArgs {
    /// Current state name.
    pub from: StateName,
    /// New state name; must not exist in the type yet.
    pub to: StateName,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct StateNameArgs {
    /// State name.
    pub name: StateName,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct StateInitialArgs {
    /// State name.
    pub name: StateName,
    /// Whether a restricted type may create molds in this state.
    pub marker: InitialMarker,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum InitialMarker {
    On,
    Off,
}

#[derive(Debug, Args)]
pub struct StatesModeArgs {
    /// `open` allows every move and create state; `restricted` enforces the
    /// allowlist and initial markers.
    #[arg(value_parser = PossibleValuesParser::new(TransitionMode::NAMES)
        .map(|name| name.parse::<TransitionMode>().expect("a possible value")))]
    pub mode: TransitionMode,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct StatePairArgs {
    /// Source state name.
    pub from: StateName,
    /// Target state name.
    pub to: StateName,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct SectionArgs {
    #[command(subcommand)]
    pub command: SectionCommand,
}

#[derive(Debug, Subcommand)]
pub enum SectionCommand {
    /// Replace a section's content (creates it if absent).
    Set(SectionSetArgs),
    /// Append a separate Markdown block to a section.
    ///
    /// Input is normalized first. When existing and new content are both
    /// non-empty, molds inserts exactly one empty line between them.
    Append(SectionAppendArgs),
    /// Remove a section; an absent section succeeds unchanged.
    Remove(SectionRemoveArgs),
}

#[derive(Debug, Args)]
pub struct SectionRemoveArgs {
    /// The mold id.
    pub id: MoldId,
    /// Section name.
    pub name: SectionName,
    #[command(flatten)]
    pub write: GuardedWriteArgs,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false, args = ["stdin", "file"])]
pub struct SectionSetArgs {
    #[command(flatten)]
    pub target: SectionTargetArgs,
    #[command(flatten)]
    pub write: GuardedWriteArgs,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false, args = ["stdin", "file"])]
pub struct SectionAppendArgs {
    #[command(flatten)]
    pub target: SectionTargetArgs,
    #[command(flatten)]
    pub write: MoldWriteArgs,
}

#[derive(Debug, Args)]
pub struct SectionTargetArgs {
    /// The mold id.
    pub id: MoldId,
    /// Section name (any single-line, marker-free string).
    pub name: SectionName,
    /// Read at most 8 MiB of content from standard input.
    #[arg(long)]
    pub stdin: bool,
    /// Read at most 8 MiB of content from this file.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false, args = ["stdin", "file"])]
pub struct ApplyArgs {
    /// The mold id the document belongs to.
    pub id: MoldId,
    /// Read at most 8 MiB of document text from standard input.
    #[arg(long)]
    pub stdin: bool,
    /// Read at most 8 MiB of document text from this file.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub assertion: LeaseAssertionArgs,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct SetArgs {
    /// The mold id.
    pub id: MoldId,
    /// One or more `key=<json>` pairs, applied as a single revision. `core.`
    /// keys are reserved; `k=null` sets JSON null.
    #[arg(required = true, value_name = "KEY=JSON")]
    pub fields: Vec<String>,
    #[command(flatten)]
    pub write: GuardedWriteArgs,
}

#[derive(Debug, Args)]
pub struct UnsetArgs {
    /// The mold id.
    pub id: MoldId,
    /// One or more field keys, removed as a single revision. `core.` keys are
    /// reserved.
    #[arg(required = true, value_name = "KEY")]
    pub keys: Vec<WritableFieldKey>,
    #[command(flatten)]
    pub write: GuardedWriteArgs,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    /// The mold id.
    pub id: MoldId,
    /// Required compare-and-swap: delete only if the mold is still at
    /// revision N, else fail `cas_conflict`.
    #[arg(long, value_name = "N")]
    pub base_revision: Revision,
    #[command(flatten)]
    pub assertion: LeaseAssertionArgs,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct EdgeArgs {
    #[command(subcommand)]
    pub command: EdgeCommand,
}

#[derive(Debug, Subcommand)]
pub enum EdgeCommand {
    /// Add a typed directed edge `<from> <type> <to>`.
    Add(EdgeWriteArgs),
    /// Remove a typed directed edge.
    Remove(EdgeWriteArgs),
}

#[derive(Debug, Args)]
pub struct EdgeWriteArgs {
    /// Source mold id.
    pub from: MoldId,
    /// Free-form edge type (no registry).
    #[arg(value_name = "TYPE")]
    pub edge_type: EdgeType,
    /// Target mold id (same project as the source).
    pub to: MoldId,
    /// Compare-and-swap on `<from>`: apply only if it is still at revision N,
    /// else fail `cas_conflict`.
    #[arg(long, value_name = "N")]
    pub base_revision: Option<Revision>,
    #[command(flatten)]
    pub assertion: LeaseAssertionArgs,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct LeaseArgs {
    #[command(subcommand)]
    pub command: LeaseCommand,
}

#[derive(Debug, Subcommand)]
pub enum LeaseCommand {
    /// Acquire a lease on a mold; returns an opaque token and deadline.
    Claim(LeaseClaimArgs),
    /// Atomically claim the next available unleased mold matching optional
    /// type and state filters (`FOR UPDATE SKIP LOCKED`).
    ///
    /// An empty poll returns `claim: null` and succeeds without binding
    /// `--idempotency-key`, so the same key can claim work on a later poll.
    /// Molds that concurrent claimers have locked are skipped, so the queue
    /// can look empty briefly while their claims commit.
    ClaimNext(LeaseClaimNextArgs),
    /// Renew a held lease by its token (resets the deadline to now + TTL).
    Beat(LeaseBeatArgs),
    /// Release a held lease by its token.
    Release(LeaseReleaseArgs),
}

#[derive(Debug, Args)]
pub struct LeaseClaimArgs {
    /// The mold id to claim.
    pub id: MoldId,
    /// Free-form activity name; defaults to `work`. Namespace extensions like
    /// `runner.build` so independent activities can coexist on one mold.
    pub purpose: Option<LeasePurpose>,
    /// Seconds until the lease expires (judged by the database clock), at
    /// most 86400 (24 hours); renew before then.
    #[arg(
        long = "ttl",
        value_name = "SECS",
        default_value_t = LeaseTtl::DEFAULT
    )]
    pub ttl_seconds: LeaseTtl,
    /// Free-form description of the holder, beyond its actor label: one
    /// trimmed line of at most 1024 bytes. `lease_held` and `api_v1.leases`
    /// show it beside `holder`.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<LeaseNote>,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct LeaseClaimNextArgs {
    /// Free-form activity name; defaults to `work`.
    pub purpose: Option<LeasePurpose>,
    /// Claim only molds of this type.
    #[arg(long = "type", value_name = "TYPE")]
    pub mold_type: Option<TypeName>,
    /// Claim only molds currently in this state.
    #[arg(long, value_name = "STATE")]
    pub state: Option<StateName>,
    /// Seconds until the lease expires (judged by the database clock), at
    /// most 86400 (24 hours); renew before then.
    #[arg(
        long = "ttl",
        value_name = "SECS",
        default_value_t = LeaseTtl::DEFAULT
    )]
    pub ttl_seconds: LeaseTtl,
    /// Free-form description of the holder, beyond its actor label: one
    /// trimmed line of at most 1024 bytes.
    #[arg(long, value_name = "TEXT")]
    pub note: Option<LeaseNote>,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct LeaseBeatArgs {
    /// The lease token returned by `claim` or `claim-next`.
    pub token: String,
}

#[derive(Debug, Args)]
pub struct LeaseReleaseArgs {
    /// The lease token returned by `claim` or `claim-next`.
    pub token: String,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct EventsArgs {
    #[command(subcommand)]
    pub command: Option<EventsCommand>,
    /// Resume after this cursor (exclusive); a `<epoch>:<project>:<seq>` token.
    #[arg(long, value_name = "CURSOR")]
    pub since: Option<EventCursor>,
    /// Read a bounded page from the beginning of the current stream.
    #[arg(long, conflicts_with = "since")]
    pub from_start: bool,
    /// Keep streaming new events via LISTEN/NOTIFY with a polling backstop
    /// (requires a direct, unpooled connection).
    #[arg(long)]
    pub follow: bool,
    /// Return only events for this mold; with `--follow`, listens on a
    /// per-mold channel so writes to other molds do not wake this reader.
    #[arg(long, value_name = "ID")]
    pub mold: Option<MoldId>,
    /// Return only events of this type: a core type (`event_types` in
    /// `molds schema --json`) or `ext.*`. `resume_cursor` advances past the
    /// events of other types the page skipped. `--follow` still wakes on
    /// every write to the project (or to the `--mold`).
    #[arg(long = "type", value_name = "TYPE")]
    pub event_type: Option<EventType>,
    /// Return only `core.section_set`, `core.section_append`, and
    /// `core.section_remove` events that wrote this section name, across the
    /// project (or the `--mold`). With `--type`, the type must be one of
    /// those three. `resume_cursor` advances past the events the page
    /// skipped.
    #[arg(long, value_name = "NAME")]
    pub section: Option<SectionName>,
    /// Maximum events per page (maximum 100).
    #[arg(
        long,
        default_value_t = EventsPageLimit::DEFAULT,
        allow_hyphen_values = true
    )]
    pub limit: EventsPageLimit,
}

#[derive(Debug, Subcommand)]
pub enum EventsCommand {
    /// Publish an extension event from one JSON argument, stdin, or file.
    #[command(override_usage = "molds events emit [OPTIONS] <TYPE> <JSON|--stdin|--file <PATH>>")]
    Emit(EventsEmitArgs),
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false, args = ["payload", "stdin", "file"])]
pub struct EventsEmitArgs {
    /// Event type; must match `ext.[A-Za-z0-9._-]+` (max 200 bytes).
    #[arg(value_name = "TYPE")]
    pub event_type: ExtensionEventType,
    /// JSON payload source bytes (at most 256 KiB). The payload is a stored
    /// JSON value; `molds docs concepts` lists what is refused.
    #[arg(value_name = "JSON")]
    pub payload: Option<String>,
    /// Read at most 256 KiB of raw JSON from standard input.
    #[arg(long)]
    pub stdin: bool,
    /// Read at most 256 KiB of raw JSON from this file.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false, args = ["stdin", "file"])]
pub struct BatchArgs {
    /// Read at most 16 MiB of JSON operation array from standard input.
    #[arg(long)]
    pub stdin: bool,
    /// Read at most 16 MiB of JSON operation array from this file.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// Apply each stale `base_revision` at the mold's current revision when
    /// nothing the batch guards on that mold changed since; otherwise fail
    /// `cas_conflict` as without it. Use only if the decision behind the write
    /// still holds given the reported changes.
    #[arg(long)]
    pub rebase: bool,
    #[command(flatten)]
    pub assertion: LeaseAssertionArgs,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
#[group(required = true, multiple = false, args = ["stdin", "file"])]
pub struct ReadArgs {
    /// Read the bounded JSON query object from standard input.
    #[arg(long)]
    pub stdin: bool,
    /// Read the bounded JSON query object from this file.
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct SqlArgs {
    /// One database-wide read-only statement over `api_v1.*` (row limit /
    /// 256 KiB / 5-second caps; filter project_id and add your own LIMIT).
    pub query: String,
    /// Bind one text value to $1, $2, ... in order; repeat for each parameter.
    #[arg(long = "param", value_name = "TEXT")]
    pub params: Vec<String>,
    /// Most rows to return before reporting `row_cap` truncation (maximum 1000).
    #[arg(
        long,
        value_name = "N",
        default_value_t = QueryRowLimit::DEFAULT,
        allow_hyphen_values = true
    )]
    pub limit: QueryRowLimit,
}

#[derive(Debug, Args)]
pub struct DocsArgs {
    /// Topic to print; omit to list entry and discovered names and summaries.
    #[arg(value_name = "TOPIC")]
    pub topic: Option<DocsTopicName>,
}

#[derive(Debug, Args)]
pub struct ProfileArgs {
    #[command(subcommand)]
    pub command: ProfileCommand,
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// Install one profile from a local directory or pinned Git source.
    Install(ProfileInstallArgs),
    /// Inspect an exact locally installed profile.
    Inspect(ProfileSelectorArgs),
    /// Remove an exact locally installed profile.
    Remove(ProfileRemoveArgs),
    /// Show the selected project's active profile and local readiness.
    Show,
    /// Preview project-wide compliance with an installed profile.
    ///
    /// Judges every mold as the candidate's declared renames from the active
    /// version would leave it, and lists those renames with the molds each
    /// moves under `renames`.
    Audit(ProfileAuditArgs),
    /// Atomically audit and activate a profile, or return to default.
    ///
    /// A candidate declaring renames from the active version of the same
    /// profile moves the molds to their new names first, in the same
    /// transaction.
    Activate(ProfileActivateArgs),
}

#[derive(Debug, Args)]
pub struct ProfileInstallArgs {
    /// Local directory or Git source containing `molds-package.json` at its root.
    ///
    /// A Git source is `[user@]host:path`, a local repository, or an `https`,
    /// `http`, `ssh`, `git`, or `file` URL in canonical form (lowercase scheme
    /// and host, no default port). A source with a password, query, fragment,
    /// HTTP user, or any other scheme or remote helper is refused: authenticate
    /// with a Git credential helper or SSH key instead.
    pub source: String,
    /// Exact Git revision to fetch; required for Git and refused for local directories.
    #[arg(long = "ref", value_name = "REVISION")]
    pub git_ref: Option<GitRef>,
}

#[derive(Debug, Args)]
pub struct ProfileSelectorArgs {
    /// Exact installed profile selector in `NAME@VERSION` form.
    pub selector: String,
}

#[derive(Debug, Args)]
pub struct ProfileRemoveArgs {
    /// Exact installed profile selector in `NAME@VERSION` form.
    pub selector: String,
    /// Remove even when another or unreachable installation may still reference it.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct ProfileAuditArgs {
    /// Exact installed profile selector in `NAME@VERSION` form.
    pub selector: String,
    #[command(flatten)]
    pub config: ProfileConfigInput,
    /// Override the auditor's wall-clock budget in seconds.
    #[arg(long, value_name = "SECS")]
    pub audit_timeout_seconds: Option<u64>,
    /// Override the auditor's maximum JSON output size in bytes.
    #[arg(long, value_name = "BYTES")]
    pub audit_output_limit_bytes: Option<u64>,
}

#[derive(Debug, Args)]
pub struct ProfileActivateArgs {
    /// Exact installed `NAME@VERSION`, or the built-in `default`.
    pub selector: String,
    #[command(flatten)]
    pub config: ProfileConfigInput,
    /// Override the pre-write phase budget in seconds.
    #[arg(long, value_name = "SECS")]
    pub pre_write_budget_seconds: Option<u64>,
    /// Override the post-write phase budget in seconds.
    #[arg(long, value_name = "SECS")]
    pub post_write_budget_seconds: Option<u64>,
    /// Override one hook timeout as `PHASE:NAME=SECS`; repeat as needed.
    #[arg(long, value_name = "PHASE:NAME=SECS")]
    pub hook_timeout: Vec<String>,
    /// Override the authoritative auditor wall-clock budget in seconds.
    #[arg(long, value_name = "SECS")]
    pub audit_timeout_seconds: Option<u64>,
    /// Override the authoritative auditor output limit in bytes.
    #[arg(long, value_name = "BYTES")]
    pub audit_output_limit_bytes: Option<u64>,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
#[group(multiple = false, args = ["stdin", "file"])]
pub struct ProfileConfigInput {
    /// Read at most 64 KiB of profile configuration TOML from standard input.
    #[arg(long)]
    pub stdin: bool,
    /// Read at most 64 KiB of profile configuration TOML from this file.
    #[arg(long, value_name = "TOML")]
    pub file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct TitleArgs {
    /// The mold id.
    pub id: MoldId,
    /// The new title.
    pub title: MoldTitle,
    #[command(flatten)]
    pub write: GuardedWriteArgs,
}

/// Write options for the document-mutating verbs, where the compare-and-swap
/// guard is mandatory: every read and every write result already reports the
/// current revision, so a caller always has one to pass.
#[derive(Debug, Args)]
pub struct GuardedWriteArgs {
    /// Required compare-and-swap: apply only if the mold is still at
    /// revision N, else fail `cas_conflict`. Read the current revision with
    /// `show`, or reuse the one a previous write returned.
    #[arg(long, value_name = "N")]
    pub base_revision: Revision,
    /// When the base revision is stale but nothing this write targets
    /// changed since it, apply the write at the current revision instead of
    /// failing `cas_conflict`. Use only if the decision behind the write still
    /// holds given the reported changes.
    #[arg(long)]
    pub rebase: bool,
    #[command(flatten)]
    pub assertion: LeaseAssertionArgs,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct MoldWriteArgs {
    /// Compare-and-swap: apply only if the mold is still at revision N,
    /// else fail `cas_conflict`. Read the current revision with `show`.
    #[arg(long, value_name = "N")]
    pub base_revision: Option<Revision>,
    #[command(flatten)]
    pub assertion: LeaseAssertionArgs,
    #[command(flatten)]
    pub idempotency: IdempotencyArgs,
}

#[derive(Debug, Args)]
pub struct LeaseAssertionArgs {
    /// Assert this lease token is still alive and held; the write fails
    /// `lease_stale` if it has expired. Never required to write.
    #[arg(long, value_name = "TOKEN")]
    pub lease: Option<String>,
}

#[derive(Debug, Args)]
pub struct IdempotencyArgs {
    /// Replay-safe key (nonempty, max 1024 bytes), scoped to the project and
    /// stored forever: the same key returns the original result without
    /// re-executing; reusing it for a different request fails `key_mismatch`.
    #[arg(long, value_name = "KEY")]
    pub idempotency_key: Option<IdempotencyKey>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    fn rendered_help(arguments: &[&str]) -> String {
        let error = parse_from(arguments).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::DisplayHelp);
        error.to_string()
    }

    fn assert_help_contract(command: &mut clap::Command) {
        if command.is_hide_set() || command.get_name() == "help" {
            return;
        }
        let mut help = Vec::new();
        command.write_long_help(&mut help).unwrap();
        let help = String::from_utf8(help).unwrap();
        assert!(
            !help.contains("\\n"),
            "{} help contains a visible newline escape:\n{help}",
            command.get_name()
        );
        for positional in command.get_positionals() {
            assert!(
                positional.get_help().is_some(),
                "{} positional {:?} has no help",
                command.get_name(),
                positional.get_id()
            );
        }
        for subcommand in command.get_subcommands_mut() {
            assert_help_contract(subcommand);
        }
    }

    #[test]
    fn generated_help_is_mechanically_honest() {
        let mut command = parser_command();
        assert_help_contract(&mut command);

        for arguments in [
            &["molds", "init", "--help"][..],
            &["molds", "local", "backup", "--help"],
            &["molds", "local", "stop", "--help"],
            &["molds", "local", "backups", "prune", "--help"],
            &["molds", "projects", "list", "--help"],
            &["molds", "sql", "--help"],
        ] {
            let help = rendered_help(arguments);
            assert!(!help.contains("--project"), "{help}");
        }
        assert!(rendered_help(&["molds", "list", "--help"]).contains("--project"));
        assert!(rendered_help(&["molds", "docs", "--help"]).contains("--project"));
    }

    #[test]
    fn show_help_names_every_show_result_field() {
        let help = rendered_help(&["molds", "show", "--help"]);
        let schema = molds_contract::schema::contract_schema();
        let result = &schema
            .json_shapes
            .iter()
            .find(|shape| shape.name == "result")
            .unwrap()
            .schema["$defs"];
        for object in ["document", "meta"] {
            let expected = result[object]["properties"].as_object().unwrap();
            let expected = expected.keys().map(String::as_str).collect::<Vec<_>>();
            let (_, listed) = help
                .split_once(&format!("{object}: {{"))
                .unwrap_or_else(|| panic!("no {object} shape in:\n{help}"));
            let mut listed = listed
                .split('}')
                .next()
                .unwrap()
                .split(", ")
                .collect::<Vec<_>>();
            listed.sort_unstable();
            assert_eq!(listed, expected, "{object} fields in show --help");
        }
    }

    #[test]
    fn global_flags_work_after_the_verb() {
        let parsed = parse_from(["molds", "show", "work-1", "--json"]).unwrap();
        assert!(parsed.json);
        assert!(matches!(parsed.command, Command::Show(_)));

        let parsed = parse_from(["molds", "standup", "--json"]).unwrap();
        assert!(parsed.json);
        assert!(matches!(parsed.command, Command::External(_)));

        let parsed = parse_from(["molds", "standup", "--project=work"]).unwrap();
        assert_eq!(parsed.project.as_deref(), Some("work"));
    }

    #[test]
    fn state_vocabulary_typo_points_to_states() {
        for action in [
            "add", "remove", "list", "allow", "deny", "default", "initial", "mode",
        ] {
            let error = parse_from(["molds", "state", action]).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("molds states {action}"))
            );
        }
    }

    #[test]
    fn docs_topics_reject_hostile_values_before_docs_work() {
        for arguments in [
            vec!["molds", "docs"],
            vec!["molds", "docs", "setup"],
            vec!["molds", "docs", "design-decisions"],
            vec!["molds", "docs", "--", "--json"],
        ] {
            assert!(parse_from(arguments).is_ok());
        }

        for value in ["", "Foo", "../setup", "setup.md", "two\nlines", " setup"] {
            assert!(
                parse_from(vec!["molds", "docs", value]).is_err(),
                "{value:?}"
            );
        }
    }

    #[test]
    fn typed_arguments_reject_invalid_values_before_store_work() {
        // One position per argument type shows the type's parser is wired
        // into clap; each grammar is tested with its type in molds-contract.
        for arguments in [
            &["molds", "list", "--state", " open"][..],
            &["molds", "create", " padded "],
            &["molds", "show", "work-1", "--section", "two\nlines"],
            &["molds", "lease", "claim", "work-1", " open"],
            &["molds", "edge", "add", "work-1", " open", "work-2"],
        ] {
            assert!(parse_from(arguments).is_err(), "{arguments:?}");
        }
    }

    #[test]
    fn mold_ids_parse_before_store_work() {
        assert!(parse_from(["molds", "show", "work-1"]).is_ok());
        assert!(parse_from(["molds", "list", "--after", "work-1"]).is_ok());

        for invalid in ["work", "work-0", "work-01", "work-+1", "Work-1"] {
            assert!(parse_from(["molds", "show", invalid]).is_err(), "{invalid}");
            assert!(
                parse_from(["molds", "state", invalid, "closed", "--base-revision", "1",]).is_err(),
                "{invalid}"
            );
            assert!(
                parse_from(["molds", "lease", "claim", invalid]).is_err(),
                "{invalid}"
            );
            assert!(
                parse_from(["molds", "edge", "add", invalid, "blocks", "work-1"]).is_err(),
                "{invalid}"
            );
            assert!(
                parse_from(["molds", "list", "--after", invalid]).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn git_refs_reject_option_looking_values_before_install_work() {
        assert!(parse_from(["molds", "profile", "install", "src", "--ref", "main"]).is_ok());
        assert!(parse_from(["molds", "profile", "install", "src", "--ref=-bad"]).is_err());
        assert!(parse_from(["molds", "profile", "install", "src", "--ref", ""]).is_err());
    }

    #[test]
    fn every_frozen_builtin_is_registered() {
        let command = parser_command();
        let names = command
            .get_subcommands()
            .map(|subcommand| subcommand.get_name())
            .collect::<Vec<_>>();
        for verb in molds_contract::schema::VERBS {
            assert!(names.contains(verb), "missing builtin {verb}");
        }
    }

    #[test]
    fn event_emit_cannot_be_combined_with_read_modes() {
        assert!(parse_from(["molds", "events", "--follow", "emit", "ext.test", "{}"]).is_err());
        assert!(parse_from(["molds", "events", "--limit", "1", "emit", "ext.test", "{}"]).is_err());
        assert!(
            parse_from(["molds", "events", "--from-start", "--since", "epoch:work:1"]).is_err()
        );
    }

    #[test]
    fn event_since_accepts_only_canonical_event_cursors() {
        let parsed = parse_from([
            "molds",
            "events",
            "--since",
            "restored:work2:9223372036854775807",
        ])
        .unwrap();
        let Command::Events(args) = parsed.command else {
            panic!("expected events command");
        };
        let cursor = args.since.unwrap();
        assert_eq!(cursor.epoch(), "restored");
        assert_eq!(cursor.project(), "work2");
        assert_eq!(cursor.sequence(), i64::MAX);

        for invalid in [
            "epoch:work:01",
            "epoch:work:+1",
            "epoch:Work:1",
            "epoch:work:9223372036854775808",
            "work:1",
        ] {
            assert!(
                parse_from(["molds", "events", "--since", invalid]).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn mold_revisions_reject_zero_before_store_work() {
        for arguments in [
            &["molds", "state", "work-1", "closed", "--base-revision", "0"][..],
            &["molds", "show", "work-1", "--revision", "0"],
        ] {
            assert!(parse_from(arguments).is_err(), "{arguments:?}");
        }
        for arguments in [
            &["molds", "state", "work-1", "closed", "--base-revision", "1"][..],
            &["molds", "show", "work-1", "--revision", "1"],
        ] {
            assert!(parse_from(arguments).is_ok(), "{arguments:?}");
        }
    }

    #[test]
    fn lease_ttls_reject_non_positive_values_before_store_work() {
        for arguments in [
            &["molds", "lease", "claim", "work-1", "--ttl", "0"][..],
            &["molds", "lease", "claim", "work-1", "--ttl=-1"],
        ] {
            assert!(parse_from(arguments).is_err(), "{arguments:?}");
        }
        for arguments in [
            &["molds", "lease", "claim", "work-1"][..],
            &["molds", "lease", "claim", "work-1", "--ttl", "1"],
            &["molds", "lease", "claim", "work-1", "--ttl", "60"],
            &["molds", "lease", "claim", "work-1", "--ttl", "+60"],
        ] {
            assert!(parse_from(arguments).is_ok(), "{arguments:?}");
        }
    }

    #[test]
    fn event_emit_requires_exactly_one_payload_source() {
        let help = rendered_help(&["molds", "events", "emit", "--help"]);
        assert!(help.contains("max 200 bytes"));

        for arguments in [
            &["molds", "events", "emit", "ext.test", "{}"][..],
            &["molds", "events", "emit", "ext.test", "--stdin"],
            &[
                "molds",
                "events",
                "emit",
                "ext.test",
                "--file",
                "payload.json",
            ],
        ] {
            assert!(parse_from(arguments).is_ok());
        }
        for arguments in [
            &["molds", "events", "emit", "ext.test"][..],
            &["molds", "events", "emit", "ext.test", "{}", "--stdin"],
            &[
                "molds",
                "events",
                "emit",
                "ext.test",
                "{}",
                "--file",
                "payload.json",
            ],
            &[
                "molds",
                "events",
                "emit",
                "ext.test",
                "--stdin",
                "--file",
                "payload.json",
            ],
        ] {
            assert!(parse_from(arguments).is_err());
        }
    }

    #[test]
    fn list_since_rejects_undocumented_timestamps_before_store_work() {
        for value in ["2026-08-01T10:00:00Z", "2026-08-01T12:00:00+02:00"] {
            let cli = parse_from(["molds", "list", "--since", value]).unwrap();
            let Command::List(args) = cli.command else {
                panic!("expected list");
            };
            assert_eq!(args.since, Some(ListSinceTimestamp::parse(value).unwrap()));
        }
        for invalid in [
            "2026-08-01 10:00",
            "2026-08-01 10:00:00Z",
            "2026-08-01",
            "yesterday",
            "2026-08-01t10:00:00z",
            "2026-08-01T10:00:00+0200",
            "2026-08-01T10:00:00Z trailing",
        ] {
            assert!(parse_from(["molds", "list", "--since", invalid]).is_err());
        }
    }

    #[test]
    fn projects_create_rejects_noncanonical_project_names() {
        for project in ["NOT_VALID", "Work", "1work", "abcdefghijklmnopq"] {
            assert!(parse_from(["molds", "projects", "create", project]).is_err());
        }
        for project in ["other", "work"] {
            assert!(parse_from(["molds", "projects", "create", project]).is_ok());
        }
        assert!(parse_from(["molds", "list", "--project", "NOT_VALID"]).is_ok());
        assert!(parse_from(["molds", "status", "--project", "NOT_VALID"]).is_ok());
    }

    #[test]
    fn document_mutations_require_the_compare_and_swap_guard() {
        for arguments in [
            &["molds", "title", "work-1", "Retitled"][..],
            &["molds", "state", "work-1", "closed"],
            &["molds", "set", "work-1", "count=1"],
            &["molds", "section", "set", "work-1", "Notes", "--stdin"],
        ] {
            let error = parse_from(arguments).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument, "{error}");
            assert!(error.to_string().contains("--base-revision"), "{error}");
        }
        for arguments in [
            &[
                "molds",
                "title",
                "work-1",
                "Retitled",
                "--base-revision",
                "1",
            ][..],
            &["molds", "state", "work-1", "closed", "--base-revision", "1"],
            &["molds", "set", "work-1", "count=1", "--base-revision", "1"],
            &[
                "molds",
                "section",
                "set",
                "work-1",
                "Notes",
                "--stdin",
                "--base-revision",
                "1",
            ],
            // Exempt: append is the lock-free path and edges are revisionless.
            &["molds", "section", "append", "work-1", "Notes", "--stdin"],
            &["molds", "create", "Title"],
            &["molds", "edge", "add", "work-1", "blocks", "work-2"],
        ] {
            assert!(parse_from(arguments).is_ok(), "{arguments:?}");
        }
    }

    #[test]
    fn requests_json_stops_at_delimiter_and_skips_project_value() {
        assert!(requests_json(["molds", "--json", "list"]));
        assert!(requests_json(["molds", "list", "--json"]));
        assert!(!requests_json(["molds", "title", "work-1", "--", "--json"]));
        assert!(!requests_json(["molds", "--project", "--json", "list"]));
        assert!(requests_json([
            "molds",
            "--project",
            "--json",
            "list",
            "--json"
        ]));
    }

    #[test]
    fn state_rename_typo_points_to_states_rename() {
        let error = parse_from(["molds", "state", "rename", "old", "new"]).unwrap_err();
        assert!(error.to_string().contains("molds states rename"), "{error}");
    }

    #[test]
    fn idempotency_key_rejects_empty_and_overlong_values_before_store_work() {
        let max_key = "k".repeat(IdempotencyKey::MAX_BYTES);
        assert!(parse_from(["molds", "create", "Title", "--idempotency-key", &max_key]).is_ok());
        for invalid in [String::new(), "k".repeat(IdempotencyKey::MAX_BYTES + 1)] {
            let error = parse_from(["molds", "create", "Title", "--idempotency-key", &invalid])
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ValueValidation, "{error}");
        }
    }
}
