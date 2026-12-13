use crate::app::{Execution, render_result};
use crate::cli_error::CliError;
use crate::commands::profile::local_profile;
use crate::config::{
    Authority, ConfigError, ConfigPaths, RuntimeConfig, database_url_source,
    describe_database_url_source,
};
use crate::project_selection::select_project;
use crate::sealed_environment::molds_environment;
use molds_contract::exit::Exit;
use molds_contract::installation_id::InstallationId;
use molds_contract::project_name::ProjectName;
use molds_contract::results::{StatusCompatibility, StatusIssue, StatusResult};
use molds_contract::schema::PUBLIC_API_VERSION;
use molds_store::error::StoreError;
use postgres::error::SqlState;

pub(crate) fn run(
    paths: &ConfigPaths,
    explicit_project: Option<&str>,
    json: bool,
    session_config: Option<&RuntimeConfig>,
) -> Result<Execution, CliError> {
    let binding_file = paths
        .binding_file
        .as_ref()
        .map(|path| path.display().to_string());
    let environment = molds_environment();
    let partial_project = select_project(paths, &environment, explicit_project, false);
    let (project, project_source) = partial_project
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map_or((None, None), |(project, source)| {
            (Some(project.clone()), Some(*source))
        });
    let mut result = StatusResult {
        issues: Vec::new(),
        configuration_valid: false,
        database_url_source: database_url_source(paths, &environment),
        database_reachable: None,
        managed_roles_valid: None,
        installation_id: None,
        supported_public_api_version: PUBLIC_API_VERSION,
        supported_schema_digest: molds_store::schema::schema_digest(),
        compatibility: StatusCompatibility::Unknown,
        project,
        project_source,
        project_readable: None,
        profile: None,
        profile_local: None,
        binding_file,
        extensions_enumerable: false,
    };

    if paths.binding_project().is_err() {
        push_issue(&mut result, StatusIssue::BindingInvalid);
    }
    if matches!(&partial_project, Err(ConfigError::EmptyProject)) {
        push_issue(&mut result, StatusIssue::ProjectInvalid);
    }
    let loaded;
    let config = match session_config {
        Some(config) => config,
        None => match RuntimeConfig::load(paths.clone()) {
            Ok(config) => {
                loaded = config;
                &loaded
            }
            // The configuration is valid, but its local PostgreSQL would not
            // start; the reason is in that server's log.
            Err(ConfigError::LocalPostgres(_)) => {
                result.configuration_valid = true;
                result.database_reachable = Some(false);
                push_issue(&mut result, StatusIssue::DatabaseUnreachable);
                return execution(result, json);
            }
            Err(_) => {
                push_issue(&mut result, StatusIssue::ConfigurationInvalid);
                return execution(result, json);
            }
        },
    };
    // A session's retained configuration is the one in use, even if the
    // credential file has changed since it loaded.
    result.database_url_source = Some(config.database_url_source());
    result.configuration_valid = !result.issues.iter().any(|issue| {
        matches!(
            issue,
            StatusIssue::ConfigurationInvalid
                | StatusIssue::BindingInvalid
                | StatusIssue::ProjectInvalid
        )
    });
    match config.selected_project_with_source(explicit_project) {
        Ok(Some((project, source))) => {
            result.project = Some(project);
            result.project_source = Some(source);
        }
        Ok(None) => {}
        Err(ConfigError::BindingInvalid { .. }) => {
            push_issue(&mut result, StatusIssue::BindingInvalid)
        }
        Err(ConfigError::EmptyProject | ConfigError::InvalidProject) => {
            result.configuration_valid = false;
            push_issue(&mut result, StatusIssue::ProjectInvalid);
        }
        Err(_) => push_issue(&mut result, StatusIssue::ConfigurationInvalid),
    }
    let project_valid = result
        .project
        .as_deref()
        .is_none_or(|project| ProjectName::parse(project).is_ok());
    if !project_valid {
        result.configuration_valid = false;
        push_issue(&mut result, StatusIssue::ProjectInvalid);
    }
    if !config.database_urls_valid() {
        result.configuration_valid = false;
        push_issue(&mut result, StatusIssue::ConfigurationInvalid);
        return execution(result, json);
    }

    let discovery_authority = Authority::App;
    let mut client = match config.status_connection(discovery_authority) {
        Ok(client) => client,
        Err(error) => {
            let issue = config_failure(&error);
            if issue == StatusIssue::AuthorityMismatch {
                // The server answered and refused the app login.
                result.database_reachable = Some(true);
                result.managed_roles_valid = Some(false);
            }
            push_issue(&mut result, issue);
            return execution(result, json);
        }
    };
    result.database_reachable = Some(true);
    // Each role sees only its own sessions, so every authority is asked; the
    // other authorities' URLs derive from the installation identity.
    let mut write_lock_held = molds_store::write_lock_held(&mut client).unwrap_or(false);
    if let Ok((installation_id, _)) = molds_store::schema::connection_identity(&mut client)
        && config.derive_role_urls(installation_id.as_str()).is_ok()
    {
        for authority in [Authority::Ext, Authority::ReadOnly] {
            write_lock_held |= config
                .status_connection(authority)
                .ok()
                .and_then(|mut other| molds_store::write_lock_held(&mut other).ok())
                .unwrap_or(false);
        }
    }
    if write_lock_held {
        push_issue(&mut result, StatusIssue::WriteLockHeld);
    }
    let probe_project = project_valid.then(|| result.project.clone()).flatten();
    let mut probe = match molds_store::probe_status(&mut client, None) {
        Ok(probe) => probe,
        Err(error) => {
            let issue = store_failure(&error);
            if issue == StatusIssue::AuthorityMismatch {
                result.managed_roles_valid = Some(false);
            }
            push_issue(&mut result, issue);
            return execution(result, json);
        }
    };

    drop(client);
    result.compatibility = probe.compatibility;
    match probe.compatibility {
        StatusCompatibility::Missing => push_issue(&mut result, StatusIssue::SchemaMissing),
        StatusCompatibility::Incompatible => {
            push_issue(&mut result, StatusIssue::SchemaIncompatible)
        }
        StatusCompatibility::Compatible | StatusCompatibility::Unknown => {}
    }
    if let Some(installation_id) = probe.installation_id {
        if let Ok(installation_id) = InstallationId::parse(&installation_id) {
            if config.expected_session_principal(discovery_authority, installation_id.as_str())
                != probe.session_principal
            {
                push_issue(&mut result, StatusIssue::AuthorityMismatch);
            }
            if config.derive_role_urls(installation_id.as_str()).is_err() {
                result.configuration_valid = false;
                push_issue(&mut result, StatusIssue::ConfigurationInvalid);
            } else {
                let read_only_probe = config
                    .status_connection(Authority::ReadOnly)
                    .map_err(|error| config_failure(&error))
                    .and_then(|mut read_only| {
                        molds_store::probe_status(&mut read_only, probe_project.as_deref())
                            .map_err(|error| store_failure(&error))
                    });
                match read_only_probe {
                    Ok(read_only_probe) => {
                        if config.expected_session_principal(
                            Authority::ReadOnly,
                            installation_id.as_str(),
                        ) != read_only_probe.session_principal
                        {
                            push_issue(&mut result, StatusIssue::AuthorityMismatch);
                        }
                        probe = read_only_probe;
                    }
                    Err(issue) => push_issue(&mut result, issue),
                }
                // An authority is valid when it reaches this installation as
                // its managed role with that role's exact grants.
                let valid = |authority, actual: molds_store::ManagedRoleStatusProbe| {
                    actual.installation_id == installation_id.as_str()
                        && config.expected_session_principal(authority, installation_id.as_str())
                            == actual.session_principal
                        && actual.grants_valid
                };
                // One-shot status keeps its parallel connection deadlines;
                // sessions reuse their role slots sequentially.
                let probed: Vec<_> = if session_config.is_some() {
                    config
                        .authority_probes()
                        .map(|(authority, probe)| {
                            let probed = config
                                .status_connection(authority)
                                .map_err(|error| config_failure(&error))
                                .and_then(|mut client| {
                                    molds_store::probe_connected_managed_role(&mut client, probe)
                                        .map_err(|error| store_failure(&error))
                                });
                            (authority, probed)
                        })
                        .collect()
                } else {
                    std::thread::scope(|scope| {
                        config
                            .authority_probes()
                            .map(|(authority, probe)| {
                                let url = config.connection_url(authority).to_owned();
                                let probing = scope.spawn(move || {
                                    molds_store::connect_status(&url)
                                        .map_err(|error| {
                                            config_failure(&ConfigError::Connect(error))
                                        })
                                        .and_then(|mut client| {
                                            molds_store::probe_connected_managed_role(
                                                &mut client,
                                                probe,
                                            )
                                            .map_err(|error| store_failure(&error))
                                        })
                                });
                                (authority, probing)
                            })
                            .collect::<Vec<_>>()
                            .into_iter()
                            .map(|(authority, probing)| {
                                let probed = probing
                                    .join()
                                    .map_err(|_| StatusIssue::AuthorityMismatch)
                                    .and_then(|probed| probed);
                                (authority, probed)
                            })
                            .collect()
                    })
                };
                let failures: Vec<StatusIssue> = probed
                    .into_iter()
                    .filter_map(|(authority, probed)| match probed {
                        Ok(actual) => {
                            (!valid(authority, actual)).then_some(StatusIssue::AuthorityMismatch)
                        }
                        Err(issue) => Some(issue),
                    })
                    .collect();
                // An authority that could not be reached or read was not
                // checked; only one that answered wrongly is invalid.
                result.managed_roles_valid = if failures.contains(&StatusIssue::AuthorityMismatch) {
                    Some(false)
                } else if failures.is_empty() {
                    Some(true)
                } else {
                    None
                };
                for issue in failures {
                    push_issue(&mut result, issue);
                }
            }
            result.installation_id = Some(installation_id);
        } else {
            result.compatibility = StatusCompatibility::Unknown;
            push_issue(&mut result, StatusIssue::DatabaseUnreadable);
        }
    } else if result.compatibility == StatusCompatibility::Compatible {
        result.compatibility = StatusCompatibility::Unknown;
        push_issue(&mut result, StatusIssue::DatabaseUnreadable);
    }
    result.project_readable = probe.project_exists;
    result.profile = probe.profile;
    if probe.project_exists == Some(false) {
        push_issue(&mut result, StatusIssue::ProjectMissing);
    }
    if probe.project_archived {
        push_issue(&mut result, StatusIssue::ProjectArchived);
    }
    if let Some(profile) = &result.profile {
        let (local, _) = local_profile(paths, &profile.pin);
        result.profile_local = Some(local);
        if !local.write_ready() {
            push_issue(&mut result, StatusIssue::ProfileUnavailable);
        }
    }

    execution(result, json)
}

/// What failing to establish one authority's connection says about the
/// installation. The server refusing the login or the privilege to connect
/// means the authority is wrong. Every other refusal, and no answer at all,
/// means this database cannot be reached now.
fn config_failure(error: &ConfigError) -> StatusIssue {
    match error {
        ConfigError::Connect(StoreError::Db(error)) if refused(error) => {
            StatusIssue::AuthorityMismatch
        }
        _ => StatusIssue::DatabaseUnreachable,
    }
}

/// What a statement failing on an established connection says about it.
fn store_failure(error: &StoreError) -> StatusIssue {
    let StoreError::Db(error) = error else {
        return StatusIssue::DatabaseUnreadable;
    };
    match error.code().map(SqlState::code) {
        _ if refused(error) => StatusIssue::AuthorityMismatch,
        // The connection was lost, or the server is shutting down.
        None => StatusIssue::DatabaseUnreachable,
        Some(code) if code.starts_with("08") || code.starts_with("57P") => {
            StatusIssue::DatabaseUnreachable
        }
        // Anything else is a statement the working connection could not
        // run, such as the probe's own lock and statement bounds or a schema
        // without the expected shape.
        Some(_) => StatusIssue::DatabaseUnreadable,
    }
}

/// Whether the server refused a login or a privilege.
fn refused(error: &postgres::Error) -> bool {
    error.code().is_some_and(|code| {
        code.code().starts_with("28") || *code == SqlState::INSUFFICIENT_PRIVILEGE
    })
}

fn push_issue(result: &mut StatusResult, issue: StatusIssue) {
    if issue == StatusIssue::DatabaseUnreachable {
        result.database_reachable = Some(false);
    }
    if !result.issues.contains(&issue) {
        result.issues.push(issue);
    }
}

fn execution(result: StatusResult, json: bool) -> Result<Execution, CliError> {
    let human = render(&result);
    Ok(Execution {
        stdout: render_result(json, &result, human)?,
        stderr: String::new(),
        exit_code: Exit::Ok.code(),
    })
}

fn render(result: &StatusResult) -> String {
    // With nothing selected (and no selection issue explaining why), there
    // is no project or profile to describe, which is not a failure.
    let none_selected = result.project.is_none()
        && !result.issues.iter().any(|issue| {
            matches!(
                issue,
                StatusIssue::BindingInvalid | StatusIssue::ProjectInvalid
            )
        });
    let project = if none_selected {
        "none selected".to_string()
    } else {
        format!(
            "{} ({}, readable: {})",
            result.project.as_ref().map_or_else(
                || "unavailable".to_string(),
                |project| format!("{project:?}"),
            ),
            option_name(result.project_source.as_ref()),
            result.project_readable.map_or("unknown", |readable| {
                if readable { "yes" } else { "no" }
            }),
        )
    };
    let profile = if none_selected {
        "none".to_string()
    } else {
        format!(
            "{} (local: {}, write ready: {})",
            result.profile.as_ref().map_or_else(
                || "unavailable".to_string(),
                |profile| {
                    format!(
                        "{}@{} {} config {}",
                        profile.pin.name,
                        profile.pin.version,
                        profile.pin.digest,
                        profile.config_hash
                    )
                },
            ),
            option_name(result.profile_local.as_ref()),
            result
                .profile_local
                .map_or("unknown", |local| if local.write_ready() {
                    "yes"
                } else {
                    "no"
                }),
        )
    };
    let mut output = format!(
        "health: {}\nconfiguration: {}\ndatabase URL: {}\ndatabase: {}\nmanaged roles: {}\nschema: {}\nsupported public API: v{}\nsupported schema: {}\ninstallation: {}\nproject: {project}\nprofile: {profile}\nbinding file: {}\nextensions: package-owned; no core registry\n",
        if result.issues.is_empty() {
            "healthy"
        } else {
            "unhealthy"
        },
        if result.configuration_valid {
            "valid"
        } else {
            "invalid"
        },
        result
            .database_url_source
            .map_or_else(|| "none".to_string(), describe_database_url_source),
        result
            .database_reachable
            .map_or("not checked", |reachable| {
                if reachable {
                    "reachable"
                } else {
                    "unreachable"
                }
            }),
        result
            .managed_roles_valid
            .map_or("not checked", |valid| if valid {
                "valid"
            } else {
                "invalid"
            }),
        wire_name(&result.compatibility),
        result.supported_public_api_version,
        result.supported_schema_digest,
        result
            .installation_id
            .as_ref()
            .map(InstallationId::as_str)
            .unwrap_or("unavailable"),
        result
            .binding_file
            .as_ref()
            .map_or_else(|| "none".to_string(), |path| format!("{path:?}"),),
    );
    if !result.issues.is_empty() {
        output.push_str("issues:\n");
        for issue in &result.issues {
            output.push_str(&format!(
                "- {}: {}\n",
                wire_name(issue),
                status_issue_recovery(*issue, result)
            ));
        }
    }
    output
}

fn wire_name(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .expect("status enums serialize")
        .as_str()
        .expect("status enums serialize as strings")
        .to_string()
}

fn option_name(value: Option<&impl serde::Serialize>) -> String {
    value.map_or_else(|| "unavailable".to_string(), wire_name)
}

/// Recovery text for one status issue. This is the source of truth: the
/// `status` topic (`src/docs/status.md`, "Issue recovery") repeats it for every
/// issue, which `status_topic_documents_every_issue` checks.
fn status_issue_recovery(issue: StatusIssue, result: &StatusResult) -> String {
    match issue {
        StatusIssue::ConfigurationInvalid => {
            "review `molds docs setup` and `molds docs credentials`".to_string()
        }
        StatusIssue::BindingInvalid => result.binding_file.as_ref().map_or_else(
            || "replace the nearest .molds-project with exactly <project> followed by LF".to_string(),
            |path| format!("replace {path:?} with exactly <project> followed by LF"),
        ),
        StatusIssue::DatabaseUnreachable => {
            "check PostgreSQL and TLS with `molds docs troubleshooting`".to_string()
        }
        StatusIssue::DatabaseUnreadable => {
            "verify schema and grants; see `molds docs troubleshooting`".to_string()
        }
        StatusIssue::SchemaMissing => {
            "run `molds init` to initialize, with MOLDS_ADMIN_URL unless the database is the local one".to_string()
        }
        StatusIssue::SchemaIncompatible => {
            "run `molds init` with administrator authority and the retained app URL (MOLDS_DATABASE_URL for operator-owned PostgreSQL; local init uses saved URLs) to upgrade a known older digest; an unknown digest requires recreating the database".to_string()
        }
        StatusIssue::AuthorityMismatch => {
            "run `molds init` with the app URL in use, adding MOLDS_ADMIN_URL unless the database is the local one; if the app URL itself is refused, add --reset-credentials and replace it".to_string()
        }
        StatusIssue::WriteLockHeld => {
            "a session has held a write lock for over 30 seconds and writers behind it fail with a retryable error; see `molds docs troubleshooting`".to_string()
        }
        StatusIssue::ProjectInvalid => "select a project matching [a-z][a-z0-9]{0,15}".to_string(),
        StatusIssue::ProjectMissing => {
            "choose a project from `molds projects list` or create one with `molds projects create <project>`".to_string()
        }
        StatusIssue::ProjectArchived => {
            "the selected project refuses writes; select another project from `molds projects list`, or run `molds projects unarchive <project>`".to_string()
        }
        StatusIssue::ProfileUnavailable => {
            "reinstall the exact active profile shown by `molds profile show`".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_health_and_recovery_are_derived_from_issues() {
        let mut result = status_result();
        assert!(render(&result).starts_with("health: healthy\n"));
        push_issue(&mut result, StatusIssue::DatabaseUnreachable);
        let rendered = render(&result);
        assert!(rendered.starts_with("health: unhealthy\n"));
        let recovery = rendered
            .lines()
            .find_map(|line| line.strip_prefix("- database_unreachable: "))
            .expect("database_unreachable recovery line");
        assert!(
            recovery.contains("molds docs troubleshooting"),
            "{recovery}"
        );
    }

    #[test]
    fn status_topic_documents_every_issue() {
        let topic = crate::builtin_docs::builtin_topic("status").unwrap();
        for issue in every_status_issue() {
            let entry = format!("- `{}`:", wire_name(&issue));
            assert!(
                topic.contents.contains(&entry),
                "the status topic has no recovery entry {entry}"
            );
        }
    }

    /// Every status issue, in declaration order. The match is exhaustive, so
    /// a new issue does not compile until it is chained in here.
    fn every_status_issue() -> Vec<StatusIssue> {
        use StatusIssue::*;
        let mut issues = vec![];
        let mut next = Some(ConfigurationInvalid);
        while let Some(issue) = next {
            issues.push(issue);
            next = match issue {
                ConfigurationInvalid => Some(BindingInvalid),
                BindingInvalid => Some(DatabaseUnreachable),
                DatabaseUnreachable => Some(DatabaseUnreadable),
                DatabaseUnreadable => Some(SchemaMissing),
                SchemaMissing => Some(SchemaIncompatible),
                SchemaIncompatible => Some(AuthorityMismatch),
                AuthorityMismatch => Some(WriteLockHeld),
                WriteLockHeld => Some(ProjectInvalid),
                ProjectInvalid => Some(ProjectMissing),
                ProjectMissing => Some(ProjectArchived),
                ProjectArchived => Some(ProfileUnavailable),
                ProfileUnavailable => None,
            };
        }
        issues
    }

    fn status_result() -> StatusResult {
        StatusResult {
            issues: vec![],
            configuration_valid: true,
            database_url_source: None,
            database_reachable: Some(true),
            managed_roles_valid: Some(true),
            installation_id: None,
            supported_public_api_version: 1,
            supported_schema_digest: molds_store::schema::schema_digest(),
            compatibility: StatusCompatibility::Compatible,
            project: None,
            project_source: None,
            project_readable: None,
            profile: None,
            profile_local: None,
            binding_file: None,
            extensions_enumerable: false,
        }
    }
}
