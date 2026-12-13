//! Work chapters CRUD operations (V1.36 novel-workflow-profile §4.1, V1.42 §4.5.4).
//!
//! Manages the `work_chapters` table — per-chapter state SSOT for
//! `work_profile: novel` Works. Seeded by the `novel-project-init` preset
//! scaffold capability.
//!
//! V1.42 P1: PK migrated from `(work_id, chapter)` to `(work_id, volume, chapter)`.
//! Existing rows backfilled with `volume = 1`. Single-volume Works (V1.41 and earlier)
//! behave identically — all queries default to volume 1 when not specified.

use sqlx::{Row, SqlitePool};

use crate::error::LocalDbError;

/// Work chapter record — mirrors DB row.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WorkChapterRecord {
    /// Owning Work ID.
    pub work_id: String,
    /// Chapter number (`1..total_planned_chapters` within the volume).
    pub chapter: i32,
    /// Volume number (`NOT NULL DEFAULT 1` in DB; backfilled for pre-V1.42 rows).
    /// V1.42: always `Some(1)` for single-volume Works; `Some(N)` for multi-volume.
    pub volume: Option<i32>,
    /// Filename slug (e.g. "the-third-layer").
    pub slug: Option<String>,
    /// Planned word count (default 4000).
    pub planned_word_count: i32,
    /// Actual word count (set on transition to finalized).
    pub actual_word_count: Option<i32>,
    /// Chapter status.
    pub status: String,
    /// Relative path to outline file.
    pub outline_path: Option<String>,
    /// Relative path to chapter body file.
    pub body_path: Option<String>,
    /// Creation timestamp (ISO 8601).
    pub created_at: String,
    /// Last update timestamp (ISO 8601).
    pub updated_at: String,
}

/// Seed N chapter rows for a Work (idempotent; preserves existing).
///
/// For `chapter IN 1..total`, inserts one row per chapter. On PK conflict
/// `(work_id, chapter)`, existing rows are **not** overwritten (idempotency
/// per novel-writing/workflow-profile.md §5.4.5).
///
/// All inserts run in a single transaction; rolls back on any failure.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn seed_chapters(
    pool: &SqlitePool,
    work_id: &str,
    work_ref: &str,
    total_chapters: i32,
    now: &str,
) -> Result<(), LocalDbError> {
    let mut tx = pool.begin().await?;

    for ch in 1..=total_chapters {
        let ch_nn = format!("ch{ch:02}");
        let outline_path = format!("Works/{work_ref}/Outlines/chapters/{ch_nn}-outline.md");
        let slug = ch_nn.clone();
        let body_path = format!("Works/{work_ref}/Stories/{ch_nn}-{slug}.md");

        // SAFETY: INSERT OR IGNORE against work_chapters — runtime query because
        // the table was added in the same migration cycle and sqlx prepare hasn't
        // run yet. Uses INSERT OR IGNORE for idempotent seeding (PK conflict on
        // (work_id, volume, chapter) preserves existing rows).
        // V1.42: explicit volume = 1 (PK now includes volume).
        sqlx::query(
            "INSERT OR IGNORE INTO work_chapters
             (work_id, chapter, volume, slug, planned_word_count, actual_word_count,
              status, outline_path, body_path, created_at, updated_at)
             VALUES (?, ?, 1, ?, 4000, NULL, 'not_started', ?, ?, ?, ?)",
        )
        .bind(work_id)
        .bind(ch)
        .bind(&slug)
        .bind(&outline_path)
        .bind(&body_path)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/// Seed chapter rows inside an existing transaction (V1.37 R-V136P1-02).
///
/// Same logic as [`seed_chapters`] but uses a caller-provided transaction
/// so the seed can be atomic with a subsequent `patch_work_tx` call.
///
/// # Errors
///
/// Returns `LocalDbError` if any insert fails. The caller decides whether
/// to commit or roll back the transaction.
pub async fn seed_chapters_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    work_id: &str,
    work_ref: &str,
    total_chapters: i32,
    now: &str,
) -> Result<(), LocalDbError> {
    for ch in 1..=total_chapters {
        let ch_nn = format!("ch{ch:02}");
        let outline_path = format!("Works/{work_ref}/Outlines/chapters/{ch_nn}-outline.md");
        let slug = ch_nn.clone();
        let body_path = format!("Works/{work_ref}/Stories/{ch_nn}-{slug}.md");

        // SAFETY: INSERT OR IGNORE against work_chapters — runtime query
        // (same rationale as seed_chapters).
        // V1.42: explicit volume = 1 (PK now includes volume).
        sqlx::query(
            "INSERT OR IGNORE INTO work_chapters
             (work_id, chapter, volume, slug, planned_word_count, actual_word_count,
              status, outline_path, body_path, created_at, updated_at)
             VALUES (?, ?, 1, ?, 4000, NULL, 'not_started', ?, ?, ?, ?)",
        )
        .bind(work_id)
        .bind(ch)
        .bind(&slug)
        .bind(&outline_path)
        .bind(&body_path)
        .bind(now)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// List all chapter rows for a Work, ordered by volume then chapter number.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn list_chapters(
    pool: &SqlitePool,
    work_id: &str,
) -> Result<Vec<WorkChapterRecord>, LocalDbError> {
    // SAFETY: SELECT against work_chapters — runtime query.
    // V1.42: ORDER BY volume, chapter for multi-volume Works.
    let rows = sqlx::query(
        "SELECT work_id, chapter, volume, slug, planned_word_count, actual_word_count,
                status, outline_path, body_path, created_at, updated_at
         FROM work_chapters WHERE work_id = ?
         ORDER BY volume, chapter",
    )
    .bind(work_id)
    .fetch_all(pool)
    .await?;

    Ok(rows
        .iter()
        .map(|r| WorkChapterRecord {
            work_id: r.get("work_id"),
            chapter: r.get("chapter"),
            volume: r.get("volume"),
            slug: r.get("slug"),
            planned_word_count: r.get("planned_word_count"),
            actual_word_count: r.get("actual_word_count"),
            status: r.get("status"),
            outline_path: r.get("outline_path"),
            body_path: r.get("body_path"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
        })
        .collect())
}

/// Count chapter rows for a Work.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn count_chapters(pool: &SqlitePool, work_id: &str) -> Result<u32, LocalDbError> {
    // SAFETY: SELECT COUNT against work_chapters — runtime query.
    let row = sqlx::query("SELECT COUNT(*) AS cnt FROM work_chapters WHERE work_id = ?")
        .bind(work_id)
        .fetch_one(pool)
        .await?;
    let count: i64 = row.get("cnt");
    Ok(u32::try_from(count).unwrap_or(0))
}

/// Parameters for inserting a single chapter row.
#[derive(Debug)]
pub struct InsertChapterParams<'a> {
    /// Owning Work ID.
    pub work_id: &'a str,
    /// Chapter number.
    pub chapter: i32,
    /// Volume number (V1.42: `NOT NULL DEFAULT 1`; pass `Some(1)` for single-volume).
    pub volume: Option<i32>,
    /// Filename slug.
    pub slug: Option<&'a str>,
    /// Planned word count (default 4000).
    pub planned_word_count: i32,
    /// Relative path to outline file.
    pub outline_path: Option<&'a str>,
    /// Relative path to chapter body file.
    pub body_path: Option<&'a str>,
    /// ISO 8601 timestamp.
    pub now: &'a str,
}

/// Insert a single chapter row.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails (e.g. PK conflict).
pub async fn insert_chapter(
    pool: &SqlitePool,
    params: &InsertChapterParams<'_>,
) -> Result<(), LocalDbError> {
    // SAFETY: INSERT against work_chapters — runtime query.
    sqlx::query(
        "INSERT INTO work_chapters
         (work_id, chapter, volume, slug, planned_word_count, actual_word_count,
          status, outline_path, body_path, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, NULL, 'not_started', ?, ?, ?, ?)",
    )
    .bind(params.work_id)
    .bind(params.chapter)
    .bind(params.volume)
    .bind(params.slug)
    .bind(params.planned_word_count)
    .bind(params.outline_path)
    .bind(params.body_path)
    .bind(params.now)
    .bind(params.now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Parameters for patching a chapter row.
#[derive(Debug, Default)]
pub struct PatchChapterParams {
    /// New slug.
    pub slug: Option<String>,
    /// New planned word count.
    pub planned_word_count: Option<i32>,
    /// New volume.
    pub volume: Option<i32>,
    /// New status.
    pub status: Option<String>,
}

/// Map a sqlite row to a [`WorkChapterRecord`].
#[must_use]
fn map_row_to_record(r: &sqlx::sqlite::SqliteRow) -> WorkChapterRecord {
    WorkChapterRecord {
        work_id: r.get("work_id"),
        chapter: r.get("chapter"),
        volume: r.get("volume"),
        slug: r.get("slug"),
        planned_word_count: r.get("planned_word_count"),
        actual_word_count: r.get("actual_word_count"),
        status: r.get("status"),
        outline_path: r.get("outline_path"),
        body_path: r.get("body_path"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}

/// List chapter rows for a Work with optional status filter and keyset
/// pagination.
///
/// Returns rows ordered by `volume ASC, chapter ASC`. `cursor_volume` and
/// `cursor_chapter` encode the last row seen by the caller; the query returns
/// rows strictly after that tuple (`(volume, chapter) > (?, ?)`). Callers
/// should fetch `limit + 1` to detect `has_more`.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn list_chapters_paginated(
    pool: &SqlitePool,
    work_id: &str,
    status_filter: Option<&str>,
    limit: i64,
    cursor_volume: i32,
    cursor_chapter: i32,
) -> Result<Vec<WorkChapterRecord>, LocalDbError> {
    // SAFETY: Dynamic WHERE clause because status filter is optional.
    // All values are bound parameters, not interpolated.
    let mut sql = String::from(
        "SELECT work_id, chapter, volume, slug, planned_word_count, actual_word_count, \
         status, outline_path, body_path, created_at, updated_at \
         FROM work_chapters WHERE work_id = ? AND (volume, chapter) > (?, ?)",
    );
    if status_filter.is_some() {
        sql.push_str(" AND status = ?");
    }
    sql.push_str(" ORDER BY volume, chapter LIMIT ?");

    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(work_id)
        .bind(cursor_volume)
        .bind(cursor_chapter);
    if let Some(status) = status_filter {
        query = query.bind(status);
    }
    query = query.bind(limit);

    let rows = query.fetch_all(pool).await?;
    Ok(rows.iter().map(map_row_to_record).collect())
}

/// Update a chapter's `outline_path` and `updated_at`.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn update_outline_path(
    pool: &SqlitePool,
    work_id: &str,
    chapter: i32,
    volume: i32,
    outline_path: Option<&str>,
    now: &str,
) -> Result<(), LocalDbError> {
    // SAFETY: UPDATE against work_chapters — runtime query.
    sqlx::query(
        "UPDATE work_chapters SET outline_path = ?, updated_at = ? \
         WHERE work_id = ? AND volume = ? AND chapter = ?",
    )
    .bind(outline_path)
    .bind(now)
    .bind(work_id)
    .bind(volume)
    .bind(chapter)
    .execute(pool)
    .await?;
    Ok(())
}

/// Apply a partial patch to a chapter row.
///
/// Only fields present in `patch` are updated. `updated_at` is refreshed
/// if any field changes. Returns `Ok(true)` if a row was updated.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn patch_chapter(
    pool: &SqlitePool,
    work_id: &str,
    chapter: i32,
    volume: i32,
    patch: &PatchChapterParams,
    now: &str,
) -> Result<bool, LocalDbError> {
    let mut set_clauses = Vec::new();
    if patch.slug.is_some() {
        set_clauses.push("slug = ?");
    }
    if patch.planned_word_count.is_some() {
        set_clauses.push("planned_word_count = ?");
    }
    if patch.volume.is_some() {
        set_clauses.push("volume = ?");
    }
    if patch.status.is_some() {
        set_clauses.push("status = ?");
    }

    if set_clauses.is_empty() {
        // Still verify the row exists so the caller can distinguish not-found.
        let existing = get_chapter(pool, work_id, chapter, volume).await?;
        return Ok(existing.is_some());
    }

    set_clauses.push("updated_at = ?");
    let set_sql = set_clauses.join(", ");

    // SAFETY: Dynamic SQL required for partial update.
    // All values are bound parameters, not interpolated.
    let sql = format!(
        "UPDATE work_chapters SET {set_sql} WHERE work_id = ? AND volume = ? AND chapter = ?"
    );

    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    if let Some(ref v) = patch.slug {
        query = query.bind(v);
    }
    if let Some(v) = patch.planned_word_count {
        query = query.bind(v);
    }
    if let Some(v) = patch.volume {
        query = query.bind(v);
    }
    if let Some(ref v) = patch.status {
        query = query.bind(v);
    }
    query = query.bind(now).bind(work_id).bind(volume).bind(chapter);

    let result = query.execute(pool).await?;
    Ok(result.rows_affected() > 0)
}

/// Get a single chapter row by `work_id`, `volume`, and chapter number.
///
/// V1.42: PK is now `(work_id, volume, chapter)`. Pass `volume = 1` for
/// single-volume Works (backward-compatible default).
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn get_chapter(
    pool: &SqlitePool,
    work_id: &str,
    chapter: i32,
    volume: i32,
) -> Result<Option<WorkChapterRecord>, LocalDbError> {
    // SAFETY: SELECT against work_chapters — runtime query.
    let row = sqlx::query(
        "SELECT work_id, chapter, volume, slug, planned_word_count, actual_word_count,
                status, outline_path, body_path, created_at, updated_at
         FROM work_chapters WHERE work_id = ? AND volume = ? AND chapter = ?",
    )
    .bind(work_id)
    .bind(volume)
    .bind(chapter)
    .fetch_optional(pool)
    .await?;

    Ok(row.map(|r| WorkChapterRecord {
        work_id: r.get("work_id"),
        chapter: r.get("chapter"),
        volume: r.get("volume"),
        slug: r.get("slug"),
        planned_word_count: r.get("planned_word_count"),
        actual_word_count: r.get("actual_word_count"),
        status: r.get("status"),
        outline_path: r.get("outline_path"),
        body_path: r.get("body_path"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }))
}

/// Update a chapter's status and optionally its actual word count.
///
/// V1.42: PK is now `(work_id, volume, chapter)`. Pass `volume = 1` for
/// single-volume Works.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn update_status(
    pool: &SqlitePool,
    work_id: &str,
    chapter: i32,
    volume: i32,
    new_status: &str,
    actual_word_count: Option<u32>,
    now: &str,
) -> Result<(), LocalDbError> {
    // SAFETY: UPDATE against work_chapters — runtime query.
    sqlx::query(
        "UPDATE work_chapters SET status = ?, actual_word_count = ?, updated_at = ?
         WHERE work_id = ? AND volume = ? AND chapter = ?",
    )
    .bind(new_status)
    .bind(actual_word_count.map(|v| i32::try_from(v).unwrap_or(i32::MAX)))
    .bind(now)
    .bind(work_id)
    .bind(volume)
    .bind(chapter)
    .execute(pool)
    .await?;
    Ok(())
}

/// Update a chapter's `outline_path` and `body_path`.
///
/// V1.42: PK is now `(work_id, volume, chapter)`. Pass `volume = 1` for
/// single-volume Works.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn update_paths(
    pool: &SqlitePool,
    work_id: &str,
    chapter: i32,
    volume: i32,
    outline_path: Option<&str>,
    body_path: Option<&str>,
    now: &str,
) -> Result<(), LocalDbError> {
    // SAFETY: UPDATE against work_chapters — runtime query.
    sqlx::query(
        "UPDATE work_chapters SET outline_path = ?, body_path = ?, updated_at = ?
         WHERE work_id = ? AND volume = ? AND chapter = ?",
    )
    .bind(outline_path)
    .bind(body_path)
    .bind(now)
    .bind(work_id)
    .bind(volume)
    .bind(chapter)
    .execute(pool)
    .await?;
    Ok(())
}

/// Reason recorded when a chapter's frontmatter status write-back is skipped.
///
/// Public so the apply phase — which re-renders the file it already diffed and
/// can find it unrenderable — reports the skip with this exact wording.
pub const UNRENDERABLE_FRONTMATTER_REASON: &str =
    "status cannot be rendered (no opening `---` or an unclosed block)";

/// One chapter whose frontmatter status write-back reconcile had to skip.
///
/// Only the file's `status` bytes are left alone: other decisions for the same
/// chapter — word-count mirroring, for instance — are still produced and
/// applied.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ReconcileSkip {
    /// Chapter path below the workspace root:
    /// `Works/<work_ref>/Stories/<file>.md`.
    pub path: String,
    /// Why the status write-back was skipped.
    pub reason: &'static str,
}

/// Report from reconciling `work_chapters` with the filesystem.
///
/// The counters describe one reconcile diff: the dry-run preview returns
/// [`ReconcileDiff::to_report`] unchanged. The committed run can add what no
/// preview can predict — a chapter whose frontmatter stopped rendering between
/// the diff and the write — by subtracting it from `resynced` and listing it in
/// `skipped`, so those two fields can differ from the preview only by that
/// apply-time window.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ReconcileReport {
    /// Number of new chapter rows created.
    pub created: u32,
    /// Number of existing chapter rows updated.
    pub updated: u32,
    /// Number of chapter files re-synced to the DB status (DB-as-SSOT).
    ///
    /// These bytes are committed by the caller's Work byte-write port, never by
    /// [`apply_reconcile_diff`] — a file count, not a DB row count, seeded from
    /// the [`ReconcileOp::ResyncFileStatus`] ops. A chapter that cannot be
    /// rendered when the diff runs never gets the op and appears in `skipped`;
    /// one that stops rendering before the write is subtracted here and
    /// reported in `skipped` too (dry-run parity: see the struct doc).
    pub resynced: u32,
    /// Number of chapter rows preserved unchanged.
    pub preserved: u32,
    /// Chapters whose frontmatter status write-back was skipped, with the
    /// reason (no opening `---`, or a block that never closes).
    ///
    /// Per chapter, not per write decision: a chapter listed here can also
    /// appear in [`ReconcileReport::updated`] when its `word_count` was
    /// mirrored into the DB.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<ReconcileSkip>,
}

/// A single write decision produced by [`compute_reconcile_diff`] (V1.49 P3,
/// R-V148P4-W3).
///
/// Each variant names exactly one intended mutation. Every variant but
/// [`ReconcileOp::ResyncFileStatus`] is applied by [`apply_reconcile_diff`];
/// the file resync is committed by the caller's Work byte-write port.
/// Splitting reconcile into a read-only "compute" phase and a write-only
/// "apply" phase lets the daemon hold the runtime lock **only** for the fast
/// write phase, while the slow filesystem walk + per-chapter DB reads run
/// unlocked. The [`ReconcileReport`] counters are derivable from a
/// [`ReconcileDiff`] without re-reading state (see [`ReconcileDiff::to_report`]);
/// the committed run adjusts only for the apply-time window described on
/// [`ReconcileReport`].
#[derive(Debug, Clone)]
pub enum ReconcileOp {
    /// Insert a new chapter row, optionally applying a non-default status
    /// and/or word count mirrored from the file frontmatter.
    CreateChapter {
        /// Chapter number parsed from the filename.
        chapter: i32,
        /// Volume parsed from frontmatter (default 1).
        volume: i32,
        /// `Works/<work_ref>/Stories/<filename>` body path.
        body_path: String,
        /// Frontmatter `status` if present and not the `not_started` default.
        status: Option<String>,
        /// Frontmatter `word_count` if present (already converted to `u32`).
        word_count: Option<u32>,
    },
    /// Resync the chapter file's frontmatter `status` to the DB source of
    /// truth (DB-as-SSOT; the file was ahead/conflicting).
    ///
    /// Emitted only when [`render_frontmatter_status`] can produce the bytes at
    /// diff time; a file it cannot render then is recorded in
    /// [`ReconcileDiff::skipped`] instead. The write phase re-renders the file,
    /// so a chapter that stopped rendering in between is dropped from the
    /// resync count and reported in [`ReconcileReport::skipped`].
    ///
    /// **Index-only in [`apply_reconcile_diff`]**: that function treats this
    /// variant as a documented no-op. The bytes are rendered by
    /// [`render_frontmatter_status`] and committed by the caller's Work
    /// byte-write port, so `resynced` counts file resyncs, never DB rows.
    ResyncFileStatus {
        /// Chapter `.md` path below `Works/<work_ref>/` (`Stories/<file>.md`).
        rel_child: std::path::PathBuf,
        /// DB status to write into the file frontmatter.
        db_status: String,
    },
    /// Mirror the file's `word_count` into the DB row (status unchanged).
    UpdateWordCount {
        chapter: i32,
        volume: i32,
        /// Current DB status (preserved on the word-count-only update).
        db_status: String,
        word_count: u32,
    },
}

/// The read-only result of [`compute_reconcile_diff`]: an ordered list of
/// [`ReconcileOp`]s, the count of existing rows that need no write, and the
/// chapters whose frontmatter could not be rendered.
///
/// Carrying the decisions (not the raw file/DB state) keeps [`apply_reconcile_diff`]
/// cheap and free of re-reads, which is what makes the lock window short.
#[derive(Debug, Clone, Default)]
pub struct ReconcileDiff {
    /// Ordered write decisions; applying them in order reproduces the legacy
    /// single-pass behavior.
    pub ops: Vec<ReconcileOp>,
    /// Existing rows whose status and `word_count` already agree (no write).
    pub preserved: u32,
    /// Chapters whose frontmatter status write-back was skipped; other ops for
    /// them (word-count mirroring) are still produced.
    pub skipped: Vec<ReconcileSkip>,
}

impl ReconcileDiff {
    /// Derive the [`ReconcileReport`] counters from this diff without touching
    /// the DB or filesystem. This is the whole report for the dry-run preview;
    /// the committed run starts from it and adjusts only for the apply-time
    /// window described on [`ReconcileReport`].
    #[must_use]
    pub fn to_report(&self) -> ReconcileReport {
        let mut created = 0u32;
        let mut resynced = 0u32;
        let mut updated = 0u32;
        for op in &self.ops {
            match op {
                ReconcileOp::CreateChapter { .. } => created += 1,
                ReconcileOp::ResyncFileStatus { .. } => resynced += 1,
                ReconcileOp::UpdateWordCount { .. } => updated += 1,
            }
        }
        ReconcileReport {
            created,
            updated,
            resynced,
            preserved: self.preserved,
            skipped: self.skipped.clone(),
        }
    }
}

/// Verify that `stories_dir` does not escape the expected
/// `Works/<work_ref>/` subtree via path traversal. Returns `Ok(())` if the
/// path is safe, `Err(LocalDbError::PathEscape)` otherwise.
#[allow(clippy::missing_errors_doc)]
fn verify_stories_dir_in_workspace(
    stories_dir: &std::path::Path,
    workspace_root: &std::path::Path,
    work_ref: &str,
) -> Result<(), LocalDbError> {
    if !stories_dir.exists() {
        return Ok(());
    }
    let canonical = stories_dir
        .canonicalize()
        .map_err(|e| LocalDbError::IoWithPath {
            path: stories_dir.to_string_lossy().to_string(),
            source: e,
        })?;
    let expected_prefix = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf())
        .join("Works")
        .join(work_ref);
    // Check the parent (Stories → Work root) so symlinks under Stories/ are
    // still allowed but the Stories dir itself must live inside the Work root.
    let stories_parent = canonical.parent().unwrap_or(&canonical);
    let prefix_str = expected_prefix.to_string_lossy();
    let parent_str = stories_parent.to_string_lossy();
    if !parent_str.starts_with(prefix_str.as_ref()) {
        return Err(LocalDbError::PathEscape {
            path: parent_str.to_string(),
            prefix: prefix_str.to_string(),
        });
    }
    Ok(())
}

/// The frontmatter block bounded by an opening and closing delimiter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontmatterRegion<'a> {
    /// The document does not start with a frontmatter delimiter.
    Absent,
    /// The block closed.
    Closed {
        /// Bytes through the opening delimiter line.
        header: &'a str,
        /// Bytes between the delimiters.
        region: &'a str,
        /// The closing delimiter line.
        closing: &'a str,
        /// Bytes after the closing delimiter line.
        body: &'a str,
    },
    /// The block never closed.
    Unclosed {
        /// Bytes through the opening delimiter line.
        header: &'a str,
        /// The remaining bytes after the opening delimiter line.
        region: &'a str,
    },
}

/// Return the chapter frontmatter block and whether it closed.
///
/// A closing delimiter is accepted at the opening delimiter's indent or at
/// column zero; a deeper `---` is content (it may be inside a block scalar).
/// This is the single delimiter rule for chapter frontmatter readers.
#[must_use]
pub fn frontmatter_region(content: &str) -> FrontmatterRegion<'_> {
    let mut offset = 0;
    let mut open_indent = None;
    let mut header_end = 0;
    let mut region_start = 0;
    for line in content.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        if let Some(indent) = open_indent {
            if closes_frontmatter(line, indent) {
                return FrontmatterRegion::Closed {
                    header: &content[..header_end],
                    region: &content[region_start..line_start],
                    closing: &content[line_start..offset],
                    body: &content[offset..],
                };
            }
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let Some(indent) = frontmatter_open_indent(line) else {
            return FrontmatterRegion::Absent;
        };
        open_indent = Some(indent);
        header_end = offset;
        region_start = offset;
    }
    match open_indent {
        Some(_) => FrontmatterRegion::Unclosed {
            header: &content[..header_end],
            region: &content[region_start..],
        },
        None => FrontmatterRegion::Absent,
    }
}

fn line_ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn leading_indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn frontmatter_open_indent(line: &str) -> Option<usize> {
    (line.trim() == "---").then(|| leading_indent(line))
}

fn closes_frontmatter(line: &str, open_indent: usize) -> bool {
    if line.trim() != "---" {
        return false;
    }
    let indent = leading_indent(line);
    indent == open_indent || indent == 0
}

/// Render `content`'s YAML frontmatter with `status` as its `status` value,
/// preserving every other line including the body.
///
/// Returns `None` when the file has no well-formed frontmatter block (no
/// opening `---`, or one that never closes): such a file is left alone.
///
/// Pure: no read, no write. The caller commits the returned bytes through its
/// own durable, locked Work byte-write path, so this module never writes a
/// chapter file itself.
#[must_use]
pub fn render_frontmatter_status(content: &str, status: &str) -> Option<String> {
    let FrontmatterRegion::Closed {
        header,
        region,
        closing,
        body,
    } = frontmatter_region(content)
    else {
        return None;
    };

    let mut new_region = String::with_capacity(region.len() + status.len() + 10);
    let mut status_set = false;
    for line in region.split_inclusive('\n') {
        if line.trim_start().starts_with("status:") {
            new_region.push_str("status: ");
            new_region.push_str(status);
            new_region.push_str(line_ending(line));
            status_set = true;
        } else {
            new_region.push_str(line);
        }
    }
    if !status_set {
        new_region.push_str("status: ");
        new_region.push_str(status);
        new_region.push_str(line_ending(closing));
    }

    let mut output = String::with_capacity(content.len() + status.len() + 10);
    output.push_str(header);
    output.push_str(&new_region);
    output.push_str(closing);
    output.push_str(body);
    Some(output)
}

/// Refuse chapter reconcile for an explicitly non-novel Work profile.
///
/// Chapter reconciliation reads `Works/<work_ref>/Stories/`, which only novel
/// Works have. `work_profile IS NULL` is a legacy Work and stays admitted for
/// backwards compatibility (it predates the profile system).
///
/// # Errors
///
/// Returns [`LocalDbError::Io`] when the Work's profile is explicitly
/// non-novel, and [`LocalDbError`] when the profile read fails.
pub async fn ensure_novel_profile(pool: &SqlitePool, work_id: &str) -> Result<(), LocalDbError> {
    // SAFETY: SELECT work_profile — runtime query for profile gate.
    let profile: Option<String> =
        sqlx::query_scalar("SELECT work_profile FROM works WHERE work_id = ?")
            .bind(work_id)
            .fetch_optional(pool)
            .await?
            .flatten();
    // SAFETY: game-bible profile gate (V1.54 P1).
    // Block reconcile for explicitly non-novel profiles (game_bible, essay).
    // Legacy Works (work_profile IS NULL) are treated as novel for backwards
    // compatibility — they were created before the profile system existed.
    // R-V154P1-S002: warn!-level audit trace when reconcile is blocked by
    // profile gate, so operators can see why reconcile is not running.
    if profile.as_deref().is_some() && !crate::is_novel_profile(profile.as_deref()) {
        tracing::warn!(
            target: "reconcile",
            work_id,
            work_profile = ?profile.as_deref(),
            "chapter reconciliation blocked: work_profile is not novel; \
             only novel Works have chapter files under Stories/"
        );
        return Err(LocalDbError::Io(format!(
            "chapter reconciliation is not supported for work_profile '{}' (work_id: {work_id}); \
             only novel Works have chapter files under Stories/",
            profile.as_deref().unwrap_or("null")
        )));
    }
    Ok(())
}

/// Read-only phase of reconcile (V1.49 P3, R-V148P4-W3).
///
/// Walks `Works/<work_ref>/Stories/`, reads each `.md` file's frontmatter and
/// the matching `work_chapters` row, and produces a [`ReconcileDiff`] — the
/// ordered list of [`ReconcileOp`]s that [`apply_reconcile_diff`] will execute.
/// Performs **no** writes (no `INSERT`/`UPDATE`, no file frontmatter rewrite),
/// so it is safe to run **without** the runtime lock. The slow part of
/// reconcile (filesystem walk + one batched chapter-row read) lives here
/// precisely so it can run unlocked.
///
/// The trade-off is documented in the plan: under concurrent reconcile +
/// mutate from the same client, the diff may be stale by the time
/// [`apply_reconcile_diff`] re-acquires the lock. This is accepted for the
/// local-first single-writer daemon model (one active creator, schedule
/// operations serialized through the daemon).
///
/// # Errors
///
/// Returns `LocalDbError` if the filesystem walk or a DB read fails.
/// Returns `LocalDbError::PathEscape` if `work_ref` would cause the resolved
/// path to escape the `Works/<work_ref>/` subtree.
pub async fn compute_reconcile_diff(
    pool: &SqlitePool,
    work_id: &str,
    work_ref: &str,
    workspace_root: &std::path::Path,
) -> Result<ReconcileDiff, LocalDbError> {
    let stories_dir = workspace_root.join("Works").join(work_ref).join("Stories");

    // Defense in depth: canonicalize and verify the resolved path stays
    // within the expected Works/<work_ref>/ subtree.  This prevents path
    // traversal even if a caller forgets to validate `work_ref`.
    verify_stories_dir_in_workspace(&stories_dir, workspace_root, work_ref)?;

    let mut diff = ReconcileDiff::default();
    if !stories_dir.is_dir() {
        return Ok(diff);
    }

    let entries = std::fs::read_dir(&stories_dir).map_err(|e| LocalDbError::IoWithPath {
        path: stories_dir.to_string_lossy().to_string(),
        source: e,
    })?;

    // One query for every row this walk can match, keyed exactly like the PK
    // (`get_chapter` semantics: a row without a volume is never matched).
    let chapter_rows: std::collections::HashMap<(i32, i32), WorkChapterRecord> =
        list_chapters(pool, work_id)
            .await?
            .into_iter()
            .filter_map(|r| r.volume.map(|v| ((v, r.chapter), r)))
            .collect();

    for entry in entries.flatten() {
        let path: std::path::PathBuf = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let fname = path
            .file_name()
            .map_or_default(|n: &std::ffi::OsStr| n.to_string_lossy().to_string());
        if fname.starts_with('.') || fname == "README.md" {
            continue;
        }

        let Some(ch_num) = parse_chapter_from_filename(&fname) else {
            continue;
        };

        let Ok(content) = read_frontmatter_region(&path) else {
            continue;
        };
        let fm = parse_frontmatter(&content);
        let fm_status = fm.get("status").cloned();
        let fm_word_count: Option<i32> = fm.get("word_count").and_then(|v| v.parse().ok());
        let fm_word_count_u32: Option<u32> = fm_word_count.map(|v| u32::try_from(v).unwrap_or(0));
        // R-V142P1-F-003: parse volume from frontmatter; default to 1 for
        // single-volume works or files without the field.
        // R-V143P0-fix: reject negative/zero volume — default to 1 with a warn.
        let raw_volume: i32 = fm.get("volume").and_then(|v| v.parse().ok()).unwrap_or(1);
        let fm_volume: i32 = if raw_volume >= 1 {
            raw_volume
        } else {
            tracing::warn!(
                path = %path.display(),
                volume = raw_volume,
                "chapter frontmatter has invalid volume (< 1); defaulting to 1"
            );
            1
        };

        // Match the row exactly as `get_chapter` would (volume-aware).
        let existing = chapter_rows.get(&(fm_volume, ch_num));

        match existing {
            None => {
                // New chapter — record a CreateChapter op.
                let body_path = format!("Works/{work_ref}/Stories/{fname}");
                diff.ops.push(ReconcileOp::CreateChapter {
                    chapter: ch_num,
                    volume: fm_volume,
                    body_path,
                    status: fm_status,
                    word_count: fm_word_count_u32,
                });
            }
            Some(row) => {
                let db_status = row.status.clone();

                // §4.5.3: `work_chapters` is the queryable SSOT for status. If
                // the file frontmatter disagrees, the file is re-synced so
                // prompt-visible state catches up without inventing an extra
                // chapter transition.
                let status_conflicts = fm_status.as_ref().is_some_and(|s| s != &db_status);
                if status_conflicts {
                    let rel_child = std::path::Path::new("Stories").join(&fname);
                    if render_frontmatter_status(&content, &db_status).is_some() {
                        diff.ops.push(ReconcileOp::ResyncFileStatus {
                            rel_child,
                            db_status: db_status.clone(),
                        });
                    } else {
                        // The status write-back cannot be produced. Report the
                        // skip; word-count mirroring for this chapter still
                        // applies below.
                        record_skipped_status_write_back(&mut diff, work_ref, &fname);
                    }
                }

                // Mirror word_count from file to DB when present and different.
                // This is not a status transition; it only updates the cached
                // actual_word_count.
                let needs_word_count_update =
                    fm_word_count.is_some_and(|wc| row.actual_word_count != Some(wc));
                if needs_word_count_update {
                    let wc = fm_word_count_u32.unwrap_or(0);
                    diff.ops.push(ReconcileOp::UpdateWordCount {
                        chapter: ch_num,
                        volume: fm_volume,
                        db_status,
                        word_count: wc,
                    });
                }

                if !status_conflicts && !needs_word_count_update {
                    diff.preserved += 1;
                }
            }
        }
    }

    Ok(diff)
}

/// Record one skipped frontmatter status write-back in the diff.
///
/// The detail reaches the caller through [`ReconcileReport::skipped`]; nothing
/// is printed here, so `--json` output stays parseable.
fn record_skipped_status_write_back(diff: &mut ReconcileDiff, work_ref: &str, file_name: &str) {
    diff.skipped.push(ReconcileSkip {
        path: format!("Works/{work_ref}/Stories/{file_name}"),
        reason: UNRENDERABLE_FRONTMATTER_REASON,
    });
}

/// Write phase of reconcile (V1.49 P3, R-V148P4-W3).
///
/// Executes the DB index mutations of `diff` in order, reproducing the legacy
/// single-pass behavior. This is the only phase that mutates the database, so
/// the caller holds the runtime lock **only** across this call.
///
/// Chapter-file frontmatter is **not** written here: each
/// [`ReconcileOp::ResyncFileStatus`] is committed by the caller's Work
/// byte-write port first, using [`render_frontmatter_status`] for the bytes.
/// Returns a [`ReconcileReport`] derived from the diff exactly as
/// [`ReconcileDiff::to_report`] does, so the report never depends on a
/// post-write re-read. The caller's byte-write port owns the one adjustment
/// this function cannot make — a chapter it could not write (see
/// [`ReconcileReport`]).
///
/// # Errors
///
/// Returns `LocalDbError` if any database write fails.
pub async fn apply_reconcile_diff(
    pool: &SqlitePool,
    work_id: &str,
    now: &str,
    diff: &ReconcileDiff,
) -> Result<ReconcileReport, LocalDbError> {
    for op in &diff.ops {
        match op {
            ReconcileOp::CreateChapter {
                chapter,
                volume,
                body_path,
                status,
                word_count,
            } => {
                // insert_chapter defaults to 'not_started'.
                insert_chapter(
                    pool,
                    &InsertChapterParams {
                        work_id,
                        chapter: *chapter,
                        volume: Some(*volume),
                        slug: None,
                        planned_word_count: 4000,
                        outline_path: None,
                        body_path: Some(body_path),
                        now,
                    },
                )
                .await?;
                // Apply frontmatter status + word_count if present.
                if status.as_deref() != Some("not_started") || word_count.is_some() {
                    update_status(
                        pool,
                        work_id,
                        *chapter,
                        *volume,
                        status.as_deref().unwrap_or("not_started"),
                        *word_count,
                        now,
                    )
                    .await?;
                }
            }
            // Committed through the caller's Work byte-write port before this
            // call; the DB index has nothing to mutate for a file resync.
            ReconcileOp::ResyncFileStatus { .. } => {}
            ReconcileOp::UpdateWordCount {
                chapter,
                volume,
                db_status,
                word_count,
            } => {
                update_status(
                    pool,
                    work_id,
                    *chapter,
                    *volume,
                    db_status,
                    Some(*word_count),
                    now,
                )
                .await?;
            }
        }
    }

    Ok(diff.to_report())
}

/// Select the next chapter to work on per novel-workflow-profile §4.5.2.
///
/// Returns the **lowest chapter number** whose status is in the active set
/// `{not_started, outlined, draft}`. This preserves serial chapter order:
/// an earlier draft/outlined chapter is always resumed before advancing to
/// a later `not_started` chapter (spec §4.5.2 resume/outlined semantics).
///
/// Returns `Ok(None)` when all chapters are finalized/published (novel-completion).
///
/// # Concurrency (R-V138P0-01)
///
/// Nexus is **local-first single-user**: there is exactly one writer for any
/// given `work_id` at a time (one CLI / one creator). Under that invariant,
/// the single-statement `SELECT MIN(chapter)` query below is race-free: no
/// other transaction can advance a chapter between the read and the caller's
/// subsequent status update.
///
/// If a future change introduces concurrent writers for the same Work (for
/// example, a daemon-side auto-advancer running alongside a `creator run
/// continue`), this function must be paired with an atomic claim helper
/// (e.g. `UPDATE work_chapters SET status='draft' WHERE work_id=? AND
/// chapter=(SELECT MIN(...)) AND status='not_started' RETURNING chapter`) to
/// prevent two writers from claiming the same chapter. Until then, this
/// pattern is intentional and acceptable.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn next_chapter(pool: &SqlitePool, work_id: &str) -> Result<Option<i32>, LocalDbError> {
    // Single query: lowest chapter among all active statuses.
    // Excludes finalized/published so completed chapters are never selected.
    // SAFETY: SELECT against work_chapters — runtime query.
    let row = sqlx::query(
        "SELECT MIN(chapter) AS chapter FROM work_chapters \
         WHERE work_id = ? AND status IN ('not_started', 'outlined', 'draft')",
    )
    .bind(work_id)
    .fetch_optional(pool)
    .await?;

    row.map_or_else(
        || Ok(None),
        |r| {
            let ch: Option<i32> = r.get("chapter");
            Ok(ch)
        },
    )
}

/// Volume-aware next chapter selection per novel-workflow-profile §4.5.2 + §4.5.4.
///
/// Returns the **lowest (volume, chapter) pair** whose status is in the active set
/// `{not_started, outlined, draft}`. For single-volume Works this is equivalent
/// to [`next_chapter`]. For multi-volume Works, this crosses volume boundaries:
/// after all chapters in volume N are finalized, it picks the first active chapter
/// in volume N+1.
///
/// Returns `Ok(None)` when all chapters across all volumes are finalized (novel-completion).
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn next_chapter_volume_aware(
    pool: &SqlitePool,
    work_id: &str,
) -> Result<Option<(i32, i32)>, LocalDbError> {
    // SAFETY: SELECT against work_chapters — runtime query.
    let row = sqlx::query(
        "SELECT volume, chapter FROM work_chapters \
         WHERE work_id = ? AND status IN ('not_started', 'outlined', 'draft') \
         ORDER BY volume ASC, chapter ASC LIMIT 1",
    )
    .bind(work_id)
    .fetch_optional(pool)
    .await?;

    row.map_or_else(
        || Ok(None),
        |r| {
            let vol: i32 = r.get("volume");
            let ch: i32 = r.get("chapter");
            Ok(Some((vol, ch)))
        },
    )
}

// ── V1.50 T-A P3: auto-chronology finish-detection DAOs ──────────────────

/// The highest volume number currently seeded for a Work (V1.50 §3 step 1).
///
/// Auto-chronology treats `max(volume)` over `work_chapters` as the "current
/// volume" (there is no `current_volume` column on `works`). Returns `Ok(None)`
/// when the Work has no chapter rows — the caller treats that as not-yet-
/// eligible (no volume to advance from).
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn current_volume(pool: &SqlitePool, work_id: &str) -> Result<Option<i32>, LocalDbError> {
    let row = sqlx::query_scalar!(
        r#"SELECT MAX(volume) as "volume: i32" FROM work_chapters WHERE work_id = ?"#,
        work_id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.flatten())
}

/// Check whether every chapter in a given volume is `finalized` (V1.50 §3
/// step 2 — finish detection).
///
/// Returns `false` if the volume has no chapter rows or any row is not in
/// `finalized` status. Returns `true` only when the volume has ≥1 row and all
/// are `finalized`.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn is_volume_fully_finalized(
    pool: &SqlitePool,
    work_id: &str,
    volume: i32,
) -> Result<bool, LocalDbError> {
    let row = sqlx::query!(
        r#"SELECT
            COUNT(*) as "total_rows!",
            COALESCE(SUM(CASE WHEN status = 'finalized' THEN 1 ELSE 0 END), 0) as "finalized_rows!"
        FROM work_chapters WHERE work_id = ? AND volume = ?"#,
        work_id,
        volume,
    )
    .fetch_one(pool)
    .await?;

    let total: i64 = row.total_rows;
    let finalized: i64 = row.finalized_rows;
    Ok(total > 0 && total == finalized)
}

/// Seed chapter rows for a single volume inside an existing transaction
/// (V1.50 §4.2 — auto-chronology advance).
///
/// Inserts one `work_chapters` row per chapter (`1..=chapter_count`) for the
/// given `volume`, mirroring the path convention of
/// [`seed_chapters_multi_volume_tx`]. `INSERT OR IGNORE` keeps the seed
/// idempotent on PK conflict `(work_id, volume, chapter)`. The caller decides
/// whether to commit or roll back the transaction (atomic with the outline
/// creation per spec §4).
///
/// # Errors
///
/// Returns `LocalDbError` if any insert fails.
pub async fn seed_volume_chapters_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    work_id: &str,
    work_ref: &str,
    volume: i32,
    chapter_count: i32,
    now: &str,
) -> Result<(), LocalDbError> {
    for ch in 1..=chapter_count {
        let ch_nn = format!("ch{ch:02}");
        let outline_path =
            format!("Works/{work_ref}/Outlines/chapters/v{volume:02}-{ch_nn}-outline.md");
        let slug = format!("v{volume:02}-{ch_nn}");
        let body_path = format!("Works/{work_ref}/Stories/v{volume:02}-{ch_nn}-{slug}.md");

        // INSERT OR IGNORE — idempotent seeding on PK conflict (work_id, chapter).
        // Note: (work_id, chapter) is the PK; volume+chapter uniquely place the row.
        sqlx::query!(
            "INSERT OR IGNORE INTO work_chapters
             (work_id, chapter, volume, slug, planned_word_count, actual_word_count,
              status, outline_path, body_path, created_at, updated_at)
             VALUES (?, ?, ?, ?, 4000, NULL, 'not_started', ?, ?, ?, ?)",
            work_id,
            ch,
            volume,
            slug,
            outline_path,
            body_path,
            now,
            now,
        )
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Seed chapter rows for a multi-volume Work (V1.42 §4.5.4).
///
/// For each volume in `volumes`, inserts `chapters_per_volume` rows. On PK
/// conflict `(work_id, volume, chapter)`, existing rows are not overwritten
/// (idempotent).
///
/// # Errors
///
/// Returns `LocalDbError` if any insert fails.
pub async fn seed_chapters_multi_volume(
    pool: &SqlitePool,
    work_id: &str,
    work_ref: &str,
    total_volumes: i32,
    chapters_per_volume: i32,
    now: &str,
) -> Result<(), LocalDbError> {
    let mut tx = pool.begin().await?;

    for vol in 1..=total_volumes {
        for ch in 1..=chapters_per_volume {
            let ch_nn = format!("ch{ch:02}");
            let outline_path =
                format!("Works/{work_ref}/Outlines/chapters/v{vol:02}-{ch_nn}-outline.md");
            let slug = format!("v{vol:02}-{ch_nn}");
            let body_path = format!("Works/{work_ref}/Stories/v{vol:02}-{ch_nn}-{slug}.md");

            // SAFETY: INSERT OR IGNORE — idempotent seeding on PK conflict.
            sqlx::query(
                "INSERT OR IGNORE INTO work_chapters
                 (work_id, chapter, volume, slug, planned_word_count, actual_word_count,
                  status, outline_path, body_path, created_at, updated_at)
                 VALUES (?, ?, ?, ?, 4000, NULL, 'not_started', ?, ?, ?, ?)",
            )
            .bind(work_id)
            .bind(ch)
            .bind(vol)
            .bind(&slug)
            .bind(&outline_path)
            .bind(&body_path)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
    }

    tx.commit().await?;
    Ok(())
}

/// Seed multi-volume chapter rows inside an existing transaction (V1.42 T3).
///
/// Same logic as [`seed_chapters_multi_volume`] but uses a caller-provided
/// transaction so the seed can be atomic with `patch_work_tx`.
///
/// # Errors
///
/// Returns `LocalDbError` if any insert fails. The caller decides whether
/// to commit or roll back the transaction.
pub async fn seed_chapters_multi_volume_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    work_id: &str,
    work_ref: &str,
    total_volumes: i32,
    chapters_per_volume: i32,
    now: &str,
) -> Result<(), LocalDbError> {
    for vol in 1..=total_volumes {
        for ch in 1..=chapters_per_volume {
            let ch_nn = format!("ch{ch:02}");
            let outline_path =
                format!("Works/{work_ref}/Outlines/chapters/v{vol:02}-{ch_nn}-outline.md");
            let slug = format!("v{vol:02}-{ch_nn}");
            let body_path = format!("Works/{work_ref}/Stories/v{vol:02}-{ch_nn}-{slug}.md");

            // SAFETY: INSERT OR IGNORE — idempotent seeding on PK conflict.
            sqlx::query(
                "INSERT OR IGNORE INTO work_chapters
                 (work_id, chapter, volume, slug, planned_word_count, actual_word_count,
                  status, outline_path, body_path, created_at, updated_at)
                 VALUES (?, ?, ?, ?, 4000, NULL, 'not_started', ?, ?, ?, ?)",
            )
            .bind(work_id)
            .bind(ch)
            .bind(vol)
            .bind(&slug)
            .bind(&outline_path)
            .bind(&body_path)
            .bind(now)
            .bind(now)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok(())
}

/// Check whether a Work is completed per novel-workflow-profile §6.1.
///
/// For **novel-profile** Works (`work_profile == 'novel'`): runs the volume-aware
/// §6.1 check — all chapter rows across **all volumes** must be `finalized`,
/// total row count must match `total_planned_chapters`, and `intake_status`
/// must be `'complete'`. V1.44 P2 (F-002): replaces the flat
/// `current_chapter >= total` predicate which was fragile for multi-volume Works
/// where chapter numbers reset per volume.
///
/// For **game-bible** Works (`work_profile == 'game_bible'` — V1.54 P1): returns
/// `false` immediately. Completion detection is deferred to V1.55+ where the
/// daemon will evaluate `section_status` frontmatter across Design files.
/// In V1.54, completion is manual via `creator works complete`.
///
/// For **other non-novel** Works (V1.36 backwards compat): returns `true` immediately
/// if `works.status == 'completed'` — the early exit preserves legacy behaviour.
///
/// Returns `false` if:
/// - `total_planned_chapters` is NULL or 0
/// - Chapter row count does not match `total_planned_chapters`
/// - Any chapter row is not in `finalized` status
/// - `intake_status` is not `'complete'`
/// - The work or chapters don't exist
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn is_work_completed(pool: &SqlitePool, work_id: &str) -> Result<bool, LocalDbError> {
    // SAFETY: SELECT against works — runtime query.
    let row = sqlx::query(
        "SELECT status, work_profile, total_planned_chapters, intake_status \
         FROM works WHERE work_id = ?",
    )
    .bind(work_id)
    .fetch_optional(pool)
    .await?;

    let Some(row) = row else {
        return Ok(false);
    };

    let status: String = row.get("status");
    let work_profile: Option<String> = row.get("work_profile");

    // SAFETY: game-bible profile gate (V1.54 P1; V1.55 P2 completion).
    // V1.54: game-bible completion detection was deferred. V1.55 P2 enables
    // section-level evaluation via [is_game_bible_design_complete].
    // The novel chapter-completion logic must never apply to game-bible Works.
    // R-V154P1-S002: info!-level trace on this guard path so operators can
    // audit when the novel-completion logic is bypassed per-profile.
    if crate::is_game_bible_profile(work_profile.as_deref()) {
        tracing::info!(
            target: "completion",
            work_id,
            "game-bible profile: bypassing novel chapter-completion; \
             design-section evaluation handled by is_game_bible_design_complete"
        );
        // V1.55 P2: game-bible completion is now evaluated by the caller
        // (e.g., get_work handler) via is_game_bible_design_complete,
        // which inspects Design/*.md frontmatter.
        return Ok(false);
    }

    // SAFETY: script profile gate (V1.60 P1).
    // The novel chapter-completion logic must never apply to script Works.
    // Script completion is evaluated via [is_script_complete] which inspects
    // Scripts/*.md and Beats/*.md frontmatter in the workspace filesystem.
    if crate::is_script_profile(work_profile.as_deref()) {
        tracing::info!(
            target: "completion",
            work_id,
            "script profile: bypassing novel chapter-completion; \
             script-section evaluation handled by is_script_complete"
        );
        return Ok(false);
    }

    // SAFETY: essay profile gate (V1.63 P0).
    // The novel chapter-completion logic must never apply to essay Works.
    // Essay completion is evaluated via [is_essay_complete] which inspects
    // Drafts/draft.md frontmatter in the workspace filesystem.
    if crate::is_essay_profile(work_profile.as_deref()) {
        tracing::info!(
            target: "completion",
            work_id,
            "essay profile: bypassing novel chapter-completion; \
             essay-draft evaluation handled by is_essay_complete"
        );
        return Ok(false);
    }

    // Non-novel Works: keep the legacy early exit (V1.36 backwards compat).
    // Novel-profile Works: always fall through to the full §6.1 check.
    if status == "completed" && !crate::is_novel_profile(work_profile.as_deref()) {
        return Ok(true);
    }

    let total: Option<i32> = row.get("total_planned_chapters");
    let total = match total {
        Some(t) if t > 0 => t,
        _ => return Ok(false),
    };

    // §6.1: intake_status must be 'complete'.
    let intake: String = row.get("intake_status");
    if intake != "complete" {
        return Ok(false);
    }

    // V1.44 P2 (F-002): Volume-aware completion check.
    // Instead of the flat `current_chapter >= total` + `list_chapters` comparison
    // (which breaks when chapter numbers reset across volumes), use a single
    // DB query that counts total rows and finalized rows across ALL volumes.
    // SAFETY: SELECT COUNT against work_chapters — runtime query.
    let count_row = sqlx::query(
        "SELECT \
             COUNT(*) AS total_rows, \
             SUM(CASE WHEN status = 'finalized' THEN 1 ELSE 0 END) AS finalized_rows \
         FROM work_chapters WHERE work_id = ?",
    )
    .bind(work_id)
    .fetch_one(pool)
    .await?;

    let total_rows: i64 = count_row.get("total_rows");
    let finalized_rows: i64 = count_row.get("finalized_rows");

    // §6.1: row count must match total_planned_chapters and ALL must be finalized.
    let expected = i64::from(total);
    Ok(total_rows == expected && finalized_rows == expected)
}

/// V1.55 P2 — Game-bible design section completion check.
///
/// Evaluates `section_status` frontmatter across all critical `Design/*.md` files
/// in `Works/<work_ref>/Design/`. A game-bible Work is design-complete when:
///
/// 1. Every critical section (`overview.md`, `pillars.md`, `mechanics.md`) has
///    `section_status: accepted` in its YAML frontmatter.
/// 2. The Work's `intake_status == 'complete'`.
///
/// Returns `Ok(false)` when:
/// - Any critical section is missing from the filesystem
/// - Any critical section's `section_status` is not `accepted`
/// - `intake_status` is not `'complete'`
///
/// This function reads files from the workspace filesystem. It is designed to
/// be called from the daemon handler layer (which has access to `workspace_dir`)
/// rather than from the pure-DB `is_work_completed` function.
///
/// # Errors
///
/// Returns `LocalDbError::Io` if the Design directory or a critical file
/// cannot be read.
///
/// # Tracing (R-V154P1-S002)
///
/// Logging level intent (V1.55 P2 fix-wave W-1):
/// - `info!` at meaningful gate transitions (intake not complete; all critical
///   sections accepted) — operators need these decisions without verbose logging.
/// - `debug!` for per-section evaluations — fine-grained detail for debugging
///   but too noisy at `info!` level on the `get_work` hot path.
/// - `warn!` for unexpected states (e.g. missing rows).
pub async fn is_game_bible_design_complete(
    pool: &SqlitePool,
    work_id: &str,
    workspace_dir: &std::path::Path,
) -> Result<bool, LocalDbError> {
    // Critical Design sections per game-bible-profile.md §8.
    const CRITICAL_SECTIONS: &[(&str, &str)] = &[
        ("overview.md", "overview"),
        ("pillars.md", "pillars"),
        ("mechanics.md", "mechanics"),
    ];

    // Resolve work_ref from the works table.
    // SAFETY: SELECT work_ref, intake_status — runtime query.
    let row = sqlx::query("SELECT work_ref, intake_status FROM works WHERE work_id = ?")
        .bind(work_id)
        .fetch_optional(pool)
        .await?;

    let Some(row) = row else {
        tracing::warn!(work_id, "is_game_bible_design_complete: work not found");
        return Ok(false);
    };

    let intake_status: String = row.get("intake_status");
    if intake_status != "complete" {
        tracing::info!(
            target: "completion",
            work_id,
            intake_status,
            "game-bible: intake_status is not complete; design not complete"
        );
        return Ok(false);
    }

    let work_ref: Option<String> = row.get("work_ref");
    let Some(ref work_ref) = work_ref else {
        tracing::debug!(work_id, "is_game_bible_design_complete: work_ref is NULL");
        return Ok(false);
    };

    let design_dir = workspace_dir.join("Works").join(work_ref).join("Design");

    if !design_dir.is_dir() {
        tracing::debug!(
            target = "completion",
            work_id,
            work_ref,
            design_dir = %design_dir.display(),
            "game-bible: Design/ directory missing; design not complete"
        );
        return Ok(false);
    }

    // V1.55 P2 fix-wave W-2: use tokio::fs for async file I/O on the
    // get_work hot path (previously std::fs::read_to_string).
    for (filename, label) in CRITICAL_SECTIONS {
        let path = design_dir.join(filename);
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!(
                    target = "completion",
                    work_id,
                    work_ref,
                    section = label,
                    error = %e,
                    "game-bible: critical section file unreadable"
                );
                return Ok(false);
            }
        };
        let fm = parse_frontmatter(&content);
        let status = fm.get("section_status").map_or("draft", String::as_str);
        // Per-section evaluation at debug level (not info — hot path).
        tracing::debug!(
            target = "completion",
            work_id,
            work_ref,
            section = label,
            section_status = status,
            "game-bible: critical section evaluated"
        );
        if status != "accepted" {
            // First non-accepted section is a meaningful gate: keep at info.
            tracing::info!(
                target = "completion",
                work_id,
                work_ref,
                section = label,
                section_status = status,
                "game-bible: critical section not yet accepted; design not complete"
            );
            return Ok(false);
        }
    }

    tracing::info!(
        target = "completion",
        work_id,
        work_ref,
        "game-bible: all critical Design sections accepted + intake complete; design complete"
    );
    Ok(true)
}

/// V1.67 P2 (R-V160P1-QC2-W001): validate `work_ref` and resolve the
/// canonical script work directory, enforcing that it stays inside
/// `workspace_dir/Works/`.
async fn resolve_script_work_dir(
    workspace_dir: &std::path::Path,
    work_ref: &str,
    work_id: &str,
) -> Result<Option<std::path::PathBuf>, LocalDbError> {
    if work_ref.is_empty()
        || work_ref.contains('/')
        || work_ref.contains('\\')
        || work_ref == "."
        || work_ref == ".."
        || work_ref.contains("..")
    {
        tracing::warn!(work_id, work_ref, "is_script_complete: invalid work_ref");
        return Ok(None);
    }

    let canonical_workspace = match tokio::fs::canonicalize(workspace_dir).await {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(
                work_id,
                workspace_dir = %workspace_dir.display(),
                error = %e,
                "is_script_complete: cannot canonicalize workspace_dir"
            );
            return Ok(None);
        }
    };

    let work_dir = canonical_workspace.join("Works").join(work_ref);
    let canonical_work_dir = tokio::fs::canonicalize(&work_dir)
        .await
        .unwrap_or_else(|_| work_dir.clone());

    let works_boundary = canonical_workspace.join("Works");
    if !canonical_work_dir.starts_with(&works_boundary) {
        tracing::warn!(
            work_id,
            work_ref,
            work_dir = %canonical_work_dir.display(),
            "is_script_complete: resolved work directory escapes Works/ boundary"
        );
        return Ok(None);
    }

    Ok(Some(canonical_work_dir))
}

/// V1.60 P1 — Script section completion check.
///
/// Evaluates `section_status` frontmatter across all critical script files
/// in `Works/<work_ref>/Scripts/` and `Works/<work_ref>/Beats/`. A script
/// Work is complete when:
///
/// 1. Both critical sections (`Scripts/script.md`, `Beats/beat-sheet.md`)
///    have `section_status: accepted` in their YAML frontmatter.
/// 2. The Work's `intake_status == 'complete'`.
///
/// Returns `Ok(false)` when:
/// - Any critical section is missing from the filesystem
/// - Any critical section's `section_status` is not `accepted`
/// - `intake_status` is not `'complete'`
/// - The resolved work directory escapes `workspace_dir/Works/`
///
/// This function reads files from the workspace filesystem. It is designed to
/// be called from the daemon handler layer (which has access to `workspace_dir`)
/// rather than from the pure-DB `is_work_completed` function.
///
/// # Errors
///
/// Returns `LocalDbError::Io` if `workspace_dir` cannot be canonicalized or a
/// critical file cannot be read.
pub async fn is_script_complete(
    pool: &SqlitePool,
    work_id: &str,
    workspace_dir: &std::path::Path,
) -> Result<bool, LocalDbError> {
    // Critical script sections per script-profile.md §8.
    const CRITICAL_SECTIONS: &[(&str, &str, &str)] = &[
        ("Scripts/script.md", "script", "Scripts/"),
        ("Beats/beat-sheet.md", "beat-sheet", "Beats/"),
    ];

    // Resolve work_ref from the works table.
    // SAFETY: SELECT work_ref, intake_status — runtime query.
    let row = sqlx::query("SELECT work_ref, intake_status FROM works WHERE work_id = ?")
        .bind(work_id)
        .fetch_optional(pool)
        .await?;

    let Some(row) = row else {
        tracing::warn!(work_id, "is_script_complete: work not found");
        return Ok(false);
    };

    let intake_status: String = row.get("intake_status");
    if intake_status != "complete" {
        tracing::info!(
            target: "completion",
            work_id,
            intake_status,
            "script: intake_status is not complete; script not complete"
        );
        return Ok(false);
    }

    let work_ref: Option<String> = row.get("work_ref");
    let Some(ref work_ref) = work_ref else {
        tracing::debug!(work_id, "is_script_complete: work_ref is NULL");
        return Ok(false);
    };

    // V1.67 P2 (R-V160P1-QC2-W001): canonicalize workspace boundary and validate
    // work_ref so section reads cannot escape Works/<work_ref>/.
    let Some(canonical_work_dir) =
        resolve_script_work_dir(workspace_dir, work_ref, work_id).await?
    else {
        return Ok(false);
    };

    for (rel_path, label, _parent_dir) in CRITICAL_SECTIONS {
        // Defensive: the constants are safe, but reject any parent-dir escapes.
        if std::path::Path::new(rel_path)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            tracing::warn!(
                work_id,
                work_ref,
                section = label,
                "is_script_complete: invalid section path"
            );
            return Ok(false);
        }

        let path = canonical_work_dir.join(rel_path);
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!(
                    target = "completion",
                    work_id,
                    work_ref,
                    section = label,
                    error = %e,
                    "script: critical section file unreadable"
                );
                return Ok(false);
            }
        };
        let fm = parse_frontmatter(&content);
        let status = fm.get("section_status").map_or("draft", String::as_str);
        // Per-section evaluation at debug level (not info — hot path).
        tracing::debug!(
            target = "completion",
            work_id,
            work_ref,
            section = label,
            section_status = status,
            "script: critical section evaluated"
        );
        if status != "accepted" {
            // First non-accepted section is a meaningful gate: keep at info.
            tracing::info!(
                target = "completion",
                work_id,
                work_ref,
                section = label,
                section_status = status,
                "script: critical section not yet accepted; script not complete"
            );
            return Ok(false);
        }
    }

    tracing::info!(
        target = "completion",
        work_id,
        work_ref,
        "script: all critical script sections accepted + intake complete; script complete"
    );
    Ok(true)
}

/// V1.63 P0 — Essay completion check.
///
/// An essay Work is complete when:
/// 1. `works.intake_status == 'complete'`
/// 2. `Drafts/draft.md` frontmatter `status == finalized`
///
/// Returns `Ok(false)` when:
/// - The Work or `work_ref` is missing
/// - `intake_status` is not `'complete'`
/// - `Drafts/draft.md` is missing or its frontmatter `status` is not `finalized`
///
/// This function reads files from the workspace filesystem. It is designed to
/// be called from the daemon handler layer (which has access to `workspace_dir`)
/// rather than from the pure-DB `is_work_completed` function.
///
/// # Errors
///
/// Returns `LocalDbError::Io` if the draft file cannot be read.
///
/// # Tracing
///
/// - `info!` at meaningful gate transitions (intake not complete; draft finalized).
/// - `debug!` for per-section evaluations.
/// - `warn!` for unexpected states (e.g. missing rows).
pub async fn is_essay_complete(
    pool: &SqlitePool,
    work_id: &str,
    workspace_dir: &std::path::Path,
) -> Result<bool, LocalDbError> {
    // Resolve work_ref and intake_status from the works table.
    // SAFETY: SELECT work_ref, intake_status — runtime query.
    let row = sqlx::query("SELECT work_ref, intake_status FROM works WHERE work_id = ?")
        .bind(work_id)
        .fetch_optional(pool)
        .await?;

    let Some(row) = row else {
        tracing::warn!(work_id, "is_essay_complete: work not found");
        return Ok(false);
    };

    let intake_status: String = row.get("intake_status");
    if intake_status != "complete" {
        tracing::info!(
            target: "completion",
            work_id,
            intake_status,
            "essay: intake_status is not complete; essay not complete"
        );
        return Ok(false);
    }

    let work_ref: Option<String> = row.get("work_ref");
    let Some(ref work_ref) = work_ref else {
        tracing::debug!(work_id, "is_essay_complete: work_ref is NULL");
        return Ok(false);
    };

    let draft_path = workspace_dir
        .join("Works")
        .join(work_ref)
        .join("Drafts")
        .join("draft.md");
    let content = match tokio::fs::read_to_string(&draft_path).await {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!(
                target = "completion",
                work_id,
                work_ref,
                error = %e,
                "essay: Drafts/draft.md unreadable; essay not complete"
            );
            return Ok(false);
        }
    };

    let fm = parse_frontmatter(&content);
    let status = fm.get("status").map_or("draft", String::as_str);

    tracing::debug!(
        target = "completion",
        work_id,
        work_ref,
        draft_status = status,
        "essay: draft evaluated"
    );

    if status != "finalized" {
        tracing::info!(
            target = "completion",
            work_id,
            work_ref,
            draft_status = status,
            "essay: draft not yet finalized; essay not complete"
        );
        return Ok(false);
    }

    tracing::info!(
        target = "completion",
        work_id,
        work_ref,
        "essay: draft finalized + intake complete; essay complete"
    );
    Ok(true)
}

/// Parse chapter number from a filename like `ch01-introduction.md`.
fn parse_chapter_from_filename(filename: &str) -> Option<i32> {
    let name = filename.strip_suffix(".md")?;
    let digits = name.strip_prefix("ch")?;
    let num_str = digits.split('-').next()?;
    num_str.parse().ok()
}

/// Read the part of a chapter file that can hold its frontmatter, and verify
/// the rest of the file is UTF-8.
///
/// Returns the frontmatter region; the body is never retained or decoded into a
/// string. An unclosed block extends to EOF. A file whose first non-blank line
/// is not a delimiter has no frontmatter and yields an empty region. Body bytes
/// are validated with a fixed-size scratch buffer that carries an incomplete
/// UTF-8 sequence into the next chunk, so an invalid body still skips the
/// chapter and scratch memory stays constant regardless of body line length.
fn read_frontmatter_region(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::{BufRead, Read};

    fn invalid_utf8(e: std::str::Utf8Error) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidData, e)
    }

    // Validate the body in fixed-size chunks without keeping or decoding it.
    // A sequence split across chunks is copied to the front of the scratch
    // buffer and completed by the next read, so a long single-line body costs
    // one constant-size buffer, never a line-sized allocation. An invalid byte
    // sequence anywhere in the chapter still skips it, as the legacy whole-file
    // read did.
    const CHUNK: usize = 8 * 1024;

    let mut reader = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut region = String::new();
    let mut open_indent: Option<usize> = None;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let text = std::str::from_utf8(&line).map_err(invalid_utf8)?;
        if let Some(indent) = open_indent {
            region.push_str(text);
            if closes_frontmatter(text, indent) {
                break;
            }
        } else if !text.trim().is_empty() {
            if let Some(indent) = frontmatter_open_indent(text) {
                open_indent = Some(indent);
                region.push_str(text);
            } else {
                tracing::warn!(
                    path = %path.display(),
                    "chapter file has no leading frontmatter; frontmatter ignored"
                );
                break;
            }
        }
    }
    let mut scratch = [0u8; CHUNK];
    let mut carry = 0usize;
    loop {
        let read = reader.read(&mut scratch[carry..])?;
        if read == 0 {
            if carry > 0 {
                // A sequence still incomplete at EOF is invalid UTF-8.
                std::str::from_utf8(&scratch[..carry]).map_err(invalid_utf8)?;
            }
            break;
        }
        let filled = carry + read;
        match std::str::from_utf8(&scratch[..filled]) {
            Ok(_) => carry = 0,
            Err(e) if e.error_len().is_some() => return Err(invalid_utf8(e)),
            Err(e) => {
                let valid = e.valid_up_to();
                carry = filled - valid;
                debug_assert!(
                    carry <= 3,
                    "an incomplete UTF-8 sequence is at most 3 bytes"
                );
                scratch.copy_within(valid..filled, 0);
            }
        }
    }
    Ok(region)
}

/// Minimal YAML frontmatter parser (key: value pairs only).
/// Returns a `HashMap` of key-value pairs from between `---` delimiters.
fn parse_frontmatter(content: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let mut open_indent: Option<usize> = None;

    for line in content.lines() {
        if let Some(indent) = open_indent {
            if closes_frontmatter(line, indent) {
                break;
            }
            let trimmed = line.trim();
            if let Some((key, value)) = trimmed.split_once(':') {
                let key = key.trim().to_string();
                let value = value
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_string();
                map.insert(key, value);
            }
        } else if !line.trim().is_empty() {
            if let Some(indent) = frontmatter_open_indent(line) {
                open_indent = Some(indent);
            } else {
                break;
            }
        }
    }

    map
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::test_support::fresh_pool;

    async fn insert_test_work(pool: &SqlitePool, work_id: &str) {
        // SAFETY: INSERT against works — runtime query.
        sqlx::query(
            "INSERT INTO works (work_id, creator_id, workspace_slug, status, title,
             long_term_goal, initial_idea, intake_status, inspiration_log, primary_preset_id,
             schedule_ids, created_at, updated_at)
             VALUES (?, 'ctr_test', 'default', 'draft', 'Test', 'Goal', 'Idea', 'pending',
             '[]', 'novel-writing', '[]', ?, ?)",
        )
        .bind(work_id)
        .bind("2026-06-07T10:00:00Z")
        .bind("2026-06-07T10:00:00Z")
        .execute(pool)
        .await
        .unwrap();
    }

    /// Test composition of the reconcile phases: read-only diff, file resync
    /// through the pure renderer, then the DB index apply. Production commits
    /// the resync bytes through the core Work byte-write port instead.
    async fn reconcile_for_test(
        pool: &SqlitePool,
        work_id: &str,
        work_ref: &str,
        workspace_root: &std::path::Path,
        now: &str,
    ) -> Result<ReconcileReport, LocalDbError> {
        let diff = compute_reconcile_diff(pool, work_id, work_ref, workspace_root).await?;
        for op in &diff.ops {
            let ReconcileOp::ResyncFileStatus {
                rel_child,
                db_status,
            } = op
            else {
                continue;
            };
            let path = workspace_root.join("Works").join(work_ref).join(rel_child);
            let content = std::fs::read_to_string(&path).map_err(|e| LocalDbError::IoWithPath {
                path: path.to_string_lossy().to_string(),
                source: e,
            })?;
            if let Some(rendered) = render_frontmatter_status(&content, db_status) {
                std::fs::write(&path, rendered).map_err(|e| LocalDbError::IoWithPath {
                    path: path.to_string_lossy().to_string(),
                    source: e,
                })?;
            }
        }
        apply_reconcile_diff(pool, work_id, now, &diff).await
    }

    #[tokio::test]
    async fn test_seed_chapters_creates_rows() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_seed_001").await;

        seed_chapters(&pool, "wrk_seed_001", "my-novel", 5, "2026-06-07T10:00:00Z")
            .await
            .unwrap();

        let chapters = list_chapters(&pool, "wrk_seed_001").await.unwrap();
        assert_eq!(chapters.len(), 5);
        assert_eq!(chapters[0].chapter, 1);
        assert_eq!(chapters[4].chapter, 5);
        assert_eq!(chapters[0].status, "not_started");
        assert!(chapters[0].outline_path.is_some());
        assert!(chapters[0].body_path.is_some());
    }

    #[tokio::test]
    async fn test_seed_chapters_idempotent() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_seed_002").await;

        seed_chapters(&pool, "wrk_seed_002", "my-novel", 3, "2026-06-07T10:00:00Z")
            .await
            .unwrap();

        // Re-seed — should not duplicate
        seed_chapters(&pool, "wrk_seed_002", "my-novel", 3, "2026-06-07T11:00:00Z")
            .await
            .unwrap();

        let count = count_chapters(&pool, "wrk_seed_002").await.unwrap();
        assert_eq!(count, 3);
    }

    #[tokio::test]
    async fn test_seed_chapters_paths_formatted_correctly() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_seed_003").await;

        seed_chapters(
            &pool,
            "wrk_seed_003",
            "cozy-mystery",
            2,
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();

        let chapters = list_chapters(&pool, "wrk_seed_003").await.unwrap();
        assert_eq!(
            chapters[0].outline_path.as_deref(),
            Some("Works/cozy-mystery/Outlines/chapters/ch01-outline.md")
        );
        assert_eq!(
            chapters[0].body_path.as_deref(),
            Some("Works/cozy-mystery/Stories/ch01-ch01.md")
        );
        assert_eq!(
            chapters[1].outline_path.as_deref(),
            Some("Works/cozy-mystery/Outlines/chapters/ch02-outline.md")
        );
    }

    #[tokio::test]
    async fn test_count_chapters_empty() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_seed_004").await;

        let count = count_chapters(&pool, "wrk_seed_004").await.unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn test_insert_and_get_chapter() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_crud_001").await;

        insert_chapter(
            &pool,
            &InsertChapterParams {
                work_id: "wrk_crud_001",
                chapter: 1,
                volume: Some(1),
                slug: Some("introduction"),
                planned_word_count: 5000,
                outline_path: Some("Works/my-novel/Outlines/chapters/ch01-outline.md"),
                body_path: Some("Works/my-novel/Stories/ch01-introduction.md"),
                now: "2026-06-07T10:00:00Z",
            },
        )
        .await
        .unwrap();

        let row = get_chapter(&pool, "wrk_crud_001", 1, 1)
            .await
            .unwrap()
            .expect("chapter should exist");
        assert_eq!(row.chapter, 1);
        assert_eq!(row.volume, Some(1));
        assert_eq!(row.slug.as_deref(), Some("introduction"));
        assert_eq!(row.planned_word_count, 5000);
        assert_eq!(row.status, "not_started");
        assert!(row.actual_word_count.is_none());
    }

    #[tokio::test]
    async fn test_update_status() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_crud_002").await;

        seed_chapters(&pool, "wrk_crud_002", "my-novel", 2, "2026-06-07T10:00:00Z")
            .await
            .unwrap();

        update_status(
            &pool,
            "wrk_crud_002",
            1,
            1,
            "draft",
            None,
            "2026-06-07T11:00:00Z",
        )
        .await
        .unwrap();

        let row = get_chapter(&pool, "wrk_crud_002", 1, 1)
            .await
            .unwrap()
            .expect("chapter 1");
        assert_eq!(row.status, "draft");
        assert!(row.actual_word_count.is_none());

        update_status(
            &pool,
            "wrk_crud_002",
            1,
            1,
            "finalized",
            Some(4200),
            "2026-06-07T12:00:00Z",
        )
        .await
        .unwrap();

        let row = get_chapter(&pool, "wrk_crud_002", 1, 1)
            .await
            .unwrap()
            .expect("chapter 1");
        assert_eq!(row.status, "finalized");
        assert_eq!(row.actual_word_count, Some(4200));
    }

    #[tokio::test]
    async fn test_is_work_completed_all_finalized() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_001").await;

        // V1.38 P0 (T7): completion requires total_planned_chapters, current_chapter,
        // intake_status, and all rows finalized per §6.1.
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = 3, current_chapter = 3, \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_comp_001")
        .execute(&pool)
        .await
        .unwrap();

        seed_chapters(&pool, "wrk_comp_001", "my-novel", 3, "2026-06-07T10:00:00Z")
            .await
            .unwrap();

        for ch in 1..=3 {
            update_status(
                &pool,
                "wrk_comp_001",
                ch,
                1,
                "finalized",
                Some(4000),
                "2026-06-07T12:00:00Z",
            )
            .await
            .unwrap();
        }

        assert!(
            is_work_completed(&pool, "wrk_comp_001").await.unwrap(),
            "3/3 chapters finalized + current_chapter=3 + intake=complete → should be completed"
        );
    }

    #[tokio::test]
    async fn test_is_work_completed_one_draft() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_002").await;

        // SAFETY: UPDATE against works — runtime query.
        sqlx::query("UPDATE works SET total_planned_chapters = 3 WHERE work_id = ?")
            .bind("wrk_comp_002")
            .execute(&pool)
            .await
            .unwrap();

        seed_chapters(&pool, "wrk_comp_002", "my-novel", 3, "2026-06-07T10:00:00Z")
            .await
            .unwrap();

        // Finalize ch1, ch2; leave ch3 as draft
        for ch in 1..=2 {
            update_status(
                &pool,
                "wrk_comp_002",
                ch,
                1,
                "finalized",
                Some(4000),
                "2026-06-07T12:00:00Z",
            )
            .await
            .unwrap();
        }
        update_status(
            &pool,
            "wrk_comp_002",
            3,
            1,
            "draft",
            None,
            "2026-06-07T11:00:00Z",
        )
        .await
        .unwrap();

        assert!(
            !is_work_completed(&pool, "wrk_comp_002").await.unwrap(),
            "2/3 finalized, 1 draft → should NOT be completed"
        );
    }

    // V1.39 P5 (R-V138P0-05): is_work_completed must return false when
    // total_planned_chapters is NULL (Works that never seeded a plan, e.g.
    // intake_status='pending'). Explicit defense-in-depth test — previously
    // covered only by §6.1 control flow, not by a dedicated assertion.
    #[tokio::test]
    async fn test_is_work_completed_false_when_total_planned_chapters_null() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_null").await;

        // insert_test_work leaves total_planned_chapters as NULL by default
        // (intake_status='pending', no chapter plan seeded). §6.1 requires
        // total > 0 — NULL must NOT be treated as "complete".
        assert!(
            !is_work_completed(&pool, "wrk_comp_null").await.unwrap(),
            "total_planned_chapters=NULL → MUST NOT be completed (R-V138P0-05)"
        );

        // Even after intake completes and current_chapter is bumped, NULL
        // total_planned_chapters must still gate completion to false.
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET intake_status = 'complete', current_chapter = 5 \
             WHERE work_id = ?",
        )
        .bind("wrk_comp_null")
        .execute(&pool)
        .await
        .unwrap();

        assert!(
            !is_work_completed(&pool, "wrk_comp_null").await.unwrap(),
            "total_planned_chapters=NULL with intake=complete → still NOT completed"
        );
    }

    // V1.39 P5 (R-V138P0-05 companion): total_planned_chapters = 0 must also
    // gate to false (degenerate value — no chapter plan).
    #[tokio::test]
    async fn test_is_work_completed_false_when_total_planned_chapters_zero() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_zero").await;

        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = 0, intake_status = 'complete', \
             current_chapter = 0 WHERE work_id = ?",
        )
        .bind("wrk_comp_zero")
        .execute(&pool)
        .await
        .unwrap();

        assert!(
            !is_work_completed(&pool, "wrk_comp_zero").await.unwrap(),
            "total_planned_chapters=0 → MUST NOT be completed"
        );
    }

    #[tokio::test]
    async fn test_reconcile_creates_rows_from_filesystem() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_001").await;

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();

        std::fs::write(
            stories_dir.join("ch01-intro.md"),
            "---\ntitle: Intro\nchapter: 1\nstatus: draft\n---\nContent 1",
        )
        .unwrap();
        std::fs::write(
            stories_dir.join("ch02-body.md"),
            "---\ntitle: Body\nchapter: 2\nstatus: not_started\n---\nContent 2",
        )
        .unwrap();
        std::fs::write(
            stories_dir.join("ch03-end.md"),
            "---\ntitle: End\nchapter: 3\nstatus: not_started\n---\nContent 3",
        )
        .unwrap();

        let report = reconcile_for_test(
            &pool,
            "wrk_recon_001",
            "my-novel",
            dir.path(),
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();

        assert_eq!(report.created, 3);
        assert_eq!(report.updated, 0);
        assert_eq!(report.preserved, 0);

        let chapters = list_chapters(&pool, "wrk_recon_001").await.unwrap();
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[0].chapter, 1);
        assert_eq!(chapters[1].chapter, 2);
        assert_eq!(chapters[2].chapter, 3);
    }

    // V1.49 P3 (R-V148P4-W3): compute phase is read-only; apply is the only
    // phase that mutates. This is the DAO-layer evidence that the runtime-lock
    // window can safely exclude the slow filesystem walk.
    #[tokio::test]
    async fn test_compute_is_read_only_then_apply_writes() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_split").await;

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();
        let ch1 = stories_dir.join("ch01-intro.md");
        std::fs::write(
            &ch1,
            "---\ntitle: Intro\nchapter: 1\nstatus: draft\nword_count: 1500\n---\nBody",
        )
        .unwrap();

        // 1. Compute (read-only): produces a CreateChapter op but writes nothing.
        let diff = compute_reconcile_diff(&pool, "wrk_recon_split", "my-novel", dir.path())
            .await
            .unwrap();
        assert_eq!(
            diff.to_report().created,
            1,
            "diff should describe one create"
        );
        assert_eq!(diff.ops.len(), 1);
        assert!(
            list_chapters(&pool, "wrk_recon_split")
                .await
                .unwrap()
                .is_empty(),
            "compute_reconcile_diff must not insert chapter rows"
        );
        let after_compute = std::fs::read_to_string(&ch1).unwrap();
        assert!(
            after_compute.contains("status: draft"),
            "compute_reconcile_diff must not rewrite chapter files: {after_compute}"
        );

        // 2. Apply (write): the diff now materializes the row.
        let report = apply_reconcile_diff(&pool, "wrk_recon_split", "2026-06-17T00:00:00Z", &diff)
            .await
            .unwrap();
        assert_eq!(report.created, 1);
        let rows = list_chapters(&pool, "wrk_recon_split").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].chapter, 1);
        assert_eq!(rows[0].status, "draft");
        assert_eq!(rows[0].actual_word_count, Some(1500));
    }

    #[tokio::test]
    async fn test_reconcile_update_and_idempotent() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_002").await;

        seed_chapters(
            &pool,
            "wrk_recon_002",
            "my-novel",
            3,
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();

        // Create workspace with a file whose frontmatter claims a different
        // status than the DB row. Per §4.5.3 the DB status must win; the file
        // frontmatter is re-synced to the DB status.
        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();

        let ch1_path = stories_dir.join("ch01-intro.md");
        std::fs::write(
            &ch1_path,
            "---\ntitle: Intro\nchapter: 1\nstatus: draft\nword_count: 3200\n---\nContent",
        )
        .unwrap();
        std::fs::write(
            stories_dir.join("ch02-body.md"),
            "---\ntitle: Body\nchapter: 2\nstatus: not_started\n---\nContent",
        )
        .unwrap();
        std::fs::write(
            stories_dir.join("ch03-end.md"),
            "---\ntitle: End\nchapter: 3\nstatus: not_started\n---\nContent",
        )
        .unwrap();

        let report = reconcile_for_test(
            &pool,
            "wrk_recon_002",
            "my-novel",
            dir.path(),
            "2026-06-07T11:00:00Z",
        )
        .await
        .unwrap();

        // ch01: DB status stays `not_started` (SSOT), but word_count is mirrored
        // and the file frontmatter is re-synced.
        assert_eq!(
            report.updated, 1,
            "word_count should be mirrored from file to DB"
        );
        assert_eq!(
            report.resynced, 1,
            "status-conflict file should be re-synced to DB status"
        );
        assert_eq!(report.preserved, 2, "ch02 and ch03 are unchanged");
        assert_eq!(report.created, 0);

        let ch1 = get_chapter(&pool, "wrk_recon_002", 1, 1)
            .await
            .unwrap()
            .expect("ch1");
        assert_eq!(
            ch1.status, "not_started",
            "DB status must win over filesystem frontmatter (§4.5.3)"
        );
        assert_eq!(
            ch1.actual_word_count,
            Some(3200),
            "word_count should be mirrored"
        );

        let ch1_file = std::fs::read_to_string(&ch1_path).unwrap();
        assert!(
            ch1_file.contains("status: not_started"),
            "reconcile should re-sync file frontmatter to DB status per §4.5.3"
        );
        assert!(
            ch1_file.contains("Content"),
            "reconcile must preserve chapter body content"
        );

        // Re-run reconcile — should be fully idempotent now that file matches DB.
        let report2 = reconcile_for_test(
            &pool,
            "wrk_recon_002",
            "my-novel",
            dir.path(),
            "2026-06-07T12:00:00Z",
        )
        .await
        .unwrap();
        assert_eq!(report2.updated, 0);
        assert_eq!(report2.resynced, 0);
        assert_eq!(report2.preserved, 3);
    }

    // I-000405: a chapter whose frontmatter status cannot be rendered is
    // reported as skipped (path + reason), and no resync op is emitted for it,
    // so the counters match what was actually written.
    #[tokio::test]
    async fn test_reconcile_reports_unrenderable_frontmatter_as_skipped() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_skip").await;
        seed_chapters(
            &pool,
            "wrk_recon_skip",
            "my-novel",
            2,
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();
        // Status conflicts with the DB row, but the frontmatter never closes,
        // so no bytes can be rendered to resync it.
        let broken = "---\ntitle: Broken\nchapter: 1\nstatus: draft\nUnclosed body";
        let broken_path = stories_dir.join("ch01-broken.md");
        std::fs::write(&broken_path, broken).unwrap();
        std::fs::write(
            stories_dir.join("ch02-ok.md"),
            "---\ntitle: Ok\nchapter: 2\nstatus: not_started\n---\nBody",
        )
        .unwrap();

        let diff = compute_reconcile_diff(&pool, "wrk_recon_skip", "my-novel", dir.path())
            .await
            .unwrap();
        assert!(
            !diff
                .ops
                .iter()
                .any(|op| matches!(op, ReconcileOp::ResyncFileStatus { .. })),
            "no resync op may stand for an unrenderable chapter: {:?}",
            diff.ops
        );
        assert_eq!(diff.skipped.len(), 1, "one chapter cannot be rendered");
        assert_eq!(
            diff.skipped[0].path,
            "Works/my-novel/Stories/ch01-broken.md"
        );
        assert!(
            diff.skipped[0].reason.contains("cannot be rendered"),
            "skip must carry a reason naming the failure, got {:?}",
            diff.skipped[0].reason
        );

        let report = apply_reconcile_diff(&pool, "wrk_recon_skip", "2026-06-07T11:00:00Z", &diff)
            .await
            .unwrap();
        assert_eq!(report.created, 0);
        assert_eq!(report.updated, 0);
        assert_eq!(report.resynced, 0, "no chapter file was written");
        assert_eq!(report.preserved, 1, "ch02 is unchanged");
        assert_eq!(report.skipped, diff.skipped, "the report carries the skip");
        let accounted = report.created
            + report.updated
            + report.resynced
            + report.preserved
            + u32::try_from(report.skipped.len()).unwrap();
        assert_eq!(
            accounted, 2,
            "no chapter here has a word-count op, so the counters partition both chapters"
        );
        // The unrenderable file keeps its original bytes — nothing was lost.
        assert_eq!(std::fs::read_to_string(&broken_path).unwrap(), broken);
    }

    // I-000405 (review): `skipped` names a skipped status write-back, not an
    // untouched chapter — word-count mirroring for the same chapter still
    // applies.
    #[tokio::test]
    async fn test_reconcile_skips_status_write_back_but_mirrors_word_count() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_skip_wc").await;
        seed_chapters(
            &pool,
            "wrk_recon_skip_wc",
            "my-novel",
            1,
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();
        let broken =
            "---\ntitle: Broken\nchapter: 1\nstatus: draft\nword_count: 1200\nUnclosed body";
        let broken_path = stories_dir.join("ch01-broken.md");
        std::fs::write(&broken_path, broken).unwrap();

        let diff = compute_reconcile_diff(&pool, "wrk_recon_skip_wc", "my-novel", dir.path())
            .await
            .unwrap();
        assert!(
            !diff
                .ops
                .iter()
                .any(|op| matches!(op, ReconcileOp::ResyncFileStatus { .. })),
            "the status write-back must be skipped: {:?}",
            diff.ops
        );
        assert!(
            diff.ops
                .iter()
                .any(|op| matches!(op, ReconcileOp::UpdateWordCount { chapter: 1, .. })),
            "word-count mirroring must still be emitted: {:?}",
            diff.ops
        );
        assert_eq!(diff.skipped.len(), 1, "one skipped status write-back");
        assert_eq!(
            diff.skipped[0].path,
            "Works/my-novel/Stories/ch01-broken.md"
        );

        let report =
            apply_reconcile_diff(&pool, "wrk_recon_skip_wc", "2026-06-07T11:00:00Z", &diff)
                .await
                .unwrap();
        assert_eq!(report.updated, 1, "the word count is mirrored into the DB");
        assert_eq!(report.resynced, 0);
        assert_eq!(report.skipped, diff.skipped);

        let row = get_chapter(&pool, "wrk_recon_skip_wc", 1, 1)
            .await
            .unwrap()
            .expect("ch1");
        assert_eq!(row.actual_word_count, Some(1200), "word_count is mirrored");
        assert_eq!(row.status, "not_started", "status stays the DB SSOT");
        assert_eq!(
            std::fs::read_to_string(&broken_path).unwrap(),
            broken,
            "the file's frontmatter status is unchanged"
        );
    }

    // The read phase validates body bytes without decoding them. A chapter whose
    // body is not valid UTF-8 is skipped exactly as the legacy whole-file read
    // skipped it, while a sibling chapter with a valid body still reconciles.
    #[tokio::test]
    async fn test_reconcile_skips_invalid_utf8_body() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_region").await;

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();
        let mut invalid = b"---\ntitle: Binary\nchapter: 1\nstatus: draft\n---\n".to_vec();
        invalid.extend_from_slice(&[0xff, 0xfe, 0x00]);
        std::fs::write(stories_dir.join("ch01-binary.md"), invalid).unwrap();
        std::fs::write(
            stories_dir.join("ch02-ok.md"),
            "---\ntitle: Ok\nchapter: 2\nstatus: not_started\n---\nBody",
        )
        .unwrap();

        let diff = compute_reconcile_diff(&pool, "wrk_recon_region", "my-novel", dir.path())
            .await
            .unwrap();
        assert_eq!(
            diff.to_report().created,
            1,
            "the invalid-UTF-8 body still skips its chapter: {:?}",
            diff.ops
        );
        assert!(
            diff.ops
                .iter()
                .any(|op| matches!(op, ReconcileOp::CreateChapter { chapter: 2, .. })),
            "the valid chapter is still created: {:?}",
            diff.ops
        );
        assert!(
            !diff
                .ops
                .iter()
                .any(|op| matches!(op, ReconcileOp::CreateChapter { chapter: 1, .. })),
            "the binary-body chapter must be skipped: {:?}",
            diff.ops
        );
    }

    // Body validation streams fixed-size chunks instead of whole lines: a long
    // single line must validate across chunk boundaries (2/3/4-byte sequences
    // straddling them), and invalid bytes — mid-body or a sequence truncated at
    // EOF — must still skip the chapter exactly as the legacy full read did.
    #[tokio::test]
    async fn test_reconcile_validates_long_single_line_body_in_fixed_chunks() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_long").await;

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();

        // One body line, no newline, > 8 KiB so many chunks see partial
        // sequences.
        let mut valid = String::from("---\ntitle: Long\nchapter: 1\nstatus: draft\n---\n");
        for i in 0..(1024 * 1024 / 6) {
            match i % 3 {
                0 => valid.push('é'),
                1 => valid.push('漢'),
                _ => valid.push('🎉'),
            }
        }
        std::fs::write(stories_dir.join("ch01-long.md"), valid.as_bytes()).unwrap();

        // Invalid byte in the middle of an otherwise valid long line.
        let mut invalid = b"---\ntitle: Bad\nchapter: 2\nstatus: draft\n---\n".to_vec();
        invalid.resize(invalid.len() + 900_000, b'a');
        invalid.push(0xff);
        invalid.resize(invalid.len() + 1000, b'a');
        std::fs::write(stories_dir.join("ch02-invalid.md"), &invalid).unwrap();

        // Valid prefix, sequence truncated at EOF.
        let mut truncated = b"---\ntitle: Trunc\nchapter: 3\nstatus: draft\n---\nabc".to_vec();
        truncated.extend_from_slice(&[0xe6, 0xbc]);
        std::fs::write(stories_dir.join("ch03-truncated.md"), &truncated).unwrap();

        let diff = compute_reconcile_diff(&pool, "wrk_recon_long", "my-novel", dir.path())
            .await
            .unwrap();
        assert_eq!(
            diff.to_report().created,
            1,
            "only the valid long body reconciles: {:?}",
            diff.ops
        );
        assert!(
            diff.ops
                .iter()
                .any(|op| matches!(op, ReconcileOp::CreateChapter { chapter: 1, .. })),
            "the valid long line must validate across chunks: {:?}",
            diff.ops
        );
        assert!(
            diff.ops
                .iter()
                .all(|op| !matches!(op, ReconcileOp::CreateChapter { chapter: 2 | 3, .. })),
            "invalid and truncated bodies must still be skipped: {:?}",
            diff.ops
        );
    }

    // Rows are loaded once and keyed by `(volume, chapter)`, exactly like the
    // per-file `get_chapter` PK lookup it replaces: the same chapter number in
    // two volumes must match each volume's own row.
    #[tokio::test]
    async fn test_reconcile_matches_rows_by_volume_and_chapter() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_vkey").await;
        seed_chapters_multi_volume(
            &pool,
            "wrk_recon_vkey",
            "my-novel",
            2,
            1,
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();
        update_status(
            &pool,
            "wrk_recon_vkey",
            1,
            2,
            "draft",
            None,
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();
        std::fs::write(
            stories_dir.join("ch01-v1.md"),
            "---\ntitle: V1\nchapter: 1\nstatus: draft\n---\nBody",
        )
        .unwrap();
        std::fs::write(
            stories_dir.join("ch01-v2.md"),
            "---\ntitle: V2\nchapter: 1\nvolume: 2\nstatus: not_started\n---\nBody",
        )
        .unwrap();

        let diff = compute_reconcile_diff(&pool, "wrk_recon_vkey", "my-novel", dir.path())
            .await
            .unwrap();
        assert_eq!(
            diff.to_report().created,
            0,
            "both files have a row: {:?}",
            diff.ops
        );
        assert_eq!(
            diff.to_report().resynced,
            2,
            "each file conflicts with its own volume's row: {:?}",
            diff.ops
        );
        assert!(
            diff.ops.iter().any(|op| matches!(
                op,
                ReconcileOp::ResyncFileStatus { rel_child, db_status }
                    if rel_child == std::path::Path::new("Stories/ch01-v1.md")
                        && db_status == "not_started"
            )),
            "volume 1 chapter 1 must resync to volume 1's row: {:?}",
            diff.ops
        );
        assert!(
            diff.ops.iter().any(|op| matches!(
                op,
                ReconcileOp::ResyncFileStatus { rel_child, db_status }
                    if rel_child == std::path::Path::new("Stories/ch01-v2.md")
                        && db_status == "draft"
            )),
            "volume 2 chapter 1 must resync to volume 2's row: {:?}",
            diff.ops
        );
    }

    // A status conflict previews exactly the resync + word-count decisions its
    // apply reports: the dry-run counts and the apply counts must agree.
    #[tokio::test]
    async fn test_reconcile_status_conflict_dry_run_matches_apply() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_parity").await;
        seed_chapters(
            &pool,
            "wrk_recon_parity",
            "my-novel",
            1,
            "2026-06-07T10:00:00Z",
        )
        .await
        .unwrap();

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();
        let file = stories_dir.join("ch01-intro.md");
        std::fs::write(
            &file,
            "---\ntitle: Intro\nchapter: 1\nstatus: draft\nword_count: 2100\n---\nBody",
        )
        .unwrap();

        // Preview: the counts describe the conflict, and nothing mutates.
        let diff = compute_reconcile_diff(&pool, "wrk_recon_parity", "my-novel", dir.path())
            .await
            .unwrap();
        let preview = diff.to_report();
        assert_eq!(preview.resynced, 1, "the conflict previews one resync");
        assert_eq!(preview.updated, 1, "the word count previews one update");
        let preview_row = get_chapter(&pool, "wrk_recon_parity", 1, 1)
            .await
            .unwrap()
            .expect("ch1");
        assert_eq!(
            preview_row.status, "not_started",
            "the preview must not change the DB status"
        );
        assert_eq!(
            preview_row.actual_word_count, None,
            "the preview must not mirror the word count"
        );
        assert!(
            std::fs::read_to_string(&file)
                .unwrap()
                .contains("status: draft"),
            "the preview must not rewrite the chapter file"
        );

        // Apply: the same decisions, now observable in the DB and the file.
        let report = reconcile_for_test(
            &pool,
            "wrk_recon_parity",
            "my-novel",
            dir.path(),
            "2026-06-07T11:00:00Z",
        )
        .await
        .unwrap();
        assert_eq!(report.created, preview.created);
        assert_eq!(report.updated, preview.updated);
        assert_eq!(report.resynced, preview.resynced);
        assert_eq!(report.preserved, preview.preserved);
        assert_eq!(report.skipped, preview.skipped);

        let applied_row = get_chapter(&pool, "wrk_recon_parity", 1, 1)
            .await
            .unwrap()
            .expect("ch1");
        assert_eq!(
            applied_row.status, "not_started",
            "apply keeps the DB status as the SSOT"
        );
        assert_eq!(
            applied_row.actual_word_count,
            Some(2100),
            "apply mirrors the file word count into the DB"
        );
        let applied = std::fs::read_to_string(&file).unwrap();
        assert!(
            applied.contains("status: not_started"),
            "apply resyncs the file frontmatter to the DB status: {applied}"
        );
        assert!(
            applied.contains("Body"),
            "apply preserves the chapter body: {applied}"
        );
    }

    // Frontmatter re-sync rendering is pure (V1.48 P4-fix1 W-1 qc2). The atomic
    // byte write itself is the Work port's `fsync_write_atomic`, covered by
    // nexus-core's `work_artifact` tests.
    #[test]
    fn frontmatter_region_uses_opening_indent_or_column_zero() {
        let region = |content| match frontmatter_region(content) {
            FrontmatterRegion::Closed { region, .. } => Some(region),
            _ => None,
        };
        let unclosed = |content| match frontmatter_region(content) {
            FrontmatterRegion::Unclosed { region, .. } => Some(region),
            _ => None,
        };

        assert_eq!(
            region("---\nstatus: draft\n---\nBody"),
            Some("status: draft\n")
        );
        assert_eq!(
            region("  ---\nstatus: draft\n  ---\nBody"),
            Some("status: draft\n")
        );
        assert_eq!(
            region("  ---\nstatus: draft\n---\nBody"),
            Some("status: draft\n")
        );
        assert_eq!(
            unclosed("---\nstatus: draft\n  ---\nBody"),
            Some("status: draft\n  ---\nBody")
        );
        assert_eq!(frontmatter_region("Body only\n"), FrontmatterRegion::Absent);
        assert_eq!(
            region("\n  \n---\nstatus: draft\n---\nBody"),
            Some("status: draft\n")
        );
        assert_eq!(
            frontmatter_region("Body first\n---\nstatus: draft\n---\n"),
            FrontmatterRegion::Absent
        );

        assert_eq!(
            frontmatter_region("---\nstatus: draft\n---\nBody"),
            FrontmatterRegion::Closed {
                header: "---\n",
                region: "status: draft\n",
                closing: "---\n",
                body: "Body",
            }
        );
    }

    #[test]
    fn parse_frontmatter_ignores_preamble_and_reads_leading_blanks() {
        let parsed = parse_frontmatter(
            "preamble line\n---\nvolume: 2\nstatus: finalized\nword_count: 42\n---\nBody",
        );
        assert!(parsed.is_empty(), "a preamble is not frontmatter");

        let parsed = parse_frontmatter("\n  \n---\nvolume: 2\nstatus: finalized\n---\nBody");
        assert_eq!(parsed.get("volume").map(String::as_str), Some("2"));
        assert_eq!(parsed.get("status").map(String::as_str), Some("finalized"));
    }

    #[test]
    fn render_frontmatter_status_rejects_a_later_delimiter() {
        assert!(
            render_frontmatter_status("----\nstatus: draft\n---\nBody", "finalized").is_none(),
            "the writer must not rewrite a line the region readers treat as absent"
        );
    }

    #[test]
    fn render_frontmatter_status_rejects_a_deeper_closer() {
        assert!(
            render_frontmatter_status("---\nstatus: draft\n  ---\nBody", "finalized").is_none()
        );
        let rendered =
            render_frontmatter_status("  ---\nstatus: draft\n---\nBody", "finalized").unwrap();
        assert!(rendered.contains("status: finalized"), "{rendered}");
    }

    #[test]
    fn render_frontmatter_status_keeps_crlf_terminators() {
        let rendered =
            render_frontmatter_status("---\r\nstatus: draft\r\n---\r\nBody", "finalized").unwrap();
        assert_eq!(
            rendered, "---\r\nstatus: finalized\r\n---\r\nBody",
            "a replaced status line keeps the document terminator"
        );

        let rendered = render_frontmatter_status("---\r\n---\r\nBody", "finalized").unwrap();
        assert_eq!(
            rendered, "---\r\nstatus: finalized\r\n---\r\nBody",
            "an inserted status line matches the document terminator"
        );
    }

    #[test]
    fn test_render_frontmatter_status_resyncs_and_preserves_body() {
        let rendered = render_frontmatter_status(
            "---\ntitle: Intro\nchapter: 1\nstatus: finalized\n---\nContent",
            "draft",
        )
        .expect("well-formed frontmatter renders");
        assert!(rendered.contains("status: draft"), "{rendered}");
        assert!(
            !rendered.contains("status: finalized"),
            "the DB status replaces the file status: {rendered}"
        );
        assert!(rendered.contains("title: Intro"), "{rendered}");
        assert!(
            rendered.contains("Content"),
            "body content must be preserved: {rendered}"
        );

        // No frontmatter block, or one that never closes: leave the file alone.
        assert!(render_frontmatter_status("Body only\n", "draft").is_none());
        assert!(render_frontmatter_status("---\nstatus: draft\nBody only\n", "draft").is_none());
    }

    // R-V142P1-F-003: Volume-aware reconcile
    #[tokio::test]
    async fn test_reconcile_volume_aware_from_frontmatter() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_recon_vol").await;

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();

        // Volume 1 chapter (no volume field → defaults to 1)
        std::fs::write(
            stories_dir.join("ch01-intro.md"),
            "---\ntitle: Intro\nchapter: 1\nstatus: draft\n---\nContent",
        )
        .unwrap();

        // Volume 2 chapter (explicit volume: 2 in frontmatter)
        std::fs::write(
            stories_dir.join("ch01-v2-opening.md"),
            "---\ntitle: Opening\nchapter: 1\nvolume: 2\nstatus: not_started\n---\nContent V2",
        )
        .unwrap();

        let report = reconcile_for_test(
            &pool,
            "wrk_recon_vol",
            "my-novel",
            dir.path(),
            "2026-06-12T10:00:00Z",
        )
        .await
        .unwrap();

        assert_eq!(report.created, 2);

        let ch_v1 = get_chapter(&pool, "wrk_recon_vol", 1, 1)
            .await
            .unwrap()
            .expect("v1 ch1");
        assert_eq!(ch_v1.status, "draft");
        assert_eq!(ch_v1.volume, Some(1));

        let ch_v2 = get_chapter(&pool, "wrk_recon_vol", 1, 2)
            .await
            .unwrap()
            .expect("v2 ch1");
        assert_eq!(ch_v2.status, "not_started");
        assert_eq!(ch_v2.volume, Some(2));
    }

    // V1.38 P0 (T10): Multi-chapter selection and completion hermetic tests

    /// Helper: set up a work with `total_planned_chapters` and `intake_status`.
    async fn setup_work_for_selection(pool: &SqlitePool, work_id: &str, total: i32) {
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = ?, current_chapter = 0, \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind(total)
        .bind(work_id)
        .execute(pool)
        .await
        .unwrap();
    }

    // T10.1: next_chapter selection order (3-chapter Work with mixed statuses)
    #[tokio::test]
    async fn test_next_chapter_selects_lowest_not_started() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_sel_001").await;
        setup_work_for_selection(&pool, "wrk_sel_001", 3).await;
        seed_chapters(&pool, "wrk_sel_001", "my-novel", 3, "2026-06-08T10:00:00Z")
            .await
            .unwrap();

        // ch1=finalized, ch2=not_started, ch3=not_started
        update_status(
            &pool,
            "wrk_sel_001",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-08T11:00:00Z",
        )
        .await
        .unwrap();

        let next = next_chapter(&pool, "wrk_sel_001").await.unwrap();
        assert_eq!(next, Some(2), "should select ch2 (lowest not_started)");
    }

    // T10.2: next_chapter resumes lowest active chapter (draft beats later not_started)
    #[tokio::test]
    async fn test_next_chapter_resumes_draft() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_sel_002").await;
        setup_work_for_selection(&pool, "wrk_sel_002", 3).await;
        seed_chapters(&pool, "wrk_sel_002", "my-novel", 3, "2026-06-08T10:00:00Z")
            .await
            .unwrap();

        // ch1=finalized, ch2=draft, ch3=not_started
        update_status(
            &pool,
            "wrk_sel_002",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-08T11:00:00Z",
        )
        .await
        .unwrap();
        update_status(
            &pool,
            "wrk_sel_002",
            2,
            1,
            "draft",
            None,
            "2026-06-08T12:00:00Z",
        )
        .await
        .unwrap();

        // ch2 is draft (lower chapter) — must resume it, not skip to ch3
        let next = next_chapter(&pool, "wrk_sel_002").await.unwrap();
        assert_eq!(
            next,
            Some(2),
            "should resume ch2 (draft, lowest active chapter) over ch3 (not_started)"
        );

        // Now finalize ch2 too — ch3 (not_started) is the only active chapter left
        update_status(
            &pool,
            "wrk_sel_002",
            2,
            1,
            "finalized",
            Some(4000),
            "2026-06-08T13:00:00Z",
        )
        .await
        .unwrap();

        let next2 = next_chapter(&pool, "wrk_sel_002").await.unwrap();
        assert_eq!(
            next2,
            Some(3),
            "should select ch3 (not_started) after ch2 finalized"
        );
    }

    // T10.3: Outlined chapter is not skipped in favor of later chapters
    #[tokio::test]
    async fn test_next_chapter_outlined_not_skipped() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_sel_003").await;
        setup_work_for_selection(&pool, "wrk_sel_003", 3).await;
        seed_chapters(&pool, "wrk_sel_003", "my-novel", 3, "2026-06-08T10:00:00Z")
            .await
            .unwrap();

        // ch1=outlined, ch2=not_started — lowest active chapter wins (ch1)
        update_status(
            &pool,
            "wrk_sel_003",
            1,
            1,
            "outlined",
            None,
            "2026-06-08T11:00:00Z",
        )
        .await
        .unwrap();

        let next = next_chapter(&pool, "wrk_sel_003").await.unwrap();
        assert_eq!(
            next,
            Some(1),
            "ch1 (outlined) should be selected over ch2 (not_started) — lowest active chapter wins"
        );

        // Now finalize ch1 — ch2 (not_started) becomes the next active chapter
        update_status(
            &pool,
            "wrk_sel_003",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-08T12:00:00Z",
        )
        .await
        .unwrap();

        let next2 = next_chapter(&pool, "wrk_sel_003").await.unwrap();
        assert_eq!(
            next2,
            Some(2),
            "ch2 (not_started) should be selected after ch1 finalized"
        );
    }

    // T10.8: Finalized chapters are excluded from selection
    #[tokio::test]
    async fn test_next_chapter_skips_finalized() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_sel_004").await;
        setup_work_for_selection(&pool, "wrk_sel_004", 3).await;
        seed_chapters(&pool, "wrk_sel_004", "my-novel", 3, "2026-06-08T10:00:00Z")
            .await
            .unwrap();

        // ch1=finalized, ch2=outlined, ch3=draft
        update_status(
            &pool,
            "wrk_sel_004",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-08T11:00:00Z",
        )
        .await
        .unwrap();
        update_status(
            &pool,
            "wrk_sel_004",
            2,
            1,
            "outlined",
            None,
            "2026-06-08T12:00:00Z",
        )
        .await
        .unwrap();
        update_status(
            &pool,
            "wrk_sel_004",
            3,
            1,
            "draft",
            None,
            "2026-06-08T13:00:00Z",
        )
        .await
        .unwrap();

        let next = next_chapter(&pool, "wrk_sel_004").await.unwrap();
        assert_eq!(
            next,
            Some(2),
            "should select ch2 (outlined, lowest active) — ch1 finalized excluded"
        );
    }

    // T10.4: Completion stops when all rows finalized + intake complete + current_chapter OK
    #[tokio::test]
    async fn test_completion_all_finalized() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_010").await;
        setup_work_for_selection(&pool, "wrk_comp_010", 2).await;

        // SAFETY: UPDATE current_chapter — runtime query.
        sqlx::query("UPDATE works SET current_chapter = 2 WHERE work_id = ?")
            .bind("wrk_comp_010")
            .execute(&pool)
            .await
            .unwrap();

        seed_chapters(&pool, "wrk_comp_010", "my-novel", 2, "2026-06-08T10:00:00Z")
            .await
            .unwrap();

        for ch in 1..=2 {
            update_status(
                &pool,
                "wrk_comp_010",
                ch,
                1,
                "finalized",
                Some(4000),
                "2026-06-08T12:00:00Z",
            )
            .await
            .unwrap();
        }

        assert!(
            is_work_completed(&pool, "wrk_comp_010").await.unwrap(),
            "all finalized + current_chapter=2 + intake=complete → completed"
        );

        // next_chapter should return None (no eligible chapters)
        let next = next_chapter(&pool, "wrk_comp_010").await.unwrap();
        assert_eq!(next, None, "no next chapter when all finalized");
    }

    // T10.5: Completion does NOT fire when one row is still draft
    #[tokio::test]
    async fn test_completion_blocked_by_draft() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_011").await;
        setup_work_for_selection(&pool, "wrk_comp_011", 3).await;

        // SAFETY: UPDATE current_chapter — runtime query.
        sqlx::query("UPDATE works SET current_chapter = 2 WHERE work_id = ?")
            .bind("wrk_comp_011")
            .execute(&pool)
            .await
            .unwrap();

        seed_chapters(&pool, "wrk_comp_011", "my-novel", 3, "2026-06-08T10:00:00Z")
            .await
            .unwrap();

        // ch1, ch2 finalized; ch3 draft
        for ch in 1..=2 {
            update_status(
                &pool,
                "wrk_comp_011",
                ch,
                1,
                "finalized",
                Some(4000),
                "2026-06-08T12:00:00Z",
            )
            .await
            .unwrap();
        }
        update_status(
            &pool,
            "wrk_comp_011",
            3,
            1,
            "draft",
            None,
            "2026-06-08T13:00:00Z",
        )
        .await
        .unwrap();

        assert!(
            !is_work_completed(&pool, "wrk_comp_011").await.unwrap(),
            "ch3 still draft → should NOT be completed"
        );
    }

    // T10.6: Completion blocked when intake_status != 'complete'
    #[tokio::test]
    async fn test_completion_blocked_by_intake() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_012").await;

        // Set total + current_chapter but NOT intake_status (stays 'pending')
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = 1, current_chapter = 1 WHERE work_id = ?",
        )
        .bind("wrk_comp_012")
        .execute(&pool)
        .await
        .unwrap();

        seed_chapters(&pool, "wrk_comp_012", "my-novel", 1, "2026-06-08T10:00:00Z")
            .await
            .unwrap();
        update_status(
            &pool,
            "wrk_comp_012",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-08T12:00:00Z",
        )
        .await
        .unwrap();

        assert!(
            !is_work_completed(&pool, "wrk_comp_012").await.unwrap(),
            "intake_status='pending' → should NOT be completed even if all finalized"
        );
    }

    // F-002: is_work_completed novel-profile early-exit narrowing
    #[tokio::test]
    async fn test_completion_novel_profile_needs_full_check() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_comp_novel_001").await;

        // Set work_profile='novel', all §6.1 conditions met, but works.status='draft'
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET work_profile = 'novel', total_planned_chapters = 2, \
             current_chapter = 2, intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_comp_novel_001")
        .execute(&pool)
        .await
        .unwrap();

        seed_chapters(
            &pool,
            "wrk_comp_novel_001",
            "my-novel",
            2,
            "2026-06-08T10:00:00Z",
        )
        .await
        .unwrap();

        for ch in 1..=2 {
            update_status(
                &pool,
                "wrk_comp_novel_001",
                ch,
                1,
                "finalized",
                Some(4000),
                "2026-06-08T12:00:00Z",
            )
            .await
            .unwrap();
        }

        // works.status is still 'draft' but §6.1 conditions are met → completed
        assert!(
            is_work_completed(&pool, "wrk_comp_novel_001").await.unwrap(),
            "novel-profile Work: all §6.1 conditions met → completed even when works.status='draft'"
        );

        // Now set works.status='completed' — still returns true
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query("UPDATE works SET status = 'completed' WHERE work_id = ?")
            .bind("wrk_comp_novel_001")
            .execute(&pool)
            .await
            .unwrap();

        assert!(
            is_work_completed(&pool, "wrk_comp_novel_001")
                .await
                .unwrap(),
            "novel-profile Work: completed status + all §6.1 met → still completed"
        );

        // Now introduce an unfinalized row — should return false despite works.status='completed'
        update_status(
            &pool,
            "wrk_comp_novel_001",
            1,
            1,
            "draft",
            None,
            "2026-06-08T13:00:00Z",
        )
        .await
        .unwrap();

        assert!(
            !is_work_completed(&pool, "wrk_comp_novel_001").await.unwrap(),
            "novel-profile Work: works.status='completed' but ch1 is draft → NOT completed (§6.1 authoritative)"
        );
    }

    // T10.7: One-chapter compatibility (V1.36 path still works)
    #[tokio::test]
    async fn test_one_chapter_v136_compatible() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_compat_001").await;

        // V1.36 style: single chapter, intake complete
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = 1, intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_compat_001")
        .execute(&pool)
        .await
        .unwrap();

        seed_chapters(
            &pool,
            "wrk_compat_001",
            "my-novel",
            1,
            "2026-06-08T10:00:00Z",
        )
        .await
        .unwrap();

        // Before finalizing: next_chapter should return ch1
        let next = next_chapter(&pool, "wrk_compat_001").await.unwrap();
        assert_eq!(next, Some(1), "single-chapter Work should select ch1");

        update_status(
            &pool,
            "wrk_compat_001",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-08T12:00:00Z",
        )
        .await
        .unwrap();
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query("UPDATE works SET current_chapter = 1 WHERE work_id = ?")
            .bind("wrk_compat_001")
            .execute(&pool)
            .await
            .unwrap();

        assert!(
            is_work_completed(&pool, "wrk_compat_001").await.unwrap(),
            "single-chapter V1.36 path should complete"
        );

        let next2 = next_chapter(&pool, "wrk_compat_001").await.unwrap();
        assert_eq!(
            next2, None,
            "no next chapter after single-chapter completion"
        );
    }

    // F-003: game_bible profile completion gate (V1.54 P1 T8).
    // is_work_completed must return Ok(false) for game-bible Works
    // regardless of works.status — completion detection is deferred to V1.55+.
    #[tokio::test]
    async fn test_is_work_completed_game_bible_returns_false() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_game_bible_001").await;

        // Set work_profile to game_bible and works.status to 'completed'
        // SAFETY: UPDATE against works — runtime query for profile gate test.
        sqlx::query(
            "UPDATE works SET work_profile = 'game_bible', status = 'completed', \
             intake_status = 'complete', total_planned_chapters = 1, current_chapter = 1 \
             WHERE work_id = ?",
        )
        .bind("wrk_game_bible_001")
        .execute(&pool)
        .await
        .unwrap();

        // Even with status='completed', game-bible Works should return false —
        // the game-bible profile gate prevents the novel completion logic from
        // applying to game-bible Works.
        assert!(
            !is_work_completed(&pool, "wrk_game_bible_001")
                .await
                .unwrap(),
            "game-bible profile: is_work_completed must return false \
             (novel completion bypassed; design completion via is_game_bible_design_complete)"
        );
    }

    // V1.55 P2: is_game_bible_design_complete tests
    #[tokio::test]
    async fn test_is_game_bible_design_complete_all_accepted() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_gb_comp_001").await;

        // SAFETY: UPDATE — runtime query.
        sqlx::query(
            "UPDATE works SET work_profile = 'game_bible', work_ref = 'my-game', \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_gb_comp_001")
        .execute(&pool)
        .await
        .unwrap();

        let design_dir = dir.path().join("Works").join("my-game").join("Design");
        std::fs::create_dir_all(&design_dir).unwrap();
        for filename in ["overview.md", "pillars.md", "mechanics.md"] {
            std::fs::write(
                design_dir.join(filename),
                "---\nsection_status: accepted\nsection_weight: critical\n---\n\n# Content\n",
            )
            .unwrap();
        }

        assert!(
            is_game_bible_design_complete(&pool, "wrk_gb_comp_001", dir.path())
                .await
                .unwrap(),
            "all critical sections accepted → design complete"
        );
    }

    #[tokio::test]
    async fn test_is_game_bible_design_complete_one_draft() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_gb_comp_002").await;

        sqlx::query(
            "UPDATE works SET work_profile = 'game_bible', work_ref = 'my-game-2', \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_gb_comp_002")
        .execute(&pool)
        .await
        .unwrap();

        let design_dir = dir.path().join("Works").join("my-game-2").join("Design");
        std::fs::create_dir_all(&design_dir).unwrap();
        for (filename, status) in [
            ("overview.md", "accepted"),
            ("pillars.md", "draft"),
            ("mechanics.md", "accepted"),
        ] {
            std::fs::write(
                design_dir.join(filename),
                format!(
                    "---\nsection_status: {status}\nsection_weight: critical\n---\n\n# Content\n"
                ),
            )
            .unwrap();
        }

        assert!(
            !is_game_bible_design_complete(&pool, "wrk_gb_comp_002", dir.path())
                .await
                .unwrap(),
            "pillars is draft → design NOT complete"
        );
    }

    #[tokio::test]
    async fn test_is_game_bible_design_complete_missing_files() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_gb_comp_003").await;

        sqlx::query(
            "UPDATE works SET work_profile = 'game_bible', work_ref = 'my-game-3', \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_gb_comp_003")
        .execute(&pool)
        .await
        .unwrap();

        // Design dir empty — no critical files
        let design_dir = dir.path().join("Works").join("my-game-3").join("Design");
        std::fs::create_dir_all(&design_dir).unwrap();

        assert!(
            !is_game_bible_design_complete(&pool, "wrk_gb_comp_003", dir.path())
                .await
                .unwrap(),
            "missing critical files → design NOT complete"
        );
    }

    #[tokio::test]
    async fn test_is_game_bible_design_complete_intake_pending() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_gb_comp_004").await;

        // intake_status is pending
        sqlx::query(
            "UPDATE works SET work_profile = 'game_bible', work_ref = 'my-game-4', \
             intake_status = 'pending' WHERE work_id = ?",
        )
        .bind("wrk_gb_comp_004")
        .execute(&pool)
        .await
        .unwrap();

        let design_dir = dir.path().join("Works").join("my-game-4").join("Design");
        std::fs::create_dir_all(&design_dir).unwrap();
        for filename in ["overview.md", "pillars.md", "mechanics.md"] {
            std::fs::write(
                design_dir.join(filename),
                "---\nsection_status: accepted\nsection_weight: critical\n---\n\n# Content\n",
            )
            .unwrap();
        }

        assert!(
            !is_game_bible_design_complete(&pool, "wrk_gb_comp_004", dir.path())
                .await
                .unwrap(),
            "intake is pending → design NOT complete"
        );
    }

    // V1.60 P1: is_script_complete tests

    #[tokio::test]
    async fn test_is_script_complete_all_accepted() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_scr_comp_001").await;

        // SAFETY: UPDATE — runtime query.
        sqlx::query(
            "UPDATE works SET work_profile = 'script', work_ref = 'my-script', \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_scr_comp_001")
        .execute(&pool)
        .await
        .unwrap();

        let scripts_dir = dir.path().join("Works").join("my-script").join("Scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let beats_dir = dir.path().join("Works").join("my-script").join("Beats");
        std::fs::create_dir_all(&beats_dir).unwrap();

        std::fs::write(
            scripts_dir.join("script.md"),
            "---\nsection_status: accepted\nsection_weight: critical\n---\n\n# Script\n",
        )
        .unwrap();
        std::fs::write(
            beats_dir.join("beat-sheet.md"),
            "---\nsection_status: accepted\nsection_weight: critical\n---\n\n# Beat Sheet\n",
        )
        .unwrap();

        assert!(
            is_script_complete(&pool, "wrk_scr_comp_001", dir.path())
                .await
                .unwrap(),
            "all critical script sections accepted → script complete"
        );
    }

    #[tokio::test]
    async fn test_is_script_complete_one_draft() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_scr_comp_002").await;

        sqlx::query(
            "UPDATE works SET work_profile = 'script', work_ref = 'my-script-2', \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_scr_comp_002")
        .execute(&pool)
        .await
        .unwrap();

        let scripts_dir = dir.path().join("Works").join("my-script-2").join("Scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let beats_dir = dir.path().join("Works").join("my-script-2").join("Beats");
        std::fs::create_dir_all(&beats_dir).unwrap();

        std::fs::write(
            scripts_dir.join("script.md"),
            "---\nsection_status: accepted\nsection_weight: critical\n---\n\n# Script\n",
        )
        .unwrap();
        std::fs::write(
            beats_dir.join("beat-sheet.md"),
            "---\nsection_status: draft\nsection_weight: critical\n---\n\n# Beat Sheet\n",
        )
        .unwrap();

        assert!(
            !is_script_complete(&pool, "wrk_scr_comp_002", dir.path())
                .await
                .unwrap(),
            "beat-sheet is draft → script NOT complete"
        );
    }

    #[tokio::test]
    async fn test_is_script_complete_missing_files() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_scr_comp_003").await;

        sqlx::query(
            "UPDATE works SET work_profile = 'script', work_ref = 'my-script-3', \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("wrk_scr_comp_003")
        .execute(&pool)
        .await
        .unwrap();

        // Scripts/ dir exists but no script.md
        let scripts_dir = dir.path().join("Works").join("my-script-3").join("Scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        // Beats/ dir empty — no beat-sheet.md
        let beats_dir = dir.path().join("Works").join("my-script-3").join("Beats");
        std::fs::create_dir_all(&beats_dir).unwrap();

        assert!(
            !is_script_complete(&pool, "wrk_scr_comp_003", dir.path())
                .await
                .unwrap(),
            "missing critical files → script NOT complete"
        );
    }

    #[tokio::test]
    async fn test_is_script_complete_intake_pending() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_scr_comp_004").await;

        // intake_status is pending
        sqlx::query(
            "UPDATE works SET work_profile = 'script', work_ref = 'my-script-4', \
             intake_status = 'pending' WHERE work_id = ?",
        )
        .bind("wrk_scr_comp_004")
        .execute(&pool)
        .await
        .unwrap();

        let scripts_dir = dir.path().join("Works").join("my-script-4").join("Scripts");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        let beats_dir = dir.path().join("Works").join("my-script-4").join("Beats");
        std::fs::create_dir_all(&beats_dir).unwrap();

        std::fs::write(
            scripts_dir.join("script.md"),
            "---\nsection_status: accepted\nsection_weight: critical\n---\n\n# Script\n",
        )
        .unwrap();
        std::fs::write(
            beats_dir.join("beat-sheet.md"),
            "---\nsection_status: accepted\nsection_weight: critical\n---\n\n# Beat Sheet\n",
        )
        .unwrap();

        assert!(
            !is_script_complete(&pool, "wrk_scr_comp_004", dir.path())
                .await
                .unwrap(),
            "intake is pending → script NOT complete"
        );
    }

    // V1.67 P2 (R-V160P1-QC2-W001): regression test for path validation.
    #[tokio::test]
    async fn test_is_script_complete_rejects_path_traversal_in_work_ref() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_scr_comp_005").await;

        sqlx::query(
            "UPDATE works SET work_profile = 'script', work_ref = ?, \
             intake_status = 'complete' WHERE work_id = ?",
        )
        .bind("../my-script-escape")
        .bind("wrk_scr_comp_005")
        .execute(&pool)
        .await
        .unwrap();

        // Even if a file exists outside the intended boundary, the traversal
        // attempt must be rejected and return false.
        let escape_dir = dir
            .path()
            .join("Works")
            .join("my-script-escape")
            .join("Scripts");
        std::fs::create_dir_all(&escape_dir).unwrap();
        std::fs::write(
            escape_dir.join("script.md"),
            "---\nsection_status: accepted\n---\n# Script\n",
        )
        .unwrap();

        assert!(
            !is_script_complete(&pool, "wrk_scr_comp_005", dir.path())
                .await
                .unwrap(),
            "path traversal in work_ref must be rejected"
        );
    }

    // V1.60 P1: script profile gate in is_work_completed
    #[tokio::test]
    async fn test_is_work_completed_script_returns_false() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_script_001").await;

        // Set work_profile to script and works.status to 'completed'
        // SAFETY: UPDATE against works — runtime query for profile gate test.
        sqlx::query(
            "UPDATE works SET work_profile = 'script', status = 'completed', \
             intake_status = 'complete', total_planned_chapters = 1, current_chapter = 1 \
             WHERE work_id = ?",
        )
        .bind("wrk_script_001")
        .execute(&pool)
        .await
        .unwrap();

        // Even with status='completed', script Works should return false —
        // the script profile gate prevents the novel completion logic from
        // applying to script Works.
        assert!(
            !is_work_completed(&pool, "wrk_script_001").await.unwrap(),
            "script profile: is_work_completed must return false \
             (novel completion bypassed; script section completion via is_script_complete)"
        );
    }

    // V1.60 P1: is_script_profile helper test
    #[test]
    fn test_is_script_profile() {
        assert!(crate::is_script_profile(Some("script")));
        assert!(!crate::is_script_profile(Some("novel")));
        assert!(!crate::is_script_profile(Some("game_bible")));
        assert!(!crate::is_script_profile(Some("essay")));
        assert!(!crate::is_script_profile(None));
    }

    // R-V143P0-fix: negative/zero volume frontmatter must default to 1.
    #[tokio::test]
    async fn test_reconcile_volume_rejects_negative() {
        let (dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_neg_vol").await;

        let stories_dir = dir.path().join("Works").join("my-novel").join("Stories");
        std::fs::create_dir_all(&stories_dir).unwrap();

        // Chapter with volume: -1 in frontmatter.
        std::fs::write(
            stories_dir.join("ch01-negative.md"),
            "---\ntitle: Bad Vol\nchapter: 1\nvolume: -1\nstatus: draft\n---\nContent",
        )
        .unwrap();

        let report = reconcile_for_test(
            &pool,
            "wrk_neg_vol",
            "my-novel",
            dir.path(),
            "2026-06-12T10:00:00Z",
        )
        .await
        .unwrap();

        // Row should be created with volume=1 (defaulted), not -1.
        assert_eq!(report.created, 1);
        let chapters = list_chapters(&pool, "wrk_neg_vol").await.unwrap();
        assert_eq!(chapters.len(), 1);
        assert_eq!(
            chapters[0].volume,
            Some(1),
            "negative volume must default to 1"
        );
    }

    // V1.44 P2 (F-002): Multi-volume completion regression tests

    /// AC1: 2-volume Work (2×3 = 6 chapters) completes only when ALL volume
    /// rows are finalized. Previously, the flat `current_chapter >= total`
    /// check would fail because `current_chapter` resets per volume.
    #[tokio::test]
    async fn test_is_work_completed_multi_volume_all_finalized() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_mv_comp_001").await;

        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = 6, intake_status = 'complete' \
             WHERE work_id = ?",
        )
        .bind("wrk_mv_comp_001")
        .execute(&pool)
        .await
        .unwrap();

        seed_chapters_multi_volume(
            &pool,
            "wrk_mv_comp_001",
            "my-novel",
            2,
            3,
            "2026-06-13T10:00:00Z",
        )
        .await
        .unwrap();

        for vol in 1..=2 {
            for ch in 1..=3 {
                update_status(
                    &pool,
                    "wrk_mv_comp_001",
                    ch,
                    vol,
                    "finalized",
                    Some(4000),
                    "2026-06-13T12:00:00Z",
                )
                .await
                .unwrap();
            }
        }

        assert!(
            is_work_completed(&pool, "wrk_mv_comp_001").await.unwrap(),
            "2-volume Work with all 6 chapters finalized should be completed (F-002)"
        );
    }

    /// AC1 negative: 2-volume Work where vol 1 is finalized but vol 2 has a
    /// draft chapter — must NOT be completed.
    #[tokio::test]
    async fn test_is_work_completed_multi_volume_partial_vol2() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_mv_comp_002").await;

        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = 6, intake_status = 'complete' \
             WHERE work_id = ?",
        )
        .bind("wrk_mv_comp_002")
        .execute(&pool)
        .await
        .unwrap();

        seed_chapters_multi_volume(
            &pool,
            "wrk_mv_comp_002",
            "my-novel",
            2,
            3,
            "2026-06-13T10:00:00Z",
        )
        .await
        .unwrap();

        for ch in 1..=3 {
            update_status(
                &pool,
                "wrk_mv_comp_002",
                ch,
                1,
                "finalized",
                Some(4000),
                "2026-06-13T12:00:00Z",
            )
            .await
            .unwrap();
        }

        // Vol 2: finalize ch1+ch2 but leave ch3 as draft
        for ch in 1..=2 {
            update_status(
                &pool,
                "wrk_mv_comp_002",
                ch,
                2,
                "finalized",
                Some(4000),
                "2026-06-13T12:00:00Z",
            )
            .await
            .unwrap();
        }
        update_status(
            &pool,
            "wrk_mv_comp_002",
            3,
            2,
            "draft",
            None,
            "2026-06-13T11:00:00Z",
        )
        .await
        .unwrap();

        assert!(
            !is_work_completed(&pool, "wrk_mv_comp_002").await.unwrap(),
            "2-volume Work with vol2 ch3 still draft → should NOT be completed"
        );
    }

    /// F-002 edge: row count mismatch (only vol 1 seeded, total says 6).
    #[tokio::test]
    async fn test_is_work_completed_multi_volume_missing_vol2_rows() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_mv_comp_003").await;

        // SAFETY: UPDATE against works — runtime query.
        sqlx::query(
            "UPDATE works SET total_planned_chapters = 6, intake_status = 'complete' \
             WHERE work_id = ?",
        )
        .bind("wrk_mv_comp_003")
        .execute(&pool)
        .await
        .unwrap();

        // Only seed vol 1 (3 rows, total says 6)
        seed_chapters_multi_volume(
            &pool,
            "wrk_mv_comp_003",
            "my-novel",
            1,
            3,
            "2026-06-13T10:00:00Z",
        )
        .await
        .unwrap();

        for ch in 1..=3 {
            update_status(
                &pool,
                "wrk_mv_comp_003",
                ch,
                1,
                "finalized",
                Some(4000),
                "2026-06-13T12:00:00Z",
            )
            .await
            .unwrap();
        }

        assert!(
            !is_work_completed(&pool, "wrk_mv_comp_003").await.unwrap(),
            "total=6 but only 3 rows seeded → should NOT be completed (row count mismatch)"
        );
    }

    // §4.5.7 acceptance tests #1–#3 (V1.47 P2)
    // novel-workflow-profile §4.5.7: canonical acceptance tests for the
    // multi-chapter roadmap. Tests #4 (reconcile) and #5 (resume) are
    // deferred to V1.48.

    /// §4.5.7 #1 — Chapter selection: a 3-chapter Work with rows at varied
    /// statuses; assert `next_chapter(work_id)` returns the lowest eligible row
    /// per §4.5.2.
    ///
    /// Exercises the full §4.5.2 selection algorithm in one flow:
    /// `not_started` → outlined → draft → finalized exclusion. Verifies that the
    /// lowest-numbered active chapter wins at each step.
    #[tokio::test]
    async fn spec_4_5_7_chapter_selection_returns_lowest_eligible() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_457_001").await;
        setup_work_for_selection(&pool, "wrk_457_001", 3).await;
        seed_chapters(&pool, "wrk_457_001", "my-novel", 3, "2026-06-15T10:00:00Z")
            .await
            .unwrap();

        // Step 1: all not_started → ch1 (lowest)
        let next = next_chapter(&pool, "wrk_457_001").await.unwrap();
        assert_eq!(
            next,
            Some(1),
            "all not_started → ch1 (lowest not_started per §4.5.2)"
        );

        // Step 2: ch1=outlined, ch2=draft → ch1 (outlined is active, lowest)
        update_status(
            &pool,
            "wrk_457_001",
            1,
            1,
            "outlined",
            None,
            "2026-06-15T11:00:00Z",
        )
        .await
        .unwrap();
        update_status(
            &pool,
            "wrk_457_001",
            2,
            1,
            "draft",
            None,
            "2026-06-15T11:00:00Z",
        )
        .await
        .unwrap();
        let next = next_chapter(&pool, "wrk_457_001").await.unwrap();
        assert_eq!(
            next,
            Some(1),
            "ch1=outlined beats ch2=draft (lowest active chapter per §4.5.2)"
        );

        // Step 3: ch1 finalized → ch2 (draft, now lowest active)
        update_status(
            &pool,
            "wrk_457_001",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-15T12:00:00Z",
        )
        .await
        .unwrap();
        let next = next_chapter(&pool, "wrk_457_001").await.unwrap();
        assert_eq!(
            next,
            Some(2),
            "after ch1 finalized → ch2 (draft, lowest active)"
        );

        // Step 4: ch2 finalized → ch3 (not_started, only remaining)
        update_status(
            &pool,
            "wrk_457_001",
            2,
            1,
            "finalized",
            Some(4000),
            "2026-06-15T13:00:00Z",
        )
        .await
        .unwrap();
        let next = next_chapter(&pool, "wrk_457_001").await.unwrap();
        assert_eq!(
            next,
            Some(3),
            "after ch1+ch2 finalized → ch3 (not_started, only remaining)"
        );

        // Step 5: ch3 finalized → None (novel-completion per §4.5.2)
        update_status(
            &pool,
            "wrk_457_001",
            3,
            1,
            "finalized",
            Some(4000),
            "2026-06-15T14:00:00Z",
        )
        .await
        .unwrap();
        let next = next_chapter(&pool, "wrk_457_001").await.unwrap();
        assert_eq!(
            next, None,
            "all chapters finalized → None (novel-completion per §4.5.2)"
        );
    }

    /// §4.5.7 #3 — Novel completion: completion fires only when every row is
    /// `finalized`, `current_chapter >= total_planned_chapters`, and
    /// `intake_status == complete` (§6.1).
    ///
    /// Asserts ALL three conditions in a single flow: positive case fires
    /// completion, then each condition individually violated returns false.
    #[tokio::test]
    async fn spec_4_5_7_completion_requires_all_section_6_1_conditions() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_457_002").await;
        setup_work_for_selection(&pool, "wrk_457_002", 2).await;
        // setup_work_for_selection sets intake_status='complete',
        // total_planned_chapters=2, current_chapter=0.
        seed_chapters(&pool, "wrk_457_002", "my-novel", 2, "2026-06-15T10:00:00Z")
            .await
            .unwrap();

        // --- Condition: all rows finalized (initially false — ch1+ch2 not_started)
        assert!(
            !is_work_completed(&pool, "wrk_457_002").await.unwrap(),
            "§6.1: not all finalized → NOT complete"
        );

        update_status(
            &pool,
            "wrk_457_002",
            1,
            1,
            "finalized",
            Some(4000),
            "2026-06-15T11:00:00Z",
        )
        .await
        .unwrap();
        assert!(
            !is_work_completed(&pool, "wrk_457_002").await.unwrap(),
            "§6.1: ch2 still not_started → NOT complete"
        );

        update_status(
            &pool,
            "wrk_457_002",
            2,
            1,
            "finalized",
            Some(4000),
            "2026-06-15T12:00:00Z",
        )
        .await
        .unwrap();

        // --- Condition: current_chapter >= total_planned_chapters
        // current_chapter is still 0 (the test helper doesn't advance it).
        // §6.1 requires current_chapter >= total. The DB-layer check uses row
        // count + finalized count (V1.44 P2 volume-aware), so current_chapter
        // is not directly checked here — but the §4.5.2 invariant requires it
        // to be set on finalize. Set it to match:
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query("UPDATE works SET current_chapter = 2 WHERE work_id = ?")
            .bind("wrk_457_002")
            .execute(&pool)
            .await
            .unwrap();

        // --- All §6.1 conditions met → complete
        assert!(
            is_work_completed(&pool, "wrk_457_002").await.unwrap(),
            "§6.1: all finalized + current_chapter=2 + intake=complete → complete"
        );

        // --- Violate condition: intake_status != 'complete'
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query("UPDATE works SET intake_status = 'pending' WHERE work_id = ?")
            .bind("wrk_457_002")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            !is_work_completed(&pool, "wrk_457_002").await.unwrap(),
            "§6.1: intake_status='pending' → NOT complete even if all finalized"
        );

        // Restore intake
        // SAFETY: UPDATE against works — runtime query.
        sqlx::query("UPDATE works SET intake_status = 'complete' WHERE work_id = ?")
            .bind("wrk_457_002")
            .execute(&pool)
            .await
            .unwrap();

        // --- Violate condition: one row unfinalized
        update_status(
            &pool,
            "wrk_457_002",
            1,
            1,
            "draft",
            None,
            "2026-06-15T13:00:00Z",
        )
        .await
        .unwrap();
        assert!(
            !is_work_completed(&pool, "wrk_457_002").await.unwrap(),
            "§6.1: ch1 reverted to draft → NOT complete despite current_chapter=2"
        );
    }
}
