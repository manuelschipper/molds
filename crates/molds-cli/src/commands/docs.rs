use crate::app::{Execution, ensure_trailing_lf, render_result};
use crate::args::DocsArgs;
use crate::builtin_docs::{
    ResolvedTopic, builtin_topic, builtin_topic_names, entry_topic_summaries, render_topic_index,
};
use crate::cli_error::CliError;
use crate::commands::profile;
use crate::config::ConfigPaths;
use molds_contract::exit::Exit;
use molds_contract::results::TopicResult;

pub fn run(
    args: &DocsArgs,
    paths: &ConfigPaths,
    explicit_project: Option<&str>,
    json: bool,
) -> Result<Execution, CliError> {
    let stdout = match &args.topic {
        Some(name) => {
            let name = name.as_str();
            let mut topic = if builtin_topic_names().contains(&name) {
                builtin_topic(name)?
            } else if let Some(contents) =
                profile::active_profile_doc(paths, explicit_project, name)?
            {
                ResolvedTopic {
                    name: name.to_string(),
                    contents,
                }
            } else {
                builtin_topic(name)?
            };
            if topic.name == "extending" {
                topic
                    .contents
                    .push_str(&crate::extension_recipe::extension_grant_recipe_markdown());
            }
            render_result(
                json,
                &TopicResult {
                    name: topic.name,
                    contents: topic.contents.clone(),
                },
                topic.contents,
            )?
        }
        None => {
            let builtin_topics = entry_topic_summaries();
            let builtin_names = builtin_topic_names();
            // A profile topic cannot shadow a built-in of the same name.
            let active_profile_topics: Vec<_> =
                profile::active_profile_doc_topics(paths, explicit_project)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|topic| !builtin_names.contains(&topic.name.as_str()))
                    .collect();
            let human =
                ensure_trailing_lf(render_topic_index(&builtin_topics, &active_profile_topics));
            let topics = [builtin_topics, active_profile_topics].concat();
            render_result(json, &topics, human)?
        }
    };
    Ok(Execution {
        stdout,
        stderr: String::new(),
        exit_code: Exit::Ok.code(),
    })
}
