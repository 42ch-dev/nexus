//! `novel.chapter_transition` capability.
//!
//! Transitions a single chapter's status in both the `work_chapters` DB row
//! and the chapter `.md` frontmatter atomically. Also advances the
//! `works.current_chapter` field when appropriate (T4).
//!
//! Design: novel-writing/workflow-profile.md §4.1.2 (truth model), §5.1 (finalize gate).

use super::work_commit::{
    commit_work_bytes_with_holder, require_executor, resolve_schedule_holder, TrustedRunIdentity,
};
use super::world::admitted_creator_view_scope;
use super::world_refs_validate::{
    validate_world_refs, ValidationStage, WorldRefSeverity, WorldRefsValidationParams,
};
use crate::{Capability, CapabilityError, WorkspaceExecutor};
use async_trait::async_trait;
use nexus_local_db::work_chapters::{frontmatter_region, FrontmatterRegion};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use tracing::{info, warn};

#[derive(Debug, Deserialize)]
struct TransitionInput {
    /// Work entity ID (wrk_...).
    work_id: String,
    /// Creator ID (`ctr_...`), required for `works.patch_work`.
    #[serde(default)]
    creator_id: Option<String>,
    /// Chapter number (1-based).
    chapter: i32,
    /// Volume number (V1.42: defaults to 1 for single-volume Works).
    #[serde(default = "default_volume")]
    volume: i32,
    /// Status to transition FROM (guard; mismatch = error).
    from_status: String,
    /// Status to transition TO.
    to_status: String,
    /// Optional actual word count (set on finalize).
    #[serde(default)]
    actual_word_count: Option<u32>,
    /// When true, override a NOGO judge result (audit-logged).
    #[serde(default)]
    force: bool,
    /// Reason for force override (required when force=true).
    #[serde(default)]
    reason: Option<String>,
    /// Workspace root path.
    #[serde(default)]
    workspace_root: Option<String>,
    /// Work reference (directory name under Works/).
    #[serde(default)]
    work_ref: Option<String>,
    /// Body path relative to workspace root (for frontmatter update).
    #[serde(default)]
    body_path: Option<String>,
}

/// Default volume number (1 for single-volume Works).
const fn default_volume() -> i32 {
    1
}

/// Capability output.
#[derive(Debug, serde::Serialize)]
struct TransitionOutput {
    /// Previous status.
    from_status: String,
    /// New status.
    to_status: String,
    /// Whether the transition was forced.
    forced: bool,
    /// Actual word count (if set).
    actual_word_count: Option<u32>,
}

///
/// In standalone mode (no pool), performs frontmatter-only transitions
/// (testing / preview). With a pool, also updates the `work_chapters` DB row.
pub struct NovelChapterTransition {
    pool: Option<sqlx::SqlitePool>,
    executor: Option<Arc<dyn WorkspaceExecutor>>,
}

impl NovelChapterTransition {
    /// Create a standalone (pool-less) instance.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pool: None,
            executor: None,
        }
    }

    /// Create a pool-backed instance.
    #[must_use]
    pub const fn with_pool(pool: sqlx::SqlitePool) -> Self {
        Self {
            pool: Some(pool),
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

impl Default for NovelChapterTransition {
    fn default() -> Self {
        Self::new()
    }
}

const OUTPUT_SCHEMA: &str = r#"{"type":"object","properties":{"from_status":{"type":"string"},"to_status":{"type":"string"},"forced":{"type":"boolean"},"actual_word_count":{"type":["integer","null"],"minimum":0}},"required":["from_status","to_status","forced"],"additionalProperties":false}"#;

#[async_trait]
impl Capability for NovelChapterTransition {
    fn name(&self) -> &'static str {
        "novel.chapter_transition"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::NOVEL_CHAPTER_TRANSITION_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        OUTPUT_SCHEMA
    }

    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let identity = TrustedRunIdentity::from_input(&input);
        let inp: TransitionInput = serde_json::from_value(input).map_err(|e| {
            CapabilityError::InputInvalid(format!("novel.chapter_transition input: {e}"))
        })?;

        let forced = inp.force;

        if forced {
            let reason = inp.reason.as_deref().unwrap_or("<no reason>");
            warn!(
                work_id = %inp.work_id,
                chapter = inp.chapter,
                reason = %reason,
                "forced_finalize_on_nogo"
            );
        }

        if let Some(pool) = &self.pool {
            self.transition_db(pool, &inp).await?;
        }

        if let (Some(ws_root), Some(work_ref), Some(body_path)) =
            (&inp.workspace_root, &inp.work_ref, &inp.body_path)
        {
            let work_root = Path::new("Works").join(work_ref);
            let rel_child = Path::new(body_path).strip_prefix(&work_root).map_err(|_| {
                CapabilityError::InputInvalid(format!(
                    "body_path '{body_path}' must address a file under Works/{work_ref}/"
                ))
            })?;
            let full_path = Path::new(ws_root).join(body_path);
            if full_path.exists() {
                let content = std::fs::read_to_string(&full_path).map_err(|e| {
                    CapabilityError::Internal(format!(
                        "read chapter file {}: {e}",
                        full_path.display()
                    ))
                })?;
                if let Some(updated) = nexus_local_db::work_chapters::render_frontmatter_status(
                    &content,
                    &inp.to_status,
                ) {
                    let executor = require_executor(self.executor.as_ref())?;
                    let trusted_holder = resolve_schedule_holder(identity, executor).await;
                    commit_work_bytes_with_holder(
                        executor,
                        Path::new(ws_root),
                        work_ref,
                        rel_child,
                        &updated,
                        trusted_holder.as_deref(),
                    )
                    .await?;
                    info!(
                        path = %full_path.display(),
                        status = %inp.to_status,
                        "frontmatter_status_updated"
                    );
                } else {
                    warn!(
                        path = %full_path.display(),
                        status = %inp.to_status,
                        "frontmatter_status_skipped: no closed frontmatter block"
                    );
                }
            } else {
                info!(
                    path = %full_path.display(),
                    "chapter body file not found; skipping frontmatter update"
                );
            }
        }

        info!(
            work_id = %inp.work_id,
            chapter = inp.chapter,
            from = %inp.from_status,
            to = %inp.to_status,
            forced = forced,
            "chapter_transition_completed"
        );

        let output = TransitionOutput {
            from_status: inp.from_status.clone(),
            to_status: inp.to_status.clone(),
            forced,
            actual_word_count: inp.actual_word_count,
        };
        serde_json::to_value(output)
            .map_err(|e| CapabilityError::Internal(format!("serialize output: {e}")))
    }
}

impl NovelChapterTransition {
    /// Update the `work_chapters` DB row.
    async fn transition_db(
        &self,
        pool: &sqlx::SqlitePool,
        inp: &TransitionInput,
    ) -> Result<(), CapabilityError> {
        let now = chrono::Utc::now().to_rfc3339();

        let current =
            nexus_local_db::work_chapters::get_chapter(pool, &inp.work_id, inp.chapter, inp.volume)
                .await
                .map_err(|e| CapabilityError::Internal(format!("get_chapter: {e}")))?;

        let row = current.ok_or_else(|| {
            CapabilityError::InputInvalid(format!(
                "chapter {} not found for work {}",
                inp.chapter, inp.work_id
            ))
        })?;

        if row.status != inp.from_status && !inp.force {
            return Err(CapabilityError::InputInvalid(format!(
                "status guard mismatch: expected '{}', actual '{}'",
                inp.from_status, row.status
            )));
        }

        if inp.to_status == "finalized" {
            self.validate_finalize_world_refs(pool, inp, &row).await?;
        }

        let actual_wc = if inp.to_status == "finalized" {
            inp.actual_word_count
        } else {
            None
        };

        nexus_local_db::work_chapters::update_status(
            pool,
            &inp.work_id,
            inp.chapter,
            inp.volume,
            &inp.to_status,
            actual_wc,
            &now,
        )
        .await
        .map_err(|e| CapabilityError::Internal(format!("update_status: {e}")))?;

        // Per novel-workflow-profile §4.5.2, current_chapter is the latest
        // finalized chapter number — not the chapter being drafted or outlined.
        if inp.to_status == "finalized" {
            if let Some(cid) = &inp.creator_id {
                Self::advance_current_chapter(pool, cid, &inp.work_id, inp.chapter).await?;
            }
        }

        Ok(())
    }

    /// Enforce the §3.5.1.4 finalize contract: every chapter `world_refs`
    /// entry must resolve to a World KB `canonical_name` under `works.world_id`.
    ///
    /// A Work with no `world_id` is legacy-worldless and only warns. A chapter
    /// body or workspace root the caller cannot resolve is skipped with a log,
    /// matching the existing frontmatter-update path's tolerance for bodies
    /// that are not present in this workspace.
    async fn validate_finalize_world_refs(
        &self,
        pool: &sqlx::SqlitePool,
        inp: &TransitionInput,
        row: &nexus_local_db::work_chapters::WorkChapterRecord,
    ) -> Result<(), CapabilityError> {
        let Some(world_refs) = self.chapter_world_refs(inp, row)? else {
            return Ok(());
        };
        if world_refs.is_empty() {
            return Ok(());
        }

        // The works row is the authority for the World and creator; the
        // capability input never supplies either.
        let work: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT creator_id, world_id FROM works WHERE work_id = ?")
                .bind(&inp.work_id)
                .fetch_optional(pool)
                .await
                .map_err(|e| CapabilityError::Internal(format!("read works row: {e}")))?;
        let Some((creator_id, world_id)) = work else {
            warn!(work_id = %inp.work_id, "world_refs_validation_skipped: no works row");
            return Ok(());
        };

        let valid_ids =
            Self::world_ref_names(pool, &creator_id, world_id.as_deref(), &world_refs).await?;
        Self::enforce_world_refs(inp, &world_refs, &valid_ids, world_id.is_some())
    }

    /// Read `world_refs` from the chapter body this transition targets.
    fn chapter_world_refs(
        &self,
        inp: &TransitionInput,
        row: &nexus_local_db::work_chapters::WorkChapterRecord,
    ) -> Result<Option<Vec<String>>, CapabilityError> {
        let Some(body_path) = row.body_path.as_deref().or_else(|| {
            inp.body_path
                .as_deref()
                .filter(|p| Path::new(p).starts_with("Works"))
        }) else {
            warn!(work_id = %inp.work_id, chapter = inp.chapter, "world_refs_validation_skipped: no body path");
            return Ok(None);
        };
        let workspace_root = match &inp.workspace_root {
            Some(root) => std::path::PathBuf::from(root),
            None => {
                if let Some(Ok(root)) = self.executor.as_ref().map(|e| e.workspace_root()) {
                    root
                } else {
                    warn!(work_id = %inp.work_id, chapter = inp.chapter, "world_refs_validation_skipped: no workspace root");
                    return Ok(None);
                }
            }
        };
        let full_path = workspace_root.join(body_path);
        let content = match std::fs::read_to_string(&full_path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                warn!(path = %full_path.display(), "world_refs_validation_skipped: body file not found");
                return Ok(None);
            }
            Err(err) => {
                return Err(CapabilityError::Internal(format!(
                    "read chapter file {}: {err}",
                    full_path.display()
                )));
            }
        };
        match parse_frontmatter_world_refs(&content) {
            Ok(Some(refs)) => Ok(Some(refs)),
            Ok(None) => {
                warn!(path = %full_path.display(), "world_refs_validation_skipped: no frontmatter");
                Ok(None)
            }
            Err(err) => Err(CapabilityError::InputInvalid(format!(
                "chapter {} frontmatter world_refs unreadable: {err}",
                inp.chapter
            ))),
        }
    }

    /// Resolve the admitted canonical names referenced by one chapter.
    async fn world_ref_names(
        pool: &sqlx::SqlitePool,
        creator_id: &str,
        world_id: Option<&str>,
        world_refs: &[String],
    ) -> Result<HashSet<String>, CapabilityError> {
        let Some(world_id) = world_id else {
            return Ok(HashSet::new());
        };
        let selection = admitted_creator_view_scope(pool, creator_id, world_id).await?;
        // Target only the referenced names: the admitted world listing is
        // capped at 500 rows, so using it as the valid-name universe would
        // reject newer entities in a large World.
        let mut candidates = HashSet::new();
        for raw in world_refs {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            candidates.insert(name.to_string());
            if let Some(stripped) = name.strip_prefix("wka_") {
                if !stripped.is_empty() {
                    candidates.insert(stripped.to_string());
                }
            }
        }
        let mut entry_ids = Vec::new();
        for name in candidates {
            let rows: Vec<(String,)> = sqlx::query_as(
                "SELECT key_block_id FROM kb_key_blocks \
                 WHERE owner_kind = 'world' AND world_id = ? AND canonical_name = ? \
                 AND status NOT IN ('deleted', 'merged', 'deprecated')",
            )
            .bind(world_id)
            .bind(&name)
            .fetch_all(pool)
            .await
            .map_err(|e| CapabilityError::Internal(format!("kb name lookup: {e}")))?;
            entry_ids.extend(rows.into_iter().map(|row| row.0));
        }
        let entries = if entry_ids.is_empty() {
            Vec::new()
        } else {
            nexus_local_db::kb_store::SqliteKbStore::new(pool.clone())
                .list_entries_by_ids_admitted(&entry_ids, &selection)
                .await
                .map_err(|e| CapabilityError::Internal(format!("kb admitted lookup: {e}")))?
        };
        let mut valid: HashSet<String> = entries
            .into_iter()
            .map(|entry| entry.canonical_name)
            .collect();
        // The pre-§3.5.1.4 prompt told authors to write wka_<canonical_name>;
        // accept that documented legacy shape for in-flight chapters.
        let aliases: Vec<String> = valid.iter().map(|name| format!("wka_{name}")).collect();
        valid.extend(aliases);
        Ok(valid)
    }

    fn enforce_world_refs(
        inp: &TransitionInput,
        world_refs: &[String],
        valid_ids: &HashSet<String>,
        is_world_bound: bool,
    ) -> Result<(), CapabilityError> {
        let params = WorldRefsValidationParams {
            stage: ValidationStage::Finalize,
            is_world_bound,
            force: inp.force,
        };
        let result = validate_world_refs(world_refs, valid_ids, &params);
        for finding in &result.findings {
            let severity = match finding.severity {
                WorldRefSeverity::Error => "error",
                WorldRefSeverity::Warning => "warning",
            };
            warn!(
                work_id = %inp.work_id,
                chapter = inp.chapter,
                entry = %finding.entry,
                severity,
                message = %finding.message,
                "world_refs_validation_finding"
            );
        }
        if result.blocks {
            let details = result
                .findings
                .iter()
                .filter(|finding| finding.severity == WorldRefSeverity::Error)
                .map(|finding| finding.message.clone())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(CapabilityError::InputInvalid(format!(
                "chapter {} world_refs validation failed: {details}",
                inp.chapter
            )));
        }
        Ok(())
    }

    /// Advance `works.current_chapter` to the given chapter number.
    async fn advance_current_chapter(
        pool: &sqlx::SqlitePool,
        creator_id: &str,
        work_id: &str,
        chapter: i32,
    ) -> Result<(), CapabilityError> {
        let now = chrono::Utc::now().to_rfc3339();
        let patch = nexus_local_db::works::WorkPatch {
            current_chapter: Some(chapter),
            ..Default::default()
        };
        nexus_local_db::works::patch_work(pool, creator_id, work_id, &patch, &now)
            .await
            .map_err(|e| CapabilityError::Internal(format!("patch_work current_chapter: {e}")))?;

        info!(
            work_id = %work_id,
            current_chapter = chapter,
            "current_chapter_advanced"
        );
        Ok(())
    }
}

/// Parse `world_refs` from a chapter body's YAML frontmatter.
///
/// The region ends at the next `---` at the opening indent or column zero, so
/// a deeper `---` inside an indented block scalar is content, not a delimiter.
/// The region is parsed as YAML and only the root-level `world_refs` key is
/// read; a nested `meta.world_refs` is unrelated.
///
/// If the YAML has an error elsewhere (for example an unquoted title with a
/// colon), a root-only line fallback derives the minimum key indent and reads
/// `world_refs` without typing the other fields, so unrelated malformed YAML
/// cannot disable the gate.
///
/// A non-mapping document (a scalar or sequence) declares no root
/// `world_refs`, so it is treated as empty. `Err` is reserved for a declared
/// root `world_refs` that cannot be read, so the caller fails closed.
fn parse_frontmatter_world_refs(content: &str) -> Result<Option<Vec<String>>, String> {
    // The gate only reads a document whose first non-blank line is frontmatter;
    // a body-first file is skipped rather than treated as an unclosed block.
    let first_content = content.lines().find(|line| !line.trim().is_empty());
    if first_content.map(str::trim) != Some("---") {
        return Ok(None);
    }
    match frontmatter_region(content) {
        FrontmatterRegion::Absent => Ok(None),
        FrontmatterRegion::Unclosed { .. } => Err("unclosed frontmatter".to_string()),
        FrontmatterRegion::Closed { region, .. } => parse_region_world_refs(region).map(Some),
    }
}

fn parse_region_world_refs(region: &str) -> Result<Vec<String>, String> {
    match serde_yaml::from_str::<serde_yaml::Value>(region) {
        Ok(serde_yaml::Value::Mapping(map)) => world_refs_from_root_map(&map),
        Ok(_) => Ok(Vec::new()),
        Err(_) => parse_root_world_refs_lines(region),
    }
}

fn world_refs_from_root_map(map: &serde_yaml::Mapping) -> Result<Vec<String>, String> {
    let Some(value) = map.get(serde_yaml::Value::String("world_refs".to_string())) else {
        return Ok(Vec::new());
    };
    match value {
        serde_yaml::Value::Null => Ok(Vec::new()),
        serde_yaml::Value::Sequence(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "world_refs must contain only strings".to_string())
            })
            .collect(),
        _ => Err("world_refs must be a list".to_string()),
    }
}

/// Root-only fallback for frontmatter that is not valid YAML end to end.
fn parse_root_world_refs_lines(region: &str) -> Result<Vec<String>, String> {
    let root_indent = region
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim().starts_with('#'))
        .filter(|line| line.contains(':'))
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut refs = Vec::new();
    let mut lines = region.lines().peekable();
    let mut seen_key = false;
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();
        if indent != root_indent || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, rest)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let key = key
            .strip_prefix('"')
            .and_then(|key| key.strip_suffix('"'))
            .or_else(|| {
                key.strip_prefix('\'')
                    .and_then(|key| key.strip_suffix('\''))
            })
            .unwrap_or(key);
        if key != "world_refs" {
            continue;
        }
        if seen_key {
            return Err("duplicate world_refs key".to_string());
        }
        seen_key = true;
        let value = rest.trim();
        if value.is_empty() || value.starts_with('#') {
            while let Some(next) = lines.peek() {
                let next_trimmed = next.trim();
                let next_indent = next.len() - next.trim_start().len();
                if next_trimmed.is_empty() || next_trimmed.starts_with('#') {
                    lines.next();
                    continue;
                }
                let Some(item) = next_trimmed.strip_prefix('-') else {
                    if next_indent <= indent {
                        break;
                    }
                    return Err("world_refs must be a list".to_string());
                };
                let item = item.trim();
                if item.is_empty() {
                    return Err("world_refs list contains an empty entry".to_string());
                }
                let parsed: String = serde_yaml::from_str(item)
                    .map_err(|err| format!("world_refs list item: {err}"))?;
                refs.push(parsed);
                lines.next();
            }
            continue;
        }
        let parsed: Option<Vec<String>> =
            serde_yaml::from_str(value).map_err(|err| format!("world_refs value: {err}"))?;
        refs = parsed.unwrap_or_default();
    }
    Ok(refs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool_test_support::fresh_pool;
    use nexus_knowledge::world_kb::KbStore;

    #[test]
    fn parse_world_refs_inline_and_block_lists() {
        assert_eq!(
            parse_frontmatter_world_refs("---\nworld_refs: [\"char_a\", loc_b]\n---\nBody")
                .unwrap(),
            Some(vec!["char_a".to_string(), "loc_b".to_string()])
        );
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\nworld_refs:\n  - char_a\n  - loc_b\nstatus: draft\n---\nBody"
            )
            .unwrap(),
            Some(vec!["char_a".to_string(), "loc_b".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_ignores_unrelated_yaml_errors() {
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\ntitle: Chapter 1: The Fall\nworld_refs: [\"char_a\"]\n---\nBody"
            )
            .unwrap(),
            Some(vec!["char_a".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_accepts_legal_block_shapes_and_key_spellings() {
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\nworld_refs:\n- char_a\n- loc_b\nstatus: draft\n---\nBody"
            )
            .unwrap(),
            Some(vec!["char_a".to_string(), "loc_b".to_string()])
        );
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\nworld_refs:\n  - char_a\n  # note\n  - loc_b\n---\nBody"
            )
            .unwrap(),
            Some(vec!["char_a".to_string(), "loc_b".to_string()])
        );
        assert_eq!(
            parse_frontmatter_world_refs("---\n\"world_refs\": [\"char_a\"]\n---\nBody").unwrap(),
            Some(vec!["char_a".to_string()])
        );
        assert_eq!(
            parse_frontmatter_world_refs("---\nworld_refs : [\"char_a\"]\n---\nBody").unwrap(),
            Some(vec!["char_a".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_rejects_nested_sequence_content() {
        assert!(parse_frontmatter_world_refs(
            "---\nworld_refs:\n  - char_a\n  nested: x\n---\nBody"
        )
        .is_err());
    }

    #[test]
    fn parse_world_refs_reads_indented_root_keys() {
        assert_eq!(
            parse_frontmatter_world_refs("---\n  world_refs: [\"char_a\"]\n---\nBody").unwrap(),
            Some(vec!["char_a".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_ignores_nested_keys() {
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\ntitle: \"Ch 1\"\nworld_refs: []\nmeta:\n  world_refs: [\"char_bogus\"]\n---\nBody"
            )
            .unwrap(),
            Some(Vec::new())
        );
        assert_eq!(
            parse_frontmatter_world_refs("---\nmeta:\n  \"world_refs\": [\"char_a\"]\n---\nBody")
                .unwrap(),
            Some(Vec::new())
        );
    }

    #[test]
    fn parse_world_refs_ignores_indented_delimiters_in_block_scalars() {
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\ntitle: \"Ch 1\"\nnotes: |\n  ---\n  scene break\nworld_refs: [\"char_bogus\"]\n---\nBody"
            )
            .unwrap(),
            Some(vec!["char_bogus".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_fallback_reads_uniformly_indented_root_key() {
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\n  title: Chapter 1: The Fall\n  world_refs: [\"char_bogus\"]\n---\nBody"
            )
            .unwrap(),
            Some(vec!["char_bogus".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_fallback_reads_column_zero_key_after_indented_line() {
        assert_eq!(
            parse_frontmatter_world_refs(
                "---\n  title: Chapter 1: The Fall\nworld_refs: [\"char_bogus\"]\n---\nBody"
            )
            .unwrap(),
            Some(vec!["char_bogus".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_non_mapping_frontmatter_is_empty() {
        assert_eq!(
            parse_frontmatter_world_refs("---\nDraft notes\n---\nBody").unwrap(),
            Some(Vec::new())
        );
        assert_eq!(
            parse_frontmatter_world_refs("---\n- scene hooks\n---\nBody").unwrap(),
            Some(Vec::new())
        );
    }

    #[test]
    fn parse_world_refs_accepts_indented_or_column_zero_closers() {
        assert_eq!(
            parse_frontmatter_world_refs("  ---\n  world_refs: [\"char_a\"]\n  ---\nBody").unwrap(),
            Some(vec!["char_a".to_string()])
        );
        assert_eq!(
            parse_frontmatter_world_refs("  ---\n  world_refs: [\"char_a\"]\n---\nBody").unwrap(),
            Some(vec!["char_a".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_deeper_closer_is_content() {
        assert!(
            parse_frontmatter_world_refs("---\nworld_refs: [\"char_a\"]\n  ---\nBody").is_err()
        );
    }

    #[test]
    fn parse_world_refs_malformed_value_is_error() {
        assert!(parse_frontmatter_world_refs("---\nworld_refs: [unterminated\n---\nBody").is_err());
        assert!(parse_frontmatter_world_refs("---\nworld_refs: char_a\n---\nBody").is_err());
    }

    #[test]
    fn parse_world_refs_requires_frontmatter_at_document_start() {
        assert_eq!(
            parse_frontmatter_world_refs("Body prose\n---\nworld_refs: [\"char_a\"]\n---\n")
                .unwrap(),
            None
        );
        assert_eq!(
            parse_frontmatter_world_refs("\n---\nworld_refs: [\"char_a\"]\n---\nBody").unwrap(),
            Some(vec!["char_a".to_string()])
        );
    }

    #[test]
    fn parse_world_refs_absent_or_empty_is_empty() {
        assert_eq!(
            parse_frontmatter_world_refs("---\ntitle: Intro\n---\nBody").unwrap(),
            Some(Vec::new())
        );
        assert_eq!(
            parse_frontmatter_world_refs("---\nworld_refs: []\n---\nBody").unwrap(),
            Some(Vec::new())
        );
        assert_eq!(parse_frontmatter_world_refs("Body only").unwrap(), None);
    }

    #[tokio::test]
    async fn test_chapter_transition_standalone() {
        let cap = NovelChapterTransition::new();
        let out = cap
            .run(serde_json::json!({
                "work_id": "wrk_test",
                "chapter": 1,
                "from_status": "draft",
                "to_status": "finalized",
                "actual_word_count": 3200
            }))
            .await
            .unwrap();

        assert_eq!(out["from_status"], "draft");
        assert_eq!(out["to_status"], "finalized");
        assert_eq!(out["forced"], false);
        assert_eq!(out["actual_word_count"], 3200);
    }

    #[tokio::test]
    async fn test_chapter_transition_force_override() {
        let cap = NovelChapterTransition::new();
        let out = cap
            .run(serde_json::json!({
                "work_id": "wrk_test",
                "chapter": 1,
                "from_status": "draft",
                "to_status": "finalized",
                "force": true,
                "reason": "manual quality approval"
            }))
            .await
            .unwrap();

        assert_eq!(out["forced"], true);
    }

    #[tokio::test]
    async fn test_chapter_transition_with_frontmatter_file() {
        use super::super::work_commit::test_support::RecordingExecutor;
        let dir = tempfile::tempdir().unwrap();
        let chapter_path = dir.path().join("Works/my-novel/ch01-intro.md");
        std::fs::create_dir_all(chapter_path.parent().unwrap()).unwrap();
        std::fs::write(
            &chapter_path,
            "---\ntitle: Intro\nchapter: 1\nstatus: draft\nword_count: 2500\n---\nBody text.",
        )
        .unwrap();

        let executor = RecordingExecutor::new();
        let cap = NovelChapterTransition::new().with_workspace_executor(Some(executor.clone()));
        let out = cap
            .run(serde_json::json!({
                "work_id": "wrk_test",
                "chapter": 1,
                "from_status": "draft",
                "to_status": "finalized",
                "workspace_root": dir.path().to_str().unwrap(),
                "work_ref": "my-novel",
                "body_path": "Works/my-novel/ch01-intro.md",
                "actual_word_count": 2500
            }))
            .await
            .unwrap();

        assert_eq!(out["to_status"], "finalized");

        let commits = executor.commits();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].rel_child, "ch01-intro.md");
        assert!(commits[0].content.contains("status: finalized"));

        let updated = std::fs::read_to_string(&chapter_path).unwrap();
        assert!(updated.contains("status: finalized"));
        assert!(!updated.contains("status: draft"));
    }

    #[tokio::test]
    async fn test_chapter_transition_skips_file_without_frontmatter() {
        use super::super::work_commit::test_support::RecordingExecutor;
        let dir = tempfile::tempdir().unwrap();
        let chapter_path = dir.path().join("Works/my-novel/ch01-intro.md");
        std::fs::create_dir_all(chapter_path.parent().unwrap()).unwrap();
        let original = "Body text without frontmatter.";
        std::fs::write(&chapter_path, original).unwrap();

        let executor = RecordingExecutor::new();
        let cap = NovelChapterTransition::new().with_workspace_executor(Some(executor.clone()));
        cap.run(serde_json::json!({
            "work_id": "wrk_test",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
            "workspace_root": dir.path().to_str().unwrap(),
            "work_ref": "my-novel",
            "body_path": "Works/my-novel/ch01-intro.md",
        }))
        .await
        .unwrap();

        assert!(
            executor.commits().is_empty(),
            "a file with no frontmatter must not be rewritten"
        );
        let unchanged = std::fs::read_to_string(&chapter_path).unwrap();
        assert_eq!(unchanged, original);
    }

    #[tokio::test]
    async fn test_chapter_transition_skips_unclosed_frontmatter() {
        use super::super::work_commit::test_support::RecordingExecutor;
        let dir = tempfile::tempdir().unwrap();
        let chapter_path = dir.path().join("Works/my-novel/ch01-intro.md");
        std::fs::create_dir_all(chapter_path.parent().unwrap()).unwrap();
        let original = "---\nstatus: draft\nBody without a closing delimiter";
        std::fs::write(&chapter_path, original).unwrap();

        let executor = RecordingExecutor::new();
        let cap = NovelChapterTransition::new().with_workspace_executor(Some(executor.clone()));
        cap.run(serde_json::json!({
            "work_id": "wrk_test",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
            "workspace_root": dir.path().to_str().unwrap(),
            "work_ref": "my-novel",
            "body_path": "Works/my-novel/ch01-intro.md",
        }))
        .await
        .unwrap();

        assert!(
            executor.commits().is_empty(),
            "an unclosed frontmatter block must not be rewritten"
        );
        let unchanged = std::fs::read_to_string(&chapter_path).unwrap();
        assert_eq!(unchanged, original);
    }

    #[tokio::test]
    async fn test_chapter_transition_refuses_non_work_body_path() {
        use super::super::work_commit::test_support::RecordingExecutor;
        let dir = tempfile::tempdir().unwrap();
        let chapter_path = dir.path().join("ch01-intro.md");
        std::fs::write(&chapter_path, "---\nstatus: draft\n---\nBody.").unwrap();

        let executor = RecordingExecutor::new();
        let cap = NovelChapterTransition::new().with_workspace_executor(Some(executor.clone()));
        let err = cap
            .run(serde_json::json!({
                "work_id": "wrk_test",
                "chapter": 1,
                "from_status": "draft",
                "to_status": "finalized",
                "workspace_root": dir.path().to_str().unwrap(),
                "work_ref": "my-novel",
                "body_path": "ch01-intro.md",
            }))
            .await
            .expect_err("a body outside Works/<work_ref>/ must not be written");

        let msg = format!("{err}");
        assert!(
            msg.contains("must address a file under Works/my-novel/"),
            "unexpected refusal: {msg}"
        );
        assert!(executor.commits().is_empty(), "no byte may be committed");
    }

    // §4.5.7 #2 (V1.47 P2): current_chapter finalize-only advance
    // novel-workflow-profile §4.5.2 invariant:
    //   "works.current_chapter is updated only on transition to finalized.
    //    Its value is the chapter number of the latest finalized row, not the
    //    chapter currently being outlined or drafted."

    /// Seed a World-bound Work whose chapter body references `world_refs`.
    async fn seed_world_bound_work(
        pool: &sqlx::SqlitePool,
        workspace_root: &std::path::Path,
        work_id: &str,
        world_id: &str,
        work_ref: &str,
        world_refs: &str,
    ) {
        nexus_local_db::ensure_creator_row(pool, "ctr_test", "Test Creator")
            .await
            .unwrap();
        nexus_local_db::narrative_write::create_world(
            pool,
            "ctr_test",
            "Test World",
            "test-world",
            "private",
            "manual",
        )
        .await
        .unwrap();
        sqlx::query("UPDATE narrative_worlds SET world_id = ? WHERE owner_creator_id = ?")
            .bind(world_id)
            .bind("ctr_test")
            .execute(pool)
            .await
            .unwrap();

        let mut kb = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            world_id,
            nexus_contracts::BlockType::Character,
            "char_known",
        );
        kb.holder_entry_id = None;
        kb.disclosure = None;
        nexus_local_db::kb_store::SqliteKbStore::new(pool.clone())
            .insert_knowledge_entry(kb)
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO works (work_id, creator_id, workspace_slug, status, title, \
             long_term_goal, initial_idea, intake_status, inspiration_log, \
             primary_preset_id, schedule_ids, current_chapter, total_planned_chapters, \
             world_id, work_ref, created_at, updated_at) \
             VALUES (?, 'ctr_test', 'default', 'draft', 'Test', 'Goal', 'Idea', \
             'complete', '[]', 'novel-writing', '[]', 0, 3, ?, ?, ?, ?)",
        )
        .bind(work_id)
        .bind(world_id)
        .bind(work_ref)
        .bind("2026-06-15T10:00:00Z")
        .bind("2026-06-15T10:00:00Z")
        .execute(pool)
        .await
        .unwrap();

        nexus_local_db::work_chapters::seed_chapters(
            pool,
            work_id,
            work_ref,
            3,
            "2026-06-15T10:00:00Z",
        )
        .await
        .unwrap();
        sqlx::query("UPDATE work_chapters SET status = 'draft' WHERE work_id = ? AND chapter = 1")
            .bind(work_id)
            .execute(pool)
            .await
            .unwrap();

        let body = format!(
            "---\ntitle: Intro\nchapter: 1\nstatus: draft\nword_count: 2500\nworld_refs: {world_refs}\n---\nBody text."
        );
        let full_path = workspace_root
            .join("Works")
            .join(work_ref)
            .join("Stories")
            .join("ch01-ch01.md");
        std::fs::create_dir_all(full_path.parent().unwrap()).unwrap();
        std::fs::write(full_path, body).unwrap();
    }

    /// Insert a minimal work row with `current_chapter = 0`.
    async fn insert_test_work(pool: &sqlx::SqlitePool, work_id: &str) {
        // SAFETY: INSERT against works — runtime query.
        sqlx::query(
            "INSERT INTO works (work_id, creator_id, workspace_slug, status, title, \
             long_term_goal, initial_idea, intake_status, inspiration_log, \
             primary_preset_id, schedule_ids, current_chapter, total_planned_chapters, \
             created_at, updated_at) \
             VALUES (?, 'ctr_test', 'default', 'draft', 'Test', 'Goal', 'Idea', \
             'complete', '[]', 'novel-writing', '[]', 0, 3, ?, ?)",
        )
        .bind(work_id)
        .bind("2026-06-15T10:00:00Z")
        .bind("2026-06-15T10:00:00Z")
        .execute(pool)
        .await
        .unwrap();
    }

    /// Read `works.current_chapter` for a work.
    async fn read_current_chapter(pool: &sqlx::SqlitePool, work_id: &str) -> i32 {
        // SAFETY: SELECT against works — runtime query.
        let row: (i32,) = sqlx::query_as("SELECT current_chapter FROM works WHERE work_id = ?")
            .bind(work_id)
            .fetch_one(pool)
            .await
            .unwrap();
        row.0
    }

    /// §4.5.7 #2 — `current_chapter` advances ONLY on transition to `finalized`
    /// and takes the just-finalized chapter number. Non-finalize transitions
    /// (`not_started` → outlined, outlined → draft) do NOT change
    /// `works.current_chapter`.
    #[tokio::test]
    async fn spec_4_5_7_current_chapter_advances_only_on_finalize() {
        let (_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_457_cc").await;

        nexus_local_db::work_chapters::seed_chapters(
            &pool,
            "wrk_457_cc",
            "my-novel",
            3,
            "2026-06-15T10:00:00Z",
        )
        .await
        .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone());

        assert_eq!(
            read_current_chapter(&pool, "wrk_457_cc").await,
            0,
            "initial current_chapter should be 0"
        );

        cap.run(serde_json::json!({
            "work_id": "wrk_457_cc",
            "creator_id": "ctr_test",
            "chapter": 1,
            "volume": 1,
            "from_status": "not_started",
            "to_status": "outlined",
        }))
        .await
        .unwrap();
        assert_eq!(
            read_current_chapter(&pool, "wrk_457_cc").await,
            0,
            "§4.5.2 invariant: not_started→outlined must NOT advance current_chapter"
        );

        cap.run(serde_json::json!({
            "work_id": "wrk_457_cc",
            "creator_id": "ctr_test",
            "chapter": 1,
            "volume": 1,
            "from_status": "outlined",
            "to_status": "draft",
        }))
        .await
        .unwrap();
        assert_eq!(
            read_current_chapter(&pool, "wrk_457_cc").await,
            0,
            "§4.5.2 invariant: outlined→draft must NOT advance current_chapter"
        );

        cap.run(serde_json::json!({
            "work_id": "wrk_457_cc",
            "creator_id": "ctr_test",
            "chapter": 1,
            "volume": 1,
            "from_status": "draft",
            "to_status": "finalized",
            "actual_word_count": 4000,
        }))
        .await
        .unwrap();
        assert_eq!(
            read_current_chapter(&pool, "wrk_457_cc").await,
            1,
            "§4.5.2 invariant: draft→finalized advances current_chapter to 1"
        );

        cap.run(serde_json::json!({
            "work_id": "wrk_457_cc",
            "creator_id": "ctr_test",
            "chapter": 3,
            "volume": 1,
            "from_status": "not_started",
            "to_status": "draft",
        }))
        .await
        .unwrap();
        assert_eq!(
            read_current_chapter(&pool, "wrk_457_cc").await,
            1,
            "§4.5.2 invariant: drafting ch3 must NOT advance current_chapter (only finalize does)"
        );

        cap.run(serde_json::json!({
            "work_id": "wrk_457_cc",
            "creator_id": "ctr_test",
            "chapter": 2,
            "volume": 1,
            "from_status": "not_started",
            "to_status": "finalized",
            "actual_word_count": 3500,
        }))
        .await
        .unwrap();
        assert_eq!(
            read_current_chapter(&pool, "wrk_457_cc").await,
            2,
            "§4.5.2 invariant: finalize ch2 → current_chapter becomes 2 (just-finalized)"
        );
    }

    async fn chapter_status(pool: &sqlx::SqlitePool, work_id: &str) -> String {
        sqlx::query_scalar("SELECT status FROM work_chapters WHERE work_id = ? AND chapter = 1")
            .bind(work_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// §3.5.1.4: an invalid `world_refs` entry blocks the finalize transition.
    #[tokio::test]
    async fn finalize_blocks_invalid_world_refs() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_bad",
            "wld_refs_bad",
            "my-novel",
            r#"["char_missing"]"#,
        )
        .await;

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        let err = cap
            .run(serde_json::json!({
                "work_id": "wrk_refs_bad",
                "chapter": 1,
                "from_status": "draft",
                "to_status": "finalized",
            }))
            .await
            .expect_err("an unknown world_refs entry must block finalize");

        let msg = format!("{err}");
        assert!(
            msg.contains("char_missing"),
            "the refusal names the invalid entry: {msg}"
        );
        assert_eq!(
            chapter_status(&pool, "wrk_refs_bad").await,
            "draft",
            "the transition must not mutate the chapter row"
        );
    }

    /// §3.5.1.4: an unrelated malformed YAML title must not disable the gate.
    #[tokio::test]
    async fn finalize_blocks_invalid_refs_despite_malformed_title() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_title",
            "wld_refs_title",
            "my-novel",
            r#"["char_missing"]"#,
        )
        .await;
        let body_path = dir.path().join("Works/my-novel/Stories/ch01-ch01.md");
        std::fs::write(
            &body_path,
            "---\ntitle: Chapter 1: The Fall\nstatus: draft\nworld_refs: [\"char_missing\"]\n---\nBody",
        )
        .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_title",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .expect_err("invalid world_refs must still block when the title is not strict YAML");

        assert_eq!(chapter_status(&pool, "wrk_refs_title").await, "draft");
    }

    /// A valid root-indented block list must finalize.
    #[tokio::test]
    async fn finalize_accepts_root_indented_world_refs() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_root_indent",
            "wld_refs_root_indent",
            "my-novel",
            "[]",
        )
        .await;
        let body_path = dir.path().join("Works/my-novel/Stories/ch01-ch01.md");
        std::fs::write(
            &body_path,
            "---\nstatus: draft\nworld_refs:\n- char_known\n---\nBody",
        )
        .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_root_indent",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .unwrap();

        assert_eq!(
            chapter_status(&pool, "wrk_refs_root_indent").await,
            "finalized"
        );
    }

    /// A quoted key must not bypass validation.
    #[tokio::test]
    async fn finalize_blocks_invalid_refs_under_quoted_key() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_quoted",
            "wld_refs_quoted",
            "my-novel",
            "[]",
        )
        .await;
        let body_path = dir.path().join("Works/my-novel/Stories/ch01-ch01.md");
        std::fs::write(
            &body_path,
            "---\nstatus: draft\n\"world_refs\": [\"char_missing\"]\n---\nBody",
        )
        .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_quoted",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .expect_err("a quoted world_refs key must not bypass the gate");

        assert_eq!(chapter_status(&pool, "wrk_refs_quoted").await, "draft");
    }

    /// A blank-led frontmatter block must still be validated.
    #[tokio::test]
    async fn finalize_blocks_invalid_refs_after_leading_blank() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_blank",
            "wld_refs_blank",
            "my-novel",
            "[]",
        )
        .await;
        let body_path = dir.path().join("Works/my-novel/Stories/ch01-ch01.md");
        std::fs::write(
            &body_path,
            "\n---\nstatus: draft\nworld_refs: [\"char_missing\"]\n---\nBody",
        )
        .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_blank",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .expect_err("a blank-led frontmatter block must not bypass the gate");

        assert_eq!(chapter_status(&pool, "wrk_refs_blank").await, "draft");
    }

    /// A uniformly indented `world_refs` key must still be validated.
    #[tokio::test]
    async fn finalize_blocks_invalid_refs_under_indented_key() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_indented",
            "wld_refs_indented",
            "my-novel",
            "[]",
        )
        .await;
        let body_path = dir.path().join("Works/my-novel/Stories/ch01-ch01.md");
        std::fs::write(
            &body_path,
            "---\n  status: draft\n  world_refs: [\"char_missing\"]\n---\nBody",
        )
        .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_indented",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .expect_err("an indented world_refs key must not bypass the gate");

        assert_eq!(chapter_status(&pool, "wrk_refs_indented").await, "draft");
    }

    /// §3.5.1.4: empty `world_refs` needs no World/KB resolution.
    #[tokio::test]
    async fn finalize_empty_refs_skips_world_resolution() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_empty",
            "wld_refs_empty",
            "my-novel",
            "[]",
        )
        .await;
        sqlx::query("UPDATE works SET world_id = 'wld_missing' WHERE work_id = 'wrk_refs_empty'")
            .execute(&pool)
            .await
            .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_empty",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .unwrap();

        assert_eq!(chapter_status(&pool, "wrk_refs_empty").await, "finalized");
    }

    /// The old prompt's `wka_<canonical_name>` shape still finalizes.
    #[tokio::test]
    async fn finalize_accepts_legacy_wka_ref() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_legacy_wka",
            "wld_refs_legacy_wka",
            "my-novel",
            r#"["wka_char_known"]"#,
        )
        .await;

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_legacy_wka",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .unwrap();

        assert_eq!(
            chapter_status(&pool, "wrk_refs_legacy_wka").await,
            "finalized"
        );
    }

    /// A valid ref newer than the 500-row admitted listing still resolves.
    #[tokio::test]
    async fn finalize_resolves_ref_beyond_world_listing_window() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_window",
            "wld_refs_window",
            "my-novel",
            r#"["char_newest"]"#,
        )
        .await;

        let store = nexus_local_db::kb_store::SqliteKbStore::new(pool.clone());
        for i in 0..500 {
            let mut kb = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
                "wld_refs_window",
                nexus_contracts::BlockType::Item,
                &format!("item_filler_{i:03}"),
            );
            kb.created_at = format!("2026-01-01T00:{:02}:{:02}Z", i / 60, i % 60);
            store.insert_knowledge_entry(kb).await.unwrap();
        }
        let mut newest = nexus_knowledge::world_kb::knowledge_entry::KnowledgeEntryRecord::new(
            "wld_refs_window",
            nexus_contracts::BlockType::Character,
            "char_newest",
        );
        newest.created_at = "2026-12-01T00:00:00Z".to_string();
        store.insert_knowledge_entry(newest).await.unwrap();

        let selection = admitted_creator_view_scope(&pool, "ctr_test", "wld_refs_window")
            .await
            .unwrap();
        let listed = store
            .list_by_world_admitted("wld_refs_window", false, &selection)
            .await
            .unwrap();
        assert!(
            !listed
                .iter()
                .any(|entry| entry.canonical_name == "char_newest"),
            "the 500-row listing must exclude the newest entry for this regression to mean anything"
        );

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_window",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .unwrap();

        assert_eq!(chapter_status(&pool, "wrk_refs_window").await, "finalized");
    }

    /// §3.5.1.4: `force` overrides blocking finalize findings.
    #[tokio::test]
    async fn finalize_force_overrides_invalid_world_refs() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_force",
            "wld_refs_force",
            "my-novel",
            r#"["char_missing"]"#,
        )
        .await;

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_force",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
            "force": true,
            "reason": "author approved provisional entity",
        }))
        .await
        .unwrap();

        assert_eq!(chapter_status(&pool, "wrk_refs_force").await, "finalized");
    }

    /// §3.5.1.4: a `canonical_name` present under the Work's World passes.
    #[tokio::test]
    async fn finalize_accepts_valid_world_refs() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        seed_world_bound_work(
            &pool,
            dir.path(),
            "wrk_refs_ok",
            "wld_refs_ok",
            "my-novel",
            r#"["char_known"]"#,
        )
        .await;

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_ok",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .unwrap();

        assert_eq!(chapter_status(&pool, "wrk_refs_ok").await, "finalized");
    }

    /// §3.5.1.4: legacy worldless Works warn but do not block finalize.
    #[tokio::test]
    async fn finalize_legacy_worldless_warns_without_blocking() {
        use super::super::work_commit::test_support::RecordingExecutor;

        let dir = tempfile::tempdir().unwrap();
        let (_db_dir, pool) = fresh_pool().await;
        insert_test_work(&pool, "wrk_refs_legacy").await;
        nexus_local_db::work_chapters::seed_chapters(
            &pool,
            "wrk_refs_legacy",
            "my-novel",
            1,
            "2026-06-15T10:00:00Z",
        )
        .await
        .unwrap();
        sqlx::query("UPDATE work_chapters SET status = 'draft' WHERE work_id = 'wrk_refs_legacy'")
            .execute(&pool)
            .await
            .unwrap();
        let body_path = dir.path().join("Works/my-novel/Stories/ch01-ch01.md");
        std::fs::create_dir_all(body_path.parent().unwrap()).unwrap();
        std::fs::write(
            &body_path,
            "---\nstatus: draft\nworld_refs: [\"char_missing\"]\n---\nBody",
        )
        .unwrap();

        let cap = NovelChapterTransition::with_pool(pool.clone())
            .with_workspace_executor(Some(RecordingExecutor::at(dir.path())));
        cap.run(serde_json::json!({
            "work_id": "wrk_refs_legacy",
            "chapter": 1,
            "from_status": "draft",
            "to_status": "finalized",
        }))
        .await
        .unwrap();

        assert_eq!(chapter_status(&pool, "wrk_refs_legacy").await, "finalized");
    }
}
