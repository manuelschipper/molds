//! Integration tests against a disposable real PostgreSQL.
//! Requires MOLDS_TEST_DATABASE_URL (see conformance/README.md).
//! Each test uses its own unique project, so the suite is parallel-safe
//! within one database.

use molds_contract::batch_alias::BatchAlias;
use molds_contract::doc::{
    MoldTitle, SectionName, WritableFieldKey, parse_document, render_document,
};
use molds_contract::edge_type::EdgeType;
use molds_contract::events::{EventCursor, EventType, ExtensionEventType};
use molds_contract::exit::Exit;
use molds_contract::hooks::{HookEnvelope, HookPhase};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::lease_note::LeaseNote;
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{BatchOperation, MoldRef};
use molds_contract::results::Event;
use molds_contract::schema::contract_schema;
use molds_contract::state_name::StateName;
use molds_contract::type_name::TypeName;
use molds_contract::{LeaseTtl, Revision};
use molds_store::HookBudgets;
use molds_store::error::StoreError;
use molds_store::{EventsFilter, HookCommand, HookRunner, ReadSurface, Store};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[path = "store_pg/api_v1.rs"]
mod api_v1;
#[path = "store_pg/batch.rs"]
mod batch;
#[path = "store_pg/connection_identity.rs"]
mod connection_identity;
#[path = "store_pg/create.rs"]
mod create;
#[path = "store_pg/documents.rs"]
mod documents;
#[path = "store_pg/edges.rs"]
mod edges;
#[path = "store_pg/events.rs"]
mod events;
#[path = "store_pg/extension_provision.rs"]
mod extension_provision;
#[path = "store_pg/follow.rs"]
mod follow;
#[path = "store_pg/hooks.rs"]
mod hooks;
#[path = "store_pg/leases.rs"]
mod leases;
#[path = "store_pg/profiles.rs"]
mod profiles;
#[path = "store_pg/projects.rs"]
mod projects;
#[path = "store_pg/provision.rs"]
mod provision;
#[path = "store_pg/query.rs"]
mod query;
#[path = "store_pg/reads.rs"]
mod reads;
#[path = "store_pg/schema.rs"]
mod schema;
#[path = "store_pg/state_admin.rs"]
mod state_admin;
#[path = "store_pg/state_move.rs"]
mod state_move;
#[path = "store_pg/transaction.rs"]
mod transaction;
#[path = "store_pg/write_path_parity.rs"]
mod write_path_parity;

fn url() -> String {
    std::env::var("MOLDS_TEST_DATABASE_URL").expect(
        "set MOLDS_TEST_DATABASE_URL to a disposable Postgres \
         (see conformance/README.md); never an existing molds database",
    )
}

/// The test database URL with an application name, so a test can find that
/// connection's backend in `pg_stat_activity`.
fn named_url(application_name: &str) -> String {
    let base_url = url();
    let separator = if base_url.contains('?') { '&' } else { '?' };
    format!("{base_url}{separator}application_name={application_name}")
}

static PROJECT_N: AtomicU32 = AtomicU32::new(0);

fn hook(temp: &tempfile::TempDir, name: &str, body: &str) -> HookCommand {
    let path = temp.path().join(name);
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o700);
    fs::set_permissions(&path, permissions).unwrap();
    HookCommand::path(name, path)
}

/// The shared database's schema is installed once per test process.
static INSTALLED: Once = Once::new();

/// Connect, install the schema in the shared database on first use, and
/// register a unique project.
fn setup() -> (Store, String) {
    let mut store = Store::connect(&url(), "tester").expect("connect");
    INSTALLED.call_once(|| store.schema_install().expect("install schema"));
    loop {
        let project = format!(
            "t{}x{}",
            std::process::id() % 100_000,
            PROJECT_N.fetch_add(1, Ordering::SeqCst)
        );
        if store
            .project_register(&project)
            .expect("register")
            .registered
        {
            return (store, project);
        }
    }
}

/// One `sql`/`read` result row, decoded for assertions.
fn decoded(row: &serde_json::value::RawValue) -> serde_json::Value {
    serde_json::from_str(row.get()).unwrap()
}

fn rid(id: &str) -> MoldId {
    MoldId::parse(id).unwrap()
}

fn mold_title(value: &str) -> MoldTitle {
    MoldTitle::parse(value).unwrap()
}

fn state_name(value: &str) -> StateName {
    StateName::parse(value).unwrap()
}

fn type_name(value: &str) -> TypeName {
    TypeName::parse(value).unwrap()
}

fn section_name(value: &str) -> SectionName {
    SectionName::parse(value).unwrap()
}

fn field_key(value: &str) -> WritableFieldKey {
    WritableFieldKey::parse(value).unwrap()
}

fn edge_type(value: &str) -> EdgeType {
    EdgeType::parse(value).unwrap()
}

fn mold_ref(value: &str) -> MoldRef {
    MoldRef::parse(value).unwrap()
}

fn revision(value: i64) -> Revision {
    Revision::from_i64(value).unwrap()
}

fn lease_ttl(value: i32) -> LeaseTtl {
    LeaseTtl::from_i32(value).unwrap()
}

fn batch_alias(value: &str) -> BatchAlias {
    BatchAlias::parse(value).unwrap()
}

fn idempotency_key(value: &str) -> IdempotencyKey {
    IdempotencyKey::parse(value).unwrap()
}

/// Create (or recreate) a scratch database so schema tampering cannot
/// break parallel tests sharing the main test database.
fn scratch_db(name: &str) -> String {
    let base = url();
    let (address, query) = base
        .split_once('?')
        .map_or((base.as_str(), None), |(address, query)| {
            (address, Some(query))
        });
    let (server, _) = address.rsplit_once('/').expect("url has a path");
    let mut admin = postgres::Client::connect(&base, postgres::NoTls).unwrap();
    admin
        .batch_execute(&format!("drop database if exists {name} with (force)"))
        .unwrap();
    admin
        .batch_execute(&format!("create database {name}"))
        .unwrap();
    match query {
        Some(query) => format!("{server}/{name}?{query}"),
        None => format!("{server}/{name}"),
    }
}

/// Connect to `database_url` as a provisioned role, panicking when the
/// role cannot log in with `password`.
fn connect_as(database_url: &str, role: &str, password: &str) -> postgres::Client {
    let mut config: postgres::Config = database_url.parse().unwrap();
    config.user(role).password(password);
    config.connect(postgres::NoTls).unwrap()
}

fn assert_matches_contract_schema(shape_name: &str, value: &serde_json::Value) {
    let schema = contract_schema();
    let shape = &schema
        .json_shapes
        .iter()
        .find(|shape| shape.name == shape_name)
        .unwrap()
        .schema;
    let validator = jsonschema::draft202012::new(shape).unwrap();
    assert!(
        validator.is_valid(value),
        "{shape_name} violates schema: {value}"
    );
}

fn assert_events_match_schema(events: &[Event]) {
    for event in events {
        let event = serde_json::to_value(event).unwrap();
        assert_matches_contract_schema("event", &event);
    }
}
