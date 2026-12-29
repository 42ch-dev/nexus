//! The single byte-write port for Work artifacts (`Works/<work_ref>/…`).
//!
//! ADR #485 §4.4/§7.1 (P0+P1): every Work byte write commits through one
//! [`WorkArtifactPort`], durably and under the per-Work [`WorkLock`]. The tool
//! surface classifies its raw path with [`classify_work_path`] and hands the
//! `Works/<work_ref>/<child…>` shape here; every other workspace path keeps
//! its caller's own guarded write — this port never widens to the workspace.
//!
//! No flag, environment variable or configuration selects this port (ADR #485
//! §6.1 P5): every production route constructs [`FsWorkArtifactPort`], so
//! Work-path writes are default-on. The one exception is a simulate plane,
//! which asks its execution context for [`RecordingWorkArtifactPort`] at
//! construction: that port lands nothing, so a dry run cannot rewrite a real
//! chapter file.

use std::path::{Component, Path, PathBuf};

use nexus_home_layout::active_context::{
    read_active_creator_id, workspace_slug_selection, WorkspaceSlugSelection,
};
use nexus_local_db::work_chapters::{self, ReconcileDiff, ReconcileOp, ReconcileReport};
use nexus_local_db::works;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::content::{
    create_parent_dirs, fsync_write_atomic_reported, AtomicWriteFailure, WorkLock,
};
use crate::error::CoreError as NexusApiError;
use crate::slug::validate_slug_name;
use crate::works::RuntimeLockGuard;
use nexus_capability::WorkArtifactBatchProgress;

/// A raw tool path classified against the `Works/<work_ref>/` shape.
#[derive(Debug)]
pub(crate) enum WorkPath<'a> {
    /// Not under `Works/` — the caller keeps its existing guarded write.
    NonWork,
    /// A case variant of `Works` (`works/…`, `WORKS/…`): the port writes the
    /// literal `Works` tree, so the read and write halves of the tool surface
    /// both refuse the spelling instead of routing it.
    CaseVariantWorks,
    /// `Works/<work_ref>/<child…>`: a writable Work artifact.
    Artifact {
        /// The Work directory name (or Work id) the path names.
        work_ref: &'a str,
        /// The artifact path below the Work root; non-empty, `..`-free.
        rel_child: &'a Path,
    },
    /// `Works/<work_ref>` itself: a directory, never a writable artifact.
    WorkRoot {
        /// The Work directory name the path names.
        work_ref: &'a str,
    },
    /// A `..` inside the Work subtree: lexically inside, physically not.
    EscapedWork {
        /// The Work directory name the path names.
        work_ref: &'a str,
    },
}

/// Classify a raw tool path against the `Works/<work_ref>/` shape.
///
/// Decided on the raw string, before any I/O: the first component must be
/// `Works` byte-exactly, and the artifact remainder must be non-empty and
/// `..`-free. A lexical prefix check alone would accept `Works/<ref>/../x.md`,
/// so classification itself rejects `..`.
///
/// A case-variant first component is refused rather than routed: this port's
/// target is built with the literal `Works`, and the read path refuses the
/// same spelling, so routing `works/…` would write a *different* tree on a
/// case-sensitive filesystem — bypassing this port's lock and durability path
/// — while the same path stayed unreadable.
#[must_use]
pub(crate) fn classify_work_path(path: &str) -> WorkPath<'_> {
    let mut components = Path::new(path).components();
    while components.clone().next() == Some(Component::CurDir) {
        components.next();
    }
    let Some(Component::Normal(first)) = components.next() else {
        return WorkPath::NonWork;
    };
    match first.to_str() {
        Some("Works") => {}
        Some(other) if other.eq_ignore_ascii_case("Works") => {
            return WorkPath::CaseVariantWorks;
        }
        _ => return WorkPath::NonWork,
    }
    let Some(second) = components.next() else {
        return WorkPath::NonWork;
    };
    let work_ref = second.as_os_str().to_str().unwrap_or_default();
    if !matches!(second, Component::Normal(_)) {
        return WorkPath::EscapedWork { work_ref };
    }
    let rel_child = components.as_path();
    if rel_child.as_os_str().is_empty() {
        return WorkPath::WorkRoot { work_ref };
    }
    if rel_child
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return WorkPath::EscapedWork { work_ref };
    }
    WorkPath::Artifact {
        work_ref,
        rel_child,
    }
}

/// One Work artifact byte write handed to a [`WorkArtifactPort`].
///
/// The adapter builds the absolute target itself from
/// `<workspace_root>/Works/<work_ref>/<rel_child>`, so the classification and
/// the constructed target cannot disagree.
pub(crate) struct WorkArtifactWrite<'a> {
    /// The workspace whose `Works/` tree owns the artifact.
    pub(crate) workspace_root: &'a Path,
    /// The Work directory name (or Work id) the caller addressed.
    pub(crate) work_ref: &'a str,
    /// The artifact path below the Work root.
    pub(crate) rel_child: &'a Path,
    /// The bytes to commit. Owned so the durable write task takes the
    /// caller's buffer without a copy at the port boundary.
    pub(crate) content: String,
    /// The calling critical section's own runtime-lock holder, when it has
    /// one; `None` for every other caller. The identity is server-side only:
    /// it comes from `ToolContext.trusted_schedule_holder`, which is set only
    /// by `ExecutionHandle::execute_schedule_tool` from the server-resolved
    /// active running schedule run (`daemon:schedule:<schedule_id>`); request
    /// `caller_kind`/`session_id` are audit-only and never trusted for lock
    /// reuse. The port reuses the recorded holder only when it equals this
    /// trusted value, and otherwise treats any recorded holder as foreign.
    /// Reuse assumes the owning run's critical section holds the recorded
    /// holder; a concurrent release or TTL takeover between the holder read
    /// and the write is the same accepted single-writer assumption as
    /// `reconcile`.
    pub(crate) trusted_holder: Option<&'a str>,
}

/// One reconcile admission handed to a [`WorkArtifactPort`].
///
/// The caller has already resolved and authorised the Work; this request only
/// names what the port needs to reconcile its index with the tree.
pub(crate) struct WorkReconcile<'a> {
    /// The workspace whose `Works/` tree is the projection being reconciled.
    pub(crate) workspace_root: &'a Path,
    /// Owner of the Work, from the caller's verified principal.
    pub(crate) creator_id: &'a str,
    /// The Work whose `work_chapters` index is reconciled.
    pub(crate) work_id: &'a str,
    /// The Work directory name below `Works/`.
    pub(crate) work_ref: &'a str,
    /// Timestamp stamped on the applied DB index rows.
    pub(crate) now: &'a str,
    /// Label for the minted `cli:<kind>:<uuid>` runtime-lock holder.
    pub(crate) holder_kind: &'a str,
    /// Report the diff without acquiring the lock or writing anything.
    pub(crate) dry_run: bool,
}

/// Whether one staged artifact may replace an existing file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverwritePolicy {
    /// The write replaces whatever is at the target.
    Replace,
    /// The write publishes only when the target does not exist yet.
    ///
    /// Publication is a hard link, so it requires a filesystem that supports
    /// them; one that refuses the link itself is reported as
    /// `FILE_NO_REPLACE_UNSUPPORTED` and the target is left untouched. An
    /// existing target, a permission denial and a storage failure keep their
    /// own refusals.
    NoReplace,
}

impl OverwritePolicy {
    /// The policy for a batch entry's `replace` flag.
    pub(crate) const fn from_replace(replace: bool) -> Self {
        if replace {
            Self::Replace
        } else {
            Self::NoReplace
        }
    }
}

/// A failed batch commit and how many of its artifacts had already landed.
///
/// The landed prefix is the only part of a failed batch that changed the tree:
/// the rest were never written, so undoing them would touch paths the port
/// explicitly refused.
#[derive(Debug)]
pub(crate) struct BatchCommitError {
    /// Artifacts, from the front of the batch, committed before the refusal.
    pub(crate) landed: usize,
    /// The refusal that stopped the batch.
    pub(crate) error: NexusApiError,
}

/// A refusal from [`FsWorkArtifactPort::write_locked`], and whether the bytes
/// are already in place despite it.
///
/// A post-rename durability error still published the content, so a batch that
/// tracks landed writes must count that artifact.
pub(crate) struct WriteRefusal {
    /// The write already renamed its bytes into place; only durability failed.
    pub(crate) landed: bool,
    /// The refusal to report.
    pub(crate) error: NexusApiError,
}

impl WriteRefusal {
    /// A refusal from a stage that never published the bytes.
    const fn before_write(error: NexusApiError) -> Self {
        Self {
            landed: false,
            error,
        }
    }
}

impl From<WriteRefusal> for NexusApiError {
    fn from(refusal: WriteRefusal) -> Self {
        refusal.error
    }
}

/// Why a no-replace publication refused, when the refusal came from the hard
/// link itself.
///
/// A target that appeared since staging is the refusal the policy promises.
/// Only an error kind the hard link itself cannot work around
/// (`Unsupported`/`InvalidInput`, e.g. EOPNOTSUPP/EINVAL — a filesystem or
/// path shape that cannot hard-link) is the permanent
/// `FILE_NO_REPLACE_UNSUPPORTED` refusal. A permission denial is forbidden but
/// not permanent-unsupported, and every storage or transient condition
/// (ENOSPC/EDQUOT/EMLINK/ENOENT/ENOTDIR/…) is an internal write failure: none
/// of them may read as "this filesystem will never hard-link".
fn no_replace_link_refusal(target: &Path, failure: &AtomicWriteFailure) -> Option<NexusApiError> {
    if !failure.link_refused {
        return None;
    }
    let kind = failure.error.kind();
    if kind == std::io::ErrorKind::AlreadyExists {
        return Some(NexusApiError::Forbidden {
            resource: format!("file: '{}' already exists", target.display()),
        });
    }
    if kind == std::io::ErrorKind::PermissionDenied {
        return Some(NexusApiError::Forbidden {
            resource: format!(
                "file: '{}': permission denied publishing without replacing it ({})",
                target.display(),
                failure.error
            ),
        });
    }
    if matches!(
        kind,
        std::io::ErrorKind::Unsupported | std::io::ErrorKind::InvalidInput
    ) {
        return Some(NexusApiError::Coded {
            code: "not_supported".to_string(),
            message: format!(
                "FILE_NO_REPLACE_UNSUPPORTED: cannot publish {} without replacing it: the filesystem refused the hard link ({}). A no-replace Work write requires a filesystem that supports hard links.",
                target.display(),
                failure.error
            ),
        });
    }
    Some(NexusApiError::Internal {
        category: format!(
            "FILE_WRITE_FAILED: failed to publish {} without replacing it: {}",
            target.display(),
            failure.error
        ),
    })
}

/// The single byte-write port for Work artifacts.
#[allow(async_fn_in_trait)] // matches the `KbStore` precedent (nexus-knowledge)
pub(crate) trait WorkArtifactPort {
    /// Commit one artifact write under the per-Work runtime lock.
    ///
    /// The port reuses a recorded runtime-lock holder only when the caller's
    /// trusted holder ([`WorkArtifactWrite::trusted_holder`]) still owns it at
    /// an atomic store fence, in which case the calling critical section already
    /// holds the lock and no acquire or release happens. Otherwise the port
    /// acquires its own `WorkLock`; any foreign recorded holder — including a
    /// schedule holder — refuses `work_locked` and is left untouched.
    ///
    /// # Errors
    ///
    /// Returns [`NexusApiError::InvalidInput`] (`field: "rel_child"`) when the
    /// child is absolute or contains a `..` component — refused before any
    /// read, lock or directory creation; [`NexusApiError::Forbidden`] for a
    /// missing active creator, an unknown `work_ref`, any other held lock
    /// (`work_locked:…`, propagated unmapped) or a resolved path escaping the
    /// `Works/<work_ref>/` boundary, and [`NexusApiError::Internal`] for a
    /// lookup, directory or write failure.
    async fn commit(&self, write: WorkArtifactWrite<'_>) -> Result<(), NexusApiError>;

    /// Commit one artifact and report whether the refusal already published it.
    ///
    /// A post-rename durability failure leaves the bytes in place, and a batch
    /// that counts landed writes must see that. The default wraps
    /// [`Self::commit`], which cannot tell, so it never reports landed bytes;
    /// the filesystem port overrides this with its write stage.
    async fn commit_reported(&self, write: WorkArtifactWrite<'_>) -> Result<(), WriteRefusal> {
        self.commit(write).await.map_err(WriteRefusal::before_write)
    }

    /// Commit several artifacts of ONE Work and ONE workspace root under a
    /// single lock cycle.
    ///
    /// The batch names its root and Work once, so it cannot mix targets. Every
    /// child is shape-validated before any lock or byte, and an empty batch
    /// acquires no lock. When `trusted_holder` is `Some(h)` and the atomic
    /// store fence still finds `h` recorded, the calling critical section
    /// already holds the lock and the batch writes under it without acquiring
    /// or releasing; otherwise the port acquires its own `WorkLock`, and any
    /// foreign recorded holder (including a different schedule holder) refuses
    /// `work_locked` and is left untouched.
    ///
    /// Returns how many artifacts landed; a refusal carries the prefix already
    /// written before it, so a caller can undo exactly that much.
    ///
    /// # Errors
    ///
    /// The same refusals as [`Self::commit`], for the first artifact that
    /// refuses; the lock is released before the error returns.
    async fn commit_batch(
        &self,
        workspace_root: &Path,
        work_ref: &str,
        artifacts: Vec<(PathBuf, String, OverwritePolicy)>,
        progress: &WorkArtifactBatchProgress,
        trusted_holder: Option<&str>,
    ) -> Result<usize, BatchCommitError>;

    /// Reconcile one Work's `work_chapters` index with its Markdown tree.
    ///
    /// The read-only diff (filesystem walk + per-chapter DB reads) runs
    /// unlocked; only the write phase — each chapter file's frontmatter status
    /// committed through this port's own byte-write path, then the DB index
    /// operations — holds the per-Work runtime lock. A `dry_run` request
    /// acquires no lock and writes nothing.
    ///
    /// `recheck` is the caller's own principal/workspace validation. It runs
    /// after the unlocked walk and immediately before the lock is acquired, so
    /// the check still covers the walk; a refusal acquires no lock and writes
    /// nothing. The diff may be stale by the time the lock is re-acquired —
    /// that is accepted for the local-first single-writer daemon model (one
    /// active creator, schedule operations serialized through the daemon).
    ///
    /// # Errors
    ///
    /// Returns whatever `recheck` returns, [`NexusApiError::Internal`]
    /// (`DATABASE_ERROR`) for a profile gate, diff or apply failure, and the
    /// lock's own [`NexusApiError::Forbidden`] (`work_locked:…`) when another
    /// holder owns the Work.
    async fn reconcile(
        &self,
        request: WorkReconcile<'_>,
        recheck: &(dyn Fn() -> Result<(), NexusApiError> + Send + Sync),
    ) -> Result<ReconcileReport, NexusApiError>;
}

/// Production [`WorkArtifactPort`]: SQLite-backed Work resolution plus the
/// shared content primitives, built per dispatch from the tool context.
pub(crate) struct FsWorkArtifactPort {
    pool: SqlitePool,
    nexus_home: PathBuf,
}

/// Reconcile admits only an absolute workspace root.
///
/// The walk joins `Works/<work_ref>/Stories` under this root, so a relative
/// root would resolve against the daemon's cwd instead of a workspace. An
/// empty root is the absent case ([`NexusApiError::Uninitialized`], matching
/// [`crate::content::CoreService::workspace_root`]) and is never client input;
/// a relative root is malformed input and is named as such.
fn validate_workspace_root(root: &Path) -> Result<(), NexusApiError> {
    if root.as_os_str().is_empty() {
        return Err(NexusApiError::Uninitialized);
    }
    if !root.is_absolute() {
        return Err(NexusApiError::InvalidInput {
            field: "workspace_root".to_string(),
            reason: format!("'{}' must be an absolute workspace path", root.display()),
        });
    }
    Ok(())
}

/// Boundary re-check for one artifact target; runs on the blocking pool.
///
/// Mirrors the guard's canonical walk-up: the nearest existing ancestor must
/// resolve inside `Works/<work_ref>/`, so a symlink anywhere on the way out is
/// refused before any byte lands. Same racy-correct TOCTOU model as
/// `resolve_guarded_path`.
pub(crate) fn check_works_boundary(
    workspace_root: &Path,
    work_ref: &str,
    target: &Path,
) -> Result<(), NexusApiError> {
    let escape = || NexusApiError::Forbidden {
        resource: format!(
            "file: path '{}' escapes the Works/{work_ref}/ boundary",
            target.display()
        ),
    };
    let canonical_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let works_dir = canonical_root.join("Works");
    let allowed = works_dir.join(work_ref);
    let works_path = workspace_root.join("Works");
    let mut probe = target;
    loop {
        match probe.canonicalize() {
            Ok(canonical) => {
                let first_write_ancestor = (probe == workspace_root && canonical == canonical_root)
                    || (probe == works_path && canonical == works_dir);
                if !canonical.starts_with(&allowed) && !first_write_ancestor {
                    return Err(escape());
                }
                return Ok(());
            }
            Err(_) => match probe.parent() {
                Some(parent) => probe = parent,
                None => return Err(escape()),
            },
        }
    }
}

impl FsWorkArtifactPort {
    /// Build the adapter for one dispatch.
    pub(crate) const fn new(pool: SqlitePool, nexus_home: PathBuf) -> Self {
        Self { pool, nexus_home }
    }

    /// Refuse a child that is absolute or walks out of `Works/<work_ref>/`.
    ///
    /// Shared by the single write and the batch so both refuse exactly the
    /// same shapes before any lock, directory or byte.
    fn validate_rel_child(work_ref: &str, rel_child: &Path) -> Result<(), NexusApiError> {
        if rel_child.is_absolute()
            || rel_child
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(NexusApiError::InvalidInput {
                field: "rel_child".to_string(),
                reason: format!(
                    "'{}' must be a relative path below Works/{work_ref}/",
                    rel_child.display()
                ),
            });
        }
        Ok(())
    }

    /// Resolve the active creator/workspace and the Work row once per write
    /// cycle: `(creator_id, work_id)`.
    async fn resolve_work(&self, work_ref: &str) -> Result<(String, String), NexusApiError> {
        let Some(creator_id) = read_active_creator_id(&self.nexus_home) else {
            return Err(NexusApiError::Forbidden {
                resource:
                    "tool_execution: active creator required to write Works/<work_ref>/ artifacts"
                        .to_string(),
            });
        };
        let workspace_slug = match workspace_slug_selection(&self.nexus_home, &creator_id) {
            WorkspaceSlugSelection::Unselected(default_slug) => default_slug,
            WorkspaceSlugSelection::Recorded(slug) => {
                if let Err(reason) = validate_slug_name(&slug) {
                    return Err(NexusApiError::Forbidden {
                        resource: format!(
                            "tool_execution: active workspace required to write \
                             Works/<work_ref>/ artifacts: recorded workspace '{slug}' {reason}"
                        ),
                    });
                }
                slug
            }
        };
        let work_id =
            works::resolve_work_id_by_ref_or_id(&self.pool, &creator_id, &workspace_slug, work_ref)
                .await
                .map_err(|e| NexusApiError::Internal {
                    category: format!("DATABASE_ERROR: work_ref lookup failed: {e}"),
                })?
                .ok_or_else(|| NexusApiError::Forbidden {
                    resource: format!("work '{work_ref}' has no works row in the active workspace"),
                })?;
        Ok((creator_id, work_id))
    }

    /// Acquire the per-Work runtime lock for one write cycle.
    async fn acquire_write_lock(
        &self,
        creator_id: &str,
        work_id: &str,
    ) -> Result<WorkLock, NexusApiError> {
        WorkLock::acquire(&self.pool, creator_id, work_id, "tool:fs_write").await
    }

    /// Write every artifact under an already-held lock, in batch order, and
    /// report how many landed before any refusal.
    async fn write_all_locked(
        &self,
        workspace_root: &Path,
        work_ref: &str,
        artifacts: Vec<(PathBuf, String, OverwritePolicy)>,
        progress: &WorkArtifactBatchProgress,
    ) -> Result<usize, BatchCommitError> {
        let mut landed = 0;
        for (rel_child, content, policy) in artifacts {
            match self
                .write_locked(
                    WorkArtifactWrite {
                        workspace_root,
                        work_ref,
                        rel_child: &rel_child,
                        content,
                        trusted_holder: None,
                    },
                    policy,
                    Some(progress),
                )
                .await
            {
                Ok(()) => {
                    landed += 1;
                    progress.record(landed);
                }
                Err(refusal) => {
                    // A post-rename durability failure already published these
                    // bytes: the artifact changed the tree even though the
                    // batch fails here.
                    if refusal.landed {
                        landed += 1;
                        progress.record(landed);
                    }
                    return Err(BatchCommitError {
                        landed,
                        error: refusal.error,
                    });
                }
            }
        }
        Ok(landed)
    }

    /// Write phase of [`WorkArtifactPort::reconcile`], run while the caller
    /// holds the Work runtime lock: every file resync commits through this
    /// port's own byte-write path, then the DB index operations apply.
    async fn apply_reconcile(
        &self,
        request: &WorkReconcile<'_>,
        diff: &ReconcileDiff,
    ) -> Result<ReconcileReport, NexusApiError> {
        let mut unrendered = 0u32;
        let mut skipped = diff.skipped.clone();
        for op in &diff.ops {
            let ReconcileOp::ResyncFileStatus {
                rel_child,
                db_status,
            } = op
            else {
                continue;
            };
            let target = request
                .workspace_root
                .join("Works")
                .join(request.work_ref)
                .join(rel_child);
            let content =
                std::fs::read_to_string(&target).map_err(|e| NexusApiError::Internal {
                    category: format!(
                        "FILE_READ_FAILED: failed to read chapter file {}: {e}",
                        target.display()
                    ),
                })?;
            let Some(rendered) = work_chapters::render_frontmatter_status(&content, db_status)
            else {
                // The file changed between the unlocked diff and this write, so
                // nothing can be written: report the skip instead of counting a
                // resync that never landed.
                // Components joined with `/`: a separator never leaks the
                // platform's, and a backslash that is part of a Unix file name
                // survives because no byte is rewritten.
                let rel = rel_child
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                let path = format!("Works/{}/{rel}", request.work_ref);
                skipped.push(work_chapters::ReconcileSkip {
                    path,
                    reason: work_chapters::UNRENDERABLE_FRONTMATTER_REASON,
                });
                unrendered += 1;
                continue;
            };
            self.write_locked(
                WorkArtifactWrite {
                    workspace_root: request.workspace_root,
                    work_ref: request.work_ref,
                    rel_child,
                    content: rendered,
                    trusted_holder: None,
                },
                OverwritePolicy::Replace,
                None,
            )
            .await?;
        }
        let mut report =
            work_chapters::apply_reconcile_diff(&self.pool, request.work_id, request.now, diff)
                .await
                .map_err(|e| NexusApiError::Internal {
                    category: format!("DATABASE_ERROR: reconcile apply failed: {e}"),
                })?;
        // `to_report` counts every resync op; the ones skipped above wrote nothing.
        report.resynced = report.resynced.saturating_sub(unrendered);
        report.skipped = skipped;
        Ok(report)
    }

    /// The write itself, run while the caller holds the Work lock:
    /// boundary re-check → parent creation → durable atomic bytes.
    async fn write_locked(
        &self,
        write: WorkArtifactWrite<'_>,
        policy: OverwritePolicy,
        progress: Option<&WorkArtifactBatchProgress>,
    ) -> Result<(), WriteRefusal> {
        let target = write
            .workspace_root
            .join("Works")
            .join(write.work_ref)
            .join(write.rel_child);
        let escape = |target: &Path| NexusApiError::Forbidden {
            resource: format!(
                "file: path '{}' escapes the Works/{}/ boundary",
                target.display(),
                write.work_ref
            ),
        };

        let workspace_root = write.workspace_root.to_path_buf();
        let work_ref = write.work_ref.to_string();
        let probe_target = target.clone();
        tokio::task::spawn_blocking(move || {
            check_works_boundary(&workspace_root, &work_ref, &probe_target)
        })
        .await
        .map_err(|e| {
            WriteRefusal::before_write(NexusApiError::Internal {
                category: format!("PATH_GUARD_PANIC: path guard task panicked: {e}"),
            })
        })?
        .map_err(WriteRefusal::before_write)?;

        let Some(parent) = target.parent() else {
            return Err(WriteRefusal::before_write(escape(&target)));
        };
        create_parent_dirs(parent).await.map_err(|e| {
            WriteRefusal::before_write(NexusApiError::Internal {
                category: format!(
                    "DIR_CREATE_FAILED: failed to create directory {}: {e}",
                    parent.display()
                ),
            })
        })?;
        let no_replace = policy == OverwritePolicy::NoReplace;
        if no_replace {
            preflight_no_replace(parent, progress).await?;
        }
        let written = match progress {
            Some(progress) => {
                crate::content::fsync_write_atomic_reported_guarded(
                    target.clone(),
                    write.content,
                    progress,
                    no_replace,
                )
                .await
            }
            None => fsync_write_atomic_reported(target.clone(), write.content, no_replace).await,
        };
        written.map_err(|failure| {
            // A no-replace publication that found a target is a boundary
            // refusal, not a write failure: the existing file is untouched.
            if no_replace {
                if let Some(error) = no_replace_link_refusal(&target, &failure) {
                    return WriteRefusal::before_write(error);
                }
            }
            WriteRefusal {
                landed: failure.landed,
                error: NexusApiError::Internal {
                    category: format!(
                        "FILE_WRITE_FAILED: failed to write file {}: {}",
                        target.display(),
                        failure.error
                    ),
                },
            }
        })?;
        Ok(())
    }
}

/// Probe the publication filesystem before a no-replace artifact lands.
/// The probe registers with the batch receipt, so cancellation drains it before
/// rollback. Both names are exclusively owned and removed on every path.
/// EOPNOTSUPP/EINVAL are permanent capability refusals; ambiguous EPERM and
/// storage/transient failures keep their conservative classifications.
async fn preflight_no_replace(
    dir: &Path,
    progress: Option<&WorkArtifactBatchProgress>,
) -> Result<(), WriteRefusal> {
    preflight_no_replace_with(dir, progress, |source, target| {
        std::fs::hard_link(source, target)
    })
    .await
}

fn no_replace_preflight_error(
    target: &Path,
    error: &std::io::Error,
    no_hard_links: bool,
) -> NexusApiError {
    if matches!(
        error.kind(),
        std::io::ErrorKind::Unsupported | std::io::ErrorKind::InvalidInput
    ) || (no_hard_links && error.kind() == std::io::ErrorKind::PermissionDenied)
    {
        NexusApiError::Coded {
            code: "not_supported".into(),
            message: format!(
                "FILE_NO_REPLACE_UNSUPPORTED: no-replace Work writes require hard-link publication: {error}"
            ),
        }
    } else if error.kind() == std::io::ErrorKind::PermissionDenied {
        NexusApiError::Forbidden {
            resource: format!(
                "file: '{}': no-replace preflight: {error}",
                target.display()
            ),
        }
    } else {
        NexusApiError::Internal {
            category: format!("FILE_WRITE_FAILED: no-replace preflight: {error}"),
        }
    }
}

/// Linux filesystem IDs for filesystems without hard-link support. The
/// `statfs` result, not errno alone, makes an EPERM capability classification.
#[cfg(target_os = "linux")]
fn filesystem_lacks_hard_links(dir: &Path) -> bool {
    // Linux UAPI values; literals infer rustix's platform-specific FsWord.
    rustix::fs::statfs(dir).is_ok_and(|stat| matches!(stat.f_type, 0x0000_4d44 | 0x2011_bab0))
}

#[cfg(not(target_os = "linux"))]
const fn filesystem_lacks_hard_links(_dir: &Path) -> bool {
    false
}

async fn preflight_no_replace_with(
    dir: &Path,
    progress: Option<&WorkArtifactBatchProgress>,
    link: impl FnOnce(&Path, &Path) -> std::io::Result<()> + Send + 'static,
) -> Result<(), WriteRefusal> {
    let dir = dir.to_path_buf();
    let progress = progress.cloned();
    let registration = progress
        .as_ref()
        .map(WorkArtifactBatchProgress::register_publication);
    let result = tokio::task::spawn_blocking(move || {
        let _registration = registration;
        if progress
            .as_ref()
            .is_some_and(WorkArtifactBatchProgress::is_cancelled)
        {
            return Err(WriteRefusal::before_write(NexusApiError::Internal {
                category: "FILE_WRITE_FAILED: batch cancelled before no-replace preflight".into(),
            }));
        }
        let stem = format!(".nexus-no-replace-probe-{}", uuid::Uuid::new_v4());
        let source = dir.join(format!("{stem}.tmp"));
        let target = dir.join(format!("{stem}.target"));
        let source_file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&source)
            .map_err(|error| {
                WriteRefusal::before_write(NexusApiError::Internal {
                    category: format!("FILE_WRITE_FAILED: no-replace preflight: {error}"),
                })
            })?;
        let result = link(&source, &target).map_err(|error| {
            // EPERM alone is ambiguous. On Linux, statfs can prove that the
            // publication filesystem is VFAT/exFAT, whose link operation is
            // absent; a policy denial on any other filesystem stays Forbidden.
            let no_hard_links = cfg!(target_os = "linux")
                && error.kind() == std::io::ErrorKind::PermissionDenied
                && filesystem_lacks_hard_links(&dir);
            WriteRefusal::before_write(no_replace_preflight_error(&target, &error, no_hard_links))
        });
        drop(source_file);
        // Only a successful link makes the target ours to remove.
        if result.is_ok() {
            let _ = std::fs::remove_file(&target);
        }
        let _ = std::fs::remove_file(&source);
        if progress
            .as_ref()
            .is_some_and(WorkArtifactBatchProgress::is_cancelled)
        {
            return Err(WriteRefusal::before_write(NexusApiError::Internal {
                category: "FILE_WRITE_FAILED: batch cancelled during no-replace preflight".into(),
            }));
        }
        result
    })
    .await
    .map_err(|error| {
        WriteRefusal::before_write(NexusApiError::Internal {
            category: format!("FILE_WRITE_FAILED: no-replace preflight task panicked: {error}"),
        })
    })?;
    result
}

impl WorkArtifactPort for FsWorkArtifactPort {
    async fn commit(&self, write: WorkArtifactWrite<'_>) -> Result<(), NexusApiError> {
        self.commit_reported(write)
            .await
            .map_err(NexusApiError::from)
    }

    async fn commit_reported(&self, write: WorkArtifactWrite<'_>) -> Result<(), WriteRefusal> {
        Self::validate_rel_child(write.work_ref, write.rel_child)
            .map_err(WriteRefusal::before_write)?;
        let (creator_id, work_id) = self
            .resolve_work(write.work_ref)
            .await
            .map_err(WriteRefusal::before_write)?;
        if let Some(trusted) = write.trusted_holder {
            let fenced = nexus_local_db::runtime_lock::fence_runtime_lock(
                &self.pool,
                &creator_id,
                &work_id,
                trusted,
            )
            .await
            .map_err(|e| {
                WriteRefusal::before_write(NexusApiError::Internal {
                    category: format!("DATABASE_ERROR: runtime_lock fence failed: {e}"),
                })
            })?;
            if fenced {
                return self
                    .write_locked(write, OverwritePolicy::Replace, None)
                    .await;
            }
        }

        let lock = self
            .acquire_write_lock(&creator_id, &work_id)
            .await
            .map_err(WriteRefusal::before_write)?;
        let result = self
            .write_locked(write, OverwritePolicy::Replace, None)
            .await;
        lock.release().await;
        result
    }

    async fn commit_batch(
        &self,
        workspace_root: &Path,
        work_ref: &str,
        artifacts: Vec<(PathBuf, String, OverwritePolicy)>,
        progress: &WorkArtifactBatchProgress,
        trusted_holder: Option<&str>,
    ) -> Result<usize, BatchCommitError> {
        if artifacts.is_empty() {
            return Ok(0);
        }
        for (rel_child, _, _) in &artifacts {
            Self::validate_rel_child(work_ref, rel_child)
                .map_err(|error| BatchCommitError { landed: 0, error })?;
        }
        let (creator_id, work_id) = self
            .resolve_work(work_ref)
            .await
            .map_err(|error| BatchCommitError { landed: 0, error })?;
        if let Some(trusted) = trusted_holder {
            let fenced = nexus_local_db::runtime_lock::fence_runtime_lock(
                &self.pool,
                &creator_id,
                &work_id,
                trusted,
            )
            .await
            .map_err(|e| BatchCommitError {
                landed: 0,
                error: NexusApiError::Internal {
                    category: format!("DATABASE_ERROR: runtime_lock fence failed: {e}"),
                },
            })?;
            if fenced {
                return self
                    .write_all_locked(workspace_root, work_ref, artifacts, progress)
                    .await;
            }
        }
        let lock = self
            .acquire_write_lock(&creator_id, &work_id)
            .await
            .map_err(|error| BatchCommitError { landed: 0, error })?;
        let result = self
            .write_all_locked(workspace_root, work_ref, artifacts, progress)
            .await;
        lock.release().await;
        result
    }

    async fn reconcile(
        &self,
        request: WorkReconcile<'_>,
        recheck: &(dyn Fn() -> Result<(), NexusApiError> + Send + Sync),
    ) -> Result<ReconcileReport, NexusApiError> {
        validate_workspace_root(request.workspace_root)?;

        work_chapters::ensure_novel_profile(&self.pool, request.work_id)
            .await
            .map_err(|e| NexusApiError::Internal {
                category: format!("DATABASE_ERROR: reconcile profile gate failed: {e}"),
            })?;

        let diff = work_chapters::compute_reconcile_diff(
            &self.pool,
            request.work_id,
            request.work_ref,
            request.workspace_root,
        )
        .await
        .map_err(|e| NexusApiError::Internal {
            category: format!("DATABASE_ERROR: reconcile diff failed: {e}"),
        })?;
        if request.dry_run {
            tracing::info!(work_id = %request.work_id, work_ref = %request.work_ref, "dry-run reconcile");
            return Ok(diff.to_report());
        }

        recheck()?;
        let lock = RuntimeLockGuard::acquire(
            &self.pool,
            request.creator_id,
            request.work_id,
            request.holder_kind,
        )
        .await
        .map_err(NexusApiError::from)?;
        let acquired_at = chrono::Utc::now();
        tracing::info!(
            work_id = %request.work_id,
            acquired_at = %acquired_at.to_rfc3339(),
            pending_ops = diff.ops.len(),
            "runtime_lock: acquired for reconcile write phase"
        );

        let result = self.apply_reconcile(&request, &diff).await;

        lock.release().await;
        let held_ms = (chrono::Utc::now() - acquired_at).num_milliseconds().max(0);
        tracing::info!(
            work_id = %request.work_id,
            held_ms,
            "runtime_lock: released after reconcile write phase"
        );
        result
    }
}

/// One recorded intended write in a [`RecordingWorkArtifactPort`] log.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecordedMutation {
    /// The Work directory name the write addressed.
    pub work_ref: String,
    /// The artifact path below the Work root.
    pub rel_child: String,
    /// Byte length of the content that *would* have been written.
    pub bytes: usize,
    /// sha256 hex digest of the content (same convention as the tree digest).
    pub sha256: String,
}

/// Simulate/dry-run [`WorkArtifactPort`]: records intended mutations in
/// commit order and performs no filesystem, SQLite or lock operation.
///
/// Production defaults never select it: [`super::capabilities::ToolContext::new`]
/// and [`super::executor::WorkspaceCommitExecutor::new`] keep the filesystem
/// port, and only their `new_simulated` twins install this one — one selection
/// at the per-dispatch construction point covers every Work write below it.
pub(crate) struct RecordingWorkArtifactPort {
    mutations: std::sync::Mutex<Vec<RecordedMutation>>,
}

impl RecordingWorkArtifactPort {
    #[must_use]
    pub(crate) const fn new() -> Self {
        Self {
            mutations: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Append one recorded mutation; the recording arm shares this between the
    /// single write and the batch.
    fn record(&self, work_ref: &str, rel_child: &Path, content: &str) {
        let mut sha = Sha256::new();
        sha.update(content.as_bytes());
        let record = RecordedMutation {
            work_ref: work_ref.to_string(),
            rel_child: rel_child.display().to_string(),
            bytes: content.len(),
            sha256: hex::encode(sha.finalize()),
        };
        self.mutations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(record);
    }

    /// Snapshot of the log in commit order.
    #[must_use]
    pub(crate) fn mutations(&self) -> Vec<RecordedMutation> {
        self.mutations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl WorkArtifactPort for RecordingWorkArtifactPort {
    /// Record every entry but report zero landed artifacts.
    ///
    /// A recording run lands no bytes, so nothing changed the tree: a rollback
    /// must undo nothing and the shared progress must not advance.
    ///
    /// A `NoReplace` entry whose target already exists refuses before it — and
    /// everything after it — is recorded, exactly as the filesystem port does:
    /// a dry run must meet the same refusal the real run would.
    #[allow(clippy::unused_async_trait_impl)]
    async fn commit_batch(
        &self,
        workspace_root: &Path,
        work_ref: &str,
        artifacts: Vec<(PathBuf, String, OverwritePolicy)>,
        _progress: &WorkArtifactBatchProgress,
        _trusted_holder: Option<&str>,
    ) -> Result<usize, BatchCommitError> {
        for (rel_child, content, policy) in artifacts {
            if policy == OverwritePolicy::NoReplace {
                let target = workspace_root.join("Works").join(work_ref).join(&rel_child);
                if std::fs::symlink_metadata(&target).is_ok() {
                    return Err(BatchCommitError {
                        landed: 0,
                        error: NexusApiError::Forbidden {
                            resource: format!("file: '{}' already exists", target.display()),
                        },
                    });
                }
            }
            self.record(work_ref, &rel_child, &content);
        }
        Ok(0)
    }

    #[allow(clippy::unused_async_trait_impl)]
    async fn commit(&self, write: WorkArtifactWrite<'_>) -> Result<(), NexusApiError> {
        self.record(write.work_ref, write.rel_child, &write.content);
        Ok(())
    }

    #[allow(clippy::unused_async_trait_impl)]
    async fn reconcile(
        &self,
        _request: WorkReconcile<'_>,
        _recheck: &(dyn Fn() -> Result<(), NexusApiError> + Send + Sync),
    ) -> Result<ReconcileReport, NexusApiError> {
        Err(NexusApiError::Internal {
            category: "SIMULATE_UNSUPPORTED: reconcile requires the DB index and the recording \
                       port performs no read"
                .to_string(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const CREATOR: &str = "ctr_test";
    const WORK_ID: &str = "wrk_demo";
    const WORK_REF: &str = "demo";

    struct Fixture {
        _home: TempDir,
        workspace: TempDir,
        pool: SqlitePool,
        port: FsWorkArtifactPort,
    }

    async fn fixture(seed_work: bool) -> Fixture {
        fixture_selecting_workspace(seed_work, Some("default")).await
    }

    /// `active_slug: None` writes a config that records no workspace selection.
    async fn fixture_selecting_workspace(seed_work: bool, active_slug: Option<&str>) -> Fixture {
        let home = tempfile::tempdir().expect("temp home");
        let workspace = tempfile::tempdir().expect("temp workspace");
        let selection = active_slug.map_or_else(String::new, |slug| {
            format!("active_workspace_slug_by_creator = {{ {CREATOR} = \"{slug}\" }}\n")
        });
        let config = format!("active_creator_id = \"{CREATOR}\"\n{selection}");
        std::fs::write(home.path().join("config.toml"), config).expect("cli config");
        let pool = nexus_local_db::init_engine_pool(&home.path().join("state.db"))
            .await
            .expect("engine pool")
            .clone_pool();
        if seed_work {
            works::create_work(
                &pool,
                &crate::owner::fixtures::work_record(
                    WORK_ID,
                    CREATOR,
                    WORK_REF,
                    "My Novel",
                    "Write a great novel",
                    "A sci-fi thriller",
                ),
            )
            .await
            .expect("works row");
        }
        let port = FsWorkArtifactPort::new(pool.clone(), home.path().to_path_buf());
        Fixture {
            _home: home,
            workspace,
            pool,
            port,
        }
    }

    fn write<'a>(
        fixture: &'a Fixture,
        rel_child: &'a Path,
        content: &str,
    ) -> WorkArtifactWrite<'a> {
        WorkArtifactWrite {
            workspace_root: fixture.workspace.path(),
            work_ref: WORK_REF,
            rel_child,
            content: content.to_string(),
            trusted_holder: None,
        }
    }

    async fn holder(pool: &SqlitePool) -> Option<String> {
        sqlx::query_scalar("SELECT runtime_lock_holder FROM works WHERE work_id = ?")
            .bind(WORK_ID)
            .fetch_one(pool)
            .await
            .expect("holder read")
    }

    /// Record every `works.runtime_lock_holder` transition in this fixture's
    /// isolated database, so a batch test observes the real acquire/release
    /// sequence instead of a helper-local count.
    async fn record_lock_transitions(pool: &SqlitePool) {
        for sql in [
            "CREATE TABLE lock_transitions (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 old_holder TEXT,
                 new_holder TEXT
             )",
            "CREATE TRIGGER record_lock_transition
             AFTER UPDATE OF runtime_lock_holder ON works
             WHEN OLD.runtime_lock_holder IS NOT NEW.runtime_lock_holder
             BEGIN
                 INSERT INTO lock_transitions (old_holder, new_holder)
                 VALUES (OLD.runtime_lock_holder, NEW.runtime_lock_holder);
             END",
        ] {
            sqlx::query(sql)
                .execute(pool)
                .await
                .expect("lock transition recorder");
        }
    }

    async fn lock_transitions(pool: &SqlitePool) -> Vec<(Option<String>, Option<String>)> {
        sqlx::query_as("SELECT old_holder, new_holder FROM lock_transitions ORDER BY seq")
            .fetch_all(pool)
            .await
            .expect("lock transitions")
    }

    /// Exactly one acquire (`NULL → holder`) followed by one release
    /// (`holder → NULL`) of that same holder.
    fn assert_one_lock_cycle(transitions: &[(Option<String>, Option<String>)]) {
        assert_eq!(
            transitions.len(),
            2,
            "exactly one acquire and one release: {transitions:?}"
        );
        let (old, new) = &transitions[0];
        assert!(old.is_none(), "the cycle starts unheld: {transitions:?}");
        let holder = new.as_deref().expect("the first transition takes a holder");
        assert!(
            holder.starts_with("cli:tool:fs_write:"),
            "the batch's own holder: {holder}"
        );
        assert_eq!(
            transitions[1],
            (Some(holder.to_string()), None),
            "the release clears the holder the batch acquired"
        );
    }

    fn entry_names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read_dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn chapter_path(workspace: &Path, file: &str) -> PathBuf {
        workspace.join("Works/demo/Stories").join(file)
    }

    fn write_chapter(path: &Path, status: &str, body: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("stories dir");
        std::fs::write(
            path,
            format!("---\nchapter: 1\nstatus: {status}\n---\n{body}"),
        )
        .expect("chapter file");
    }

    async fn seed_chapter(pool: &SqlitePool, status: &str) {
        nexus_local_db::work_chapters::seed_chapters(
            pool,
            WORK_ID,
            WORK_REF,
            1,
            "2026-06-04T10:00:00Z",
        )
        .await
        .expect("seed chapters");
        nexus_local_db::work_chapters::update_status(
            pool,
            WORK_ID,
            1,
            1,
            status,
            None,
            "2026-06-04T10:00:00Z",
        )
        .await
        .expect("chapter status");
    }

    fn reconcile(fixture: &Fixture, dry_run: bool) -> WorkReconcile<'_> {
        WorkReconcile {
            workspace_root: fixture.workspace.path(),
            creator_id: CREATOR,
            work_id: WORK_ID,
            work_ref: WORK_REF,
            now: "2026-06-04T11:00:00Z",
            holder_kind: "core",
            dry_run,
        }
    }

    #[test]
    fn classify_work_path_matches_the_documented_shapes() {
        assert!(matches!(
            classify_work_path("notes/plain.md"),
            WorkPath::NonWork
        ));
        assert!(matches!(classify_work_path("Works"), WorkPath::NonWork));
        assert!(matches!(classify_work_path("Works/"), WorkPath::NonWork));
        assert!(matches!(
            classify_work_path("/Works/demo/x.md"),
            WorkPath::NonWork
        ));
        assert!(matches!(
            classify_work_path("works/demo/x.md"),
            WorkPath::CaseVariantWorks
        ));
        assert!(matches!(
            classify_work_path("WORKS/demo/x.md"),
            WorkPath::CaseVariantWorks
        ));
        assert!(matches!(
            classify_work_path("Works/demo"),
            WorkPath::WorkRoot { work_ref: "demo" }
        ));
        assert!(matches!(
            classify_work_path("Works/demo/"),
            WorkPath::WorkRoot { work_ref: "demo" }
        ));
        assert!(matches!(
            classify_work_path("Works/demo/../plain.md"),
            WorkPath::EscapedWork { work_ref: "demo" }
        ));
        match classify_work_path("Works/demo/Stories/ch1.md") {
            WorkPath::Artifact {
                work_ref,
                rel_child,
            } => {
                assert_eq!(work_ref, "demo");
                assert_eq!(rel_child, Path::new("Stories/ch1.md"));
            }
            other => panic!("expected an artifact, got {other:?}"),
        }
        assert!(matches!(
            classify_work_path("./notes/plain.md"),
            WorkPath::NonWork
        ));
        assert!(matches!(classify_work_path("./Works"), WorkPath::NonWork));
        assert!(matches!(
            classify_work_path("./works/demo/x.md"),
            WorkPath::CaseVariantWorks
        ));
        assert!(matches!(
            classify_work_path("./Works/demo"),
            WorkPath::WorkRoot { work_ref: "demo" }
        ));
        match classify_work_path("./Works/demo/Stories/ch1.md") {
            WorkPath::Artifact {
                work_ref,
                rel_child,
            } => {
                assert_eq!(work_ref, "demo");
                assert_eq!(rel_child, Path::new("Stories/ch1.md"));
            }
            other => panic!("expected an artifact, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn commit_writes_the_artifact_durably_and_creates_missing_parents() {
        let fixture = fixture(true).await;
        let rel_child = Path::new("Stories/volume-1/ch1.md");

        fixture
            .port
            .commit(write(&fixture, rel_child, "# Chapter 1\n"))
            .await
            .expect("commit");

        let target = fixture
            .workspace
            .path()
            .join("Works/demo/Stories/volume-1/ch1.md");
        assert_eq!(
            std::fs::read_to_string(&target).expect("read"),
            "# Chapter 1\n"
        );
        assert_eq!(
            entry_names(target.parent().expect("parent")),
            vec!["ch1.md".to_string()],
            "the atomic temp file is cleaned up"
        );
        assert_eq!(holder(&fixture.pool).await, None, "the lock is released");
    }

    #[tokio::test]
    async fn commit_without_a_works_row_is_forbidden() {
        let fixture = fixture(false).await;

        let error = fixture
            .port
            .commit(write(&fixture, Path::new("Stories/ch1.md"), "body"))
            .await
            .expect_err("a missing works row refuses");

        match error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("has no works row"), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(!fixture.workspace.path().join("Works/demo").exists());
    }

    #[tokio::test]
    async fn commit_refuses_an_unusable_recorded_workspace_selection() {
        let fixture = fixture_selecting_workspace(true, Some("..")).await;

        let error = fixture
            .port
            .commit(write(&fixture, Path::new("Stories/ch1.md"), "body"))
            .await
            .expect_err("an unusable recorded selection refuses");

        match error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("active workspace required"), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            !fixture.workspace.path().join("Works").exists(),
            "no byte or directory was created"
        );
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "no lock was taken for the refused Work"
        );
    }

    #[tokio::test]
    async fn commit_writes_without_a_recorded_workspace_selection() {
        for active_slug in [None, Some("")] {
            let fixture = fixture_selecting_workspace(true, active_slug).await;

            fixture
                .port
                .commit(write(
                    &fixture,
                    Path::new("Stories/ch1.md"),
                    "# Chapter 1\n",
                ))
                .await
                .expect("no recorded selection falls back to the default partition");

            assert_eq!(
                std::fs::read_to_string(fixture.workspace.path().join("Works/demo/Stories/ch1.md"))
                    .expect("read"),
                "# Chapter 1\n"
            );
            assert_eq!(holder(&fixture.pool).await, None, "the lock is released");
        }
    }

    #[tokio::test]
    async fn commit_refuses_a_child_that_leaves_the_work_tree() {
        let fixture = fixture(true).await;
        let absolute_child = fixture.workspace.path().join("outside.md");

        for rel_child in [
            PathBuf::from("../sibling/Stories/ch1.md"),
            absolute_child.clone(),
        ] {
            let error = fixture
                .port
                .commit(write(&fixture, rel_child.as_path(), "body"))
                .await
                .expect_err("a child outside Works/<work_ref>/ refuses");
            match error {
                NexusApiError::InvalidInput { field, reason } => {
                    assert_eq!(field, "rel_child");
                    assert!(reason.contains("Works/demo/"), "{reason}");
                }
                other => panic!("expected InvalidInput, got {other:?}"),
            }
        }

        assert!(
            !fixture.workspace.path().join("Works").exists(),
            "no directory may be created for a refused child"
        );
        assert!(
            !absolute_child.exists(),
            "an absolute child may not be written"
        );
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the refusal precedes the lock"
        );
    }

    #[tokio::test]
    async fn commit_refuses_a_foreign_lock_and_keeps_its_holder() {
        let fixture = fixture(true).await;
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            "cli:http:foreign",
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            false,
        )
        .await
        .expect("foreign lock");

        let error = fixture
            .port
            .commit(write(&fixture, Path::new("Stories/ch1.md"), "body"))
            .await
            .expect_err("a held lock refuses");

        match error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("work_locked"), "{resource}");
                assert!(resource.contains("cli:http:foreign"), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some("cli:http:foreign"),
            "the foreign holder is untouched"
        );
    }

    #[tokio::test]
    async fn commit_writes_under_a_schedule_holder_and_preserves_it() {
        let fixture = fixture(true).await;
        let schedule_holder = nexus_local_db::runtime_lock::schedule_holder("SCH20260611120000");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &schedule_holder,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        record_lock_transitions(&fixture.pool).await;

        let mut write = write(&fixture, Path::new("Stories/ch1.md"), "# Chapter 1\n");
        write.trusted_holder = Some(schedule_holder.as_str());
        fixture
            .port
            .commit(write)
            .await
            .expect("the owning schedule run writes under its own holder");

        assert_eq!(
            std::fs::read_to_string(fixture.workspace.path().join("Works/demo/Stories/ch1.md"))
                .expect("read"),
            "# Chapter 1\n"
        );
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(schedule_holder.as_str()),
            "the schedule holder is neither re-acquired nor released"
        );
        assert!(
            lock_transitions(&fixture.pool).await.is_empty(),
            "the owning run writes under the recorded holder without a transition"
        );
    }

    #[tokio::test]
    async fn commit_refuses_a_recorded_schedule_holder_for_an_untrusted_caller() {
        let fixture = fixture(true).await;
        let schedule_holder = nexus_local_db::runtime_lock::schedule_holder("SCH20260611120000");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &schedule_holder,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");

        let error = fixture
            .port
            .commit(write(&fixture, Path::new("Stories/ch1.md"), "body"))
            .await
            .expect_err("a recorded schedule holder is foreign to an untrusted caller");

        match error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("work_locked"), "{resource}");
                assert!(resource.contains(&schedule_holder), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/Stories/ch1.md")
                .exists(),
            "the refused write lands no file"
        );
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(schedule_holder.as_str()),
            "the recorded holder is untouched"
        );
    }

    #[tokio::test]
    async fn commit_refuses_a_foreign_schedule_holder() {
        let fixture = fixture(true).await;
        let recorded = nexus_local_db::runtime_lock::schedule_holder("SCH_A");
        let trusted = nexus_local_db::runtime_lock::schedule_holder("SCH_B");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &recorded,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");

        let mut write = write(&fixture, Path::new("Stories/ch1.md"), "body");
        write.trusted_holder = Some(trusted.as_str());
        let error = fixture
            .port
            .commit(write)
            .await
            .expect_err("another schedule holder is foreign");

        match error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("work_locked"), "{resource}");
                assert!(resource.contains(&recorded), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/Stories/ch1.md")
                .exists(),
            "the refused write lands no file"
        );
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(recorded.as_str()),
            "the recorded holder is untouched"
        );
    }

    /// Move the recorded lock timestamp past the default TTL so a
    /// `force_stale` acquisition can take it over.
    async fn age_lock(pool: &SqlitePool) {
        let past = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
        let patch = works::WorkPatch {
            runtime_lock_acquired_at: Some(Some(past)),
            ..Default::default()
        };
        works::patch_work(
            pool,
            CREATOR,
            WORK_ID,
            &patch,
            &chrono::Utc::now().to_rfc3339(),
        )
        .await
        .expect("age runtime lock");
    }

    #[tokio::test]
    async fn commit_with_trusted_holder_refuses_after_a_stale_takeover() {
        let fixture = fixture(true).await;
        let displaced = nexus_local_db::runtime_lock::schedule_holder("SCH_A");
        let takeover = nexus_local_db::runtime_lock::schedule_holder("SCH_B");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &displaced,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        age_lock(&fixture.pool).await;
        let acquired = nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &takeover,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("stale takeover");
        assert!(matches!(
            acquired,
            nexus_local_db::AcquireResult::Acquired { .. }
        ));

        let mut write = write(&fixture, Path::new("Stories/ch1.md"), "body");
        write.trusted_holder = Some(displaced.as_str());
        let error = fixture
            .port
            .commit(write)
            .await
            .expect_err("a displaced holder's fence fails");

        match error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("work_locked"), "{resource}");
                assert!(resource.contains(&takeover), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/Stories/ch1.md")
                .exists(),
            "no byte lands under a lost holder"
        );
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(takeover.as_str()),
            "the takeover holder is untouched"
        );
    }

    #[tokio::test]
    async fn commit_batch_with_trusted_holder_refuses_after_a_stale_takeover() {
        let fixture = fixture(true).await;
        let displaced = nexus_local_db::runtime_lock::schedule_holder("SCH_A");
        let takeover = nexus_local_db::runtime_lock::schedule_holder("SCH_B");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &displaced,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        age_lock(&fixture.pool).await;
        let acquired = nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &takeover,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("stale takeover");
        assert!(matches!(
            acquired,
            nexus_local_db::AcquireResult::Acquired { .. }
        ));

        let artifacts = vec![(
            PathBuf::from("Stories/ch1.md"),
            "body".to_string(),
            OverwritePolicy::Replace,
        )];
        let error = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                artifacts,
                &WorkArtifactBatchProgress::new(),
                Some(displaced.as_str()),
            )
            .await
            .expect_err("a displaced holder's batch fence fails");

        assert_eq!(error.landed, 0, "no artifact lands under a lost holder");
        match error.error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("work_locked"), "{resource}");
                assert!(resource.contains(&takeover), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/Stories/ch1.md")
                .exists(),
            "the batch writes no byte under a lost holder"
        );
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(takeover.as_str()),
            "the takeover holder is untouched"
        );
    }

    #[tokio::test]
    async fn commit_with_trusted_holder_refreshes_an_aged_holder_without_takeover() {
        let fixture = fixture(true).await;
        let schedule_holder = nexus_local_db::runtime_lock::schedule_holder("SCH_A");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &schedule_holder,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        age_lock(&fixture.pool).await;

        let mut write = write(&fixture, Path::new("Stories/ch1.md"), "# Chapter 1\n");
        write.trusted_holder = Some(schedule_holder.as_str());
        fixture
            .port
            .commit(write)
            .await
            .expect("the recorded holder fences and writes");

        assert_eq!(
            std::fs::read_to_string(fixture.workspace.path().join("Works/demo/Stories/ch1.md"))
                .expect("read"),
            "# Chapter 1\n"
        );
        let work = works::get_work(&fixture.pool, CREATOR, WORK_ID)
            .await
            .expect("read work")
            .expect("work row");
        assert_eq!(
            work.runtime_lock_holder.as_deref(),
            Some(schedule_holder.as_str())
        );
        assert!(
            !nexus_local_db::is_lock_stale(&work, nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS),
            "the fence refreshed the held timestamp"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn commit_with_trusted_holder_races_a_stale_takeover_without_writing_under_the_loser() {
        let fixture = fixture(true).await;
        for i in 0..10 {
            let incumbent = nexus_local_db::runtime_lock::schedule_holder(&format!("SCH_I{i}"));
            let contender = nexus_local_db::runtime_lock::schedule_holder(&format!("SCH_C{i}"));
            nexus_local_db::acquire_runtime_lock(
                &fixture.pool,
                CREATOR,
                WORK_ID,
                &incumbent,
                nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
                true,
            )
            .await
            .expect("incumbent lock");
            age_lock(&fixture.pool).await;

            let rel_child = PathBuf::from(format!("Stories/race-{i}.md"));
            let target = fixture.workspace.path().join("Works/demo").join(&rel_child);
            let barrier = tokio::sync::Barrier::new(2);
            let commit = async {
                barrier.wait().await;
                fixture
                    .port
                    .commit_reported(WorkArtifactWrite {
                        workspace_root: fixture.workspace.path(),
                        work_ref: WORK_REF,
                        rel_child: &rel_child,
                        content: format!("body {i}"),
                        trusted_holder: Some(incumbent.as_str()),
                    })
                    .await
            };
            let takeover = async {
                barrier.wait().await;
                nexus_local_db::acquire_runtime_lock(
                    &fixture.pool,
                    CREATOR,
                    WORK_ID,
                    &contender,
                    nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
                    true,
                )
                .await
                .expect("takeover attempt")
            };
            let (commit_result, takeover_result) = tokio::join!(commit, takeover);
            let recorded = holder(&fixture.pool).await;

            match commit_result {
                Ok(()) => {
                    assert!(
                        matches!(
                            takeover_result,
                            nexus_local_db::AcquireResult::Locked { .. }
                        ),
                        "iteration {i}: the fence refresh blocks the stale takeover"
                    );
                    assert_eq!(
                        recorded.as_deref(),
                        Some(incumbent.as_str()),
                        "iteration {i}: the fenced holder still owns the lock"
                    );
                    assert!(target.exists(), "iteration {i}: the fenced write landed");
                }
                Err(refusal) => {
                    assert!(!refusal.landed, "iteration {i}: a refusal lands nothing");
                    match refusal.error {
                        NexusApiError::Forbidden { resource } => {
                            assert!(resource.contains("work_locked"), "{resource}");
                            assert!(resource.contains(&contender), "{resource}");
                        }
                        other => panic!("expected Forbidden, got {other:?}"),
                    }
                    assert!(
                        matches!(
                            takeover_result,
                            nexus_local_db::AcquireResult::Acquired { .. }
                        ),
                        "iteration {i}: a lost fence means the takeover won"
                    );
                    assert_eq!(
                        recorded.as_deref(),
                        Some(contender.as_str()),
                        "iteration {i}: the takeover holder owns the lock"
                    );
                    assert!(!target.exists(), "iteration {i}: no write under the loser");
                }
            }

            let recorded = recorded.expect("a holder remains after the race");
            nexus_local_db::release_runtime_lock(&fixture.pool, CREATOR, WORK_ID, &recorded)
                .await
                .expect("release race holder");
        }
    }

    #[tokio::test]
    async fn commit_batch_writes_every_artifact_under_one_lock() {
        let fixture = fixture(true).await;
        record_lock_transitions(&fixture.pool).await;
        let artifacts = vec![
            (
                PathBuf::from("Stories/ch1.md"),
                "# One\n".to_string(),
                OverwritePolicy::Replace,
            ),
            (
                PathBuf::from("Stories/ch2.md"),
                "# Two\n".to_string(),
                OverwritePolicy::Replace,
            ),
            (
                PathBuf::from("README.md"),
                "# Demo\n".to_string(),
                OverwritePolicy::Replace,
            ),
        ];

        let landed = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                artifacts,
                &WorkArtifactBatchProgress::new(),
                None,
            )
            .await
            .expect("batch commit");
        assert_eq!(landed, 3, "every artifact of the batch landed");

        for (rel, expected) in [
            ("Stories/ch1.md", "# One\n"),
            ("Stories/ch2.md", "# Two\n"),
            ("README.md", "# Demo\n"),
        ] {
            assert_eq!(
                std::fs::read_to_string(fixture.workspace.path().join("Works/demo").join(rel))
                    .expect("read"),
                expected
            );
        }
        assert_eq!(holder(&fixture.pool).await, None, "the lock is released");
        assert_one_lock_cycle(&lock_transitions(&fixture.pool).await);
    }

    #[tokio::test]
    async fn commit_batch_with_no_artifacts_writes_nothing_and_acquires_no_lock() {
        // No works row: an empty batch must not even resolve the Work.
        let fixture = fixture(false).await;
        record_lock_transitions(&fixture.pool).await;

        let landed = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                Vec::new(),
                &WorkArtifactBatchProgress::new(),
                None,
            )
            .await
            .expect("an empty batch is a no-op");
        assert_eq!(landed, 0, "an empty batch lands nothing");

        assert!(!fixture.workspace.path().join("Works").exists());
        assert!(
            lock_transitions(&fixture.pool).await.is_empty(),
            "no holder transition is recorded"
        );
    }

    #[tokio::test]
    async fn commit_batch_refuses_an_invalid_later_child_before_any_write() {
        let fixture = fixture(true).await;
        record_lock_transitions(&fixture.pool).await;
        let absolute_child = fixture.workspace.path().join("outside.md");

        for invalid in [PathBuf::from("../sibling/ch2.md"), absolute_child.clone()] {
            let artifacts = vec![
                (
                    PathBuf::from("Stories/ch1.md"),
                    "body".to_string(),
                    OverwritePolicy::Replace,
                ),
                (invalid, "body".to_string(), OverwritePolicy::Replace),
            ];
            let error = fixture
                .port
                .commit_batch(
                    fixture.workspace.path(),
                    WORK_REF,
                    artifacts,
                    &WorkArtifactBatchProgress::new(),
                    None,
                )
                .await
                .expect_err("an invalid child refuses the batch");
            assert_eq!(error.landed, 0, "a shape refusal precedes every byte");
            match error.error {
                NexusApiError::InvalidInput { field, reason } => {
                    assert_eq!(field, "rel_child");
                    assert!(reason.contains("Works/demo/"), "{reason}");
                }
                other => panic!("expected InvalidInput, got {other:?}"),
            }
        }

        assert!(
            !fixture.workspace.path().join("Works").exists(),
            "no byte of the valid prefix is written"
        );
        assert!(!absolute_child.exists(), "no absolute child is written");
        assert!(
            lock_transitions(&fixture.pool).await.is_empty(),
            "the shape refusal precedes the lock, so no holder transition is recorded"
        );
        assert_eq!(holder(&fixture.pool).await, None);
    }

    #[tokio::test]
    async fn commit_batch_releases_the_lock_when_a_later_write_fails() {
        let fixture = fixture(true).await;
        record_lock_transitions(&fixture.pool).await;
        std::fs::create_dir_all(fixture.workspace.path().join("Works/demo")).expect("work dir");
        std::fs::write(fixture.workspace.path().join("Works/demo/Stories"), b"file")
            .expect("blocking file");
        let artifacts = vec![
            (
                PathBuf::from("Good/ch1.md"),
                "# One\n".to_string(),
                OverwritePolicy::Replace,
            ),
            (
                PathBuf::from("Stories/ch2.md"),
                "# Two\n".to_string(),
                OverwritePolicy::Replace,
            ),
        ];

        let error = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                artifacts,
                &WorkArtifactBatchProgress::new(),
                None,
            )
            .await
            .expect_err("the second write fails");

        assert_eq!(
            error.landed, 1,
            "the port reports the one artifact that landed"
        );
        match error.error {
            NexusApiError::Internal { category } => {
                assert!(category.starts_with("DIR_CREATE_FAILED"), "{category}");
            }
            other => panic!("expected Internal, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(fixture.workspace.path().join("Works/demo/Good/ch1.md"))
                .expect("read"),
            "# One\n",
            "the prefix write landed under the batch lock"
        );
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the lock is released on the error path"
        );
        assert_one_lock_cycle(&lock_transitions(&fixture.pool).await);
    }

    #[tokio::test]
    async fn commit_batch_refuses_a_recorded_schedule_holder() {
        let fixture = fixture(true).await;
        let schedule_holder = nexus_local_db::runtime_lock::schedule_holder("SCH20260611120000");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &schedule_holder,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        record_lock_transitions(&fixture.pool).await;
        let artifacts = vec![
            (
                PathBuf::from("Stories/ch1.md"),
                "# One\n".to_string(),
                OverwritePolicy::Replace,
            ),
            (
                PathBuf::from("README.md"),
                "# Demo\n".to_string(),
                OverwritePolicy::Replace,
            ),
        ];

        let error = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                artifacts,
                &WorkArtifactBatchProgress::new(),
                None,
            )
            .await
            .expect_err("a recorded schedule holder blocks a batch");

        assert_eq!(error.landed, 0, "no artifact landed");
        match error.error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("work_locked"), "{resource}");
                assert!(resource.contains(&schedule_holder), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/Stories/ch1.md")
                .exists(),
            "the refused batch lands no file"
        );
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/README.md")
                .exists(),
            "the refused batch lands no file"
        );
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(schedule_holder.as_str()),
            "the recorded holder is untouched"
        );
        assert!(
            lock_transitions(&fixture.pool).await.is_empty(),
            "the refusal never changed the holder"
        );
    }

    #[tokio::test]
    async fn commit_batch_writes_under_the_owning_schedule_run_holder() {
        let fixture = fixture(true).await;
        let schedule_holder = nexus_local_db::runtime_lock::schedule_holder("SCH20260611120000");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &schedule_holder,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        record_lock_transitions(&fixture.pool).await;
        let artifacts = vec![
            (
                PathBuf::from("Stories/ch1.md"),
                "# One\n".to_string(),
                OverwritePolicy::Replace,
            ),
            (
                PathBuf::from("README.md"),
                "# Demo\n".to_string(),
                OverwritePolicy::Replace,
            ),
        ];

        let landed = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                artifacts,
                &WorkArtifactBatchProgress::new(),
                Some(schedule_holder.as_str()),
            )
            .await
            .expect("the owning schedule run writes under its own holder");
        assert_eq!(landed, 2, "every artifact of the batch landed");

        for (rel, expected) in [("Stories/ch1.md", "# One\n"), ("README.md", "# Demo\n")] {
            assert_eq!(
                std::fs::read_to_string(fixture.workspace.path().join("Works/demo").join(rel))
                    .expect("read"),
                expected
            );
        }
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(schedule_holder.as_str()),
            "the schedule holder is neither re-acquired nor released"
        );
        assert!(
            lock_transitions(&fixture.pool).await.is_empty(),
            "the owning run writes under the recorded holder without a transition"
        );
    }

    #[tokio::test]
    async fn commit_batch_refuses_a_foreign_schedule_holder() {
        let fixture = fixture(true).await;
        let recorded = nexus_local_db::runtime_lock::schedule_holder("SCH_A");
        let trusted = nexus_local_db::runtime_lock::schedule_holder("SCH_B");
        nexus_local_db::acquire_runtime_lock(
            &fixture.pool,
            CREATOR,
            WORK_ID,
            &recorded,
            nexus_local_db::DEFAULT_RUNTIME_LOCK_TTL_SECS,
            true,
        )
        .await
        .expect("schedule lock");
        record_lock_transitions(&fixture.pool).await;
        let artifacts = vec![(
            PathBuf::from("Stories/ch1.md"),
            "# One\n".to_string(),
            OverwritePolicy::Replace,
        )];

        let error = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                artifacts,
                &WorkArtifactBatchProgress::new(),
                Some(trusted.as_str()),
            )
            .await
            .expect_err("another schedule holder is foreign to the batch");

        assert_eq!(error.landed, 0, "no artifact landed");
        match error.error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("work_locked"), "{resource}");
                assert!(resource.contains(&recorded), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/Stories/ch1.md")
                .exists(),
            "the refused batch lands no file"
        );
        assert_eq!(
            holder(&fixture.pool).await.as_deref(),
            Some(recorded.as_str()),
            "the recorded holder is untouched"
        );
        assert!(
            lock_transitions(&fixture.pool).await.is_empty(),
            "the refusal never changed the holder"
        );
    }

    /// Bounded fault injection at the write boundary: the artifact's bytes are
    /// renamed into place, then the writer reports a post-rename failure. The
    /// batch must count it as landed — so a caller rolls it back — and release
    /// the lock, instead of hiding published bytes behind an "unlanded" refusal.
    #[tokio::test]
    async fn commit_batch_counts_a_failed_but_renamed_artifact() {
        let fixture = fixture(true).await;
        record_lock_transitions(&fixture.pool).await;
        let target = fixture.workspace.path().join("Works/demo/README.md");
        std::fs::create_dir_all(target.parent().expect("target parent")).expect("work dir");
        std::fs::write(&target, "# user\n").expect("seed user file");
        crate::content::inject_post_rename_failure(&target);
        let progress = WorkArtifactBatchProgress::new();

        let error = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                vec![
                    (
                        PathBuf::from("README.md"),
                        "# template\n".to_string(),
                        OverwritePolicy::Replace,
                    ),
                    (
                        PathBuf::from("Stories/ch1.md"),
                        "# one\n".to_string(),
                        OverwritePolicy::Replace,
                    ),
                ],
                &progress,
                None,
            )
            .await
            .expect_err("the injected post-rename failure stops the batch");

        assert_eq!(
            error.landed, 1,
            "the renamed artifact changed the tree and must be counted"
        );
        assert_eq!(
            progress.observed(),
            1,
            "the receipt reports the same prefix while the batch runs"
        );
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "# template\n",
            "the injected failure happens after the rename, so the bytes landed"
        );
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/Stories/ch1.md")
                .exists(),
            "nothing after the failure is written"
        );
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the lock is released after the failure"
        );
        assert_one_lock_cycle(&lock_transitions(&fixture.pool).await);
    }

    /// A receipt cancelled before the batch reaches the port refuses every
    /// publication: no artifact lands, the count stays zero, and nothing is
    /// left for a rollback to clean up.
    #[tokio::test]
    async fn a_cancelled_receipt_refuses_publication() {
        let fixture = fixture(true).await;
        record_lock_transitions(&fixture.pool).await;
        let progress = WorkArtifactBatchProgress::new();
        assert_eq!(
            progress.cancel_and_observed(),
            0,
            "the receipt starts with nothing landed"
        );

        let error = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                vec![(
                    PathBuf::from("README.md"),
                    "# template\n".to_string(),
                    OverwritePolicy::Replace,
                )],
                &progress,
                None,
            )
            .await
            .expect_err("a cancelled receipt refuses the publication");

        assert_eq!(error.landed, 0, "nothing is reported as landed");
        assert_eq!(progress.observed(), 0, "the receipt stays at zero");
        assert!(
            !fixture
                .workspace
                .path()
                .join("Works/demo/README.md")
                .exists(),
            "no file appears after the cancellation"
        );
        let leftovers: Vec<String> = std::fs::read_dir(fixture.workspace.path().join("Works/demo"))
            .map_or_default(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|name| name.starts_with(".nexus-atomic-"))
                    .collect()
            });
        assert!(
            leftovers.is_empty(),
            "the refused worker leaves no temp behind: {leftovers:?}"
        );
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the refused batch releases its lock"
        );
    }

    /// A recording batch records every entry but lands nothing: the receipt does
    /// not advance and no Work tree appears, so a rollback would undo nothing.
    #[tokio::test]
    async fn recording_batch_records_every_entry_and_reports_nothing_landed() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        let progress = WorkArtifactBatchProgress::new();
        let port = RecordingWorkArtifactPort::new();

        let landed = port
            .commit_batch(
                workspace.path(),
                WORK_REF,
                vec![
                    (
                        PathBuf::from("README.md"),
                        "# template\n".to_string(),
                        OverwritePolicy::Replace,
                    ),
                    (
                        PathBuf::from("AGENTS.md"),
                        "# rules\n".to_string(),
                        OverwritePolicy::NoReplace,
                    ),
                ],
                &progress,
                None,
            )
            .await
            .expect("a recording batch records without publishing");

        assert_eq!(landed, 0, "a recording batch lands no bytes");
        assert_eq!(progress.observed(), 0, "the receipt does not advance");
        let recorded = port.mutations();
        let names: Vec<&str> = recorded.iter().map(|m| m.rel_child.as_str()).collect();
        assert_eq!(
            names,
            ["README.md", "AGENTS.md"],
            "every entry is recorded in batch order"
        );
        assert!(
            !workspace.path().join("Works").exists(),
            "no Work tree is created"
        );
    }

    /// A dry run meets the same `NoReplace` refusal the real run would: an
    /// existing target refuses before it — or anything after it — is recorded.
    #[tokio::test]
    async fn recording_batch_refuses_an_existing_no_replace_target() {
        let workspace = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(workspace.path().join("Works/demo")).expect("work dir");
        std::fs::write(workspace.path().join("Works/demo/README.md"), "# user\n")
            .expect("existing target");
        let port = RecordingWorkArtifactPort::new();

        let error = port
            .commit_batch(
                workspace.path(),
                WORK_REF,
                vec![
                    (
                        PathBuf::from("README.md"),
                        "# template\n".to_string(),
                        OverwritePolicy::NoReplace,
                    ),
                    (
                        PathBuf::from("AGENTS.md"),
                        "# rules\n".to_string(),
                        OverwritePolicy::Replace,
                    ),
                ],
                &WorkArtifactBatchProgress::new(),
                None,
            )
            .await
            .expect_err("an existing no-replace target is refused");

        assert_eq!(error.landed, 0, "a recording run lands nothing");
        match error.error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("already exists"), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(
            port.mutations().is_empty(),
            "the refused entry and everything after it stay unrecorded"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path().join("Works/demo/README.md")).expect("read"),
            "# user\n",
            "the existing file is left untouched"
        );
    }

    /// A receipt-less no-replace write refuses an existing target: the
    /// single-file path must keep the boundary the gated batch path has.
    #[tokio::test]
    async fn a_no_replace_write_without_a_receipt_refuses_an_existing_target() {
        let fixture = fixture(false).await;
        std::fs::create_dir_all(fixture.workspace.path().join("Works/demo")).expect("work dir");
        let target = fixture.workspace.path().join("Works/demo/README.md");
        std::fs::write(&target, "# user\n").expect("existing target");

        let refusal = fixture
            .port
            .write_locked(
                write(&fixture, Path::new("README.md"), "# scaffold\n"),
                OverwritePolicy::NoReplace,
                None,
            )
            .await
            .expect_err("an existing no-replace target is refused");

        assert!(!refusal.landed, "the refusal published nothing");
        match refusal.error {
            NexusApiError::Forbidden { resource } => {
                assert!(resource.contains("already exists"), "{resource}");
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&target).expect("read"),
            "# user\n",
            "the existing file is untouched"
        );
    }

    /// The one-per-batch capability probe publishes no artifact and removes
    /// both of its exclusively owned names.
    #[tokio::test]
    async fn a_no_replace_preflight_leaves_no_files_behind() {
        let fixture = fixture(true).await;
        let work = fixture.workspace.path().join("Works/demo");
        std::fs::create_dir_all(&work).expect("work root");
        preflight_no_replace_with(&work, None, |source, target| {
            std::fs::hard_link(source, target)
        })
        .await
        .unwrap_or_else(|refusal| panic!("probe refused: {:?}", refusal.error));
        assert!(work.is_dir(), "the work root exists");
        assert_eq!(
            std::fs::read_dir(&work).expect("read work root").count(),
            0,
            "the capability probe cleans up both names"
        );
    }

    /// An unsupported filesystem is refused by the preflight, before any
    /// artifact can land, and the probe's own files are still removed.
    #[tokio::test]
    async fn a_no_replace_preflight_refuses_unsupported_without_residue() {
        let dir = tempfile::tempdir().expect("temp dir");
        let refusal = preflight_no_replace_with(dir.path(), None, |_, _| {
            Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
        })
        .await
        .expect_err("hard-link capability refusal");
        assert!(!refusal.landed, "the probe publishes no artifact");

        match refusal.error {
            NexusApiError::Coded { code, message } => {
                assert_eq!(code, "not_supported");
                assert!(message.contains("FILE_NO_REPLACE_UNSUPPORTED"), "{message}");
            }
            other => panic!("expected not_supported, got {other:?}"),
        }
        assert_eq!(
            std::fs::read_dir(dir.path())
                .expect("read probe dir")
                .count(),
            0,
            "the failed probe cleans up its source"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_no_replace_preflight_distinguishes_eperm_from_eacces() {
        let dir = tempfile::tempdir().expect("temp dir");
        let refusal = preflight_no_replace_with(dir.path(), None, |_, _| {
            Err(std::io::Error::from_raw_os_error(1))
        })
        .await
        .expect_err("capability refusal");
        match refusal.error {
            NexusApiError::Forbidden { .. } => {}
            other => panic!("ambiguous EPERM must not claim permanent support, got {other:?}"),
        }

        let refusal = preflight_no_replace_with(dir.path(), None, |_, _| {
            Err(std::io::Error::from_raw_os_error(13))
        })
        .await
        .expect_err("permission refusal");
        match refusal.error {
            NexusApiError::Forbidden { .. } => {}
            other => panic!("EACCES must be forbidden, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_no_replace_preflight_uses_filesystem_evidence_for_eperm() {
        let target = Path::new("Works/demo/README.md");
        match no_replace_preflight_error(target, &std::io::Error::from_raw_os_error(1), true) {
            NexusApiError::Coded { code, .. } => assert_eq!(code, "not_supported"),
            other => panic!("known filesystem capability must be unsupported, got {other:?}"),
        }
        match no_replace_preflight_error(target, &std::io::Error::from_raw_os_error(1), false) {
            NexusApiError::Forbidden { .. } => {}
            other => panic!("ambiguous EPERM must stay forbidden, got {other:?}"),
        }
        match no_replace_preflight_error(
            target,
            &std::io::Error::from(std::io::ErrorKind::StorageFull),
            true,
        ) {
            NexusApiError::Internal { category } => {
                assert!(category.starts_with("FILE_WRITE_FAILED"), "{category}");
            }
            other => panic!("storage failure must stay internal, got {other:?}"),
        }
    }

    /// Cancellation waits for an in-flight probe and leaves no probe files.
    #[tokio::test]
    async fn a_cancelled_no_replace_preflight_settles_without_residue() {
        let dir = tempfile::tempdir().expect("temp dir");
        let progress = WorkArtifactBatchProgress::new();
        let probe_progress = progress.clone();
        let probe_dir = dir.path().to_path_buf();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let probe = async move {
            preflight_no_replace_with(&probe_dir, Some(&probe_progress), move |_, _| {
                started_tx.send(()).expect("started");
                release_rx.recv().expect("release");
                Ok(())
            })
            .await
        };
        let handle = tokio::spawn(probe);
        tokio::task::spawn_blocking(move || started_rx.recv().expect("probe started"))
            .await
            .expect("started");
        progress.cancel_signal();
        release_tx.send(()).expect("released");
        handle
            .await
            .expect("probe task")
            .expect_err("cancelled preflight refuses");
        assert_eq!(
            std::fs::read_dir(dir.path())
                .expect("read probe dir")
                .count(),
            0,
            "settled probe leaves no files"
        );
    }

    /// A no-replace refusal is classified from the link stage's I/O kind: an
    /// existing target and a permission denial stay forbidden, only a
    /// filesystem that cannot hard-link gets the permanent unsupported
    /// refusal, and every storage/transient failure stays a write failure.
    #[test]
    fn a_no_replace_link_refusal_is_classified_by_its_io_kind() {
        let target = Path::new("Works/demo/README.md");
        let failure = |kind| AtomicWriteFailure {
            landed: false,
            error: std::io::Error::from(kind),
            link_refused: true,
        };

        for (kind, expected) in [
            (std::io::ErrorKind::AlreadyExists, "already exists"),
            (std::io::ErrorKind::PermissionDenied, "permission denied"),
        ] {
            match no_replace_link_refusal(target, &failure(kind)) {
                Some(NexusApiError::Forbidden { resource }) => {
                    assert!(resource.contains(expected), "{kind:?}: {resource}");
                }
                other => panic!("{kind:?}: expected Forbidden, got {other:?}"),
            }
        }

        for kind in [
            std::io::ErrorKind::Unsupported,
            std::io::ErrorKind::InvalidInput,
        ] {
            match no_replace_link_refusal(target, &failure(kind)) {
                Some(NexusApiError::Coded { code, message }) => {
                    assert_eq!(code, "not_supported", "{kind:?}");
                    assert!(
                        message.contains("FILE_NO_REPLACE_UNSUPPORTED"),
                        "{kind:?}: {message}"
                    );
                }
                other => {
                    panic!("{kind:?}: expected the unsupported classification, got {other:?}")
                }
            }
        }

        for kind in [
            std::io::ErrorKind::StorageFull,
            std::io::ErrorKind::QuotaExceeded,
            std::io::ErrorKind::TooManyLinks,
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::NotADirectory,
            std::io::ErrorKind::Other,
        ] {
            match no_replace_link_refusal(target, &failure(kind)) {
                Some(NexusApiError::Internal { category }) => {
                    assert!(
                        category.starts_with("FILE_WRITE_FAILED"),
                        "{kind:?}: {category}"
                    );
                }
                other => panic!("{kind:?}: expected Internal FILE_WRITE_FAILED, got {other:?}"),
            }
        }

        assert!(
            no_replace_link_refusal(
                target,
                &AtomicWriteFailure {
                    landed: false,
                    error: std::io::Error::from(std::io::ErrorKind::Unsupported),
                    link_refused: false,
                }
            )
            .is_none(),
            "a failure outside the link stage is not a no-replace refusal"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commit_batch_refuses_a_symlink_escape_and_releases_the_lock() {
        let fixture = fixture(true).await;
        record_lock_transitions(&fixture.pool).await;
        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::create_dir_all(fixture.workspace.path().join("Works/demo")).expect("work dir");
        std::os::unix::fs::symlink(
            outside.path(),
            fixture.workspace.path().join("Works/demo/Leak"),
        )
        .expect("symlink");
        let artifacts = vec![
            (
                PathBuf::from("Good/ch1.md"),
                "# One\n".to_string(),
                OverwritePolicy::Replace,
            ),
            (
                PathBuf::from("Leak/pwned.md"),
                "body".to_string(),
                OverwritePolicy::Replace,
            ),
        ];

        let error = fixture
            .port
            .commit_batch(
                fixture.workspace.path(),
                WORK_REF,
                artifacts,
                &WorkArtifactBatchProgress::new(),
                None,
            )
            .await
            .expect_err("an escaping symlink refuses");

        assert_eq!(
            error.landed, 1,
            "the prefix artifact landed before the symlink was refused"
        );
        match error.error {
            NexusApiError::Forbidden { resource } => {
                assert!(
                    resource.contains("escapes the Works/demo/ boundary"),
                    "{resource}"
                );
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(!outside.path().join("pwned.md").exists());
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the lock is released on the refusal path"
        );
        assert_one_lock_cycle(&lock_transitions(&fixture.pool).await);
    }

    #[tokio::test]
    async fn commit_releases_the_lock_when_the_write_fails() {
        let fixture = fixture(true).await;
        std::fs::create_dir_all(fixture.workspace.path().join("Works/demo")).expect("work dir");
        std::fs::write(fixture.workspace.path().join("Works/demo/Stories"), b"file")
            .expect("blocking file");

        let error = fixture
            .port
            .commit(write(&fixture, Path::new("Stories/ch1.md"), "body"))
            .await
            .expect_err("the write fails");

        match error {
            NexusApiError::Internal { category } => {
                assert!(category.starts_with("DIR_CREATE_FAILED"), "{category}");
            }
            other => panic!("expected Internal, got {other:?}"),
        }
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the lock is released on the error path"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commit_refuses_symlinks_aliasing_the_first_write_ancestors() {
        for link_to_works_dir in [false, true] {
            let fixture = fixture(true).await;
            std::fs::create_dir_all(fixture.workspace.path().join("Works/demo")).expect("work dir");
            let link_target = if link_to_works_dir {
                fixture.workspace.path().join("Works")
            } else {
                fixture.workspace.path().to_path_buf()
            };
            std::os::unix::fs::symlink(
                &link_target,
                fixture.workspace.path().join("Works/demo/Leak"),
            )
            .expect("symlink");

            let error = fixture
                .port
                .commit(write(&fixture, Path::new("Leak/notes/x.md"), "body"))
                .await
                .expect_err("an ancestor alias refuses");

            match error {
                NexusApiError::Forbidden { resource } => {
                    assert!(
                        resource.contains("escapes the Works/demo/ boundary"),
                        "{resource}"
                    );
                }
                other => panic!("expected Forbidden, got {other:?}"),
            }
            assert_eq!(
                entry_names(&fixture.workspace.path().join("Works")),
                vec!["demo".to_string()],
                "no sibling Work entry was created through the alias"
            );
            assert!(
                !fixture.workspace.path().join("notes").exists(),
                "no workspace-root byte was created through the alias"
            );
            assert!(
                !fixture.workspace.path().join("Works/demo/notes").exists(),
                "no Work byte was created below the refused alias"
            );
            assert_eq!(
                holder(&fixture.pool).await,
                None,
                "the lock is released on the refusal path"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commit_refuses_a_symlink_out_of_the_work_subtree() {
        let fixture = fixture(true).await;
        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::create_dir_all(fixture.workspace.path().join("Works/demo")).expect("work dir");
        std::os::unix::fs::symlink(
            outside.path(),
            fixture.workspace.path().join("Works/demo/Leak"),
        )
        .expect("symlink");

        let error = fixture
            .port
            .commit(write(&fixture, Path::new("Leak/pwned.md"), "body"))
            .await
            .expect_err("an escaping symlink refuses");

        match error {
            NexusApiError::Forbidden { resource } => {
                assert!(
                    resource.contains("escapes the Works/demo/ boundary"),
                    "{resource}"
                );
            }
            other => panic!("expected Forbidden, got {other:?}"),
        }
        assert!(!outside.path().join("pwned.md").exists());
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the lock is released on the refusal path"
        );
    }

    /// The `fs/write_text_file` production route: the tool surface classifies
    /// a raw `Works/<ref>/…` path and hands the artifact shape to the
    /// production adapter, which lands the real bytes on disk.
    #[tokio::test]
    async fn production_adapter_lands_real_bytes_for_a_work_tool_path() {
        let fixture = fixture(true).await;
        let work_path = match classify_work_path("Works/demo/drafts/ch1.md") {
            WorkPath::Artifact {
                work_ref,
                rel_child,
            } => (work_ref, rel_child),
            other => panic!("expected an artifact, got {other:?}"),
        };
        let content = "# Chapter 1\n";
        let write = WorkArtifactWrite {
            workspace_root: fixture.workspace.path(),
            work_ref: work_path.0,
            rel_child: work_path.1,
            content: content.to_string(),
            trusted_holder: None,
        };

        fixture.port.commit(write).await.expect("production commit");

        let target = fixture.workspace.path().join("Works/demo/drafts/ch1.md");
        let on_disk = std::fs::read(&target).expect("read bytes");
        assert_eq!(on_disk, content.as_bytes());
        assert_eq!(holder(&fixture.pool).await, None, "the lock is released");
    }

    #[tokio::test]
    async fn reconcile_resyncs_a_conflicting_chapter_and_releases_the_lock() {
        let fixture = fixture(true).await;
        seed_chapter(&fixture.pool, "draft").await;
        let path = chapter_path(fixture.workspace.path(), "ch01-intro.md");
        write_chapter(&path, "finalized", "Body text");

        let report = fixture
            .port
            .reconcile(reconcile(&fixture, false), &|| Ok(()))
            .await
            .expect("reconcile");

        assert_eq!(report.resynced, 1, "the conflicting file is re-synced");
        assert_eq!(report.created, 0);
        assert_eq!(report.updated, 0);
        assert_eq!(report.preserved, 0);
        let content = std::fs::read_to_string(&path).expect("read");
        assert!(content.contains("status: draft"), "{content}");
        assert!(content.contains("Body text"), "{content}");
        assert_eq!(holder(&fixture.pool).await, None, "the lock is released");
    }

    /// The write phase alone, handed one explicit `ResyncFileStatus` op: the
    /// port renders the frontmatter from the DB status, lands those bytes on
    /// disk and counts exactly the ops that landed.
    #[tokio::test]
    async fn apply_reconcile_writes_the_db_status_and_counts_the_resync() {
        let fixture = fixture(true).await;
        seed_chapter(&fixture.pool, "draft").await;
        let path = fixture.workspace.path().join("Works/demo/ch01.md");
        write_chapter(&path, "finalized", "Body text");
        let diff = ReconcileDiff {
            ops: vec![ReconcileOp::ResyncFileStatus {
                rel_child: PathBuf::from("ch01.md"),
                db_status: "draft".to_string(),
            }],
            ..ReconcileDiff::default()
        };

        let report = fixture
            .port
            .apply_reconcile(&reconcile(&fixture, false), &diff)
            .await
            .expect("apply");

        assert_eq!(
            report.resynced as usize,
            diff.ops.len(),
            "the resynced count matches the ops that landed"
        );
        assert_eq!(report.created, 0);
        assert_eq!(report.updated, 0);
        assert_eq!(report.preserved, 0);
        assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "---\nchapter: 1\nstatus: draft\n---\nBody text",
            "the file on disk carries the DB status"
        );
    }

    #[tokio::test]
    async fn reconcile_dry_run_reports_the_diff_and_writes_nothing() {
        let fixture = fixture(true).await;
        seed_chapter(&fixture.pool, "draft").await;
        let conflicting = chapter_path(fixture.workspace.path(), "ch01-intro.md");
        write_chapter(&conflicting, "finalized", "Body text");
        write_chapter(
            &chapter_path(fixture.workspace.path(), "ch02-body.md"),
            "not_started",
            "Second body",
        );
        let before = std::fs::read_to_string(&conflicting).expect("read");

        let report = fixture
            .port
            .reconcile(reconcile(&fixture, true), &|| Ok(()))
            .await
            .expect("preview");

        assert_eq!(report.resynced, 1);
        assert_eq!(report.created, 1);
        assert_eq!(
            std::fs::read_to_string(&conflicting).expect("read"),
            before,
            "dry-run writes no frontmatter bytes"
        );
        assert!(
            nexus_local_db::work_chapters::get_chapter(&fixture.pool, WORK_ID, 2, 1)
                .await
                .expect("chapter read")
                .is_none(),
            "dry-run applies no DB index op"
        );
        assert_eq!(holder(&fixture.pool).await, None, "dry-run takes no lock");
    }

    /// The principal is re-validated after the unlocked walk and before the
    /// lock: a refusal there takes no lock and writes nothing, even though the
    /// diff already named a write.
    #[tokio::test]
    async fn reconcile_refuses_before_the_lock_when_the_recheck_fails() {
        let fixture = fixture(true).await;
        seed_chapter(&fixture.pool, "draft").await;
        let path = chapter_path(fixture.workspace.path(), "ch01-intro.md");
        write_chapter(&path, "finalized", "Body text");
        let before = std::fs::read_to_string(&path).expect("read");

        let result = fixture
            .port
            .reconcile(reconcile(&fixture, false), &|| {
                Err(NexusApiError::AuthRequired)
            })
            .await;

        assert!(
            matches!(result, Err(NexusApiError::AuthRequired)),
            "the recheck's own refusal propagates"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "no frontmatter byte is written"
        );
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "no lock is acquired for the refused admission"
        );
    }

    /// Reconcile's walk is rooted at the workspace; an empty root is the
    /// absent-workspace state and a relative root is malformed input. Both are
    /// refused before any read, each with its own variant.
    #[tokio::test]
    async fn reconcile_refuses_an_empty_or_relative_workspace_root() {
        let fixture = fixture(true).await;
        seed_chapter(&fixture.pool, "draft").await;
        let path = chapter_path(fixture.workspace.path(), "ch01-intro.md");
        write_chapter(&path, "finalized", "Body text");

        let absent = fixture
            .port
            .reconcile(
                WorkReconcile {
                    workspace_root: Path::new(""),
                    ..reconcile(&fixture, false)
                },
                &|| Ok(()),
            )
            .await
            .expect_err("an absent workspace root is refused");
        assert!(
            matches!(absent, NexusApiError::Uninitialized),
            "an absent root is the uninitialized state, got {absent:?}"
        );

        let relative = fixture
            .port
            .reconcile(
                WorkReconcile {
                    workspace_root: Path::new("relative/workspace"),
                    ..reconcile(&fixture, false)
                },
                &|| Ok(()),
            )
            .await
            .expect_err("a relative workspace root is refused");
        match relative {
            NexusApiError::InvalidInput { field, .. } => assert_eq!(field, "workspace_root"),
            other => panic!("expected InvalidInput, got {other:?}"),
        }

        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "---\nchapter: 1\nstatus: finalized\n---\nBody text",
            "a refused root writes no bytes"
        );

        let report = fixture
            .port
            .reconcile(reconcile(&fixture, false), &|| Ok(()))
            .await
            .expect("an absolute workspace root still walks");
        assert_eq!(report.resynced, 1, "the valid root walks the real tree");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reconcile_releases_the_lock_when_the_resync_write_fails() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = fixture(true).await;
        seed_chapter(&fixture.pool, "draft").await;
        let stories = fixture.workspace.path().join("Works/demo/Stories");
        write_chapter(&stories.join("ch01-intro.md"), "finalized", "Body text");
        std::fs::set_permissions(&stories, std::fs::Permissions::from_mode(0o555))
            .expect("read-only Stories/");

        let result = fixture
            .port
            .reconcile(reconcile(&fixture, false), &|| Ok(()))
            .await;

        std::fs::set_permissions(&stories, std::fs::Permissions::from_mode(0o755))
            .expect("restore Stories/ permissions");
        assert!(
            result.is_err(),
            "a read-only Stories/ must fail the write phase"
        );
        assert_eq!(
            holder(&fixture.pool).await,
            None,
            "the lock is released on the error path"
        );
    }

    /// The unlocked diff sees a renderable chapter, then the file stops being
    /// renderable before the write phase (the stale-diff window). The apply
    /// phase must report the skip instead of counting a resync it never wrote.
    #[tokio::test]
    async fn reconcile_reports_a_chapter_that_became_unrenderable_after_the_diff() {
        let fixture = fixture(true).await;
        seed_chapter(&fixture.pool, "draft").await;
        let path = chapter_path(fixture.workspace.path(), "ch01-intro.md");
        write_chapter(&path, "finalized", "Body text");
        let broken = "---\nchapter: 1\nstatus: finalized\nUnclosed body";
        let broken_path = path.clone();

        let report = fixture
            .port
            .reconcile(reconcile(&fixture, false), &|| {
                // The recheck runs between the unlocked diff and the write phase.
                std::fs::write(&broken_path, broken).expect("break the frontmatter");
                Ok(())
            })
            .await
            .expect("reconcile");

        assert_eq!(report.resynced, 0, "no resync byte was written");
        assert_eq!(
            report.skipped,
            vec![nexus_local_db::work_chapters::ReconcileSkip {
                path: "Works/demo/Stories/ch01-intro.md".to_string(),
                reason: nexus_local_db::work_chapters::UNRENDERABLE_FRONTMATTER_REASON,
            }],
            "the outcome names the chapter and the reason"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            broken,
            "the file keeps the bytes the diff never wrote"
        );
        assert_eq!(holder(&fixture.pool).await, None, "the lock is released");
    }

    /// The diff-phase and apply-phase skip producers must emit the same `path`
    /// shape — `Works/<work_ref>/<child>` with `/` separators — so one field
    /// never carries two spellings. Separators come from the path components,
    /// so a backslash that is part of a Unix file name survives untouched.
    #[tokio::test]
    async fn reconcile_apply_and_diff_skips_carry_the_same_path_shape() {
        let fixture = fixture(true).await;
        nexus_local_db::work_chapters::seed_chapters(
            &fixture.pool,
            WORK_ID,
            WORK_REF,
            3,
            "2026-06-04T10:00:00Z",
        )
        .await
        .expect("seed chapters");
        nexus_local_db::work_chapters::update_status(
            &fixture.pool,
            WORK_ID,
            1,
            1,
            "draft",
            None,
            "2026-06-04T10:00:00Z",
        )
        .await
        .expect("chapter status");

        // ch01 conflicts on status and is renderable when the diff runs; the
        // recheck then breaks it, so only the apply phase skips it.
        let conflicting = chapter_path(fixture.workspace.path(), "ch01-intro.md");
        write_chapter(&conflicting, "finalized", "Body text");
        let ch01_broken = "---\nchapter: 1\nstatus: finalized\nUnclosed body";
        // ch02's frontmatter never closes, so the diff phase itself skips it.
        let ch02_broken = "---\nchapter: 2\nstatus: draft\nUnclosed body";
        std::fs::write(
            chapter_path(fixture.workspace.path(), "ch02-body.md"),
            ch02_broken,
        )
        .expect("broken chapter");
        // A backslash is a legal file-name byte on Unix (unrepresentable on
        // Windows, hence the gate): the apply path must keep it and still join
        // the components with `/`.
        #[cfg(unix)]
        let weird_name = "ch03-a\\b.md";
        #[cfg(unix)]
        {
            nexus_local_db::work_chapters::update_status(
                &fixture.pool,
                WORK_ID,
                3,
                1,
                "draft",
                None,
                "2026-06-04T10:00:00Z",
            )
            .await
            .expect("ch03 status");
            let weird = chapter_path(fixture.workspace.path(), weird_name);
            write_chapter(&weird, "finalized", "Body text");
        }
        #[cfg(unix)]
        let ch03_broken = "---\nchapter: 3\nstatus: finalized\nUnclosed body";

        let report = fixture
            .port
            .reconcile(reconcile(&fixture, false), &|| {
                std::fs::write(&conflicting, ch01_broken).expect("break the frontmatter");
                #[cfg(unix)]
                std::fs::write(
                    chapter_path(fixture.workspace.path(), weird_name),
                    ch03_broken,
                )
                .expect("break the backslash-named chapter");
                Ok(())
            })
            .await
            .expect("reconcile");

        let paths: Vec<&str> = report
            .skipped
            .iter()
            .map(|skip| skip.path.as_str())
            .collect();
        assert_eq!(
            paths.first().copied(),
            Some("Works/demo/Stories/ch02-body.md"),
            "the diff-phase skip comes first: {paths:?}"
        );
        // Apply-phase skips follow the op order (read_dir order), so compare
        // them as a set.
        let mut apply_skips: Vec<String> = paths
            .iter()
            .skip(1)
            .map(|path| (*path).to_string())
            .collect();
        apply_skips.sort_unstable();
        let mut expected = vec!["Works/demo/Stories/ch01-intro.md".to_string()];
        // The diff-phase producer builds `Works/<ref>/Stories/<fname>`; the
        // apply phase must agree for the same name, backslash included.
        #[cfg(unix)]
        expected.push(format!("Works/{WORK_REF}/Stories/{weird_name}"));
        expected.sort_unstable();
        assert_eq!(apply_skips, expected);
        assert!(
            report
                .skipped
                .iter()
                .all(|skip| skip.path.starts_with("Works/demo/Stories/")),
            "every skip path joins its root components with `/`: {paths:?}"
        );
        assert_eq!(report.resynced, 0, "no chapter was written");
    }
}
