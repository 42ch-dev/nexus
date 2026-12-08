//! `novel.project_scaffold` capability.
//!
//! Creates the `Works/<work_ref>/` directory tree, renders templates from
//! the `novel-project-init` embedded preset, seeds `work_chapters` rows,
//! and updates the `works` table — all atomically per V1.36 §5.4.

use super::novel_scaffold_sanitize::{validate_total_chapters, validate_work_ref};
use super::work_commit::{
    claim_work_ref_with_recording, commit_work_bytes_batch, require_executor, resolve_works_dirs,
};
use crate::path_is_occupied;
use crate::{Capability, CapabilityError, WorkArtifactBatchProgress, WorkspaceExecutor};
use async_trait::async_trait;
use nexus_local_db::{work_chapters, works};
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::info;

fn slug_from_title(title: &str) -> String {
    title
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_whitespace() || c == '_' {
                '-'
            } else {
                c
            }
        })
        .filter(|c| c.is_alphanumeric() || *c == '-')
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

/// Capability input: all fields gathered by the init preset's grill-me.
#[derive(Debug, Deserialize)]
struct ScaffoldInput {
    /// Creator ID owning the Work.
    creator_id: String,
    /// Work ID (wrk_...).
    work_id: String,
    /// Human-readable short reference used in paths (e.g. "my-novel").
    work_ref: String,
    /// Work title.
    title: String,
    /// V1.40 mandatory: either `world_id` or `create_world=true` must be set.
    /// `world_id` binds to an existing World.
    world_id: Option<String>,
    /// When `true`, create a new World and bind its `world_id` to the Work.
    /// Mutually exclusive with `world_id` being set.
    /// One of `world_id` or `create_world` is required for V1.40 new Works.
    create_world: Option<bool>,
    /// Title for the new World (used only when `create_world == true`).
    world_title: Option<String>,
    /// Slug for the new World (used only when `create_world == true`;
    /// defaults to title-derived slug).
    world_slug: Option<String>,
    /// Total number of chapters planned.
    total_planned_chapters: i32,
    /// V1.42 multi-volume: number of volumes (default 1).
    /// When > 1, chapters are distributed evenly across volumes.
    #[serde(default = "default_total_volumes")]
    total_volumes: i32,
    /// F4 (W-2-qc2): explicit list of `works` columns the user supplied
    /// in this `grill-me` session. When `None`, all fields are updated
    /// (initial bootstrap). When `Some`, only the listed columns are
    /// updated on re-init — matches spec §5.4.4 "PATCH only updates
    /// fields the user explicitly changed in this grill-me session."
    ///
    /// Accepted values: any subset of
    /// `["work_profile", "work_ref", "title", "world_id", "total_planned_chapters"]`.
    /// Unknown values are ignored (forward-compat).
    #[serde(default)]
    fields_changed: Option<Vec<String>>,
}

/// Default volume count (1 for single-volume Works).
const fn default_total_volumes() -> i32 {
    1
}

/// Capability output.
#[derive(Debug, Serialize)]
struct ScaffoldOutput {
    /// Absolute path to the created `Works/<work_ref>/` directory.
    scaffold_root: String,
    /// Number of chapter rows seeded.
    chapters_seeded: usize,
    /// Files created (relative paths from `scaffold_root`).
    files_created: Vec<String>,
    /// Directories created (relative paths from `scaffold_root`).
    dirs_created: Vec<String>,
}

///
/// F3 (W-1): replaces the previous naive `String::replace` renderer with
/// `handlebars-rust` to (a) support the broader `{{var}}` / `{{nested.path}}`
/// surface our templates already use syntactically, (b) gain strict-mode
/// errors when a placeholder is misspelled or unbound (silent literal
/// `{{...}}` would leak into the generated Markdown), and (c) align with
/// the renderer used by `tasks::render_strict_template` for capability
/// arg rendering.
///
/// `no_escape` preserves plain-text fidelity (no HTML entity encoding of
/// `&`, `<`, `>`) — these files are Markdown, not HTML.
static SCAFFOLD_HANDLEBARS: std::sync::OnceLock<handlebars::Handlebars<'static>> =
    std::sync::OnceLock::new();

fn scaffold_handlebars() -> &'static handlebars::Handlebars<'static> {
    SCAFFOLD_HANDLEBARS.get_or_init(|| {
        let mut reg = handlebars::Handlebars::new();
        reg.register_escape_fn(handlebars::no_escape);
        reg.set_strict_mode(true);
        reg
    })
}

/// Render a novel-scaffold template using handlebars-rust in strict mode.
///
/// `vars` is a flat list of `(key, value)` pairs converted into a JSON
/// object for rendering. Strict mode causes any unbound `{{key}}` in the
/// template to fail rather than silently render empty, which surfaces
/// template-vs-callsite drift at scaffold time instead of at the writer's
/// desk.
///
/// # Errors
///
/// Returns `CapabilityError::Internal` if the template syntax is invalid
/// or references an unbound variable. Templates ship with the binary, so
/// a render failure here is a build-time author error, not a user error.
fn render_template(template: &str, vars: &[(&str, &str)]) -> Result<String, CapabilityError> {
    let mut payload = serde_json::Map::with_capacity(vars.len());
    for (k, v) in vars {
        payload.insert(
            (*k).to_string(),
            serde_json::Value::String((*v).to_string()),
        );
    }
    scaffold_handlebars()
        .render_template(template, &serde_json::Value::Object(payload))
        .map_err(|e| CapabilityError::Internal(format!("template render: {e}")))
}

/// Read a template from the embedded preset directory.
///
/// Uses the embedded-presets `include_dir!` tree compiled into the binary.
fn load_template(name: &str) -> Option<String> {
    nexus_preset::read_embedded_template("novel-project-init", &format!("templates/{name}"))
}

///
/// This capability is stateless; it receives all context via input and operates
/// on the filesystem + DB pool provided by the daemon runtime.
///
/// # Concurrency note (V1.36, pre-1.0 single-user)
///
/// This capability runs in the single-user daemon process. We assume:
/// 1. Only one `novel.project_scaffold` invocation per `(creator_id, work_id)`
///    is in flight at any time. Two concurrent invocations against the same
///    Work would race on the FS scaffold (idempotent at the file level but
///    the [`ScaffoldTransaction`] rollback semantics assume sole ownership of
///    the in-flight paths) and on `work_chapters` seeding (UPSERT-safe but
///    interleaving would log false-positive duplicates).
/// 2. No external process is mutating `Works/<work_ref>/` while this runs.
/// 3. The `narrative_worlds` row referenced by `world_id` (if any) is not
///    deleted between the F5 existence check and the F4 PATCH. With a single
///    writer, this TOCTOU window is non-exploitable.
///
/// When we move to multi-user / multi-process (post-V1.5), this capability
/// must be guarded by a per-Work advisory lock (e.g. `SQLite`
/// `INSERT INTO scaffold_locks` with an idempotency token, or a daemon-level
/// `Mutex<HashMap<WorkId, Arc<Mutex<()>>>>`). The atomicity work is tracked
/// alongside R-V133P1-09.
pub struct NovelProjectScaffold {
    pool: Option<sqlx::SqlitePool>,
    works_root: PathBuf,
    executor: Option<Arc<dyn WorkspaceExecutor>>,
}

impl NovelProjectScaffold {
    /// Create a standalone (no-pool) instance for testing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pool: None,
            works_root: PathBuf::from("Works"),
            executor: None,
        }
    }

    /// Create an instance with a DB pool (default Works root).
    #[must_use]
    pub fn with_pool(pool: sqlx::SqlitePool) -> Self {
        Self {
            pool: Some(pool),
            works_root: PathBuf::from("Works"),
            executor: None,
        }
    }

    /// Create an instance with a DB pool and a custom works root directory.
    ///
    /// Used by hermetic integration tests that need to place the scaffold
    /// under a `tempfile::TempDir` rather than the real workspace.
    #[must_use]
    pub const fn new_with_root(pool: sqlx::SqlitePool, works_root: PathBuf) -> Self {
        Self {
            pool: Some(pool),
            works_root,
            executor: None,
        }
    }

    /// Attach the workspace executor that carries the Work artifact port.
    #[must_use]
    pub fn with_workspace_executor(mut self, executor: Option<Arc<dyn WorkspaceExecutor>>) -> Self {
        self.executor = executor;
        self
    }
}

impl Default for NovelProjectScaffold {
    fn default() -> Self {
        Self::new()
    }
}

/// Every directory the novel scaffold creates below its Work root, deepest
/// paths included, so the boundary preflight can cover all of them.
fn fixed_dirs(root: &Path) -> Vec<PathBuf> {
    let logs = root.join("Logs");
    let mut dirs = vec![
        root.to_path_buf(),
        root.join("Outlines"),
        root.join("Outlines").join("chapters"),
        root.join("Stories"),
        logs.clone(),
    ];
    for subdir in &["brainstorm", "write", "review", "publish"] {
        dirs.push(logs.join(subdir));
    }
    dirs
}

#[async_trait]
impl Capability for NovelProjectScaffold {
    fn name(&self) -> &'static str {
        "novel.project_scaffold"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::NOVEL_PROJECT_SCAFFOLD_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"scaffold_root":{"type":"string"},"chapters_seeded":{"type":"integer"},"files_created":{"type":"array","items":{"type":"string"}},"dirs_created":{"type":"array","items":{"type":"string"}}},"required":["scaffold_root","chapters_seeded","files_created","dirs_created"],"additionalProperties":false}"#
    }

    // SAFETY: The run method handles 9 file/dir operations + DB seed + DB patch.
    // Line count is inherent to the multi-step scaffold protocol.
    #[allow(clippy::too_many_lines)]
    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let inp: ScaffoldInput = serde_json::from_value(input).map_err(|e| {
            CapabilityError::InputInvalid(format!("novel.project_scaffold input: {e}"))
        })?;

        info!(
            work_id = %inp.work_id,
            work_ref = %inp.work_ref,
            total_planned_chapters = inp.total_planned_chapters,
            world_id = ?inp.world_id,
            partial = %inp.fields_changed.is_some(),
            "novel.project_scaffold: start"
        );
        if self.pool.is_none() {
            tracing::warn!(
                work_id = %inp.work_id,
                "novel.project_scaffold: no DB pool bound — running FS-only (test/dry-run mode)"
            );
        }

        // Reject path-traversal, separators, uppercase, oversize, control
        // characters; bound chapter count to 1..=100 (matches prompt range).
        let work_ref = validate_work_ref(&inp.work_ref)?;
        let total_chapters_bounded = validate_total_chapters(inp.total_planned_chapters)?;
        if inp.total_volumes < 1 {
            return Err(CapabilityError::InputInvalid(
                "total_volumes must be >= 1".to_string(),
            ));
        }
        if inp.total_volumes > inp.total_planned_chapters {
            return Err(CapabilityError::InputInvalid(format!(
                "total_volumes ({}) cannot exceed total_planned_chapters ({})",
                inp.total_volumes, inp.total_planned_chapters
            )));
        }
        let mut inp = ScaffoldInput {
            creator_id: inp.creator_id,
            work_id: inp.work_id,
            work_ref,
            title: inp.title,
            world_id: inp.world_id,
            create_world: inp.create_world,
            world_title: inp.world_title,
            world_slug: inp.world_slug,
            total_planned_chapters: inp.total_planned_chapters,
            total_volumes: inp.total_volumes,
            fields_changed: inp.fields_changed,
        };
        let _ = total_chapters_bounded; // kept for documentation; bounded i32 reused below

        // Every new Work MUST have either an existing `world_id` or
        // `create_world == true`. Worldless Works cannot be created in V1.40.
        if !inp.create_world.unwrap_or(false) && inp.world_id.is_none() {
            return Err(CapabilityError::InputInvalid(
                "V1.40 requires world_id at Work creation. \
             Either provide world_id from 'nexus42 creator world list' \
             or set create_world=true with world_title \
             (equivalent to 'nexus42 creator world create --title \"...\")"
                    .to_string(),
            ));
        }

        // When `create_world == true`, invoke `nexus_local_db::create_world_tx`
        // inside the same DB transaction as seed_chapters + patch_work to
        // guarantee atomicity (spec §3.5.1.1: "no partial scaffold").
        //
        // Phase 1: validate inputs and decide whether to create a world.
        // Phase 2 (below, inside the DB transaction): execute the world creation
        // and FK check atomically with chapter seeding and work patching.
        let should_create_world = inp.create_world.unwrap_or(false);
        if should_create_world {
            if inp.world_id.is_some() {
                return Err(CapabilityError::InputInvalid(
                    "cannot set both world_id and create_world".to_string(),
                ));
            }
            if self.pool.is_none() {
                return Err(CapabilityError::Internal(
                    "cannot create_world without DB pool (test/dry-run mode)".to_string(),
                ));
            }
        }

        let world_title_for_create = inp.world_title.as_deref().map(|t| {
            let slug = inp
                .world_slug
                .as_deref()
                .map_or_else(|| slug_from_title(t), std::string::ToString::to_string);
            (t.to_string(), slug)
        });
        if should_create_world && world_title_for_create.is_none() {
            return Err(CapabilityError::InputInvalid(
                "world_title is required when create_world is true".to_string(),
            ));
        }

        let pre_existing_world_id = if should_create_world {
            None
        } else {
            inp.world_id.clone()
        };

        if let (Some(world_id), Some(pool)) = (pre_existing_world_id.as_deref(), self.pool.as_ref())
        {
            // SAFETY: simple SELECT against known narrative_worlds schema.
            // Also verifies owner_creator_id matches the scaffold's creator
            // to prevent cross-creator world binding (QC2 W-02).
            let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM narrative_worlds WHERE world_id = ? AND owner_creator_id = ?)",
        )
        .bind(world_id)
        .bind(&inp.creator_id)
        .fetch_one(pool)
        .await
        .map_err(|e| CapabilityError::Internal(format!("world_id existence check: {e}")))?;
            if exists == 0 {
                return Err(CapabilityError::InputInvalid(format!(
                "world_id {world_id:?} not found in narrative_worlds or not owned by creator {:?}.\n  \
                 ↳ Create a new World:  nexus42 creator world create --title \"...\"\n  \
                 ↳ List your Worlds:    nexus42 creator world list",
                inp.creator_id
            )));
            }
        }

        let executor = require_executor(self.executor.as_ref())?;
        let recording = executor.records_work_artifacts();
        let (workspace_root, works_dir) = resolve_works_dirs(executor, &self.works_root)?;

        let requested_ref = inp
            .fields_changed
            .as_ref()
            .is_none_or(|fields| fields.iter().any(|field| field == "work_ref"))
            .then_some(inp.work_ref.as_str());
        let mut claim = claim_work_ref_with_recording(
            self.pool.as_ref(),
            &inp.creator_id,
            &inp.work_id,
            requested_ref,
            recording,
        )
        .await?;
        inp.work_ref = claim.effective().to_string();
        let root = works_dir.join(&inp.work_ref);

        let result = async {

        let mut txn = ScaffoldTransaction::new(recording);

        // Every path this run will create must resolve inside the Work: a
        // symlinked Work root or fixed child is refused here, before the first
        // `create_dir`, through the run's awaited rollback path.
        for dir in fixed_dirs(&root) {
            executor.validate_work_boundary(&root, &dir).await?;
        }

        txn.create_dir(&root)?;

        if let Some(tmpl) = load_template("README.md") {
            // For the create_world path, the world_id is generated inside the
            // DB transaction below; the README renders a placeholder instead.
            let world_section = if should_create_world {
                "**Binding:** world_id will be assigned during scaffold\n".to_string()
            } else {
                pre_existing_world_id
                .as_ref()
                .map(|id| format!("**Binding:** `world_id: {id}`\n\nWorld details live in the World KB; see World Browser for the full setting."))
                .expect("world_id must be resolved at this point — mandatory binding check at line ~284 guarantees Some")
            };
            let description = format!("Long-term goal and initial creative direction for **{}** (work_ref: `{}`). Fill in as grill-me captures intent.", inp.title, inp.work_ref);
            let total = inp.total_planned_chapters.to_string();
            let rendered = render_template(
                &tmpl,
                &[
                    ("work_ref", &inp.work_ref),
                    ("title", &inp.title),
                    ("world_section", &world_section),
                    ("description", &description),
                    ("total_planned_chapters", &total),
                ],
            )?;
            txn.stage_file(&workspace_root, &inp.work_ref, Path::new("README.md"), &rendered);
        }

        let outlines = root.join("Outlines");
        txn.create_dir(&outlines)?;

        let outlines_chapters = outlines.join("chapters");
        txn.create_dir(&outlines_chapters)?;

        if inp.total_volumes > 1 {
            let chapters_per_volume = inp.total_planned_chapters / inp.total_volumes;
            let mut volume_entries: Vec<String> = Vec::new();
            let mut ch_start = 1;
            for vol in 1..=inp.total_volumes {
                let extra = i32::from(vol <= (inp.total_planned_chapters % inp.total_volumes));
                let ch_end = ch_start + chapters_per_volume + extra - 1;
                volume_entries.push(format!(
                "  - volume: {vol}\n    title: \"Volume {vol}\"\n    chapter_range: [{ch_start}, {ch_end}]"
            ));
                ch_start = ch_end + 1;
            }
            let volumes_yaml = volume_entries.join("\n");
            let content = format!(
                "---\nwork_id: {work_id}\nvolumes:\n{volumes_yaml}---\n\n\
             *Generated by novel-project-init preset (V1.42 multi-volume)*\n",
                work_id = inp.work_id,
            );
            txn.stage_file(
                &workspace_root,
                &inp.work_ref,
                Path::new("Outlines/volume-outline.md"),
                &content,
            );
        } else if let Some(tmpl) = load_template("volume-outline.md") {
            let total = inp.total_planned_chapters.to_string();
            let rendered = render_template(
                &tmpl,
                &[
                    ("work_ref", &inp.work_ref),
                    ("title", &inp.title),
                    ("total_planned_chapters", &total),
                ],
            )?;
            txn.stage_file(
                &workspace_root,
                &inp.work_ref,
                Path::new("Outlines/volume-outline.md"),
                &rendered,
            );
        }

        if let Some(tmpl) = load_template("foreshadowing.md") {
            let rendered = render_template(&tmpl, &[("work_ref", &inp.work_ref)])?;
            txn.stage_file(
                &workspace_root,
                &inp.work_ref,
                Path::new("Outlines/foreshadowing.md"),
                &rendered,
            );
        }

        if let Some(tmpl) = load_template("event-index.md") {
            let rendered = render_template(&tmpl, &[("work_ref", &inp.work_ref)])?;
            txn.stage_file(
                &workspace_root,
                &inp.work_ref,
                Path::new("Outlines/event-index.md"),
                &rendered,
            );
        }

        let stories = root.join("Stories");
        txn.create_dir(&stories)?;

        let logs = root.join("Logs");
        txn.create_dir(&logs)?;

        for subdir in &["brainstorm", "write", "review", "publish"] {
            let sd = logs.join(subdir);
            txn.create_dir(&sd)?;
        }

        // ── T2j: Layer 2 AGENTS.md (V1.48 P2, overlay §3.1 #4) ─────────
        // V1.47 normative (novel-writing/workflow-profile.md §5.5.4) declares
        // `Works/<work_ref>/AGENTS.md` as Layer 2. V1.48 P2 migrates the
        // scaffold away from the legacy `Rules/novel-rules.md`. The
        // `Rules/` directory is no longer created for new Works; existing
        // Works keep their legacy file and the read path falls back to it
        // (see stage_gates::read_rules_layers).
        //
        // The scaffold content comes from the shared
        // `rules_layers::render_default_agents_md` so that `novel-project-init`
        // and the `rules reset` CLI (T4) stay in sync.
        let agents_md_rendered = crate::rules_layers::render_default_agents_md(&inp.work_ref);
        txn.stage_file(&workspace_root, &inp.work_ref, Path::new("AGENTS.md"), &agents_md_rendered);

        // One flush for the whole scaffold: the port resolves the Work and
        // takes its runtime lock once, before the works row is patched.
        txn.flush(executor, &workspace_root, &inp.work_ref).await?;

        // A dry run registers no World and patches no works row, so it seeds
        // no chapter rows either: report zero rather than claim work it never
        // did.
        let chapters_seeded = if recording {
            0
        } else if let Some(pool) = &self.pool {
            let now = chrono::Utc::now().to_rfc3339();
            let mut tx = pool
                .begin()
                .await
                .map_err(|e| CapabilityError::Internal(format!("begin transaction: {e}")))?;

            let resolved_world_id: String = if should_create_world {
                let (title, slug) = world_title_for_create
                    .as_ref()
                    .expect("validated above: should_create_world → world_title is Some");
                let result = nexus_local_db::create_world_tx(
                    &mut tx,
                    &inp.creator_id,
                    title,
                    slug,
                    "private",
                    "manual",
                )
                .await
                .map_err(|e| {
                    CapabilityError::Internal(format!("create_world_tx in scaffold: {e}"))
                })?;
                info!(
                    world_id = %result.world_id,
                    "novel.project_scaffold: created World atomically (inside tx)"
                );
                result.world_id
            } else {
                pre_existing_world_id
                    .clone()
                    .expect("one of should_create_world or pre_existing_world_id must be set")
            };

            if inp.total_volumes > 1 {
                let chapters_per_volume = inp.total_planned_chapters / inp.total_volumes;
                work_chapters::seed_chapters_multi_volume_tx(
                    &mut tx,
                    &inp.work_id,
                    &inp.work_ref,
                    inp.total_volumes,
                    chapters_per_volume,
                    &now,
                )
                .await
                .map_err(|e| {
                    CapabilityError::Internal(format!("seed_chapters_multi_volume_tx: {e}"))
                })?;
            } else {
                work_chapters::seed_chapters_tx(
                    &mut tx,
                    &inp.work_id,
                    &inp.work_ref,
                    inp.total_planned_chapters,
                    &now,
                )
                .await
                .map_err(|e| CapabilityError::Internal(format!("seed_chapters_tx: {e}")))?;
            }

            let changed: Option<std::collections::HashSet<&str>> =
                inp.fields_changed.as_ref().map(|v| {
                    v.iter()
                        .map(String::as_str)
                        .collect::<std::collections::HashSet<_>>()
                });
            let want = |field: &str| changed.as_ref().is_none_or(|set| set.contains(field));

            let patch = works::WorkPatch {
                work_profile: if changed.is_none() {
                    Some(Some("novel".to_string()))
                } else {
                    None
                },
                work_ref: if want("work_ref") {
                    Some(Some(inp.work_ref.clone()))
                } else {
                    None
                },
                total_planned_chapters: if want("total_planned_chapters") {
                    Some(Some(inp.total_planned_chapters))
                } else {
                    None
                },
                current_chapter: if changed.is_none() { Some(0) } else { None },
                world_id: if want("world_id") {
                    Some(Some(resolved_world_id.clone()))
                } else {
                    None
                },
                title: if want("title") && changed.is_some() {
                    Some(inp.title.clone())
                } else {
                    None
                },
                long_term_goal: None,
                creative_brief: None,
                intake_status: None,
                status: None,
                story_ref: None,
                primary_preset_id: None,
                schedule_ids: None,
                current_stage: None,
                stage_status: None,
                auto_chain_enabled: None,
                driver_schedule_id: None,
                auto_chain_interrupted: None,
                auto_review_master_on_timeout: None,
                runtime_lock_holder: None,
                runtime_lock_acquired_at: None,
                completion_locked_at: None,
                novel_completion_status: None,
                lineage_from_work_id: None,
            };
            works::patch_work_tx(&mut tx, &inp.creator_id, &inp.work_id, &patch, &now)
                .await
                .map_err(|e| CapabilityError::Internal(format!("patch_work_tx: {e}")))?;

            tx.commit()
                .await
                .map_err(|e| CapabilityError::Internal(format!("commit transaction: {e}")))?;

            usize::try_from(inp.total_planned_chapters).unwrap_or(0)
        } else {
            0
        };
        info!(
            work_id = %inp.work_id,
            chapters_seeded,
            "novel.project_scaffold: chapters seeded + works patched (atomic with world creation)"
        );

        let files_created: Vec<String> = txn
            .files_created
            .iter()
            .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(String::from))
            .collect();
        let dirs_created: Vec<String> = txn
            .dirs_created
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .map_or_default(|rel| rel.to_string_lossy().to_string())
            })
            .collect();
        txn.commit();

        info!(
            work_id = %inp.work_id,
            work_ref = %inp.work_ref,
            files_created = files_created.len(),
            dirs_created = dirs_created.len(),
            chapters_seeded,
            "novel.project_scaffold: commit ok"
        );

        let output = ScaffoldOutput {
            scaffold_root: root.to_string_lossy().to_string(),
            chapters_seeded,
            files_created,
            dirs_created,
        };
        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")))
        }
        .await;

        if result.is_err() {
            if let Err(restore_err) = claim.restore().await {
                tracing::warn!(
                    work_id = %inp.work_id,
                    error = %restore_err,
                    "novel.project_scaffold: restore prior work_ref failed"
                );
            }
        } else {
            claim.disarm();
        }
        result
    }
}

// Cross-call DB atomicity (seed_chapters + patch_work in a single SQL
// transaction) requires transaction-aware variants of those helpers in
// nexus-local-db and is tracked as a follow-up under R-V133P1-09. The
// FS-side rollback addresses the primary "partial state on error" risk
// flagged by QC C-002 / C-2.

struct ScaffoldTransaction {
    /// Staged artifact writes, in commit order. Nothing lands until [`flush`],
    /// which commits them as one Work batch.
    ///
    /// [`flush`]: ScaffoldTransaction::flush
    pending: Vec<(PathBuf, String)>,
    /// New-file paths staged as writes, in `pending` order. Not armed for
    /// removal until the batch reports them landed: a run that fails before (or
    /// during) the flush must delete no file at all.
    planned: Vec<PathBuf>,
    /// Landed progress of the batch this transaction is currently awaiting.
    ///
    /// Present only while `flush` is in flight: a cancelled future returns no
    /// count, so `Drop` arms rollback from what this receipt observed.
    progress: Option<WorkArtifactBatchProgress>,
    files_created: Vec<PathBuf>,
    dirs_created: Vec<PathBuf>,
    /// Whether the executor records its writes instead of landing them. Such a
    /// run never owns a path on disk, so its rollback is inert.
    recording: bool,
    committed: bool,
}

impl ScaffoldTransaction {
    const fn new(recording: bool) -> Self {
        Self {
            pending: Vec::new(),
            planned: Vec::new(),
            progress: None,
            files_created: Vec::new(),
            dirs_created: Vec::new(),
            recording,
            committed: false,
        }
    }

    /// Stage one checked artifact write, leaving the tree untouched.
    ///
    /// An occupied path is skipped, exactly as the per-file writer skipped it,
    /// and a recording run stages the write but owns no file to roll back.
    fn stage_file(
        &mut self,
        workspace_root: &Path,
        work_ref: &str,
        rel_child: &Path,
        content: &str,
    ) {
        let path = workspace_root.join("Works").join(work_ref).join(rel_child);
        if path_is_occupied(&path) {
            info!(path = %path.display(), "ScaffoldTransaction: skip (occupied)");
            return;
        }
        self.pending
            .push((rel_child.to_path_buf(), content.to_string()));
        // A recording run lands nothing, so it owns nothing: reporting this
        // path as created would name a file that does not exist. A real run only
        // arms the path for removal once the batch reports it landed.
        if !self.recording {
            self.planned.push(path);
        }
    }

    /// Commit every staged write as ONE Work batch, so the port resolves the
    /// Work and takes its runtime lock once instead of once per file.
    ///
    /// Only writes the batch reports as landed are armed for removal, so a
    /// refused batch keeps exactly its landed prefix and a run that fails before
    /// the flush removes nothing: an unattempted path must not be deleted, and
    /// an occupied path the port refused must not be written to at all.
    async fn flush(
        &mut self,
        executor: &dyn WorkspaceExecutor,
        workspace_root: &Path,
        work_ref: &str,
    ) -> Result<(), CapabilityError> {
        let staged = std::mem::take(&mut self.pending);
        let progress = WorkArtifactBatchProgress::new();
        // Visible to `Drop` while the batch runs: a cancelled future never sees
        // the returned count, only this receipt.
        self.progress = Some(progress.clone());
        // Novel never replaces an existing file: a target that appeared after
        // staging is refused by the port instead of being overwritten.
        let outcome =
            commit_work_bytes_batch(executor, workspace_root, work_ref, staged, progress, false)
                .await;
        match outcome {
            Ok(_) => {
                self.progress = None;
                let mut planned = std::mem::take(&mut self.planned);
                self.files_created.append(&mut planned);
                Ok(())
            }
            Err(failure) => {
                // Settle any worker the refusal left in flight before arming:
                // it may have published after the batch reported its prefix.
                let settled = self.progress.as_ref().map_or(
                    failure.landed,
                    WorkArtifactBatchProgress::cancel_and_observed,
                );
                self.progress = None;
                let mut planned = std::mem::take(&mut self.planned);
                planned.truncate(settled.max(failure.landed));
                self.files_created.append(&mut planned);
                Err(failure.error)
            }
        }
    }

    /// Create a directory and all parents. No-op if it already exists, and a
    /// no-op under a recording executor once the read-only checks pass: the
    /// bytes those directories would hold never land, so leaving them behind
    /// would change the tree a dry run promises to leave alone.
    ///
    /// The checks run in both modes, so an occupied non-directory path refuses
    /// instead of letting either mode create something over it or report
    /// success.
    ///
    /// A freshly created directory is owned by this transaction and removed on
    /// rollback; a pre-existing one is never removed.
    fn create_dir(&mut self, path: &Path) -> Result<(), CapabilityError> {
        if path.is_dir() {
            return Ok(());
        }
        if path_is_occupied(path) {
            return Err(CapabilityError::Internal(format!(
                "mkdir {}: occupied by a non-directory",
                path.display()
            )));
        }
        if self.recording {
            return Ok(());
        }
        std::fs::create_dir_all(path)
            .map_err(|e| CapabilityError::Internal(format!("mkdir {}: {e}", path.display())))?;
        self.dirs_created.push(path.to_path_buf());
        Ok(())
    }

    /// Mark the scaffold as successfully committed; the Drop impl becomes
    /// a no-op. Call only after all DB writes succeed.
    const fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for ScaffoldTransaction {
    fn drop(&mut self) {
        if self.committed || self.recording {
            return;
        }
        // A run cancelled mid-flush never saw the batch result. Cancel the
        // shared receipt first: it waits for any in-flight publication, so every
        // renamed write is observed and exactly that prefix is armed.
        if let Some(progress) = self.progress.take() {
            let observed = progress.cancel_and_observed();
            let mut planned = std::mem::take(&mut self.planned);
            planned.truncate(observed);
            self.files_created.append(&mut planned);
        }
        for f in &self.files_created {
            if let Err(e) = std::fs::remove_file(f) {
                tracing::warn!(
                    path = %f.display(),
                    error = %e,
                    "ScaffoldTransaction rollback: remove_file failed"
                );
            }
        }
        for d in self.dirs_created.iter().rev() {
            if let Err(e) = std::fs::remove_dir(d) {
                tracing::warn!(
                    path = %d.display(),
                    error = %e,
                    "ScaffoldTransaction rollback: remove_dir failed (likely non-empty due to pre-existing entries — expected)"
                );
            }
        }
        tracing::warn!(
            files = self.files_created.len(),
            dirs = self.dirs_created.len(),
            "novel.project_scaffold: rolled back filesystem state"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::work_commit::test_support::{
        pool_with_work, stored_identity, RecordingExecutor,
    };
    use super::*;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    /// Capability over a temp `Works/` root with a recording executor.
    fn cap_with_root(works_root: PathBuf) -> NovelProjectScaffold {
        let executor: Arc<dyn WorkspaceExecutor> =
            RecordingExecutor::at(works_root.parent().expect("works root has a parent"));
        NovelProjectScaffold {
            pool: None,
            works_root,
            executor: Some(executor),
        }
    }

    /// Every entry below `root` and the bytes it holds (`None` for a directory).
    fn tree_snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut snapshot = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    snapshot.insert(path.clone(), None);
                    pending.push(path);
                } else {
                    snapshot.insert(path.clone(), std::fs::read(&path).ok());
                }
            }
        }
        snapshot
    }

    /// A dry-run executor: reports recording and lands no bytes. `fail_on`
    /// reproduces the port refusing one later artifact.
    struct DryRunExecutor {
        workspace_root: PathBuf,
        fail_on: Option<&'static str>,
    }

    impl DryRunExecutor {
        fn at(workspace_root: PathBuf) -> Self {
            Self {
                workspace_root,
                fail_on: None,
            }
        }

        fn refusing_at(workspace_root: PathBuf, rel_child: &'static str) -> Self {
            Self {
                workspace_root,
                fail_on: Some(rel_child),
            }
        }
    }

    #[async_trait]
    impl WorkspaceExecutor for DryRunExecutor {
        async fn open(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        async fn commit(
            &self,
            _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
        {
            Err(CapabilityError::WorkerUnavailable)
        }

        fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
            Ok(self.workspace_root.clone())
        }

        fn records_work_artifacts(&self) -> bool {
            true
        }

        async fn commit_work_artifact(
            &self,
            input: nexus_contracts::local::orchestration::WorkArtifactCommitInput,
        ) -> Result<nexus_contracts::local::orchestration::WorkArtifactCommitOutput, CapabilityError>
        {
            if self.fail_on == Some(input.rel_child.as_str()) {
                return Err(CapabilityError::Forbidden(format!(
                    "work '{}' has no works row in the active workspace",
                    input.work_ref
                )));
            }
            Ok(nexus_contracts::local::orchestration::WorkArtifactCommitOutput { committed: true })
        }
    }

    /// How many Worlds `creator_id` owns.
    async fn world_count(pool: &sqlx::SqlitePool, creator_id: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM narrative_worlds WHERE owner_creator_id = ?")
            .bind(creator_id)
            .fetch_one(pool)
            .await
            .expect("count worlds")
    }

    #[test]
    fn render_template_replaces_placeholders() {
        let tmpl = "Title: {{title}}, Ref: {{work_ref}}";
        let rendered = render_template(tmpl, &[("title", "My Novel"), ("work_ref", "my-novel")])
            .expect("flat render");
        assert_eq!(rendered, "Title: My Novel, Ref: my-novel");
    }

    #[test]
    fn render_template_no_match_is_noop() {
        let tmpl = "No placeholders here";
        let rendered = render_template(tmpl, &[("title", "My Novel")]).expect("noop render");
        assert_eq!(rendered, "No placeholders here");
    }

    #[test]
    fn render_template_strict_mode_rejects_unbound_var() {
        let tmpl = "Hello {{name}}, Ref: {{work_ref}}";
        let err = render_template(tmpl, &[("work_ref", "abc")]).expect_err("must error");
        let msg = format!("{err}");
        assert!(
            msg.contains("template render"),
            "expected template render error, got: {msg}"
        );
    }

    #[test]
    fn render_template_preserves_special_chars_no_html_escape() {
        let tmpl = "{{body}}";
        let rendered =
            render_template(tmpl, &[("body", "A & B < C > D")]).expect("no-escape render");
        assert_eq!(rendered, "A & B < C > D");
    }

    #[tokio::test]
    async fn scaffold_creates_directory_tree() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = cap_with_root(root.clone());

        let input = serde_json::json!({
            "creator_id": "creator_test",
            "work_id": "wrk_test123",
            "work_ref": "test-novel",
            "title": "Test Novel",
            "world_id": "wld_test_world",
            "total_planned_chapters": 3,
        });

        let out = cap.run(input).await.expect("scaffold should succeed");
        let scaffold = out["scaffold_root"].as_str().expect("scaffold_root");
        let scaffold_path = Path::new(scaffold);

        assert!(scaffold_path.join("Outlines").is_dir());
        assert!(scaffold_path.join("Outlines/chapters").is_dir());
        assert!(scaffold_path.join("Stories").is_dir());
        assert!(scaffold_path.join("Logs").is_dir());
        assert!(scaffold_path.join("Logs/brainstorm").is_dir());
        assert!(scaffold_path.join("Logs/write").is_dir());
        assert!(scaffold_path.join("Logs/review").is_dir());
        assert!(scaffold_path.join("Logs/publish").is_dir());
        assert!(
            scaffold_path.join("AGENTS.md").is_file(),
            "AGENTS.md must be scaffolded at Work root"
        );
        assert!(
            !scaffold_path.join("Rules").exists(),
            "Rules/ dir must not be created for new V1.48 scaffolds"
        );

        assert!(scaffold_path.join("README.md").is_file());
        assert!(scaffold_path.join("Outlines/volume-outline.md").is_file());
        assert!(scaffold_path.join("Outlines/foreshadowing.md").is_file());
        assert!(scaffold_path.join("Outlines/event-index.md").is_file());

        assert_eq!(out["chapters_seeded"], 0);
    }

    #[tokio::test]
    async fn scaffold_idempotent_no_overwrite() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = cap_with_root(root.clone());

        let input = serde_json::json!({
            "creator_id": "creator_test",
            "work_id": "wrk_idem",
            "work_ref": "idem-novel",
            "title": "Idem Novel",
            "world_id": "wld_idem_world",
            "total_planned_chapters": 1,
        });

        let out1 = cap.run(input.clone()).await.expect("first run");
        let scaffold = out1["scaffold_root"].as_str().expect("root");
        let readme = Path::new(scaffold).join("README.md");

        std::fs::write(&readme, "CUSTOM CONTENT").expect("write custom");

        let _out2 = cap.run(input).await.expect("second run");

        let content = std::fs::read_to_string(&readme).expect("read");
        assert_eq!(
            content, "CUSTOM CONTENT",
            "T6: existing files not overwritten"
        );
    }

    #[tokio::test]
    async fn scaffold_rejects_invalid_input() {
        let cap = NovelProjectScaffold::new();
        let result = cap.run(serde_json::json!({})).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn scaffold_rejects_worldless_creation_missing_world_id_and_create_world() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = cap_with_root(root);

        let input = serde_json::json!({
            "creator_id": "creator_test",
            "work_id": "wrk_worldless_reject",
            "work_ref": "worldless-novel",
            "title": "Worldless Reject",
            "total_planned_chapters": 1,
        });

        let result = cap.run(input).await;
        assert!(
            result.is_err(),
            "scaffold must reject creation without world_id or create_world"
        );
        let err_msg = format!("{:?}", result.unwrap_err());
        assert!(
            err_msg.contains("V1.40 requires world_id"),
            "error should mention V1.40 mandatory binding, got: {err_msg}"
        );
        assert!(
            err_msg.contains("creator world list") || err_msg.contains("creator world create"),
            "error should mention remediation commands, got: {err_msg}"
        );
    }

    #[tokio::test]
    async fn scaffold_succeeds_with_valid_world_id() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = cap_with_root(root.clone());

        let input = serde_json::json!({
            "creator_id": "creator_test",
            "work_id": "wrk_with_world",
            "work_ref": "worldbound-novel",
            "title": "Worldbound Novel",
            "world_id": "wld_valid_world_123",
            "total_planned_chapters": 2,
        });

        let out = cap
            .run(input)
            .await
            .expect("scaffold with world_id should succeed (no pool → FK check skipped)");
        let scaffold = out["scaffold_root"].as_str().expect("scaffold_root");
        let scaffold_path = Path::new(scaffold);

        assert!(scaffold_path.join("README.md").is_file());
        let readme = std::fs::read_to_string(scaffold_path.join("README.md")).expect("read README");
        assert!(
            readme.contains("wld_valid_world_123"),
            "README should contain the bound world_id"
        );
        assert!(
            !readme.contains("worldless"),
            "README should NOT contain worldless text for V1.40 bound Work"
        );
    }

    #[tokio::test]
    async fn scaffold_refuses_without_workspace_executor() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = NovelProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: None,
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_nowire",
                "work_ref": "novel-nowire",
                "title": "Novel No Wire",
                "world_id": "wld_nowire",
                "total_planned_chapters": 1,
            }))
            .await
            .expect_err("a Work byte write without the port must refuse");

        assert!(
            matches!(err, CapabilityError::WorkerUnavailable),
            "expected WorkerUnavailable, got: {err}"
        );
        assert!(
            !root.join("novel-nowire").exists(),
            "no directory may be created before the port is available"
        );
    }

    /// The default batch has no atomic no-replace publication: it must still
    /// refuse an exact target that appeared before the flush, keep its bytes,
    /// and not count it as landed.
    #[tokio::test]
    async fn default_batch_refuses_a_no_replace_target_that_appeared() {
        use nexus_contracts::local::orchestration::{
            WorkArtifactCommitInput, WorkArtifactCommitOutput,
        };

        /// A custom executor that leaves the default batch in place; its first
        /// single write also plants the target the batch checks next.
        struct PlantingDefaultBatch {
            root: PathBuf,
            planted: PathBuf,
        }

        #[async_trait::async_trait]
        impl WorkspaceExecutor for PlantingDefaultBatch {
            fn workspace_root(&self) -> Result<PathBuf, CapabilityError> {
                Ok(self.root.clone())
            }

            async fn open(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceOpenInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceOpenOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }

            async fn commit(
                &self,
                _input: nexus_contracts::local::orchestration::WorkspaceCommitInput,
            ) -> Result<nexus_contracts::local::orchestration::WorkspaceCommitOutput, CapabilityError>
            {
                Err(CapabilityError::WorkerUnavailable)
            }

            async fn commit_work_artifact(
                &self,
                input: WorkArtifactCommitInput,
            ) -> Result<WorkArtifactCommitOutput, CapabilityError> {
                let target = Path::new(&input.workspace_root)
                    .join("Works")
                    .join(&input.work_ref)
                    .join(&input.rel_child);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).expect("target parent");
                }
                std::fs::write(&target, &input.content).expect("write artifact");
                if input.rel_child == "README.md" {
                    // The target the batch checks next appears after staging.
                    std::fs::write(&self.planted, "USER OUTLINE\n").expect("plant target");
                }
                Ok(WorkArtifactCommitOutput { committed: true })
            }
        }

        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("workspace");
        std::fs::create_dir_all(&root).expect("workspace dir");
        let work_ref = "novel-fallback";
        let work_dir = root.join("Works").join(work_ref);
        let planted = work_dir.join("Outlines/volume-outline.md");
        let executor: Arc<dyn WorkspaceExecutor> = Arc::new(PlantingDefaultBatch {
            root: root.clone(),
            planted: planted.clone(),
        });
        let cap = NovelProjectScaffold {
            pool: None,
            works_root: root.join("Works"),
            executor: Some(executor),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_fallback",
                "work_ref": work_ref,
                "title": "Fallback Novel",
                "world_id": "wld_fallback",
                "total_planned_chapters": 1,
            }))
            .await
            .expect_err("the appeared no-replace target is refused");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the no-replace refusal, got: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&planted).expect("read planted"),
            "USER OUTLINE\n",
            "the appeared target keeps its bytes"
        );
        assert!(
            !work_dir.join("README.md").exists(),
            "the one landed artifact is rolled back, so the refused target was not counted"
        );
    }

    #[tokio::test]
    async fn scaffold_rolls_back_when_port_refuses_a_later_file() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let executor = RecordingExecutor::refusing_at(tmp.path(), "AGENTS.md");
        let cap = NovelProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor.clone()),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_rollback",
                "work_ref": "novel-rollback",
                "title": "Novel Rollback",
                "world_id": "wld_rollback",
                "total_planned_chapters": 1,
            }))
            .await
            .expect_err("missing work row must refuse the write");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );

        let work_dir = root.join("novel-rollback");
        assert!(!work_dir.join("README.md").exists(), "README rolled back");
        assert!(
            !work_dir.join("Outlines/volume-outline.md").exists(),
            "committed outlines rolled back"
        );
    }

    #[tokio::test]
    async fn scaffold_keeps_a_preexisting_dangling_symlink_on_rollback() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let link = root.join("novel-symlink").join("README.md");
        std::fs::create_dir_all(link.parent().expect("link has a parent")).expect("mkdir");
        std::os::unix::fs::symlink(tmp.path().join("absent-target.md"), &link).expect("symlink");
        let executor = RecordingExecutor::refusing_at(tmp.path(), "AGENTS.md");
        let cap = NovelProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(executor),
        };

        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_symlink",
                "work_ref": "novel-symlink",
                "title": "Novel Symlink",
                "world_id": "wld_symlink",
                "total_planned_chapters": 1,
            }))
            .await
            .expect_err("missing work row must refuse the write");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );

        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "rollback unlinked a symlink this run never created"
        );
        assert!(
            std::fs::symlink_metadata(tmp.path().join("absent-target.md")).is_err(),
            "the run wrote through the user's dangling link"
        );
    }

    #[tokio::test]
    async fn recording_run_leaves_the_works_tree_identical() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let cap = NovelProjectScaffold {
            pool: None,
            works_root: root,
            executor: Some(Arc::new(DryRunExecutor::at(tmp.path().to_path_buf()))),
        };

        std::fs::write(tmp.path().join("sentinel.txt"), "pre-existing\n").expect("sentinel entry");
        let before = tree_snapshot(tmp.path());
        assert!(!before.is_empty(), "the snapshot must see the seeded entry");
        let out = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_recording",
                "work_ref": "recording-novel",
                "title": "Recording Novel",
                "world_id": "wld_recording_novel",
                "total_planned_chapters": 2,
            }))
            .await
            .expect("a recording run must succeed");

        assert_eq!(
            before,
            tree_snapshot(tmp.path()),
            "a recording run must leave the whole Works tree untouched"
        );
        assert_eq!(out["files_created"], serde_json::json!([]));
        assert_eq!(out["dirs_created"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn write_file_idem_reports_only_files_it_wrote() {
        let tmp = TempDir::new().expect("tmpdir");

        let dry = DryRunExecutor::at(tmp.path().to_path_buf());
        let mut dry_txn = ScaffoldTransaction::new(true);
        dry_txn.stage_file(tmp.path(), "dry-ref", Path::new("README.md"), "body");
        dry_txn
            .flush(&dry, tmp.path(), "dry-ref")
            .await
            .expect("a recording flush is not an error");
        assert!(
            dry_txn.files_created.is_empty(),
            "a recording run reports no created file"
        );
        assert!(
            !tmp.path().join("Works/dry-ref/README.md").exists(),
            "a recording run lands no bytes"
        );

        let real = RecordingExecutor::at(tmp.path());
        let mut written_files = ScaffoldTransaction::new(false);
        written_files.stage_file(tmp.path(), "real-ref", Path::new("README.md"), "body");
        assert!(
            !tmp.path().join("Works/real-ref/README.md").exists(),
            "staging alone lands nothing"
        );
        assert!(
            written_files.files_created.is_empty(),
            "a staged write is not armed for rollback before the flush"
        );

        written_files
            .flush(real.as_ref(), tmp.path(), "real-ref")
            .await
            .expect("a real flush lands through the port");
        assert_eq!(
            written_files.files_created.len(),
            1,
            "the landed write is armed for rollback"
        );
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("Works/real-ref/README.md")).expect("read"),
            "body",
            "the one flush lands the staged bytes"
        );
    }

    #[tokio::test]
    async fn recording_run_leaves_the_works_row_and_worlds_untouched() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let pool = pool_with_work(
            tmp.path(),
            "wrk_novel_dry",
            "creator_test",
            Some("kept-ref"),
            Some("novel"),
        )
        .await;
        nexus_local_db::creators::ensure_creator_row(&pool, "creator_test", "Creator Test")
            .await
            .expect("creator row");
        let cap = NovelProjectScaffold {
            pool: Some(pool.clone()),
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::at(tmp.path().to_path_buf()))),
        };

        std::fs::create_dir_all(&root).expect("works root");
        std::fs::write(root.join("sentinel.txt"), "pre-existing\n").expect("sentinel entry");
        let before_tree = tree_snapshot(&root);
        assert!(
            !before_tree.is_empty(),
            "the snapshot must see the seeded entry"
        );
        let out = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_dry",
                "work_ref": "recording-novel",
                "title": "Recording Novel",
                "create_world": true,
                "world_title": "Recording World",
                "total_planned_chapters": 2,
            }))
            .await
            .expect("a recording run must succeed against a real works row");

        assert_eq!(
            stored_identity(&pool, "wrk_novel_dry").await,
            (Some("kept-ref".to_string()), Some("novel".to_string())),
            "a recording run must neither claim nor patch the works row"
        );
        assert_eq!(
            world_count(&pool, "creator_test").await,
            0,
            "a recording run must not register a World"
        );
        assert!(
            !root.join("recording-novel").exists(),
            "a recording run must not create Works/<work_ref>"
        );
        assert_eq!(
            before_tree,
            tree_snapshot(&root),
            "a recording run must leave the seeded Works tree as it found it"
        );
        assert_eq!(
            out["files_created"],
            serde_json::json!([]),
            "a recording run creates no files to report"
        );
        assert_eq!(out["chapters_seeded"], 0);
    }

    #[tokio::test]
    async fn failed_recording_run_leaves_no_row_world_or_tree_side_effect() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let pool =
            pool_with_work(tmp.path(), "wrk_novel_dry_fail", "creator_test", None, None).await;
        nexus_local_db::creators::ensure_creator_row(&pool, "creator_test", "Creator Test")
            .await
            .expect("creator row");
        let cap = NovelProjectScaffold {
            pool: Some(pool.clone()),
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::refusing_at(
                tmp.path().to_path_buf(),
                "AGENTS.md",
            ))),
        };

        std::fs::create_dir_all(&root).expect("works root");
        std::fs::write(root.join("sentinel.txt"), "pre-existing\n").expect("sentinel entry");
        let before_tree = tree_snapshot(&root);
        let before_row = stored_identity(&pool, "wrk_novel_dry_fail").await;
        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_dry_fail",
                "work_ref": "recording-novel-fail",
                "title": "Recording Novel Fail",
                "create_world": true,
                "world_title": "Recording World Fail",
                "total_planned_chapters": 2,
            }))
            .await
            .expect_err("a refused later artifact must fail the dry run");

        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );
        assert_eq!(
            before_row,
            stored_identity(&pool, "wrk_novel_dry_fail").await,
            "a failed dry run must not write the works row"
        );
        assert_eq!(
            world_count(&pool, "creator_test").await,
            0,
            "a failed dry run must not register a World"
        );
        assert!(
            !root.join("recording-novel-fail").exists(),
            "a failed dry run must not create Works/<work_ref>"
        );
        assert_eq!(
            before_tree,
            tree_snapshot(&root),
            "a failed dry run must leave the seeded Works tree untouched"
        );
    }

    #[tokio::test]
    async fn recording_run_still_refuses_an_occupied_directory_path() {
        let tmp = TempDir::new().expect("tmpdir");
        let root = tmp.path().join("Works");
        let occupant = root
            .join("recording-novel-occupied")
            .join("Outlines")
            .join("chapters");
        std::fs::create_dir_all(occupant.parent().expect("occupant has a parent"))
            .expect("mkdir parent");
        std::fs::write(&occupant, "not a directory").expect("write occupant");
        let cap = NovelProjectScaffold {
            pool: None,
            works_root: root.clone(),
            executor: Some(Arc::new(DryRunExecutor::at(tmp.path().to_path_buf()))),
        };

        let before_tree = tree_snapshot(&root);
        let err = cap
            .run(serde_json::json!({
                "creator_id": "creator_test",
                "work_id": "wrk_novel_dry_occupied",
                "work_ref": "recording-novel-occupied",
                "title": "Recording Novel Occupied",
                "world_id": "wld_recording_novel_occupied",
                "total_planned_chapters": 1,
            }))
            .await
            .expect_err("a recording run must still refuse an occupied directory path");

        assert!(
            matches!(err, CapabilityError::Internal(_)),
            "expected the occupied-directory refusal, got: {err}"
        );
        assert_eq!(
            before_tree,
            tree_snapshot(&root),
            "the refusal must leave the tree untouched"
        );
    }
}
