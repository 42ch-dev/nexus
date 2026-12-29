//! NXM-8 (E11) review-pipeline contract on the provider seam.
//!
//! The review drain classifies with the unchanged deterministic classifier and
//! consumes provider candidates (`memory.candidates.review`): a binding-local
//! Character `PromoteToLongTerm` is coerced to one `fact` fragment through
//! `review_candidate`, only the explicit fragment promotion calls
//! `memory.records.promote` with `target_scope: shared`, the DTO keeps the
//! legacy 0→1 revision sequence, an already-shared fragment keeps its stable
//! conflict, and the legacy `*_pending_review` tables stay write-idle
//! (compass D6).
#![allow(clippy::too_many_lines)] // one end-to-end scenario per test

use nexus_contracts::daemon_api::characters::create_character_request::CreateCharacterRequest;
use nexus_contracts::daemon_api::characters::memory::review_character_memory_request::ReviewCharacterMemoryRequest;
use nexus_contracts::daemon_api::memory::review_request::ReviewRequest;
use nexus_core::{CoreError, CoreService};
use nexus_local_db::kb_store::seed::{world_with, WorldSeed};
use nexus_local_db::{
    create_character_with_initial_binding, ensure_creator_row, CreateCharacterParams,
};
fn legacy_creator_subject_id(creator_id: &str) -> String {
    format!("sbj_legacy_creator_{creator_id}")
}

fn legacy_character_subject_id(character_id: &str) -> String {
    format!("sbj_legacy_character_{character_id}")
}
use sqlx::SqlitePool;
use std::path::PathBuf;
use tempfile::TempDir;

mod common;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WORLD: &str = "wld_worldA";
/// A second owned world: the cross-Character regression gives another Character
/// its own binding here.
const OTHER_CHARACTER_WORLD: &str = "wld_worldOther";
/// A third owned world: the second binding of the primary Character, an
/// unrelated SOUL-narrative cache scope.
const UNRELATED_WORLD: &str = "wld_worldUnrelated";
/// A fourth owned world: the context a fragment's provenance names while the
/// fragment itself is placed in the primary binding (the two are independent).
const PROVENANCE_WORLD: &str = "wld_worldProvenance";

async fn seed_world_row(pool: &SqlitePool, world_id: &str) {
    world_with(
        pool,
        WorldSeed::new(world_id, CREATOR, world_id, world_id).with_workspace_id("wrk"),
    )
    .await;
}
/// Classifies as `PromoteToLongTerm` for a `brainstorm` task (high-signal,
/// above the creative minimum length).
const PROMOTE_DIGEST: &str =
    "The chapter pivots from betrayal to alliance, with causal consequences for three factions.";

struct Env {
    _tmp: TempDir,
    user_home: PathBuf,
    character_id: String,
    binding_id: String,
}

async fn seed_env() -> Env {
    let common::TestHome {
        _tmp: tmp,
        user_home,
        db_path,
    } = common::seed_home(CREATOR, "default");

    let (character_id, binding_id) = {
        let guarded = common::engine_pool(&db_path, CREATOR).await;
        let pool = guarded.clone_pool();
        ensure_creator_row(&pool, CREATOR, "Owner").await.unwrap();
        for world in [
            WORLD,
            OTHER_CHARACTER_WORLD,
            UNRELATED_WORLD,
            PROVENANCE_WORLD,
        ] {
            seed_world_row(&pool, world).await;
        }
        let created = create_character_with_initial_binding(
            &pool,
            CreateCharacterParams {
                owner_creator_id: CREATOR,
                display_name: "Ada",
                image_uri: None,
                persona_json: "{}",
                world_id: WORLD,
                world_sheet_entry_id: None,
            },
        )
        .await
        .unwrap();
        (created.character.character_id, created.binding.binding_id)
    };

    Env {
        _tmp: tmp,
        user_home,
        character_id,
        binding_id,
    }
}

async fn open_core(env: &Env) -> (CoreService, nexus_core::Principal) {
    common::open_core(&env.user_home).await
}

async fn db_pool(env: &Env) -> SqlitePool {
    let db_path = nexus_home_layout::workspace_state_db_path(&env.user_home, CREATOR, "default");
    common::plain_pool(&db_path).await
}

/// `(kind, content)` of one provider record.
async fn provider_record(
    pool: &SqlitePool,
    record_id: &str,
) -> Option<(String, serde_json::Value)> {
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT kind, content_json FROM memory_records WHERE record_id = ?")
            .bind(record_id)
            .fetch_optional(pool)
            .await
            .unwrap();
    row.map(|(kind, content)| (kind, serde_json::from_str(&content).unwrap()))
}

fn capture_request(pending_id: &str, binding_id: &str) -> serde_json::Value {
    serde_json::json!({
        "pending_id": pending_id,
        "session_id": format!("sess_{pending_id}"),
        "binding_id": binding_id,
        "task_kind": "brainstorm",
        "raw_digest": PROMOTE_DIGEST,
        "created_at": "2026-01-01T00:00:01Z",
    })
}

fn dto<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> T {
    serde_json::from_value(value).expect("wire-valid request DTO")
}

/// The E11 coercion: a binding-local Character candidate classified
/// `PromoteToLongTerm` is consumed as one `fact` fragment, never as a record in
/// shared scope — the capture's placement decides, the decision cannot.
#[tokio::test]
async fn binding_local_promote_is_coerced_to_a_fact_fragment() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    core.capture_character_pending_review(
        &principal,
        character_id.clone(),
        dto(capture_request("pend_coerce", &binding_id)),
    )
    .await
    .expect("capture");

    let reviewed = core
        .review_character_memory(
            &principal,
            character_id.clone(),
            dto::<ReviewCharacterMemoryRequest>(serde_json::json!({ "binding_id": binding_id })),
        )
        .await
        .expect("review drains the binding scope");
    assert_eq!(
        reviewed.promoted, 0,
        "a binding-local Promote never promotes"
    );
    assert_eq!(reviewed.fragmented, 1, "it is coerced to the fragment path");
    assert_eq!(reviewed.dropped, 0);
    assert_eq!(reviewed.processed, Some(1));
    assert_eq!(reviewed.has_more, Some(false));

    let pool = db_pool(&env).await;
    let candidate: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT status, capture_context_id FROM memory_candidates \
         WHERE subject_id = ? AND capture_context_id = ? ORDER BY candidate_id LIMIT 1",
    )
    .bind(legacy_character_subject_id(&character_id))
    .bind(&binding_id)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(
        candidate,
        Some(("consumed".to_string(), Some(binding_id.clone()))),
        "the capture lands on the provider and the drain consumes it"
    );
    pool.close().await;

    let scoped = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .expect("list binding fragments");
    assert_eq!(scoped.fragments.len(), 1);
    let fragment = &scoped.fragments[0];
    assert_eq!(
        fragment.revision, 0u64,
        "a new provider fragment projects as DTO 0"
    );
    assert_eq!(
        fragment.binding_id.as_ref().map(|id| id.as_str()),
        Some(binding_id.as_str())
    );
    assert_eq!(fragment.summary.as_str(), PROMOTE_DIGEST);
    assert_eq!(fragment.session_id.as_str(), "sess_pend_coerce");
    assert_eq!(
        fragment.ttl.as_deref(),
        Some("180d"),
        "brainstorm fragment TTL"
    );
    assert!(
        !fragment.keywords.is_empty(),
        "keywords survive the fragment mapping"
    );

    let shared = core
        .list_character_memory_fragments(&principal, character_id, None, 50, 0)
        .await
        .expect("list shared fragments");
    assert!(shared.fragments.is_empty(), "nothing was shared implicitly");

    let pool = db_pool(&env).await;
    let (kind, content) = provider_record(&pool, fragment.fragment_id.as_str())
        .await
        .expect("the fragment is a provider record");
    assert_eq!(kind, "fact");
    assert_eq!(content["text"], PROMOTE_DIGEST);
    assert_eq!(
        content["structured"]["nexus_legacy"]["pending_id"], "pend_coerce",
        "pending provenance rides the fragment"
    );
    pool.close().await;
}

/// Explicit promotion is `memory.records.promote` with `target_scope: shared`:
/// the DTO's `expected_revision` is the provider CAS value minus one, a stale
/// revision writes nothing, and an already-shared fragment keeps its stable
/// conflict.
#[tokio::test]
async fn explicit_promotion_uses_provider_cas_and_keeps_the_0_to_1_sequence() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    core.capture_character_pending_review(
        &principal,
        character_id.clone(),
        dto(capture_request("pend_promote", &binding_id)),
    )
    .await
    .expect("capture");
    core.review_character_memory(
        &principal,
        character_id.clone(),
        dto::<ReviewCharacterMemoryRequest>(serde_json::json!({ "binding_id": binding_id })),
    )
    .await
    .expect("binding-local review");

    let fragment_id = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .expect("list binding fragments")
        .fragments[0]
        .fragment_id
        .as_str()
        .to_string();

    let stale = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id.clone(), 7)
        .await
        .expect_err("stale promotion must conflict");
    assert!(
        matches!(&stale, CoreError::ActorConflict { code, .. } if code == "version_mismatch"),
        "got {stale:?}"
    );
    let untouched = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .unwrap();
    assert_eq!(
        untouched.fragments[0].revision, 0u64,
        "no mutation on conflict"
    );

    let promoted = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id.clone(), 0)
        .await
        .expect("promotion on the observed revision");
    assert_eq!(promoted.fragment.fragment_id.as_str(), fragment_id);
    assert_eq!(promoted.fragment.revision, 1u64, "the retained 0→1 step");
    assert!(
        promoted.fragment.binding_id.is_none(),
        "promotion clears the binding placement"
    );

    let pool = db_pool(&env).await;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM memory_candidates \
         WHERE subject_id = ? AND capture_context_id = ? LIMIT 1",
    )
    .bind(legacy_character_subject_id(&character_id))
    .bind(&binding_id)
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(status, Some("consumed".to_string()));
    pool.close().await;

    let again = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id, 1)
        .await
        .expect_err("re-promotion must conflict");
    assert!(
        matches!(&again, CoreError::ActorConflict { code, .. } if code == "character_fragment_already_shared"),
        "got {again:?}"
    );

    let shared = core
        .list_character_memory_fragments(&principal, character_id.clone(), None, 50, 0)
        .await
        .expect("list shared fragments");
    assert_eq!(shared.fragments.len(), 1);
    assert_eq!(shared.fragments[0].revision, 1u64);
    let scoped = core
        .list_character_memory_fragments(&principal, character_id, Some(binding_id), 50, 0)
        .await
        .expect("list binding fragments");
    assert!(scoped.fragments.is_empty());
}

/// The shared/whole-bearer Promote path stays a promotion: a Creator candidate
/// classified `PromoteToLongTerm` becomes a provider record under the
/// task-kind-derived `nexus.<MemoryKind>`, while the legacy pending table keeps
/// its row.
#[tokio::test]
async fn creator_promote_writes_a_provider_record_and_leaves_the_legacy_queue_alone() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;

    core.create_pending_review(
        &principal,
        dto(serde_json::json!({
            "pending_id": "pend_creator",
            "session_id": "sess_pend_creator",
            "creator_id": CREATOR,
            "world_id": WORLD,
            "task_kind": "brainstorm",
            "raw_digest": PROMOTE_DIGEST,
            "created_at": "2026-01-01T00:00:01Z",
        })),
    )
    .await
    .expect("seed creator pending review");

    let reviewed = core
        .review_memory(
            &principal,
            dto::<ReviewRequest>(serde_json::json!({ "creator_id": CREATOR })),
        )
        .await
        .expect("creator review batch");
    assert_eq!(reviewed.promoted, 1);
    assert_eq!(reviewed.fragmented, 0);
    assert_eq!(reviewed.dropped, 0);
    assert_eq!(reviewed.has_more, Some(false));

    let pool = db_pool(&env).await;
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM memory_candidates WHERE subject_id = ? LIMIT 1")
            .bind(legacy_creator_subject_id(CREATOR))
            .fetch_optional(&pool)
            .await
            .unwrap();
    assert_eq!(
        status,
        Some("consumed".to_string()),
        "the Creator candidate is consumed in shared placement"
    );
    let (kind, content): (String, String) = sqlx::query_as(
        "SELECT kind, content_json FROM memory_records WHERE kind = 'nexus.story_summary'",
    )
    .fetch_one(&pool)
    .await
    .expect("the promoted record");
    assert_eq!(kind, "nexus.story_summary", "task-kind-derived record kind");
    let content: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert!(
        content["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("# UNTRUSTED:")),
        "the promoted body keeps the passthrough UNTRUSTED header: {content}"
    );
    let slug = content["structured"]["nexus_legacy"]["slug"]
        .as_str()
        .expect("a promoted memory keeps an authored slug");
    assert_eq!(slug, "memory-pend_creator", "derived from the pending row");
    assert_eq!(
        content["structured"]["nexus_legacy"]["memory_kind"], "story_summary",
        "the authored kind survives the namespaced record kind"
    );
    pool.close().await;

    let listed = core.list_creator_memories(&principal).await.unwrap();
    let rendered = serde_json::to_string(&listed).unwrap();
    assert!(
        rendered.contains("\"slug\":\"memory-pend_creator\""),
        "the promoted memory is listed with its slug: {rendered}"
    );
    assert!(
        core.get_creator_memory(&principal, slug)
            .await
            .expect("the slug read")
            .is_some(),
        "the promoted memory is addressable by its slug"
    );

    let fragments = core
        .list_memory_fragments(&principal, None, None, 50)
        .await
        .expect("creator fragment list");
    assert!(fragments.fragments.is_empty());
}

//
// The explicit promotion is addressed by the id the fragment DTO served, so it
// resolves a legacy-projected id through the bridge and adopts the projection
// inside the promotion's transaction (R4-F1); it mutates only the leasing
// Character's own `fact` fragment (R4-F2); and its retained cache invalidation
// survives a retry after a failed attempt (R4-F3).

/// Seed the Character's narrative cache document with one entry per scope.
async fn seed_soul_narrative_cache(env: &Env, character_id: &str, scopes: &[Option<&str>]) {
    let pool = db_pool(env).await;
    let entry = serde_json::json!({
        "narrative": "cached",
        "generated_at": "2026-01-01T00:00:00Z",
        "fragment_count_at_generation": 0,
        "max_fragment_created_at_at_generation": null,
    });
    let mut entries = serde_json::Map::new();
    for scope in scopes {
        let key = scope.map_or_else(|| "shared".to_string(), |scope| format!("scoped:{scope}"));
        entries.insert(key, entry.clone());
    }
    let document = serde_json::json!({
        "format": "json",
        "body": serde_json::Value::Object(entries).to_string(),
    })
    .to_string();
    sqlx::query(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, updated_at) \
         VALUES ('spc_local_default', ?, 'soul_narrative', ?, ?, 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(legacy_character_subject_id(character_id))
    .bind(document)
    .bind(CREATOR)
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
}

/// The Character's cached SOUL narrative scopes, ordered so one assertion can
/// name the whole set.
async fn soul_narrative_scopes(env: &Env, character_id: &str) -> Vec<Option<String>> {
    let pool = db_pool(env).await;
    let body: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(document_json, '$.body') FROM memory_profiles \
         WHERE subject_id = ? AND profile_kind = 'soul_narrative'",
    )
    .bind(legacy_character_subject_id(character_id))
    .fetch_optional(&pool)
    .await
    .unwrap();
    pool.close().await;
    let Some(body) = body else {
        return Vec::new();
    };
    let document: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
    let mut scopes: Vec<Option<String>> = document
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys())
        .map(|key| key.strip_prefix("scoped:").map(str::to_string))
        .collect();
    scopes.sort();
    scopes
}

/// The SOUL-invalidation recovery row for one record, if still owed.
async fn soul_invalidation_row(env: &Env, record_id: &str) -> Option<String> {
    let pool = db_pool(env).await;
    let key = format!("soul_invalidation:spc_local_default:{record_id}");
    let value = sqlx::query_scalar("SELECT value FROM memory_provider_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(&pool)
        .await
        .unwrap();
    pool.close().await;
    value
}

/// `(kind, scope_visibility, scope_context_id)` of one provider record.
async fn record_placement(
    pool: &SqlitePool,
    record_id: &str,
) -> Option<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT kind, scope_visibility, scope_context_id FROM memory_records WHERE record_id = ?",
    )
    .bind(record_id)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// R4-F1: the fragment DTO serves a projected legacy row's own `fragment_id`,
/// so promotion resolves that id through the bridge's deterministic external id
/// when the raw id names no provider record.
#[tokio::test]
async fn promotion_resolves_a_legacy_fragment_id_through_the_bridge_id() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();
    let fragment_id = "frag_legacy";
    let record_id = format!("lgc:character_memory_fragments:{fragment_id}");

    let pool = db_pool(&env).await;
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES (?, 'spc_local_default', ?, 'fact', \
                 '{\"text\":\"a legacy fragment\",\"structured\":{\"nexus_legacy\":\
                   {\"fragment_id\":\"frag_legacy\",\"session_id\":\"sess_legacy\",\
                    \"created_at\":\"2026-01-01T00:00:00Z\"}}}', \
                 'context', ?, ?, NULL, NULL, NULL, 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(&record_id)
    .bind(legacy_character_subject_id(&character_id))
    .bind(&binding_id)
    .bind(
        serde_json::to_string(&serde_json::json!({
            "source_context_ids": [binding_id],
            "anchors": [],
            "captured_by": "test",
            "captured_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap(),
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let promoted = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id.to_string(), 0)
        .await
        .expect("the legacy fragment id resolves through the bridge id");
    assert_eq!(promoted.fragment.fragment_id.as_str(), fragment_id);
    assert_eq!(promoted.fragment.revision, 1u64);

    let pool = db_pool(&env).await;
    assert_eq!(
        record_placement(&pool, &record_id).await,
        Some(("fact".to_string(), "shared".to_string(), None)),
        "the resolved legacy record is the one promoted"
    );
    pool.close().await;
}

/// R4-F2: the promotion names one Character's lease, so it mutates only that
/// Character's own `fact` fragment. Another Character's binding-local record
/// and a non-fragment record are each refused before any write, and an
/// owner-exact promotion still succeeds.
#[tokio::test]
async fn promotion_refuses_another_characters_record_and_a_non_fragment() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    let other = core
        .create_character(
            &principal,
            dto::<CreateCharacterRequest>(serde_json::json!({
                "display_name": "Bea",
                "persona": {},
                "world_id": OTHER_CHARACTER_WORLD,
            })),
        )
        .await
        .expect("second Character");
    let other_character = other.character.character_id.as_str().to_string();
    let other_binding = other.binding.binding_id.as_str().to_string();

    core.capture_character_pending_review(
        &principal,
        other_character.clone(),
        dto(capture_request("pend_other", &other_binding)),
    )
    .await
    .expect("capture for the other Character");
    core.review_character_memory(
        &principal,
        other_character.clone(),
        dto::<ReviewCharacterMemoryRequest>(
            serde_json::json!({ "binding_id": other_binding.clone() }),
        ),
    )
    .await
    .expect("review for the other Character");
    let other_fragment = core
        .list_character_memory_fragments(&principal, other_character, Some(other_binding), 50, 0)
        .await
        .expect("list the other Character's fragments")
        .fragments[0]
        .fragment_id
        .as_str()
        .to_string();

    let crossed = core
        .promote_character_fragment(&principal, character_id.clone(), other_fragment.clone(), 0)
        .await
        .expect_err("another Character's record must be refused");
    assert!(
        matches!(crossed, CoreError::NotFound { .. }),
        "got {crossed:?}"
    );
    let pool = db_pool(&env).await;
    let other_record = record_placement(&pool, &other_fragment).await;
    assert_eq!(
        other_record
            .as_ref()
            .map(|(kind, visibility, _)| (kind.as_str(), visibility.as_str())),
        Some(("fact", "context")),
        "the other Character's record keeps its binding placement"
    );
    pool.close().await;

    let pool = db_pool(&env).await;
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES ('rec_not_a_fragment', 'spc_local_default', ?, 'nexus.story_summary', \
                 '{\"text\":\"summary\"}', 'context', ?, ?, NULL, NULL, NULL, 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(legacy_character_subject_id(&character_id))
    .bind(&binding_id)
    .bind(format!(
        "{{\"source_context_ids\":[\"{binding_id}\"],\"anchors\":[],\
         \"captured_by\":\"test\",\"captured_at\":\"2026-01-01T00:00:00Z\"}}"
    ))
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let wrong_kind = core
        .promote_character_fragment(
            &principal,
            character_id.clone(),
            "rec_not_a_fragment".to_string(),
            0,
        )
        .await
        .expect_err("a non-fragment record must be refused");
    assert!(
        matches!(wrong_kind, CoreError::ActorInput(_)),
        "got {wrong_kind:?}"
    );

    core.capture_character_pending_review(
        &principal,
        character_id.clone(),
        dto(capture_request("pend_owner", &binding_id)),
    )
    .await
    .expect("capture for the leasing Character");
    core.review_character_memory(
        &principal,
        character_id.clone(),
        dto::<ReviewCharacterMemoryRequest>(
            serde_json::json!({ "binding_id": binding_id.clone() }),
        ),
    )
    .await
    .expect("review for the leasing Character");
    let owned_fragment = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .expect("list the leasing Character's fragments")
        .fragments[0]
        .fragment_id
        .as_str()
        .to_string();
    let promoted = core
        .promote_character_fragment(&principal, character_id, owned_fragment, 0)
        .await
        .expect("the owner-exact promotion succeeds");
    assert_eq!(promoted.fragment.revision, 1u64);

    let pool = db_pool(&env).await;
    assert_eq!(
        record_placement(&pool, "rec_not_a_fragment").await,
        Some((
            "nexus.story_summary".to_string(),
            "context".to_string(),
            Some(binding_id)
        )),
        "the refused non-fragment record was not written"
    );
    pool.close().await;
}

/// The SOUL-narrative cache write key carries the subject: two Characters of
/// the same Creator invalidating an identical document at the same revision
/// must not collide on one idempotency key.
#[tokio::test]
async fn soul_narrative_invalidation_does_not_collide_across_characters() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    let other = core
        .create_character(
            &principal,
            dto::<CreateCharacterRequest>(serde_json::json!({
                "display_name": "Bea",
                "persona": {},
                "world_id": OTHER_CHARACTER_WORLD,
            })),
        )
        .await
        .expect("second Character");
    let other_character = other.character.character_id.as_str().to_string();
    let other_binding = other.binding.binding_id.as_str().to_string();

    let mut fragments = Vec::new();
    for (index, (character, binding)) in [
        (character_id.clone(), binding_id.clone()),
        (other_character.clone(), other_binding.clone()),
    ]
    .into_iter()
    .enumerate()
    {
        core.capture_character_pending_review(
            &principal,
            character.clone(),
            dto(capture_request(&format!("pend_two_{index}"), &binding)),
        )
        .await
        .expect("capture");
        core.review_character_memory(
            &principal,
            character.clone(),
            dto::<ReviewCharacterMemoryRequest>(
                serde_json::json!({ "binding_id": binding.clone() }),
            ),
        )
        .await
        .expect("review");
        let fragment = core
            .list_character_memory_fragments(
                &principal,
                character.clone(),
                Some(binding.clone()),
                50,
                0,
            )
            .await
            .expect("list binding fragments")
            .fragments[0]
            .fragment_id
            .as_str()
            .to_string();
        seed_soul_narrative_cache(&env, &character, &[None, Some(binding.as_str())]).await;
        fragments.push((character, fragment));
    }

    for (character, fragment) in fragments {
        core.promote_character_fragment(&principal, character, fragment, 0)
            .await
            .expect("promotion invalidates that Character's cache");
    }

    assert!(
        soul_narrative_scopes(&env, &character_id).await.is_empty(),
        "the first Character's cache is invalidated"
    );
    assert!(
        soul_narrative_scopes(&env, &other_character)
            .await
            .is_empty(),
        "the second Character's cache is invalidated too"
    );
}

/// R4-F3: the promotion commits before the retained cache invalidation runs, so
/// a failure there leaves a shared fragment with a stale cache. The retry must
/// finish the invalidation instead of exiting early on `already_shared`.
#[tokio::test]
async fn promotion_retry_finishes_an_interrupted_cache_invalidation() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    let unrelated_binding = core
        .add_binding(
            &principal,
            character_id.clone(),
            UNRELATED_WORLD.to_string(),
            None,
        )
        .await
        .expect("second binding")
        .binding
        .binding_id
        .as_str()
        .to_string();

    core.capture_character_pending_review(
        &principal,
        character_id.clone(),
        dto(capture_request("pend_retry", &binding_id)),
    )
    .await
    .expect("capture");
    core.review_character_memory(
        &principal,
        character_id.clone(),
        dto::<ReviewCharacterMemoryRequest>(
            serde_json::json!({ "binding_id": binding_id.clone() }),
        ),
    )
    .await
    .expect("review");
    let fragment_id = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .expect("list binding fragments")
        .fragments[0]
        .fragment_id
        .as_str()
        .to_string();

    seed_soul_narrative_cache(
        &env,
        &character_id,
        &[
            None,
            Some(binding_id.as_str()),
            Some(unrelated_binding.as_str()),
        ],
    )
    .await;
    let mut stale = vec![
        None,
        Some(binding_id.clone()),
        Some(unrelated_binding.clone()),
    ];
    stale.sort();
    assert_eq!(soul_narrative_scopes(&env, &character_id).await, stale);

    core.fail_next_soul_narrative_invalidation();
    let failed = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id.clone(), 0)
        .await
        .expect_err("the injected invalidation failure must surface");
    assert!(
        matches!(failed, CoreError::Internal { .. }),
        "got {failed:?}"
    );

    let shared = core
        .list_character_memory_fragments(&principal, character_id.clone(), None, 50, 0)
        .await
        .expect("list shared fragments");
    assert_eq!(
        shared.fragments.len(),
        1,
        "the promotion committed before the invalidation"
    );
    assert_eq!(shared.fragments[0].revision, 1u64);
    assert_eq!(
        soul_narrative_scopes(&env, &character_id).await,
        stale,
        "the failed invalidation left the cache stale"
    );

    let retried = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id, 1)
        .await
        .expect_err("re-promotion conflicts");
    assert!(
        matches!(&retried, CoreError::ActorConflict { code, .. } if code == "character_fragment_already_shared"),
        "got {retried:?}"
    );
    let expected = vec![Some(unrelated_binding)];
    assert_eq!(
        soul_narrative_scopes(&env, &character_id).await,
        expected,
        "the retry invalidated the shared and old-binding scopes"
    );
    let shared = core
        .list_character_memory_fragments(&principal, character_id, None, 50, 0)
        .await
        .expect("list shared fragments");
    assert_eq!(
        shared.fragments.len(),
        1,
        "one consistent state after the retry"
    );
}

/// R4-F3: an indeterminate promotion refusal (`OutcomeUncertain`) can follow a
/// committed tx1, so the recovery row must survive it and the retry must
/// invalidate the old binding too. A definite pre-commit refusal owes no
/// invalidation and clears the row.
#[tokio::test]
async fn uncertain_promotion_rejection_keeps_the_recovery_row_for_the_retry() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    let unrelated_binding = core
        .add_binding(
            &principal,
            character_id.clone(),
            UNRELATED_WORLD.to_string(),
            None,
        )
        .await
        .expect("second binding")
        .binding
        .binding_id
        .as_str()
        .to_string();

    core.capture_character_pending_review(
        &principal,
        character_id.clone(),
        dto(capture_request("pend_uncertain", &binding_id)),
    )
    .await
    .expect("capture");
    core.review_character_memory(
        &principal,
        character_id.clone(),
        dto::<ReviewCharacterMemoryRequest>(
            serde_json::json!({ "binding_id": binding_id.clone() }),
        ),
    )
    .await
    .expect("review");
    let fragment_id = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .expect("list binding fragments")
        .fragments[0]
        .fragment_id
        .as_str()
        .to_string();

    seed_soul_narrative_cache(
        &env,
        &character_id,
        &[
            None,
            Some(binding_id.as_str()),
            Some(unrelated_binding.as_str()),
        ],
    )
    .await;

    // Block the publisher root so tx1 commits but publication fails
    // (`OutcomeUncertain`), the exact window the recovery row protects.
    let files_root =
        nexus_home_layout::operational_workspace_dir(&env.user_home, CREATOR, "default")
            .join(nexus_creator_memory::journal::FILES_DIR);
    let backup = env.user_home.join("memory-store.bak");
    std::fs::rename(&files_root, &backup).unwrap();
    std::fs::write(&files_root, b"blocked").unwrap();

    let failed = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id.clone(), 0)
        .await
        .expect_err("the failed publication surfaces as uncertain");
    assert!(
        matches!(failed, CoreError::Internal { .. }),
        "got {failed:?}"
    );

    let pool = db_pool(&env).await;
    assert_eq!(
        record_placement(&pool, &fragment_id).await,
        Some(("fact".to_string(), "shared".to_string(), None)),
        "tx1 committed before publication failed"
    );
    pool.close().await;
    assert_eq!(
        soul_invalidation_row(&env, &fragment_id).await.as_deref(),
        Some(binding_id.as_str()),
        "an uncertain rejection keeps the recovery row"
    );

    std::fs::remove_file(&files_root).unwrap();
    std::fs::rename(&backup, &files_root).unwrap();

    let retried = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id.clone(), 1)
        .await
        .expect_err("re-promotion conflicts");
    assert!(
        matches!(&retried, CoreError::ActorConflict { code, .. } if code == "character_fragment_already_shared"),
        "got {retried:?}"
    );
    assert_eq!(
        soul_narrative_scopes(&env, &character_id).await,
        vec![Some(unrelated_binding)],
        "the retry invalidated the shared and old-binding scopes"
    );
    assert_eq!(
        soul_invalidation_row(&env, &fragment_id).await,
        None,
        "the retry cleared the recovery row once the invalidation ran"
    );
}

/// A definite pre-commit promotion refusal (`SubjectFenced`) owes no SOUL
/// invalidation, so the recovery row is cleared.
#[tokio::test]
async fn definite_promotion_rejection_clears_the_recovery_row() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    core.capture_character_pending_review(
        &principal,
        character_id.clone(),
        dto(capture_request("pend_definite", &binding_id)),
    )
    .await
    .expect("capture");
    core.review_character_memory(
        &principal,
        character_id.clone(),
        dto::<ReviewCharacterMemoryRequest>(
            serde_json::json!({ "binding_id": binding_id.clone() }),
        ),
    )
    .await
    .expect("review");
    let fragment_id = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .expect("list binding fragments")
        .fragments[0]
        .fragment_id
        .as_str()
        .to_string();

    let pool = db_pool(&env).await;
    sqlx::query(
        "UPDATE memory_subjects SET status = 'fenced' \
         WHERE space_id = 'spc_local_default' AND subject_id = ?",
    )
    .bind(legacy_character_subject_id(&character_id))
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    let refused = core
        .promote_character_fragment(&principal, character_id.clone(), fragment_id.clone(), 0)
        .await
        .expect_err("a fenced subject refuses the promotion before commit");
    assert!(
        matches!(refused, CoreError::Internal { .. }),
        "got {refused:?}"
    );

    let pool = db_pool(&env).await;
    assert_eq!(
        record_placement(&pool, &fragment_id).await,
        Some(("fact".to_string(), "context".to_string(), Some(binding_id))),
        "the definite rejection wrote nothing"
    );
    pool.close().await;
    assert_eq!(
        soul_invalidation_row(&env, &fragment_id).await,
        None,
        "a definite pre-commit rejection clears the recovery row"
    );
}
/// Seed one binding-local provider `fact` with the given `nexus_legacy` block.
async fn seed_legacy_fact(env: &Env, record_id: &str, legacy: serde_json::Value) {
    let pool = db_pool(env).await;
    let content = serde_json::json!({
        "text": "a legacy fragment",
        "structured": { "nexus_legacy": legacy },
    });
    let provenance = serde_json::json!({
        "source_context_ids": [env.binding_id],
        "anchors": [],
        "captured_by": "test",
        "captured_at": "2026-01-01T00:00:00Z",
    });
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES (?, 'spc_local_default', ?, 'fact', ?, 'context', ?, ?, NULL, NULL, NULL, 1, \
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    )
    .bind(record_id)
    .bind(legacy_character_subject_id(&env.character_id))
    .bind(content.to_string())
    .bind(&env.binding_id)
    .bind(provenance.to_string())
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
}

/// A legacy bridge fragment row (`family: character_memory_fragments`) missing
/// its required `session_id` is reported as damaged metadata instead of being
/// dropped; an unrelated family stays unproven and is skipped.
#[tokio::test]
async fn damaged_legacy_family_fragment_is_reported_not_dropped() {
    let env = seed_env().await;
    let (core, principal) = open_core(&env).await;
    let character_id = env.character_id.clone();
    let binding_id = env.binding_id.clone();

    seed_legacy_fact(
        &env,
        "rec_unrelated_family",
        serde_json::json!({ "family": "memory_long_term" }),
    )
    .await;
    let unrelated = core
        .list_character_memory_fragments(
            &principal,
            character_id.clone(),
            Some(binding_id.clone()),
            50,
            0,
        )
        .await
        .expect("an unrelated family is unproven, not damaged");
    assert!(
        unrelated.fragments.is_empty(),
        "an unproven record is never served as a fragment"
    );

    seed_legacy_fact(
        &env,
        "lgc:character_memory_fragments:frag_damaged",
        serde_json::json!({
            "family": "character_memory_fragments",
            "fragment_id": "frag_damaged",
        }),
    )
    .await;
    let damaged = core
        .list_character_memory_fragments(&principal, character_id, Some(binding_id), 50, 0)
        .await
        .expect_err("a legacy family row missing its session identity must be reported");
    assert!(
        matches!(
            &damaged,
            CoreError::Internal { category } if category.starts_with("memory_fragment_metadata:")
        ),
        "got {damaged:?}"
    );
}
