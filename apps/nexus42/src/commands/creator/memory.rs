//! Memory management commands.
//!
//! Long-term memory CRUD, the SOUL-independent review pipeline, and fragment
//! management. Every leaf is a typed `CoreService` client since NXM-6: no
//! command opens a legacy memory file.

use crate::config::CliConfig;
use crate::core::{
    finish_direct, map_core_error, open_direct_core, with_direct_core, with_read_only_core,
};
use crate::errors::{CliError, Result};
use clap::Subcommand;
use nexus_contracts::daemon_api::memory::create_pending_review_request::CreatePendingReviewRequest;
use nexus_contracts::daemon_api::memory::create_pending_review_response::CreatePendingReviewResponse;
use nexus_contracts::daemon_api::memory::{ReviewRequest, ReviewResponse};
use nexus_core::{CoreService, MemoryRevision, Principal, RetainedRecord};
use nexus_creator_memory::long_term_memory::slug_is_safe;
use nexus_creator_memory::memory_item::MemoryKind;
use nexus_creator_memory::workflows::{lint_memory_write, WriteLintReport, WRITE_LINT_FAILED};
use std::io::Write;
use std::str::FromStr;

#[derive(Debug, Subcommand)]
pub enum MemoryCommand {
    /// List all long-term memories for current creator
    List,

    /// Run deterministic Write Lint locally without touching the database
    Lint {
        /// Content text to lint
        #[arg(long)]
        content: String,

        /// Emit machine-readable JSON (`WriteLintReport`) instead of human text
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Create a new long-term memory
    Create {
        /// Memory slug (filename, path-safe)
        slug: String,

        /// Memory kind (`story_summary`, `research_material`, etc.)
        #[arg(long, default_value = "custom")]
        kind: String,

        /// Initial content (if empty, opens editor)
        #[arg(long)]
        content: Option<String>,

        /// Validate and run Write Lint without writing or opening the database
        #[arg(long, default_value_t = false)]
        dry_run: bool,

        /// Emit machine-readable JSON (`WriteLintReport`) when used with `--dry-run`
        #[arg(long, requires = "dry_run")]
        json: bool,
    },

    /// Show a specific memory
    Show { slug: String },

    /// Edit an existing memory (opens in editor)
    Edit { slug: String },

    /// Delete a memory
    Delete {
        slug: String,

        /// Skip confirmation
        #[arg(long)]
        force: bool,
    },

    /// Trigger review of pending queue (drains while `has_more`; cap 100 calls)
    Review {
        /// Emit machine-readable JSON (cumulative drain report) instead of
        /// human text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// List memory fragments
    Fragments {
        /// Emit machine-readable JSON (the `ListMemoryFragmentsResponse`
        /// DTO verbatim) instead of human text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// List pending review entries for current creator
    PendingList {
        /// Emit machine-readable JSON (the `ListPendingReviewsResponse`
        /// DTO verbatim) instead of human text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Pending-review queue operations
    Pending {
        #[command(subcommand)]
        command: PendingCommand,
    },

    /// Show details of a pending review entry
    PendingShow {
        /// Pending review ID to show
        pending_id: String,
        /// Emit machine-readable JSON (the `PendingReviewInfo` DTO
        /// verbatim) instead of human text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Dismiss a pending review entry without promoting
    PendingDismiss {
        /// Pending review ID to dismiss
        pending_id: String,
        /// Emit machine-readable JSON (the `DeletePendingReviewResponse`
        /// DTO verbatim) instead of human text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },

    /// Capture a session digest into the pending-review queue
    Capture {
        /// Pending review ID for the captured digest
        #[arg(long)]
        pending_id: String,

        /// Session that produced the digest
        #[arg(long)]
        session_id: String,

        /// World the session ran in (provenance context)
        #[arg(long)]
        world_id: Option<String>,

        /// Task kind heuristic (`brainstorm`, `outline`, `chapter`, `research`,
        /// `unknown`)
        #[arg(long)]
        task_kind: Option<String>,

        /// Raw digest extracted from the session
        #[arg(long)]
        digest: String,

        /// Capture timestamp (RFC 3339; defaults to the current time)
        #[arg(long)]
        created_at: Option<String>,

        /// Validate and run Write Lint without writing or opening the database
        #[arg(long, default_value_t = false)]
        dry_run: bool,

        /// Emit machine-readable JSON (the `CreatePendingReviewResponse`
        /// DTO verbatim, or `WriteLintReport` with `--dry-run`) instead of
        /// human text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

/// `creator memory pending` subcommands (AR-86).
#[derive(Debug, Subcommand)]
pub enum PendingCommand {
    /// Count pending review entries for current creator
    Count {
        /// Emit machine-readable JSON (the `CountPendingReviewsResponse`
        /// DTO verbatim) instead of human text.
        #[arg(long, default_value_t = false)]
        json: bool,
    },
}

/// Run memory command.
///
/// The local CRUD and SOUL leaves are provider clients: each opens the shared
/// direct-core seam, calls one typed `CoreService` operation and prints its
/// rendered outcome only after the writer was released.
///
/// # Errors
///
/// Returns an error if:
/// - No active creator is set
/// - The mapped core refusal (admission, `[not_found]` / `[forbidden]`,
///   storage) reaches the leaf
pub async fn run(command: MemoryCommand, config: &CliConfig) -> Result<()> {
    match command {
        MemoryCommand::Lint { content, json } => {
            let (report, output) = render_lint_check(&content, json);
            println!("{output}");
            finish_lint_report(&report)
        }
        MemoryCommand::Create {
            slug,
            kind,
            content,
            dry_run: true,
            json,
        } => {
            validate_create_metadata(&slug, &kind)?;
            let body = match content {
                Some(body) => body,
                None => open_editor_temp("Memory content", "")?,
            };
            let (report, output) = render_lint_check(&body, json);
            println!("{output}");
            finish_lint_report(&report)
        }
        MemoryCommand::Capture {
            pending_id,
            session_id,
            world_id,
            task_kind,
            digest,
            dry_run: true,
            json,
            ..
        } => {
            let report = nexus_core::preview_capture_pending_review(
                &pending_id,
                &session_id,
                &digest,
                task_kind.as_deref(),
                world_id.as_deref(),
            )
            .map_err(map_core_error)?;
            let output = format_lint_report(&report, json);
            println!("{output}");
            finish_lint_report(&report)
        }
        other => {
            let creator_id = config.active_creator_id.as_deref().ok_or_else(|| {
                crate::errors::CliError::Other(
                    "No active creator set. Run `nexus42 system identity use <id>` first."
                        .to_string(),
                )
            })?;

            match other {
                MemoryCommand::List => list(config, creator_id).await,
                MemoryCommand::Create {
                    slug,
                    kind,
                    content,
                    dry_run: false,
                    ..
                } => create(config, creator_id, &slug, &kind, content).await,
                MemoryCommand::Show { slug } => show(config, creator_id, &slug).await,
                MemoryCommand::Edit { slug } => edit(config, creator_id, &slug).await,
                MemoryCommand::Delete { slug, force } => {
                    delete(config, creator_id, &slug, force).await
                }
                direct => run_direct(direct, config, creator_id).await,
            }
        }
    }
}

fn format_lint_report(report: &WriteLintReport, json: bool) -> String {
    if json {
        serde_json::to_string_pretty(report)
            .unwrap_or_else(|_| format!("{{\"ok\":{},\"violations\":[]}}", report.ok))
    } else if report.ok {
        "ok".to_owned()
    } else {
        report
            .violations
            .iter()
            .map(|v| format!("[{}] {}: {} ({})", v.field, v.rule, v.message, v.hint))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn render_lint_check(content: &str, json: bool) -> (WriteLintReport, String) {
    let report = lint_memory_write(&serde_json::json!({ "text": content }), None);
    let output = format_lint_report(&report, json);
    (report, output)
}

fn finish_lint_report(report: &WriteLintReport) -> Result<()> {
    if report.ok {
        Ok(())
    } else {
        Err(CliError::Other(format!(
            "{WRITE_LINT_FAILED}: {} violation(s)",
            report.violations.len()
        )))
    }
}

fn validate_create_metadata(slug: &str, kind: &str) -> Result<()> {
    if !slug_is_safe(slug) {
        return Err(CliError::Other(format!(
            "Invalid slug '{slug}': must not contain '..', '/', '\\\\', or control characters."
        )));
    }
    if MemoryKind::from_str(kind).is_err() {
        return Err(CliError::Other(format!(
            "Invalid memory kind '{kind}'. Valid kinds: {}",
            MemoryKind::all_as_strings().join(", ")
        )));
    }
    Ok(())
}

/// Run one leaf on the shared direct-core seam and print its rendered outcome.
///
/// One `CoreService` call per leaf over the raw user home; the writer is
/// released by [`finish_direct`] before a line is printed, so no command
/// reports an outcome its core could not settle — on success and on refusal
/// alike.
///
/// # Errors
///
/// Returns the mapped core refusal (admission, `[not_found]` / `[forbidden]`,
/// storage) and any cleanup refusal from [`finish_direct`].
async fn run_direct(command: MemoryCommand, config: &CliConfig, creator_id: &str) -> Result<()> {
    let core = open_direct_core(config).await?;
    let outcome = async {
        let principal = core.active_principal().await.map_err(map_core_error)?;
        match command {
            MemoryCommand::Review { json } => review(&core, &principal, creator_id, json).await,
            MemoryCommand::Fragments { json } => fragments(&core, &principal, json).await,
            MemoryCommand::PendingList { json } => {
                pending_list(&core, &principal, creator_id, json).await
            }
            MemoryCommand::Pending { command } => match command {
                PendingCommand::Count { json } => {
                    pending_count(&core, &principal, creator_id, json).await
                }
            },
            MemoryCommand::PendingShow { pending_id, json } => {
                pending_show(&core, &principal, creator_id, &pending_id, json).await
            }
            MemoryCommand::PendingDismiss { pending_id, json } => {
                pending_dismiss(&core, &principal, &pending_id, json).await
            }
            MemoryCommand::Capture {
                pending_id,
                session_id,
                world_id,
                task_kind,
                digest,
                created_at,
                dry_run: _,
                json,
            } => {
                capture(
                    &core,
                    &principal,
                    creator_id,
                    CreatePendingReviewRequest {
                        pending_id,
                        session_id,
                        creator_id: creator_id.to_string(),
                        world_id,
                        task_kind,
                        raw_digest: digest,
                        created_at,
                    },
                    json,
                )
                .await
            }
            MemoryCommand::List
            | MemoryCommand::Lint { .. }
            | MemoryCommand::Create { .. }
            | MemoryCommand::Show { .. }
            | MemoryCommand::Edit { .. }
            | MemoryCommand::Delete { .. } => {
                unreachable!("the crud and lint leaves are routed before the direct core opens")
            }
        }
    }
    .await;
    let text = finish_direct(&core, outcome).await?;
    if !text.is_empty() {
        println!("{text}");
    }
    Ok(())
}

/// One authored long-term memory as the CLI renders it.
///
/// The display identity rides in the record's `nexus_legacy` block — the shape
/// the provider bridge projects and every write in this family stores — so a
/// rendered row reads the same before and after P5's migration.
struct MemoryLine {
    slug: String,
    kind: String,
    memory_id: String,
    updated_at: String,
    source_session_ids: Vec<String>,
    body: String,
}

impl MemoryLine {
    fn from_record(record: &RetainedRecord) -> Option<Self> {
        let RetainedRecord::LiveRecord(live) = record else {
            return None;
        };
        let legacy = live
            .content
            .structured
            .as_ref()
            .and_then(|structured| structured.get("nexus_legacy"));
        Some(Self {
            slug: legacy
                .and_then(|legacy| legacy["slug"].as_str())?
                .to_string(),
            kind: legacy
                .and_then(|legacy| legacy["memory_kind"].as_str())
                .unwrap_or_else(|| memory_kind_label(live.kind.as_str()))
                .to_string(),
            memory_id: legacy
                .and_then(|legacy| legacy["memory_id"].as_str())
                .map_or_else(|| live.record_id.as_str().to_string(), ToString::to_string),
            updated_at: legacy
                .and_then(|legacy| legacy["updated_at"].as_str())
                .map_or_else(|| live.updated_at.to_rfc3339(), ToString::to_string),
            source_session_ids: legacy
                .and_then(|legacy| legacy["source_session_ids"].as_array())
                .map_or_default(|ids| {
                    ids.iter()
                        .filter_map(|id| id.as_str().map(str::to_string))
                        .collect()
                }),
            body: live.content.text.clone(),
        })
    }
}

/// The authored kind one record renders with: the `nexus.<MemoryKind>` namespace
/// is transport (D-7), so a namespaced kind renders as its bare value. The
/// stage-0 filter reads the same normalization.
pub(crate) fn memory_kind_label(kind: &str) -> &str {
    kind.strip_prefix("nexus.").unwrap_or(kind)
}

/// The retained "no such memory" refusal for one authored slug.
fn memory_not_found(creator_id: &str, slug: &str) -> CliError {
    CliError::Other(format!(
        "Memory '{slug}' not found for creator '{creator_id}'."
    ))
}

/// The authored `(memory_id, kind)` of one Creator record, for the leaves that
/// report the identity they just wrote.
pub(crate) fn memory_identity(record: &RetainedRecord) -> Option<(String, String)> {
    MemoryLine::from_record(record).map(|row| (row.memory_id, row.kind))
}

fn render_memory_list(creator_id: &str, records: &[RetainedRecord]) -> String {
    let rows: Vec<MemoryLine> = records.iter().filter_map(MemoryLine::from_record).collect();
    if rows.is_empty() {
        return format!("No long-term memories for creator '{creator_id}'.");
    }
    let mut lines = vec![
        format!("Long-term memories for creator '{creator_id}':\n"),
        format!("{:<30} {:<20} UPDATED_AT", "SLUG", "KIND"),
        "-".repeat(80),
    ];
    for row in &rows {
        lines.push(format!(
            "{:<30} {:<20} {}",
            row.slug, row.kind, row.updated_at
        ));
    }
    lines.push(format!("\n{} memories", rows.len()));
    lines.join("\n")
}

async fn list(config: &CliConfig, creator_id: &str) -> Result<()> {
    let text = with_read_only_core(config, async |core, principal| {
        let records = core
            .list_creator_memories(principal)
            .await
            .map_err(map_core_error)?;
        Ok(render_memory_list(creator_id, &records))
    })
    .await?;
    println!("{text}");
    Ok(())
}

async fn create(
    config: &CliConfig,
    creator_id: &str,
    slug: &str,
    kind: &str,
    content: Option<String>,
) -> Result<()> {
    validate_create_metadata(slug, kind)?;
    let body = match content {
        Some(body) => body,
        None => open_editor_temp("Memory content", "")?,
    };

    let text = with_direct_core(config, async |core, principal| {
        if !core
            .create_creator_memory(principal, slug, kind, &body)
            .await
            .map_err(map_core_error)?
        {
            return Err(CliError::Other(format!(
                "Memory '{slug}' already exists for creator '{creator_id}'. Use `memory edit {slug}` to modify it."
            )));
        }
        Ok(format!(
            "Memory '{slug}' created for creator '{creator_id}'.\n  Kind: {kind}"
        ))
    })
    .await?;
    println!("{text}");
    Ok(())
}

async fn show(config: &CliConfig, creator_id: &str, slug: &str) -> Result<()> {
    let text = with_read_only_core(config, async |core, principal| {
        let record = core
            .get_creator_memory(principal, slug)
            .await
            .map_err(map_core_error)?
            .ok_or_else(|| memory_not_found(creator_id, slug))?;
        Ok(render_memory(&record))
    })
    .await?;
    println!("{text}");
    Ok(())
}

/// Render the `creator memory show` output for one record.
fn render_memory(record: &RetainedRecord) -> String {
    let Some(row) = MemoryLine::from_record(record) else {
        return String::new();
    };
    let mut lines = vec![
        format!("slug: {}", row.slug),
        format!("memory_id: {}", row.memory_id),
        format!("memory_kind: {}", row.kind),
        format!("updated_at: {}", row.updated_at),
    ];
    if !row.source_session_ids.is_empty() {
        lines.push(format!(
            "source_sessions: {}",
            row.source_session_ids.join(", ")
        ));
    }
    lines.push(String::new());
    lines.push(row.body);
    lines.join("\n")
}

/// The identity and revision to carry from a read into a guarded write
/// (NXM-6 fix round 1, finding F3).
fn memory_revision(record: &RetainedRecord) -> Option<MemoryRevision> {
    let RetainedRecord::LiveRecord(live) = record else {
        return None;
    };
    Some(MemoryRevision {
        record_id: live.record_id.as_str().to_string(),
        revision: live.revision.get(),
    })
}

async fn edit(config: &CliConfig, creator_id: &str, slug: &str) -> Result<()> {
    let (revision, current) = with_read_only_core(config, async |core, principal| {
        let record = core
            .get_creator_memory(principal, slug)
            .await
            .map_err(map_core_error)?
            .ok_or_else(|| memory_not_found(creator_id, slug))?;
        let revision =
            memory_revision(&record).ok_or_else(|| memory_not_found(creator_id, slug))?;
        Ok((
            revision,
            MemoryLine::from_record(&record).map_or_else(String::new, |row| row.body),
        ))
    })
    .await?;
    let body = open_editor_temp("Memory content", &current)?;

    let text = with_direct_core(config, async |core, principal| {
        if !core
            .update_creator_memory(principal, slug, &body, Some(&revision))
            .await
            .map_err(map_core_error)?
        {
            return Err(memory_not_found(creator_id, slug));
        }
        Ok(format!("Memory '{slug}' updated."))
    })
    .await?;
    println!("{text}");
    Ok(())
}

async fn delete(config: &CliConfig, creator_id: &str, slug: &str, force: bool) -> Result<()> {
    let revision = with_read_only_core(config, async |core, principal| {
        let record = core
            .get_creator_memory(principal, slug)
            .await
            .map_err(map_core_error)?
            .ok_or_else(|| memory_not_found(creator_id, slug))?;
        memory_revision(&record).ok_or_else(|| memory_not_found(creator_id, slug))
    })
    .await?;
    if !force && !confirm_delete(creator_id, slug)? {
        return Ok(());
    }
    let text = with_direct_core(config, async |core, principal| {
        let target = core
            .get_creator_memory(principal, slug)
            .await
            .map_err(map_core_error)?
            .ok_or_else(|| memory_not_found(creator_id, slug))?;
        if memory_revision(&target).as_ref() != Some(&revision) {
            return Err(CliError::Other(format!(
                "Memory '{slug}' changed while the deletion was confirmed. Re-run `memory delete {slug}`."
            )));
        }
        if !core
            .delete_creator_memory(principal, slug)
            .await
            .map_err(map_core_error)?
        {
            return Err(memory_not_found(creator_id, slug));
        }
        Ok(format!("Memory '{slug}' deleted."))
    })
    .await?;
    println!("{text}");
    Ok(())
}

/// `[y/N]` confirmation for one deletion: an empty answer cancels (S-005).
fn confirm_delete(creator_id: &str, slug: &str) -> Result<bool> {
    println!("Delete memory '{slug}' for creator '{creator_id}'? [y/N]");
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let trimmed = input.trim();
    if trimmed.is_empty() {
        println!("Aborted (empty input).");
        return Ok(false);
    }
    if !trimmed.eq_ignore_ascii_case("y") && !trimmed.eq_ignore_ascii_case("yes") {
        println!("Aborted.");
        return Ok(false);
    }
    Ok(true)
}

/// `creator memory capture` — record one session digest in the Creator's
/// pending-review queue through the typed capture capability (NXM-16).
///
/// Explicit capture only: the Host's automatic `remember` stays refused (D-4),
/// and the captured row is the provider candidate the review family consumes.
async fn capture(
    core: &CoreService,
    principal: &Principal,
    creator_id: &str,
    request: CreatePendingReviewRequest,
    json: bool,
) -> Result<String> {
    let response: CreatePendingReviewResponse = core
        .create_pending_review(principal, request)
        .await
        .map_err(map_core_error)?;
    if json {
        return Ok(serde_json::to_string_pretty(&response)?);
    }
    Ok(format!(
        "Captured pending review:\n  pending_id: {}\n  creator_id: {creator_id}",
        response.pending_id
    ))
}

/// Page size for the memory list/pending reads.
///
/// The daemon adapter's `DEFAULT_QUERY_LIMIT` (`resolve_query_limit` on an
/// omitted wire `limit`) used to be the owner; the typed core takes the page
/// size from its caller instead, so the CLI — now its only caller — keeps the
/// same 50-row page.
const MEMORY_PAGE_LIMIT: usize = 50;

/// Hard cap on the review drain iterations (AR-86 — matches the
/// web drain contract's bounded loop; a review call processes ≤50 rows).
const REVIEW_DRAIN_MAX_CALLS: u32 = 100;

/// Cumulative drain outcome of [`drain_review_queue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DrainOutcome {
    promoted: i64,
    fragmented: i64,
    dropped: i64,
    processed: i64,
    has_more: bool,
    /// True when the loop stopped on a zero-progress call (the core inspected
    /// no rows but still reported `has_more`) rather than finishing the
    /// queue or exhausting the call cap.
    stopped_zero_progress: bool,
    /// True when the loop exhausted [`REVIEW_DRAIN_MAX_CALLS`] with
    /// `has_more` still true (cap exhaustion, not zero progress).
    cap_exhausted: bool,
}

/// Fold one review response into the cumulative drain outcome.
///
/// Returns `true` when the loop should keep draining (`has_more` still true,
/// the call made progress, and the call cap is not exhausted); `false` when
/// the loop must stop (queue drained, zero-progress guard fired, or cap hit).
fn fold_review_response(outcome: &mut DrainOutcome, result: &ReviewResponse, call: u32) -> bool {
    outcome.promoted += result.promoted;
    outcome.fragmented += result.fragmented;
    outcome.dropped += result.dropped;
    outcome.processed += result.processed.unwrap_or(0);
    outcome.has_more = result.has_more.unwrap_or(false);
    if !outcome.has_more {
        return false;
    }
    if result.processed.unwrap_or(0) == 0 {
        outcome.stopped_zero_progress = true;
        return false;
    }
    call + 1 < REVIEW_DRAIN_MAX_CALLS
}

/// Drain the pending-review queue.
///
/// Loops the core's bounded review call while it reports `has_more == true`,
/// accumulating a cumulative `promoted/fragmented/dropped` report (AR-86 /
/// F-16 — matches the web `useReviewMemory` drain contract). Bounded by
/// [`REVIEW_DRAIN_MAX_CALLS`]; a zero-progress call (the core inspected no
/// rows but still reports `has_more`) breaks the loop so an unprocessable
/// head row cannot spin forever.
async fn drain_review_queue(
    core: &CoreService,
    principal: &Principal,
    creator_id: &str,
) -> Result<DrainOutcome> {
    let mut outcome = DrainOutcome {
        promoted: 0,
        fragmented: 0,
        dropped: 0,
        processed: 0,
        has_more: false,
        stopped_zero_progress: false,
        cap_exhausted: false,
    };
    for call in 0..REVIEW_DRAIN_MAX_CALLS {
        let result = core
            .review_memory(
                principal,
                ReviewRequest {
                    creator_id: creator_id.to_string(),
                },
            )
            .await
            .map_err(map_core_error)?;
        if !fold_review_response(&mut outcome, &result, call) {
            break;
        }
    }
    outcome.cap_exhausted = outcome.has_more && !outcome.stopped_zero_progress;
    Ok(outcome)
}

/// Project the cumulative drain outcome onto the `--json` envelope.
///
/// The stop-reason flags (`stopped_zero_progress` / `cap_exhausted`) let a
/// scripted drain retry tell an unprocessable head row from call-cap
/// exhaustion — the two states must serialize differently (qc2 W-1).
#[must_use]
fn review_json(outcome: DrainOutcome) -> serde_json::Value {
    serde_json::json!({
        "promoted": outcome.promoted,
        "fragmented": outcome.fragmented,
        "dropped": outcome.dropped,
        "processed": outcome.processed,
        "has_more": outcome.has_more,
        "stopped_zero_progress": outcome.stopped_zero_progress,
        "cap_exhausted": outcome.cap_exhausted,
    })
}

/// Project the drain outcome onto the human-output lines.
///
/// The empty-queue message is only printed when the queue is genuinely empty
/// (`processed == 0 && !has_more`); a zero-progress stop with `has_more`
/// must still surface the stuck-queue note + retry guidance (Bugbot Medium —
/// the prior `promoted + fragmented + dropped == 0` gate hid that signal).
fn review_human_lines(outcome: &DrainOutcome) -> Vec<String> {
    if outcome.processed == 0 && !outcome.has_more {
        return vec!["No pending memories to review.".to_string()];
    }
    let mut lines = vec![format!(
        "Review completed: promoted={}, fragmented={}, dropped={}",
        outcome.promoted, outcome.fragmented, outcome.dropped
    )];
    if outcome.stopped_zero_progress {
        lines.push(
            "Note: a review call made zero progress but the core still reported \
             `has_more`; the queue may contain an unprocessable head row. Re-run \
             `creator memory review` to retry."
                .to_string(),
        );
    } else if outcome.has_more {
        lines.push(format!(
            "Note: the queue was not fully drained within {REVIEW_DRAIN_MAX_CALLS} calls; \
             re-run `creator memory review` to continue."
        ));
    }
    lines
}

/// `creator memory review [--json]` — drain the pending-review queue.
///
/// See [`drain_review_queue`] for the drain contract.
async fn review(
    core: &CoreService,
    principal: &Principal,
    creator_id: &str,
    json: bool,
) -> Result<String> {
    let outcome = drain_review_queue(core, principal, creator_id).await?;
    if json {
        return Ok(serde_json::to_string_pretty(&review_json(outcome))?);
    }
    Ok(review_human_lines(&outcome).join("\n"))
}

async fn fragments(core: &CoreService, principal: &Principal, json: bool) -> Result<String> {
    let result = core
        .list_memory_fragments(principal, None, None, MEMORY_PAGE_LIMIT)
        .await
        .map_err(map_core_error)?;

    if json {
        return Ok(serde_json::to_string_pretty(&result)?);
    }

    let rows = &result.fragments;

    if rows.is_empty() {
        return Ok("No memory fragments found.".to_string());
    }

    let mut lines = vec![
        "Memory fragments:\n".to_string(),
        format!("{:<30} {:<20} SUMMARY", "FRAGMENT_ID", ""),
        "-".repeat(80),
    ];

    for f in rows {
        lines.push(format!("{:<30} {}", f.fragment_id, f.summary));
    }

    lines.push(format!("\n{} fragments", rows.len()));
    Ok(lines.join("\n"))
}

async fn pending_list(
    core: &CoreService,
    principal: &Principal,
    creator_id: &str,
    json: bool,
) -> Result<String> {
    let result = core
        .list_pending_reviews(principal, None, MEMORY_PAGE_LIMIT)
        .await
        .map_err(map_core_error)?;

    if json {
        return Ok(serde_json::to_string_pretty(&result)?);
    }

    if result.items.is_empty() {
        return Ok(format!("No pending reviews for creator '{creator_id}'."));
    }

    let mut lines = vec![
        format!("Pending reviews for creator '{creator_id}':\n"),
        format!(
            "{:<30} {:<15} {:<15} CREATED_AT",
            "PENDING_ID", "TASK_KIND", "SESSION_ID"
        ),
        "-".repeat(100),
    ];

    for r in &result.items {
        let pending_short = if r.pending_id.len() > 28 {
            format!("{}…", &r.pending_id[..25])
        } else {
            r.pending_id.clone()
        };
        let session_short = if r.session_id.len() > 13 {
            format!("{}…", &r.session_id[..10])
        } else {
            r.session_id.clone()
        };
        lines.push(format!(
            "{:<30} {:<15} {:<15} {}",
            pending_short, r.task_kind, session_short, r.created_at
        ));
    }

    lines.push(format!("\n{} pending reviews", result.items.len()));
    Ok(lines.join("\n"))
}

/// `creator memory pending count [--json]` — count pending review entries
/// (`CoreService::count_pending_reviews`, AR-86).
async fn pending_count(
    core: &CoreService,
    principal: &Principal,
    creator_id: &str,
    json: bool,
) -> Result<String> {
    let result = core
        .count_pending_reviews(principal)
        .await
        .map_err(map_core_error)?;
    if json {
        return Ok(serde_json::to_string_pretty(&result)?);
    }
    Ok(format!(
        "{} pending review(s) for creator '{creator_id}'.",
        result.count
    ))
}

async fn pending_show(
    core: &CoreService,
    principal: &Principal,
    creator_id: &str,
    pending_id: &str,
    json: bool,
) -> Result<String> {
    let mut cursor: Option<String> = None;
    let entry = loop {
        let result = core
            .list_pending_reviews(principal, cursor.clone(), MEMORY_PAGE_LIMIT)
            .await
            .map_err(map_core_error)?;
        if let Some(entry) = result
            .items
            .into_iter()
            .find(|r| r.pending_id == pending_id)
        {
            break entry;
        }
        match result.pagination.next_cursor {
            Some(next) if cursor.as_deref() != Some(next.as_str()) => cursor = Some(next),
            _ => {
                return Err(crate::errors::CliError::Other(format!(
                    "Pending review '{pending_id}' not found for creator '{creator_id}'."
                )));
            }
        }
    };

    if json {
        return Ok(serde_json::to_string_pretty(&entry)?);
    }

    let mut lines = vec![
        format!("pending_id: {}", entry.pending_id),
        format!("session_id: {}", entry.session_id),
        format!("creator_id: {}", entry.creator_id),
    ];
    if let Some(wid) = &entry.world_id {
        lines.push(format!("world_id: {wid}"));
    }
    lines.push(format!("task_kind: {}", entry.task_kind));
    lines.push(format!("created_at: {}", entry.created_at));
    lines.push(String::new());
    lines.push("raw_digest:".to_string());
    lines.push(entry.raw_digest);
    Ok(lines.join("\n"))
}

async fn pending_dismiss(
    core: &CoreService,
    principal: &Principal,
    pending_id: &str,
    json: bool,
) -> Result<String> {
    let result = core
        .delete_pending_review(principal, pending_id.to_string())
        .await
        .map_err(map_core_error)?;

    if json {
        return Ok(serde_json::to_string_pretty(&result)?);
    }

    if result.success {
        Ok(format!("Pending review '{pending_id}' dismissed."))
    } else {
        Ok(format!("Dismiss did not succeed for '{pending_id}'."))
    }
}

/// Open a temporary file in the user's $EDITOR, return the edited content.
///
/// Uses `tempfile::NamedTempFile` for automatic cleanup on drop (W-004),
/// preventing temp file leaks if the process crashes or the editor exits
/// abnormally.
fn open_editor_temp(prefix: &str, initial_content: &str) -> Result<String> {
    let editor = std::env::var("EDITOR").unwrap_or_else(|_| "vim".to_string());

    let safe_prefix = prefix.to_lowercase().replace(' ', "-");
    let file_name = format!(
        "nexus42-{}-{}.md",
        safe_prefix,
        uuid::Uuid::new_v4().simple()
    );

    // The file persists long enough for the editor to read it, but is
    // automatically deleted when the NamedTempFile goes out of scope.
    let mut temp_file = tempfile::NamedTempFile::with_prefix(file_name)
        .map_err(|e| crate::errors::CliError::Other(format!("Failed to create temp file: {e}")))?;
    temp_file
        .write_all(initial_content.as_bytes())
        .map_err(|e| crate::errors::CliError::Other(format!("Failed to write temp file: {e}")))?;

    let temp_path = temp_file.path().to_path_buf();

    let status = std::process::Command::new(&editor)
        .arg(&temp_path)
        .status()
        .map_err(|e| {
            crate::errors::CliError::Other(format!("Failed to open editor {editor}: {e}"))
        })?;

    if !status.success() {
        return Err(crate::errors::CliError::Other(format!(
            "Editor {editor} exited with non-zero status."
        )));
    }

    let content = std::fs::read_to_string(&temp_path)?;
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review_response(promoted: i64, processed: i64, has_more: bool) -> ReviewResponse {
        ReviewResponse {
            promoted,
            fragmented: 0,
            dropped: 0,
            has_more: Some(has_more),
            processed: Some(processed),
        }
    }

    #[test]
    fn fold_stops_on_zero_progress_with_has_more() {
        let mut outcome = DrainOutcome {
            promoted: 0,
            fragmented: 0,
            dropped: 0,
            processed: 0,
            has_more: false,
            stopped_zero_progress: false,
            cap_exhausted: false,
        };
        assert!(!fold_review_response(
            &mut outcome,
            &review_response(0, 0, true),
            0
        ));
        assert!(outcome.stopped_zero_progress);
        assert!(!outcome.cap_exhausted);
        assert_eq!(outcome.processed, 0);
        assert!(outcome.has_more);
    }

    #[test]
    fn fold_continues_while_progress_and_has_more() {
        let mut outcome = DrainOutcome {
            promoted: 0,
            fragmented: 0,
            dropped: 0,
            processed: 0,
            has_more: false,
            stopped_zero_progress: false,
            cap_exhausted: false,
        };
        assert!(fold_review_response(
            &mut outcome,
            &review_response(1, 1, true),
            0
        ));
        assert_eq!(outcome.promoted, 1);
        assert_eq!(outcome.processed, 1);
        assert!(!outcome.stopped_zero_progress);
        assert!(outcome.has_more);

        assert!(!fold_review_response(
            &mut outcome,
            &review_response(0, 0, false),
            1
        ));
        assert!(!outcome.has_more);
        assert_eq!(outcome.promoted, 1);
        assert_eq!(outcome.processed, 1);
    }

    #[test]
    fn fold_stops_at_call_cap() {
        let mut outcome = DrainOutcome {
            promoted: 0,
            fragmented: 0,
            dropped: 0,
            processed: 0,
            has_more: false,
            stopped_zero_progress: false,
            cap_exhausted: false,
        };
        assert!(fold_review_response(
            &mut outcome,
            &review_response(1, 1, true),
            98
        ));
        assert!(!fold_review_response(
            &mut outcome,
            &review_response(1, 1, true),
            99
        ));
        assert!(outcome.has_more);
        assert!(!outcome.stopped_zero_progress);
    }

    #[test]
    fn review_json_serializes_stop_reasons_differently() {
        let mut zero_progress = DrainOutcome {
            promoted: 0,
            fragmented: 0,
            dropped: 0,
            processed: 0,
            has_more: true,
            stopped_zero_progress: true,
            cap_exhausted: false,
        };
        assert!(!fold_review_response(
            &mut zero_progress,
            &review_response(0, 0, true),
            0
        ));

        let mut cap_hit = DrainOutcome {
            promoted: 0,
            fragmented: 0,
            dropped: 0,
            processed: 0,
            has_more: false,
            stopped_zero_progress: false,
            cap_exhausted: false,
        };
        assert!(!fold_review_response(
            &mut cap_hit,
            &review_response(1, 1, false),
            0
        ));
        cap_hit.has_more = true;
        cap_hit.cap_exhausted = cap_hit.has_more && !cap_hit.stopped_zero_progress;

        let zero_json = review_json(zero_progress);
        let cap_json = review_json(cap_hit);

        assert_eq!(zero_json["stopped_zero_progress"], true);
        assert_eq!(zero_json["cap_exhausted"], false);
        assert_eq!(cap_json["stopped_zero_progress"], false);
        assert_eq!(cap_json["cap_exhausted"], true);
        assert_ne!(zero_json, cap_json);
    }

    fn drain_outcome(
        promoted: i64,
        processed: i64,
        has_more: bool,
        stopped_zero_progress: bool,
    ) -> DrainOutcome {
        DrainOutcome {
            promoted,
            fragmented: 0,
            dropped: 0,
            processed,
            has_more,
            stopped_zero_progress,
            cap_exhausted: has_more && !stopped_zero_progress,
        }
    }

    #[test]
    fn review_human_lines_empty_message_only_when_queue_genuinely_empty() {
        let lines = review_human_lines(&drain_outcome(0, 0, false, false));
        assert_eq!(lines, ["No pending memories to review."]);

        let lines = review_human_lines(&drain_outcome(0, 0, true, true));
        assert_eq!(
            lines.len(),
            2,
            "stuck-queue note must not be hidden: {lines:?}"
        );
        assert!(!lines[0].contains("No pending memories"), "{lines:?}");
        assert!(
            lines[1].contains("zero progress") && lines[1].contains("retry"),
            "stuck-queue note missing: {lines:?}"
        );

        let lines = review_human_lines(&drain_outcome(3, 50, true, false));
        assert!(lines[0].contains("promoted=3"), "{lines:?}");
        assert!(lines[1].contains("not fully drained"), "{lines:?}");
    }

    /// One retained record from its wire JSON (`RetainedRecord` has no literal
    /// constructor); `legacy` is the record's authored `nexus_legacy` block.
    fn retained(kind: &str, text: &str, legacy: Option<serde_json::Value>) -> RetainedRecord {
        let mut record = serde_json::json!({
            "record_id": format!("rec_{kind}_{text}"),
            "space_id": "spc_local_default",
            "subject_id": "sbj_test",
            "kind": format!("nexus.{kind}"),
            "content": { "text": text },
            "extensions": {},
            "scope": { "visibility": "shared" },
            "provenance": {
                "anchors": [],
                "captured_at": "2026-01-01T00:00:00Z",
                "captured_by": "nexus:legacy",
                "source_context_ids": [],
            },
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "revision": 1,
            "schema_version": 1,
        });
        if let Some(legacy) = legacy {
            record["content"]["structured"] = serde_json::json!({ "nexus_legacy": legacy });
        }
        serde_json::from_value(record).expect("retained record fixture")
    }

    /// F6 (BUG-03, `memory.rs:311`): a record without an authored slug is not
    /// listed under a blank one, and a record kind the bridge did not author
    /// renders as its bare kind instead of the `nexus.` namespace.
    #[test]
    fn memory_list_skips_slugless_records_and_renders_bare_kinds() {
        let authored = retained(
            "story_summary",
            "Authored body.",
            Some(serde_json::json!({
                "slug": "authored-memory",
                "memory_id": "mem_authored",
                "memory_kind": "story_summary",
                "updated_at": "2026-01-01T00:00:00Z",
            })),
        );
        let slugless = retained("research_material", "Native body.", None);
        assert!(MemoryLine::from_record(&slugless).is_none());

        let bare_kind = retained(
            "research_material",
            "Native body.",
            Some(serde_json::json!({
                "slug": "native-memory",
                "memory_id": "rec_native",
            })),
        );
        assert_eq!(
            MemoryLine::from_record(&bare_kind).map(|row| row.kind),
            Some("research_material".to_string())
        );

        let text = render_memory_list("ctr_test", &[authored, slugless, bare_kind]);
        assert!(
            text.contains(&format!(
                "{:<30} {:<20} {}",
                "authored-memory", "story_summary", "2026-01-01T00:00:00Z"
            )),
            "fixed-width row shape drifted: {text}"
        );
        assert!(
            text.contains(&format!(
                "{:<30} {:<20} {}",
                "native-memory", "research_material", "2026-01-01T00:00:00+00:00"
            )),
            "bare kind row missing: {text}"
        );
        assert!(
            !text.contains("rec_research_material"),
            "the slugless record must not be listed: {text}"
        );
        assert!(text.ends_with("2 memories"), "{text}");
    }

    #[derive(Debug, clap::Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: MemoryCommand,
    }

    const TEST_SECRET: &str = "sk-cliSecretTokenValue1234567890";

    #[test]
    fn lint_subcommand_and_dry_run_flags_parse_with_clap() {
        use clap::Parser;

        let lint = TestCli::try_parse_from(["memory", "lint", "--content", "clean text", "--json"])
            .expect("parse lint");
        assert!(matches!(
            lint.command,
            MemoryCommand::Lint { content, json: true } if content == "clean text"
        ));

        let create = TestCli::try_parse_from([
            "memory",
            "create",
            "my-note",
            "--content",
            "clean note",
            "--dry-run",
            "--json",
        ])
        .expect("parse create --dry-run --json");
        assert!(matches!(
            create.command,
            MemoryCommand::Create {
                ref slug,
                content: Some(ref body),
                dry_run: true,
                json: true,
                ..
            } if slug == "my-note" && body == "clean note"
        ));

        let create_no_flags =
            TestCli::try_parse_from(["memory", "create", "my-note", "--content", "clean note"])
                .expect("parse create without dry-run or json");
        assert!(matches!(
            create_no_flags.command,
            MemoryCommand::Create {
                dry_run: false,
                json: false,
                ..
            }
        ));

        let create_json_without_dry_run = TestCli::try_parse_from([
            "memory",
            "create",
            "my-slug",
            "--content",
            "hello",
            "--json",
        ]);
        assert!(
            create_json_without_dry_run.is_err(),
            "create --json without --dry-run must be rejected by clap"
        );

        let capture = TestCli::try_parse_from([
            "memory",
            "capture",
            "--pending-id",
            "p_1",
            "--session-id",
            "s_1",
            "--digest",
            "clean digest",
            "--dry-run",
            "--json",
        ])
        .expect("parse capture --dry-run");
        assert!(matches!(
            capture.command,
            MemoryCommand::Capture {
                ref pending_id,
                ref session_id,
                ref digest,
                dry_run: true,
                json: true,
                ..
            } if pending_id == "p_1" && session_id == "s_1" && digest == "clean digest"
        ));
    }

    #[test]
    fn evaluate_lint_report_covers_clean_and_violation_shapes_without_secret_echo() {
        let (ok_report, ok_json) = render_lint_check("A clean memory note.", true);
        assert!(ok_report.ok);
        assert_eq!(ok_report.violations, []);
        let parsed_ok: serde_json::Value = serde_json::from_str(&ok_json).expect("valid json");
        assert_eq!(parsed_ok["ok"], true);

        let (secret_report, secret_json) =
            render_lint_check(&format!("token is {TEST_SECRET}"), true);
        assert!(!secret_report.ok);
        assert!(secret_report
            .violations
            .iter()
            .any(|v| v.rule == "secret_leak"));
        assert!(!secret_json.contains(TEST_SECRET));
        let (_, secret_human) = render_lint_check(&format!("token is {TEST_SECRET}"), false);
        assert!(!secret_human.contains(TEST_SECRET));
        assert!(secret_human.contains("secret_leak"));

        let (ctrl_report, _) = render_lint_check("prefix\x07suffix", false);
        assert!(!ctrl_report.ok);
        assert!(ctrl_report
            .violations
            .iter()
            .any(|v| v.rule == "illegal_control_char"));

        let (todo_report, _) = render_lint_check("TODO TBD", false);
        assert!(!todo_report.ok);
        assert!(todo_report
            .violations
            .iter()
            .any(|v| v.rule == "placeholder_content"));

        let (blank_report, _) = render_lint_check("   ", false);
        assert!(!blank_report.ok);
        assert!(blank_report
            .violations
            .iter()
            .any(|v| v.rule == "blank_content"));

        let (long_report, _) = render_lint_check(&"a".repeat(65_537), false);
        assert!(!long_report.ok);
        assert!(long_report
            .violations
            .iter()
            .any(|v| v.rule == "text_too_long"));
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Single end-to-end CLI dry-run matrix without DB side effects.
    async fn lint_and_dry_run_execute_without_active_creator_or_db_write() {
        let tmp = tempfile::TempDir::new().expect("temp dir");
        let empty_config = CliConfig {
            active_creator_id: None,
            workspace_path: Some(tmp.path().to_path_buf()),
            ..CliConfig::default()
        };

        // Lint clean succeeds with no creator / no DB.
        run(
            MemoryCommand::Lint {
                content: "A completely clean memory.".to_owned(),
                json: true,
            },
            &empty_config,
        )
        .await
        .expect("lint clean succeeds without creator");

        // Lint secret fails without echoing secret.
        let err = run(
            MemoryCommand::Lint {
                content: format!("api_key={TEST_SECRET}"),
                json: false,
            },
            &empty_config,
        )
        .await
        .expect_err("lint secret must fail");
        assert!(err.to_string().contains("WRITE_LINT_FAILED"));
        assert!(!err.to_string().contains(TEST_SECRET));

        // Create --dry-run succeeds without creator / DB and rejects bad slug/kind/secret.
        run(
            MemoryCommand::Create {
                slug: "dry-note".to_owned(),
                kind: "custom".to_owned(),
                content: Some("A clean dry-run note.".to_owned()),
                dry_run: true,
                json: true,
            },
            &empty_config,
        )
        .await
        .expect("create dry-run clean succeeds");

        let err = run(
            MemoryCommand::Create {
                slug: "../bad".to_owned(),
                kind: "custom".to_owned(),
                content: Some("clean".to_owned()),
                dry_run: true,
                json: false,
            },
            &empty_config,
        )
        .await
        .expect_err("create dry-run bad slug fails");
        assert!(err.to_string().contains("Invalid slug"));

        let err = run(
            MemoryCommand::Create {
                slug: "dry-secret".to_owned(),
                kind: "custom".to_owned(),
                content: Some(format!("token={TEST_SECRET}")),
                dry_run: true,
                json: true,
            },
            &empty_config,
        )
        .await
        .expect_err("create dry-run secret fails");
        assert!(err.to_string().contains("WRITE_LINT_FAILED"));
        assert!(!err.to_string().contains(TEST_SECRET));

        // Capture --dry-run validates reserved prefix & lint without creator / DB.
        run(
            MemoryCommand::Capture {
                pending_id: "pending_ok".to_owned(),
                session_id: "ses_ok".to_owned(),
                world_id: None,
                task_kind: Some("chapter".to_owned()),
                digest: "A clean dry-run digest.".to_owned(),
                created_at: None,
                dry_run: true,
                json: true,
            },
            &empty_config,
        )
        .await
        .expect("capture dry-run clean succeeds");

        let err = run(
            MemoryCommand::Capture {
                pending_id: "run_reserved".to_owned(),
                session_id: "ses_ok".to_owned(),
                world_id: None,
                task_kind: None,
                digest: "A clean digest.".to_owned(),
                created_at: None,
                dry_run: true,
                json: false,
            },
            &empty_config,
        )
        .await
        .expect_err("capture dry-run reserved prefix fails");
        assert!(err.to_string().contains("run_"));

        let err = run(
            MemoryCommand::Capture {
                pending_id: "pending_empty_digest".to_owned(),
                session_id: "ses_ok".to_owned(),
                world_id: None,
                task_kind: None,
                digest: String::new(),
                created_at: None,
                dry_run: true,
                json: false,
            },
            &empty_config,
        )
        .await
        .expect_err("capture dry-run empty digest fails");
        assert!(err.to_string().contains("raw_digest"));

        let err = run(
            MemoryCommand::Capture {
                pending_id: "pending_blank_digest".to_owned(),
                session_id: "ses_ok".to_owned(),
                world_id: None,
                task_kind: None,
                digest: "   ".to_owned(),
                created_at: None,
                dry_run: true,
                json: false,
            },
            &empty_config,
        )
        .await
        .expect_err("capture dry-run blank digest fails lint");
        assert!(err.to_string().contains("WRITE_LINT_FAILED"));

        let err = run(
            MemoryCommand::Capture {
                pending_id: "pending_secret".to_owned(),
                session_id: "ses_ok".to_owned(),
                world_id: None,
                task_kind: None,
                digest: format!("secret={TEST_SECRET}"),
                created_at: None,
                dry_run: true,
                json: true,
            },
            &empty_config,
        )
        .await
        .expect_err("capture dry-run secret fails");
        assert!(err.to_string().contains("WRITE_LINT_FAILED"));
        assert!(!err.to_string().contains(TEST_SECRET));

        // No database or files were created under user_home.
        assert!(
            std::fs::read_dir(tmp.path())
                .expect("read tmp")
                .next()
                .is_none(),
            "read-only lint and dry-run must not write anything under user_home"
        );
    }
}
