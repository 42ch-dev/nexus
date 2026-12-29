//! `game_bible.section_status.update` capability.
//!
//! V1.56 P-last R-V155P2-F002 fix-wave: durable `section_status` auto-transition
//! for game-bible `design-writing` preset.
//!
//! Updates the `section_status` field in a game-bible `Design/*.md` file's
//! YAML frontmatter. Validates the transition (draft → reviewed → accepted)
//! and writes through the injected Work artifact port.
//!
//! # Input
//!
//! - `work_ref`: Works directory slug (e.g. `my-game-design`)
//! - `section_path`: relative path under `Design/` (e.g. `overview.md`)
//! - `new_status`: one of `draft`, `reviewed`, `accepted`
//! - `reason` (optional): human-readable reason for the transition
//! - `works_root` (optional): override workspace root (default `Works`)
//!
//! # Transition rules
//!
//! - `draft → reviewed`: initial review pass
//! - `reviewed → accepted`: explicit author accept
//! - No skipping (draft → accepted rejected)
//! - No backwards (accepted → draft rejected)
//! - No self-transition (draft → draft rejected)
//!
//! # Output
//!
//! - `updated`: whether the frontmatter was changed
//! - `new_section_status`: the new status value
//! - `section_path`: the full path to the updated file

use super::novel_scaffold_sanitize::validate_work_ref;
use super::work_commit::{
    commit_work_bytes_with_holder, require_executor, resolve_schedule_holder, resolve_works_dirs,
    TrustedRunIdentity,
};
use crate::{Capability, CapabilityError, WorkspaceExecutor};
use async_trait::async_trait;
use nexus_local_db::work_chapters::{frontmatter_region, FrontmatterRegion};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use tracing::info;

/// Input for `game_bible.section_status.update`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
struct SectionStatusInput {
    work_ref: String,
    section_path: String,
    new_status: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    works_root: Option<String>,
}

/// Output from `game_bible.section_status.update`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct SectionStatusOutput {
    updated: bool,
    new_section_status: String,
    section_path: String,
}

/// Valid transition states.
const VALID_STATUSES: &[&str] = &["draft", "reviewed", "accepted"];

/// Validate that `from → to` is a legal transition.
///
/// V1.67 P2 (R-V160P1-QC1-W001): shared with `script.section_status.update`.
pub(super) fn validate_transition(from: &str, to: &str) -> Result<&'static str, CapabilityError> {
    if !VALID_STATUSES.contains(&from) {
        return Err(CapabilityError::InputInvalid(format!(
            "unknown from_status '{from}'; allowed: draft, reviewed, accepted"
        )));
    }
    if !VALID_STATUSES.contains(&to) {
        return Err(CapabilityError::InputInvalid(format!(
            "unknown new_status '{to}'; allowed: draft, reviewed, accepted"
        )));
    }

    match (from, to) {
        ("draft", "reviewed") => Ok("reviewed"),
        ("reviewed", "accepted") => Ok("accepted"),
        ("draft", "accepted") => Err(CapabilityError::InputInvalid(
            "invalid transition: draft → accepted is not allowed (use draft → reviewed → accepted)"
                .into(),
        )),
        ("accepted", _) => Err(CapabilityError::InputInvalid(format!(
            "invalid transition: cannot change accepted status to '{to}'"
        ))),
        ("reviewed", "draft") => Err(CapabilityError::InputInvalid(
            "invalid transition: reviewed → draft is not allowed".into(),
        )),
        _ if from == to => Err(CapabilityError::InputInvalid(format!(
            "no-op: section_status is already '{to}'"
        ))),
        _ => Err(CapabilityError::InputInvalid(format!(
            "invalid transition: {from} → {to}"
        ))),
    }
}

/// Parse YAML frontmatter from a file's content.
///
/// Returns the frontmatter lines (between `---` delimiters) and the body content.
///
/// V1.67 P2 (R-V160P1-QC1-W001): shared with `script.section_status.update`.
pub fn parse_frontmatter(content: &str) -> Result<(Vec<String>, usize, usize), CapabilityError> {
    match frontmatter_region(content) {
        FrontmatterRegion::Absent => Err(CapabilityError::InputInvalid(
            "section file has no YAML frontmatter (missing opening ---)".into(),
        )),
        FrontmatterRegion::Unclosed { .. } => Err(CapabilityError::InputInvalid(
            "section file has unclosed YAML frontmatter (missing closing ---)".into(),
        )),
        FrontmatterRegion::Closed { header, region, .. } => {
            let fm_lines: Vec<String> = region.lines().map(ToString::to_string).collect();
            let end = header.lines().count() + fm_lines.len();
            Ok((fm_lines, 0, end))
        }
    }
}

fn line_ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Replace a frontmatter field value in the content.
///
/// Uses line-based matching: finds `key:` lines and replaces the value.
/// Preserves all other frontmatter fields and body content.
///
/// V1.67 P2 (R-V160P1-QC1-W001): shared with `script.section_status.update`.
pub(super) fn replace_frontmatter_field(
    content: &str,
    key: &str,
    new_value: &str,
) -> Result<String, CapabilityError> {
    let FrontmatterRegion::Closed {
        header,
        region,
        closing,
        body,
    } = frontmatter_region(content)
    else {
        return Err(CapabilityError::InputInvalid(
            "section file has no closed YAML frontmatter".into(),
        ));
    };

    let mut key_replaced = false;
    let mut updated_region = String::with_capacity(region.len() + new_value.len());
    for line in region.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with(key) {
            if let Some(rest) = trimmed.strip_prefix(key) {
                if rest.starts_with(':') || rest.trim_start().starts_with(':') {
                    updated_region.push_str(key);
                    updated_region.push_str(": ");
                    updated_region.push_str(new_value);
                    updated_region.push_str(line_ending(line));
                    key_replaced = true;
                    continue;
                }
            }
        }
        updated_region.push_str(line);
    }

    if !key_replaced {
        return Err(CapabilityError::InputInvalid(format!(
            "frontmatter field '{key}' not found in file"
        )));
    }

    let now = chrono::Utc::now().to_rfc3339();
    let mut final_region = String::with_capacity(updated_region.len() + now.len());
    for line in updated_region.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("last_updated") {
            if let Some(rest) = trimmed.strip_prefix("last_updated") {
                if rest.starts_with(':') || rest.trim_start().starts_with(':') {
                    final_region.push_str("last_updated: ");
                    final_region.push_str(&now);
                    final_region.push_str(line_ending(line));
                    continue;
                }
            }
        }
        final_region.push_str(line);
    }

    // simplify: `last_updated` is only rewritten when the author already declared it,
    // never inserted, because line-based editing cannot place a new field safely;
    // upgrade: when a full YAML parse layer replaces this line-based pass.
    let mut result = String::with_capacity(content.len() + new_value.len() + now.len());
    result.push_str(header);
    result.push_str(&final_region);
    result.push_str(closing);
    result.push_str(body);
    Ok(result)
}

/// `game_bible.section_status.update` capability.
pub struct GameBibleSectionStatusUpdate {
    works_root: PathBuf,
    executor: Option<Arc<dyn WorkspaceExecutor>>,
}

impl GameBibleSectionStatusUpdate {
    #[must_use]
    pub fn new() -> Self {
        Self {
            works_root: PathBuf::from("Works"),
            executor: None,
        }
    }

    #[must_use]
    pub const fn with_works_root(works_root: PathBuf) -> Self {
        Self {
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

impl Default for GameBibleSectionStatusUpdate {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Capability for GameBibleSectionStatusUpdate {
    fn name(&self) -> &'static str {
        "game_bible.section_status.update"
    }
    fn input_schema(&self) -> &'static str {
        nexus_preset::capability_catalog::GAME_BIBLE_SECTION_STATUS_UPDATE_INPUT_SCHEMA
    }
    fn output_schema(&self) -> &'static str {
        r#"{"type":"object","properties":{"updated":{"type":"boolean"},"new_section_status":{"type":"string"},"section_path":{"type":"string"}},"required":["updated","new_section_status","section_path"],"additionalProperties":false}"#
    }

    async fn run(&self, input: Value) -> Result<Value, CapabilityError> {
        let identity = TrustedRunIdentity::from_input(&input);
        let inp: SectionStatusInput = serde_json::from_value(input).map_err(|e| {
            CapabilityError::InputInvalid(format!("game_bible.section_status.update input: {e}"))
        })?;

        let work_ref = validate_work_ref(&inp.work_ref)?;

        let works_root = inp
            .works_root
            .as_deref()
            .map_or_else(|| self.works_root.clone(), PathBuf::from);
        let executor = require_executor(self.executor.as_ref())?;
        let trusted_holder = resolve_schedule_holder(identity, executor).await;
        let (workspace_root, resolved_works) = resolve_works_dirs(executor, &works_root)?;

        let work_dir = resolved_works.join(&work_ref);
        let design_dir = work_dir.join("Design");
        let section_full_path = design_dir.join(&inp.section_path);

        let design_dir_canonical = std::fs::canonicalize(&design_dir).map_err(|e| {
            CapabilityError::InputInvalid(format!("cannot resolve design dir: {e}"))
        })?;
        let section_canonical = std::fs::canonicalize(&section_full_path).map_err(|_| {
            CapabilityError::InputInvalid(format!(
                "section not found: Design/{} under work '{work_ref}'",
                inp.section_path
            ))
        })?;
        if !section_canonical.starts_with(&design_dir_canonical) {
            return Err(CapabilityError::InputInvalid(format!(
                "section_path '{}' must be within the Design directory",
                inp.section_path
            )));
        }

        info!(
            work_ref = %work_ref,
            section_path = %inp.section_path,
            new_status = %inp.new_status,
            reason = ?inp.reason,
            "game_bible.section_status.update: start"
        );

        let content = std::fs::read_to_string(&section_canonical).map_err(|e| {
            CapabilityError::Internal(format!(
                "read section file {}: {e}",
                section_full_path.display()
            ))
        })?;

        let current_status = extract_frontmatter_field(&content, "section_status")?;

        validate_transition(&current_status, &inp.new_status)?;

        let updated_content =
            replace_frontmatter_field(&content, "section_status", &inp.new_status)?;

        let work_dir_canonical = design_dir_canonical
            .parent()
            .ok_or_else(|| CapabilityError::Internal(format!("missing work dir for {work_ref}")))?;
        let rel_child = section_canonical
            .strip_prefix(work_dir_canonical)
            .map_err(|_| {
                CapabilityError::InputInvalid(format!(
                    "section_path '{}' must be within the Design directory",
                    inp.section_path
                ))
            })?;
        let executor = require_executor(self.executor.as_ref())?;
        commit_work_bytes_with_holder(
            executor,
            &workspace_root,
            &work_ref,
            rel_child,
            &updated_content,
            trusted_holder.as_deref(),
        )
        .await?;

        info!(
            work_ref = %work_ref,
            section_path = %inp.section_path,
            from = %current_status,
            to = %inp.new_status,
            "game_bible.section_status.update: done"
        );

        let output = SectionStatusOutput {
            updated: true,
            new_section_status: inp.new_status,
            section_path: section_canonical.display().to_string(),
        };

        serde_json::to_value(output).map_err(|e| {
            CapabilityError::Internal(format!("game_bible.section_status.update output: {e}"))
        })
    }
}

/// Extract a frontmatter field value from YAML frontmatter content.
///
/// V1.67 P2 (R-V160P1-QC1-W001): shared with `script.section_status.update`.
pub(super) fn extract_frontmatter_field(
    content: &str,
    key: &str,
) -> Result<String, CapabilityError> {
    let parsed = parse_frontmatter(content)?;
    let fm_lines = parsed.0;

    for line in &fm_lines {
        let trimmed = line.trim();
        if trimmed.starts_with(key) {
            if let Some(rest) = trimmed.strip_prefix(key) {
                let rest = rest.trim_start();
                if let Some(stripped) = rest.strip_prefix(':') {
                    let value = stripped.trim().to_string();
                    if value.is_empty() {
                        return Err(CapabilityError::InputInvalid(format!(
                            "frontmatter field '{key}' has empty value"
                        )));
                    }
                    return Ok(value);
                }
            }
        }
    }

    Err(CapabilityError::InputInvalid(format!(
        "frontmatter field '{key}' not found"
    )))
}

#[cfg(test)]
mod tests {
    use super::super::work_commit::test_support::RecordingExecutor;
    use super::*;

    fn test_executor(works_root: &std::path::Path) -> Arc<dyn WorkspaceExecutor> {
        RecordingExecutor::at(works_root.parent().expect("works root has a parent"))
    }

    #[test]
    fn transition_draft_to_reviewed_valid() {
        assert!(validate_transition("draft", "reviewed").is_ok());
    }

    #[test]
    fn transition_reviewed_to_accepted_valid() {
        assert!(validate_transition("reviewed", "accepted").is_ok());
    }

    #[test]
    fn transition_draft_to_accepted_rejected() {
        let err = validate_transition("draft", "accepted").unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("draft → accepted is not allowed"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn transition_accepted_to_draft_rejected() {
        let err = validate_transition("accepted", "draft").unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("cannot change accepted status"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn transition_accepted_to_reviewed_rejected() {
        let err = validate_transition("accepted", "reviewed").unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("cannot change accepted status"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn transition_reviewed_to_draft_rejected() {
        let err = validate_transition("reviewed", "draft").unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("reviewed → draft is not allowed"));
    }

    #[test]
    fn transition_same_status_rejected() {
        let err = validate_transition("draft", "draft").unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("already 'draft'"), "unexpected: {msg}");
    }

    #[test]
    fn transition_unknown_from_status_rejected() {
        assert!(validate_transition("bogus", "draft").is_err());
    }

    #[test]
    fn transition_unknown_to_status_rejected() {
        assert!(validate_transition("draft", "bogus").is_err());
    }

    #[test]
    fn extract_section_status_draft() {
        let content = "---\nsection_status: draft\nsection_weight: critical\n---\n\n# Overview\n";
        let status = extract_frontmatter_field(content, "section_status").unwrap();
        assert_eq!(status, "draft");
    }

    #[test]
    fn extract_section_status_accepted() {
        let content = "---\nsection_status: accepted\n---\n# Done\n";
        let status = extract_frontmatter_field(content, "section_status").unwrap();
        assert_eq!(status, "accepted");
    }

    #[test]
    fn extract_section_status_missing_returns_error() {
        let content = "---\nsection_weight: critical\n---\n# No status\n";
        assert!(extract_frontmatter_field(content, "section_status").is_err());
    }

    #[test]
    fn extract_from_no_frontmatter_returns_error() {
        let content = "# No frontmatter\n";
        assert!(extract_frontmatter_field(content, "section_status").is_err());
    }

    #[test]
    fn replace_section_status_draft_to_reviewed() {
        let content = "---\nsection_status: draft\nsection_weight: critical\n---\n\n# Overview\n";
        let updated = replace_frontmatter_field(content, "section_status", "reviewed").unwrap();
        assert!(updated.contains("section_status: reviewed"));
        assert!(updated.contains("section_weight: critical"));
        assert!(updated.contains("# Overview"));
        assert!(!updated.contains("section_status: draft"));
    }

    #[test]
    fn replace_preserves_other_fields() {
        let content = "---\nsection_status: draft\nsection_weight: important\nlast_updated: 2026-01-01T00:00:00Z\n---\n# Characters\n";
        let updated = replace_frontmatter_field(content, "section_status", "accepted").unwrap();
        assert!(updated.contains("section_status: accepted"));
        assert!(updated.contains("section_weight: important"));
        assert!(updated.contains("last_updated: "));
    }

    #[test]
    fn block_scalar_delimiter_does_not_close_frontmatter() {
        let content = "---\nnotes: |\n  ---\n  scene break\nsection_status: draft\nsection_weight: critical\n---\n# Overview\n";
        assert_eq!(
            extract_frontmatter_field(content, "section_status").unwrap(),
            "draft"
        );

        let updated = replace_frontmatter_field(content, "section_status", "reviewed").unwrap();
        assert!(updated.contains("section_status: reviewed"), "{updated}");
        assert!(updated.contains("section_weight: critical"), "{updated}");
        assert!(
            updated.contains("  ---"),
            "block content must survive: {updated}"
        );
        assert!(updated.contains("# Overview"), "{updated}");
        assert_eq!(
            updated.lines().filter(|line| *line == "---").count(),
            2,
            "{updated}"
        );
    }

    #[test]
    fn near_miss_delimiter_does_not_close_frontmatter() {
        let content = "---\ntitle: T\n---foo\nsection_status: draft\n---\n# Overview\n";
        assert_eq!(
            extract_frontmatter_field(content, "section_status").unwrap(),
            "draft"
        );
        let updated = replace_frontmatter_field(content, "section_status", "reviewed").unwrap();
        assert!(updated.contains("---foo"), "{updated}");
        assert!(updated.contains("section_status: reviewed"), "{updated}");
    }

    #[test]
    fn replace_non_existent_field_errors() {
        let content = "---\n---\n# Empty\n";
        assert!(replace_frontmatter_field(content, "section_status", "reviewed").is_err());
    }

    #[test]
    fn capability_name_matches() {
        let cap = GameBibleSectionStatusUpdate::new();
        assert_eq!(cap.name(), "game_bible.section_status.update");
    }

    #[tokio::test]
    async fn run_updates_section_status_draft_to_reviewed() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let work_dir = works_root.join("my-design");
        let design_dir = work_dir.join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        let section_path = design_dir.join("overview.md");
        std::fs::write(
            &section_path,
            "---\nsection_status: draft\nsection_weight: critical\n---\n\n# Overview\n",
        )
        .expect("write");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone())
            .with_workspace_executor(Some(test_executor(&works_root)));

        let input = serde_json::json!({
            "work_ref": "my-design",
            "section_path": "overview.md",
            "new_status": "reviewed",
            "reason": "review passed",
            "works_root": works_root.to_str().unwrap()
        });

        let output = cap.run(input).await.expect("run");
        assert_eq!(output["updated"], true);
        assert_eq!(output["new_section_status"], "reviewed");

        let updated_content = std::fs::read_to_string(&section_path).unwrap();
        assert!(updated_content.contains("section_status: reviewed"));
        assert!(!updated_content.contains("section_status: draft"));
    }

    #[tokio::test]
    async fn run_rejects_draft_to_accepted() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let work_dir = works_root.join("my-design");
        let design_dir = work_dir.join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        std::fs::write(
            design_dir.join("overview.md"),
            "---\nsection_status: draft\n---\n# Overview\n",
        )
        .expect("write");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone())
            .with_workspace_executor(Some(test_executor(&works_root)));

        let input = serde_json::json!({
            "work_ref": "my-design",
            "section_path": "overview.md",
            "new_status": "accepted",
            "works_root": works_root.to_str().unwrap()
        });

        let err = cap.run(input).await.unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("draft → accepted is not allowed"),
            "unexpected: {msg}"
        );
    }

    #[tokio::test]
    async fn run_rejects_accepted_to_draft() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let work_dir = works_root.join("my-design");
        let design_dir = work_dir.join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        std::fs::write(
            design_dir.join("overview.md"),
            "---\nsection_status: accepted\n---\n# Overview\n",
        )
        .expect("write");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone())
            .with_workspace_executor(Some(test_executor(&works_root)));

        let input = serde_json::json!({
            "work_ref": "my-design",
            "section_path": "overview.md",
            "new_status": "draft",
            "works_root": works_root.to_str().unwrap()
        });

        let err = cap.run(input).await.unwrap_err();
        let msg = format!("{err}");
        assert!(
            msg.contains("cannot change accepted status"),
            "unexpected: {msg}"
        );
    }

    #[tokio::test]
    async fn run_rejects_section_not_found() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let work_dir = works_root.join("my-design");
        std::fs::create_dir_all(work_dir.join("Design")).expect("mkdir");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone())
            .with_workspace_executor(Some(test_executor(&works_root)));

        let input = serde_json::json!({
            "work_ref": "my-design",
            "section_path": "nonexistent.md",
            "new_status": "reviewed",
            "works_root": works_root.to_str().unwrap()
        });

        let err = cap.run(input).await.unwrap_err();
        let msg = format!("{err}");
        assert!(msg.contains("section not found"), "unexpected: {msg}");
    }

    #[tokio::test]
    async fn run_preserves_other_frontmatter_fields() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let work_dir = works_root.join("my-design");
        let design_dir = work_dir.join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        let section_path = design_dir.join("pillars.md");
        std::fs::write(
            &section_path,
            "---\nsection_status: draft\nsection_weight: critical\nlast_updated: 2026-01-01T00:00:00Z\n---\n\n# Pillars\n",
        )
        .expect("write");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone())
            .with_workspace_executor(Some(test_executor(&works_root)));

        let input = serde_json::json!({
            "work_ref": "my-design",
            "section_path": "pillars.md",
            "new_status": "reviewed",
            "works_root": works_root.to_str().unwrap()
        });

        let output = cap.run(input).await.expect("run");
        assert_eq!(output["updated"], true);

        let updated = std::fs::read_to_string(&section_path).unwrap();
        assert!(updated.contains("section_status: reviewed"));
        assert!(updated.contains("section_weight: critical"));
        assert!(updated.contains("last_updated: "));
        assert!(updated.contains("# Pillars"));
    }

    #[tokio::test]
    async fn run_atomic_write_no_temp_file_left() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let work_dir = works_root.join("my-design");
        let design_dir = work_dir.join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        let section_path = design_dir.join("overview.md");
        std::fs::write(
            &section_path,
            "---\nsection_status: draft\n---\n# Overview\n",
        )
        .expect("write");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone())
            .with_workspace_executor(Some(test_executor(&works_root)));

        let input = serde_json::json!({
            "work_ref": "my-design",
            "section_path": "overview.md",
            "new_status": "reviewed",
            "works_root": works_root.to_str().unwrap()
        });

        cap.run(input).await.expect("run");

        assert!(!section_path.with_extension("tmp").exists());
        assert!(section_path.exists());
    }

    #[tokio::test]
    async fn run_leaves_section_untouched_when_port_refuses() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let design_dir = works_root.join("my-design").join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        let section_path = design_dir.join("overview.md");
        let original = "---\nsection_status: draft\n---\n# Overview\n";
        std::fs::write(&section_path, original).expect("write");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone())
            .with_workspace_executor(Some(RecordingExecutor::refusing_at(
                tmp.path(),
                "Design/overview.md",
            )));

        let err = cap
            .run(serde_json::json!({
                "work_ref": "my-design",
                "section_path": "overview.md",
                "new_status": "reviewed",
            }))
            .await
            .expect_err("missing work row must refuse the write");
        assert!(
            matches!(err, CapabilityError::Forbidden(_)),
            "expected the port refusal to propagate, got: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&section_path).unwrap(),
            original,
            "a refused commit must not touch the section bytes"
        );
    }

    #[tokio::test]
    async fn run_refuses_without_workspace_executor() {
        use tempfile::TempDir;
        let tmp = TempDir::new().expect("tmpdir");
        let works_root = tmp.path().join("Works");
        let design_dir = works_root.join("my-design").join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        std::fs::write(
            design_dir.join("overview.md"),
            "---\nsection_status: draft\n---\n# Overview\n",
        )
        .expect("write");

        let cap = GameBibleSectionStatusUpdate::with_works_root(works_root.clone());
        let err = cap
            .run(serde_json::json!({
                "work_ref": "my-design",
                "section_path": "overview.md",
                "new_status": "reviewed",
            }))
            .await
            .expect_err("a Work byte write without the port must refuse");
        assert!(
            matches!(err, CapabilityError::WorkerUnavailable),
            "expected WorkerUnavailable, got: {err}"
        );
    }

    /// QC1-001 / QC2-F001 for this writer: with the DEFAULT relative `Works`
    /// root the read, the canonical guard and the port commit must all address
    /// the executor's workspace. The process cwd (the crate checkout) is not
    /// that workspace, so a cwd-relative resolution fails to find the section.
    #[tokio::test]
    async fn run_resolves_the_section_through_the_executor_root_not_the_cwd() {
        use tempfile::TempDir;

        let workspace = TempDir::new().expect("workspace");
        let design_dir = workspace
            .path()
            .join("Works")
            .join("cwd-design")
            .join("Design");
        std::fs::create_dir_all(&design_dir).expect("mkdir");
        let section_path = design_dir.join("overview.md");
        std::fs::write(
            &section_path,
            "---\nsection_status: draft\n---\n# Overview\n",
        )
        .expect("write");

        let executor = RecordingExecutor::at(workspace.path());
        let cap =
            GameBibleSectionStatusUpdate::new().with_workspace_executor(Some(executor.clone()));

        cap.run(serde_json::json!({
            "work_ref": "cwd-design",
            "section_path": "overview.md",
            "new_status": "reviewed",
        }))
        .await
        .expect("the writer must resolve `Works` from the executor");

        assert!(
            std::fs::read_to_string(&section_path)
                .expect("section read back")
                .contains("section_status: reviewed"),
            "the canonical section file carries the update"
        );
        let commits = executor.commits();
        assert_eq!(
            commits[0].workspace_root,
            workspace.path().to_string_lossy(),
            "the port input must name the executor's workspace root"
        );
        assert_eq!(commits[0].rel_child, "Design/overview.md");
    }
}
