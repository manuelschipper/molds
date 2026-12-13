//! Pre-write and post-write hook execution: the hook runner, its phase
//! budgets, hook nesting depth and deadline, the hook environment, and the
//! write-refusal guard for processes inside a pre-write hook.

use crate::error::{Result, StoreError};
use crate::profile_subprocess::{
    PROFILE_SUBPROCESS_STDERR_MAX_BYTES, ProfileSubprocessError, ProfileSubprocessStream,
    run_bounded_profile_subprocess,
};
use crate::redact::{redact_secrets, url_password_spellings};
use crate::subprocess_run_directory::RunDirectory;
use molds_contract::Revision;
use molds_contract::actor::hook_actor;
use molds_contract::hooks::{
    CommittedState, HOOK_ENVELOPE_VERSION, HOOK_NESTING_MAX, HookEnvelope, HookOperation,
    HookPhase, ProposedState,
};
use molds_contract::name;
use molds_contract::profiles::{
    DEFAULT_HOOK_PHASE_BUDGET_SECONDS, DEFAULT_HOOK_TIMEOUT_SECONDS, HookFilter, HookScope,
};
use molds_contract::sha256::Sha256Digest;
use serde_json::to_vec;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One hook as the hook runner starts it: its name, program, arguments,
/// hook timeout, pre-write lock scope, and optional write match filter.
#[derive(Debug, Clone)]
pub struct HookCommand {
    pub name: String,
    program: PathBuf,
    arguments: Vec<OsString>,
    timeout: Duration,
    scope: HookScope,
    filter: Option<HookFilter>,
}

impl HookCommand {
    #[cfg(any(test, feature = "test-support"))]
    pub fn path(name: impl Into<String>, path: impl Into<PathBuf>) -> HookCommand {
        HookCommand {
            name: name.into(),
            program: path.into(),
            arguments: Vec::new(),
            timeout: Duration::from_secs(DEFAULT_HOOK_TIMEOUT_SECONDS),
            scope: HookScope::Project,
            filter: None,
        }
    }

    pub fn argv(
        name: impl Into<String>,
        program: impl Into<PathBuf>,
        arguments: Vec<String>,
    ) -> HookCommand {
        HookCommand {
            name: name.into(),
            program: program.into(),
            arguments: arguments.into_iter().map(OsString::from).collect(),
            timeout: Duration::from_secs(DEFAULT_HOOK_TIMEOUT_SECONDS),
            scope: HookScope::Project,
            filter: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> HookCommand {
        self.timeout = timeout;
        self
    }

    pub fn with_scope(mut self, scope: HookScope) -> HookCommand {
        self.scope = scope;
        self
    }

    pub fn with_filter(mut self, filter: Option<HookFilter>) -> HookCommand {
        self.filter = filter;
        self
    }

    fn matches<'a>(
        &self,
        operations: &[HookOperation],
        mold_type_of: &impl Fn(&str) -> Option<&'a str>,
        mold_state_of: &impl Fn(&str) -> Option<&'a str>,
    ) -> bool {
        let Some(filter) = &self.filter else {
            return true;
        };
        operations.iter().any(|operation| {
            operation_matches_filter(operation, mold_type_of, mold_state_of, filter)
        })
    }
}

fn operation_matches_filter<'a>(
    operation: &HookOperation,
    mold_type_of: &impl Fn(&str) -> Option<&'a str>,
    mold_state_of: &impl Fn(&str) -> Option<&'a str>,
    filter: &HookFilter,
) -> bool {
    if let Some(ops) = &filter.ops
        && !ops.iter().any(|allowed| allowed == &operation.op)
    {
        return false;
    }
    if let Some(types) = &filter.types {
        let mold_type = operation
            .id
            .as_deref()
            .and_then(mold_type_of)
            .or_else(|| operation.payload.value.get("type").and_then(|v| v.as_str()));
        if !mold_type.is_some_and(|t| types.iter().any(|allowed| allowed == t)) {
            return false;
        }
    }
    if let Some(to_states) = &filter.to_states {
        let to_state = match operation.op.as_str() {
            "state" => operation
                .payload
                .value
                .get("to")
                .and_then(|v| v.as_str())
                .or_else(|| operation.id.as_deref().and_then(mold_state_of)),
            "create" => operation
                .payload
                .value
                .get("state")
                .and_then(|v| v.as_str())
                .or_else(|| operation.id.as_deref().and_then(mold_state_of)),
            _ => None,
        };
        if !to_state.is_some_and(|s| to_states.iter().any(|allowed| allowed == s)) {
            return false;
        }
    }
    true
}

/// Hook timeouts and phase budgets as `Duration`s; the stored form is
/// `ProfileHookBudgets` in molds-contract.
#[derive(Debug, Clone, Copy)]
pub struct HookBudgets {
    pub per_hook: Duration,
    pub pre_total: Duration,
    pub post_total: Duration,
}

impl Default for HookBudgets {
    fn default() -> Self {
        HookBudgets {
            per_hook: Duration::from_secs(DEFAULT_HOOK_TIMEOUT_SECONDS),
            pre_total: Duration::from_secs(DEFAULT_HOOK_PHASE_BUDGET_SECONDS),
            post_total: Duration::from_secs(DEFAULT_HOOK_PHASE_BUDGET_SECONDS),
        }
    }
}

/// The hook runner: the pre-write and post-write hooks of one profile runtime
/// and what each run is given (database URLs, installation, phase budgets).
#[derive(Debug, Clone)]
pub struct HookRunner {
    pre_write_hooks: Vec<HookCommand>,
    post_write_hooks: Vec<HookCommand>,
    read_only_url: String,
    app_url: String,
    /// The passwords handed to hooks, scrubbed from whatever they print.
    secrets: Vec<String>,
    installation_id: Option<String>,
    profiles_dir: Option<PathBuf>,
    budgets: HookBudgets,
}

impl HookRunner {
    /// Build a same-list runtime for focused runner tests. Production profile
    /// assembly uses `from_phases` so a hook runs only in its declared phase.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(hooks: Vec<HookCommand>, url: impl Into<String>) -> HookRunner {
        let url = url.into();
        Self::from_phases(hooks.clone(), hooks, &url, &url)
    }

    pub fn from_phases(
        pre_write_hooks: Vec<HookCommand>,
        post_write_hooks: Vec<HookCommand>,
        read_only_url: impl Into<String>,
        app_url: impl Into<String>,
    ) -> HookRunner {
        let read_only_url = read_only_url.into();
        let app_url = app_url.into();
        let mut secrets = url_password_spellings(&app_url);
        secrets.extend(url_password_spellings(&read_only_url));
        HookRunner {
            pre_write_hooks,
            post_write_hooks,
            read_only_url,
            app_url,
            secrets,
            installation_id: None,
            profiles_dir: None,
            budgets: HookBudgets::default(),
        }
    }

    pub fn with_installation_id(mut self, installation_id: impl Into<String>) -> HookRunner {
        self.installation_id = Some(installation_id.into());
        self
    }

    pub fn with_profiles_dir(mut self, profiles_dir: impl Into<PathBuf>) -> HookRunner {
        self.profiles_dir = Some(profiles_dir.into());
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_budgets(mut self, budgets: HookBudgets) -> HookRunner {
        for hook in self
            .pre_write_hooks
            .iter_mut()
            .chain(&mut self.post_write_hooks)
        {
            hook.timeout = budgets.per_hook;
        }
        self.budgets = budgets;
        self
    }

    pub fn with_phase_budgets(mut self, pre_total: Duration, post_total: Duration) -> HookRunner {
        self.budgets.pre_total = pre_total;
        self.budgets.post_total = post_total;
        self
    }

    pub(crate) fn pre_write_budget(&self) -> Duration {
        self.budgets.pre_total
    }

    pub fn is_empty(&self) -> bool {
        self.pre_write_hooks.is_empty() && self.post_write_hooks.is_empty()
    }

    /// Whether any declared pre-write or post-write hook matches `operations`
    /// given the staged molds' types and states. Used before building
    /// proposed-state files so non-matching writes avoid extra database reads.
    pub(crate) fn any_matching_hook<'a>(
        &self,
        operations: &[HookOperation],
        mold_type_of: &impl Fn(&str) -> Option<&'a str>,
        mold_state_of: &impl Fn(&str) -> Option<&'a str>,
    ) -> bool {
        self.pre_write_hooks
            .iter()
            .chain(&self.post_write_hooks)
            .any(|hook| hook.matches(operations, mold_type_of, mold_state_of))
    }

    /// Whether any pre-write hook matches `operations` and `states`.
    pub(crate) fn has_matching_pre_write_hooks(
        &self,
        operations: &[HookOperation],
        states: &[ProposedStateInput],
    ) -> bool {
        let mold_type_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.mold_type.as_str())
        };
        let mold_state_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.state.as_str())
        };
        self.pre_write_hooks
            .iter()
            .any(|hook| hook.matches(operations, &mold_type_of, &mold_state_of))
    }

    /// Whether any post-write hook matches `operations` and `states`.
    pub(crate) fn has_matching_post_write_hooks(
        &self,
        operations: &[HookOperation],
        states: &[ProposedStateInput],
    ) -> bool {
        let mold_type_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.mold_type.as_str())
        };
        let mold_state_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.state.as_str())
        };
        self.post_write_hooks
            .iter()
            .any(|hook| hook.matches(operations, &mold_type_of, &mold_state_of))
    }

    /// Whether any pre-write hook that could match `ops` requires an exclusive
    /// project-wide write lock (`HookScope::Project`).
    pub(crate) fn needs_exclusive_project_lock_for_ops(&self, ops: &[&str]) -> bool {
        self.pre_write_hooks.iter().any(|hook| {
            if hook.scope != HookScope::Project {
                return false;
            }
            match hook.filter.as_ref().and_then(|filter| filter.ops.as_ref()) {
                None => true,
                Some(allowed) => ops.iter().any(|op| allowed.iter().any(|entry| entry == op)),
            }
        })
    }

    /// Refuse writes whose matching pre-write or post-write hooks would nest
    /// deeper than [`HOOK_NESTING_MAX`].
    pub(crate) fn check_nesting_depth(&self) -> Result<()> {
        let nesting = HookNesting::inherited();
        if nesting.depth >= HOOK_NESTING_MAX {
            return Err(StoreError::Invalid(format!(
                "write refused: its hooks would nest more than {HOOK_NESTING_MAX} deep"
            )));
        }
        Ok(())
    }

    /// Runs the matching pre-write hooks in order. The caller holds the write
    /// transaction and the project lock; a veto, execution failure, or budget
    /// timeout returns an error that aborts the write.
    pub(crate) fn run_pre_write_hooks(
        &self,
        project: &str,
        actor: &str,
        operations: &[HookOperation],
        states: &[ProposedStateInput],
    ) -> Result<()> {
        let mold_type_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.mold_type.as_str())
        };
        let mold_state_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.state.as_str())
        };
        let matching: Vec<&HookCommand> = self
            .pre_write_hooks
            .iter()
            .filter(|hook| hook.matches(operations, &mold_type_of, &mold_state_of))
            .collect();
        if matching.is_empty() {
            return Ok(());
        }
        self.check_nesting_depth()?;
        let nesting = HookNesting::inherited();
        let deadline = Instant::now()
            .checked_add(nesting.within(self.budgets.pre_total))
            .ok_or(StoreError::BudgetExceeded)?;
        for hook in matching {
            if deadline <= Instant::now() {
                return Err(StoreError::BudgetExceeded);
            }
            let outcome = self.run_hook(
                hook,
                HookPhase::PreWrite,
                project,
                actor,
                operations,
                states,
                BTreeMap::new(),
                BTreeMap::new(),
                deadline,
            );
            match outcome {
                Ok(HookOutcome {
                    timed_out: true, ..
                }) => return Err(StoreError::BudgetExceeded),
                // A hook ended by a signal (an operator's kill, the kernel's
                // out-of-memory killer) gave no verdict. Only an exit status
                // is a veto, which is permanent; this is worth a retry.
                Ok(HookOutcome {
                    success: false,
                    exit_code: None,
                    ..
                }) => {
                    return Err(StoreError::HookExecution {
                        hook: hook.name.clone(),
                        message: "hook was ended by a signal before it gave a verdict".to_string(),
                    });
                }
                Ok(HookOutcome {
                    success: false,
                    stderr,
                    ..
                }) => {
                    return Err(StoreError::HookVeto {
                        hook: hook.name.clone(),
                        message: if stderr.is_empty() {
                            "hook exited non-zero".to_string()
                        } else {
                            stderr
                        },
                    });
                }
                Ok(_) => {}
                Err(message) => {
                    return Err(StoreError::HookExecution {
                        hook: hook.name.clone(),
                        message,
                    });
                }
            }
        }
        Ok(())
    }

    /// Runs the matching post-write hooks in order after the write committed
    /// and returns the hooks that failed or that the post-write budget left no
    /// time to start; a failure never undoes the write.
    pub(crate) fn run_post_write_hooks(
        &self,
        project: &str,
        actor: &str,
        operations: &[HookOperation],
        states: &[ProposedStateInput],
        aliases: BTreeMap<String, String>,
        new_revisions: BTreeMap<String, Revision>,
    ) -> Vec<HookFailure> {
        let mold_type_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.mold_type.as_str())
        };
        let mold_state_of = |id: &str| {
            states
                .iter()
                .find(|s| s.mold == id)
                .map(|s| s.state.as_str())
        };
        let matching: Vec<&HookCommand> = self
            .post_write_hooks
            .iter()
            .filter(|hook| hook.matches(operations, &mold_type_of, &mold_state_of))
            .collect();
        if matching.is_empty() {
            return Vec::new();
        }
        let budget = HookNesting::inherited().within(self.budgets.post_total);
        let Some(deadline) = Instant::now().checked_add(budget) else {
            return matching
                .iter()
                .map(|hook| HookFailure::budget(&hook.name))
                .collect();
        };
        let mut failures = Vec::new();
        for hook in matching {
            if deadline <= Instant::now() {
                failures.push(HookFailure::budget(&hook.name));
                continue;
            }
            match self.run_hook(
                hook,
                HookPhase::PostWrite,
                project,
                actor,
                operations,
                states,
                aliases.clone(),
                new_revisions.clone(),
                deadline,
            ) {
                Ok(outcome) if outcome.success => {}
                Ok(outcome) => failures.push(HookFailure {
                    hook: hook.name.clone(),
                    exit_code: outcome.exit_code,
                    timed_out: outcome.timed_out,
                    stderr: outcome.stderr,
                }),
                Err(message) => failures.push(HookFailure {
                    hook: hook.name.clone(),
                    exit_code: None,
                    timed_out: false,
                    stderr: message,
                }),
            }
        }
        failures
    }

    /// Run one hook of a phase that must be over by `deadline`.
    #[allow(clippy::too_many_arguments)]
    fn run_hook(
        &self,
        hook: &HookCommand,
        phase: HookPhase,
        project: &str,
        actor: &str,
        operations: &[HookOperation],
        states: &[ProposedStateInput],
        aliases: BTreeMap<String, String>,
        new_revisions: BTreeMap<String, Revision>,
        deadline: Instant,
    ) -> std::result::Result<HookOutcome, String> {
        let mut run = RunDirectory::create("molds-hook-").map_err(|e| e.to_string())?;
        let envelope = HookEnvelope {
            envelope_version: HOOK_ENVELOPE_VERSION,
            phase,
            project: project.to_string(),
            operations: operations.to_vec(),
            actor: actor.to_string(),
            proposed_states: materialize_states(&run, states)?,
            aliases,
            new_revisions,
        };
        // The envelope names every operation and proposed state of the write,
        // so it grows with a batch and has no cap of its own: it reaches the
        // hook as a file, and a partial one would hide operations from policy.
        let input = to_vec(&envelope).map_err(|e| e.to_string())?;
        let stdin = run.stdin(&input).map_err(|e| e.to_string())?;

        // Writing all of that took time, a batch's worth of files at worst,
        // and it comes out of the phase like the hook's own run. What is
        // left is therefore measured only now, where the hook starts.
        let timeout = deadline
            .saturating_duration_since(Instant::now())
            .min(hook.timeout);
        if timeout.is_zero() {
            return Ok(HookOutcome {
                success: false,
                exit_code: None,
                timed_out: true,
                stderr: POST_WRITE_HOOK_BUDGET_EXHAUSTED.to_string(),
            });
        }
        let nesting = HookNesting::inherited();
        let mut command = Command::new(&hook.program);
        let url = match phase {
            HookPhase::PreWrite => &self.read_only_url,
            HookPhase::PostWrite => &self.app_url,
        };
        // The hook's child environment: remove what no child inherits, then
        // set the URLs and the marker a hook of this phase may have.
        for variable in name::CHILD_ENVIRONMENT_REMOVED {
            command.env_remove(variable);
        }
        command
            .args(&hook.arguments)
            .stdin(stdin)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env(
                name::MOLDS_BIN,
                env::current_exe().map_err(|error| error.to_string())?,
            )
            .env(name::MOLDS_DATABASE_URL, url)
            .env(name::MOLDS_INTERNAL_HOOK, "1")
            .env(name::MOLDS_HOOK_DEPTH, (nesting.depth + 1).to_string())
            .env(
                name::MOLDS_HOOK_DEADLINE,
                nesting.child_hook_deadline_millis(timeout),
            )
            .env(name::MOLDS_ACTOR, hook_actor(&hook.name, actor))
            .env(name::MOLDS_PROJECT, project)
            .env("HOME", run.home())
            .env("XDG_CONFIG_HOME", run.home().join("config"));
        if let Some(profiles_dir) = &self.profiles_dir {
            command.env(name::MOLDS_PROFILES_DIR, profiles_dir);
        } else {
            command.env_remove(name::MOLDS_PROFILES_DIR);
        }
        if let Some(installation_id) = &self.installation_id {
            command.env(name::MOLDS_INSTALLATION_ID, installation_id);
        } else {
            command.env_remove(name::MOLDS_INSTALLATION_ID);
        }
        match phase {
            HookPhase::PreWrite => {
                command.env(name::MOLDS_IN_HOOK, "1");
            }
            HookPhase::PostWrite => {
                command
                    .env_remove(name::MOLDS_IN_HOOK)
                    .env(name::MOLDS_RO_URL, &self.read_only_url);
            }
        }

        let output = run_bounded_profile_subprocess(
            command,
            timeout,
            None,
            Some(PROFILE_SUBPROCESS_STDERR_MAX_BYTES),
            run,
        )
        .map_err(hook_subprocess_error)?;
        let stderr = output.stderr.expect("captured hook stderr");
        if stderr.overflowed {
            return Err(format!(
                "hook stderr exceeded {PROFILE_SUBPROCESS_STDERR_MAX_BYTES} bytes"
            ));
        }
        let stderr = String::from_utf8(stderr.bytes)
            .map_err(|error| format!("hook stderr is not UTF-8: {error}"))?;
        Ok(HookOutcome {
            success: output.status.success() && !output.timed_out,
            exit_code: output.status.code(),
            timed_out: output.timed_out,
            stderr: redact_secrets(stderr.trim(), &self.secrets),
        })
    }
}

/// Where this process stands among nested hooks: what the hook that started
/// it, or started the command that did, was given in its environment. A
/// post-write hook may write, and that write runs hooks of its own; a hook
/// that reacts to its own writes would otherwise go on for ever, each level
/// with a fresh time budget.
struct HookNesting {
    /// How many hooks this process runs inside; zero for an ordinary command.
    depth: u32,
    /// The hook deadline this process inherited (`MOLDS_HOOK_DEADLINE`): when
    /// the innermost enclosing hook will be stopped.
    deadline: Option<SystemTime>,
}

impl HookNesting {
    /// A value that does not parse counts as a bound already reached: the
    /// variables are set by molds alone, and a doubt must not unbound a hook.
    fn inherited() -> HookNesting {
        let depth = env::var(name::MOLDS_HOOK_DEPTH)
            .map_or(0, |depth| depth.parse().unwrap_or(HOOK_NESTING_MAX));
        let deadline = env::var(name::MOLDS_HOOK_DEADLINE)
            .ok()
            .and_then(|deadline| match deadline.parse() {
                // Past what the clock can express is no bound at all.
                Ok(milliseconds) => UNIX_EPOCH.checked_add(Duration::from_millis(milliseconds)),
                Err(_) => Some(UNIX_EPOCH),
            });
        HookNesting { depth, deadline }
    }

    /// A phase budget, cut to what is left before the enclosing hook is
    /// stopped. The enclosing hook's molds enforces that time itself; this
    /// lets a nested write fail in the ordinary way just before.
    fn within(&self, budget: Duration) -> Duration {
        match self.deadline {
            Some(deadline) => budget.min(
                deadline
                    .duration_since(SystemTime::now())
                    .unwrap_or(Duration::ZERO),
            ),
            None => budget,
        }
    }

    /// When a hook given `timeout` from now will be stopped, as the hook's
    /// environment carries it: milliseconds since the Unix epoch. The wall
    /// clock is the one clock a nested process can share. It is never later
    /// than the time this process inherited: a nested hook must not be told
    /// it has longer than the hook around it.
    fn child_hook_deadline_millis(&self, timeout: Duration) -> String {
        let own = SystemTime::now().checked_add(timeout);
        let stop = match (own, self.deadline) {
            (Some(own), Some(inherited)) => Some(own.min(inherited)),
            (own, inherited) => own.or(inherited),
        };
        stop.and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .and_then(|since_epoch| u64::try_from(since_epoch.as_millis()).ok())
            .unwrap_or(u64::MAX)
            .to_string()
    }
}

fn hook_subprocess_error(error: ProfileSubprocessError) -> String {
    match error {
        ProfileSubprocessError::TimeoutTooLarge => "hook timeout is too large".to_string(),
        ProfileSubprocessError::Spawn(error) | ProfileSubprocessError::Control(error) => {
            error.to_string()
        }
        ProfileSubprocessError::Read { stream, error } => match stream {
            ProfileSubprocessStream::Stdout | ProfileSubprocessStream::Stderr => error.to_string(),
        },
        ProfileSubprocessError::ReaderPanicked {
            stream: ProfileSubprocessStream::Stderr,
        } => "hook stderr reader panicked".to_string(),
        ProfileSubprocessError::ReaderPanicked {
            stream: ProfileSubprocessStream::Stdout,
        } => "hook stdout reader panicked".to_string(),
    }
}

/// One mold as a write proposes it, and as it was committed before, as each
/// hook of the write is shown it. The digests are taken here, once: every
/// hook of both phases gets its own copy of the files, but they all hold the
/// same bytes.
#[derive(Debug, Clone)]
pub(crate) struct ProposedStateInput {
    mold: String,
    mold_type: String,
    state: String,
    proposed: StateContents,
    /// The mold as committed before the write; `None` for one it creates.
    committed: Option<StateContents>,
}

impl ProposedStateInput {
    pub(crate) fn new(
        mold: String,
        mold_type: String,
        state: String,
        proposed: String,
        committed: Option<String>,
    ) -> ProposedStateInput {
        ProposedStateInput {
            mold,
            mold_type,
            state,
            proposed: StateContents::new(proposed),
            committed: committed.map(StateContents::new),
        }
    }
}

#[derive(Debug, Clone)]
struct StateContents {
    contents: String,
    sha256: Sha256Digest,
}

impl StateContents {
    fn new(contents: String) -> StateContents {
        let digest: [u8; 32] = Sha256::digest(contents.as_bytes()).into();
        StateContents {
            contents,
            sha256: Sha256Digest::from_sha256_bytes(digest),
        }
    }
}

#[derive(Debug)]
pub(crate) struct HookFailure {
    pub hook: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stderr: String,
}

/// What is recorded for a hook that its phase had no time left to start.
const POST_WRITE_HOOK_BUDGET_EXHAUSTED: &str = "post-write hook budget exhausted";

impl HookFailure {
    fn budget(hook: &str) -> HookFailure {
        HookFailure {
            hook: hook.to_string(),
            exit_code: None,
            timed_out: true,
            stderr: POST_WRITE_HOOK_BUDGET_EXHAUSTED.to_string(),
        }
    }
}

struct HookOutcome {
    success: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    stderr: String,
}

/// Refuse a write attempted from inside a pre-write hook or auditor, whose
/// read-only role could only fail it later with a raw permission error.
pub fn ensure_write_allowed() -> Result<()> {
    if env::var_os(name::MOLDS_IN_HOOK).is_some() {
        return Err(StoreError::Invalid(
            "write refused from a pre-write hook".to_string(),
        ));
    }
    Ok(())
}

/// Write each proposed state to a file of its own in the hook's run
/// directory and return how the envelope names them. The files are closed
/// here: a batch has a state per mold it changes, and an open file for
/// each would run the process out of descriptors.
fn materialize_states(
    run: &RunDirectory,
    states: &[ProposedStateInput],
) -> std::result::Result<Vec<ProposedState>, String> {
    let write = |name: String, state: &StateContents| {
        let (mut file, path) = run.file(&name).map_err(|e| e.to_string())?;
        file.write_all(state.contents.as_bytes())
            .map_err(|e| e.to_string())?;
        Ok::<_, String>(CommittedState {
            path: path.to_string_lossy().into_owned(),
            bytes: state.contents.len() as u64,
            sha256: state.sha256.clone(),
        })
    };
    let mut entries = Vec::with_capacity(states.len());
    for (index, state) in states.iter().enumerate() {
        let proposed = write(format!("state-{index}"), &state.proposed)?;
        let committed = state
            .committed
            .as_ref()
            .map(|committed| write(format!("committed-{index}"), committed))
            .transpose()?;
        entries.push(ProposedState {
            id: state.mold.clone(),
            path: proposed.path,
            bytes: proposed.bytes,
            sha256: proposed.sha256,
            committed,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn hook_input_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let run = RunDirectory::create("molds-hook-").unwrap();
        let (state, _) = run.file("state-0").unwrap();
        let mode = |metadata: fs::Metadata| metadata.permissions().mode() & 0o777;
        assert_eq!(mode(fs::metadata(run.path()).unwrap()), 0o700);
        assert_eq!(mode(fs::metadata(run.path().join("stdin")).unwrap()), 0o600);
        assert_eq!(mode(state.metadata().unwrap()), 0o600);
    }

    #[test]
    fn hook_stderr_flood_is_stopped_at_the_live_limit() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let hook = directory.path().join("flood");
        fs::write(
            &hook,
            "#!/bin/sh\nwhile :; do printf xxxxxxxxxxxxxxxx >&2; done\n",
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
        let config = HookRunner::new(vec![HookCommand::path("flood", hook)], "postgres://unused");
        let error = config
            .run_pre_write_hooks("test", "test", &[], &[])
            .unwrap_err();
        assert!(error.to_string().contains("stderr exceeded"));
    }

    #[test]
    fn hook_filters_skip_non_matching_writes_and_report_lock_scope() {
        use molds_contract::hooks::HookPayload;
        use serde_json::json;

        let veto_hook = HookCommand::argv(
            "gate",
            "/bin/sh",
            vec!["-c".to_string(), "exit 1".to_string()],
        )
        .with_scope(HookScope::Mold)
        .with_filter(Some(HookFilter {
            ops: Some(vec!["state".to_string()]),
            types: Some(vec!["task".to_string()]),
            to_states: Some(vec!["closed".to_string()]),
        }));
        let project_hook = HookCommand::argv(
            "limit",
            "/bin/sh",
            vec!["-c".to_string(), "exit 0".to_string()],
        )
        .with_scope(HookScope::Project)
        .with_filter(Some(HookFilter {
            ops: Some(vec!["state".to_string()]),
            ..HookFilter::default()
        }));
        let runner = HookRunner::from_phases(
            vec![veto_hook, project_hook],
            Vec::new(),
            "postgres://unused",
            "postgres://unused",
        );

        assert!(!runner.needs_exclusive_project_lock_for_ops(&["section_append", "field_set"]));
        assert!(runner.needs_exclusive_project_lock_for_ops(&["state"]));

        // Non-matching operation: neither hook matches, so `/bin/false` never runs.
        let append_op = HookOperation {
            op: "section_append".to_string(),
            id: Some("work-1".to_string()),
            base_revision: None,
            payload: HookPayload::bounded(json!({"section": "Notes", "content": "hi"})),
        };
        let task_closed = ProposedStateInput::new(
            "work-1".to_string(),
            "task".to_string(),
            "closed".to_string(),
            "{}".to_string(),
            None,
        );
        assert!(
            runner
                .run_pre_write_hooks(
                    "work",
                    "agent",
                    &[append_op],
                    std::slice::from_ref(&task_closed),
                )
                .is_ok()
        );

        // Multi-mold batch where note closes and task retitles: conjunction is
        // evaluated per operation, so `gate` must not match.
        let note_close = HookOperation {
            op: "state".to_string(),
            id: Some("work-2".to_string()),
            base_revision: None,
            payload: HookPayload::bounded(json!({"from": "open", "to": "closed"})),
        };
        let task_title = HookOperation {
            op: "title_set".to_string(),
            id: Some("work-1".to_string()),
            base_revision: None,
            payload: HookPayload::bounded(json!({"from": "a", "to": "b"})),
        };
        let note_closed = ProposedStateInput::new(
            "work-2".to_string(),
            "note".to_string(),
            "closed".to_string(),
            "{}".to_string(),
            None,
        );
        assert!(
            runner
                .run_pre_write_hooks(
                    "work",
                    "agent",
                    &[note_close, task_title],
                    &[task_closed.clone(), note_closed],
                )
                .is_ok()
        );

        // Matching state transition on task -> closed runs `gate` (`/bin/false`) and vetoes.
        let task_close = HookOperation {
            op: "state".to_string(),
            id: Some("work-1".to_string()),
            base_revision: None,
            payload: HookPayload::bounded(json!({"from": "open", "to": "closed"})),
        };
        let error = runner
            .run_pre_write_hooks("work", "agent", &[task_close], &[task_closed])
            .unwrap_err();
        assert!(matches!(error, StoreError::HookVeto { ref hook, .. } if hook == "gate"));
    }
}
