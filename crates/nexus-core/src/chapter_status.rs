//! The chapter-status contract both patch endpoints must answer.
//!
//! `content.patch_chapter` and `outline.patch_chapter` expose the same chapter
//! lifecycle over two routes. Keeping the transition table and the
//! structural-edit guard here is what stops them from drifting apart: one
//! answer for "does this advance?" and one for "may this chapter be edited?".

/// A refusal the shared contract reports; each endpoint maps it onto its own
/// fault type with [`StatusRefusal::code`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusRefusal {
    /// Only `not_started -> outlined` advances without confirmation.
    Transition { from: String, to: String },
    /// A published chapter is in its final state: no edit at all.
    PublishedChapter,
    /// A finalized chapter may still be changed, but not structurally without
    /// an explicit confirmation.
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
            Self::Transition { from, to } if to == "published" => format!(
                "status transition '{from}' -> 'published' is not allowed: \
                 published is a terminal protected state, never a patch target"
            ),
            Self::Transition { from, to } => format!(
                "status transition '{from}' -> '{to}' requires confirm_structural_edit=true"
            ),
            Self::PublishedChapter => "edits to published chapters are blocked".to_string(),
            Self::ConfirmationRequired => {
                "this chapter is finalized; send confirm_structural_edit=true to change its structure"
                    .to_string()
            }
        }
    }
}

/// Whether `from -> to` is accepted with this confirmation.
///
/// Exactly one automatic advance: `not_started -> outlined`. A same-status
/// write is a no-op. Every other transition needs the explicit confirmation
/// the request schemas document, and `published` can never be a patch target
/// at all — it is the terminal protected state, not a transition the caller
/// may confirm into.
pub fn transition_allowed(from: &str, to: &str, confirmed: bool) -> bool {
    from == to || (from, to) == ("not_started", "outlined") || (confirmed && to != "published")
}

/// Whether an edit of a chapter in `status` is refused, and why.
///
/// Two facts, because the two terminal states guard different things:
///
/// - `published` refuses **any** edit (`any_edit`), prose included;
/// - `finalized` refuses only a **structural** edit (`metadata_edit`: slug,
///   word counts, volume, status), and only without confirmation — prose and
///   title stay editable, which is what the canvas outline editor does.
///
/// `any_edit == false` means the patch touches nothing, so no status blocks it.
pub fn structural_edit_refusal(
    status: &str,
    metadata_edit: bool,
    any_edit: bool,
    confirmed: bool,
) -> Option<StatusRefusal> {
    if !any_edit {
        return None;
    }
    match status {
        "published" => Some(StatusRefusal::PublishedChapter),
        "finalized" if metadata_edit && !confirmed => Some(StatusRefusal::ConfirmationRequired),
        _ => None,
    }
}
