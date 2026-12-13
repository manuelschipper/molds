//! Tests that the committed JSON Schemas and the Rust wire types agree, one
//! file per schema shape. A shape's file holds whichever checks it has: key
//! sets compared to serialized Rust values, a JSON Schema validator run over
//! valid and drifted values, or decode checks.

mod batch_schema;
mod error_schema;
mod event_schema;
mod hook_envelope_schema;
mod profile_schema;
mod result_schema;
mod session_read_schema;
mod shared_grammars;
mod support;
mod vocabulary;
mod warning_schema;
