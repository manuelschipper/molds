use crate::args::SectionCommand;
use crate::cli_error::CliError;
use crate::commands::{input, write_result};
use crate::config::RuntimeConfig;
use molds_store::Store;

pub fn run(
    store: &mut Store,
    config: &RuntimeConfig,
    explicit_project: Option<&str>,
    command: SectionCommand,
    json: bool,
) -> Result<String, CliError> {
    // `set` and `remove` require the compare-and-swap guard; `append` is the
    // lock-free path and may omit it.
    let result = match command {
        SectionCommand::Set(args) => {
            let target = args.target;
            config.assert_mold_project(target.id.project(), explicit_project)?;
            let content = input::read_input_text(
                target.stdin,
                target.file.as_deref(),
                input::SECTION_INPUT_MAX_BYTES,
                "section content",
            )?;
            store.section_set(
                &target.id,
                &target.name,
                &content,
                args.write.base_revision,
                args.write.rebase,
                args.write.idempotency.idempotency_key.as_ref(),
                args.write.assertion.lease.as_deref(),
            )?
        }
        SectionCommand::Append(args) => {
            let target = args.target;
            config.assert_mold_project(target.id.project(), explicit_project)?;
            let content = input::read_input_text(
                target.stdin,
                target.file.as_deref(),
                input::SECTION_INPUT_MAX_BYTES,
                "section content",
            )?;
            store.section_append(
                &target.id,
                &target.name,
                &content,
                args.write.base_revision,
                args.write.idempotency.idempotency_key.as_ref(),
                args.write.assertion.lease.as_deref(),
            )?
        }
        SectionCommand::Remove(args) => {
            config.assert_mold_project(args.id.project(), explicit_project)?;
            store.section_remove(
                &args.id,
                &args.name,
                args.write.base_revision,
                args.write.rebase,
                args.write.idempotency.idempotency_key.as_ref(),
                args.write.assertion.lease.as_deref(),
            )?
        }
    };
    write_result::render(json, &result)
}
