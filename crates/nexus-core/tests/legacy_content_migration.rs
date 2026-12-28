//! P5 (plan `v228-n2-legacy-content-migration`, Task 1): the one-shot
//! legacy-content migration and its data-preservation proof (compass D7).
//!
//! Every scenario runs on a temp nexus home seeded with one row of **every**
//! named legacy family plus both bearers' `SOUL.md` and long-term memory files.
//! The proof is content equivalence, not "the migration ran":
//!
//! * the unified read path serves the same DTOs before and after the migration
//!   (stable external ids, no duplicate intermediate state);
//! * every legacy row's content is present in the provider tables and in the
//!   `memory-store/` projections;
//! * every legacy table and bearer file is byte-identical afterwards (D6);
//! * a completed re-run verifies its manifest and writes nothing;
//! * an already-adopted candidate, and an edit made before the pass through the
//!   rerouted entry points, are the provider's own successor and are accepted;
//!   a row at a legacy id without that legacy identity refuses
//!   `idempotency_conflict`; after the marker the legacy tables no longer reach
//!   any read or just-in-time adoption.

#![allow(clippy::too_many_lines)] // one end-to-end scenario per test

use std::path::{Path, PathBuf};

use nexus_core::{CoreAccess, CoreError, CoreOpenOptions, CoreService, LegacyMigrationStatus};
use nexus_creator_memory::bearer::MemoryBearerRef;
use nexus_creator_memory::{memory_io, LongTermMemory};
use nexus_local_db::kb_store::seed::{world_with, WorldSeed};
use nexus_local_db::writer_protocol::init_guarded_pool;
use nexus_local_db::{
    create_character_with_initial_binding, ensure_creator_row, CreateCharacterParams,
};
use serde_json::json;
use sqlx::SqlitePool;
use tempfile::TempDir;

mod common;

const CREATOR: &str = "ctr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const WORLD: &str = "wld_worldA";
const WORLD_B: &str = "wld_worldB";
const CREATOR_SOUL: &str = "# Soul\n\nLegacy creator soul document.\n";
const CHARACTER_SOUL: &str = "# Character soul\n\nLegacy character soul document.\n";
const FRAGMENT_TEXT: &str = "Legacy creator fragment summary text.";
const CHARACTER_FRAGMENT_TEXT: &str = "Legacy binding-local character fragment text.";
const CREATOR_NARRATIVE_TEXT: &str = "Legacy creator soul narrative.";
const CHARACTER_NARRATIVE_TEXT: &str = "Legacy character soul narrative.";
const LONG_TERM_BODY: &str = "Legacy creator long-term body.";
/// The Character's authored body opens with a blank line and indentation: the
/// parser trims that prefix, so the migration must serve the authored bytes.
const CHARACTER_LONG_TERM_BODY: &str = "\n    Legacy character long-term body.\n";
const PENDING_DIGEST: &str = "Legacy creator pending review raw digest long enough to classify.";
/// The digest an interrupted pre-fix Character capture left on its legacy queue
/// row (B2's stock state, compass D16).
const STOCK_DIGEST: &str = "The interrupted attempt's own pending digest, long enough to classify.";

/// Every legacy memory table the migration must preserve, in a stable order.
const LEGACY_TABLES: [&str; 7] = [
    "memory_pending_review",
    "memory_fragments",
    "memory_soul_narratives",
    "character_memory_pending_review",
    "character_memory_fragments",
    "character_soul_narratives",
    "character_run_captures",
];

struct Env {
    _tmp: TempDir,
    home: PathBuf,
    db_path: PathBuf,
    character_id: String,
    binding_id: String,
}

fn seed_env() -> Env {
    let common::TestHome {
        _tmp: tmp,
        user_home: home,
        db_path,
    } = common::seed_home(CREATOR, "default");
    Env {
        _tmp: tmp,
        home,
        db_path,
        character_id: String::new(),
        binding_id: String::new(),
    }
}

async fn seed_world(pool: &SqlitePool, world_id: &str) {
    world_with(
        pool,
        WorldSeed::new(world_id, CREATOR, world_id, world_id).with_workspace_id("wrk"),
    )
    .await;
}

/// Seed the workspace shell and one row of every legacy memory family.
///
/// The whole seed runs through one engine-mode writer: `character_run_captures`
/// is engine-owned, while an engine writer is also admitted by every direct-mode
/// guard, so one session seeds all of them.
async fn seed_legacy_home() -> Env {
    let mut env = seed_env();
    let guarded = common::engine_pool(&env.db_path, CREATOR).await;
    let pool = guarded.clone_pool();
    ensure_creator_row(&pool, CREATOR, "Owner").await.unwrap();
    seed_world(&pool, WORLD).await;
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
    env.character_id = created.character.character_id;
    env.binding_id = created.binding.binding_id;

    nexus_local_db::memory_fragment::create_fragment(
        &pool,
        &nexus_local_db::memory_fragment::MemoryFragmentRecord {
            fragment_id: "frag_legacy".to_string(),
            session_id: "sess_legacy".to_string(),
            creator_id: CREATOR.to_string(),
            keywords: serde_json::json!(["kw_legacy"]).to_string(),
            summary: FRAGMENT_TEXT.to_string(),
            created_at: "2026-03-01T00:00:00Z".to_string(),
            ttl: None,
            world_id: Some(WORLD.to_string()),
        },
    )
    .await
    .unwrap();
    nexus_local_db::create_pending_review(
        &pool,
        &nexus_local_db::PendingReviewRecord {
            pending_id: "pend_legacy".to_string(),
            session_id: "sess_pend_legacy".to_string(),
            creator_id: CREATOR.to_string(),
            world_id: Some(WORLD.to_string()),
            task_kind: "research".to_string(),
            raw_digest: PENDING_DIGEST.to_string(),
            created_at: "2026-03-01T00:00:02Z".to_string(),
        },
    )
    .await
    .unwrap();
    for (world, narrative, fingerprint) in [
        (None, Some(CREATOR_NARRATIVE_TEXT), None),
        (Some(WORLD), None, Some("stats-only-fingerprint")),
    ] {
        nexus_local_db::upsert_soul_narrative(
            &pool,
            &nexus_local_db::SoulNarrativeRecord {
                creator_id: CREATOR.to_string(),
                world_id: world.map(str::to_string),
                narrative: narrative.map(str::to_string),
                generated_at: narrative.map(|_| "2026-03-01T00:00:03Z".to_string()),
                fragment_count_at_generation: 1,
                max_fragment_created_at_at_generation: None,
                distinct_keyword_count_cache: 1,
                stats_fingerprint: fingerprint.map(str::to_string),
                created_at: "2026-03-01T00:00:03Z".to_string(),
                updated_at: "2026-03-01T00:00:03Z".to_string(),
            },
        )
        .await
        .unwrap();
    }

    nexus_local_db::create_character_fragment(
        &pool,
        CREATOR,
        &nexus_local_db::NewCharacterMemoryFragment {
            fragment_id: "hfrag_legacy".to_string(),
            session_id: "hsess_legacy".to_string(),
            character_id: env.character_id.clone(),
            actor_world_binding_id: Some(env.binding_id.clone()),
            keywords: serde_json::json!(["kw_binding"]).to_string(),
            summary: CHARACTER_FRAGMENT_TEXT.to_string(),
            created_at: "2026-03-02T00:00:00Z".to_string(),
            ttl: None,
        },
    )
    .await
    .unwrap();
    nexus_local_db::create_character_pending_review(
        &pool,
        CREATOR,
        &nexus_local_db::CharacterPendingReviewRecord {
            pending_id: "pend_char_legacy".to_string(),
            session_id: "hsess_pend_legacy".to_string(),
            character_id: env.character_id.clone(),
            actor_world_binding_id: Some(env.binding_id.clone()),
            task_kind: "chapter".to_string(),
            raw_digest: PENDING_DIGEST.to_string(),
            created_at: "2026-03-02T00:00:02Z".to_string(),
            source_operation_id: Some("op_pending_source".to_string()),
        },
    )
    .await
    .unwrap();
    nexus_local_db::upsert_character_soul_narrative(
        &pool,
        CREATOR,
        &nexus_local_db::CharacterSoulNarrativeRecord {
            character_id: env.character_id.clone(),
            actor_world_binding_id: Some(env.binding_id.clone()),
            narrative: Some(CHARACTER_NARRATIVE_TEXT.to_string()),
            generated_at: Some("2026-03-02T00:00:03Z".to_string()),
            fragment_count_at_generation: 1,
            max_fragment_created_at_at_generation: None,
            distinct_keyword_count_cache: 1,
            stats_fingerprint: None,
            created_at: "2026-03-02T00:00:03Z".to_string(),
            updated_at: "2026-03-02T00:00:03Z".to_string(),
        },
    )
    .await
    .unwrap();
    let lifecycle_epoch: i64 =
        sqlx::query_scalar("SELECT lifecycle_epoch FROM characters WHERE character_id = ?")
            .bind(&env.character_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    nexus_local_db::capture_character_run(
        &pool,
        CREATOR,
        nexus_local_db::RunCaptureInput {
            operation_id: "op_run_legacy",
            session_id: "sess_run_legacy",
            character_id: &env.character_id,
            binding_id: &env.binding_id,
            pending_id: "pend_run_legacy",
            raw_digest: PENDING_DIGEST,
            captured_at: "2026-03-02T00:00:04Z",
            lifecycle_epoch,
        },
    )
    .await
    .unwrap();
    pool.close().await;
    drop(guarded);

    let creator = MemoryBearerRef::Creator(CREATOR);
    let mut memory = LongTermMemory::new("story_summary");
    memory.set_body(LONG_TERM_BODY);
    memory_io::save_memory(&env.home, creator, "legacy-memory", &memory).unwrap();
    std::fs::write(creator.soul_path(&env.home), CREATOR_SOUL).unwrap();

    let character = MemoryBearerRef::Character {
        owner_creator_id: CREATOR,
        character_id: &env.character_id,
    };
    let mut character_memory = LongTermMemory::new("fact");
    character_memory.set_body(CHARACTER_LONG_TERM_BODY);
    memory_io::save_memory(
        &env.home,
        character,
        "legacy-character-memory",
        &character_memory,
    )
    .unwrap();
    std::fs::write(character.soul_path(&env.home), CHARACTER_SOUL).unwrap();
    env
}

async fn open_core(env: &Env) -> (CoreService, nexus_core::Principal) {
    let core = CoreService::open(CoreOpenOptions {
        user_home: env.home.clone(),
        access: CoreAccess::EngineOwner,
        memory: None,
    })
    .await
    .unwrap();
    let principal = core.active_principal().await.unwrap();
    (core, principal)
}

async fn plain_pool(env: &Env) -> SqlitePool {
    common::plain_pool(&env.db_path).await
}

async fn count(pool: &SqlitePool, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Every row of one legacy table rendered as a JSON array (`quote()` keeps the
/// SQLite type of each value; ordering by that rendering keeps the snapshot
/// independent of storage order).
async fn table_rows(pool: &SqlitePool, table: &str) -> Vec<String> {
    let columns: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT name FROM pragma_table_info('{table}')"
    )))
    .fetch_all(pool)
    .await
    .unwrap();
    let rendered = columns
        .iter()
        .map(|column| format!("quote(\"{column}\")"))
        .collect::<Vec<_>>()
        .join(", ");
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT json_array({rendered}) FROM \"{table}\" ORDER BY 1"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Every legacy memory table's content, as one comparable value.
async fn legacy_tables(pool: &SqlitePool) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::with_capacity(LEGACY_TABLES.len());
    for table in LEGACY_TABLES {
        out.push((table.to_string(), table_rows(pool, table).await));
    }
    out
}

/// The index of one column in [`table_rows`]' rendering of a table (the
/// columns are `pragma_table_info`'s order).
async fn column_index(pool: &SqlitePool, table: &str, column: &str) -> usize {
    sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
        "SELECT name FROM pragma_table_info('{table}')"
    )))
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .position(|name| name == column)
    .unwrap_or_else(|| panic!("{table} carries the {column} column"))
}

/// One row's cells as a canonical JSON string, so two renderings compare byte
/// for byte.
fn canonical(cells: &[serde_json::Value]) -> String {
    serde_json::Value::Array(cells.to_vec()).to_string()
}

/// [`table_rows`] rows as canonical cell arrays, in a stable order that does not
/// depend on the rendered text.
fn row_cells(rows: &[String]) -> Vec<String> {
    let mut cells: Vec<String> = rows
        .iter()
        .map(|row| {
            canonical(
                &serde_json::from_str::<Vec<serde_json::Value>>(row)
                    .expect("table_rows renders a JSON array"),
            )
        })
        .collect();
    cells.sort();
    cells
}

/// [`row_cells`] with the `binding` column of every row that held `released`
/// rendered the way SQLite renders a NULL there (`quote(NULL)` is the text
/// `NULL`): the comparison a provenance release must satisfy — every content
/// column byte-identical, and every other row untouched.
///
/// `revision` names the row's OCC counter where the table's own writer-protocol
/// trigger bumps it on every update
/// (`bump_character_memory_fragments_revision`, D14's schema-owned audit
/// column): that derived `revision + 1` is the release's only other effect,
/// never a content rewrite.
fn released_cells(
    rows: &[String],
    binding: usize,
    released: &str,
    revision: Option<usize>,
) -> Vec<String> {
    let released = serde_json::Value::String(format!("'{released}'"));
    let mut cells: Vec<String> = rows
        .iter()
        .map(|row| {
            let mut cells: Vec<serde_json::Value> =
                serde_json::from_str(row).expect("table_rows renders a JSON array");
            if cells[binding] == released {
                cells[binding] = serde_json::Value::String("NULL".to_string());
                if let Some(revision) = revision {
                    let current: i64 = cells[revision]
                        .as_str()
                        .and_then(|raw| raw.parse().ok())
                        .expect("the OCC revision renders as an integer");
                    cells[revision] = serde_json::Value::String((current + 1).to_string());
                }
            }
            canonical(&cells)
        })
        .collect();
    cells.sort();
    cells
}

fn files_under(root: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("bearer entry").path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            let bytes = std::fs::read(&path).expect("bearer bytes");
            out.push((path, bytes));
        }
    }
}

/// The legacy memory bearer files of both bearers — `SOUL.md` and every
/// `memory/long-term/*.md` — bytes included, in path order.
fn bearer_files(env: &Env) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for bearer in [
        MemoryBearerRef::Creator(CREATOR),
        MemoryBearerRef::Character {
            owner_creator_id: CREATOR,
            character_id: &env.character_id,
        },
    ] {
        let soul = bearer.soul_path(&env.home);
        files.push((soul.clone(), std::fs::read(&soul).expect("SOUL bytes")));
        let long_term = bearer
            .validated_long_term_memory_dir(&env.home)
            .expect("bearer ids");
        files_under(&long_term, &mut files);
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    files
}

/// One `memory-store/` projection file as text.
fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("utf-8 projection")
}

fn assert_core_conflict(error: CoreError, code: &str) {
    match error {
        CoreError::ActorConflict { code: got, .. } => assert_eq!(got, code, "conflict code"),
        other => panic!("expected ActorConflict {code}, got {other:?}"),
    }
}

/// Every JSON document one column holds, in id order.
async fn contents(pool: &SqlitePool, sql: &str) -> Vec<serde_json::Value> {
    let raw: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .fetch_all(pool)
        .await
        .unwrap();
    raw.iter()
        .map(|value| serde_json::from_str(value).expect("stored JSON"))
        .collect()
}

/// The `nexus_legacy` block of one projected content, or null.
fn legacy(content: &serde_json::Value) -> serde_json::Value {
    content
        .pointer("/structured/nexus_legacy")
        .cloned()
        .unwrap_or_default()
}

/// Assert `expected`'s fields equal the projected `nexus_legacy` block's.
fn assert_legacy(content: &serde_json::Value, expected: &serde_json::Value, label: &str) {
    let block = legacy(content);
    for (field, want) in expected.as_object().expect("expected legacy fields") {
        assert_eq!(&block[field], want, "{label}.{field}: {content}");
    }
}

/// PR-F1: the same for a `SOUL.md` edited before the pass. The profile write
/// creates the provider row instead of adopting a projection, so its document
/// and revision are the provider's own successor as well.
#[tokio::test]
async fn migration_accepts_a_soul_edit_made_before_the_pass() {
    const EDITED_SOUL: &str = "# Soul\n\nEdited before the migration.\n";
    let env = seed_legacy_home().await;
    let (core, principal) = open_core(&env).await;
    let files_before = bearer_files(&env);

    core.set_creator_soul(&principal, EDITED_SOUL, None)
        .await
        .expect("the pre-migration SOUL write");

    let migration = core.migrate_legacy_content(&principal).await.unwrap();
    assert_eq!(migration.status, LegacyMigrationStatus::Migrated);
    let rerun = core.migrate_legacy_content(&principal).await.unwrap();
    assert_eq!(rerun.status, LegacyMigrationStatus::AlreadyComplete);
    assert_eq!(rerun.digest, migration.digest, "the same served snapshot");

    let soul = core
        .get_creator_soul(&principal)
        .await
        .unwrap()
        .expect("the edited SOUL is listed");
    assert_eq!(
        soul.document.body, EDITED_SOUL,
        "provider-only SOUL reads serve the edit"
    );
    assert_eq!(
        bearer_files(&env),
        files_before,
        "the write never touches `SOUL.md`"
    );
}

/// The successor rule is bounded by identity: a row that sits at a legacy id
/// without the bridge's own provenance is unrelated content, so the pass
/// refuses instead of absorbing it into the marker.
#[tokio::test]
async fn a_row_without_the_legacy_identity_at_a_legacy_id_refuses_the_pass() {
    let env = seed_legacy_home().await;
    let (core, principal) = open_core(&env).await;
    core.migrate_legacy_content(&principal).await.unwrap();

    let record_id = "lgc:memory_fragments:frag_legacy";
    let rewritten = sqlx::query(
        "UPDATE memory_records \
         SET provenance_json = '{\"captured_by\":\"someone-else\"}' WHERE record_id = ?",
    )
    .bind(record_id)
    .execute(core.pool())
    .await
    .unwrap();
    assert_eq!(rewritten.rows_affected(), 1, "the migrated fragment exists");
    sqlx::query("DELETE FROM memory_provider_meta WHERE key = ?")
        .bind(nexus_memory_provider::legacy::legacy_migration_key(
            nexus_memory_provider::DEFAULT_SPACE_ID,
        ))
        .execute(core.pool())
        .await
        .unwrap();

    let refused = core.migrate_legacy_content(&principal).await.unwrap_err();
    assert_core_conflict(refused, "idempotency_conflict");
    let pool = plain_pool(&env).await;
    assert_eq!(
        count(&pool, "SELECT COUNT(*) FROM memory_journal").await,
        1,
        "a refused pass journals nothing new"
    );
    pool.close().await;
}

/// After the marker every read is provider-only: a legacy row written afterwards
/// reaches neither the merged read nor the just-in-time adoption path.
#[tokio::test]
async fn markers_turn_reads_and_adoption_provider_only() {
    let env = seed_legacy_home().await;
    let (core, principal) = open_core(&env).await;
    core.migrate_legacy_content(&principal).await.unwrap();
    drop(core);

    let guarded = init_guarded_pool(&env.db_path, CREATOR).await.unwrap();
    let pool = guarded.clone_pool();
    nexus_local_db::memory_fragment::create_fragment(
        &pool,
        &nexus_local_db::memory_fragment::MemoryFragmentRecord {
            fragment_id: "frag_after_marker".to_string(),
            session_id: "sess_after".to_string(),
            creator_id: CREATOR.to_string(),
            keywords: serde_json::json!(["kw_after"]).to_string(),
            summary: "Legacy row written after the migration.".to_string(),
            created_at: "2026-04-01T00:00:00Z".to_string(),
            ttl: None,
            world_id: None,
        },
    )
    .await
    .unwrap();
    nexus_local_db::create_pending_review(
        &pool,
        &nexus_local_db::PendingReviewRecord {
            pending_id: "pend_after_marker".to_string(),
            session_id: "sess_pend_after".to_string(),
            creator_id: CREATOR.to_string(),
            world_id: None,
            task_kind: "research".to_string(),
            raw_digest: "Late legacy digest that must not reach any read.".to_string(),
            created_at: "2026-04-01T00:00:01Z".to_string(),
        },
    )
    .await
    .unwrap();
    pool.close().await;
    drop(guarded);

    let (core, principal) = open_core(&env).await;
    let fragments = serde_json::to_value(
        core.list_memory_fragments(&principal, None, None, 100)
            .await
            .unwrap(),
    )
    .unwrap();
    let rendered = serde_json::to_string(&fragments).unwrap();
    assert!(
        !rendered.contains("frag_after_marker"),
        "a post-marker legacy row never resurfaces through the bridge: {rendered}"
    );
    assert!(matches!(
        core.delete_pending_review(&principal, "pend_after_marker".to_string())
            .await,
        Err(CoreError::NotFound { .. })
    ));
    let refused = core.migrate_legacy_content(&principal).await.unwrap_err();
    assert_core_conflict(refused, "idempotency_conflict");
}

/// P3-F3: the manifest covers the source bytes, so a rewrite of bytes the
/// parsed view drops — an authored YAML comment, a blank first body line — is a
/// changed snapshot, never a silent no-op.
#[tokio::test]
async fn a_long_term_byte_change_outside_the_parsed_view_refuses_the_rerun() {
    let env = seed_legacy_home().await;
    let (core, principal) = open_core(&env).await;
    core.migrate_legacy_content(&principal).await.unwrap();

    let creator = MemoryBearerRef::Creator(CREATOR);
    let path = creator.long_term_memory_path(&env.home, "legacy-memory");
    let source = std::fs::read_to_string(&path).expect("long-term file");
    let (front, body) = source.split_once("\n---\n").expect("frontmatter framing");
    let changed = format!("{front}\n# an authored comment\n---\n\n{body}");
    let before = LongTermMemory::parse(&source).expect("parsed before");
    let after = LongTermMemory::parse(&changed).expect("parsed after");
    assert_eq!(
        after.frontmatter, before.frontmatter,
        "the parsed frontmatter is unchanged"
    );
    assert_eq!(after.body, before.body, "the parsed body is unchanged");
    assert_ne!(changed, source, "the file's bytes did change");
    std::fs::write(&path, &changed).expect("rewrite the source file");

    let refused = core.migrate_legacy_content(&principal).await.unwrap_err();
    assert_core_conflict(refused, "idempotency_conflict");
}

/// P5-F4: the marker records the values provider-only reads served when it was
/// written, so a provider row that moved afterwards is a drift conflict — the
/// re-run may not silently adopt it as the recorded snapshot.
#[tokio::test]
async fn a_provider_row_that_moved_after_the_pass_refuses_the_rerun() {
    let env = seed_legacy_home().await;
    let (core, principal) = open_core(&env).await;
    core.migrate_legacy_content(&principal).await.unwrap();

    let record_id = "lgc:memory_fragments:frag_legacy";
    let bumped = sqlx::query(
        "UPDATE memory_records SET revision = revision + 1, \
         updated_at = '2026-05-01T00:00:00Z' WHERE record_id = ?",
    )
    .bind(record_id)
    .execute(core.pool())
    .await
    .unwrap();
    assert_eq!(bumped.rows_affected(), 1, "the migrated fragment exists");
    let content_before: String =
        sqlx::query_scalar("SELECT content_json FROM memory_records WHERE record_id = ?")
            .bind(record_id)
            .fetch_one(core.pool())
            .await
            .unwrap();
    let marker_sql =
        "SELECT value FROM memory_provider_meta WHERE key = 'legacy_content_migration:spc_local_default'";
    let marker_before: String = sqlx::query_scalar(marker_sql)
        .fetch_one(core.pool())
        .await
        .unwrap();

    let refused = core.migrate_legacy_content(&principal).await.unwrap_err();
    assert_core_conflict(refused, "idempotency_conflict");

    let pool = plain_pool(&env).await;
    let content_after: String =
        sqlx::query_scalar("SELECT content_json FROM memory_records WHERE record_id = ?")
            .bind(record_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(content_after, content_before, "the provider keeps its row");
    assert_eq!(
        count(
            &pool,
            "SELECT COUNT(*) FROM memory_records WHERE record_id = 'lgc:memory_fragments:frag_legacy' AND revision = 2",
        )
        .await,
        1,
        "the provider keeps its metadata"
    );
    let marker_after: String = sqlx::query_scalar(marker_sql)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        marker_after, marker_before,
        "a refused re-run leaves the recorded marker as it was"
    );
    pool.close().await;
}

/// I-000507: a refused pass names the migration it refused, not a resource the
/// other provider entry points used to inherit from the shared conversion.
#[tokio::test]
async fn a_refused_pass_names_the_migration_resource() {
    let env = seed_legacy_home().await;
    let (core, principal) = open_core(&env).await;
    let revoked = sqlx::query(
        "UPDATE memory_grants SET revoked_at = '2026-01-01T00:00:00Z' WHERE space_id = ?",
    )
    .bind(nexus_memory_provider::DEFAULT_SPACE_ID)
    .execute(core.pool())
    .await
    .unwrap();
    assert_eq!(
        revoked.rows_affected(),
        1,
        "the bootstrap admin grant exists"
    );

    let refused = core.migrate_legacy_content(&principal).await.unwrap_err();
    match refused {
        CoreError::ForbiddenReason { resource, reason } => {
            assert_eq!(
                resource, "memory: migrate-legacy",
                "the refusing entry point"
            );
            assert!(
                reason.contains("holds no grant"),
                "the reason names the missing coverage: {reason}"
            );
        }
        other => panic!("expected a forbidden reason, got {other:?}"),
    }
}
