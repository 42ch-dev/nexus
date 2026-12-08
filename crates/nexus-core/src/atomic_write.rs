//! Private durability kernel shared by the `content`, `creators`, and
//! `presets` atomic writers (I-000564).
//!
//! The caller owns the sibling temp path (naming and lifetime) and every
//! error-code mapping. The kernel performs exactly:
//! write temp → fsync temp → rename over target → optional fsync of the
//! renamed file → fsync the parent directory. It never removes a pre-existing
//! target except through the rename itself, and it does not clean up the
//! caller's temp path on failure — each wrapper keeps its own rollback
//! policy. The stage-tagged error lets callers keep their legacy error codes.
//!
//! The temp file is created exclusively (`create_new`), so the caller must
//! hand in a path that does not exist: a unique per-call name is what keeps
//! concurrent writers and leftover crash residue from colliding or being
//! followed.

use std::io;
use std::io::Write as _;
use std::path::Path;

/// Which stage of the atomic write produced the error.
#[derive(Debug)]
pub enum Stage {
    /// Creating or writing the caller's temp file failed.
    Write,
    /// `sync_all` on the temp file failed.
    TempSync,
    /// Renaming the temp file over the target failed.
    Rename,
    /// Hard-linking the temp file to a free target name failed (the no-replace
    /// publication refuses an existing target here).
    Link,
    /// Opening or `sync_all` on the renamed target failed
    /// (only when final-file fsync is enabled).
    FinalSync,
    /// `sync_all` on the target's parent directory failed.
    DirSync,
    /// Opening the target's parent directory failed.
    DirOpen,
}

/// An I/O failure tagged with the kernel stage that produced it.
#[derive(Debug)]
pub struct AtomicWriteError {
    pub stage: Stage,
    pub source: io::Error,
    /// Whether this call created `tmp_path` before failing. A caller's
    /// cleanup policy may unlink the path only when this is true: a refused
    /// exclusive open leaves an entry (a stale file, a symlink, or another
    /// writer's staged file) that this call does not own.
    pub temp_created: bool,
}

impl AtomicWriteError {
    /// The failure happened before this call created the temp file.
    fn before_create(stage: Stage) -> impl FnOnce(io::Error) -> Self {
        move |source| Self {
            stage,
            source,
            temp_created: false,
        }
    }

    /// The failure happened after this call created the temp file.
    fn after_create(stage: Stage) -> impl FnOnce(io::Error) -> Self {
        move |source| Self {
            stage,
            source,
            temp_created: true,
        }
    }

    /// Discard the stage tag; used by callers that report a plain
    /// `io::Result` or fold every stage into one error code. Read
    /// [`temp_created`](Self::temp_created) before calling this.
    pub fn into_io(self) -> io::Error {
        self.source
    }

    /// Whether the target already holds this call's bytes.
    ///
    /// The rename is the commit point: a `FinalSync`, `DirOpen` or `DirSync`
    /// failure happens after it, so the new content is published even though
    /// the call reports an error. A caller that tracks which writes changed
    /// the tree must count such a write as landed.
    pub const fn renamed(&self) -> bool {
        matches!(
            self.stage,
            Stage::FinalSync | Stage::DirOpen | Stage::DirSync
        )
    }
}

impl std::fmt::Display for AtomicWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.source.fmt(f)
    }
}

/// Stage one: write `content` to `tmp_path` and fsync it.
///
/// `tmp_path` must be a fresh sibling of the eventual target on the same
/// filesystem; it is created exclusively and owned by the caller, and is
/// left in place on failure for the caller's cleanup policy to handle.
/// Nothing about the target changes in this stage, so an async caller
/// dropped before its [`commit`] leaves the previous content intact.
pub fn prepare_temp(tmp_path: &Path, content: &[u8]) -> Result<(), AtomicWriteError> {
    // `create_new` is `O_CREAT | O_EXCL`: it never truncates a stale temp
    // file and never follows a symlink planted at the temp path.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp_path)
        .map_err(AtomicWriteError::before_create(Stage::Write))?;
    file.write_all(content)
        .map_err(AtomicWriteError::after_create(Stage::Write))?;
    file.sync_all()
        .map_err(AtomicWriteError::after_create(Stage::TempSync))?;

    Ok(())
}

/// Stage two: rename `tmp_path` over `target_path`, then fsync the renamed
/// file (when `fsync_final`) and the parent directory.
///
/// `tmp_path` must be the file [`prepare_temp`] already wrote and fsynced.
/// This stage runs synchronously on the caller: it is not interruptible
/// once entered, and on failure the temp file is left in place for the
/// caller's cleanup policy.
pub fn commit(
    target_path: &Path,
    tmp_path: &Path,
    fsync_final: bool,
) -> Result<(), AtomicWriteError> {
    std::fs::rename(tmp_path, target_path)
        .map_err(AtomicWriteError::after_create(Stage::Rename))?;

    if fsync_final {
        let final_file = std::fs::File::open(target_path)
            .map_err(AtomicWriteError::after_create(Stage::FinalSync))?;
        final_file
            .sync_all()
            .map_err(AtomicWriteError::after_create(Stage::FinalSync))?;
    }

    if let Some(parent) = target_path.parent() {
        let dir =
            std::fs::File::open(parent).map_err(AtomicWriteError::after_create(Stage::DirOpen))?;
        dir.sync_all()
            .map_err(AtomicWriteError::after_create(Stage::DirSync))?;
    }

    Ok(())
}

/// Stage two without replacement: hard-link `tmp_path` to `target_path`, so an
/// existing target is refused with `AlreadyExists` instead of being replaced,
/// then fsync the linked file and the parent directory and unlink the temp name.
///
/// The link is the commit point: a `FinalSync`, `DirOpen` or `DirSync` failure
/// happens after the target holds the new bytes. A `Link` failure publishes
/// nothing, and the caller's cleanup policy removes its own temp file.
///
/// This publication requires a filesystem that supports hard links. Where it
/// does not (some network or removable mounts) `hard_link` fails with a
/// non-`AlreadyExists` error (e.g. `EPERM`/`EOPNOTSUPP`); the caller reports
/// that as `FILE_NO_REPLACE_UNSUPPORTED` rather than replacing the target.
pub fn commit_no_replace(
    target_path: &Path,
    tmp_path: &Path,
    fsync_final: bool,
) -> Result<(), AtomicWriteError> {
    std::fs::hard_link(tmp_path, target_path)
        .map_err(AtomicWriteError::after_create(Stage::Link))?;

    if fsync_final {
        let linked = std::fs::File::open(target_path)
            .map_err(AtomicWriteError::after_create(Stage::FinalSync))?;
        linked
            .sync_all()
            .map_err(AtomicWriteError::after_create(Stage::FinalSync))?;
    }

    if let Some(parent) = target_path.parent() {
        let dir =
            std::fs::File::open(parent).map_err(AtomicWriteError::after_create(Stage::DirOpen))?;
        dir.sync_all()
            .map_err(AtomicWriteError::after_create(Stage::DirSync))?;
    }

    // The target now owns the bytes; this call's temp name is redundant.
    let _ = std::fs::remove_file(tmp_path);
    Ok(())
}

/// Write `content` to `tmp_path`, fsync it, rename it over `target_path`,
/// then fsync the renamed file (when `fsync_final`) and the parent directory.
///
/// `tmp_path` must be a sibling of `target_path` on the same filesystem; it
/// is created and owned by the caller, and is left in place on failure for
/// the caller's cleanup policy to handle.
///
/// This is the convenience composition of [`prepare_temp`] and [`commit`]
/// for callers with no cancellation point between the two stages.
pub fn atomic_write(
    target_path: &Path,
    tmp_path: &Path,
    content: &[u8],
    fsync_final: bool,
) -> Result<(), AtomicWriteError> {
    prepare_temp(tmp_path, content)?;
    commit(target_path, tmp_path, fsync_final)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Negative control for the two-phase kernel: `prepare_temp` alone never
    /// touches the target — the rename only happens in `commit`. Mirrors the
    /// `content` cancellation contract, where a dropped future stops between
    /// the two stages.
    #[test]
    fn prepare_without_commit_leaves_target_bytes_intact() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("chapter.md");
        let tmp = dir.path().join("chapter.md.tmp.1.1");
        std::fs::write(&target, b"old content").expect("seed target");

        prepare_temp(&tmp, b"new content").expect("prepare succeeds");

        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"old content",
            "prepare alone must not replace the target"
        );
        assert_eq!(
            std::fs::read(&tmp).expect("read temp"),
            b"new content",
            "prepare stages the new bytes in the temp file"
        );

        commit(&target, &tmp, true).expect("commit succeeds");
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"new content",
            "commit replaces the target"
        );
        assert!(!tmp.exists(), "commit consumes the temp file");
    }

    /// AUDIT-005: a stale file at the caller's temp path must not be truncated
    /// or silently reused — exclusive creation makes the collision visible.
    #[test]
    fn prepare_refuses_to_reuse_an_existing_temp_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tmp = dir.path().join("chapter.md.tmp.stale");
        std::fs::write(&tmp, b"stale residue").expect("seed stale temp");

        let error = prepare_temp(&tmp, b"new content").expect_err("exclusive creation rejects it");

        assert!(
            matches!(error.stage, Stage::Write),
            "unexpected stage: {error:?}"
        );
        assert!(
            !error.temp_created,
            "a refused exclusive open must not claim the existing entry"
        );
        assert_eq!(error.source.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&tmp).expect("read stale temp"),
            b"stale residue",
            "the stale file's bytes are untouched"
        );
    }

    /// AUDIT-005: `create_new` is `O_EXCL`, so a symlink planted at the temp
    /// path is refused instead of being followed and written through.
    #[cfg(unix)]
    #[test]
    fn prepare_does_not_follow_a_symlink_temp_path() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"do not touch").expect("seed victim");
        let tmp = dir.path().join("chapter.md.tmp.link");
        symlink(&victim, &tmp).expect("plant symlink at the temp path");

        let error = prepare_temp(&tmp, b"clobbered").expect_err("O_EXCL refuses a symlink");

        assert!(
            !error.temp_created,
            "the refused symlink belongs to someone else"
        );
        assert_eq!(error.source.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read(&victim).expect("read victim"),
            b"do not touch",
            "the symlink target is untouched"
        );
    }

    /// The no-replace publication refuses an existing target instead of
    /// replacing it; the caller's cleanup policy still owns the temp file.
    #[test]
    fn commit_no_replace_leaves_an_existing_target_untouched() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("agents.md");
        std::fs::write(&target, b"user bytes").expect("seed target");
        let tmp = dir.path().join("staged.tmp");
        prepare_temp(&tmp, b"template bytes").expect("prepare");

        let error = commit_no_replace(&target, &tmp, true).expect_err("an existing target refuses");

        assert!(matches!(error.stage, Stage::Link));
        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"user bytes",
            "the existing target is untouched"
        );
        assert!(tmp.exists(), "the caller's cleanup policy owns the temp");
    }

    /// A free target is created, and this call unlinks its own temp name.
    #[test]
    fn commit_no_replace_creates_a_free_target_and_drops_the_temp() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("agents.md");
        let tmp = dir.path().join("staged.tmp");
        prepare_temp(&tmp, b"template bytes").expect("prepare");

        commit_no_replace(&target, &tmp, true).expect("a free target is created");

        assert_eq!(
            std::fs::read(&target).expect("read target"),
            b"template bytes"
        );
        assert!(!tmp.exists(), "the temp name is unlinked after the link");
    }

    /// The rename is the commit point: only stages after it leave the new bytes
    /// published. A batch that counts landed writes reads this classification
    /// instead of guessing from the target's bytes.
    #[test]
    fn only_post_rename_stages_report_the_bytes_as_landed() {
        let cases = [
            (Stage::Write, false),
            (Stage::TempSync, false),
            (Stage::Rename, false),
            (Stage::Link, false),
            (Stage::FinalSync, true),
            (Stage::DirOpen, true),
            (Stage::DirSync, true),
        ];
        for (stage, landed) in cases {
            let error = AtomicWriteError {
                stage,
                source: io::Error::other("injected stage failure"),
                temp_created: true,
            };
            assert_eq!(
                error.renamed(),
                landed,
                "{:?} must report landed = {landed}",
                error.stage
            );
        }
    }
}
