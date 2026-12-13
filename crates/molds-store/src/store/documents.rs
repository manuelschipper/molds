//! Document writes for the `section`, `title`, `set`, `unset`, `delete`, and
//! `apply` verbs.

use super::Store;
use crate::error::{Result, StoreError};
use crate::store::idempotency::{Receipt, idempotency_fingerprint};
use crate::store::snapshots::sections_to_json;
use crate::store::write::{StagedOp, StagedResult, WriteCaller, WriteRequest};
use molds_contract::Revision;
use molds_contract::doc::{
    MoldTitle, SectionName, WritableFieldKey, normalize_content, parse_document_with_header,
};
use molds_contract::idempotency_key::IdempotencyKey;
use molds_contract::mold_id::MoldId;
use molds_contract::ops::{BatchOperation, MoldRef, OpKind};
use molds_contract::results::{ApplyResult, BatchResult, WriteResult};
use molds_contract::sha256::Sha256Digest;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

impl Receipt for WriteResult {
    const KIND: &'static str = "write";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

impl Receipt for ApplyResult {
    const KIND: &'static str = "apply";

    fn mark_reused(&mut self) {
        self.reused = true;
    }
}

impl Store {
    /// Replace a named section, as exposed by `molds section set`.
    #[allow(clippy::too_many_arguments)]
    pub fn section_set(
        &mut self,
        id: &MoldId,
        section: &SectionName,
        content: &str,
        base_revision: Revision,
        rebase: bool,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        let content = normalize_content(content);
        let fingerprint = section_fingerprint(
            OpKind::SectionSet,
            id,
            section,
            &content,
            Some(base_revision),
            rebase,
            lease_token,
        );
        let operation = BatchOperation::SectionSet {
            id: MoldRef::Id(id.clone()),
            section: section.clone(),
            content,
            base_revision: Some(base_revision),
        };
        self.document_write(
            id,
            fingerprint,
            idempotency_key,
            lease_token,
            rebase,
            vec![operation],
        )
    }

    /// Append to a named section, as exposed by `molds section append`. The
    /// guard is optional: append is the designed lock-free path.
    pub fn section_append(
        &mut self,
        id: &MoldId,
        section: &SectionName,
        content: &str,
        base_revision: Option<Revision>,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        let content = normalize_content(content);
        let fingerprint = section_fingerprint(
            OpKind::SectionAppend,
            id,
            section,
            &content,
            base_revision,
            false,
            lease_token,
        );
        let operation = BatchOperation::SectionAppend {
            id: MoldRef::Id(id.clone()),
            section: section.clone(),
            content,
            base_revision,
        };
        self.document_write(
            id,
            fingerprint,
            idempotency_key,
            lease_token,
            false,
            vec![operation],
        )
    }

    /// Remove a named section, as exposed by `molds section remove`.
    pub fn section_remove(
        &mut self,
        id: &MoldId,
        section: &SectionName,
        base_revision: Revision,
        rebase: bool,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        let fingerprint = document_fingerprint(
            "section remove",
            id,
            json!({ "section": section.as_str() }),
            base_revision,
            rebase,
            lease_token,
        );
        let operation = BatchOperation::SectionRemove {
            id: MoldRef::Id(id.clone()),
            section: section.clone(),
            base_revision: Some(base_revision),
        };
        self.document_write(
            id,
            fingerprint,
            idempotency_key,
            lease_token,
            rebase,
            vec![operation],
        )
    }

    /// Replace the mold title, as exposed by `molds title`.
    pub fn title_set(
        &mut self,
        id: &MoldId,
        title: &MoldTitle,
        base_revision: Revision,
        rebase: bool,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        let fingerprint = document_fingerprint(
            "title",
            id,
            json!({ "title": title.as_str() }),
            base_revision,
            rebase,
            lease_token,
        );
        let operation = BatchOperation::TitleSet {
            id: MoldRef::Id(id.clone()),
            title: title.clone(),
            base_revision: Some(base_revision),
        };
        self.document_write(
            id,
            fingerprint,
            idempotency_key,
            lease_token,
            rebase,
            vec![operation],
        )
    }

    /// Set JSON fields, as exposed by `molds set`. Each changed key is its
    /// own `field_set` operation and event.
    pub fn fields_set(
        &mut self,
        id: &MoldId,
        fields: BTreeMap<WritableFieldKey, Value>,
        base_revision: Revision,
        rebase: bool,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        if fields.is_empty() {
            return Err(StoreError::Invalid(
                "set requires at least one field".to_string(),
            ));
        }
        let request = fields
            .iter()
            .map(|(key, value)| (key.as_str(), value))
            .collect::<BTreeMap<_, _>>();
        let fingerprint = document_fingerprint(
            "set",
            id,
            json!({ "fields": request }),
            base_revision,
            rebase,
            lease_token,
        );
        let operations = fields
            .into_iter()
            .map(|(key, value)| BatchOperation::FieldSet {
                id: MoldRef::Id(id.clone()),
                key,
                value,
                base_revision: Some(base_revision),
            })
            .collect();
        self.document_write(
            id,
            fingerprint,
            idempotency_key,
            lease_token,
            rebase,
            operations,
        )
    }

    /// Remove JSON fields, as exposed by `molds unset`. Each removed key is
    /// its own `field_unset` operation and event.
    pub fn fields_unset(
        &mut self,
        id: &MoldId,
        keys: BTreeSet<WritableFieldKey>,
        base_revision: Revision,
        rebase: bool,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        if keys.is_empty() {
            return Err(StoreError::Invalid(
                "unset requires at least one field".to_string(),
            ));
        }
        let fingerprint = document_fingerprint(
            "unset",
            id,
            json!({ "keys": keys.iter().map(WritableFieldKey::as_str).collect::<Vec<_>>() }),
            base_revision,
            rebase,
            lease_token,
        );
        let operations = keys
            .into_iter()
            .map(|key| BatchOperation::FieldUnset {
                id: MoldRef::Id(id.clone()),
                key,
                base_revision: Some(base_revision),
            })
            .collect();
        self.document_write(
            id,
            fingerprint,
            idempotency_key,
            lease_token,
            rebase,
            operations,
        )
    }

    /// Delete a mold, as exposed by `molds delete`: its tombstone revision
    /// ends its history. Any change since the base revision conflicts, so
    /// there is nothing to rebase.
    pub fn mold_delete(
        &mut self,
        id: &MoldId,
        base_revision: Revision,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<WriteResult> {
        let fingerprint =
            document_fingerprint("delete", id, json!({}), base_revision, false, lease_token);
        let operation = BatchOperation::Delete {
            id: MoldRef::Id(id.clone()),
            base_revision: Some(base_revision),
        };
        self.document_write(
            id,
            fingerprint,
            idempotency_key,
            lease_token,
            false,
            vec![operation],
        )
    }

    /// Apply a complete parsed document, as exposed by `molds apply`.
    pub fn document_apply(
        &mut self,
        id: &MoldId,
        materialized: &str,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
    ) -> Result<ApplyResult> {
        let (target, header) = parse_document_with_header(materialized)?;
        // The revision guard alone cannot tell molds apart: small revision
        // numbers collide, so another mold's document would pass it.
        if let Some(header_id) = header.id
            && header_id != id.to_string()
        {
            return Err(StoreError::Invalid(format!(
                "document header names mold {header_id:?}, not {id}; \
                 apply the document that `show {id}` printed"
            )));
        }
        for key in target.fields.keys() {
            WritableFieldKey::parse(key)?;
        }
        let fingerprint = document_fingerprint(
            "apply",
            id,
            json!({
                "revision": target.revision,
                "type": header.mold_type,
                "title": target.title,
                "state": target.state,
                "fields": target.fields,
                "sections": sections_to_json(&target.sections),
            }),
            target.revision,
            false,
            lease_token,
        );
        self.write(
            WriteRequest {
                caller: WriteCaller::Verb,
                project: id.project(),
                fingerprint,
                idempotency_key,
                lease_token,
                rebase: false,
                operations: vec![StagedOp::Apply {
                    id: id.clone(),
                    target,
                    mold_type: header.mold_type,
                }],
            },
            |result, staged| {
                let StagedResult::Document {
                    removed: Some(removed),
                    ..
                } = &staged[0]
                else {
                    unreachable!("apply stages the scope it removed");
                };
                let removed = removed.clone();
                let write = write_result(id, result);
                ApplyResult {
                    id: write.id,
                    revision: write.revision,
                    changed: write.changed,
                    removed,
                    reused: false,
                }
            },
        )
    }

    fn document_write(
        &mut self,
        id: &MoldId,
        fingerprint: Sha256Digest,
        idempotency_key: Option<&IdempotencyKey>,
        lease_token: Option<&str>,
        rebase: bool,
        operations: Vec<BatchOperation>,
    ) -> Result<WriteResult> {
        self.write(
            WriteRequest {
                caller: WriteCaller::Verb,
                project: id.project(),
                fingerprint,
                idempotency_key,
                lease_token,
                rebase,
                operations: operations.into_iter().map(StagedOp::Operation).collect(),
            },
            |result, _| write_result(id, result),
        )
    }
}

/// Map a one-mold kernel result to the verb's `WriteResult`.
pub(super) fn write_result(id: &MoldId, mut result: BatchResult) -> WriteResult {
    let write = result
        .writes
        .remove(&id.to_string())
        .expect("a document write touches its mold");
    WriteResult {
        id: id.to_string(),
        revision: write.revision,
        changed: write.changed,
        reused: false,
    }
}

fn document_fingerprint(
    request_kind: &str,
    id: &MoldId,
    payload: Value,
    base_revision: Revision,
    rebase: bool,
    lease_token: Option<&str>,
) -> Sha256Digest {
    idempotency_fingerprint(
        request_kind,
        &json!({
            "mold": id.to_string(), "payload": payload,
            "base_revision": base_revision, "rebase": rebase, "lease": lease_token,
        }),
    )
}

fn section_fingerprint(
    kind: OpKind,
    id: &MoldId,
    section: &SectionName,
    content: &str,
    base_revision: Option<Revision>,
    rebase: bool,
    lease_token: Option<&str>,
) -> Sha256Digest {
    idempotency_fingerprint(
        kind.core_event_type().unwrap(),
        &json!({
            "mold": id.to_string(),
            "section": section.as_str(),
            "content": content,
            "base_revision": base_revision,
            "rebase": rebase,
            "lease": lease_token,
        }),
    )
}
