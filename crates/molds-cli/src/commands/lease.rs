use crate::app::render_result;
use crate::args::LeaseCommand;
use crate::cli_error::CliError;
use crate::config::RuntimeConfig;
use molds_contract::lease_purpose::LeasePurpose;
use molds_contract::state_name::StateName;
use molds_contract::type_name::TypeName;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    command: LeaseCommand,
    json: bool,
) -> Result<String, CliError> {
    match command {
        LeaseCommand::Claim(args) => {
            config.assert_mold_project(args.id.project(), explicit_project)?;
            let result = store.lease_claim(
                &args.id,
                args.purpose.as_ref().map(LeasePurpose::as_str),
                args.ttl_seconds,
                args.note.as_ref(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            // A replay returns the token of the original claim, which may no
            // longer hold the lease; the last two columns say so.
            let human = format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                result.token,
                result.claimed_revision,
                result.ttl_seconds,
                result.deadline,
                if result.live { "live" } else { "ended" },
                if result.reused { "reused" } else { "claimed" },
            );
            render_result(json, &result, human)
        }
        LeaseCommand::ClaimNext(args) => {
            let project = config.require_selected_project(explicit_project)?;
            let result = store.lease_claim_next(
                &project,
                args.purpose.as_ref().map(LeasePurpose::as_str),
                args.mold_type.as_ref().map(TypeName::as_str),
                args.state.as_ref().map(StateName::as_str),
                args.ttl_seconds,
                args.note.as_ref(),
                args.idempotency.idempotency_key.as_ref(),
            )?;
            let human = match &result.claim {
                Some(claim) => format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                    claim.id,
                    claim.token,
                    claim.claimed_revision,
                    claim.ttl_seconds,
                    claim.deadline,
                    if claim.live { "live" } else { "ended" },
                    if claim.reused { "reused" } else { "claimed" },
                ),
                None => "empty\n".to_string(),
            };
            render_result(json, &result, human)
        }
        LeaseCommand::Beat(args) => {
            let result = store.lease_beat(&args.token)?;
            let human = format!(
                "{}\t{}\t{}\n",
                result.token, result.ttl_seconds, result.deadline
            );
            render_result(json, &result, human)
        }
        LeaseCommand::Release(args) => {
            let result =
                store.lease_release(&args.token, args.idempotency.idempotency_key.as_ref())?;
            let human = if result.reused { "reused" } else { "released" };
            render_result(json, &result, format!("{human}\n"))
        }
    }
}
