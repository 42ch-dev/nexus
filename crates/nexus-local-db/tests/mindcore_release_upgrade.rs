//! ADR 2026-11-21 criterion 9 (`I-000752`) — published-release upgrade fidelity.
//!
//! Covers the `MindCore` 0.5.0 settlement migrations (`20261201000001` through
//! `20261210000003`) on a populated schema-39 `state.db`.

#![allow(clippy::unwrap_used)]

use nexus_local_db::kb_store::seed::{world_with, WorldSeed};
use nexus_local_db::{read_versions, seed_versions, DB_SCHEMA_VERSION};
use sqlx::migrate::{Migration, Migrator};
use sqlx::SqlitePool;

const MEMORY_EXTENSIONS_MIGRATION_VERSION: i64 = 20_261_201_000_001;

const CREATOR: &str = "ctr_upgrade_owner";
const WORLD: &str = "wld_mindcore_upgrade";
const CARRIER: &str = "kb_mindcore_upgrade_carrier";
const SPACE: &str = "space-upgrade";
const CANDIDATE: &str = "cand-upgrade";
const RECORD: &str = "rec-upgrade";

async fn fresh_pool() -> (SqlitePool, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.path().join("test.db").display());
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    // SAFETY: test-only — enables FK enforcement on the fresh fixture pool.
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .unwrap();
    (pool, dir)
}

fn pre_mindcore_migrator() -> Migrator {
    let full = sqlx::migrate!("./migrations");
    let pre: Vec<Migration> = full
        .migrations
        .iter()
        .filter(|m| m.version < MEMORY_EXTENSIONS_MIGRATION_VERSION)
        .cloned()
        .collect();
    Migrator::with_migrations(pre)
}

async fn run_pre_migrator(pool: &SqlitePool) {
    let mut conn = pool.acquire().await.unwrap();
    // Runner hook for `20260918000001_holder_registry.sql`: the migration
    // requires this connection-local staging table and aborts without it.
    sqlx::raw_sql(
        "CREATE TEMP TABLE IF NOT EXISTS _v1191_holder_digest_staging (
            subject_kind TEXT NOT NULL CHECK (subject_kind IN ('creator', 'character')),
            subject_id TEXT NOT NULL,
            holder_entry_id TEXT NOT NULL,
            PRIMARY KEY (subject_kind, subject_id),
            UNIQUE (holder_entry_id))",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    pre_mindcore_migrator()
        .run_direct(None, &mut *conn, false)
        .await
        .unwrap();
}

async fn open_writer_pool(
    path: &std::path::Path,
    writer_id: &str,
    migration_epoch: i64,
) -> SqlitePool {
    let context = nexus_storage_guard::WriterConnectionContext {
        writer_id: writer_id.to_owned(),
        protocol_version: 1,
        mode: nexus_storage_guard::WriterMode::Migration,
        migration_epoch,
        engine_epoch: None,
    };
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(move |conn, _| {
            let context = context.clone();
            Box::pin(async move {
                nexus_storage_guard::install_writer_functions(conn, context, None).await
            })
        })
        .connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap()
}

async fn activate_writer_epoch(path: &std::path::Path) {
    let bootstrap = open_writer_pool(path, "test-bootstrap", 0).await;
    // SAFETY: test-only — registers the bootstrap writer row in the fixed migration table.
    sqlx::query(
        "INSERT INTO core_writer_registration (writer_id, migration_epoch, engine_epoch, mode, creator_id, workspace_identity) VALUES ('test-bootstrap', 0, NULL, 'migration', 'bootstrap', 'test')",
    )
    .execute(&bootstrap)
    .await
    .unwrap();
    // SAFETY: test-only — advances the fixed workspace gate epoch to 1 for seeding.
    sqlx::query(
        "UPDATE core_workspace_gate SET migration_epoch = 1 WHERE pk = 1 AND migration_epoch = 0",
    )
    .execute(&bootstrap)
    .await
    .unwrap();
    bootstrap.close().await;
}

async fn seed_schema_39_store(path: &std::path::Path) {
    activate_writer_epoch(path).await;
    let writer = open_writer_pool(path, "test-seed", 1).await;
    // SAFETY: test-only — registers the seed writer row in the fixed migration table.
    sqlx::query(
        "INSERT INTO core_writer_registration (writer_id, migration_epoch, engine_epoch, mode, creator_id, workspace_identity) VALUES ('test-seed', 1, NULL, 'migration', 'bootstrap', 'test')",
    )
    .execute(&writer)
    .await
    .unwrap();

    world_with(
        &writer,
        WorldSeed::new(WORLD, CREATOR, "MindCore Upgrade", "mindcore-upgrade"),
    )
    .await;
    // SAFETY: test-only — seeds a schema-39 carrier row for upgrade preservation.
    sqlx::query(
        "INSERT INTO kb_key_blocks \
         (key_block_id, owner_kind, world_id, block_type, canonical_name, status, revision, \
          body_json, created_at, modules_json, extensions_nexus_json) \
         VALUES (?, 'world', ?, 'item', 'MindCore Upgrade Carrier', 'confirmed', 1, \
                 '{\"summary\":\"upgrade carrier\"}', datetime('now'), \
                 '{\"cognition\":{\"records\":[],\"world_facts\":[],\"extensions\":{}}}', '{}')",
    )
    .bind(CARRIER)
    .bind(WORLD)
    .execute(&writer)
    .await
    .unwrap();

    // SAFETY: test-only — seeds a schema-39 memory space row for upgrade preservation.
    sqlx::query(
        "INSERT INTO memory_spaces \
         (space_id, display_name, authority_host_id, authority_generation, status, revision, created_at) \
         VALUES (?, 'Upgrade Space', 'host-upgrade', 1, 'active', 1, '2026-12-29T00:00:00Z')",
    )
    .bind(SPACE)
    .execute(&writer)
    .await
    .unwrap();
    // Schema 39 predates `extensions_json` on the two content tables.
    // SAFETY: test-only — seeds a schema-39 candidate row for upgrade preservation.
    sqlx::query(
        "INSERT INTO memory_candidates \
         (candidate_id, space_id, subject_id, capture_visibility, capture_context_id, kind, \
          content_json, provenance_json, classification_json, status, consumed_by_json, \
          content_digest, occurred_at, expires_at, revision, created_at) \
         VALUES (?, ?, 'subject-upgrade', 'shared', NULL, 'fact', \
                 '{\"text\":\"pending upgrade\"}', '{}', '{}', 'pending', NULL, NULL, \
                 '2026-12-29T00:00:00Z', NULL, 1, '2026-12-29T00:00:00Z')",
    )
    .bind(CANDIDATE)
    .bind(SPACE)
    .execute(&writer)
    .await
    .unwrap();
    // SAFETY: test-only — seeds a schema-39 memory record row for upgrade preservation.
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, scope_context_id, \
          provenance_json, import_ref_json, occurred_at, tombstone_json, revision, created_at, updated_at) \
         VALUES (?, ?, 'subject-upgrade', 'fact', '{\"text\":\"retained upgrade\"}', 'shared', \
                 NULL, '{}', NULL, '2026-12-29T00:00:00Z', NULL, 1, \
                 '2026-12-29T00:00:00Z', '2026-12-29T00:00:00Z')",
    )
    .bind(RECORD)
    .bind(SPACE)
    .execute(&writer)
    .await
    .unwrap();
    // SAFETY: test-only — stamps the seeded fixture as schema 39.
    sqlx::query("UPDATE workspace_meta SET value = '39' WHERE key = 'db_schema_version'")
        .execute(&writer)
        .await
        .unwrap();
    writer.close().await;
}

async fn table_exists(pool: &SqlitePool, name: &str) -> bool {
    let count: i64 =
        // SAFETY: test-only — sqlite_master existence check for a migrated table.
        sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
    count == 1
}

async fn applied_migrations_below(pool: &SqlitePool) -> Vec<(i64, Vec<u8>)> {
    // SAFETY: test-only — reads pre-upgrade migration rows from the fixed sqlx table.
    sqlx::query_as(
        "SELECT version, checksum FROM _sqlx_migrations WHERE version < ? ORDER BY version",
    )
    .bind(MEMORY_EXTENSIONS_MIGRATION_VERSION)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn assert_seeded_rows_preserved(pool: &SqlitePool) {
    let space: (String,) =
        // SAFETY: test-only — row assertion against the migrated memory_spaces table.
        sqlx::query_as("SELECT display_name FROM memory_spaces WHERE space_id = ?")
            .bind(SPACE)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(space.0, "Upgrade Space");

    let candidate: (String, String) =
        // SAFETY: test-only — row assertion against the migrated memory_candidates table.
        sqlx::query_as(
        "SELECT content_json, extensions_json FROM memory_candidates WHERE candidate_id = ?",
    )
    .bind(CANDIDATE)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        candidate,
        ("{\"text\":\"pending upgrade\"}".to_owned(), "{}".to_owned())
    );

    let record: (String, String) =
        // SAFETY: test-only — row assertion against the migrated memory_records table.
        sqlx::query_as(
        "SELECT content_json, extensions_json FROM memory_records WHERE record_id = ?",
    )
    .bind(RECORD)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        record,
        (
            "{\"text\":\"retained upgrade\"}".to_owned(),
            "{}".to_owned()
        )
    );

    let carrier: (String, String, String, i64) =
        // SAFETY: test-only — row assertion against the migrated kb_key_blocks table.
        sqlx::query_as(
        "SELECT owner_kind, world_id, body_json, revision FROM kb_key_blocks WHERE key_block_id = ?",
    )
    .bind(CARRIER)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        carrier,
        (
            "world".to_owned(),
            WORLD.to_owned(),
            "{\"summary\":\"upgrade carrier\"}".to_owned(),
            1
        )
    );
}

#[tokio::test]
async fn adopted_store_upgrades_without_recreation() {
    let (pre_pool, dir) = fresh_pool().await;
    run_pre_migrator(&pre_pool).await;
    drop(pre_pool);

    let db_path = dir.path().join("test.db");
    seed_schema_39_store(&db_path).await;

    let pool = nexus_local_db::open_pool(&db_path).await.unwrap();
    let schema_version: (String,) =
        // SAFETY: test-only — reads the seeded schema version from workspace_meta.
        sqlx::query_as("SELECT value FROM workspace_meta WHERE key = 'db_schema_version'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(schema_version.0, "39");

    let pre_applied = applied_migrations_below(&pool).await;
    assert!(
        !pre_applied.is_empty(),
        "schema-39 fixture must record its applied migrations"
    );

    nexus_local_db::run_migrations(&pool)
        .await
        .expect("upgrade must not refuse checksums or recreate the store");
    seed_versions(&pool).await.unwrap();

    let versions = read_versions(&pool).await.unwrap();
    assert_eq!(versions.db_schema_version, DB_SCHEMA_VERSION);
    assert_eq!(versions.db_schema_version, 44);

    let post_applied = applied_migrations_below(&pool).await;
    assert_eq!(
        post_applied, pre_applied,
        "pre-upgrade migration rows and checksums must be preserved verbatim"
    );

    for table in [
        "memory_embedding_vectors",
        "memory_absorb_decisions",
        "cognition_records",
        "cognition_carrier_heads",
    ] {
        assert!(table_exists(&pool, table).await, "missing table: {table}");
    }
    assert!(
        !table_exists(&pool, "knowledge_entries").await,
        "the upgraded store must not contain knowledge_entries"
    );

    assert_seeded_rows_preserved(&pool).await;
    pool.close().await;
}
