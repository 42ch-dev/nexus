// contract — docs/specs/architecture/spoke-adapter-architecture.md.
// contract — docs/specs/architecture/holder-governance.md §4.1–§4.2.
//! Progressive knowledge view (L0/L1/L2), tamper refusal, hard isolation blind
//! tests, and deterministic byte-baseline measurements for `NexusAdapter`'s
//! optional `KnowledgeViewPort` and `KnowledgeHydrationPort` implementations.

use nexus_contracts::BlockType;
use nexus_knowledge::world_kb::knowledge_entry::{
    KnowledgeEntryBody, KnowledgeEntryRecord, KnowledgeOwnerRef, DISCLOSURE_OWNER_PRIVATE,
};
use nexus_knowledge::world_kb::store::KbStore;
use nexus_knowledge::world_kb::KnowledgeReadScope;
use nexus_local_db::kb_store::SqliteKbStore;
use nexus_local_db::{
    begin_immediate, ensure_character_holder_in_tx, ensure_creator_holder_in_tx,
    ensure_creator_row, open_pool, run_migrations,
};
use nexus_spoke_adapter::conversion::knowledge_record_to_spoke;
use nexus_spoke_adapter::ops::build_assemble_packet_with_exclusion;
use nexus_spoke_adapter::{
    hydrate_knowledge, project_knowledge_view_entry, validate_knowledge_view_request,
    AssembleCapabilities, AssembleExclusionPair, AssembleExclusionPairEntryId, HydrationHandle,
    KnowledgeEntryForAssemble, KnowledgeViewLayer, KnowledgeViewPort, KnowledgeViewRequest,
    NexusAdapter, Principal, Scope, SpokeRejectCode, SpokeResult,
};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use std::collections::HashMap;
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    pool: SqlitePool,
    creator_a_holder: String,
    creator_b_holder: String,
    character_a_holder: String,
    character_b_holder: String,
}

struct EntrySpec<'a> {
    world_id: &'a str,
    entry_id: &'a str,
    canonical_name: &'a str,
    block_type: BlockType,
    revision: Option<u64>,
    holder_entry_id: Option<&'a str>,
    disclosure: Option<&'a str>,
    body: KnowledgeEntryBody,
}

fn percent(part: usize, whole: usize) -> f64 {
    let p = f64::from(u32::try_from(part).expect("byte count fits u32"));
    let w = f64::from(u32::try_from(whole).expect("byte count fits u32"));
    (p / w) * 100.0
}

async fn setup_fixture() -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let pool = open_pool(&dir.path().join("test.db")).await.expect("pool");
    run_migrations(&pool).await.expect("migrations");

    ensure_creator_row(&pool, "ctr_a", "Creator A")
        .await
        .expect("creator a");
    ensure_creator_row(&pool, "ctr_b", "Creator B")
        .await
        .expect("creator b");

    for (world_id, creator_id, title, slug) in [
        ("wld_a", "ctr_a", "World A", "world-a"),
        ("wld_b", "ctr_b", "World B", "world-b"),
    ] {
        sqlx::query(
            "INSERT INTO narrative_worlds \
             (world_id, workspace_id, owner_creator_id, title, slug, status, visibility, \
              time_policy, root_fork_branch_id, current_timeline_head_id, metadata_json) \
             VALUES (?, 'ws', ?, ?, ?, 'active', 'private', 'linear', NULL, NULL, '{}')",
        )
        .bind(world_id)
        .bind(creator_id)
        .bind(title)
        .bind(slug)
        .execute(&pool)
        .await
        .expect("seed world");
    }

    for (character_id, creator_id, display_name) in [
        (
            "chr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "ctr_a",
            "Character A",
        ),
        (
            "chr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "ctr_a",
            "Character B",
        ),
    ] {
        sqlx::query(
            "INSERT INTO characters \
             (character_id, owner_creator_id, display_name, status, image_uri, persona_json, \
              created_at, updated_at) \
             VALUES (?, ?, ?, 'active', NULL, '{}', '2026-08-01T00:00:00Z', '2026-08-01T00:00:00Z')",
        )
        .bind(character_id)
        .bind(creator_id)
        .bind(display_name)
        .execute(&pool)
        .await
        .expect("seed character");
    }

    let mut tx = begin_immediate(&pool).await.expect("begin tx");
    let primary_creator_holder = ensure_creator_holder_in_tx(&mut tx, "ctr_a")
        .await
        .expect("holder ctr_a");
    let rival_creator_holder = ensure_creator_holder_in_tx(&mut tx, "ctr_b")
        .await
        .expect("holder ctr_b");
    let alice_holder =
        ensure_character_holder_in_tx(&mut tx, "chr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .await
            .expect("holder chr_a");
    let bob_holder = ensure_character_holder_in_tx(&mut tx, "chr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        .await
        .expect("holder chr_b");
    tx.commit().await.expect("commit holders");

    Fixture {
        _dir: dir,
        pool,
        creator_a_holder: primary_creator_holder,
        creator_b_holder: rival_creator_holder,
        character_a_holder: alice_holder,
        character_b_holder: bob_holder,
    }
}

async fn insert_entry(pool: &SqlitePool, spec: EntrySpec<'_>) -> KnowledgeEntryRecord {
    let mut record = KnowledgeEntryRecord::new(spec.world_id, spec.block_type, spec.canonical_name);
    record.entry_id = spec.entry_id.to_string();
    record.revision = spec.revision;
    record.holder_entry_id = spec.holder_entry_id.map(ToString::to_string);
    record.disclosure = spec.disclosure.map(ToString::to_string);
    record.body = Some(spec.body);

    let store = SqliteKbStore::new(pool.clone());
    store
        .insert_knowledge_entry(record.clone())
        .await
        .expect("insert entry");

    // `insert_knowledge_entry` stores concrete revisions directly; only clear
    // to NULL when exercising revisionless fail-closed rows.
    if spec.revision.is_none() {
        sqlx::query("UPDATE kb_key_blocks SET revision = NULL WHERE key_block_id = ?")
            .bind(spec.entry_id)
            .execute(pool)
            .await
            .expect("clear revision");
    }
    record
}

fn principal(id: &str) -> Principal {
    Principal {
        display_name: None,
        extensions: HashMap::new(),
        principal_id: id.try_into().expect("principal id"),
    }
}

fn scope(
    scope_id: &str,
    viewpoint: Option<&str>,
    entry_ids: Option<&[&str]>,
    entry_types: Option<&[&str]>,
) -> Scope {
    Scope {
        cognition: None,
        entry_ids: entry_ids.map(|ids| ids.iter().map(|s| (*s).to_string()).collect()),
        entry_types: entry_types.map(|ts| ts.iter().map(|s| (*s).to_string()).collect()),
        extensions: None,
        fork_id: None,
        scope_id: scope_id.into(),
        source_id: None,
        timeline_event_ids: None,
        timeline_scale: None,
        viewpoint: viewpoint.map(|v| v.parse().expect("valid viewpoint")),
    }
}

fn sample_body(label: &str) -> KnowledgeEntryBody {
    KnowledgeEntryBody {
        summary: Some(format!(
            "{label} serves as an archival anchor covering treaty terms, lineage obligations, \
             and border patrols across the northern reach."
        )),
        tags: Some(vec![
            "archival".to_string(),
            "treaty".to_string(),
            "north-reach".to_string(),
        ]),
        attributes: Some(json!({
            "allegiance": "House Vance",
            "founded_year": 412,
            "region": "Northern Reach",
            "tier": "major"
        })),
        state: Some(json!({
            "alert_level": "guarded",
            "garrison_strength": 180,
            "supply_days": 42
        })),
        computable: None,
    }
}

fn summary_handle(entry_id: &str, rev: u64, body_text: &str) -> Value {
    json!({
        "entry_id": entry_id,
        "revision": rev,
        "section_id": "summary",
        "label": "Summary",
        "byte_size": body_text.len(),
    })
}

fn handle_to_value(handle: &HydrationHandle) -> Value {
    serde_json::to_value(handle).expect("handle serializes")
}

fn assert_invalid_packet_field<T: std::fmt::Debug>(result: SpokeResult<T>, expected_field: &str) {
    match result {
        SpokeResult::Reject(r) => {
            assert_eq!(r.code, SpokeRejectCode::InvalidPacketInput, "got {r:?}");
            assert_eq!(
                r.details
                    .as_ref()
                    .and_then(|d| d.get("field"))
                    .and_then(Value::as_str),
                Some(expected_field),
                "got {r:?}"
            );
        }
        SpokeResult::Ok(_) => panic!("expected InvalidPacketInput on field {expected_field}"),
    }
}

fn assert_read_scope_missing<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) {
    match result {
        SpokeResult::Reject(r) => {
            assert_eq!(
                r.code,
                SpokeRejectCode::InternalError,
                "{context}: got {r:?}"
            );
            assert_eq!(
                r.details
                    .as_ref()
                    .and_then(|d| d.get("read_scope_missing"))
                    .and_then(Value::as_bool),
                Some(true),
                "{context}: missing marker in {r:?}"
            );
        }
        SpokeResult::Ok(_) => panic!("{context}: new_host must fail closed"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn progressive_l0_l1_l2_flow_projects_and_hydrates_verified_spans() {
    let fx = setup_fixture().await;
    let body = sample_body("Citadel Charter");
    let record = insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_a",
            entry_id: "kb_charter",
            canonical_name: "Citadel Charter",
            block_type: BlockType::InfoPoint,
            revision: Some(3),
            holder_entry_id: None,
            disclosure: None,
            body: body.clone(),
        },
    )
    .await;

    let adapter = NexusAdapter::new(
        fx.pool.clone(),
        KnowledgeReadScope::creator_management(
            vec![KnowledgeOwnerRef::world("wld_a")],
            vec![fx.creator_a_holder.clone()],
        ),
    );
    let spoke_entry = knowledge_record_to_spoke(&record);

    let catalog = match adapter
        .get_knowledge_view_section_catalog("kb_charter", 3)
        .await
    {
        SpokeResult::Ok(c) => c,
        SpokeResult::Reject(r) => panic!("catalog should succeed: {r:?}"),
    };
    let section_ids: Vec<&str> = catalog
        .sections
        .iter()
        .map(|s| s.section_id.as_str())
        .collect();
    assert_eq!(section_ids, vec!["summary", "tags", "attributes", "state"]);

    let l0_req = match validate_knowledge_view_request(&KnowledgeViewRequest {
        layers: vec![KnowledgeViewLayer::L0],
    }) {
        SpokeResult::Ok(req) => req,
        SpokeResult::Reject(r) => panic!("l0 request valid: {r:?}"),
    };
    let l0_view = match project_knowledge_view_entry(&spoke_entry, &l0_req, &catalog) {
        SpokeResult::Ok(v) => v,
        SpokeResult::Reject(r) => panic!("l0 projection valid: {r:?}"),
    };
    assert!(l0_view.outline.is_none());
    assert_eq!(l0_view.summary, body.summary);

    let l1_req = match validate_knowledge_view_request(&KnowledgeViewRequest {
        layers: vec![KnowledgeViewLayer::L0, KnowledgeViewLayer::L1],
    }) {
        SpokeResult::Ok(req) => req,
        SpokeResult::Reject(r) => panic!("l1 request valid: {r:?}"),
    };
    let l1_view = match project_knowledge_view_entry(&spoke_entry, &l1_req, &catalog) {
        SpokeResult::Ok(v) => v,
        SpokeResult::Reject(r) => panic!("l1 projection valid: {r:?}"),
    };
    let outline = l1_view.outline.expect("l1 outline present");
    assert_eq!(outline.len(), 4);

    let request = json!({
        "handles": [handle_to_value(&outline[0]), handle_to_value(&outline[3])]
    });
    let hydrated = match hydrate_knowledge(
        &adapter,
        &principal("ctr_a"),
        &scope("wld_a", None, None, None),
        &request,
    )
    .await
    {
        SpokeResult::Ok(resp) => resp,
        SpokeResult::Reject(r) => panic!("hydrate should succeed: {r:?}"),
    };
    assert_eq!(hydrated.spans.len(), 2);
    assert_eq!(hydrated.spans[0].handle.section_id.as_str(), "summary");
    assert_eq!(
        Some(hydrated.spans[0].text.as_str()),
        body.summary.as_deref()
    );
    assert_eq!(hydrated.spans[1].handle.section_id.as_str(), "state");
    assert!(hydrated.spans[1]
        .text
        .contains("\"alert_level\":\"guarded\""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tamper_and_revision_checks_fail_closed() {
    let fx = setup_fixture().await;
    insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_a",
            entry_id: "kb_tamper",
            canonical_name: "Tamper Target",
            block_type: BlockType::Item,
            revision: Some(5),
            holder_entry_id: None,
            disclosure: None,
            body: sample_body("Tamper Target"),
        },
    )
    .await;
    insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_a",
            entry_id: "kb_no_rev",
            canonical_name: "No Revision",
            block_type: BlockType::Item,
            revision: None,
            holder_entry_id: None,
            disclosure: None,
            body: sample_body("No Revision"),
        },
    )
    .await;

    let adapter = NexusAdapter::new(
        fx.pool.clone(),
        KnowledgeReadScope::creator_management(vec![KnowledgeOwnerRef::world("wld_a")], Vec::new()),
    );
    let catalog = match adapter
        .get_knowledge_view_section_catalog("kb_tamper", 5)
        .await
    {
        SpokeResult::Ok(c) => c,
        SpokeResult::Reject(r) => panic!("catalog ok: {r:?}"),
    };
    let section = &catalog.sections[0];
    let range = section.byte_range.as_ref().expect("range");
    let digest = section.digest.as_ref().expect("digest");
    let base_handle = json!({
        "entry_id": "kb_tamper",
        "revision": 5,
        "section_id": section.section_id,
        "label": section.label,
        "byte_size": section.text.len(),
        "byte_range": { "start": range.start, "end": range.end },
        "digest": { "algorithm": digest.algorithm, "value": digest.value },
    });

    verify_tampered_handles(
        &adapter,
        &base_handle,
        range.start,
        range.end,
        section.text.len(),
    )
    .await;
    verify_stale_and_missing_revisions(&adapter, base_handle).await;
}

async fn verify_tampered_handles(
    adapter: &NexusAdapter<'_>,
    base_handle: &Value,
    start: i64,
    end: i64,
    text_len: usize,
) {
    let wld = scope("wld_a", None, None, None);
    let caller = principal("ctr_a");

    let mut bad_digest = base_handle.clone();
    bad_digest["digest"]["value"] = json!("0".repeat(64));
    assert_invalid_packet_field(
        hydrate_knowledge(adapter, &caller, &wld, &json!({ "handles": [bad_digest] })).await,
        "digest",
    );

    let wrong_len = text_len + 1;
    let mut bad_range_size = base_handle.clone();
    bad_range_size["byte_size"] = json!(wrong_len);
    bad_range_size["byte_range"] = json!({
        "start": start,
        "end": start + i64::try_from(wrong_len).expect("len fits i64"),
    });
    bad_range_size
        .as_object_mut()
        .expect("obj")
        .remove("digest");
    assert_invalid_packet_field(
        hydrate_knowledge(
            adapter,
            &caller,
            &wld,
            &json!({ "handles": [bad_range_size] }),
        )
        .await,
        "byte_range",
    );

    let mut bad_size_only = base_handle.clone();
    bad_size_only["byte_size"] = json!(wrong_len);
    bad_size_only
        .as_object_mut()
        .expect("obj")
        .remove("byte_range");
    bad_size_only.as_object_mut().expect("obj").remove("digest");
    assert_invalid_packet_field(
        hydrate_knowledge(
            adapter,
            &caller,
            &wld,
            &json!({ "handles": [bad_size_only] }),
        )
        .await,
        "byte_size",
    );

    let mut shifted_range = base_handle.clone();
    shifted_range["byte_range"] = json!({
        "start": end + 100,
        "end": end + 100 + i64::try_from(text_len).expect("len fits i64"),
    });
    assert_invalid_packet_field(
        hydrate_knowledge(
            adapter,
            &caller,
            &wld,
            &json!({ "handles": [shifted_range] }),
        )
        .await,
        "byte_range",
    );
}

async fn verify_stale_and_missing_revisions(adapter: &NexusAdapter<'_>, base_handle: Value) {
    let wld = scope("wld_a", None, None, None);
    let caller = principal("ctr_a");

    match adapter
        .get_knowledge_view_section_catalog("kb_tamper", 4)
        .await
    {
        SpokeResult::Reject(r) => assert_eq!(r.code, SpokeRejectCode::StoredRevisionStale),
        SpokeResult::Ok(_) => panic!("stale revision must fail closed on view port"),
    }
    let mut stale_handle = base_handle.clone();
    stale_handle["revision"] = json!(4);
    match hydrate_knowledge(
        adapter,
        &caller,
        &wld,
        &json!({ "handles": [stale_handle] }),
    )
    .await
    {
        SpokeResult::Ok(resp) => assert!(resp.spans.is_empty(), "stale revision yields no bytes"),
        SpokeResult::Reject(r) => panic!("stale revision should omit cleanly: {r:?}"),
    }

    match adapter
        .get_knowledge_view_section_catalog("kb_no_rev", 1)
        .await
    {
        SpokeResult::Reject(r) => {
            assert_eq!(r.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                r.details
                    .as_ref()
                    .and_then(|d| d.get("field"))
                    .and_then(Value::as_str),
                Some("revision")
            );
        }
        SpokeResult::Ok(_) => panic!("NULL revision must fail closed on view port"),
    }
    let mut no_rev_handle = base_handle;
    no_rev_handle["entry_id"] = json!("kb_no_rev");
    no_rev_handle["revision"] = json!(1);
    match hydrate_knowledge(
        adapter,
        &caller,
        &wld,
        &json!({ "handles": [no_rev_handle] }),
    )
    .await
    {
        SpokeResult::Ok(resp) => assert!(resp.spans.is_empty(), "NULL revision yields no bytes"),
        SpokeResult::Reject(r) => panic!("NULL revision should omit cleanly: {r:?}"),
    }
}

async fn seed_isolation_entries(fx: &Fixture) -> String {
    let shared = insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_a",
            entry_id: "kb_shared_a",
            canonical_name: "Shared A",
            block_type: BlockType::InfoPoint,
            revision: Some(2),
            holder_entry_id: None,
            disclosure: None,
            body: sample_body("Shared A"),
        },
    )
    .await;
    insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_a",
            entry_id: "kb_priv_ctr_a",
            canonical_name: "Creator A Private",
            block_type: BlockType::InfoPoint,
            revision: Some(2),
            holder_entry_id: Some(&fx.creator_a_holder),
            disclosure: Some(DISCLOSURE_OWNER_PRIVATE),
            body: sample_body("Creator A Secret"),
        },
    )
    .await;
    insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_a",
            entry_id: "kb_priv_chr_a",
            canonical_name: "Character A Private",
            block_type: BlockType::Character,
            revision: Some(2),
            holder_entry_id: Some(&fx.character_a_holder),
            disclosure: Some(DISCLOSURE_OWNER_PRIVATE),
            body: sample_body("Character A Secret"),
        },
    )
    .await;
    insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_a",
            entry_id: "kb_priv_chr_b",
            canonical_name: "Character B Private",
            block_type: BlockType::Character,
            revision: Some(2),
            holder_entry_id: Some(&fx.character_b_holder),
            disclosure: Some(DISCLOSURE_OWNER_PRIVATE),
            body: sample_body("Character B Secret"),
        },
    )
    .await;
    insert_entry(
        &fx.pool,
        EntrySpec {
            world_id: "wld_b",
            entry_id: "kb_world_b",
            canonical_name: "World B Entry",
            block_type: BlockType::InfoPoint,
            revision: Some(2),
            holder_entry_id: Some(&fx.creator_b_holder),
            disclosure: Some(DISCLOSURE_OWNER_PRIVATE),
            body: sample_body("World B Secret"),
        },
    )
    .await;
    shared.body.expect("body").summary.expect("summary")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hard_isolation_creators_characters_worlds_viewpoint_and_mixed_batch() {
    let fx = setup_fixture().await;
    let shared_summary = seed_isolation_entries(&fx).await;

    let unknown_disc_err = sqlx::query(
        "INSERT INTO kb_key_blocks \
         (key_block_id, world_id, owner_kind, holder_entry_id, disclosure, block_type, \
          canonical_name, status, revision, body_json, created_at) \
         VALUES ('kb_bad_disc', 'wld_a', 'world', ?, 'unrecognized-policy', 'item', \
                 'BadDisc', 'confirmed', 1, '{}', '2026-08-01T00:00:00Z')",
    )
    .bind(&fx.creator_a_holder)
    .execute(&fx.pool)
    .await;
    assert!(
        unknown_disc_err.is_err(),
        "unknown disclosure vocabulary must fail closed at the SQLite CHECK layer"
    );

    verify_creator_and_character_isolation(&fx, &shared_summary).await;
    verify_viewpoint_narrowing_and_host_fail_closed(&fx, &shared_summary).await;
}

async fn verify_creator_and_character_isolation(fx: &Fixture, shared_summary: &str) {
    let owner_secret = sample_body("Creator A Secret").summary.expect("summary");
    let alice_secret = sample_body("Character A Secret").summary.expect("summary");
    let bob_secret = sample_body("Character B Secret").summary.expect("summary");

    // 2-Creator isolation.
    let other_creator = NexusAdapter::new(
        fx.pool.clone(),
        KnowledgeReadScope::actor_view(
            fx.creator_b_holder.clone(),
            vec![KnowledgeOwnerRef::world("wld_b")],
        )
        .expect("ctr_b scope"),
    );
    match other_creator
        .get_knowledge_view_section_catalog("kb_priv_ctr_a", 2)
        .await
    {
        SpokeResult::Reject(r) => assert_eq!(r.code, SpokeRejectCode::KnowledgeEntryNotFound),
        SpokeResult::Ok(_) => panic!("ctr_b must not see ctr_a private catalog"),
    }
    match hydrate_knowledge(
        &other_creator,
        &principal("ctr_b"),
        &scope("wld_b", Some(&fx.creator_b_holder), None, None),
        &json!({ "handles": [summary_handle("kb_priv_ctr_a", 2, &owner_secret)] }),
    )
    .await
    {
        SpokeResult::Ok(resp) => assert!(resp.spans.is_empty()),
        SpokeResult::Reject(r) => panic!("expected empty omit for hidden entry: {r:?}"),
    }

    // 2-Character isolation + mixed batch (servable + hidden + missing + stale).
    let alice_view = NexusAdapter::new(
        fx.pool.clone(),
        KnowledgeReadScope::actor_view(
            fx.character_a_holder.clone(),
            vec![KnowledgeOwnerRef::world("wld_a")],
        )
        .expect("chr_a scope"),
    );
    for hidden_or_missing in ["kb_priv_chr_b", "kb_nonexistent"] {
        match alice_view
            .get_knowledge_view_section_catalog(hidden_or_missing, 2)
            .await
        {
            SpokeResult::Reject(r) => assert_eq!(r.code, SpokeRejectCode::KnowledgeEntryNotFound),
            SpokeResult::Ok(_) => panic!("{hidden_or_missing} must return not-found"),
        }
    }
    let mixed = json!({
        "handles": [
            summary_handle("kb_shared_a", 2, shared_summary),
            summary_handle("kb_priv_chr_b", 2, &bob_secret),
            summary_handle("kb_missing", 2, "absent"),
            summary_handle("kb_priv_chr_a", 1, &alice_secret),
            summary_handle("kb_priv_ctr_a", 2, &owner_secret),
            summary_handle("kb_priv_chr_a", 2, &alice_secret),
        ]
    });
    match hydrate_knowledge(
        &alice_view,
        &principal("chr_a"),
        &scope("wld_a", Some(&fx.character_a_holder), None, None),
        &mixed,
    )
    .await
    {
        SpokeResult::Ok(resp) => {
            let ids: Vec<&str> = resp
                .spans
                .iter()
                .map(|s| s.handle.entry_id.as_str())
                .collect();
            assert_eq!(ids, vec!["kb_shared_a", "kb_priv_chr_a"]);
        }
        SpokeResult::Reject(r) => panic!("mixed batch must return servable subsequence: {r:?}"),
    }

    // Spoofed viewpoint refused on ActorView.
    match hydrate_knowledge(
        &alice_view,
        &principal("chr_a"),
        &scope("wld_a", Some(&fx.character_b_holder), None, None),
        &json!({ "handles": [summary_handle("kb_shared_a", 2, shared_summary)] }),
    )
    .await
    {
        SpokeResult::Reject(r) => assert_eq!(r.code, SpokeRejectCode::InvalidInput),
        SpokeResult::Ok(_) => panic!("spoofed ActorView viewpoint must be rejected"),
    }
}

async fn verify_viewpoint_narrowing_and_host_fail_closed(fx: &Fixture, shared_summary: &str) {
    let alice_secret = sample_body("Character A Secret").summary.expect("summary");
    let world_b_secret = sample_body("World B Secret").summary.expect("summary");

    let mgmt_a = NexusAdapter::new(
        fx.pool.clone(),
        KnowledgeReadScope::creator_management(
            vec![KnowledgeOwnerRef::world("wld_a")],
            vec![
                fx.creator_a_holder.clone(),
                fx.character_a_holder.clone(),
                fx.character_b_holder.clone(),
            ],
        ),
    );
    match hydrate_knowledge(
        &mgmt_a,
        &principal("ctr_a"),
        &scope("wld_a", Some(&fx.creator_a_holder), None, None),
        &json!({ "handles": [summary_handle("kb_shared_a", 2, shared_summary)] }),
    )
    .await
    {
        SpokeResult::Reject(r) => assert_eq!(r.code, SpokeRejectCode::InvalidInput),
        SpokeResult::Ok(_) => panic!("CreatorManagement must refuse wire viewpoint"),
    }

    // Cross-world narrowing: adapter owns both worlds, scope narrows to wld_a.
    let multi_world = NexusAdapter::new(
        fx.pool.clone(),
        KnowledgeReadScope::creator_management(
            vec![
                KnowledgeOwnerRef::world("wld_a"),
                KnowledgeOwnerRef::world("wld_b"),
            ],
            vec![fx.creator_a_holder.clone(), fx.creator_b_holder.clone()],
        ),
    );
    match hydrate_knowledge(
        &multi_world,
        &principal("ctr_a"),
        &scope("wld_a", None, None, None),
        &json!({ "handles": [summary_handle("kb_world_b", 2, &world_b_secret)] }),
    )
    .await
    {
        SpokeResult::Ok(resp) => assert!(
            resp.spans.is_empty(),
            "cross-world entry must not leak under narrowed scope_id=wld_a"
        ),
        SpokeResult::Reject(r) => panic!("expected empty omit for cross-world narrowing: {r:?}"),
    }

    // Entry-type filter narrowing.
    match hydrate_knowledge(
        &mgmt_a,
        &principal("ctr_a"),
        &scope("wld_a", None, None, Some(&["character"])),
        &json!({ "handles": [
            summary_handle("kb_shared_a", 2, shared_summary),
            summary_handle("kb_priv_chr_a", 2, &alice_secret),
        ] }),
    )
    .await
    {
        SpokeResult::Ok(resp) => {
            let ids: Vec<&str> = resp
                .spans
                .iter()
                .map(|s| s.handle.entry_id.as_str())
                .collect();
            assert_eq!(ids, vec!["kb_priv_chr_a"]);
        }
        SpokeResult::Reject(r) => panic!("entry_types filter should succeed: {r:?}"),
    }

    let host = NexusAdapter::new_host(fx.pool.clone());
    assert_read_scope_missing(
        host.get_knowledge_view_section_catalog("kb_shared_a", 2)
            .await,
        "KnowledgeViewPort",
    );
    assert_read_scope_missing(
        hydrate_knowledge(
            &host,
            &principal("ctr_a"),
            &scope("wld_a", None, None, None),
            &json!({ "handles": [summary_handle("kb_shared_a", 2, shared_summary)] }),
        )
        .await,
        "KnowledgeHydrationPort",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deterministic_byte_baselines_assemble_exclusion_and_progressive_layers() {
    let fx = setup_fixture().await;
    let mut seeded = Vec::new();
    for idx in 1..=6u64 {
        let entry_id = format!("kb_base_{idx:02}");
        let name = format!("Archive Entry {idx:02}");
        let rec = insert_entry(
            &fx.pool,
            EntrySpec {
                world_id: "wld_a",
                entry_id: &entry_id,
                canonical_name: &name,
                block_type: BlockType::InfoPoint,
                revision: Some(idx),
                holder_entry_id: None,
                disclosure: None,
                body: sample_body(&name),
            },
        )
        .await;
        seeded.push(rec);
    }

    report_assemble_exclusion_baseline(&seeded);
    report_progressive_layer_baseline(&fx.pool, &seeded).await;
}

fn report_assemble_exclusion_baseline(seeded: &[KnowledgeEntryRecord]) {
    let round_slices: [Vec<KnowledgeEntryForAssemble>; 3] = [
        seeded[0..4]
            .iter()
            .map(|r| KnowledgeEntryForAssemble::from_entry(knowledge_record_to_spoke(r)))
            .collect(),
        seeded[0..5]
            .iter()
            .map(|r| KnowledgeEntryForAssemble::from_entry(knowledge_record_to_spoke(r)))
            .collect(),
        seeded[0..6]
            .iter()
            .map(|r| KnowledgeEntryForAssemble::from_entry(knowledge_record_to_spoke(r)))
            .collect(),
    ];
    let caps = AssembleCapabilities {
        exclude_injected: true,
        ..AssembleCapabilities::default()
    };
    let mut injected: Vec<AssembleExclusionPair> = Vec::new();
    let mut total_no_excl = 0usize;
    let mut total_with_excl = 0usize;

    println!(
        "\n### Baseline A: 3-Round Assemble Deduplication (no exclusion vs `exclude_injected`)\n"
    );
    println!("| Round | No Exclusion (entries / bytes) | With `exclude_injected` (entries / bytes) | Saved Bytes | Saving % |");
    println!("|------:|-------------------------------:|------------------------------------------:|------------:|---------:|");

    for (round_idx, entries) in round_slices.iter().enumerate() {
        let round_no = round_idx + 1;
        let pkt_no_excl = match build_assemble_packet_with_exclusion(
            &format!("pkt_no_excl_{round_no}"),
            entries,
            None,
            None,
            AssembleCapabilities::default(),
        ) {
            SpokeResult::Ok(p) => p,
            SpokeResult::Reject(r) => panic!("no-exclusion assemble ok: {r:?}"),
        };
        let bytes_no_excl = serde_json::to_vec(&pkt_no_excl).expect("serialize").len();
        total_no_excl += bytes_no_excl;

        let pkt_excl = match build_assemble_packet_with_exclusion(
            &format!("pkt_excl_{round_no}"),
            entries,
            Some(&injected),
            None,
            caps,
        ) {
            SpokeResult::Ok(p) => p,
            SpokeResult::Reject(r) => panic!("exclusion assemble ok: {r:?}"),
        };
        let bytes_excl = serde_json::to_vec(&pkt_excl).expect("serialize").len();
        total_with_excl += bytes_excl;

        for e in &pkt_excl.entries {
            injected.push(AssembleExclusionPair {
                entry_id: AssembleExclusionPairEntryId::try_from(e.entry_id.as_str())
                    .expect("valid entry_id"),
                revision: e.revision.expect("revision present"),
            });
        }

        let saved = bytes_no_excl.saturating_sub(bytes_excl);
        println!(
            "| {round_no} | {} / {bytes_no_excl} B | {} / {bytes_excl} B | {saved} B | {:.1}% |",
            pkt_no_excl.entries.len(),
            pkt_excl.entries.len(),
            percent(saved, bytes_no_excl),
        );
    }

    let total_saved = total_no_excl.saturating_sub(total_with_excl);
    println!(
        "| **Total** | **15 / {total_no_excl} B** | **6 / {total_with_excl} B** | **{total_saved} B** | **{:.1}%** |",
        percent(total_saved, total_no_excl),
    );
    assert!(total_with_excl < total_no_excl);
}

async fn report_progressive_layer_baseline(pool: &SqlitePool, seeded: &[KnowledgeEntryRecord]) {
    let adapter = NexusAdapter::new(
        pool.clone(),
        KnowledgeReadScope::creator_management(vec![KnowledgeOwnerRef::world("wld_a")], Vec::new()),
    );
    let l0_req = match validate_knowledge_view_request(&KnowledgeViewRequest {
        layers: vec![KnowledgeViewLayer::L0],
    }) {
        SpokeResult::Ok(r) => r,
        SpokeResult::Reject(err) => panic!("l0 valid: {err:?}"),
    };
    let l1_req = match validate_knowledge_view_request(&KnowledgeViewRequest {
        layers: vec![KnowledgeViewLayer::L0, KnowledgeViewLayer::L1],
    }) {
        SpokeResult::Ok(r) => r,
        SpokeResult::Reject(err) => panic!("l1 valid: {err:?}"),
    };

    let mut l0_total = 0usize;
    let mut l1_total = 0usize;
    let mut l2_summary_handles = Vec::new();
    let mut l2_all_handles = Vec::new();

    for rec in seeded {
        let rev = rec.revision.expect("rev");
        let spoke_entry = knowledge_record_to_spoke(rec);
        let catalog = match adapter
            .get_knowledge_view_section_catalog(&rec.entry_id, rev)
            .await
        {
            SpokeResult::Ok(c) => c,
            SpokeResult::Reject(err) => panic!("catalog ok: {err:?}"),
        };
        let l0_view = match project_knowledge_view_entry(&spoke_entry, &l0_req, &catalog) {
            SpokeResult::Ok(v) => v,
            SpokeResult::Reject(err) => panic!("l0 ok: {err:?}"),
        };
        let l1_view = match project_knowledge_view_entry(&spoke_entry, &l1_req, &catalog) {
            SpokeResult::Ok(v) => v,
            SpokeResult::Reject(err) => panic!("l1 ok: {err:?}"),
        };
        l0_total += serde_json::to_vec(&l0_view).expect("l0 json").len();
        l1_total += serde_json::to_vec(&l1_view).expect("l1 json").len();

        let outline = l1_view.outline.expect("outline");
        l2_summary_handles.push(handle_to_value(&outline[0]));
        for h in &outline {
            l2_all_handles.push(handle_to_value(h));
        }
    }

    let l2_all_resp = match hydrate_knowledge(
        &adapter,
        &principal("ctr_a"),
        &scope("wld_a", None, None, None),
        &json!({ "handles": l2_all_handles }),
    )
    .await
    {
        SpokeResult::Ok(r) => r,
        SpokeResult::Reject(err) => panic!("l2 all ok: {err:?}"),
    };
    let l2_summary_resp = match hydrate_knowledge(
        &adapter,
        &principal("ctr_a"),
        &scope("wld_a", None, None, None),
        &json!({ "handles": l2_summary_handles }),
    )
    .await
    {
        SpokeResult::Ok(r) => r,
        SpokeResult::Reject(err) => panic!("l2 summary ok: {err:?}"),
    };
    let l2_all_bytes = serde_json::to_vec(&l2_all_resp).expect("l2 all json").len();
    let l2_summary_bytes = serde_json::to_vec(&l2_summary_resp)
        .expect("l2 summary json")
        .len();

    println!("\n### Baseline B: L0 / L1 / L2 Progressive Layer Payload Bytes (6 entries)\n");
    println!("| Layer / Payload | Serialized Bytes | Delta vs Full L2 (all sections) |");
    println!("|-----------------|-----------------:|--------------------------------:|");
    println!(
        "| L0 (cards only) | {l0_total} B | -{:.1}% |",
        percent(l2_all_bytes.saturating_sub(l0_total), l2_all_bytes)
    );
    println!(
        "| L1 (cards + 24 outline handles) | {l1_total} B | -{:.1}% |",
        percent(l2_all_bytes.saturating_sub(l1_total), l2_all_bytes)
    );
    println!(
        "| L2 (summary-only, 6 spans) | {l2_summary_bytes} B | -{:.1}% |",
        percent(l2_all_bytes.saturating_sub(l2_summary_bytes), l2_all_bytes)
    );
    println!("| L2 (full, 24 spans) | {l2_all_bytes} B | 0.0% (baseline) |");

    assert!(l0_total < l1_total);
    assert!(l1_total < l2_all_bytes);
    assert!(l2_summary_bytes < l2_all_bytes);
}
