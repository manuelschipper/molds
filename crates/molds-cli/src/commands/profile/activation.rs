use crate::app::{connect_store, ensure_trailing_lf, render_result};
use crate::args::{ProfileActivateArgs, ProfileAuditArgs, ProfileConfigInput};
use crate::cli_error::CliError;
use crate::commands::input;
use crate::config::{Authority, ManagedRole, RuntimeConfig};
use crate::profile_package::{InstalledProfile, ProfilePackages, validate_profile_config};
use molds_contract::installation_id::InstallationId;
use molds_contract::name;
use molds_contract::profiles::{
    DEFAULT_HOOK_PHASE_BUDGET_SECONDS, DEFAULT_HOOK_TIMEOUT_SECONDS, PROFILE_AUDIT_VERSION,
    PROFILE_CONFIG_MAX_BYTES, ProfileAuditCommand, ProfileAuditEnvelope, ProfileAuditResult,
    ProfileHookBudgets, ProfileManifest, ProfilePin, default_profile_pin, hook_timeout_key,
};
use molds_contract::results::{ProfileActivateResult, ProfileAuditReport, ProfileHookSummary};
use molds_store::ReadSurface;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::path::PathBuf;

fn activation_packages(config: &RuntimeConfig) -> ProfilePackages {
    let root = std::env::var_os(name::MOLDS_HOST_PROFILES_DIR)
        .map(PathBuf::from)
        .unwrap_or_else(|| config.paths.profiles_dir.clone());
    ProfilePackages::new(root)
}

pub(super) fn audit(
    config: &RuntimeConfig,
    project: &str,
    args: ProfileAuditArgs,
    json: bool,
) -> Result<String, CliError> {
    let packages = activation_packages(config);
    let installed = packages.inspect(&args.selector)?;
    let profile = installed.profile();
    let profile_config = profile_config(profile, &installed.root, &args.config)?;
    let (mut store, installation_id) = connect_store(config, Authority::ReadOnly)?;
    if !store.project_exists(project)? {
        return Err(CliError::from(molds_store::error::StoreError::NotFound(
            format!("project {project:?}"),
        )));
    }
    let candidate = installed.receipt.pin();
    let mut audit = prepare_audit(
        project,
        installation_id,
        candidate.clone(),
        profile,
        profile_config,
        args.audit_timeout_seconds,
        args.audit_output_limit_bytes,
    )?;
    // The renames activation would apply first: only those from the active
    // version.
    let previous = store.project_profile(project, ReadSurface::ApiV1)?.pin;
    let renames = profile
        .renames
        .as_ref()
        .filter(|renames| renames.apply_to(&previous, &candidate));
    if let Some((_, envelope)) = &mut audit {
        envelope.renames = renames.cloned();
    }
    // Without an audit command, only the type, state, and edge checks below
    // apply. They judge each mold by its current names against the
    // candidate's vocabulary under the names the renames move from.
    let mut result = match &audit {
        Some((command, envelope)) => {
            config.assert_child_role(ManagedRole::ReadOnly, envelope.installation_id.as_str())?;
            run_auditor(config, &installed, command, envelope)?
        }
        None => ProfileAuditResult::new(Vec::new()),
    };
    let (declared, planned) = match renames {
        Some(renames) => (
            renames.preimage(&profile.types),
            store.profile_rename_plan(project, renames)?,
        ),
        None => (profile.types.clone(), Vec::new()),
    };
    result.extend_violations(store.profile_state_violations(project, &declared)?);
    result.extend_violations(store.profile_edge_violations(project, &declared)?);
    packages.inspect_pin(&candidate)?;
    let mut text = format!(
        "compliant: {}\nviolations: {}\n",
        result.compliant(),
        result.violations().len()
    );
    for rename in &planned {
        match &rename.state {
            Some(state) => text.push_str(&format!(
                "rename\tstate\t{}\t{state}\t{}\t{} molds\n",
                rename.mold_type, rename.to, rename.molds
            )),
            None => text.push_str(&format!(
                "rename\ttype\t{}\t{}\t{} molds\n",
                rename.mold_type, rename.to, rename.molds
            )),
        }
    }
    let report = ProfileAuditReport {
        audit: result,
        renames: planned,
    };
    render_result(json, &report, text)
}

pub(super) fn activate(
    config: &RuntimeConfig,
    project: &str,
    args: ProfileActivateArgs,
    json: bool,
) -> Result<String, CliError> {
    let (mut store, installation_id) = connect_store(config, Authority::App)?;
    config.assert_child_role(ManagedRole::ReadOnly, installation_id.as_str())?;
    let result = if args.selector == "default" {
        if args.config.stdin
            || args.config.file.is_some()
            || args.pre_write_budget_seconds.is_some()
            || args.post_write_budget_seconds.is_some()
            || !args.hook_timeout.is_empty()
            || args.audit_timeout_seconds.is_some()
            || args.audit_output_limit_bytes.is_some()
        {
            return Err(CliError::invalid(
                "default accepts no configuration, hook, or audit overrides",
            ));
        }
        store.profile_activate(
            project,
            default_profile_pin(),
            serde_json::json!({}),
            ProfileHookBudgets::default(),
            &[],
            None,
            args.idempotency.idempotency_key.as_ref(),
            std::time::Duration::ZERO,
            |_| Ok(None),
        )?
    } else {
        let packages = activation_packages(config);
        let installed = packages.inspect(&args.selector)?;
        let profile = installed.profile();
        let profile_config = profile_config(profile, &installed.root, &args.config)?;
        let budgets = effective_budgets(
            profile,
            args.pre_write_budget_seconds,
            args.post_write_budget_seconds,
            &args.hook_timeout,
        )?;
        let audit = prepare_audit(
            project,
            installation_id,
            installed.receipt.pin(),
            profile,
            profile_config.clone(),
            args.audit_timeout_seconds,
            args.audit_output_limit_bytes,
        )?;
        let audit_budget = audit
            .as_ref()
            .map_or(0, |(_, envelope)| envelope.timeout_seconds);
        let pin = installed.receipt.pin();
        store.profile_activate(
            project,
            pin.clone(),
            profile_config,
            budgets,
            &profile.types,
            profile.renames.as_ref(),
            args.idempotency.idempotency_key.as_ref(),
            std::time::Duration::from_secs(audit_budget),
            |renames| {
                let Some((command, mut envelope)) = audit else {
                    return Ok(None);
                };
                envelope.renames = renames.cloned();
                let result = run_auditor(config, &installed, command, &envelope)?;
                packages.inspect_pin(&pin).map_err(|error| {
                    molds_store::error::StoreError::Environment(format!(
                        "profile package changed during audit: {error}"
                    ))
                })?;
                Ok(Some(result))
            },
        )?
    };
    activation_output(result, json)
}

fn activation_output(result: ProfileActivateResult, json: bool) -> Result<String, CliError> {
    render_result(
        json,
        &result,
        ensure_trailing_lf(format!(
            "{}@{} {} for {}{}",
            result.active.name,
            result.active.version,
            if result.changed {
                "activated"
            } else {
                "unchanged"
            },
            result.project,
            if result.changed && !result.audited {
                " without an audit"
            } else {
                ""
            }
        )),
    )
}

fn profile_config(
    profile: &ProfileManifest,
    root: &Path,
    input: &ProfileConfigInput,
) -> Result<Value, CliError> {
    let config = if input.stdin || input.file.is_some() {
        let source = input::read_input_text(
            input.stdin,
            input.file.as_deref(),
            PROFILE_CONFIG_MAX_BYTES,
            "profile configuration",
        )?;
        let value = toml::from_str::<toml::Value>(&source)
            .map_err(|error| CliError::invalid(format!("invalid profile TOML: {error}")))?;
        serde_json::to_value(value)?
    } else {
        profile.default_config.clone()
    };
    if !config.is_object() {
        return Err(CliError::invalid(
            "profile configuration TOML must have a table at its root",
        ));
    }
    validate_profile_config(root, profile, &config)?;
    Ok(config)
}

fn effective_budgets(
    profile: &ProfileManifest,
    pre_override: Option<u64>,
    post_override: Option<u64>,
    hook_overrides: &[String],
) -> Result<ProfileHookBudgets, CliError> {
    let pre_write_budget_seconds = validated_timeout_seconds(
        pre_override
            .or(profile.hooks.pre_write_budget_seconds)
            .unwrap_or(DEFAULT_HOOK_PHASE_BUDGET_SECONDS),
        "pre-write budget",
    )?;
    let post_write_budget_seconds = validated_timeout_seconds(
        post_override
            .or(profile.hooks.post_write_budget_seconds)
            .unwrap_or(DEFAULT_HOOK_PHASE_BUDGET_SECONDS),
        "post-write budget",
    )?;
    let mut hook_timeouts = BTreeMap::new();
    let mut declared = BTreeSet::new();
    for (phase, hooks) in profile.hooks.by_phase() {
        for hook in hooks {
            let key = hook_timeout_key(phase, &hook.name);
            declared.insert(key.clone());
            hook_timeouts.insert(
                key,
                validated_timeout_seconds(
                    hook.timeout_seconds.unwrap_or(DEFAULT_HOOK_TIMEOUT_SECONDS),
                    "hook timeout",
                )?,
            );
        }
    }
    for value in hook_overrides {
        let (key, seconds) = value
            .split_once('=')
            .ok_or_else(|| CliError::invalid("--hook-timeout must use PHASE:NAME=SECS"))?;
        if !declared.contains(key) {
            return Err(CliError::invalid(format!(
                "--hook-timeout names undeclared hook {key:?}"
            )));
        }
        let seconds = seconds
            .parse::<u64>()
            .map_err(|_| CliError::invalid("--hook-timeout seconds must be a positive integer"))?;
        hook_timeouts.insert(
            key.to_string(),
            validated_timeout_seconds(seconds, "hook timeout")?,
        );
    }
    Ok(ProfileHookBudgets {
        pre_write_budget_seconds,
        post_write_budget_seconds,
        hook_timeouts,
    })
}

/// The profile's audit command and the envelope it reads, or `None` when the
/// profile declares no audit command.
fn prepare_audit<'a>(
    project: &str,
    installation_id: InstallationId,
    candidate: ProfilePin,
    profile: &'a ProfileManifest,
    config: Value,
    timeout_override: Option<u64>,
    output_override: Option<u64>,
) -> Result<Option<(&'a ProfileAuditCommand, ProfileAuditEnvelope)>, CliError> {
    let Some(audit) = &profile.audit else {
        if timeout_override.is_some() || output_override.is_some() {
            return Err(CliError::invalid(
                "the profile declares no audit command, so it accepts no audit overrides",
            ));
        }
        return Ok(None);
    };
    let envelope = ProfileAuditEnvelope {
        audit_version: PROFILE_AUDIT_VERSION,
        project: project.to_string(),
        installation_id,
        candidate,
        config,
        types: profile.types.clone(),
        renames: None,
        timeout_seconds: validated_timeout_seconds(
            timeout_override.unwrap_or(audit.timeout_seconds),
            "audit timeout",
        )?,
        output_limit_bytes: output_limit(
            output_override.unwrap_or(audit.output_limit_bytes),
            "audit output limit",
        )?,
    };
    Ok(Some((audit, envelope)))
}

fn run_auditor(
    config: &RuntimeConfig,
    installed: &InstalledProfile,
    audit: &ProfileAuditCommand,
    envelope: &ProfileAuditEnvelope,
) -> Result<ProfileAuditResult, molds_store::error::StoreError> {
    molds_store::run_profile_audit(
        &installed.root.join(&audit.command[0]),
        &audit.command[1..],
        envelope,
        config.child_role_url(ManagedRole::ReadOnly),
        &config.actor(),
        Some(&installed.profiles_dir),
    )
}

pub(super) fn hook_summaries(
    profile: &ProfileManifest,
    budgets: &ProfileHookBudgets,
) -> Vec<ProfileHookSummary> {
    let mut summaries = Vec::new();
    for (phase, hooks) in profile.hooks.by_phase() {
        for hook in hooks {
            summaries.push(ProfileHookSummary {
                phase,
                name: hook.name.clone(),
                timeout_seconds: budgets
                    .hook_timeouts
                    .get(&hook_timeout_key(phase, &hook.name))
                    .copied()
                    .unwrap_or(DEFAULT_HOOK_TIMEOUT_SECONDS),
            });
        }
    }
    summaries
}

fn validated_timeout_seconds(value: u64, label: &str) -> Result<u64, CliError> {
    molds_contract::profiles::validate_timeout(value, label).map_err(CliError::invalid)?;
    Ok(value)
}

fn output_limit(value: u64, label: &str) -> Result<u64, CliError> {
    molds_contract::profiles::validate_output_limit(value, label).map_err(CliError::invalid)?;
    Ok(value)
}
