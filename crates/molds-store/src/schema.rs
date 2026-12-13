//! `schema.sql` defines a fresh installation. `init` upgrades known older
//! digests with SQL files; ordinary operations still require an exact match.

use crate::error::{Result, StoreError};
use molds_contract::installation_id::InstallationId;
use molds_contract::sha256::Sha256Digest;
use postgres::error::SqlState;
use postgres::{Client, GenericClient, Row, SimpleQueryMessage, Transaction};
use sha2::{Digest, Sha256};

/// Single-bigint advisory key for the init lock, which only `init` takes: it
/// serializes schema installation, upgrades, and role provisioning, so two
/// concurrent `init` runs cannot both change the schema or create the roles.
/// It is `0x6D6F6C6473000001`, the ASCII bytes of "molds" then `00 00 01`.
/// Public so a test can hold it.
pub const INIT_LOCK_KEY: i64 = 7885640651230937089;

/// Two-int advisory-lock class for per-project write locks; the second
/// key is the project id. A different keyspace from the single-bigint
/// form, so it cannot collide with the init lock.
/// Written as the decimal literal `api_v1.emit` uses; it is `0x6D6F6C64`,
/// the ASCII bytes of "mold".
pub const PROJECT_LOCK_CLASS: i32 = 1836018788;

/// Two-int advisory-lock class for per-key idempotency serialization under a
/// shared project lock; the second key is a hash of `(project_id, namespace, key)`.
/// Written as the decimal literal `api_v1.emit` uses (`0x6D6F6C65`).
pub const IDEMPOTENCY_LOCK_CLASS: i32 = 1836018789;

/// Two-int advisory-lock class for the late per-project commit latch; the
/// second key is the project id. Always acquired strictly last before `COMMIT`,
/// serializing `next_event_seq`, `last_change_at`, and commit-ordered event
/// inserts in sub-millisecond critical sections (`0x6D6F6C66`).
pub const EVENT_LOCK_CLASS: i32 = 1836018790;

/// How long an operation waits for any one lock before it fails with a
/// retryable error. Advisory locks need no privilege, so every role that can
/// connect, and any writer that stops while holding one, can hold one.
pub const LOCK_WAIT_TIMEOUT_MS: u64 = 30_000;

const SCHEMA_SQL: &str = include_str!("schema.sql");

/// One registered schema upgrade step, from an earlier `schema.sql` digest
/// to the next digest in the chain.
#[derive(Clone, Copy)]
pub struct SchemaUpgrade<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub sql: &'a str,
}

const UPGRADES: &[SchemaUpgrade<'static>] = &[];

fn upgrade_from<'a>(
    digest: Option<&str>,
    upgrades: &'a [SchemaUpgrade<'a>],
) -> Option<&'a SchemaUpgrade<'a>> {
    upgrades.iter().find(|upgrade| Some(upgrade.from) == digest)
}

/// `sha256:<hex>` of this binary's schema SQL: the identity a database must
/// record to be used by this binary. `status` reports it.
pub fn schema_digest() -> Sha256Digest {
    Sha256Digest::from_sha256_bytes(Sha256::digest(SCHEMA_SQL.as_bytes()).into())
}

/// Take the init lock until `txn` ends, waiting [`LOCK_WAIT_TIMEOUT_MS`] for
/// another `init` to finish.
pub(crate) fn lock_init(txn: &mut Transaction<'_>) -> Result<()> {
    txn.batch_execute(&format!(
        "set local lock_timeout = '{LOCK_WAIT_TIMEOUT_MS}ms'"
    ))?;
    if let Err(error) = txn.execute(
        "select pg_catalog.pg_advisory_xact_lock($1)",
        &[&INIT_LOCK_KEY],
    ) {
        if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
            return Err(StoreError::InitLockBusy);
        }
        return Err(error.into());
    }
    // Lock held; what follows must not be subject to the acquire timeout.
    txn.batch_execute("set local lock_timeout = 0")?;
    Ok(())
}

/// Install the schema on an empty database, in one transaction under the init
/// lock, or upgrade a known older digest. The whole chain and its digest
/// updates commit together; an unknown digest is refused.
pub fn install_schema(client: &mut Client) -> Result<()> {
    install_schema_inner(client, UPGRADES)
}

#[cfg(feature = "test-support")]
pub fn install_schema_with_upgrades(
    client: &mut Client,
    upgrades: &[SchemaUpgrade<'_>],
) -> Result<()> {
    install_schema_inner(client, upgrades)
}

fn install_schema_inner(client: &mut Client, upgrades: &[SchemaUpgrade<'_>]) -> Result<()> {
    let mut txn = client.transaction()?;
    txn.batch_execute("set local search_path = pg_catalog, public")?;
    lock_init(&mut txn)?;
    match recorded_schema(&mut txn)? {
        Some(mut schema) => {
            if upgrade_from(schema.digest.as_deref(), upgrades).is_some() {
                // Every gated operation already holds an AccessShare lock on
                // this table through api_v1.schema until its transaction ends.
                // Wait for those operations before changing any schema object.
                if let Err(error) = txn.batch_execute(&format!(
                    "set local lock_timeout = '{LOCK_WAIT_TIMEOUT_MS}ms';
                     lock table public.molds_installation in access exclusive mode;
                     set local lock_timeout = 0"
                )) {
                    if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
                        return Err(StoreError::SchemaUpgradeBusy);
                    }
                    return Err(error.into());
                }
                while let Some(upgrade) = upgrade_from(schema.digest.as_deref(), upgrades) {
                    txn.batch_execute(upgrade.sql)?;
                    txn.execute(
                        "update public.molds_installation set schema_digest = $1",
                        &[&upgrade.to],
                    )?;
                    schema.digest = Some(upgrade.to.to_string());
                }
            }
            check_recorded_digest_inner(schema.digest.as_deref(), upgrades)?;
        }
        None => {
            txn.batch_execute(SCHEMA_SQL)?;
            // The installation row is written here, not by the schema SQL,
            // which cannot contain its own digest.
            txn.execute(
                "insert into public.molds_installation (installation_id, schema_digest)
                 values (
                     pg_catalog.replace(pg_catalog.gen_random_uuid()::pg_catalog.text, '-', ''),
                     $1
                 )",
                &[&schema_digest().as_str()],
            )?;
        }
    }
    txn.commit()?;
    Ok(())
}

/// The one schema comparison, shared by `init`, the per-operation gate, and
/// `status`. A known older digest requires `init`; an unknown one is refused.
pub(crate) fn check_recorded_digest(digest: Option<&str>) -> Result<()> {
    check_recorded_digest_inner(digest, UPGRADES)
}

#[cfg(feature = "test-support")]
pub fn check_recorded_digest_with_upgrades(
    digest: Option<&str>,
    upgrades: &[SchemaUpgrade<'_>],
) -> Result<()> {
    check_recorded_digest_inner(digest, upgrades)
}

fn check_recorded_digest_inner(digest: Option<&str>, upgrades: &[SchemaUpgrade<'_>]) -> Result<()> {
    let expected = schema_digest();
    if digest == Some(expected.as_str()) {
        return Ok(());
    }
    if let Some(upgrade) = upgrade_from(digest, upgrades) {
        return Err(StoreError::SchemaUpgradeRequired {
            digest: upgrade.from.to_string(),
        });
    }
    Err(StoreError::SchemaIncompatible {
        detail: format!(
            "the database records schema digest {}, but this binary's schema has digest {expected}",
            digest.unwrap_or("none")
        ),
    })
}

/// The installation row as `api_v1.schema` exposes it to every role.
pub(crate) struct RecordedSchema {
    pub digest: Option<String>,
    pub installation_id: Option<String>,
}

/// Read `api_v1.schema` through `to_jsonb`, so a database whose view came
/// from another schema file (and may lack a column) reaches the digest
/// comparison instead of failing with a raw PostgreSQL error. `None` means
/// the view or its row is absent: the database is not initialized.
pub(crate) fn recorded_schema(client: &mut impl GenericClient) -> Result<Option<RecordedSchema>> {
    // Both statements are sent with their (no) parameter types, one round
    // trip each: `sql` and `read` run this gate on every invocation.
    let present: bool = client
        .query_typed_one(
            "select pg_catalog.to_regclass('api_v1.schema') is not null",
            &[],
        )?
        .get(0);
    if !present {
        return Ok(None);
    }
    let Some(row) = client.query_typed_opt(
        "select
             pg_catalog.jsonb_extract_path_text(
                 pg_catalog.to_jsonb(schema_row), 'schema_digest'
             ),
             pg_catalog.jsonb_extract_path_text(
                 pg_catalog.to_jsonb(schema_row), 'installation_id'
             )
         from api_v1.schema as schema_row",
        &[],
    )?
    else {
        return Ok(None);
    };
    Ok(Some(RecordedSchema {
        digest: row.get(0),
        installation_id: row.get(1),
    }))
}

/// The schema gate, asserted **per operation**, never only at connect time.
/// It reads `api_v1.schema`, which app, extension, and read-only roles can
/// all select. A missing or upgradable schema means "run `init`"; an unknown
/// digest means "recreate the database".
pub fn assert_schema_current(client: &mut impl GenericClient) -> Result<()> {
    let schema = recorded_schema(client)?.ok_or(StoreError::SchemaMissing)?;
    check_recorded_digest(schema.digest.as_deref())
}

/// The same gate for a transaction that has done nothing yet, in one round
/// trip instead of two: run `preamble`, then read and check the schema row.
/// A missing `api_v1.schema` fails the statement and with it the transaction,
/// which the caller can only abandon; that is why a caller that goes on to
/// inspect the database probes for the view with [`assert_schema_current`]
/// instead.
pub(crate) fn enter_gate(txn: &mut Transaction<'_>, preamble: &str) -> Result<()> {
    let messages = match txn.simple_query(&format!(
        "{preamble};
         select
             pg_catalog.jsonb_extract_path_text(
                 pg_catalog.to_jsonb(schema_row), 'schema_digest'
             )
         from api_v1.schema as schema_row"
    )) {
        Err(error) if error.code() == Some(&SqlState::UNDEFINED_TABLE) => {
            return Err(StoreError::SchemaMissing);
        }
        messages => messages?,
    };
    // Each statement ends with a completion message, after its rows. The
    // schema statement is the last one, whatever `preamble` holds, so its row
    // is the one pending when the final completion arrives.
    let mut pending = None;
    let mut schema = None;
    for message in messages {
        match message {
            SimpleQueryMessage::Row(row) => pending = Some(row),
            SimpleQueryMessage::CommandComplete(_) => schema = pending.take(),
            _ => {}
        }
    }
    let schema = schema.ok_or(StoreError::SchemaMissing)?;
    check_recorded_digest(schema.get(0))
}

/// Return the immutable identity of an initialized molds database.
pub fn installation_id(client: &mut impl GenericClient) -> Result<InstallationId> {
    let present: bool = client
        .query_typed_one(
            "select pg_catalog.to_regclass('api_v1.schema') is not null",
            &[],
        )?
        .get(0);
    if !present {
        return Err(StoreError::SchemaMissing);
    }
    let row = query_identity(client)?.ok_or_else(|| StoreError::SchemaIncompatible {
        detail: "api_v1.schema has no installation identity row".to_string(),
    })?;
    Ok(decode_identity(row)?.0)
}

/// Read installation identity and authenticated login together.
pub fn connection_identity(client: &mut Client) -> Result<(InstallationId, String)> {
    let row = match query_identity(client) {
        Err(error) if error.code() == Some(&SqlState::UNDEFINED_TABLE) => {
            return Err(StoreError::SchemaMissing);
        }
        result => result?,
    }
    .ok_or_else(|| StoreError::SchemaIncompatible {
        detail: "api_v1.schema has no installation identity row".to_string(),
    })?;
    decode_identity(row)
}

/// Every command's first statement on a connection. Sent with its (no)
/// parameter types, it is one round trip instead of the two that would
/// prepare it first.
fn query_identity(
    client: &mut impl GenericClient,
) -> std::result::Result<Option<Row>, postgres::Error> {
    client.query_typed_opt(
        "select
             pg_catalog.jsonb_extract_path_text(
                 pg_catalog.to_jsonb(schema_row), 'installation_id'
             ),
             session_user::pg_catalog.text
         from api_v1.schema as schema_row",
        &[],
    )
}

fn decode_identity(row: Row) -> Result<(InstallationId, String)> {
    let installation_id: Option<String> =
        row.try_get(0)
            .map_err(|error| StoreError::SchemaIncompatible {
                detail: format!("api_v1.schema has an invalid installation_id: {error}"),
            })?;
    let session_user: String = row
        .try_get(1)
        .map_err(|error| StoreError::SchemaIncompatible {
            detail: format!("database returned an invalid session_user: {error}"),
        })?;
    // The schema carries installation_id: a view without it was built by
    // another schema file.
    let installation_id = installation_id.ok_or_else(|| StoreError::SchemaIncompatible {
        detail: "api_v1.schema is missing installation_id".to_string(),
    })?;
    let installation_id = InstallationId::parse(&installation_id).map_err(|error| {
        StoreError::SchemaIncompatible {
            detail: format!("api_v1.schema has an invalid installation_id: {error}"),
        }
    })?;
    Ok((installation_id, session_user))
}
