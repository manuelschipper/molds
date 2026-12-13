//! Bounded execution of a profile's project-wide compliance auditor.

use crate::error::{Result, StoreError};
use crate::profile_subprocess::{
    PROFILE_SUBPROCESS_STDERR_MAX_BYTES, ProfileSubprocessError, run_bounded_profile_subprocess,
};
use crate::redact::{redact_secrets, url_password_spellings};
use crate::subprocess_run_directory::RunDirectory;
use molds_contract::name;
use molds_contract::profiles::{
    ProfileAuditEnvelope, ProfileAuditResult, validate_output_limit, validate_timeout,
};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Run a profile's auditor over `envelope` within its timeout and output
/// limit, with read-only database access, and return its parsed verdict.
pub fn run_profile_audit(
    program: &Path,
    arguments: &[String],
    envelope: &ProfileAuditEnvelope,
    read_only_url: &str,
    actor: &str,
    profiles_dir: Option<&Path>,
) -> Result<ProfileAuditResult> {
    validate_timeout(envelope.timeout_seconds, "profile audit timeout")
        .map_err(StoreError::Invalid)?;
    validate_output_limit(envelope.output_limit_bytes, "profile audit output limit")
        .map_err(StoreError::Invalid)?;
    let input = serde_json::to_vec(envelope)
        .map_err(|error| StoreError::Invalid(format!("could not encode audit input: {error}")))?;
    let mut run = RunDirectory::create("molds-audit-").map_err(io_error)?;
    let stdin = run.stdin(&input).map_err(io_error)?;
    let mut command = Command::new(program);
    // The auditor's child environment: remove what no child inherits, then
    // set the read-only URL and the hook marker.
    for variable in name::CHILD_ENVIRONMENT_REMOVED {
        command.env_remove(variable);
    }
    command
        .args(arguments)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env(name::MOLDS_BIN, std::env::current_exe().map_err(io_error)?)
        .env(name::MOLDS_DATABASE_URL, read_only_url)
        .env(name::MOLDS_INTERNAL_HOOK, "1")
        .env(name::MOLDS_IN_HOOK, "1")
        .env(name::MOLDS_PROJECT, &envelope.project)
        .env(
            name::MOLDS_INSTALLATION_ID,
            envelope.installation_id.as_str(),
        )
        .env(name::MOLDS_ACTOR, actor)
        .env("HOME", run.home())
        .env("XDG_CONFIG_HOME", run.home().join("config"));
    if let Some(profiles_dir) = profiles_dir {
        command.env(name::MOLDS_PROFILES_DIR, profiles_dir);
    } else {
        command.env_remove(name::MOLDS_PROFILES_DIR);
    }

    let execution = run_bounded_profile_subprocess(
        command,
        Duration::from_secs(envelope.timeout_seconds),
        Some(envelope.output_limit_bytes),
        Some(PROFILE_SUBPROCESS_STDERR_MAX_BYTES),
        run,
    )
    .map_err(profile_subprocess_error)?;
    let output = execution.stdout.expect("captured profile audit stdout");
    let stderr = execution.stderr.expect("captured profile audit stderr");

    if execution.timed_out {
        return Err(StoreError::Environment(format!(
            "profile audit exceeded {} seconds",
            envelope.timeout_seconds
        )));
    }
    if output.overflowed {
        return Err(StoreError::Environment(format!(
            "profile audit output exceeded {} bytes",
            envelope.output_limit_bytes
        )));
    }
    if stderr.overflowed {
        return Err(StoreError::Environment(format!(
            "profile audit stderr exceeded {PROFILE_SUBPROCESS_STDERR_MAX_BYTES} bytes"
        )));
    }
    let stderr_text = String::from_utf8(stderr.bytes).map_err(|error| {
        StoreError::Environment(format!("profile audit stderr is not UTF-8: {error}"))
    })?;
    if !execution.status.success() {
        let detail = if stderr_text.is_empty() {
            "auditor exited non-zero".to_string()
        } else {
            redact_secrets(&stderr_text, &url_password_spellings(read_only_url))
        };
        return Err(StoreError::Environment(format!(
            "profile audit failed: {detail}"
        )));
    }
    let output = String::from_utf8(output.bytes).map_err(|error| {
        StoreError::Environment(format!("profile audit output is not UTF-8: {error}"))
    })?;
    let result = serde_json::from_str::<ProfileAuditResult>(&output).map_err(|error| {
        StoreError::Environment(format!("profile audit returned invalid JSON: {error}"))
    })?;
    let secrets = url_password_spellings(read_only_url);
    let violations = result
        .violations()
        .iter()
        .map(|violation| molds_contract::profiles::ProfileViolation {
            rule: redact_secrets(&violation.rule, &secrets),
            mold: violation
                .mold
                .as_deref()
                .map(|mold| redact_secrets(mold, &secrets)),
            message: redact_secrets(&violation.message, &secrets),
        })
        .collect();
    Ok(ProfileAuditResult::new(violations))
}

fn profile_subprocess_error(error: ProfileSubprocessError) -> StoreError {
    match error {
        ProfileSubprocessError::TimeoutTooLarge => {
            StoreError::Invalid("profile audit timeout is too large".to_string())
        }
        ProfileSubprocessError::Spawn(error) => {
            StoreError::Environment(format!("could not start profile auditor: {error}"))
        }
        ProfileSubprocessError::Control(error) | ProfileSubprocessError::Read { error, .. } => {
            io_error(error)
        }
        ProfileSubprocessError::ReaderPanicked { .. } => {
            StoreError::Environment("profile audit output reader panicked".to_string())
        }
    }
}

fn io_error(error: std::io::Error) -> StoreError {
    StoreError::Environment(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use molds_contract::installation_id::InstallationId;
    use molds_contract::profiles::{PROFILE_AUDIT_VERSION, ProfilePin};
    use molds_contract::sha256::Sha256Digest;

    fn envelope(timeout_seconds: u64, output_limit_bytes: u64) -> ProfileAuditEnvelope {
        ProfileAuditEnvelope {
            audit_version: PROFILE_AUDIT_VERSION,
            project: "test".to_string(),
            installation_id: InstallationId::parse("019c017705e77cc29ab9bd39aad01cb4").unwrap(),
            candidate: ProfilePin {
                name: "test".to_string(),
                version: "1".to_string(),
                digest: Sha256Digest::parse(&format!("sha256:{}", "a".repeat(64))).unwrap(),
            },
            config: serde_json::json!({}),
            types: Vec::new(),
            renames: None,
            timeout_seconds,
            output_limit_bytes,
        }
    }

    #[test]
    fn excessive_timeout_is_an_error_not_a_panic() {
        let error = run_profile_audit(
            Path::new("/bin/true"),
            &[],
            &envelope(u64::MAX, 1024),
            "postgres://unused",
            "test",
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("must not exceed"));
    }

    #[test]
    fn output_flood_is_stopped_at_the_live_limit() {
        let error = run_profile_audit(
            Path::new("/bin/sh"),
            &[
                "-c".to_string(),
                "while :; do printf xxxxxxxxxxxxxxxx; done".to_string(),
            ],
            &envelope(5, 1024),
            "postgres://unused",
            "test",
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("output exceeded 1024 bytes"));
    }

    #[test]
    fn violation_messages_redact_read_only_password() {
        let secret = "audit_s3cr3t_pw";
        let read_only_url = format!("postgres://ro:{secret}@127.0.0.1:5432/molds");
        let payload = serde_json::json!({
            "audit_version": PROFILE_AUDIT_VERSION,
            "compliant": false,
            "violations": [{
                "rule": format!("rule-{secret}"),
                "mold": format!("work-1-{secret}"),
                "message": format!("query failed for {read_only_url} ({secret})")
            }]
        })
        .to_string();
        let result = run_profile_audit(
            Path::new("/bin/sh"),
            &[
                "-c".to_string(),
                format!("printf '%s' '{}'", payload.replace('\'', "'\\''")),
            ],
            &envelope(5, 8192),
            &read_only_url,
            "test",
            None,
        )
        .unwrap();
        assert!(!result.compliant());
        let violation = &result.violations()[0];
        assert!(!violation.rule.contains(secret), "{}", violation.rule);
        assert!(
            !violation.mold.as_deref().unwrap().contains(secret),
            "{:?}",
            violation.mold
        );
        assert!(!violation.message.contains(secret), "{}", violation.message);
    }
}
