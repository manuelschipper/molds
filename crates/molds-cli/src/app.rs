use crate::args::{
    Cli, Command, EdgeCommand, EventsCommand, IdempotencyArgs, LeaseCommand, ProfileCommand,
    ProjectsCommand, SectionArgs, SectionCommand, StatesCommand, TypesCommand, TypesEdgesArgs,
    TypesEdgesCommand,
};
use crate::cli_error::{CliError, RevisionGuard, WriteRecovery};
use crate::commands::{
    apply, batch, create, delete, docs, edge, events, external, init, lease, list, local, profile,
    projects, read, schema, section, set, show, sql, state, states, status, title, types, unset,
};
use crate::config::{Authority, ConfigPaths, RuntimeConfig};
use crate::read_retry::retry_one_shot_read;
use molds_contract::events::HOOK_FAILED_EVENT;
use molds_contract::exit::Exit;
use molds_contract::installation_id::InstallationId;
use molds_contract::mold_id::MoldId;
use molds_contract::ops::BatchOperation;
use molds_contract::read::ReadRequest;
use molds_contract::results::{JsonResult, PostWriteHookWarning, WIRE_SCHEMA_VERSION};
use molds_store::Store;
use serde::Serialize;
use serde_json::Value;
use std::env;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Execution {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// The `warning` slug of the JSON stderr line that reports a post-write hook
/// failing after its write committed (`schemas/warning.json`).
const POST_WRITE_HOOK_FAILED_WARNING: &str = "post_write_hook_failed";

pub fn execute(cli: Cli) -> Result<Execution, CliError> {
    if matches!(cli.command, Command::Session(_)) {
        return crate::commands::session::run(cli);
    }
    execute_in_session(cli, None)
}

/// Runs one command. `session_config` is the configuration and connections a
/// `molds session` shares across its requests; a one-shot command loads its own.
pub(crate) fn execute_in_session(
    cli: Cli,
    session_config: Option<&RuntimeConfig>,
) -> Result<Execution, CliError> {
    let guard = match &cli.command {
        Command::Batch(_) => RevisionGuard::BatchField,
        Command::Apply(_) => RevisionGuard::DocumentHeader,
        Command::Title(_)
        | Command::State(_)
        | Command::Set(_)
        | Command::Unset(_)
        | Command::Section(SectionArgs {
            command: SectionCommand::Set(_) | SectionCommand::Remove(_),
        }) => RevisionGuard::RebasableFlag,
        _ => RevisionGuard::Flag,
    };
    let write_recovery = write_recovery(&cli.command);
    dispatch_command(cli, session_config).map_err(|error| {
        error
            .with_cas_retry(guard)
            .with_write_environment_recovery(write_recovery)
    })
}

/// Whether `command` mutates durable state and whether this invocation
/// supplied `--idempotency-key`, so an uncertain `environment` failure can
/// print safe recovery guidance.
fn write_recovery(command: &Command) -> WriteRecovery {
    fn keyed(args: &IdempotencyArgs) -> WriteRecovery {
        if args.idempotency_key.is_some() {
            WriteRecovery::KeyedWrite
        } else {
            WriteRecovery::UnkeyedWrite
        }
    }

    match command {
        Command::Create(args) => keyed(&args.idempotency),
        Command::Title(args) => keyed(&args.write.idempotency),
        Command::State(args) => keyed(&args.write.idempotency),
        Command::Set(args) => keyed(&args.write.idempotency),
        Command::Unset(args) => keyed(&args.write.idempotency),
        Command::Delete(args) => keyed(&args.idempotency),
        Command::Apply(args) => keyed(&args.idempotency),
        Command::Batch(args) => keyed(&args.idempotency),
        Command::Section(args) => match &args.command {
            SectionCommand::Set(args) => keyed(&args.write.idempotency),
            SectionCommand::Append(args) => keyed(&args.write.idempotency),
            SectionCommand::Remove(args) => keyed(&args.write.idempotency),
        },
        Command::Edge(args) => match &args.command {
            EdgeCommand::Add(args) | EdgeCommand::Remove(args) => keyed(&args.idempotency),
        },
        Command::Lease(args) => match &args.command {
            LeaseCommand::Claim(args) => keyed(&args.idempotency),
            LeaseCommand::ClaimNext(args) => keyed(&args.idempotency),
            LeaseCommand::Beat(_) => WriteRecovery::KeylessWrite,
            LeaseCommand::Release(args) => keyed(&args.idempotency),
        },
        Command::Events(args) => match &args.command {
            Some(EventsCommand::Emit(args)) => keyed(&args.idempotency),
            None => WriteRecovery::None,
        },
        Command::Projects(args) => match &args.command {
            ProjectsCommand::Create(_) => WriteRecovery::KeylessWrite,
            ProjectsCommand::Archive(args) | ProjectsCommand::Unarchive(args) => {
                keyed(&args.idempotency)
            }
            ProjectsCommand::List(_) => WriteRecovery::None,
        },
        Command::Profile(args) => match &args.command {
            ProfileCommand::Activate(args) => keyed(&args.idempotency),
            ProfileCommand::Install(_)
            | ProfileCommand::Inspect(_)
            | ProfileCommand::Remove(_)
            | ProfileCommand::Show
            | ProfileCommand::Audit(_) => WriteRecovery::None,
        },
        Command::States(args) => match &args.command {
            StatesCommand::List => WriteRecovery::None,
            StatesCommand::Add(args) => keyed(&args.idempotency),
            StatesCommand::Remove(args) => keyed(&args.idempotency),
            StatesCommand::Allow(args) => keyed(&args.idempotency),
            StatesCommand::Deny(args) => keyed(&args.idempotency),
            StatesCommand::Default(args) => keyed(&args.idempotency),
            StatesCommand::Initial(args) => keyed(&args.idempotency),
            StatesCommand::Rename(args) => keyed(&args.idempotency),
            StatesCommand::Mode(args) => keyed(&args.idempotency),
        },
        Command::Types(args) => match &args.command {
            TypesCommand::List => WriteRecovery::None,
            TypesCommand::Add(args) => keyed(&args.idempotency),
            TypesCommand::Remove(args) => keyed(&args.idempotency),
            TypesCommand::Default(args) => keyed(&args.idempotency),
            TypesCommand::Rename(args) => keyed(&args.idempotency),
            TypesCommand::Edges(args) => match &args.command {
                TypesEdgesCommand::List(_) => WriteRecovery::None,
                TypesEdgesCommand::Allow(args) => keyed(&args.idempotency),
                TypesEdgesCommand::Deny(args) => keyed(&args.idempotency),
            },
        },
        Command::Show(_)
        | Command::List(_)
        | Command::Schema
        | Command::Init(_)
        | Command::Local(_)
        | Command::Read(_)
        | Command::Sql(_)
        | Command::Docs(_)
        | Command::Status
        | Command::External(_)
        | Command::Session(_) => WriteRecovery::None,
    }
}

fn dispatch_command(
    cli: Cli,
    session_config: Option<&RuntimeConfig>,
) -> Result<Execution, CliError> {
    if cli.project.is_some() && !cli.command.accepts_project_option() {
        return Err(CliError::invalid("this command does not accept --project"));
    }
    let cwd = env::current_dir().map_err(CliError::environment)?;
    let paths = ConfigPaths::discover(&cwd)?;
    if let Command::Local(args) = &cli.command {
        return local::run(&args.command, &paths, cli.json);
    }
    if matches!(
        &cli.command,
        Command::Profile(args)
            if matches!(
                args.command,
                ProfileCommand::Install(_) | ProfileCommand::Inspect(_) | ProfileCommand::Remove(_)
            )
    ) {
        let Command::Profile(args) = cli.command else {
            unreachable!()
        };
        return profile::run_local(args.command, &paths, cli.json);
    }
    match &cli.command {
        Command::Docs(args) => {
            return docs::run(args, &paths, cli.project.as_deref(), cli.json);
        }
        Command::Status => {
            return status::run(&paths, cli.project.as_deref(), cli.json, session_config);
        }
        _ => {}
    }

    if matches!(&cli.command, Command::Init(_)) {
        let Command::Init(args) = cli.command else {
            unreachable!()
        };
        return init::run(args, paths, cli.json);
    }
    let event_payload = match &cli.command {
        Command::Events(args) => events::prepare_emit_payload(args)?,
        _ => None,
    };

    let read_request = match &cli.command {
        Command::Read(args) => Some(read::prepare(args)?),
        _ => None,
    };
    let batch_operations = match &cli.command {
        Command::Batch(args) => Some(batch::prepare(args)?),
        _ => None,
    };
    let loaded;
    let config = match session_config {
        Some(config) => config,
        None => {
            loaded = RuntimeConfig::load(paths)?;
            &loaded
        }
    };
    dispatch_configured(cli, config, event_payload, read_request, batch_operations)
        .map_err(|error| error.naming_database_url_source(config.database_url_source()))
}

/// Runs a command that needs the runtime configuration.
fn dispatch_configured(
    cli: Cli,
    config: &RuntimeConfig,
    event_payload: Option<Value>,
    read_request: Option<ReadRequest>,
    batch_operations: Option<Vec<BatchOperation>>,
) -> Result<Execution, CliError> {
    let batch_project = batch_operations
        .as_deref()
        .map(|operations| batch::project(operations, config, cli.project.as_deref()))
        .transpose()?;
    // A command that addresses existing molds takes its project from them and
    // checks only `--project` against it (`RuntimeConfig::assert_mold_project`).
    if cli.command.accepts_project_option() && !addresses_molds(&cli.command) {
        config.selected_project_with_source(cli.project.as_deref())?;
    }
    if let Command::List(args) = &cli.command
        && let Some(after) = &args.after
    {
        config.assert_mold_project(after.project(), cli.project.as_deref())?;
    }
    if let Command::Events(args) = &cli.command
        && let Some(mold) = &args.mold
    {
        config.assert_mold_project(mold.project(), cli.project.as_deref())?;
    }

    if let Command::Profile(args) = cli.command {
        return profile::run_project(args.command, config, cli.project.as_deref(), cli.json);
    }

    if let Command::Projects(args) = cli.command {
        let authority = match &args.command {
            ProjectsCommand::Create(_)
            | ProjectsCommand::Archive(_)
            | ProjectsCommand::Unarchive(_) => Authority::App,
            ProjectsCommand::List(_) => Authority::ReadOnly,
        };
        let (mut store, _) = connect_store(config, authority)?;
        let stdout = projects::run(&mut store, args.command, cli.json)?;
        return Ok(Execution {
            stdout,
            stderr: String::new(),
            exit_code: Exit::Ok.code(),
        });
    }

    if let Command::External(args) = cli.command {
        return external::run(args, config, cli.project.as_deref(), cli.json);
    }

    if let Some(request) = &read_request {
        return retry_one_shot_read(config, || read::run(config, request, cli.json));
    }

    if let Command::Sql(args) = &cli.command {
        return retry_one_shot_read(config, || sql::run(config, args, cli.json));
    }

    if is_app_read(&cli.command) {
        return retry_one_shot_read(config, || run_app_read(&cli, config));
    }

    // Command authority: mold verbs connect as app; only `events emit`
    // requests ext. sql, read, and profile reads request read-only in their
    // own modules.
    let authority = if matches!(
        &cli.command,
        Command::Events(args) if matches!(args.command, Some(EventsCommand::Emit(_)))
    ) {
        Authority::Ext
    } else {
        Authority::App
    };
    let (mut store, installation_id) = connect_store(config, authority)?;
    let write_project = write_project(
        &cli.command,
        config,
        cli.project.as_deref(),
        batch_project.as_deref(),
        &mut store,
    )?;
    let mut profile_guard = None;
    if write_project.is_some() {
        let (resolver, guard) = profile::profile_runtime_resolver(config, &installation_id);
        store = store.with_profile_resolver(resolver);
        profile_guard = Some(guard);
    }
    let mut stderr = String::new();
    let stdout = match cli.command {
        Command::Create(args) => {
            create::run(&mut store, config, cli.project.as_deref(), args, cli.json)?
        }
        Command::State(args) => {
            state::run(&mut store, config, cli.project.as_deref(), args, cli.json)?
        }
        Command::States(args) => {
            states::run(&mut store, config, cli.project.as_deref(), args, cli.json)?
        }
        Command::Types(args) => types::run(
            &mut store,
            config,
            cli.project.as_deref(),
            args.command,
            cli.json,
        )?,
        Command::Section(args) => section::run(
            &mut store,
            config,
            cli.project.as_deref(),
            args.command,
            cli.json,
        )?,
        Command::Apply(args) => {
            apply::run(&mut store, config, cli.project.as_deref(), args, cli.json)?
        }
        Command::Set(args) => set::run(&mut store, config, cli.project.as_deref(), args, cli.json)?,
        Command::Unset(args) => {
            unset::run(&mut store, config, cli.project.as_deref(), args, cli.json)?
        }
        Command::Edge(args) => edge::run(
            &mut store,
            config,
            cli.project.as_deref(),
            args.command,
            cli.json,
        )?,
        Command::Delete(args) => {
            delete::run(&mut store, config, cli.project.as_deref(), args, cli.json)?
        }
        Command::Lease(args) => lease::run(
            &mut store,
            config,
            cli.project.as_deref(),
            args.command,
            cli.json,
        )?,
        Command::Events(args) => events::run(
            &mut store,
            config,
            cli.project.as_deref(),
            &args,
            event_payload,
            cli.json,
        )?,
        Command::Batch(args) => batch::run(
            &mut store,
            batch_project.as_deref().expect("batch project resolved"),
            batch_operations.expect("batch operations prepared"),
            args,
            cli.json,
        )?,
        Command::Title(args) => {
            title::run(&mut store, config, cli.project.as_deref(), args, cli.json)?
        }
        Command::Show(_)
        | Command::List(_)
        | Command::Schema
        | Command::Init(_)
        | Command::Local(_)
        | Command::Projects(_)
        | Command::Read(_)
        | Command::Sql(_)
        | Command::Docs(_)
        | Command::Status
        | Command::Profile(_)
        | Command::External(_)
        | Command::Session(_) => unreachable!(),
    };
    for diagnostic in store.take_post_write_hook_diagnostics() {
        if cli.json {
            let warning = PostWriteHookWarning {
                schema_version: WIRE_SCHEMA_VERSION,
                warning: POST_WRITE_HOOK_FAILED_WARNING.to_string(),
                hook: diagnostic.hook,
                write_committed: true,
                failure_event_recorded: diagnostic.failure_event_recorded,
            };
            stderr.push_str(&serde_json::to_string(&warning)?);
            stderr.push('\n');
        } else if diagnostic.failure_event_recorded {
            stderr.push_str(&format!(
                "molds: post-write hook {:?} failed after the write committed; recorded {HOOK_FAILED_EVENT}\n",
                diagnostic.hook
            ));
        } else {
            stderr.push_str(&format!(
                "molds: post-write hook {:?} failed after the write committed; its failure event could not be recorded\n",
                diagnostic.hook
            ));
        }
    }
    drop(profile_guard);
    Ok(Execution {
        stdout,
        stderr,
        exit_code: Exit::Ok.code(),
    })
}

pub(crate) fn connect_store(
    config: &RuntimeConfig,
    authority: Authority,
) -> Result<(Store, InstallationId), CliError> {
    let actor = config.actor();
    let installation_id = config.resolve_installation_id()?;
    let connection = config.operation_connection(authority)?;
    let principal = config.expected_session_principal(authority, installation_id.as_str());
    let store = Store::from_connected_bound(
        connection,
        config.connection_url(authority).parse()?,
        &actor,
        installation_id.as_str(),
        Some(principal.as_str()),
    )
    .map_err(|error| CliError::from(error).failed_closed())?;
    Ok((store, installation_id))
}

/// Whether a command is a read that connects as app ([`run_app_read`]):
/// `show`, `list`, `schema`, and one page of `events`.
fn is_app_read(command: &Command) -> bool {
    match command {
        Command::Show(_) | Command::List(_) | Command::Schema => true,
        Command::Events(args) => args.command.is_none() && !args.follow,
        _ => false,
    }
}

/// Runs one attempt of a read that connects as app ([`is_app_read`]) on a
/// connection of its own.
fn run_app_read(cli: &Cli, config: &RuntimeConfig) -> Result<Execution, CliError> {
    let (mut store, _) = connect_store(config, Authority::App)?;
    let project = cli.project.as_deref();
    let mut stderr = String::new();
    let stdout = match &cli.command {
        Command::Show(args) => show::run(&mut store, config, project, args, cli.json)?,
        Command::List(args) => {
            let output = list::run(&mut store, config, project, args, cli.json)?;
            if let Some(notice) = output.notice {
                stderr.push_str(&notice);
            }
            output.stdout
        }
        Command::Schema => schema::run(&mut store, config, project, cli.json)?,
        Command::Events(args) => events::run(&mut store, config, project, args, None, cli.json)?,
        _ => unreachable!("is_app_read admits only these reads"),
    };
    Ok(Execution {
        stdout,
        stderr,
        exit_code: Exit::Ok.code(),
    })
}

/// Whether a command addresses existing molds by id (or lease token) and so
/// runs in their project. `batch` resolves its own (`batch::project`).
fn addresses_molds(command: &Command) -> bool {
    match command {
        Command::Show(_)
        | Command::State(_)
        | Command::Title(_)
        | Command::Set(_)
        | Command::Unset(_)
        | Command::Section(_)
        | Command::Apply(_)
        | Command::Edge(_)
        | Command::Delete(_)
        | Command::Batch(_) => true,
        Command::Lease(args) => !matches!(args.command, LeaseCommand::ClaimNext(_)),
        Command::List(args) => args.after.is_some(),
        Command::Events(args) => args.mold.is_some(),
        _ => false,
    }
}

/// Whether a `types` command only reads the vocabulary.
fn is_types_read(command: &TypesCommand) -> bool {
    matches!(
        command,
        TypesCommand::List
            | TypesCommand::Edges(TypesEdgesArgs {
                command: TypesEdgesCommand::List(_)
            })
    )
}

/// The project a write command changes, whose active profile's hooks run, or
/// `None` for a read. Also where a write is refused inside a pre-write hook
/// (`ensure_write_allowed`).
fn write_project(
    command: &Command,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    batch_project: Option<&str>,
    store: &mut Store,
) -> Result<Option<String>, CliError> {
    let selected = || {
        config
            .require_selected_project(explicit_project)
            .map_err(Into::into)
    };
    let mold = |id: &MoldId| -> Result<String, CliError> {
        config.assert_mold_project(id.project(), explicit_project)?;
        Ok(id.project().to_string())
    };
    // Resolving a write's profile reads private tables, so the documented
    // refusal must come before a hook's read-only role fails on them.
    if !matches!(
        command,
        Command::Show(_) | Command::List(_) | Command::Schema | Command::Events(_)
    ) && !matches!(command, Command::States(args) if matches!(args.command, StatesCommand::List))
        && !matches!(command, Command::Types(args) if is_types_read(&args.command))
    {
        molds_store::ensure_write_allowed()?;
    }
    match command {
        Command::Create(_) => selected().map(Some),
        Command::Batch(_) => Ok(batch_project.map(str::to_string)),
        Command::State(args) => mold(&args.id).map(Some),
        Command::States(args) if !matches!(args.command, StatesCommand::List) => {
            selected().map(Some)
        }
        Command::Types(args) if !is_types_read(&args.command) => selected().map(Some),
        Command::Section(args) => match &args.command {
            SectionCommand::Set(args) => mold(&args.target.id).map(Some),
            SectionCommand::Append(args) => mold(&args.target.id).map(Some),
            SectionCommand::Remove(args) => mold(&args.id).map(Some),
        },
        Command::Apply(args) => mold(&args.id).map(Some),
        Command::Set(args) => mold(&args.id).map(Some),
        Command::Unset(args) => mold(&args.id).map(Some),
        Command::Delete(args) => mold(&args.id).map(Some),
        Command::Edge(args) => match &args.command {
            EdgeCommand::Add(args) | EdgeCommand::Remove(args) => mold(&args.from).map(Some),
        },
        Command::Lease(args) => match &args.command {
            LeaseCommand::Claim(args) => mold(&args.id).map(Some),
            LeaseCommand::ClaimNext(_) => {
                Ok(Some(config.require_selected_project(explicit_project)?))
            }
            LeaseCommand::Beat(args) => {
                let project = store
                    .lease_token_project(&args.token)
                    .map_err(|error| CliError::from(error).failed_closed())?;
                config.assert_mold_project(&project, explicit_project)?;
                Ok(Some(project))
            }
            LeaseCommand::Release(args) => {
                let project = store
                    .lease_token_project(&args.token)
                    .map_err(|error| CliError::from(error).failed_closed())?;
                config.assert_mold_project(&project, explicit_project)?;
                Ok(Some(project))
            }
        },
        Command::Title(args) => mold(&args.id).map(Some),
        _ => Ok(None),
    }
}

/// A command's stdout: the JSON result envelope when `--json`, else the
/// rendered human text.
pub(crate) fn render_result<T: Serialize>(
    json: bool,
    result: &T,
    human: String,
) -> Result<String, CliError> {
    if json {
        Ok(format!(
            "{}\n",
            serde_json::to_string(&JsonResult {
                schema_version: WIRE_SCHEMA_VERSION,
                result,
            })?
        ))
    } else {
        Ok(human)
    }
}

/// Ends nonempty human output with a trailing LF if it has none.
pub(crate) fn ensure_trailing_lf(mut value: String) -> String {
    if !value.is_empty() && !value.ends_with('\n') {
        value.push('\n');
    }
    value
}
