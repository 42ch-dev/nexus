//! Parity and isolation tests for `nexus_spoke_adapter::narrative_module_packs`.
//!
//! Verifies the re-exported SPOKE 0.20.2 Narrative Module Pack and `OpenLoop`
//! helpers and confirms strict isolation from DF-77 `crate::pack`.

use nexus_spoke_adapter::narrative_module_packs::{
    is_open_loop_status_transition, narrative_pack_requirement, narrative_packs_from_manifest,
    transition_open_loop_status, validate_narrative_module, validate_open_loop,
    validate_open_loop_items, validate_slot_item, validate_slot_items, DyadicOpenLoop,
    NarrativeDeclaredPacks, NarrativeModule, NarrativePackId, NarrativeValidationContext, OpenLoop,
    OpenLoopRecord, OpenLoopStatus, SlotItemScope, Timestamp, DYADIC_PACK_VERSION,
    DYADIC_RESERVED_METADATA, NARRATIVE_PACK_IDS, NARRATIVE_PACK_INVENTORY,
    PARTICIPANT_PACK_VERSION, PARTICIPANT_RESERVED_METADATA, SHARED_PACK_VERSION,
    SHARED_RESERVED_METADATA,
};
use nexus_spoke_adapter::{pack, HostCapabilityManifest, SpokeRejectCode, SpokeResult};
use serde_json::json;

fn closed_at() -> Timestamp {
    Timestamp(
        spoke_schemas::timestamp::parse_strict("2026-12-31T00:00:00Z").expect("valid timestamp"),
    )
}

fn shared_open_loop_scope() -> SlotItemScope {
    SlotItemScope {
        holder_entry_id: "kb_world".to_owned(),
        module: NarrativeModule::Shared,
        slot: "storyworld.open_loop".to_owned(),
    }
}

fn dyadic_open_loop_scope() -> SlotItemScope {
    SlotItemScope {
        holder_entry_id: "kb_alice".to_owned(),
        module: NarrativeModule::Relational,
        slot: "relationship.open_loop".to_owned(),
    }
}

#[test]
fn pack_inventory_constants_match_spoke_020() {
    assert_eq!(
        NARRATIVE_PACK_IDS,
        [
            NarrativePackId::Participant,
            NarrativePackId::Dyadic,
            NarrativePackId::Shared,
        ]
    );
    assert_eq!(PARTICIPANT_PACK_VERSION, 1);
    assert_eq!(DYADIC_PACK_VERSION, 2);
    assert_eq!(SHARED_PACK_VERSION, 2);
    assert_eq!(
        PARTICIPANT_RESERVED_METADATA,
        ["pack_version", "psychometric_profile", "velocity_tier"]
    );
    assert_eq!(DYADIC_RESERVED_METADATA, ["pack_version"]);
    assert_eq!(SHARED_RESERVED_METADATA, ["pack_version"]);

    let inventory = &*NARRATIVE_PACK_INVENTORY;
    let mental_count = inventory.mental.identity.len()
        + inventory.mental.beliefs.len()
        + inventory.mental.attention.len()
        + inventory.mental.goals.len()
        + inventory.mental.intentions.len()
        + inventory.mental.emotions.len()
        + inventory.mental.dispositions.len()
        + inventory.mental.norms.len()
        + inventory.mental.constraints.len();
    assert_eq!(mental_count, 25);
    assert_eq!(inventory.dyadic.len(), 10);
    assert_eq!(inventory.shared.len(), 5);
}

#[test]
fn open_loop_validation_and_duplicate_rejection() {
    let valid_item = json!({
        "item_key": "loop_bridge",
        "origin": "product:storyworld",
        "status": "open",
        "scope_kind": { "ns": "nexus", "id": "world_1" },
        "statement": "Will the bridge survive the flood?"
    });
    assert!(validate_open_loop(&valid_item, &shared_open_loop_scope()).is_ok());
    assert!(validate_open_loop_items(&json!([&valid_item]), &shared_open_loop_scope()).is_ok());

    let duplicate = json!([valid_item.clone(), valid_item]);
    match validate_open_loop_items(&duplicate, &shared_open_loop_scope()) {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                reject.details.as_ref().and_then(|d| d.get("reason")),
                Some(&json!("duplicate_item_key"))
            );
        }
        SpokeResult::Ok(()) => panic!("duplicate item_key must reject"),
    }

    let invalid_closed = json!({
        "item_key": "loop_bad",
        "origin": "product:storyworld",
        "status": "open",
        "closed_at": "2026-12-31T00:00:00Z",
        "scope_kind": { "ns": "nexus", "id": "world_1" },
        "statement": "Open loop cannot have closed_at"
    });
    assert!(validate_open_loop(&invalid_closed, &shared_open_loop_scope()).is_reject());
}

#[test]
fn open_loop_one_way_transitions_for_shared_and_dyadic_records() {
    assert!(is_open_loop_status_transition("open", "resolved"));
    assert!(is_open_loop_status_transition("open", "cancelled"));
    assert!(is_open_loop_status_transition("open", "invalidated"));
    assert!(!is_open_loop_status_transition("open", "open"));
    assert!(!is_open_loop_status_transition("resolved", "open"));
    assert!(!is_open_loop_status_transition("cancelled", "resolved"));
    assert!(!is_open_loop_status_transition("open", "unknown_status"));

    let shared: OpenLoop = serde_json::from_value(json!({
        "item_key": "loop_1",
        "origin": "product:storyworld",
        "status": "open",
        "scope_kind": { "ns": "nexus", "id": "world_1" },
        "statement": "Will the lantern hold?"
    }))
    .expect("valid OpenLoop");

    let resolved = match transition_open_loop_status(&shared, "resolved", &closed_at()) {
        SpokeResult::Ok(updated) => updated,
        SpokeResult::Reject(reject) => panic!("expected ok transition: {reject:?}"),
    };
    assert_eq!(shared.status, OpenLoopStatus::Open, "input must not mutate");
    assert_eq!(resolved.status, OpenLoopStatus::Resolved);
    assert!(resolved.closed_at.is_some());

    match transition_open_loop_status(&resolved, "open", &closed_at()) {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidStatusTransition);
        }
        SpokeResult::Ok(_) => panic!("reopening a resolved loop must reject"),
    }

    let dyadic: DyadicOpenLoop = serde_json::from_value(json!({
        "item_key": "loop_d1",
        "counterparty_entry_id": "kb_bob",
        "origin": "product:relationship",
        "status": "open",
        "scope_kind": { "ns": "nexus", "id": "pair_1" },
        "statement": "Will they keep the promise?"
    }))
    .expect("valid DyadicOpenLoop");

    let cancelled = match transition_open_loop_status(&dyadic, "cancelled", &closed_at()) {
        SpokeResult::Ok(updated) => updated,
        SpokeResult::Reject(reject) => panic!("expected ok dyadic transition: {reject:?}"),
    };
    assert_eq!(OpenLoopRecord::status(&dyadic), OpenLoopStatus::Open);
    assert_eq!(
        OpenLoopRecord::status(&cancelled),
        OpenLoopStatus::Cancelled
    );
    assert_eq!(cancelled.counterparty_entry_id.as_str(), "kb_bob");
}

#[test]
fn slot_item_and_narrative_module_validation_and_requirements() {
    let slot_item = json!({
        "item_key": "trust_1",
        "counterparty_entry_id": "kb_bob",
        "origin": "product:relationship",
        "extensions": { "nexus": { "note": "kept" } }
    });
    assert!(validate_slot_item(&slot_item, &dyadic_open_loop_scope()).is_ok());
    assert!(validate_slot_items(&json!([slot_item]), &dyadic_open_loop_scope()).is_ok());

    let module_value = json!({
        "pack_version": 2,
        "relationship.open_loop": [
            {
                "item_key": "loop_rel",
                "counterparty_entry_id": "kb_bob",
                "origin": "product:relationship",
                "status": "open",
                "scope_kind": { "ns": "nexus", "id": "pair_1" },
                "statement": "Unresolved truce."
            }
        ]
    });
    let context = NarrativeValidationContext {
        holder_entry_id: "kb_alice".to_owned(),
        module: NarrativeModule::Relational,
        declared_packs: NarrativeDeclaredPacks {
            participant: vec![],
            dyadic: vec![2],
            shared: vec![],
        },
    };
    let partition = match validate_narrative_module(&module_value, &context) {
        SpokeResult::Ok(partition) => partition,
        SpokeResult::Reject(reject) => panic!("expected valid dyadic module: {reject:?}"),
    };
    assert_eq!(partition.pack, NarrativePackId::Dyadic);
    assert_eq!(partition.containers.len(), 1);
    assert_eq!(partition.containers[0].pack_version, Some(2));

    let entry = json!({
        "modules": {
            "relational": module_value
        }
    });
    assert_eq!(
        narrative_pack_requirement(&entry),
        vec![(NarrativePackId::Dyadic, 2)]
    );
}

#[test]
fn manifest_packs_extraction_and_duplicate_extension_refusal() {
    let manifest: HostCapabilityManifest = serde_json::from_value(json!({
        "schema_version": 1,
        "host_id": "host-1",
        "roles": ["data-store"],
        "capabilities": ["spoke-baseline"],
        "namespaces": ["nexus"],
        "module_packs": {
            "participant": [1],
            "dyadic": [2],
            "shared": [2]
        },
        "extensions": {}
    }))
    .expect("valid manifest");
    let declared = match narrative_packs_from_manifest(&manifest) {
        SpokeResult::Ok(packs) => packs,
        SpokeResult::Reject(reject) => panic!("expected valid module_packs: {reject:?}"),
    };
    assert_eq!(declared.participant, vec![1]);
    assert_eq!(declared.dyadic, vec![2]);
    assert_eq!(declared.shared, vec![2]);

    let duplicated: HostCapabilityManifest = serde_json::from_value(json!({
        "schema_version": 1,
        "host_id": "host-1",
        "roles": ["data-store"],
        "capabilities": ["spoke-baseline"],
        "namespaces": ["nexus"],
        "extensions": {
            "nexus": {
                "packs": { "dyadic": [2] }
            }
        }
    }))
    .expect("valid manifest with extension restatement");
    match narrative_packs_from_manifest(&duplicated) {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                reject.details.as_ref().and_then(|d| d.get("reason")),
                Some(&json!("duplicate_module_packs"))
            );
        }
        SpokeResult::Ok(_) => panic!("extensions restatement of module_packs must reject"),
    }
}

#[test]
fn isolated_from_df77_lore_bundle_pack_module() {
    // DF-77 `crate::pack` parses lore transport envelopes (`modules.pack`).
    let envelope = json!({
        "modules": {
            "pack": {
                "title": "Demo Lore Pack",
                "version": "1.0.0",
                "creator": "tester"
            }
        },
        "entries": [],
        "relations": []
    });
    let parsed = pack::parse_pack(&envelope).expect("DF-77 lore pack parses");
    assert_eq!(parsed.pack_metadata.title, "Demo Lore Pack");
    assert!(parsed.entries.is_empty());

    // Passing a DF-77 lore bundle envelope to the Narrative Module validator
    // yields no Narrative Pack requirement — the two surfaces stay disjoint.
    assert_eq!(narrative_pack_requirement(&envelope), vec![]);
}
