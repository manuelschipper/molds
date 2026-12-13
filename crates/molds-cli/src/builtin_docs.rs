//! Built-in documentation topics embedded in the binary. Built-ins are
//! unshadowable; active profile topics are resolved by
//! `commands/profile/active_profile_docs.rs`.

use molds_contract::docs_topic::DocsTopicName;
use molds_contract::results::TopicSummaryResult;
use thiserror::Error;

/// One built-in topic: `molds docs <name>` prints `contents`.
struct BuiltinTopic {
    name: &'static str,
    summary: &'static str,
    contents: &'static str,
    /// Byte ceiling (byte budget) for the rendered topic, so agent-facing
    /// teaching cannot quietly grow into a manual. A unit test below makes
    /// these release bounds; nothing else reads the field.
    #[cfg_attr(not(test), allow(dead_code))]
    max_bytes: usize,
}

// Where a topic's file lives: guides also published on GitHub are in the
// repository's `docs/` (`../../../docs/<topic>.md`); focused runbooks that
// ship only inside the CLI are in `crates/molds-cli/src/docs/<topic>.md`.
const BUILTINS: &[BuiltinTopic] = &[
    BuiltinTopic {
        name: "agent",
        summary: "Copy-ready molds CLI primer for agent instruction files.",
        contents: include_str!("../../../docs/agent.md"),
        max_bytes: 12_032,
    },
    BuiltinTopic {
        name: "architecture",
        summary: "Components, write path, and trust boundaries.",
        contents: include_str!("../../../docs/architecture.md"),
        max_bytes: 9_216,
    },
    BuiltinTopic {
        name: "cli",
        summary: "Commands, project selection, safe writes, JSON, queries, and events.",
        contents: include_str!("../../../docs/cli.md"),
        max_bytes: 24_320,
    },
    BuiltinTopic {
        name: "concepts",
        summary: "Projects, molds, types, revisions, leases, events, hooks, and extensions.",
        contents: include_str!("../../../docs/concepts.md"),
        max_bytes: 7_680,
    },
    BuiltinTopic {
        name: "credentials",
        summary: "The single runtime credential, rotation, recovery, and trust checks.",
        contents: include_str!("docs/credentials.md"),
        max_bytes: 5_120,
    },
    BuiltinTopic {
        name: "design-decisions",
        summary: "Why molds keeps its current core, database, and extension boundaries.",
        contents: include_str!("../../../docs/design-decisions.md"),
        max_bytes: 8_704,
    },
    BuiltinTopic {
        name: "errors",
        summary: "Stable exit codes, error slugs, and recovery actions.",
        contents: include_str!("docs/errors.md"),
        max_bytes: 4_352,
    },
    // `molds docs extending` prints this file plus a generated suffix: the
    // extension grant recipe rendered by `extension_recipe.rs`.
    BuiltinTopic {
        name: "extending",
        summary: "End-to-end recipe for commands, hooks, watchers, and packages.",
        contents: include_str!("docs/extending.md"),
        max_bytes: 19_968,
    },
    BuiltinTopic {
        name: "extensions",
        summary: "Public extension surfaces, lifecycle, security, and packaging.",
        contents: include_str!("../../../docs/extensions.md"),
        max_bytes: 7_680,
    },
    // The round-trippable document grammar is a committed public contract
    // artifact; embed the single source of truth so `docs grammar` can never
    // drift from what `apply` actually parses.
    BuiltinTopic {
        name: "grammar",
        summary: "Exact round-trippable document format used by show and apply.",
        contents: include_str!("../../../docs/grammar.md"),
        max_bytes: 8_704,
    },
    BuiltinTopic {
        name: "journey",
        summary: "One mold across agents, review, conflict, retry, and resumption.",
        contents: include_str!("../../../docs/journey.md"),
        max_bytes: 6_144,
    },
    BuiltinTopic {
        name: "philosophy",
        summary: "Durability and extension principles behind the product.",
        contents: include_str!("docs/philosophy.md"),
        max_bytes: 1_024,
    },
    BuiltinTopic {
        name: "redaction",
        summary: "Exceptional permanent-history redaction procedure.",
        contents: include_str!("docs/redaction.md"),
        max_bytes: 16_896,
    },
    BuiltinTopic {
        name: "restore",
        summary: "Restore sequencing, stream resets, and post-restore checks.",
        contents: include_str!("docs/restore.md"),
        max_bytes: 6_656,
    },
    BuiltinTopic {
        name: "setup",
        summary: "PostgreSQL requirements, trust boundaries, and setup choices.",
        contents: include_str!("docs/setup.md"),
        max_bytes: 4_096,
    },
    BuiltinTopic {
        name: "start",
        summary: "Shortest path from installation to the first durable mold.",
        contents: include_str!("docs/start.md"),
        max_bytes: 2_048,
    },
    BuiltinTopic {
        name: "operations",
        summary: "Credentials, storage, backups, health, and uninstall.",
        contents: include_str!("../../../docs/operations.md"),
        max_bytes: 13_056,
    },
    BuiltinTopic {
        name: "storage",
        summary: "Permanent history, capacity monitoring, and retention.",
        contents: include_str!("docs/storage.md"),
        max_bytes: 2_048,
    },
    BuiltinTopic {
        name: "status",
        summary: "Read-only aggregate health, resolved selection, and recovery actions.",
        contents: include_str!("docs/status.md"),
        max_bytes: 3_584,
    },
    BuiltinTopic {
        name: "troubleshooting",
        summary: "Recovery for configuration, concurrency, hooks, and cursors.",
        contents: include_str!("../../../docs/troubleshooting.md"),
        max_bytes: 6_656,
    },
    BuiltinTopic {
        name: "tutorial",
        summary: "Installation, initialization, editing, and JSON automation.",
        contents: include_str!("../../../docs/tutorial.md"),
        max_bytes: 6_144,
    },
    BuiltinTopic {
        name: "uninstall",
        summary: "Remove molds components and enumerate durable residue.",
        contents: include_str!("docs/uninstall.md"),
        max_bytes: 3_072,
    },
    BuiltinTopic {
        name: "watchers",
        summary: "Consume events with cursors, resets, and idempotent projections.",
        contents: include_str!("docs/watchers.md"),
        max_bytes: 2_048,
    },
];
const ENTRY_TOPICS: &[&str] = &[
    "start",
    "tutorial",
    "journey",
    "agent",
    "concepts",
    "cli",
    "extending",
    "extensions",
    "operations",
    "troubleshooting",
    "architecture",
    "design-decisions",
];

#[derive(Debug, Error)]
pub enum DocsError {
    #[error("documentation topic not found: {0}; run `molds docs`")]
    NotFound(String),
    #[error("invalid documentation topic name: {0}")]
    InvalidName(String),
}

/// A topic ready to print: a built-in, or an active profile topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTopic {
    pub name: String,
    pub contents: String,
}

/// The name of every built-in topic, entry topics and specialist runbooks alike.
pub fn builtin_topic_names() -> Vec<&'static str> {
    BUILTINS.iter().map(|builtin| builtin.name).collect()
}

fn find_builtin(name: &str) -> Option<&'static BuiltinTopic> {
    BUILTINS.iter().find(|builtin| builtin.name == name)
}

/// The built-in topic `name`, without any generated suffix.
pub fn builtin_topic(name: &str) -> Result<ResolvedTopic, DocsError> {
    DocsTopicName::parse(name).map_err(|_| DocsError::InvalidName(name.to_string()))?;
    if let Some(builtin) = find_builtin(name) {
        return Ok(ResolvedTopic {
            name: name.to_string(),
            contents: builtin.contents.to_string(),
        });
    }
    Err(DocsError::NotFound(name.to_string()))
}

/// The entry topics: the built-ins that bare `molds docs` lists. Every other
/// built-in is a specialist topic linked from one of them.
pub fn entry_topic_summaries() -> Vec<TopicSummaryResult> {
    ENTRY_TOPICS
        .iter()
        .map(|entry| {
            let builtin = find_builtin(entry).expect("entry topics must name built-ins");
            TopicSummaryResult {
                name: builtin.name.to_string(),
                summary: builtin.summary.to_string(),
            }
        })
        .collect()
}

/// The human index printed by bare `molds docs`.
pub fn render_topic_index(
    builtin_topics: &[TopicSummaryResult],
    active_profile_topics: &[TopicSummaryResult],
) -> String {
    let mut output = String::new();
    for (heading, group) in [
        ("Built-in topics:", builtin_topics),
        ("Active profile topics:", active_profile_topics),
    ] {
        if group.is_empty() {
            continue;
        }
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(heading);
        output.push('\n');
        let width = group
            .iter()
            .map(|topic| topic.name.len())
            .max()
            .unwrap_or(0);
        for topic in group {
            output.push_str(&format!(
                "  {:width$}  {}\n",
                topic.name,
                topic.summary,
                width = width
            ));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_topics_stay_within_byte_budgets() {
        for BuiltinTopic {
            name,
            summary,
            contents,
            max_bytes,
        } in BUILTINS
        {
            assert!(!summary.is_empty(), "docs topic {name:?} has no summary");
            let rendered_len = contents.len()
                + if *name == "extending" {
                    crate::extension_recipe::extension_grant_recipe_markdown().len()
                } else {
                    0
                };
            assert!(
                rendered_len <= *max_bytes,
                "docs topic {name:?} is {rendered_len} bytes; budget is {max_bytes}",
            );
            assert!(
                !contents.lines().any(|line| {
                    let trimmed = line.trim();
                    trimmed.starts_with('|') && trimmed.contains("---")
                }),
                "docs topic {name:?} uses a markdown table; use a wrapped list",
            );
        }
    }

    #[test]
    fn errors_topic_lists_every_contract_exit() {
        let errors = find_builtin("errors").unwrap().contents;
        for exit in molds_contract::schema::contract_schema().exit_codes {
            let row = format!("`{}` `{}`:", exit.code, exit.slug);
            assert!(errors.contains(&row), "missing error row {row:?}");
        }
    }

    #[test]
    fn entry_topics_link_every_specialist_builtin() {
        let entry_contents = ENTRY_TOPICS
            .iter()
            .map(|entry| find_builtin(entry).unwrap().contents)
            .collect::<Vec<_>>()
            .join("\n");
        for BuiltinTopic { name, .. } in BUILTINS {
            if !ENTRY_TOPICS.contains(name) {
                assert!(
                    entry_contents.contains(&format!("molds docs {name}")),
                    "specialist topic {name:?} is not linked from an entry topic"
                );
            }
        }
    }

    #[test]
    fn rendered_index_groups_profile_topics() {
        let rendered = render_topic_index(
            &[TopicSummaryResult {
                name: "start".to_string(),
                summary: "Start here.".to_string(),
            }],
            &[TopicSummaryResult {
                name: "workflow".to_string(),
                summary: "Profile topic.".to_string(),
            }],
        );
        assert!(rendered.starts_with("Built-in topics:\n  start"));
        assert!(rendered.contains("\nActive profile topics:\n  workflow"));
        assert!(!rendered.contains('\t'));
    }

    #[test]
    fn agent_topic_commands_match_the_cli() {
        let agent = builtin("agent");
        // Agents paste this topic under their own heading and branch on
        // these slugs, so both must survive an edit.
        assert!(agent.starts_with("## molds CLI\n"));
        for slug in ["cas_conflict", "key_mismatch", "lease_stale"] {
            assert!(agent.contains(slug), "missing {slug}");
        }

        // Every command the topic shows must parse once its placeholders
        // hold values, so the topic cannot teach a form the CLI refuses.
        let commands = shell_commands("agent", agent);
        assert!(!commands.is_empty());
        for command in commands {
            let command = command
                .iter()
                .map(|word| match word.as_str() {
                    "NAME" => "work",
                    "ID" | "FROM" | "TO" => "work-1",
                    "STATE" => "open",
                    "N" | "REVISION" | "SECONDS" => "1",
                    "SECTION" => "Notes",
                    "CURSOR" => "epoch:work:1",
                    "TITLE" => "Title",
                    "KEY" => "key-1",
                    "KEY=JSON" => "count=1",
                    "PATH" => "path",
                    "TYPE" => "blocks",
                    "PURPOSE" => "build",
                    "TOKEN" => "token",
                    "NAME@VERSION" => "sample@1",
                    "COMMAND" => "list",
                    word => word,
                })
                .collect::<Vec<_>>();
            assert_parses("agent", &command);
        }
    }

    #[test]
    fn start_commands_match_the_cli() {
        let commands = shell_commands("start", builtin("start"));
        assert!(
            commands
                .iter()
                .any(|command| command.get(1).map(String::as_str) == Some("create")),
            "start topic must exercise molds create"
        );
        for command in commands {
            let command = substitute_shell_variables(&command);
            assert_parses("start", &command);
        }
    }

    #[test]
    fn tutorial_commands_match_the_cli() {
        let commands = shell_commands("tutorial", builtin("tutorial"));
        assert!(
            commands
                .iter()
                .any(|command| command.get(1).map(String::as_str) == Some("apply")),
            "tutorial topic must exercise bash blocks too"
        );
        for command in commands {
            let command = substitute_shell_variables(&command);
            assert_parses("tutorial", &command);
        }
    }

    fn substitute_shell_variables(command: &[String]) -> Vec<&str> {
        command
            .iter()
            .map(|word| match word.as_str() {
                "$id" => "work-1",
                "$id.md" => "work-1.md",
                word => word,
            })
            .collect()
    }

    #[test]
    fn extensions_topic_lists_every_core_event_type() {
        let extensions = builtin("extensions");
        for event_type in molds_contract::events::CORE_EVENT_TYPES {
            let row = format!("- `{event_type}`:");
            assert!(extensions.contains(&row), "missing event row {row:?}");
        }
    }

    fn builtin(topic: &str) -> &'static str {
        find_builtin(topic).unwrap().contents
    }

    enum ShellToken {
        Word(String),
        Operator(&'static str),
        ProcessSubstitution(String),
    }

    /// The argument words of every molds command in a topic's `sh` and `bash`
    /// blocks, as a shell would pass them. Other programs are skipped,
    /// including those piped into or out of molds.
    ///
    /// Only the shell the topics use is understood: quotes, `$var` inside
    /// double quotes, `\` line continuation, `<` and `>` redirection, `<<`
    /// here-documents, `<(...)` process substitution, `|` pipelines, `&&`
    /// lists, and `NAME=value` in front of a command. Anything else panics,
    /// so a command can never go unchecked because its line was misread.
    fn shell_commands(topic: &str, contents: &str) -> Vec<Vec<String>> {
        let mut commands = Vec::new();
        let mut lines = contents.lines();
        while let Some(fence) = lines.next() {
            if fence != "```sh" && fence != "```bash" {
                continue;
            }
            let mut block = lines.by_ref().take_while(|line| !line.starts_with("```"));
            while let Some(line) = block.next() {
                let mut line = line.to_string();
                while let Some(joined) = line.strip_suffix('\\') {
                    let next = block.next().unwrap_or_else(|| {
                        panic!("{topic} topic continues a line past its block: {line}")
                    });
                    line = format!("{joined}{next}");
                }
                let tokens = shell_tokens(topic, &line);
                if tokens.is_empty() {
                    continue;
                }
                let here_document_end =
                    collect_molds_commands(topic, &line, &tokens, &mut commands);
                if let Some(end) = here_document_end {
                    assert!(
                        block.by_ref().any(|line| line == end),
                        "{topic} topic does not close here-document {end:?} in its block"
                    );
                }
            }
        }
        commands
    }

    /// Collects every `molds` invocation in `tokens` (including inside `<(...)`)
    /// and returns any here-document delimiter opened on `line`.
    fn collect_molds_commands(
        topic: &str,
        line: &str,
        tokens: &[ShellToken],
        commands: &mut Vec<Vec<String>>,
    ) -> Option<String> {
        let mut here_document_end = None;
        let mut list = tokens
            .split(|token| matches!(token, ShellToken::Operator("&&")))
            .peekable();
        while let Some(clause) = list.next() {
            if clause.is_empty() {
                // A trailing `&&` continues onto the next line of the block.
                if list.peek().is_none() {
                    break;
                }
                panic!("{topic} topic has an empty `&&` clause: {line}");
            }
            for stage in clause.split(|token| matches!(token, ShellToken::Operator("|"))) {
                let mut words = Vec::new();
                let mut stage = stage.iter();
                while let Some(token) = stage.next() {
                    match token {
                        ShellToken::Word(word) => words.push(word.clone()),
                        ShellToken::ProcessSubstitution(inner) => {
                            let inner_tokens = shell_tokens(topic, inner);
                            assert!(
                                collect_molds_commands(topic, inner, &inner_tokens, commands)
                                    .is_none(),
                                "{topic} topic opens a here-document inside `<(...)`: {line}"
                            );
                        }
                        // A redirection belongs to the shell, not to molds.
                        ShellToken::Operator(operator) => match stage.next() {
                            Some(ShellToken::Word(target)) => {
                                if *operator == "<<" {
                                    here_document_end = Some(target.clone());
                                }
                            }
                            Some(ShellToken::ProcessSubstitution(inner)) if *operator == "<" => {
                                let inner_tokens = shell_tokens(topic, inner);
                                assert!(
                                    collect_molds_commands(topic, inner, &inner_tokens, commands)
                                        .is_none(),
                                    "{topic} topic opens a here-document inside `<(...)`: {line}"
                                );
                            }
                            _ => panic!("{topic} topic has `{operator}` without a target: {line}"),
                        },
                    }
                }
                let Some(program) = words.iter().position(|word| !is_assignment(word)) else {
                    panic!("{topic} topic has a pipeline stage without a command: {line}")
                };
                assert!(
                    !words[program].contains('='),
                    "{topic} topic has an invalid environment assignment: {line}"
                );
                if words[program] == "molds" {
                    commands.push(words.split_off(program));
                }
            }
        }
        here_document_end
    }

    /// Splits a command line into words, with their quotes removed, and the
    /// unquoted operators between them.
    fn shell_tokens(topic: &str, line: &str) -> Vec<ShellToken> {
        let unsupported = |character: char| -> ! {
            panic!("{topic} topic uses unsupported shell syntax {character:?}: {line}")
        };
        let mut tokens = Vec::new();
        let mut word: Option<String> = None;
        let mut quote = None;
        let mut characters = line.chars().peekable();
        while let Some(character) = characters.next() {
            match (quote, character) {
                (Some(open), _) if open == character => quote = None,
                // Double quotes keep `\`, `$`, and a backtick special; allow
                // simple `$name` expansion such as `"$id"`.
                (Some('"'), '$')
                    if characters
                        .peek()
                        .is_some_and(|next| next.is_ascii_alphabetic() || *next == '_') =>
                {
                    word.get_or_insert_default().push(character);
                }
                (Some('"'), '\\' | '$' | '`') => unsupported(character),
                (Some(_), _) => word.get_or_insert_default().push(character),
                (None, '"' | '\'') => {
                    quote = Some(character);
                    word.get_or_insert_default();
                }
                (None, _) if character.is_whitespace() => {
                    tokens.extend(word.take().map(ShellToken::Word));
                }
                (None, '|' | '>' | '<' | '&') => {
                    tokens.extend(word.take().map(ShellToken::Word));
                    match character {
                        '|' => tokens.push(ShellToken::Operator("|")),
                        '>' => tokens.push(ShellToken::Operator(">")),
                        '&' if characters.next_if_eq(&'&').is_some() => {
                            tokens.push(ShellToken::Operator("&&"));
                        }
                        '<' if characters.next_if_eq(&'<').is_some() => {
                            tokens.push(ShellToken::Operator("<<"));
                        }
                        '<' if characters.next_if_eq(&'(').is_some() => {
                            let mut inner = String::new();
                            let mut inner_quote = None;
                            let mut closed = false;
                            for next in characters.by_ref() {
                                match (inner_quote, next) {
                                    (Some(open), _) if open == next => {
                                        inner_quote = None;
                                        inner.push(next);
                                    }
                                    (None, '"' | '\'') => {
                                        inner_quote = Some(next);
                                        inner.push(next);
                                    }
                                    (None, ')') => {
                                        closed = true;
                                        break;
                                    }
                                    _ => inner.push(next),
                                }
                            }
                            assert!(closed, "{topic} topic leaves `<(...)` unclosed: {line}");
                            tokens.push(ShellToken::ProcessSubstitution(inner));
                        }
                        '<' => tokens.push(ShellToken::Operator("<")),
                        _ => unsupported(character),
                    }
                }
                (None, '\\' | ';' | '(' | ')' | '`' | '#') => unsupported(character),
                (None, _) => word.get_or_insert_default().push(character),
            }
        }
        assert!(quote.is_none(), "{topic} topic leaves a quote open: {line}");
        tokens.extend(word.map(ShellToken::Word));
        tokens
    }

    /// Whether a word is `NAME=value` with a valid shell variable name.
    fn is_assignment(word: &str) -> bool {
        word.split_once('=').is_some_and(|(name, _)| {
            name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_')
                && name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_')
        })
    }

    fn assert_parses(topic: &str, command: &[impl AsRef<str> + std::fmt::Debug]) {
        match crate::args::parse_from(command.iter().map(AsRef::as_ref)) {
            // These topics teach built-ins, and an unknown verb parses as an
            // extension command.
            Ok(cli) if matches!(cli.command, crate::args::Command::External(_)) => {
                panic!("{topic} topic command is not a built-in: {command:?}")
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
                ) => {}
            Err(error) => panic!("{topic} topic command does not parse: {command:?}: {error}"),
        }
    }

    #[test]
    fn builtins_are_the_only_core_topics() {
        assert!(builtin_topic("setup").is_ok());
        assert!(matches!(
            builtin_topic("workflow"),
            Err(DocsError::NotFound(_))
        ));
        assert!(matches!(
            builtin_topic("../setup"),
            Err(DocsError::InvalidName(_))
        ));
        assert!(
            entry_topic_summaries()
                .iter()
                .all(|topic| ENTRY_TOPICS.contains(&topic.name.as_str()))
        );
    }
}
