use crate::app::{ensure_trailing_lf, render_result};
use crate::args::ListArgs;
use crate::cli_error::CliError;
use crate::config::RuntimeConfig;
use molds_contract::list_since_timestamp::ListSinceTimestamp;
use molds_contract::mold_id::MoldId;
use molds_contract::results::{ListMold, ListResult};
use molds_contract::state_name::StateName;
use molds_contract::type_name::TypeName;
use molds_store::Store;
use serde_json::value::RawValue;

pub struct ListOutput {
    pub stdout: String,
    pub notice: Option<String>,
}

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: &ListArgs,
    json: bool,
) -> Result<ListOutput, CliError> {
    // A continuation id names the project being listed; dispatch has checked
    // it against `--project`.
    let project = match &args.after {
        Some(after) => after.project().to_string(),
        None => config.require_selected_project(explicit_project)?,
    };
    let sections: Vec<String> = args
        .section
        .iter()
        .map(|name| name.as_str().to_string())
        .collect();
    let page = store.molds_list(
        &project,
        args.mold_type.as_ref().map(TypeName::as_str),
        args.state.as_ref().map(StateName::as_str),
        args.since.as_ref().map(ListSinceTimestamp::as_system_time),
        args.after.as_ref().map(MoldId::seq),
        args.limit.as_i64(),
        args.fields,
        &sections,
        config.read_surface(),
    )?;

    let molds = page
        .molds
        .iter()
        .map(|mold| serde_json::from_str::<ListMold>(mold))
        .collect::<Result<Vec<_>, _>>()?;
    let validated = ListResult {
        molds,
        has_more: page.has_more,
        next_after: page.next_after.clone(),
    };
    debug_assert_eq!(validated.molds.len(), page.molds.len());

    let raw_molds = page
        .molds
        .iter()
        .cloned()
        .map(RawValue::from_string)
        .collect::<Result<Vec<_>, _>>()?;
    let stdout = if json {
        render_result(
            true,
            &ListResult {
                molds: raw_molds,
                has_more: page.has_more,
                next_after: page.next_after.clone(),
            },
            String::new(),
        )?
    } else {
        ensure_trailing_lf(page.molds.join("\n"))
    };
    let notice = (!json && page.has_more).then(|| {
        format!(
            "molds: more molds available; continue with --after {}\n",
            page.next_after
                .as_deref()
                .expect("incomplete list pages have a continuation")
        )
    });
    Ok(ListOutput { stdout, notice })
}
