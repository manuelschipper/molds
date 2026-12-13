//! Static machine-readable self-description. Database-observed state
//! is added by molds-store; the CLI only renders the combined result.

use crate::exit::Exit;
use crate::name;
use crate::ops::OpKind;
use crate::results::{ProfileLocalState, ProjectSchema};
use serde::Serialize;
use serde_json::Value;

// Molds has several independent version numbers, all `1` pre-release. The
// others live beside what they version: `results::WIRE_SCHEMA_VERSION`,
// `hooks::HOOK_ENVELOPE_VERSION`, `profiles::PROFILE_AUDIT_VERSION`, and the
// document grammar version in `doc::HEADER_OPEN`.

/// Contract schema version: the `contract_schema_version` of the
/// `molds schema --json` self-description. Not the wire schema version of the
/// envelope around it.
const CONTRACT_SCHEMA_VERSION: u32 = 1;

/// Public API version: the generation of the `api_v1` SQL surface this build
/// supports, reported by `status` as `supported_public_api_version`.
pub const PUBLIC_API_VERSION: i32 = 1;

/// One exit code and its error slug, as published in `exit_codes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExitDescription {
    pub slug: &'static str,
    pub code: i32,
}

/// One column of an `api_v1` view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiColumnDescription {
    pub name: &'static str,
    pub sql_type: &'static str,
    pub nullable: bool,
}

/// One `api_v1` view and its columns, as published in `api_v1_views`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiViewDescription {
    pub name: &'static str,
    pub columns: &'static [ApiColumnDescription],
}

/// One `api_v1` function signature, as published in `api_v1_functions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiFunctionDescription {
    pub name: &'static str,
    pub identity_arguments: &'static str,
    pub arguments: &'static str,
    pub returns: &'static str,
    pub default_arguments: u16,
}

/// One named JSON shape and its committed JSON Schema from
/// `crates/molds-contract/schemas/`, as published in `json_shapes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JsonShapeDescription {
    pub name: &'static str,
    pub schema: Value,
}

/// The contract schema: the static half of `molds schema --json`, identical for
/// every project and database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContractSchema {
    pub contract_schema_version: u32,
    pub session_commands: &'static [&'static str],
    pub verbs: &'static [&'static str],
    pub operations: Vec<String>,
    pub event_types: &'static [&'static str],
    pub exit_codes: Vec<ExitDescription>,
    pub environment: Vec<String>,
    pub json_shapes: Vec<JsonShapeDescription>,
    pub api_v1_views: &'static [ApiViewDescription],
    pub api_v1_functions: &'static [ApiFunctionDescription],
}

/// The `molds schema --json` result: the contract schema plus the project
/// schema and profile local state the store observed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SchemaOutput {
    #[serde(flatten)]
    pub contract: ContractSchema,
    #[serde(flatten)]
    pub project: ProjectSchema,
    pub profile_local: ProfileLocalState,
}

/// Built-in top-level verbs, published as `verbs` in `molds schema --json`; a
/// profile command or `molds-<verb>` executable cannot shadow one.
pub const VERBS: &[&str] = &[
    "init", "local", "projects", "profile", "create", "show", "state", "states", "types",
    "section", "apply", "list", "set", "unset", "edge", "delete", "lease", "events", "batch",
    "sql", "read", "docs", "status", "schema", "title", "session",
];

/// The operator-set environment variables published as `environment` in
/// `molds schema --json`. Injected and internal `MOLDS_*` variables are
/// deliberately absent; every name lives in `crate::name`.
const ENVIRONMENT: &[&str] = &[
    name::MOLDS_ADMIN_URL,
    name::MOLDS_DATABASE_URL,
    name::MOLDS_PROJECT,
    name::MOLDS_ACTOR,
];

fn environment() -> Vec<String> {
    ENVIRONMENT
        .iter()
        .map(|variable| variable.to_string())
        .collect()
}

/// The JSON shapes published in `molds schema --json`, each named after its
/// schema file with `-` as `_`.
const JSON_SHAPES: &[(&str, &str)] = &[
    (
        "session_request",
        include_str!("../schemas/session-request.json"),
    ),
    // Not checked in schema_tests: the CLI builds session responses, so
    // crates/molds-cli/tests/cli/session.rs validates them against this schema.
    (
        "session_response",
        include_str!("../schemas/session-response.json"),
    ),
    ("read_request", include_str!("../schemas/read-request.json")),
    ("result", include_str!("../schemas/result.json")),
    ("error", include_str!("../schemas/error.json")),
    ("warning", include_str!("../schemas/warning.json")),
    (
        "hook_envelope",
        include_str!("../schemas/hook-envelope.json"),
    ),
    (
        "batch_operation",
        include_str!("../schemas/batch-operation.json"),
    ),
    ("batch_result", include_str!("../schemas/batch-result.json")),
    ("event", include_str!("../schemas/event.json")),
    // Unsupported: no Rust type for extension status. Extensions emit it;
    // conformance/extension_status.py asserts it.
    (
        "extension_status",
        include_str!("../schemas/extension-status.json"),
    ),
    (
        "extension_package",
        include_str!("../schemas/extension-package.json"),
    ),
    // Field drift: schema_tests/profile_schema.rs; installation id and project
    // name grammars: schema_tests/shared_grammars.rs.
    (
        "profile_audit_envelope",
        include_str!("../schemas/profile-audit-envelope.json"),
    ),
    (
        "profile_audit_result",
        include_str!("../schemas/profile-audit-result.json"),
    ),
];

fn json_shapes() -> Vec<JsonShapeDescription> {
    JSON_SHAPES
        .iter()
        .map(|(name, source)| JsonShapeDescription {
            name,
            schema: serde_json::from_str(source)
                .expect("committed JSON Schemas must be valid JSON"),
        })
        .collect()
}

const fn nullable_column(name: &'static str, sql_type: &'static str) -> ApiColumnDescription {
    ApiColumnDescription {
        name,
        sql_type,
        nullable: true,
    }
}

/// The `api_v1` views and their columns, published as `api_v1_views`. A
/// hand-kept mirror of `molds-store/src/schema.sql`; the store
/// test `store_pg/api_v1.rs` compares it with the live database.
pub const API_V1_VIEWS: &[ApiViewDescription] = &[
    ApiViewDescription {
        name: "schema",
        columns: &[
            nullable_column("schema_digest", "text"),
            nullable_column("installation_id", "text"),
        ],
    },
    ApiViewDescription {
        name: "projects",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("epoch", "text"),
            nullable_column("profile_name", "text"),
            nullable_column("profile_version", "text"),
            nullable_column("profile_digest", "text"),
            nullable_column("profile_config", "jsonb"),
            nullable_column("profile_hook_budgets", "jsonb"),
            nullable_column("profile_activated_at", "timestamp with time zone"),
            nullable_column("profile_activated_by", "text"),
            nullable_column("created_at", "timestamp with time zone"),
            nullable_column("archived_at", "timestamp with time zone"),
        ],
    },
    ApiViewDescription {
        name: "types",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("name", "text"),
            nullable_column("is_default", "boolean"),
            nullable_column("transition_mode", "text"),
        ],
    },
    ApiViewDescription {
        name: "molds",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("id", "text"),
            nullable_column("seq", "bigint"),
            nullable_column("title", "text"),
            nullable_column("type", "text"),
            nullable_column("state", "text"),
            nullable_column("revision", "bigint"),
            nullable_column("content_hash", "text"),
            nullable_column("fields", "jsonb"),
            nullable_column("sections", "jsonb"),
            nullable_column("created_at", "timestamp with time zone"),
            nullable_column("updated_at", "timestamp with time zone"),
            nullable_column("created_by", "text"),
            nullable_column("updated_by", "text"),
        ],
    },
    ApiViewDescription {
        name: "molds_meta",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("id", "text"),
            nullable_column("seq", "bigint"),
            nullable_column("title", "text"),
            nullable_column("type", "text"),
            nullable_column("state", "text"),
            nullable_column("revision", "bigint"),
            nullable_column("content_hash", "text"),
            nullable_column("fields", "jsonb"),
            nullable_column("created_at", "timestamp with time zone"),
            nullable_column("updated_at", "timestamp with time zone"),
            nullable_column("created_by", "text"),
            nullable_column("updated_by", "text"),
        ],
    },
    ApiViewDescription {
        name: "documents",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("id", "text"),
            nullable_column("mold_seq", "bigint"),
            nullable_column("revision", "bigint"),
            nullable_column("title", "text"),
            nullable_column("type", "text"),
            nullable_column("state", "text"),
            nullable_column("fields", "jsonb"),
            nullable_column("sections", "jsonb"),
            nullable_column("edges", "jsonb"),
            nullable_column("content_hash", "text"),
            nullable_column("actor", "text"),
            nullable_column("session_principal", "text"),
            nullable_column("created_at", "timestamp with time zone"),
            nullable_column("deleted", "boolean"),
        ],
    },
    ApiViewDescription {
        name: "blocks",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("hash", "text"),
            nullable_column("content", "text"),
        ],
    },
    ApiViewDescription {
        name: "states",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("type", "text"),
            nullable_column("name", "text"),
            nullable_column("is_default", "boolean"),
            nullable_column("is_initial", "boolean"),
        ],
    },
    ApiViewDescription {
        name: "transitions",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("type", "text"),
            nullable_column("from_state", "text"),
            nullable_column("to_state", "text"),
        ],
    },
    ApiViewDescription {
        name: "edge_rules",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("type", "text"),
            nullable_column("edge_type", "text"),
            nullable_column("target_type", "text"),
        ],
    },
    ApiViewDescription {
        name: "edges",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("from_id", "text"),
            nullable_column("from_seq", "bigint"),
            nullable_column("edge_type", "text"),
            nullable_column("to_id", "text"),
            nullable_column("to_seq", "bigint"),
            nullable_column("created_at", "timestamp with time zone"),
        ],
    },
    ApiViewDescription {
        name: "events",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("cursor", "text"),
            nullable_column("seq", "bigint"),
            nullable_column("event_type", "text"),
            nullable_column("mold", "text"),
            nullable_column("mold_seq", "bigint"),
            nullable_column("payload", "jsonb"),
            nullable_column("actor", "text"),
            nullable_column("session_principal", "text"),
            nullable_column("created_at", "timestamp with time zone"),
        ],
    },
    ApiViewDescription {
        name: "leases",
        columns: &[
            nullable_column("project", "text"),
            nullable_column("project_id", "integer"),
            nullable_column("mold", "text"),
            nullable_column("mold_seq", "bigint"),
            nullable_column("purpose", "text"),
            nullable_column("holder", "text"),
            nullable_column("claimed_revision", "bigint"),
            nullable_column("ttl_seconds", "integer"),
            nullable_column("deadline", "timestamp with time zone"),
            nullable_column("claimed_at", "timestamp with time zone"),
            nullable_column("note", "text"),
        ],
    },
];

/// The `api_v1` functions and their arguments, published as
/// `api_v1_functions`. A hand-kept mirror of
/// `molds-store/src/schema.sql`; the store test
/// `store_pg/api_v1.rs` compares it with the live database.
pub const API_V1_FUNCTIONS: &[ApiFunctionDescription] = &[ApiFunctionDescription {
    name: "emit",
    identity_arguments: "project text, type text, payload jsonb, actor text, idempotency_key text",
    arguments: "project text, type text, payload jsonb, actor text, idempotency_key text DEFAULT NULL::text",
    returns: "TABLE(cursor text, seq bigint, reused boolean)",
    default_arguments: 1,
}];

/// Build the contract schema from the vocabulary constants and the committed
/// JSON Schemas.
pub fn contract_schema() -> ContractSchema {
    let operations = OpKind::ALL
        .into_iter()
        .map(|operation| {
            serde_json::to_value(operation)
                .expect("operation names serialize")
                .as_str()
                .expect("operation names are strings")
                .to_string()
        })
        .collect();
    ContractSchema {
        session_commands: crate::session::SESSION_COMMANDS,
        contract_schema_version: CONTRACT_SCHEMA_VERSION,
        verbs: VERBS,
        operations,
        event_types: crate::events::CORE_EVENT_TYPES,
        exit_codes: Exit::ALL
            .into_iter()
            .map(|exit| ExitDescription {
                slug: exit.slug(),
                code: exit.code(),
            })
            .collect(),
        environment: environment(),
        json_shapes: json_shapes(),
        api_v1_views: API_V1_VIEWS,
        api_v1_functions: API_V1_FUNCTIONS,
    }
}

#[cfg(test)]
#[path = "schema_tests/mod.rs"]
mod schema_tests;
