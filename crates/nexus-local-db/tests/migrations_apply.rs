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

fn migration_sql() -> Vec<String> {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "sql"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect()
}

fn is_memory_table(name: &str) -> bool {
    ["memory", "soul", "review"]
        .iter()
        .any(|stem| name.contains(stem))
        && !name.ends_with("_new")
        && !name.ends_with("_tombstone")
}

enum SchemaOp {
    Create(String),
    Drop(String),
    Rename(String, String),
}

fn schema_ops(file: &str) -> Vec<SchemaOp> {
    let mut ops = Vec::new();
    for line in file.lines() {
        let code = line.split("--").next().unwrap_or("");
        let tokens: Vec<String> = code
            .split_whitespace()
            .map(|token| {
                token
                    .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .to_ascii_lowercase()
            })
            .filter(|token| !token.is_empty())
            .collect();
        let mut i = 0;
        while i + 1 < tokens.len() {
            if (tokens[i] == "create" || tokens[i] == "drop") && tokens[i + 1] == "table" {
                let mut j = i + 2;
                while j < tokens.len()
                    && matches!(tokens[j].as_str(), "if" | "not" | "exists")
                {
                    j += 1;
                }
                if let Some(name) = tokens.get(j) {
                    if tokens[i] == "create" {
                        ops.push(SchemaOp::Create(name.clone()));
                    } else {
                        ops.push(SchemaOp::Drop(name.clone()));
                    }
                    i = j + 1;
                    continue;
                }
            } else if tokens[i] == "alter"
                && tokens[i + 1] == "table"
                && i + 4 < tokens.len()
                && tokens[i + 3] == "rename"
                && tokens[i + 4] == "to"
            {
                if let Some(new_name) = tokens.get(i + 5) {
                    ops.push(SchemaOp::Rename(tokens[i + 2].clone(), new_name.clone()));
                    i += 6;
                    continue;
                }
            }
            i += 1;
        }
    }
    ops
}

/// Replays the migrations' schema statements and returns the memory tables ever
/// created alongside the ones still live after the last migration.
fn memory_table_cohorts(sql: &[String]) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut created = BTreeSet::new();
    let mut live = BTreeSet::new();
    for file in sql {
        for op in schema_ops(file) {
            match op {
                SchemaOp::Create(name) => {
                    if is_memory_table(&name) {
                        created.insert(name.clone());
                    }
                    live.insert(name);
                }
                SchemaOp::Drop(name) => {
                    live.remove(&name);
                }
                SchemaOp::Rename(old, new) => {
                    live.remove(&old);
                    live.insert(new);
                }
            }
        }
    }
    let surviving = live.into_iter().filter(|name| is_memory_table(name)).collect();
    (created, surviving)
}

#[tokio::test]
async fn memory_table_cohorts_match_migrations() {
    let sql = migration_sql();
    let (created, shared) = memory_table_cohorts(&sql);
    let dropped: BTreeSet<String> = created.difference(&shared).cloned().collect();
    assert_eq!(
        dropped.len(),
        10,
        "expected ten retired memory tables in the drop migration"
    );
    assert_eq!(shared.len(), 10, "expected ten surviving shared memory tables");

    let tmp = tempfile::NamedTempFile::new().unwrap();
    let pool = nexus_local_db::init_pool(tmp.path()).await.unwrap();
    // SAFETY: test-only — schema snapshot of live table names.
    let rows: Vec<(String,)> =
        sqlx::query_as("SELECT name FROM sqlite_master WHERE type='table'")
            .fetch_all(&pool)
            .await
            .unwrap();
    let tables: BTreeSet<String> = rows.into_iter().map(|(name,)| name).collect();
    for table in &dropped {
        assert!(
            !tables.contains(table),
            "retired memory table still exists: {table}"
        );
    }
    for table in &shared {
        assert!(tables.contains(table), "shared memory table missing: {table}");
    }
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
