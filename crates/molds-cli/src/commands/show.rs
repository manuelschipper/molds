use crate::app::{ensure_trailing_lf, render_result};
use crate::args::ShowArgs;
use crate::cli_error::CliError;
use crate::config::RuntimeConfig;
use molds_contract::doc::render_document;
use molds_contract::results::ShowResult;
use molds_store::Store;
use molds_store::error::StoreError;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: &ShowArgs,
    json: bool,
) -> Result<String, CliError> {
    config.assert_mold_project(args.id.project(), explicit_project)?;
    let surface = config.read_surface();
    if args.revisions {
        let revisions = store.mold_revisions(&args.id, surface)?;
        let human = revisions
            .iter()
            .map(|revision| {
                format!(
                    "{}\t{}\t{}\t{}{}",
                    revision.revision,
                    revision.content_hash,
                    revision.actor,
                    revision.created_at,
                    if revision.deleted { "\tdeleted" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        return render_result(json, &revisions, ensure_trailing_lf(human));
    }
    if let Some(section) = &args.section {
        let content = match args.revision {
            Some(revision) => {
                store.mold_show_section_revision(&args.id, revision, section, surface)?
            }
            None => store.mold_show_section(&args.id, section, surface)?,
        };
        return render_result(json, &content, content.clone());
    }
    let (document, meta) = match args.revision {
        Some(revision) => store.mold_show_revision(&args.id, revision, surface)?,
        None => store.mold_show(&args.id, surface)?,
    };
    let rendered = render_document(&document, &meta).map_err(StoreError::from)?;
    render_result(json, &ShowResult { document, meta }, rendered)
}
