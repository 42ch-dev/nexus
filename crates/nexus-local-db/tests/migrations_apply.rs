#[tokio::test]
async fn all_migrations_apply_to_fresh_db() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let pool = nexus_local_db::open_pool(tmp.path()).await.unwrap();
    nexus_local_db::run_migrations(&pool).await.unwrap();

    for table in [
        "workspace_meta",
        "creators",
        "auth_tokens",
        "acp_tool_audit_log",
        "acp_sessions",
        "local_identities",
        "peer_hosts",
    ] {
        // SAFETY: test-only — queries sqlite_master to verify migration table existence.
        let found: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?")
                .bind(table)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(found.0, 1, "missing table: {table}");
    }

    // SAFETY: test-only — read-back verification of seeded version metadata.
    let v: (String,) =
        sqlx::query_as("SELECT value FROM workspace_meta WHERE key='db_schema_version'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(v.0, "4");

    // ADR 2026-11-21 criterion 6: the final migrated database has no second
    // knowledge authority beside `kb_key_blocks`.
    // SAFETY: test-only — sqlite_master existence check for a retired table.
    let knowledge_entries: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='knowledge_entries'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        knowledge_entries.0, 0,
        "the final migrated database must not contain knowledge_entries"
    );
}

#[tokio::test]
async fn migrations_are_idempotent() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let pool = nexus_local_db::open_pool(tmp.path()).await.unwrap();
    nexus_local_db::run_migrations(&pool).await.unwrap();

    // SAFETY: test-only — snapshot of applied-migration bookkeeping.
    let migrations_before: Vec<(i64, String, bool, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, success, checksum FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // SAFETY: test-only — read-back of the version row the dispatcher seeds.
    let version_before: (String,) =
        sqlx::query_as("SELECT value FROM workspace_meta WHERE key = 'db_schema_version'")
            .fetch_one(&pool)
            .await
            .unwrap();

    nexus_local_db::run_migrations(&pool).await.unwrap();

    // SAFETY: test-only — post-call snapshot of the same bookkeeping.
    let migrations_after: Vec<(i64, String, bool, Vec<u8>)> = sqlx::query_as(
        "SELECT version, description, success, checksum FROM _sqlx_migrations ORDER BY version",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // SAFETY: test-only — post-call read-back of the version row.
    let version_after: (String,) =
        sqlx::query_as("SELECT value FROM workspace_meta WHERE key = 'db_schema_version'")
            .fetch_one(&pool)
            .await
            .unwrap();

    assert!(
        !migrations_before.is_empty(),
        "expected applied migration rows before the second run"
    );
    assert_eq!(
        migrations_before, migrations_after,
        "migration bookkeeping changed on a no-op re-run"
    );
    assert_eq!(
        version_before, version_after,
        "db_schema_version changed on a no-op re-run"
    );
}

use std::collections::BTreeSet;

const COHORTS_FIXTURE: &str = include_str!("../../../tooling/fixtures/memory-table-cohorts.json");

fn cohort_tables() -> (Vec<String>, Vec<String>) {
    let parsed: serde_json::Value = serde_json::from_str(COHORTS_FIXTURE).unwrap();
    let list = |key: &str| {
        parsed[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    (list("retired"), list("shared"))
}

#[tokio::test]
async fn memory_table_cohorts_match_fixture() {
    let (retired, shared) = cohort_tables();
    assert_eq!(
        retired.len(),
        10,
        "expected ten retired memory tables in the fixture"
    );
    assert_eq!(
        shared.len(),
        10,
        "expected ten surviving shared memory tables in the fixture"
    );

    let tmp = tempfile::NamedTempFile::new().unwrap();
    let pool = nexus_local_db::init_pool(tmp.path()).await.unwrap();
    // SAFETY: test-only — schema snapshot of live table names.
    let rows: Vec<(String,)> = sqlx::query_as("SELECT name FROM sqlite_master WHERE type='table'")
        .fetch_all(&pool)
        .await
        .unwrap();
    let tables: BTreeSet<String> = rows.into_iter().map(|(name,)| name).collect();
    for table in &retired {
        assert!(
            !tables.contains(table),
            "retired memory table still exists: {table}"
        );
    }
    for table in &shared {
        assert!(
            tables.contains(table),
            "shared memory table missing: {table}"
        );
    }
}

fn migration_files() -> Vec<(String, String)> {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
        .collect();
    paths.sort_by_key(|path| {
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .split('_')
            .next()
            .unwrap()
            .parse::<i64>()
            .unwrap()
    });
    paths
        .into_iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, std::fs::read_to_string(path).unwrap())
        })
        .collect()
}

async fn open_writer_pool(
    path: &std::path::Path,
    writer_id: &str,
    migration_epoch: i64,
) -> sqlx::SqlitePool {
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

async fn table_names(pool: &sqlx::SqlitePool) -> BTreeSet<String> {
    // SAFETY: test-only — schema snapshot of live table names.
    let rows: Vec<(String,)> = sqlx::query_as("SELECT name FROM sqlite_master WHERE type='table'")
        .fetch_all(pool)
        .await
        .unwrap();
    rows.into_iter().map(|(name,)| name).collect()
}

async fn row_counts(pool: &sqlx::SqlitePool, tables: &[String]) -> Vec<(String, i64)> {
    let mut counts = Vec::with_capacity(tables.len());
    for table in tables {
        let sql = format!("SELECT COUNT(*) FROM \"{table}\"");
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(pool)
            .await
            .unwrap();
        counts.push((table.clone(), count));
    }
    counts
}

const SHARED_ROW_INSERTS: &[&str] = &[
    "INSERT INTO memory_spaces (space_id, display_name, authority_host_id, authority_generation, status, revision, created_at) VALUES ('space-1', 'Primary Space', 'host-1', 1, 'active', 1, '2026-12-29T00:00:00Z')",
    "INSERT INTO memory_subjects (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, created_at) VALUES ('space-1', 'subject-1', 'creator', 'creator-1', 'active', '[]', 1, '2026-12-29T00:00:00Z')",
    "INSERT INTO memory_grants (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) VALUES ('grant-1', 'space-1', 'subject-1', 'principal-1', '[\"read\"]', '[]', 0, NULL, NULL, 1, '2026-12-29T00:00:00Z')",
    "INSERT INTO memory_receipts (receipt_id, space_id, requester_principal_id, op, idempotency_key, payload_digest, status, result_json, error_json, created_at, completed_at, owner_id, lease_expires_at) VALUES ('receipt-1', 'space-1', 'principal-1', 'memory.records.get', 'key-1', 'digest-1', 'committed', '{}', NULL, '2026-12-29T00:00:00Z', '2026-12-29T00:00:01Z', NULL, NULL)",
    "INSERT INTO memory_candidates (candidate_id, space_id, subject_id, capture_visibility, capture_context_id, kind, content_json, provenance_json, classification_json, status, consumed_by_json, content_digest, occurred_at, expires_at, revision, created_at, extensions_json) VALUES ('cand-1', 'space-1', 'subject-1', 'shared', NULL, 'fact', '{\"text\":\"hello\"}', '{}', '{}', 'pending', NULL, NULL, '2026-12-29T00:00:00Z', NULL, 1, '2026-12-29T00:00:00Z', '{}')",
    "INSERT INTO memory_records (record_id, space_id, subject_id, kind, content_json, scope_visibility, scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, revision, created_at, updated_at, extensions_json) VALUES ('rec-1', 'space-1', 'subject-1', 'fact', '{\"text\":\"hello\"}', 'shared', NULL, '{}', NULL, '2026-12-29T00:00:00Z', NULL, 1, '2026-12-29T00:00:00Z', '2026-12-29T00:00:00Z', '{}')",
    "INSERT INTO memory_profiles (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, updated_at) VALUES ('space-1', 'subject-1', 'soul', '{}', 'principal-1', 1, '2026-12-29T00:00:00Z', '2026-12-29T00:00:00Z')",
    "INSERT INTO memory_provider_meta (key, value, updated_at) VALUES ('clock_floor', '2026-12-29T00:00:00Z', '2026-12-29T00:00:00Z')",
    "INSERT INTO memory_journal (seq, receipt_id, space_id, subject_id, requester_principal_id, op, idempotency_key, state, targets_json, result_json, created_at, updated_at) VALUES (1, 'receipt-1', 'space-1', 'subject-1', 'principal-1', 'memory.records.put', 'key-1', 'applied', '[]', '{}', '2026-12-29T00:00:00Z', '2026-12-29T00:00:00Z')",
    "INSERT INTO memory_reflections (seq, reflection_id, space_id, subject_id, requester_principal_id, selection_json, filter_json, cognition_filter_json, basis_json, engine_policy_version, model, schema_version, revision, extensions_json, created_at, body_text, body_format, cost_unit_kind, cost_units, stale_cache) VALUES (1, 'refl-1', 'space-1', 'subject-1', 'principal-1', '{}', NULL, NULL, '{}', '1', NULL, 1, 1, '{}', '2026-12-29T00:00:00Z', 'body', 'markdown', NULL, NULL, 0)",
];

/// Shared-table rows written at schema 40 must survive the S5b drop migration,
/// which removes only the retired tables.
#[tokio::test]
async fn shared_memory_rows_survive_drop_migration() {
    let (retired, shared) = cohort_tables();
    let migrations = migration_files();
    let drop_file = "20261208000001_drop_memory_tables.sql";
    assert!(migrations.iter().any(|(name, _)| name == drop_file));

    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path();
    let plain = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap();
    for (name, sql) in &migrations {
        if name == drop_file {
            continue;
        }
        if name.starts_with("20260918000001_") {
            // Runner hook: the holder migration reads this staged TEMP table.
            sqlx::raw_sql(
                "CREATE TEMP TABLE IF NOT EXISTS _v1191_holder_digest_staging (
                    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('creator', 'character')),
                    subject_id TEXT NOT NULL,
                    holder_entry_id TEXT NOT NULL,
                    PRIMARY KEY (subject_kind, subject_id),
                    UNIQUE (holder_entry_id))",
            )
            .execute(&plain)
            .await
            .unwrap();
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.clone()))
            .execute(&plain)
            .await
            .unwrap();
    }

    // Activate the writer protocol epoch and register a writer for seeded rows.
    let bootstrap = open_writer_pool(path, "test-bootstrap", 0).await;
    sqlx::query(
        "INSERT INTO core_writer_registration (writer_id, migration_epoch, engine_epoch, mode, creator_id, workspace_identity) VALUES ('test-bootstrap', 0, NULL, 'migration', 'bootstrap', 'test')",
    )
    .execute(&bootstrap)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE core_workspace_gate SET migration_epoch = 1 WHERE pk = 1 AND migration_epoch = 0",
    )
    .execute(&bootstrap)
    .await
    .unwrap();
    bootstrap.close().await;

    let writer = open_writer_pool(path, "test-seed", 1).await;
    sqlx::query(
        "INSERT INTO core_writer_registration (writer_id, migration_epoch, engine_epoch, mode, creator_id, workspace_identity) VALUES ('test-seed', 1, NULL, 'migration', 'bootstrap', 'test')",
    )
    .execute(&writer)
    .await
    .unwrap();
    for statement in SHARED_ROW_INSERTS {
        sqlx::query(*statement).execute(&writer).await.unwrap();
    }
    let before = row_counts(&writer, &shared).await;
    assert!(
        before.iter().all(|(_, count)| *count > 0),
        "expected non-empty shared tables before the drop: {before:?}"
    );
    writer.close().await;

    let drop_sql = migrations
        .iter()
        .find(|(name, _)| name == drop_file)
        .unwrap()
        .1
        .clone();
    sqlx::raw_sql(sqlx::AssertSqlSafe(drop_sql.clone()))
        .execute(&plain)
        .await
        .unwrap();

    let after = row_counts(&plain, &shared).await;
    assert_eq!(before, after, "shared-table rows must survive the drop");
    let tables = table_names(&plain).await;
    for table in &retired {
        assert!(
            !tables.contains(table),
            "retired table still exists: {table}"
        );
    }
    for table in &shared {
        assert!(tables.contains(table), "shared table was dropped: {table}");
    }
    plain.close().await;
}

/// ADR K1 §3.1–§3.2: the User `KnowledgeStore` and reference registry are
/// dropped, not sealed, once their data is archived.
#[tokio::test]
async fn retired_user_and_reference_tables_are_dropped() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let pool = nexus_local_db::init_pool(tmp.path()).await.unwrap();

    for table in ["knowledge_entries", "reference_sources"] {
        // SAFETY: test-only — sqlite_master existence check for a retired table.
        let found: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?")
                .bind(table)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(found.0, 0, "retired table still exists: {table}");
    }

    let versions = nexus_local_db::read_versions(&pool).await.unwrap();
    assert_eq!(
        versions.db_schema_version,
        nexus_local_db::DB_SCHEMA_VERSION
    );
    assert!(
        versions.db_schema_version > 32,
        "the retirement drop must advance db_schema_version past 32"
    );
}
