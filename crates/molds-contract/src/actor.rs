//! Actor labels: the declared attribution (`MOLDS_ACTOR`) recorded on revisions
//! and events, and the derived actor a hook's own writes are recorded under.

use crate::doc::ValidationError;
use crate::doc::validate_line;

const ACTOR_MAX_BYTES: usize = 200;

/// Checks an actor label: the declared attribution stored on every revision
/// and event, capped at 200 UTF-8 bytes. It is printed raw in rendered output,
/// so it follows the same single-line rule as a title; it authenticates
/// nothing.
pub fn validate_actor(value: &str) -> Result<(), ValidationError> {
    validate_line("actor", value, ACTOR_MAX_BYTES)
}

/// The actor a hook runs as: what its own writes are recorded under, so a
/// reader of revisions and events can tell them from the writes of `actor`,
/// whose write the hook is reacting to. Every result is a valid label for a
/// valid `actor`: one too long for the cap loses its end.
pub fn hook_actor(hook: &str, actor: &str) -> String {
    let mut derived = format!("hook:{hook} for {actor}");
    while derived.len() > ACTOR_MAX_BYTES {
        derived.pop();
    }
    derived.truncate(derived.trim_end().len());
    derived
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A nested molds command refuses an invalid label, so a derived actor
    /// past the cap would fail every command its hook runs.
    #[test]
    fn a_hook_actor_is_a_valid_actor_however_long_its_parts() {
        let long = format!("{} é", "a".repeat(190));
        for actor in ["dana", &long, &hook_actor("stamp", &long)] {
            let derived = hook_actor("stamp", actor);
            assert!(derived.starts_with("hook:stamp for "));
            validate_actor(&derived).unwrap();
        }
    }
}
