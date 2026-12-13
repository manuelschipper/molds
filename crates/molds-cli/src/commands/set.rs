use crate::args::SetArgs;
use crate::cli_error::CliError;
use crate::commands::write_result;
use crate::config::RuntimeConfig;
use molds_contract::doc::WritableFieldKey;
use molds_contract::json_value::parse_json_value;
use molds_store::Store;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    args: SetArgs,
    json: bool,
) -> Result<String, CliError> {
    config.assert_mold_project(args.id.project(), explicit_project)?;
    let fields = parse_fields(args.fields)?;
    let result = store.fields_set(
        &args.id,
        fields,
        args.write.base_revision,
        args.write.rebase,
        args.write.idempotency.idempotency_key.as_ref(),
        args.write.assertion.lease.as_deref(),
    )?;
    write_result::render(json, &result)
}

fn parse_fields(values: Vec<String>) -> Result<BTreeMap<WritableFieldKey, Value>, CliError> {
    values
        .into_iter()
        .map(|pair| {
            let (key, value) = pair
                .split_once('=')
                .ok_or_else(|| CliError::invalid(format!("field {pair:?} must be KEY=JSON")))?;
            let key = WritableFieldKey::parse(key)
                .map_err(|error| CliError::invalid(error.to_string()))?;
            let value = parse_json_value(value).map_err(|error| {
                CliError::invalid(format!(
                    "invalid JSON for field {:?}: {error}; strings must be JSON-quoted, for example 'KEY=\"text\"'",
                    key.as_str()
                ))
            })?;
            Ok((key, value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_json_pairs_split_on_the_first_equals_sign() {
        assert_eq!(
            parse_fields(vec!["priority=3".to_string(), "--json=true".to_string()]).unwrap(),
            BTreeMap::from([
                (
                    WritableFieldKey::parse("priority").unwrap(),
                    serde_json::json!(3)
                ),
                (
                    WritableFieldKey::parse("--json").unwrap(),
                    serde_json::json!(true)
                ),
            ])
        );

        // The key grammar is tested with its type; these are the two
        // refusals that belong to the pair syntax and the writable subset.
        for pair in ["core.private=1", "missing"] {
            assert!(parse_fields(vec![pair.to_string()]).is_err(), "{pair}");
        }
    }
}
