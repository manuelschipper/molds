//! Frozen profile package, pin, audit, and runtime configuration contracts.

use crate::edge_type::EdgeType;
use crate::git_commit::GitCommit;
use crate::hooks::{HookPhase, STATE_ADMIN_HOOK_OPERATION, TYPE_ADMIN_HOOK_OPERATION};
use crate::installation_id::InstallationId;
use crate::ops::OpKind;
use crate::results::{EdgeRuleDefinition, StateDefinition, TypeDefinition};
use crate::sha256::Sha256Digest;
use crate::state_name::StateName;
use crate::type_name::TypeName;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Name of the built-in default profile, which restricts nothing. Reserved: no
/// package may be installed under it.
pub const DEFAULT_PROFILE_NAME: &str = "default";
/// Version of the built-in default profile.
pub const DEFAULT_PROFILE_VERSION: &str = "1";
/// Profile audit version: the `audit_version` of the profile audit envelope
/// and the profile audit result.
pub const PROFILE_AUDIT_VERSION: u32 = 1;
/// Default audit timeout in seconds for a profile whose manifest names none.
pub const DEFAULT_AUDIT_TIMEOUT_SECONDS: u64 = 60;
/// Default audit output limit in bytes (8 MiB) of the audit command's standard
/// output.
pub const DEFAULT_AUDIT_OUTPUT_LIMIT_BYTES: u64 = 8 * 1024 * 1024;
/// Default hook timeout in seconds for one hook; the phase budget bounds the
/// sum.
pub const DEFAULT_HOOK_TIMEOUT_SECONDS: u64 = 5;
/// Default hook phase budget: total seconds all pre-write (or all post-write)
/// hooks of one write may take. Exceeding the pre-write budget fails
/// `budget_exceeded`.
pub const DEFAULT_HOOK_PHASE_BUDGET_SECONDS: u64 = 10;
/// Largest value any profile timeout may take, in seconds (365 days): the audit
/// timeout, a hook timeout, or a phase budget.
pub const MAX_PROFILE_TIMEOUT_SECONDS: u64 = 365 * 24 * 60 * 60;
/// Largest audit output limit a profile may ask for, in bytes (64 MiB).
pub const MAX_PROFILE_OUTPUT_LIMIT_BYTES: u64 = 64 * 1024 * 1024;
/// Profile configuration input bound in bytes (64 KiB) of the TOML given to
/// `profile activate`.
pub const PROFILE_CONFIG_MAX_BYTES: usize = 64 * 1024;

/// Profile contract version a profile's `compatibility.core` requirement must
/// match at `profile install`. Pinned here, not derived from the crate version:
/// a molds release does not bump it. Bump it only when the profile contract
/// breaks; doing so rejects every installed package whose `core` range excludes
/// the new value.
const PROFILE_COMPATIBILITY_CORE_VERSION: semver::Version = semver::Version::new(0, 1, 0);

/// One canonical descriptor is the source of the built-in profile digest.
pub const DEFAULT_PROFILE_DESCRIPTOR: &str =
    r#"{"name":"default","version":"1","kind":"builtin-unrestricted"}"#;

/// A profile pin: the exact `name@version` and package digest a project is
/// bound to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfilePin {
    pub name: String,
    pub version: String,
    pub digest: Sha256Digest,
}

/// Validated profile package provenance, serialized as the flat
/// `source_kind`, `source`, and `resolved_commit` fields used by receipts and
/// command results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfilePackageSource(ProfilePackageSourceValue);

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProfilePackageSourceValue {
    Local {
        source: String,
    },
    Git {
        source: String,
        resolved_commit: GitCommit,
    },
}

impl ProfilePackageSource {
    pub fn local(source: String) -> Result<ProfilePackageSource, String> {
        validate_profile_source_locator(&source)?;
        Ok(ProfilePackageSource(ProfilePackageSourceValue::Local {
            source,
        }))
    }

    pub fn git(source: String, resolved_commit: GitCommit) -> Result<ProfilePackageSource, String> {
        validate_profile_source_locator(&source)?;
        Ok(ProfilePackageSource(ProfilePackageSourceValue::Git {
            source,
            resolved_commit,
        }))
    }
}

impl Serialize for ProfilePackageSource {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(3))?;
        match &self.0 {
            ProfilePackageSourceValue::Local { source } => {
                map.serialize_entry("source_kind", "local")?;
                map.serialize_entry("source", source)?;
                map.serialize_entry("resolved_commit", &())?;
            }
            ProfilePackageSourceValue::Git {
                source,
                resolved_commit,
            } => {
                map.serialize_entry("source_kind", "git")?;
                map.serialize_entry("source", source)?;
                map.serialize_entry("resolved_commit", resolved_commit.as_str())?;
            }
        }
        map.end()
    }
}

#[derive(Deserialize)]
#[serde(tag = "source_kind", rename_all = "lowercase", deny_unknown_fields)]
enum ProfilePackageSourceInput {
    Local {
        source: String,
        resolved_commit: (),
    },
    Git {
        source: String,
        resolved_commit: GitCommit,
    },
}

impl<'de> Deserialize<'de> for ProfilePackageSource {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match ProfilePackageSourceInput::deserialize(deserializer)? {
            ProfilePackageSourceInput::Local {
                source,
                resolved_commit: (),
            } => ProfilePackageSource::local(source).map_err(serde::de::Error::custom),
            ProfilePackageSourceInput::Git {
                source,
                resolved_commit,
            } => {
                ProfilePackageSource::git(source, resolved_commit).map_err(serde::de::Error::custom)
            }
        }
    }
}

fn validate_profile_source_locator(source: &str) -> Result<(), String> {
    if source.is_empty() || source.len() > 8 * 1024 || source.chars().any(char::is_control) {
        return Err("profile package source locator is invalid".to_string());
    }
    Ok(())
}

impl ProfilePin {
    pub fn is_default(&self) -> bool {
        self.name == DEFAULT_PROFILE_NAME
    }
}

/// The profile pin of the built-in default profile; its digest is derived from
/// [`DEFAULT_PROFILE_DESCRIPTOR`].
pub fn default_profile_pin() -> ProfilePin {
    let digest: [u8; 32] = Sha256::digest(DEFAULT_PROFILE_DESCRIPTOR.as_bytes()).into();
    ProfilePin {
        name: DEFAULT_PROFILE_NAME.to_string(),
        version: DEFAULT_PROFILE_VERSION.to_string(),
        digest: Sha256Digest::from_sha256_bytes(digest),
    }
}

/// The profile config hash: SHA-256 of the profile configuration's serialized
/// JSON, reported as `config_hash`.
pub fn profile_config_hash(config: &Value) -> Sha256Digest {
    let bytes = serde_json::to_vec(config).expect("JSON profile config serializes");
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    Sha256Digest::from_sha256_bytes(digest)
}

/// What a package says it works with: a semver requirement on the molds core
/// version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionCompatibility {
    pub core: String,
}

/// The package manifest `molds-package.json`, published as the
/// `extension_package` schema shape. A profile is a package whose manifest has
/// `profile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageManifest {
    pub name: String,
    pub version: String,
    pub compatibility: ExtensionCompatibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileManifest>,
}

/// The profile manifest: the `profile` object of a package manifest, declaring
/// the types with their transition modes, states, and transitions, the
/// renames from the version it replaces, the optional audit command, hooks,
/// commands, and docs topics a profile brings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<String>,
    #[serde(default = "empty_object")]
    pub default_config: Value,
    pub types: Vec<TypeDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renames: Option<ProfileRenames>,
    /// Without an audit command, activation checks only that every mold is
    /// of a declared type and in one of its declared states, and that every
    /// edge a restricted type's mold starts matches one of its edge rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit: Option<ProfileAuditCommand>,
    #[serde(default)]
    pub hooks: ProfileHooks,
    #[serde(default)]
    pub commands: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub docs: BTreeMap<String, String>,
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

/// The renames a profile version declares from the version of the same
/// profile it replaces: old type names to new ones, and per type, by its new
/// name, old state names to new ones. Activating this version on a project
/// whose active profile is that `from_version` moves every mold to its new
/// names before the audit. All renames apply at once, so two names may swap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileRenames {
    pub from_version: String,
    #[serde(default)]
    pub types: BTreeMap<String, String>,
    #[serde(default)]
    pub states: BTreeMap<String, BTreeMap<String, String>>,
}

impl ProfileRenames {
    /// Whether these renames, declared by `candidate`, apply on a project
    /// whose active profile is `previous`: only when `candidate` replaces
    /// its `from_version`.
    pub fn apply_to(&self, previous: &ProfilePin, candidate: &ProfilePin) -> bool {
        previous.name == candidate.name && previous.version == self.from_version
    }

    /// The type and state a mold of `mold_type` in `state` has once these
    /// renames apply.
    pub fn rename<'a>(&'a self, mold_type: &'a str, state: &'a str) -> (&'a str, &'a str) {
        let new_type = self.types.get(mold_type).map_or(mold_type, String::as_str);
        let new_state = self
            .states
            .get(new_type)
            .and_then(|states| states.get(state))
            .map_or(state, String::as_str);
        (new_type, new_state)
    }

    /// `types` under the names molds carry before these renames: each type
    /// and state under every name renamed to it, and under its own name unless
    /// that name is renamed away, with edge rules targeting each name of their
    /// target type. A mold's current type and state are declared here exactly
    /// when its renamed ones are declared in `types`, and the same holds for
    /// an edge rule matching an edge.
    pub fn preimage(&self, types: &[TypeDefinition]) -> Vec<TypeDefinition> {
        let no_states = BTreeMap::new();
        let mut preimage = Vec::new();
        for definition in types {
            let states = self.states.get(&definition.name).unwrap_or(&no_states);
            for name in old_names(&self.types, &definition.name) {
                preimage.push(TypeDefinition {
                    name: name.to_string(),
                    states: definition
                        .states
                        .iter()
                        .flat_map(|state| {
                            old_names(states, &state.name).map(|name| StateDefinition {
                                name: name.to_string(),
                                ..state.clone()
                            })
                        })
                        .collect(),
                    // Only states, modes, and edge rules are checked.
                    transitions: Vec::new(),
                    edge_rules: definition
                        .edge_rules
                        .iter()
                        .flat_map(|rule| {
                            old_names(&self.types, &rule.target_type).map(|target| {
                                EdgeRuleDefinition {
                                    edge_type: rule.edge_type.clone(),
                                    target_type: target.to_string(),
                                }
                            })
                        })
                        .collect(),
                    ..definition.clone()
                });
            }
        }
        preimage
    }

    /// Check the renames against the vocabulary `types` of the version that
    /// declares them: at least one rename, valid names, no name renamed to
    /// itself, and every new name declared.
    fn validate(&self, types: &[TypeDefinition]) -> Result<(), String> {
        validate_profile_version(&self.from_version)?;
        if self.types.is_empty() && self.states.values().all(BTreeMap::is_empty) {
            return Err("profile renames must rename a type or a state".to_string());
        }
        let declared = |name: &str| types.iter().find(|definition| definition.name == name);
        for (from, to) in &self.types {
            TypeName::parse(from).map_err(|error| error.to_string())?;
            if from == to {
                return Err(format!("profile renames type {from:?} to itself"));
            }
            if declared(to).is_none() {
                return Err(format!(
                    "profile renames type {from:?} to undeclared {to:?}"
                ));
            }
        }
        for (mold_type, states) in &self.states {
            let definition = declared(mold_type).ok_or_else(|| {
                format!("profile renames states of undeclared type {mold_type:?}")
            })?;
            for (from, to) in states {
                StateName::parse(from).map_err(|error| error.to_string())?;
                if from == to {
                    return Err(format!(
                        "profile renames state {from:?} of type {mold_type:?} to itself"
                    ));
                }
                if !definition.states.iter().any(|state| &state.name == to) {
                    return Err(format!(
                        "profile renames state {from:?} of type {mold_type:?} to undeclared {to:?}"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// The names `renames` maps onto `name`: every old name renamed to it, and
/// `name` itself unless it is renamed away.
fn old_names<'a>(
    renames: &'a BTreeMap<String, String>,
    name: &'a str,
) -> impl Iterator<Item = &'a str> {
    renames
        .iter()
        .filter(move |(_, to)| *to == name)
        .map(|(from, _)| from.as_str())
        .chain((!renames.contains_key(name)).then_some(name))
}

/// The audit command of a profile and the timeout and output limit it runs
/// under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileAuditCommand {
    pub command: Vec<String>,
    #[serde(default = "default_audit_timeout")]
    pub timeout_seconds: u64,
    #[serde(default = "default_audit_output_limit")]
    pub output_limit_bytes: u64,
}

const fn default_audit_timeout() -> u64 {
    DEFAULT_AUDIT_TIMEOUT_SECONDS
}

const fn default_audit_output_limit() -> u64 {
    DEFAULT_AUDIT_OUTPUT_LIMIT_BYTES
}

/// Profile hooks: the `hooks` object of a profile manifest, the pre-write and
/// post-write hooks a profile declares and the phase budget each phase asks
/// for (`*_budget_seconds`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ProfileHooks {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_write_budget_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_write_budget_seconds: Option<u64>,
    #[serde(default)]
    pub pre_write: Vec<ProfileHook>,
    #[serde(default)]
    pub post_write: Vec<ProfileHook>,
}

impl ProfileHooks {
    /// The declared hooks of each phase, pre-write first.
    pub fn by_phase(&self) -> [(HookPhase, &[ProfileHook]); 2] {
        [
            (HookPhase::PreWrite, &self.pre_write),
            (HookPhase::PostWrite, &self.post_write),
        ]
    }
}

/// The hook timeout key `PHASE:NAME` that names one hook in
/// [`ProfileHookBudgets::hook_timeouts`] and in `--hook-timeout
/// PHASE:NAME=SECS`: `pre_write:<hook name>` or `post_write:<hook name>`.
pub fn hook_timeout_key(phase: HookPhase, hook_name: &str) -> String {
    format!("{}:{hook_name}", phase.as_str())
}

/// Lock scope for a pre-write hook: `mold` inspects only the molds changed by
/// the write, while `project` (the default) sees a frozen project under an
/// exclusive project lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookScope {
    Mold,
    #[default]
    Project,
}

/// Optional match filter selecting which writes run a hook. At least one
/// operation of the write must match every populated field (`to_states`
/// matches `create` and `state` operations); omitted fields match anything.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_states: Option<Vec<String>>,
}

/// One hook a profile declares: its name, argv, optional hook timeout,
/// optional pre-write lock scope, and optional write match filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileHook {
    pub name: String,
    pub command: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<HookScope>,
    #[serde(rename = "match", default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<HookFilter>,
}

impl ProfileHook {
    /// The pre-write lock scope this hook requires: `project` when omitted.
    pub fn effective_scope(&self) -> HookScope {
        self.scope.unwrap_or_default()
    }
}

/// Hook budgets resolved at profile activation: the two phase budgets and
/// each hook's timeout, in seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileHookBudgets {
    pub pre_write_budget_seconds: u64,
    pub post_write_budget_seconds: u64,
    pub hook_timeouts: BTreeMap<String, u64>,
}

impl Default for ProfileHookBudgets {
    fn default() -> Self {
        ProfileHookBudgets {
            pre_write_budget_seconds: DEFAULT_HOOK_PHASE_BUDGET_SECONDS,
            post_write_budget_seconds: DEFAULT_HOOK_PHASE_BUDGET_SECONDS,
            hook_timeouts: BTreeMap::new(),
        }
    }
}

/// The profile audit envelope: the JSON a profile's audit command reads on
/// standard input when `profile audit` or `profile activate` checks a project
/// against a candidate profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileAuditEnvelope {
    pub audit_version: u32,
    pub project: String,
    pub installation_id: InstallationId,
    pub candidate: ProfilePin,
    pub config: Value,
    pub types: Vec<TypeDefinition>,
    /// The renames the audit applies before judging, or `None`. The molds the
    /// auditor reads still carry their names from before them.
    pub renames: Option<ProfileRenames>,
    pub timeout_seconds: u64,
    pub output_limit_bytes: u64,
}

/// A profile audit result whose compliance is derived from its violations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileAuditResult {
    audit_version: u32,
    violations: Vec<ProfileViolation>,
}

impl ProfileAuditResult {
    pub fn new(violations: Vec<ProfileViolation>) -> ProfileAuditResult {
        ProfileAuditResult {
            audit_version: PROFILE_AUDIT_VERSION,
            violations,
        }
    }

    pub fn audit_version(&self) -> u32 {
        self.audit_version
    }

    pub fn compliant(&self) -> bool {
        self.violations.is_empty()
    }

    pub fn violations(&self) -> &[ProfileViolation] {
        &self.violations
    }

    pub fn extend_violations(&mut self, violations: Vec<ProfileViolation>) {
        self.violations.extend(violations);
    }
}

impl Serialize for ProfileAuditResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("audit_version", &self.audit_version())?;
        map.serialize_entry("compliant", &self.compliant())?;
        map.serialize_entry("violations", self.violations())?;
        map.end()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileAuditResultInput {
    audit_version: u32,
    compliant: bool,
    violations: Vec<ProfileViolation>,
}

impl<'de> Deserialize<'de> for ProfileAuditResult {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let input = ProfileAuditResultInput::deserialize(deserializer)?;
        if input.audit_version != PROFILE_AUDIT_VERSION {
            return Err(serde::de::Error::custom(format!(
                "unsupported profile audit version {}",
                input.audit_version
            )));
        }
        if input.compliant != input.violations.is_empty() {
            return Err(serde::de::Error::custom(
                "audit compliant flag must agree with violations",
            ));
        }
        Ok(ProfileAuditResult::new(input.violations))
    }
}

/// One profile audit violation: the rule broken, the mold that breaks it if
/// any, and a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileViolation {
    pub rule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mold: Option<String>,
    pub message: String,
}

impl PackageManifest {
    /// Check that this package manifest is an installable profile and return its
    /// profile manifest.
    pub fn validate_profile(&self) -> Result<&ProfileManifest, String> {
        validate_package_name(&self.name)?;
        validate_profile_version(&self.version)?;
        if self.name == DEFAULT_PROFILE_NAME {
            return Err("the reserved default profile cannot be installed".to_string());
        }
        let core_requirement = semver::VersionReq::parse(&self.compatibility.core)
            .map_err(|error| format!("invalid core compatibility requirement: {error}"))?;
        if !core_requirement.matches(&PROFILE_COMPATIBILITY_CORE_VERSION) {
            return Err("profile compatibility must include molds 0.1".to_string());
        }
        let profile = self
            .profile
            .as_ref()
            .ok_or_else(|| "package is not a profile".to_string())?;
        profile.validate()?;
        if profile
            .renames
            .as_ref()
            .is_some_and(|renames| renames.from_version == self.version)
        {
            return Err("profile renames must be from another version".to_string());
        }
        Ok(profile)
    }
}

impl ProfileManifest {
    /// Check a profile manifest's own rules: the type rules of
    /// [`validate_types`], bounded timeouts, and normalized relative paths.
    pub fn validate(&self) -> Result<(), String> {
        if !self.default_config.is_object() {
            return Err("profile default_config must be an object".to_string());
        }
        if self.config_schema.is_none() && self.default_config != empty_object() {
            return Err(
                "a profile without config_schema must use an empty default_config".to_string(),
            );
        }
        validate_types(&self.types)?;
        if let Some(renames) = &self.renames {
            renames.validate(&self.types)?;
        }
        if let Some(audit) = &self.audit {
            validate_argv(&audit.command, "audit command")?;
            validate_timeout(audit.timeout_seconds, "audit timeout")?;
            validate_output_limit(audit.output_limit_bytes, "audit output limit")?;
        }
        for (phase, hooks) in self.hooks.by_phase() {
            validate_hooks(phase, hooks, &self.types)?;
        }
        if let Some(seconds) = self.hooks.pre_write_budget_seconds {
            validate_timeout(seconds, "pre-write phase budget")?;
        }
        if let Some(seconds) = self.hooks.post_write_budget_seconds {
            validate_timeout(seconds, "post-write phase budget")?;
        }
        for (name, command) in &self.commands {
            validate_command_name(name)?;
            validate_argv(command, "profile command")?;
        }
        for (topic, path) in &self.docs {
            validate_command_name(topic)?;
            validate_relative_path(path)?;
        }
        if let Some(path) = &self.config_schema {
            validate_relative_path(path)?;
        }
        Ok(())
    }
}

/// Check a declared type vocabulary: at least one type, exactly one default
/// type, unique type names, and in each type at least one state, exactly one
/// default state that is initial, unique state names, declared transition
/// endpoints, and unique edge rules whose target types are declared.
pub fn validate_types(types: &[TypeDefinition]) -> Result<(), String> {
    if types.is_empty() {
        return Err("profile types must not be empty".to_string());
    }
    if types
        .iter()
        .filter(|mold_type| mold_type.is_default)
        .count()
        != 1
    {
        return Err("profile types must contain exactly one default".to_string());
    }
    let mut type_names = BTreeSet::new();
    for mold_type in types {
        TypeName::parse(&mold_type.name).map_err(|error| error.to_string())?;
        if !type_names.insert(mold_type.name.as_str()) {
            return Err("profile type names must be unique".to_string());
        }
        let name = &mold_type.name;
        if mold_type.states.is_empty() {
            return Err(format!("type {name:?} states must not be empty"));
        }
        if mold_type
            .states
            .iter()
            .filter(|state| state.is_default)
            .count()
            != 1
        {
            return Err(format!(
                "type {name:?} states must contain exactly one default"
            ));
        }
        if mold_type
            .states
            .iter()
            .any(|state| state.is_default && !state.is_initial)
        {
            return Err(format!("type {name:?} default state must be initial"));
        }
        let mut state_names = BTreeSet::new();
        for state in &mold_type.states {
            StateName::parse(&state.name).map_err(|error| error.to_string())?;
            if !state_names.insert(state.name.as_str()) {
                return Err(format!("type {name:?} state names must be unique"));
            }
        }
        for transition in &mold_type.transitions {
            if !state_names.contains(transition.from.as_str())
                || !state_names.contains(transition.to.as_str())
            {
                return Err(format!(
                    "type {name:?} transition references an undeclared state"
                ));
            }
        }
    }
    for mold_type in types {
        let name = &mold_type.name;
        let mut rules = BTreeSet::new();
        for rule in &mold_type.edge_rules {
            EdgeType::parse(&rule.edge_type).map_err(|error| error.to_string())?;
            if !type_names.contains(rule.target_type.as_str()) {
                return Err(format!(
                    "type {name:?} edge rule references an undeclared type"
                ));
            }
            if !rules.insert((&rule.edge_type, &rule.target_type)) {
                return Err(format!("type {name:?} edge rules must be unique"));
            }
        }
    }
    Ok(())
}

fn validate_hooks(
    phase: HookPhase,
    hooks: &[ProfileHook],
    types: &[TypeDefinition],
) -> Result<(), String> {
    let phase_name = phase.as_str();
    let mut names = BTreeSet::new();
    for hook in hooks {
        validate_command_name(&hook.name)?;
        if !names.insert(&hook.name) {
            return Err(format!("duplicate {phase_name} hook {:?}", hook.name));
        }
        validate_argv(&hook.command, "hook command")?;
        if let Some(timeout) = hook.timeout_seconds {
            validate_timeout(timeout, "hook timeout")?;
        }
        if phase == HookPhase::PostWrite && hook.scope.is_some() {
            return Err(format!(
                "{phase_name} hook {:?} does not accept scope",
                hook.name
            ));
        }
        if let Some(filter) = &hook.filter {
            validate_hook_filter(phase_name, &hook.name, filter, types)?;
        }
    }
    Ok(())
}

fn is_valid_hook_op(op: &str) -> bool {
    op == TYPE_ADMIN_HOOK_OPERATION
        || op == STATE_ADMIN_HOOK_OPERATION
        || OpKind::ALL
            .into_iter()
            .filter(|kind| *kind != OpKind::Emit)
            .any(|kind| kind.as_str() == op)
}

fn validate_hook_filter(
    phase: &str,
    hook_name: &str,
    filter: &HookFilter,
    types: &[TypeDefinition],
) -> Result<(), String> {
    if filter.ops.is_none() && filter.types.is_none() && filter.to_states.is_none() {
        return Err(format!(
            "{phase} hook {hook_name:?} match filter must specify at least one of ops, types, or to_states"
        ));
    }
    if let Some(ops) = &filter.ops {
        if ops.is_empty() {
            return Err(format!(
                "{phase} hook {hook_name:?} match.ops must not be empty"
            ));
        }
        let mut seen = BTreeSet::new();
        for op in ops {
            if !is_valid_hook_op(op) {
                return Err(format!(
                    "{phase} hook {hook_name:?} match.ops contains unknown hook operation {op:?}"
                ));
            }
            if !seen.insert(op.as_str()) {
                return Err(format!(
                    "{phase} hook {hook_name:?} match.ops contains duplicate {op:?}"
                ));
            }
        }
    }
    let declared_types: BTreeMap<&str, &TypeDefinition> = types
        .iter()
        .map(|definition| (definition.name.as_str(), definition))
        .collect();
    if let Some(filter_types) = &filter.types {
        if filter_types.is_empty() {
            return Err(format!(
                "{phase} hook {hook_name:?} match.types must not be empty"
            ));
        }
        let mut seen = BTreeSet::new();
        for mold_type in filter_types {
            if !declared_types.contains_key(mold_type.as_str()) {
                return Err(format!(
                    "{phase} hook {hook_name:?} match.types references undeclared type {mold_type:?}"
                ));
            }
            if !seen.insert(mold_type.as_str()) {
                return Err(format!(
                    "{phase} hook {hook_name:?} match.types contains duplicate {mold_type:?}"
                ));
            }
        }
    }
    if let Some(to_states) = &filter.to_states {
        if to_states.is_empty() {
            return Err(format!(
                "{phase} hook {hook_name:?} match.to_states must not be empty"
            ));
        }
        let candidate_types: Vec<&TypeDefinition> = match &filter.types {
            Some(filter_types) => filter_types
                .iter()
                .filter_map(|name| declared_types.get(name.as_str()).copied())
                .collect(),
            None => types.iter().collect(),
        };
        let mut seen = BTreeSet::new();
        for state in to_states {
            let known = candidate_types
                .iter()
                .any(|definition| definition.states.iter().any(|s| &s.name == state));
            if !known {
                return Err(format!(
                    "{phase} hook {hook_name:?} match.to_states references undeclared state {state:?}"
                ));
            }
            if !seen.insert(state.as_str()) {
                return Err(format!(
                    "{phase} hook {hook_name:?} match.to_states contains duplicate {state:?}"
                ));
            }
        }
    }
    Ok(())
}

fn validate_positive(value: u64, name: &str) -> Result<(), String> {
    if value == 0 {
        return Err(format!("{name} must be positive"));
    }
    Ok(())
}

/// Check a profile timeout in seconds: positive and at most
/// [`MAX_PROFILE_TIMEOUT_SECONDS`]. `name` labels the value in the message.
pub fn validate_timeout(value: u64, name: &str) -> Result<(), String> {
    validate_positive(value, name)?;
    if value > MAX_PROFILE_TIMEOUT_SECONDS {
        return Err(format!(
            "{name} must not exceed {MAX_PROFILE_TIMEOUT_SECONDS} seconds"
        ));
    }
    Ok(())
}

/// Check an audit output limit in bytes: positive and at most
/// [`MAX_PROFILE_OUTPUT_LIMIT_BYTES`].
pub fn validate_output_limit(value: u64, name: &str) -> Result<(), String> {
    validate_positive(value, name)?;
    if value > MAX_PROFILE_OUTPUT_LIMIT_BYTES {
        return Err(format!(
            "{name} must not exceed {MAX_PROFILE_OUTPUT_LIMIT_BYTES} bytes"
        ));
    }
    Ok(())
}

/// Check a package name, which is also the profile name: `[a-z][a-z0-9-]*`,
/// at most 100 bytes.
pub fn validate_package_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 100
        || !name.as_bytes()[0].is_ascii_lowercase()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err("profile name must match [a-z][a-z0-9-]* (max 100 bytes)".to_string());
    }
    Ok(())
}

/// Check a profile version: 1 to 100 ASCII alphanumeric, `.`, `+`, `_`, or
/// `-` bytes. It is an opaque label, not a semver.
pub fn validate_profile_version(version: &str) -> Result<(), String> {
    if version.is_empty()
        || version.len() > 100
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'_' | b'-'))
    {
        return Err(
            "profile version must use 1-100 ASCII alphanumeric, '.', '+', '_', or '-' bytes"
                .to_string(),
        );
    }
    Ok(())
}

/// Split a profile selector `NAME@VERSION` into its validated name and
/// version.
pub fn parse_selector(selector: &str) -> Result<(&str, &str), String> {
    let (name, version) = selector
        .split_once('@')
        .ok_or_else(|| "profile selector must be NAME@VERSION".to_string())?;
    if version.contains('@') {
        return Err("profile selector must contain exactly one '@'".to_string());
    }
    validate_package_name(name)?;
    validate_profile_version(version)?;
    Ok((name, version))
}

/// Check a profile pin's name and version, and that a pin named `default` is
/// exactly the built-in one.
pub fn validate_profile_pin(pin: &ProfilePin) -> Result<(), String> {
    validate_package_name(&pin.name)?;
    validate_profile_version(&pin.version)?;
    if pin.is_default() && pin != &default_profile_pin() {
        return Err("the built-in default profile identity is fixed".to_string());
    }
    Ok(())
}

/// Check a profile asset path: relative to the package root and normalized,
/// with no empty, `.`, or `..` component.
pub fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.is_empty()
        || path.contains('\0')
        || path.starts_with('/')
        || path.starts_with('\\')
        || path
            .split(['/', '\\'])
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!(
            "profile asset path {path:?} must be normalized and relative"
        ));
    }
    Ok(())
}

/// Check a profile command line: nonempty, with a program that is a profile
/// asset path.
pub fn validate_argv(argv: &[String], label: &str) -> Result<(), String> {
    if argv.is_empty() {
        return Err(format!("{label} must contain a program"));
    }
    validate_relative_path(&argv[0])
}

/// Check the name of a profile command, hook, or docs topic: the package name
/// grammar.
pub fn validate_command_name(name: &str) -> Result<(), String> {
    validate_package_name(name)
        .map_err(|_| format!("profile command/hook/doc name {name:?} must use kebab-case"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::results::{EdgeRuleDefinition, StateDefinition, TransitionDefinition};
    use crate::transition_mode::TransitionMode;

    #[test]
    fn default_pin_is_stable_and_reserved() {
        // Stored project pins must equal this identity, so editing the
        // descriptor would orphan every project on the built-in profile.
        let pin = default_profile_pin();
        assert_eq!(pin.name, "default");
        assert_eq!(pin.version, "1");
        assert_eq!(
            pin.digest.as_str(),
            "sha256:cab0f0f25b6df1db3b6538fb068dcd897977bfe9f2382ce2bd71207b62cbc483"
        );
        assert!(validate_profile_pin(&pin).is_ok());
        let forged = ProfilePin {
            digest: Sha256Digest::from_sha256_bytes([0; 32]),
            ..pin
        };
        assert!(validate_profile_pin(&forged).is_err());
    }

    #[test]
    fn selectors_are_bounded_path_safe_components() {
        assert_eq!(parse_selector("sample@1.0.0").unwrap(), ("sample", "1.0.0"));
        for invalid in ["sample", "sample@", "sample@1@2", "Sample@1", "sample@../1"] {
            assert!(parse_selector(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn asset_paths_stay_inside_the_package_tree() {
        // Hook, audit and command programs and every docs or schema asset
        // resolve under the digest-verified package directory.
        for valid in ["molds-sample", "bin/hook", "docs/guide.md"] {
            assert!(validate_relative_path(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "", "/abs", "\\abs", "../x", "a/../b", "a//b", "a\\..\\b", "./a", "a/", "a\0b",
        ] {
            assert!(validate_relative_path(invalid).is_err(), "{invalid:?}");
        }
    }

    fn sample_package() -> PackageManifest {
        let hook = |name: &str| ProfileHook {
            name: name.to_string(),
            command: vec!["molds-sample".to_string(), "hook".to_string()],
            timeout_seconds: Some(5),
            scope: None,
            filter: None,
        };
        PackageManifest {
            name: "sample".to_string(),
            version: "1.0.0".to_string(),
            compatibility: ExtensionCompatibility {
                core: ">=0.1.0,<0.2.0".to_string(),
            },
            profile: Some(ProfileManifest {
                config_schema: None,
                default_config: empty_object(),
                types: vec![
                    TypeDefinition {
                        name: "task".to_string(),
                        is_default: true,
                        transition_mode: TransitionMode::Restricted,
                        states: vec![
                            StateDefinition {
                                name: "open".to_string(),
                                is_default: true,
                                is_initial: true,
                            },
                            StateDefinition {
                                name: "closed".to_string(),
                                is_default: false,
                                is_initial: false,
                            },
                        ],
                        transitions: vec![TransitionDefinition {
                            from: "open".to_string(),
                            to: "closed".to_string(),
                        }],
                        edge_rules: vec![EdgeRuleDefinition {
                            edge_type: "part-of".to_string(),
                            target_type: "note".to_string(),
                        }],
                    },
                    TypeDefinition {
                        name: "note".to_string(),
                        is_default: false,
                        transition_mode: TransitionMode::Open,
                        states: vec![StateDefinition {
                            name: "open".to_string(),
                            is_default: true,
                            is_initial: true,
                        }],
                        transitions: Vec::new(),
                        edge_rules: Vec::new(),
                    },
                ],
                renames: Some(ProfileRenames {
                    from_version: "0.9.0".to_string(),
                    types: BTreeMap::from([("job".to_string(), "task".to_string())]),
                    states: BTreeMap::from([(
                        "task".to_string(),
                        BTreeMap::from([("done".to_string(), "closed".to_string())]),
                    )]),
                }),
                audit: Some(ProfileAuditCommand {
                    command: vec!["molds-sample".to_string(), "audit".to_string()],
                    timeout_seconds: 60,
                    output_limit_bytes: 1024,
                }),
                hooks: ProfileHooks {
                    pre_write: vec![hook("check"), hook("lint")],
                    ..ProfileHooks::default()
                },
                commands: BTreeMap::new(),
                docs: BTreeMap::new(),
            }),
        }
    }

    #[test]
    fn manifests_violating_one_rule_are_rejected() {
        assert!(sample_package().validate_profile().is_ok());
        let mut without_audit = sample_package();
        without_audit.profile.as_mut().unwrap().audit = None;
        assert!(without_audit.validate_profile().is_ok());
        type Violation = fn(&mut PackageManifest);
        let rules: [(&str, Violation); 23] = [
            ("reserved name", |package| {
                package.name = "default".to_string();
            }),
            ("core range", |package| {
                package.compatibility.core = ">=0.2.0".to_string();
            }),
            ("not a profile", |package| package.profile = None),
            ("no default type", |package| {
                package.profile.as_mut().unwrap().types[0].is_default = false;
            }),
            ("two default types", |package| {
                package.profile.as_mut().unwrap().types[1].is_default = true;
            }),
            ("duplicate type", |package| {
                package.profile.as_mut().unwrap().types[1].name = "task".to_string();
            }),
            ("no default state", |package| {
                package.profile.as_mut().unwrap().types[0].states[0].is_default = false;
            }),
            ("two default states", |package| {
                package.profile.as_mut().unwrap().types[0].states[1].is_default = true;
            }),
            ("non-initial default state", |package| {
                package.profile.as_mut().unwrap().types[0].states[0].is_initial = false;
            }),
            ("duplicate state", |package| {
                package.profile.as_mut().unwrap().types[0].states[1].name = "open".to_string();
            }),
            ("undeclared transition state", |package| {
                package.profile.as_mut().unwrap().types[0].transitions[0].to = "done".to_string();
            }),
            ("undeclared edge rule target type", |package| {
                package.profile.as_mut().unwrap().types[0].edge_rules[0].target_type =
                    "epic".to_string();
            }),
            ("duplicate edge rule", |package| {
                let rules = &mut package.profile.as_mut().unwrap().types[0].edge_rules;
                rules.push(rules[0].clone());
            }),
            ("config without schema", |package| {
                package.profile.as_mut().unwrap().default_config =
                    serde_json::json!({"strict": true});
            }),
            ("zero audit timeout", |package| {
                package
                    .profile
                    .as_mut()
                    .unwrap()
                    .audit
                    .as_mut()
                    .unwrap()
                    .timeout_seconds = 0;
            }),
            ("oversized hook timeout", |package| {
                package.profile.as_mut().unwrap().hooks.pre_write[0].timeout_seconds =
                    Some(MAX_PROFILE_TIMEOUT_SECONDS + 1);
            }),
            ("duplicate hook", |package| {
                package.profile.as_mut().unwrap().hooks.pre_write[1].name = "check".to_string();
            }),
            ("renames from its own version", |package| {
                package
                    .profile
                    .as_mut()
                    .unwrap()
                    .renames
                    .as_mut()
                    .unwrap()
                    .from_version = "1.0.0".to_string();
            }),
            ("renames nothing", |package| {
                let renames = package.profile.as_mut().unwrap().renames.as_mut().unwrap();
                renames.types.clear();
                renames.states.clear();
            }),
            ("type renamed to an undeclared type", |package| {
                let renames = package.profile.as_mut().unwrap().renames.as_mut().unwrap();
                renames.types.insert("job".to_string(), "epic".to_string());
            }),
            ("state renamed to itself", |package| {
                let renames = package.profile.as_mut().unwrap().renames.as_mut().unwrap();
                renames
                    .states
                    .get_mut("task")
                    .unwrap()
                    .insert("open".to_string(), "open".to_string());
            }),
            ("states renamed in an undeclared type", |package| {
                let renames = package.profile.as_mut().unwrap().renames.as_mut().unwrap();
                let states = renames.states.remove("task").unwrap();
                renames.states.insert("job".to_string(), states);
            }),
            ("hook program outside the package", |package| {
                package.profile.as_mut().unwrap().hooks.pre_write[0].command[0] =
                    "../bin/sh".to_string();
            }),
        ];
        for (rule, violate) in rules {
            let mut package = sample_package();
            violate(&mut package);
            assert!(package.validate_profile().is_err(), "{rule}");
        }
    }

    #[test]
    fn renames_move_molds_onto_exactly_the_names_their_preimage_accepts() {
        let profile = sample_package().profile.unwrap();
        // Swap two types, and rename a state of one of them.
        let renames = ProfileRenames {
            from_version: "0.9.0".to_string(),
            types: BTreeMap::from([
                ("note".to_string(), "task".to_string()),
                ("task".to_string(), "note".to_string()),
            ]),
            states: BTreeMap::from([(
                "task".to_string(),
                BTreeMap::from([("done".to_string(), "closed".to_string())]),
            )]),
        };
        assert_eq!(renames.rename("note", "done"), ("task", "closed"));
        assert_eq!(renames.rename("task", "done"), ("note", "done"));
        assert_eq!(renames.rename("other", "done"), ("other", "done"));
        let preimage = renames.preimage(&profile.types);
        let declared = |types: &[TypeDefinition], mold_type: &str, state: &str| {
            types.iter().any(|definition| {
                definition.name == mold_type
                    && definition
                        .states
                        .iter()
                        .any(|declared| declared.name == state)
            })
        };
        for mold_type in ["task", "note", "other"] {
            for state in ["open", "closed", "done"] {
                let (new_type, new_state) = renames.rename(mold_type, state);
                assert_eq!(
                    declared(&preimage, mold_type, state),
                    declared(&profile.types, new_type, new_state),
                    "{mold_type} {state}"
                );
            }
        }
        // The edge rule of `task` (now under the old name `note`) targets the
        // old name of its target type `note`, which is `task`.
        let note = preimage
            .iter()
            .find(|definition| definition.name == "note")
            .unwrap();
        assert_eq!(note.transition_mode, TransitionMode::Restricted);
        assert_eq!(note.edge_rules[0].target_type, "task");

        let pin = |name: &str, version: &str| ProfilePin {
            name: name.to_string(),
            version: version.to_string(),
            digest: default_profile_pin().digest,
        };
        let candidate = pin("sample", "1.0.0");
        assert!(renames.apply_to(&pin("sample", "0.9.0"), &candidate));
        assert!(!renames.apply_to(&pin("sample", "1.0.0"), &candidate));
        assert!(!renames.apply_to(&pin("other", "0.9.0"), &candidate));
    }

    #[test]
    fn audit_result_round_trips_with_derived_compliance() {
        let compliant = ProfileAuditResult::new(Vec::new());
        assert!(compliant.compliant());
        let encoded = serde_json::to_value(&compliant).unwrap();
        assert_eq!(encoded["audit_version"], PROFILE_AUDIT_VERSION);
        assert_eq!(encoded["compliant"], true);
        assert_eq!(
            serde_json::from_value::<ProfileAuditResult>(encoded).unwrap(),
            compliant
        );

        let noncompliant = ProfileAuditResult::new(vec![ProfileViolation {
            rule: "test.failure".to_string(),
            mold: Some("work-1".to_string()),
            message: "not compliant".to_string(),
        }]);
        assert!(!noncompliant.compliant());
        let encoded = serde_json::to_value(&noncompliant).unwrap();
        assert_eq!(encoded["compliant"], false);
        assert_eq!(
            serde_json::from_value::<ProfileAuditResult>(encoded).unwrap(),
            noncompliant
        );
    }

    #[test]
    fn audit_result_rejects_contradictory_wire_compliance() {
        for value in [
            serde_json::json!({
                "audit_version": 1,
                "compliant": true,
                "violations": [{"rule": "test.failure", "message": "failed"}]
            }),
            serde_json::json!({
                "audit_version": 1,
                "compliant": false,
                "violations": []
            }),
        ] {
            assert!(serde_json::from_value::<ProfileAuditResult>(value).is_err());
        }
    }

    #[test]
    fn audit_result_rejects_unsupported_wire_version() {
        let value = serde_json::json!({
            "audit_version": 2,
            "compliant": true,
            "violations": []
        });
        assert!(serde_json::from_value::<ProfileAuditResult>(value).is_err());
    }

    #[test]
    fn hook_scope_and_match_filters_are_validated() {
        let mut valid = sample_package();
        let profile = valid.profile.as_mut().unwrap();
        profile.hooks.pre_write[0].scope = Some(HookScope::Mold);
        profile.hooks.pre_write[0].filter = Some(HookFilter {
            ops: Some(vec!["state".to_string(), "create".to_string()]),
            types: Some(vec!["task".to_string()]),
            to_states: Some(vec!["closed".to_string()]),
        });
        assert!(valid.validate_profile().is_ok());

        type Mutator = fn(&mut PackageManifest);
        let invalid: [(&str, Mutator); 9] = [
            ("post-write scope", |pkg| {
                pkg.profile
                    .as_mut()
                    .unwrap()
                    .hooks
                    .post_write
                    .push(ProfileHook {
                        name: "after".to_string(),
                        command: vec!["molds-sample".to_string()],
                        timeout_seconds: None,
                        scope: Some(HookScope::Mold),
                        filter: None,
                    });
            }),
            ("empty filter", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter =
                    Some(HookFilter::default());
            }),
            ("empty ops", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter = Some(HookFilter {
                    ops: Some(vec![]),
                    ..HookFilter::default()
                });
            }),
            ("emit op refused", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter = Some(HookFilter {
                    ops: Some(vec!["emit".to_string()]),
                    ..HookFilter::default()
                });
            }),
            ("duplicate op", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter = Some(HookFilter {
                    ops: Some(vec!["state".to_string(), "state".to_string()]),
                    ..HookFilter::default()
                });
            }),
            ("undeclared type", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter = Some(HookFilter {
                    types: Some(vec!["unknown".to_string()]),
                    ..HookFilter::default()
                });
            }),
            ("undeclared state", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter = Some(HookFilter {
                    to_states: Some(vec!["nonexistent".to_string()]),
                    ..HookFilter::default()
                });
            }),
            ("state absent from filtered type", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter = Some(HookFilter {
                    types: Some(vec!["note".to_string()]),
                    to_states: Some(vec!["closed".to_string()]),
                    ..HookFilter::default()
                });
            }),
            ("duplicate state", |pkg| {
                pkg.profile.as_mut().unwrap().hooks.pre_write[0].filter = Some(HookFilter {
                    to_states: Some(vec!["open".to_string(), "open".to_string()]),
                    ..HookFilter::default()
                });
            }),
        ];
        for (label, mutate) in invalid {
            let mut candidate = sample_package();
            mutate(&mut candidate);
            assert!(
                candidate.validate_profile().is_err(),
                "expected rejection for {label}"
            );
        }
    }
}
