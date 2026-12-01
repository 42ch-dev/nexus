//! The chapter status contract, as published in
//! `schemas/daemon-api/works/chapters/patch-chapter-request.schema.json`.
//!
//! Both write paths — `content.patch_chapter` and `outline.patch_chapter` —
//! must answer the same two questions, because the published schema documents
//! one contract for both: which transitions advance automatically, and when a
//! structural edit of a finalized chapter needs explicit confirmation. Keeping
//! the answers here is what stops the two endpoints from drifting apart again.

/// A refusal the shared contract reports; each endpoint maps it onto its own
/// fault type with [`StatusRefusal::code`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusRefusal {
    /// The schema allows exactly one automatic advance.
    Transition { from: String, to: String },
    /// A published chapter is in its final state: no structural edits at all.
    PublishedChapter,
    /// A finalized chapter may still be edited with `confirm_structural_edit`.
    ConfirmationRequired,
}

impl StatusRefusal {
    /// The stable wire code both endpoints report.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Transition { .. } => "chapter_status_transition_invalid",
            Self::PublishedChapter => "chapter_structure_edit_blocked",
            Self::ConfirmationRequired => "chapter_structure_confirmation_required",
        }
    }

    /// The human-readable message both endpoints report.
    pub fn message(&self) -> String {
        match self {
            Self::Transition { from, to } => {
                format!("status transition '{from}' -> '{to}' is not allowed through this endpoint")
            }
            Self::PublishedChapter => {
                "structural edits to published chapters are blocked".to_string()
            }
            Self::ConfirmationRequired => {
                "set confirm_structural_edit=true to edit a finalized chapter".to_string()
            }
        }
    }
}

/// Whether `from -> to` advances without confirmation.
///
/// The published schema fixes this to `not_started -> outlined`; a same-status
/// write is a no-op and stays allowed.
pub fn transition_allowed(from: &str, to: &str) -> bool {
    from == to || (from, to) == ("not_started", "outlined")
}

/// Whether a structural edit of a chapter in `status` is refused, and why.
///
/// `has_edit` is false for a patch that touches no structural field, in which
/// case the chapter's own status cannot block it.
pub fn structural_edit_refusal(
    status: &str,
    has_edit: bool,
    confirmed: bool,
) -> Option<StatusRefusal> {
    if !has_edit {
        return None;
    }
    match status {
        "published" => Some(StatusRefusal::PublishedChapter),
        "finalized" if !confirmed => Some(StatusRefusal::ConfirmationRequired),
        _ => None,
    }
}
