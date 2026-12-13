use crate::app::render_result;
use crate::cli_error::CliError;
use molds_contract::results::WriteResult;

pub(crate) fn render(json: bool, result: &WriteResult) -> Result<String, CliError> {
    render_result(
        json,
        result,
        format!(
            "{}\t{}\t{}{}\n",
            result.id,
            result.revision,
            if result.changed {
                "changed"
            } else {
                "unchanged"
            },
            if result.reused { "\treused" } else { "" }
        ),
    )
}
