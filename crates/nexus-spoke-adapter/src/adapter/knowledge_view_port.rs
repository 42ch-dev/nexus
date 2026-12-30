// contract — docs/specs/architecture/spoke-adapter-architecture.md.
// contract — docs/specs/architecture/holder-governance.md §4.1–§4.2.
//! Optional SPOKE `KnowledgeViewPort` and `KnowledgeHydrationPort` impls for
//! [`NexusAdapter`].
//!
//! # Conceptual separation
//!
//! These standalone optional ports implement SPOKE 0.20's progressive
//! disclosure model (`L0` card summary, `L1` section outline with pinned
//! revision/byte-range/digest handles, and `L2` pinned-span hydration). They
//! are **completely independent** from `nexus-core`'s `ActorKnowledgeView`
//! (the actor-facing admitted read-only snapshot).
//!
//! Neither port widens `BaselinePorts` or `FullPorts`. The
//! `spoke-knowledge-view` capability is **not** advertised in
//! `LOCAL_CAPABILITIES`, and there is **no** remote `knowledge.hydrate`
//! Connect operation in this host.
//!
//! # Pure Rust SHA-256
//!
//! `sha256_hex` implements FIPS 180-4 SHA-256 directly in Rust (following the
//! same self-contained pattern as `crates/nexus-local-db/src/file_lock.rs`) so
//! digest generation and verification require no new crate dependencies or
//! manifest changes.

use super::NexusAdapter;
use crate::conversion::knowledge_entry::block_type_to_entry_type;
use crate::{
    HydrationHandle, KnowledgeHydrateSpan, KnowledgeHydrationPort, KnowledgeViewPort,
    KnowledgeViewSection, KnowledgeViewSectionByteRange, KnowledgeViewSectionCatalog,
    KnowledgeViewSectionDigest, Principal, Scope, SpokeReject, SpokeRejectCode, SpokeResult,
    KNOWLEDGE_VIEW_CAPABILITY,
};
use async_trait::async_trait;
use nexus_knowledge::world_kb::knowledge_entry::{KnowledgeEntryBody, KnowledgeOwnerRef};
use serde_json::{json, Map, Value};
use spoke_operations::assert_revision_match;

/// Compute the lowercase hexadecimal FIPS 180-4 SHA-256 digest of `bytes`.
///
/// Self-contained pure Rust implementation (matches the zero-dep pattern in
/// `crates/nexus-local-db/src/file_lock.rs`).
#[must_use]
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5,
        0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
        0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3,
        0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
        0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc,
        0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
        0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
        0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
        0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13,
        0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
        0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3,
        0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
        0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5,
        0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208,
        0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
    ];
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut data = Vec::with_capacity(bytes.len() + 72);
    data.extend_from_slice(bytes);
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    for chunk in data.as_chunks::<64>().0 {
        let mut schedule = [0u32; 64];
        for (slot, word) in schedule.iter_mut().take(16).zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word);
        }
        for round in 16..64 {
            let w15 = schedule[round - 15];
            let w2 = schedule[round - 2];
            let sigma0 = w15.rotate_right(7) ^ w15.rotate_right(18) ^ (w15 >> 3);
            let sigma1 = w2.rotate_right(17) ^ w2.rotate_right(19) ^ (w2 >> 10);
            schedule[round] = schedule[round - 16]
                .wrapping_add(sigma0)
                .wrapping_add(schedule[round - 7])
                .wrapping_add(sigma1);
        }

        let [mut s0, mut s1, mut s2, mut s3, mut s4, mut s5, mut s6, mut s7] = state;
        for (round_k, round_w) in K.iter().zip(schedule.iter()) {
            let upper = s4.rotate_right(6) ^ s4.rotate_right(11) ^ s4.rotate_right(25);
            let choose = (s4 & s5) ^ ((!s4) & s6);
            let temp1 = s7
                .wrapping_add(upper)
                .wrapping_add(choose)
                .wrapping_add(*round_k)
                .wrapping_add(*round_w);
            let lower = s0.rotate_right(2) ^ s0.rotate_right(13) ^ s0.rotate_right(22);
            let majority = (s0 & s1) ^ (s0 & s2) ^ (s1 & s2);
            let temp2 = lower.wrapping_add(majority);

            (s7, s6, s5, s4, s3, s2, s1, s0) = (
                s6,
                s5,
                s4,
                s3.wrapping_add(temp1),
                s2,
                s1,
                s0,
                temp1.wrapping_add(temp2),
            );
        }

        for (slot, addend) in state.iter_mut().zip([s0, s1, s2, s3, s4, s5, s6, s7]) {
            *slot = slot.wrapping_add(addend);
        }
    }

    let mut out = String::with_capacity(64);
    for word in state {
        for byte in word.to_be_bytes() {
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

/// Serialize a JSON value canonically: compact (no insignificant whitespace)
/// with object keys sorted lexicographically by Unicode scalar value.
///
/// Sorting explicitly guarantees identical output regardless of whether
/// `serde_json/preserve_order` is unified elsewhere in the workspace graph.
#[must_use]
pub(crate) fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical_json(value, &mut out);
    out
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(num) => out.push_str(&num.to_string()),
        Value::String(s) => {
            if let Ok(encoded) = serde_json::to_string(s) {
                out.push_str(&encoded);
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, v)| (k.as_str(), v)).collect();
            entries.sort_unstable_by_key(|(k, _)| *k);
            out.push('{');
            for (index, (key, val)) in entries.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if let Ok(encoded_key) = serde_json::to_string(key) {
                    out.push_str(&encoded_key);
                }
                out.push(':');
                write_canonical_json(val, out);
            }
            out.push('}');
        }
    }
}

/// Build the deterministic [`KnowledgeViewSectionCatalog`] from a stored
/// entry body.
///
/// Projects present fields in the fixed outline order `summary`, `tags`,
/// `attributes`, `state` with contiguous half-open UTF-8 `byte_range` values
/// starting at `0` and lowercase `sha256` section digests. Structured sections
/// (`tags`, `attributes`, `state`) use [`canonical_json`] so byte ranges and
/// digests stay invariant across runs.
#[must_use]
pub fn build_section_catalog(
    entry_id: &str,
    revision: u64,
    body: Option<&KnowledgeEntryBody>,
) -> KnowledgeViewSectionCatalog {
    let mut sections = Vec::new();
    let mut offset: i64 = 0;

    if let Some(body) = body {
        let mut push_section = |section_id: &str, label: &str, text: String| {
            let byte_size = i64::try_from(text.len()).unwrap_or(i64::MAX);
            let start = offset;
            let end = offset.saturating_add(byte_size);
            offset = end;
            let digest = KnowledgeViewSectionDigest {
                algorithm: "sha256".to_string(),
                value: sha256_hex(text.as_bytes()),
            };
            sections.push(KnowledgeViewSection {
                section_id: section_id.to_string(),
                label: label.to_string(),
                text,
                byte_range: Some(KnowledgeViewSectionByteRange { start, end }),
                digest: Some(digest),
            });
        };

        if let Some(summary) = body.summary.as_deref() {
            push_section("summary", "Summary", summary.to_string());
        }
        if let Some(tags) = body.tags.as_deref().filter(|items| !items.is_empty()) {
            let tag_values = Value::Array(tags.iter().cloned().map(Value::String).collect());
            push_section("tags", "Tags", canonical_json(&tag_values));
        }
        if let Some(attributes) = body.attributes.as_ref().filter(|v| !v.is_null()) {
            push_section("attributes", "Attributes", canonical_json(attributes));
        }
        if let Some(state) = body.state.as_ref().filter(|v| !v.is_null()) {
            push_section("state", "State", canonical_json(state));
        }
    }

    KnowledgeViewSectionCatalog {
        entry_id: entry_id.to_string(),
        revision,
        sections,
    }
}

fn reject<T>(code: SpokeRejectCode, message: impl Into<String>, details: Value) -> SpokeResult<T> {
    let details_map = match details {
        Value::Object(map) => Some(map),
        other => {
            let mut map = Map::new();
            map.insert("detail".to_string(), other);
            Some(map)
        }
    };
    SpokeResult::Reject(SpokeReject {
        code,
        message: message.into(),
        details: details_map,
    })
}

#[async_trait]
impl KnowledgeViewPort for NexusAdapter<'_> {
    /// Return the provider section catalog for one admitted `(entry_id, revision)`.
    ///
    /// Fails closed when:
    /// - the adapter has no bound read scope (`NexusAdapter::new_host` ->
    ///   `InternalError` with `read_scope_missing: true`),
    /// - the entry is absent or hidden from the bound selection (both return
    ///   `KnowledgeEntryNotFound` with no existence distinction),
    /// - the stored row lacks a concrete `revision` (`InvalidInput`), or
    /// - the stored `revision` does not match the pinned `revision`
    ///   (`assert_revision_match` -> `RevisionConflict` / `StoredRevisionStale`).
    async fn get_knowledge_view_section_catalog(
        &self,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        let _selection = match self.require_read_scope("get_knowledge_view_section_catalog") {
            Ok(selection) => selection,
            Err(r) => return SpokeResult::Reject(r),
        };
        let record = match self.load_admitted_entry(entry_id).await {
            Ok(Some(record)) => record,
            Ok(None) => {
                return reject(
                    SpokeRejectCode::KnowledgeEntryNotFound,
                    format!("KnowledgeEntry not found: {entry_id}"),
                    json!({ "entry_id": entry_id }),
                );
            }
            Err(err) => {
                return reject(
                    SpokeRejectCode::InternalError,
                    format!("storage error on section catalog read: {err}"),
                    json!({ "entry_id": entry_id }),
                );
            }
        };
        let Some(stored_revision) = record.revision else {
            return reject(
                SpokeRejectCode::InvalidInput,
                "knowledge view candidate requires a concrete revision",
                json!({
                    "entry_id": entry_id,
                    "field": "revision",
                    "capability": KNOWLEDGE_VIEW_CAPABILITY,
                }),
            );
        };
        if let SpokeResult::Reject(r) = assert_revision_match(revision, stored_revision) {
            return SpokeResult::Reject(r);
        }
        SpokeResult::Ok(build_section_catalog(
            &record.entry_id,
            stored_revision,
            record.body.as_ref(),
        ))
    }
}

#[async_trait]
impl KnowledgeHydrationPort for NexusAdapter<'_> {
    /// Serve one pinned section span inside the bound read selection.
    ///
    /// Enforcement order (durable §4.1/§4.2):
    /// 1. Require a bound read scope (`new_host` fails closed with
    ///    `read_scope_missing: true`).
    /// 2. Refuse any wire `Scope.viewpoint` that does not match the bound
    ///    resolved holder.
    /// 3. Require `scope.scope_id` (world container) in `selection.containers()`.
    /// 4. Pre-filter against `scope.entry_ids` when supplied.
    /// 5. Load the entry through `load_admitted_entry` (hidden and absent both
    ///    yield `Ok(None)` without leaking existence).
    /// 6. Verify record owner narrowing equals `KnowledgeOwnerRef::world(&scope.scope_id)`
    ///    to block cross-world or cross-container-kind narrowing.
    /// 7. Verify `scope.entry_types` when supplied.
    /// 8. Require exact `revision` match (missing or stale yields `Ok(None)`
    ///    without returning bytes).
    /// 9. Locate the requested `section_id` and reject mismatched `byte_range`
    ///    claims with `InvalidPacketInput`.
    /// 10. Return `KnowledgeHydrateSpan` with exact handle echo; upstream
    ///     `hydrate_knowledge` validates `handle`, `byte_size`, and SHA-256
    ///     `digest`.
    async fn read_knowledge_hydration_span(
        &self,
        _principal: &Principal,
        scope: &Scope,
        handle: &HydrationHandle,
    ) -> SpokeResult<Option<KnowledgeHydrateSpan>> {
        let selection = match self.require_read_scope("read_knowledge_hydration_span") {
            Ok(selection) => selection,
            Err(r) => return SpokeResult::Reject(r),
        };
        if let Err(r) = self.refuse_foreign_scope_viewpoint(scope) {
            return SpokeResult::Reject(r);
        }

        let world_owner = KnowledgeOwnerRef::world(scope.scope_id.as_str());
        if !selection.containers().contains(&world_owner) {
            return SpokeResult::Ok(None);
        }
        if let Some(entry_ids) = scope.entry_ids.as_ref() {
            if !entry_ids.iter().any(|id| id == &handle.entry_id) {
                return SpokeResult::Ok(None);
            }
        }

        let record = match self.load_admitted_entry(&handle.entry_id).await {
            Ok(Some(record)) => record,
            Ok(None) => return SpokeResult::Ok(None),
            Err(err) => {
                return reject(
                    SpokeRejectCode::InternalError,
                    format!("storage error on hydration read: {err}"),
                    json!({ "entry_id": handle.entry_id }),
                );
            }
        };

        if record.owner != world_owner {
            return SpokeResult::Ok(None);
        }
        if let Some(entry_types) = scope.entry_types.as_ref() {
            let entry_type = block_type_to_entry_type(record.block_type);
            if !entry_types.iter().any(|allowed| allowed == &entry_type) {
                return SpokeResult::Ok(None);
            }
        }

        let Some(stored_revision) = record.revision else {
            return SpokeResult::Ok(None);
        };
        if stored_revision != handle.revision {
            return SpokeResult::Ok(None);
        }

        let catalog =
            build_section_catalog(&record.entry_id, stored_revision, record.body.as_ref());
        let Some(section) = catalog
            .sections
            .into_iter()
            .find(|s| s.section_id == *handle.section_id)
        else {
            return SpokeResult::Ok(None);
        };

        if let Some(requested_range) = handle.byte_range.as_ref() {
            let matches = section.byte_range.as_ref().is_some_and(|actual| {
                actual.start == requested_range.start && actual.end == requested_range.end
            });
            if !matches {
                return reject(
                    SpokeRejectCode::InvalidPacketInput,
                    "hydration handle byte_range does not match the pinned section range",
                    json!({
                        "entry_id": handle.entry_id,
                        "section_id": handle.section_id.as_str(),
                        "field": "byte_range",
                        "capability": KNOWLEDGE_VIEW_CAPABILITY,
                    }),
                );
            }
        }

        SpokeResult::Ok(Some(KnowledgeHydrateSpan {
            handle: handle.clone(),
            text: section.text,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn canonical_json_sorts_nested_keys_and_omits_whitespace() {
        let a = json!({ "z": 1, "a": { "d": true, "b": [3, 2, 1] } });
        let b = json!({ "a": { "b": [3, 2, 1], "d": true }, "z": 1 });
        let encoded_a = canonical_json(&a);
        let encoded_b = canonical_json(&b);
        assert_eq!(encoded_a, encoded_b);
        assert_eq!(encoded_a, r#"{"a":{"b":[3,2,1],"d":true},"z":1}"#);
    }

    #[test]
    fn build_section_catalog_emits_contiguous_ranges_in_fixed_order() {
        let body = KnowledgeEntryBody {
            summary: Some("Ada summary 🙂".to_string()),
            tags: Some(vec!["hero".to_string(), "arc1".to_string()]),
            attributes: Some(json!({ "z": 2, "a": 1 })),
            state: Some(json!({ "hp": 100 })),
            computable: Some(true),
        };
        let catalog = build_section_catalog("kb_1", 4, Some(&body));
        assert_eq!(catalog.entry_id, "kb_1");
        assert_eq!(catalog.revision, 4);
        let ids: Vec<&str> = catalog
            .sections
            .iter()
            .map(|s| s.section_id.as_str())
            .collect();
        assert_eq!(ids, vec!["summary", "tags", "attributes", "state"]);

        let mut expected_start = 0i64;
        for section in &catalog.sections {
            let range = section.byte_range.as_ref().expect("range present");
            let len = i64::try_from(section.text.len()).expect("len fits i64");
            assert_eq!(range.start, expected_start);
            assert_eq!(range.end, expected_start + len);
            expected_start = range.end;
            let digest = section.digest.as_ref().expect("digest present");
            assert_eq!(digest.algorithm, "sha256");
            assert_eq!(digest.value, sha256_hex(section.text.as_bytes()));
        }
        assert_eq!(catalog.sections[2].text, r#"{"a":1,"z":2}"#);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn admits_record_rejects_unknown_disclosure_vocabulary() {
        use nexus_contracts::BlockType;
        use nexus_knowledge::world_kb::{KnowledgeEntryRecord, KnowledgeReadScope};

        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("test.db");
        let pool = nexus_local_db::open_pool(&db_path).await.expect("pool");
        nexus_local_db::run_migrations(&pool)
            .await
            .expect("migrations");

        let adapter = NexusAdapter::new(
            pool,
            KnowledgeReadScope::creator_management(
                vec![KnowledgeOwnerRef::world("wld_disc")],
                vec!["hld_known".to_string()],
            ),
        );
        let mut record = KnowledgeEntryRecord::new("wld_disc", BlockType::Item, "UnknownDisc");
        record.holder_entry_id = Some("hld_known".to_string());
        record.disclosure = Some("unrecognized-vocabulary".to_string());
        assert!(
            !adapter.admits_record(&record),
            "unknown disclosure vocabulary must never be admitted"
        );
    }
}
