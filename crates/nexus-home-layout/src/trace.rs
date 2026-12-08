//! Shared ACP trace writer: correlation ids and per-run JSONL appends.
//!
//! Both the CLI (`nexus42 acp run`) and the orchestration runtime write
//! through this module, so the per-run file location, JSONL shape, size limit
//! and flushing behavior live in exactly one place.
//!
//! Two entrypoints share one validated writer:
//!
//! - [`append_trace_event`] takes the **user home** and derives
//!   `$HOME/.nexus42/acp/runs/<run_id>/trace.jsonl` (the CLI shape).
//! - [`append_trace_event_at_nexus_home`] takes the **already-resolved nexus
//!   root** (`~/.nexus42`, i.e. `engine.nexus_home`) and derives
//!   `$NEXUS_HOME/acp/runs/<run_id>/trace.jsonl` — without appending a second
//!   `.nexus42` segment.
//!
//! Both validate the run id ([`validate_run_id_safe`]) before touching the
//! filesystem and derive the path themselves. Callers never supply a raw trace
//! path, so a context-supplied path can never redirect a trace write.
//!
//! Writers are cached per trace path under one process-wide mutex, so
//! concurrent runs never evict or reopen each other's file handle. The cache is
//! process-lifetime; it is cleared by [`flush_trace_writer`] and bounded by a
//! small fixed entry count (a cleared entry simply reopens in append mode).
//!
//! Appends are best-effort: I/O failures are logged and swallowed, matching
//! the CLI's non-fatal contract. Events are serialized as one JSON object plus
//! a newline in a single write, then flushed.

use crate::{acp_run_trace_file, acp_run_trace_file_at_nexus_home, validate_run_id_safe};
use std::collections::VecDeque;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use tracing::warn;

pub use nexus_contracts::local::acp_runtime::trace::{
    NexusCapabilityCallId, NexusRunId, NexusTraceEvent,
};

/// Process-wide per-path trace writers, least-recently-used last.
///
/// One open `TraceWriter` per trace file, behind a single mutex that serializes
/// concurrent writes, so concurrent runs keep independent handles and never
/// reopen/stat each other's paths. The deque is a simple LRU: the front entry is
/// the most recently used; a new path at the bound evicts the back entry (its
/// handle is flushed by `Drop`, and a later append reopens it in append mode).
/// The mutex guarantees no writer is closed mid-append.
static TRACE_WRITERS: LazyLock<Mutex<VecDeque<(PathBuf, TraceWriter)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

/// Maximum number of cached writers (one per concurrently active run path).
///
/// Cache is process-lifetime and bounded here. Exceeding the bound evicts the
/// least-recently-used writer; the evicted path simply reopens (seeding
/// `bytes_written` from the file's metadata) on its next event.
const TRACE_WRITER_CACHE_LIMIT: usize = 64;

/// Maximum trace file size in bytes (10 MB). When the file exceeds this
/// limit it is truncated and writing starts from the beginning.
const TRACE_FILE_SIZE_LIMIT: u64 = 10 * 1024 * 1024;

/// Buffered trace writer that keeps the file handle open for the
/// lifetime of a single CLI run.
struct TraceWriter {
    writer: BufWriter<std::fs::File>,
    path: PathBuf,
    /// Bytes already in the file (existing size at open + appended lines) —
    /// the cap is enforced per writer, not only at open time.
    bytes_written: u64,
}

impl TraceWriter {
    /// Open (or create) the trace file and wrap it in a buffered writer.
    /// Creates parent directories as needed. If the existing file exceeds
    /// `TRACE_FILE_SIZE_LIMIT`, it is truncated to zero length.
    fn open(trace_file: &Path) -> std::io::Result<Self> {
        if let Some(parent) = trace_file.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let existing_size = std::fs::metadata(trace_file).map_or(0, |m| m.len());

        let (file, bytes_written) = if existing_size > TRACE_FILE_SIZE_LIMIT {
            (Self::open_truncated(trace_file)?, 0)
        } else {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(trace_file)?;
            (file, existing_size)
        };

        // Cache identity is the file the OS resolved, not the requested
        // spelling: on a case-insensitive filesystem twocase aliases of one
        // file must share one writer (and one cap accounting).
        let identity =
            std::fs::canonicalize(trace_file).unwrap_or_else(|_| trace_file.to_path_buf());

        Ok(Self {
            writer: BufWriter::new(file),
            path: identity,
            bytes_written,
        })
    }

    /// Reopen an oversized file empty, returning an append handle for writes.
    ///
    /// Windows rejects `set_len` on an append-only handle, so truncation goes
    /// through a SEPARATE write+truncate handle that is dropped immediately;
    /// the handle returned (and cached) is a fresh `.append(true)` one, which
    /// every later line relies on.
    fn open_truncated(trace_file: &Path) -> std::io::Result<std::fs::File> {
        // Separate truncating handle: write+truncate, dropped before returning.
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(trace_file)?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(trace_file)
    }

    /// Write one JSON object plus a newline and flush.
    ///
    /// A complete line is never split across the cap: when the next line would
    /// push the file past `TRACE_FILE_SIZE_LIMIT`, the file is truncated and
    /// writing restarts from the beginning.
    fn write_event(&mut self, line: &[u8]) -> std::io::Result<()> {
        let line_len = line.len() as u64;

        if self.bytes_written.saturating_add(line_len) > TRACE_FILE_SIZE_LIMIT {
            self.writer = BufWriter::new(Self::open_truncated(&self.path)?);
            self.bytes_written = 0;
        }

        self.writer.write_all(line)?;
        self.writer.flush()?;
        self.bytes_written += line_len;
        Ok(())
    }
}

impl Drop for TraceWriter {
    fn drop(&mut self) {
        let _ = self.writer.flush();
    }
}

/// Generate a new run-level correlation ID: `run_<uuid32>`.
#[must_use]
pub fn generate_run_id() -> NexusRunId {
    NexusRunId(format!("run_{}", uuid::Uuid::new_v4().simple()))
}

/// Generate a new capability-call-level correlation ID: `cap_<uuid32>`.
#[must_use]
pub fn generate_capability_call_id() -> NexusCapabilityCallId {
    NexusCapabilityCallId(format!("cap_{}", uuid::Uuid::new_v4().simple()))
}

/// Serialize one event as a complete JSON + newline line.
///
/// Returns `None` only when the event cannot be encoded (never expected for
/// the fixed trace DTOs); the caller drops the event in that case.
fn serialize_event(event: &NexusTraceEvent) -> Option<Vec<u8>> {
    let Ok(mut line) = serde_json::to_vec(event) else {
        warn!(code = "trace_event_serialize_failed", "trace event dropped");
        return None;
    };
    line.push(b'\n');
    Some(line)
}

/// Append one prepared line at an already-derived per-run trace path.
///
/// Shared by both public entrypoints (user-home and nexus-root shapes) so the
/// validated run id, singleton writer, single JSON+newline write and flush
/// behavior cannot drift between them. Trace write failures are logged and
/// swallowed.
///
/// A line larger than the whole cap is refused BEFORE the singleton writer is
/// opened, so a dropped event can neither create directories/file nor truncate
/// an existing oversized trace.
fn append_at_path(trace_file: &Path, line: &[u8]) {
    #[allow(clippy::cast_possible_truncation)]
    let line_len = line.len() as u64;
    if line_len > TRACE_FILE_SIZE_LIMIT {
        warn!(
            code = "oversized_trace_event",
            "trace event exceeds the size cap and was dropped"
        );
        return;
    }

    let mut writers = TRACE_WRITERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // Identity key: canonical when the file already exists, else the requested
    // path (the new writer's canonical identity is used for the insert).
    let lookup = std::fs::canonicalize(trace_file).unwrap_or_else(|_| trace_file.to_path_buf());

    if let Some(position) = writers.iter().position(|(path, _)| path == &lookup) {
        // Move-to-front: this path is the most recently used now.
        let Some((key, mut writer)) = writers.remove(position) else {
            return;
        };
        let write_result = writer.write_event(line);
        writers.push_front((key, writer));
        drop(writers);
        if let Err(e) = write_result {
            warn!("failed to write trace event: {e}");
        }
        return;
    }

    match TraceWriter::open(trace_file) {
        Ok(mut writer) => {
            if let Err(e) = writer.write_event(line) {
                warn!("failed to write trace event: {e}");
            }
            if writers.len() >= TRACE_WRITER_CACHE_LIMIT {
                // Evict the least-recently-used writer; its handle flushes on
                // drop, and its next event reopens in append mode with the
                // byte count reseeded from the file metadata.
                drop(writers.pop_back());
            }
            writers.push_front((writer.path.clone(), writer));
        }
        Err(e) => {
            warn!("failed to open trace file: {e}");
        }
    }
    drop(writers);
}

/// Append a trace event to the run's JSONL file under the user's home
/// directory (`$HOME/.nexus42/...`).
///
/// Uses a process-wide buffered singleton writer to avoid per-event
/// open/close overhead. Concurrent writes are serialized via a mutex.
/// The trace path is derived from `home` + `run_id`; callers cannot pass an
/// arbitrary file path. Trace write failures are non-fatal — logs a warning
/// and returns `Ok(())`.
///
/// Callers that already hold the resolved `~/.nexus42` root (the orchestration
/// runtime's `engine.nexus_home`) must use
/// [`append_trace_event_at_nexus_home`] instead; passing that root here would
/// append a second `.nexus42` segment.
///
/// # Errors
///
/// Returns `Err` only if the run ID fails path-safety validation.
pub fn append_trace_event(
    home: &Path,
    run_id: &NexusRunId,
    event: &NexusTraceEvent,
) -> Result<(), String> {
    validate_run_id_safe(&run_id.0)?;
    if let Some(line) = serialize_event(event) {
        append_at_path(&acp_run_trace_file(home, &run_id.0), &line);
    }
    Ok(())
}

/// Append a trace event under the resolved nexus root (`~/.nexus42`).
///
/// Canonical runtime entrypoint: `nexus_home` is already the nexus root
/// (`engine.nexus_home`), so the file is
/// `$NEXUS_HOME/acp/runs/<run_id>/trace.jsonl` with no extra
/// `.nexus42` segment. Shares the validated run id, singleton writer,
/// single JSON+newline write and flush behavior with
/// [`append_trace_event`].
///
/// # Errors
///
/// Returns `Err` only if the run ID fails path-safety validation.
pub fn append_trace_event_at_nexus_home(
    nexus_home: &Path,
    run_id: &NexusRunId,
    event: &NexusTraceEvent,
) -> Result<(), String> {
    validate_run_id_safe(&run_id.0)?;
    if let Some(line) = serialize_event(event) {
        append_at_path(
            &acp_run_trace_file_at_nexus_home(nexus_home, &run_id.0),
            &line,
        );
    }
    Ok(())
}

/// Flush and release ALL cached per-path trace writers.
///
/// Every cached writer is dropped, which flushes its buffered data and closes
/// its file handle. A later append for any path reopens that path in append
/// mode (seeding its byte count from the file's metadata). Safe to call
/// multiple times.
pub fn flush_trace_writer() {
    let mut writers = TRACE_WRITERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    writers.clear();
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use nexus_contracts::local::acp_runtime::trace::{
        NexusRunFinished, NexusRunStarted, NexusTraceStatus,
    };

    fn now_rfc3339() -> String {
        "2026-05-13T12:00:00Z".to_string()
    }

    /// Serialize writer-touching tests against the process-global singleton
    /// (I-000329): the mutex keeps each test's reset→append→flush→read cycle
    /// atomic under the default parallel harness.
    static TRACE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn trace_lock() -> std::sync::MutexGuard<'static, ()> {
        TRACE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Reset the singleton trace writer so each test starts clean.
    fn reset_trace_writer() {
        let mut writers = TRACE_WRITERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        writers.clear();
    }

    #[test]
    fn generate_run_id_format() {
        let id = generate_run_id();
        assert!(id.0.starts_with("run_"));
        assert_eq!(id.0.len(), 4 + 32, "run_ prefix + 32 hex chars");
        assert!(id.0[4..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn generate_capability_call_id_format() {
        let id = generate_capability_call_id();
        assert!(id.0.starts_with("cap_"));
        assert_eq!(id.0.len(), 4 + 32, "cap_ prefix + 32 hex chars");
        assert!(id.0[4..].chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn append_trace_event_writes_jsonl() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let run_id = NexusRunId("run_testappend00000000000000000001".to_string());

        let event1 = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "acp.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });

        let event2 = NexusTraceEvent::RunFinished(NexusRunFinished {
            schema_version: 1,
            run_id: run_id.clone(),
            status: NexusTraceStatus::Completed,
            error: None,
            timestamp: now_rfc3339(),
        });

        append_trace_event(home, &run_id, &event1).unwrap();
        append_trace_event(home, &run_id, &event2).unwrap();
        flush_trace_writer();

        let trace_path = crate::acp_run_trace_file(home, &run_id.0);
        let content = std::fs::read_to_string(&trace_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2, "should have 2 JSONL lines");

        let parsed1: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed1["event"], "run_started");
        let parsed2: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(parsed2["event"], "run_finished");
    }

    #[test]
    fn append_trace_event_rejects_invalid_run_id() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let bad_id = NexusRunId("../../etc/passwd".to_string());

        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: bad_id.clone(),
            entrypoint: "acp.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });

        let result = append_trace_event(home, &bad_id, &event);
        assert!(result.is_err(), "should reject path-traversal run ID");
    }

    #[test]
    fn writer_cache_reuses_file_handle() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let run_id = NexusRunId("run_singleton00000000000000000001".to_string());
        let other_run_id = NexusRunId("run_singleton00000000000000000002".to_string());

        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "acp.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });
        let other_event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: other_run_id.clone(),
            entrypoint: "acp.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });

        append_trace_event(home, &run_id, &event).unwrap();
        append_trace_event(home, &run_id, &event).unwrap();

        append_trace_event(home, &other_run_id, &other_event).unwrap();

        flush_trace_writer();

        let trace_path = crate::acp_run_trace_file(home, &run_id.0);
        let content = std::fs::read_to_string(&trace_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2, "both same-run events should be written");
        for line in lines {
            let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(parsed["run_id"], run_id.0, "only this run's events");
        }

        let other_path = crate::acp_run_trace_file(home, &other_run_id.0);
        let other_content = std::fs::read_to_string(&other_path).unwrap();
        let other_lines: Vec<&str> = other_content.lines().collect();
        assert_eq!(other_lines.len(), 1, "other run has exactly its own event");
        let parsed: serde_json::Value = serde_json::from_str(other_lines[0]).unwrap();
        assert_eq!(parsed["run_id"], other_run_id.0);
    }

    /// At the cache bound a NEW path evicts the least-recently-used writer;
    /// a revisited path moves to the front, and an evicted path reopens in
    /// append mode with its bytes reseeded from metadata.
    #[test]
    fn cache_limit_evicts_least_recently_used_and_reopens_cleanly() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        let run_id = |index: usize| NexusRunId(format!("run_cache{index:08}0000000000000000000"));
        let event = |id: &NexusRunId| {
            NexusTraceEvent::RunStarted(NexusRunStarted {
                schema_version: 1,
                run_id: id.clone(),
                entrypoint: "orchestration.run".to_string(),
                agent_id: None,
                cwd: None,
                pid: None,
                timestamp: now_rfc3339(),
            })
        };
        let path = |id: &NexusRunId| {
            nexus_home
                .join("acp")
                .join("runs")
                .join(&id.0)
                .join("trace.jsonl")
        };

        // Fill the cache exactly (LRU order: front = last written).
        for index in 0..TRACE_WRITER_CACHE_LIMIT {
            let id = run_id(index);
            append_trace_event_at_nexus_home(&nexus_home, &id, &event(&id)).unwrap();
        }
        // Revisit the oldest: it moves to the front, so run 1 is now the LRU.
        let first = run_id(0);
        append_trace_event_at_nexus_home(&nexus_home, &first, &event(&first)).unwrap();
        // One past the bound evicts the LRU (run 1) and caches the new path.
        let overflow = run_id(TRACE_WRITER_CACHE_LIMIT);
        append_trace_event_at_nexus_home(&nexus_home, &overflow, &event(&overflow)).unwrap();
        // Reopening the evicted path must append, not truncate or fail.
        let evicted = run_id(1);
        append_trace_event_at_nexus_home(&nexus_home, &evicted, &event(&evicted)).unwrap();
        // The recently used path is still cached and keeps appending.
        append_trace_event_at_nexus_home(&nexus_home, &first, &event(&first)).unwrap();
        flush_trace_writer();

        let first_lines = std::fs::read_to_string(path(&first)).unwrap();
        assert_eq!(
            first_lines.lines().count(),
            3,
            "a recently used writer keeps appending across the bound"
        );
        let evicted_lines = std::fs::read_to_string(path(&evicted)).unwrap();
        assert_eq!(
            evicted_lines.lines().count(),
            2,
            "an evicted writer reopens in append mode and reseeds its byte count"
        );
        let overflow_lines = std::fs::read_to_string(path(&overflow)).unwrap();
        assert_eq!(overflow_lines.lines().count(), 1);
        for index in 0..TRACE_WRITER_CACHE_LIMIT {
            assert!(path(&run_id(index)).is_file(), "every run keeps its file");
        }
    }

    /// Two aliases of one home root — case aliases on a case-insensitive
    /// filesystem, a symlink alias otherwise — resolve to one file identity
    /// and therefore one writer.
    #[test]
    fn canonical_identity_shares_writer_across_aliases() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let real = tmp.path().join("nexus_home");
        std::fs::create_dir_all(&real).unwrap();

        // Explicit probe: same name, different case, resolves to the same dir?
        let probe = tmp.path().join("probe_case");
        std::fs::create_dir_all(&probe).unwrap();
        let case_insensitive = tmp.path().join("PROBE_CASE").exists();

        let alias = if case_insensitive {
            eprintln!("case-insensitive filesystem: using a case alias for the identity test");
            tmp.path().join("NEXUS_HOME")
        } else {
            #[cfg(unix)]
            {
                let alias = tmp.path().join("alias_home");
                std::os::unix::fs::symlink(&real, &alias).expect("symlink alias");
                eprintln!("case-sensitive filesystem: using a symlink alias for the identity test");
                alias
            }
            #[cfg(not(unix))]
            {
                eprintln!(
                    "case-sensitive filesystem and no symlink support: canonical-identity \
                     alias test skipped"
                );
                return;
            }
        };
        assert!(
            alias.exists(),
            "the alias must resolve before the canonical-identity assertion"
        );
        assert_eq!(
            std::fs::canonicalize(&alias).expect("canonical alias"),
            std::fs::canonicalize(&real).expect("canonical real dir"),
            "the alias must resolve to the same directory identity"
        );

        let run_id = NexusRunId("run_casealias0000000000000000001".to_string());
        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "orchestration.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });

        append_trace_event_at_nexus_home(&real, &run_id, &event).unwrap();
        append_trace_event_at_nexus_home(&alias, &run_id, &event).unwrap();
        flush_trace_writer();

        let trace_path = real
            .join("acp")
            .join("runs")
            .join(&run_id.0)
            .join("trace.jsonl");
        let content = std::fs::read_to_string(&trace_path).unwrap();
        assert_eq!(
            content.lines().count(),
            2,
            "both aliases must append through the same canonical writer"
        );
    }

    /// Two runs appending alternately keep independent file handles: neither
    /// path reopens or evicts the other, and both files keep all their events.
    #[test]
    fn per_path_writers_do_not_evict_concurrent_runs() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        let run_a = NexusRunId("run_concurrent000000000000000000a".to_string());
        let run_b = NexusRunId("run_concurrent000000000000000000b".to_string());
        let event = |run_id: &NexusRunId| {
            NexusTraceEvent::RunStarted(NexusRunStarted {
                schema_version: 1,
                run_id: run_id.clone(),
                entrypoint: "orchestration.run".to_string(),
                agent_id: None,
                cwd: None,
                pid: None,
                timestamp: now_rfc3339(),
            })
        };

        append_trace_event_at_nexus_home(&nexus_home, &run_a, &event(&run_a)).unwrap();
        append_trace_event_at_nexus_home(&nexus_home, &run_b, &event(&run_b)).unwrap();
        append_trace_event_at_nexus_home(&nexus_home, &run_a, &event(&run_a)).unwrap();
        flush_trace_writer();

        let path_a = nexus_home
            .join("acp")
            .join("runs")
            .join(&run_a.0)
            .join("trace.jsonl");
        let path_b = nexus_home
            .join("acp")
            .join("runs")
            .join(&run_b.0)
            .join("trace.jsonl");
        let a = std::fs::read_to_string(&path_a).unwrap();
        let b = std::fs::read_to_string(&path_b).unwrap();
        assert_eq!(a.lines().count(), 2, "run A keeps both events");
        assert_eq!(b.lines().count(), 1, "run B keeps its own event");
        assert!(a.lines().all(|line| line.contains(&run_a.0)));
        assert!(b.lines().all(|line| line.contains(&run_b.0)));
    }

    /// The nexus-root entrypoint writes one level under the given root; the
    /// production shape (`<tmp>/.nexus42`) must not produce a nested
    /// `.nexus42` directory.
    #[test]
    fn append_at_nexus_home_writes_single_level_path() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        std::fs::create_dir_all(&nexus_home).unwrap();
        let run_id = NexusRunId("run_nexusroot00000000000000000001".to_string());
        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "orchestration.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });

        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        flush_trace_writer();

        // Expected path is an explicit join: never recomputed with a helper
        // under test.
        let expected = tmp
            .path()
            .join(".nexus42")
            .join("acp")
            .join("runs")
            .join(&run_id.0)
            .join("trace.jsonl");
        assert!(
            expected.is_file(),
            "trace must exist at {}",
            expected.display()
        );
        let content = std::fs::read_to_string(&expected).unwrap();
        assert_eq!(content.lines().count(), 1);
        assert!(
            !nexus_home.join(".nexus42").exists(),
            "the nexus root must not be doubled"
        );
    }

    /// An oversized event must be refused before the writer opens: with no
    /// cached writer, an existing oversized trace file must not be truncated.
    #[test]
    fn oversized_event_cannot_truncate_existing_oversized_file() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        let run_id = NexusRunId("run_oversizeexisting0000000000000001".to_string());
        let trace_path = nexus_home
            .join("acp")
            .join("runs")
            .join(&run_id.0)
            .join("trace.jsonl");
        std::fs::create_dir_all(trace_path.parent().unwrap()).unwrap();

        // The file is ALREADY over the cap: opening it would truncate it.
        #[allow(clippy::cast_possible_truncation)]
        let oversize_len = (TRACE_FILE_SIZE_LIMIT + 1) as usize;
        std::fs::write(&trace_path, vec![b'X'; oversize_len]).unwrap();
        let before = std::fs::read(&trace_path).unwrap();

        #[allow(clippy::cast_possible_truncation)]
        let huge = "x".repeat((TRACE_FILE_SIZE_LIMIT + 1) as usize);
        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: huge,
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });
        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        flush_trace_writer();

        assert_eq!(
            std::fs::read(&trace_path).unwrap(),
            before,
            "no reopen/truncate may happen for a refused oversized event"
        );
    }

    /// With no file yet, an oversized event must not create the trace file or
    /// any of its parent directories.
    #[test]
    fn oversized_event_creates_no_file_or_parents() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        let run_id = NexusRunId("run_oversizenofile00000000000000001".to_string());

        #[allow(clippy::cast_possible_truncation)]
        let huge = "x".repeat((TRACE_FILE_SIZE_LIMIT + 1) as usize);
        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: huge,
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });
        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        flush_trace_writer();

        assert!(
            !nexus_home.exists(),
            "a refused oversized event must not create the nexus dirs"
        );
    }

    /// An event whose encoded line exceeds the whole cap is dropped without
    /// truncating the file: the records already written stay byte-identical.
    #[test]
    fn oversized_event_leaves_existing_records_intact() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        let run_id = NexusRunId("run_oversizeevent00000000000000001".to_string());
        let trace_path = nexus_home
            .join("acp")
            .join("runs")
            .join(&run_id.0)
            .join("trace.jsonl");
        std::fs::create_dir_all(trace_path.parent().unwrap()).unwrap();

        // A valid existing record plus filler, ten bytes below the cap.
        #[allow(clippy::cast_possible_truncation)]
        let prefill_len = (TRACE_FILE_SIZE_LIMIT - 10) as usize;
        let mut prefill = String::from("{\"event\":\"run_started\"}\n");
        while prefill.len() < prefill_len {
            prefill.push(' ');
        }
        std::fs::write(&trace_path, prefill.as_bytes()).unwrap();
        let before = std::fs::read(&trace_path).unwrap();

        // The encoded line alone is bigger than the cap.
        #[allow(clippy::cast_possible_truncation)]
        let huge = "x".repeat((TRACE_FILE_SIZE_LIMIT + 1) as usize);
        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: huge,
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });
        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        flush_trace_writer();

        let after = std::fs::read(&trace_path).unwrap();
        assert_eq!(
            after, before,
            "a dropped oversized event must not touch existing bytes"
        );
    }

    /// Truncation must hand back a working append handle: after a truncating
    /// reopen, further events keep appending (this is the Windows-safe path —
    /// an append-only handle cannot be shrunk with `set_len` there).
    #[test]
    fn truncation_reopens_append_handle_and_keeps_appending() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        let run_id = NexusRunId("run_truncreopen000000000000000001".to_string());
        let trace_path = nexus_home
            .join("acp")
            .join("runs")
            .join(&run_id.0)
            .join("trace.jsonl");
        std::fs::create_dir_all(trace_path.parent().unwrap()).unwrap();

        #[allow(clippy::cast_possible_truncation)]
        let oversize_len = (TRACE_FILE_SIZE_LIMIT + 1) as usize;
        std::fs::write(&trace_path, vec![b'X'; oversize_len]).unwrap();

        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "orchestration.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });
        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        flush_trace_writer();

        let content = std::fs::read_to_string(&trace_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "the reopened append handle keeps writing: {content}"
        );
        for line in &lines {
            let parsed: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(parsed["run_id"], run_id.0);
        }
        assert!(std::fs::metadata(&trace_path).unwrap().len() <= TRACE_FILE_SIZE_LIMIT);
    }

    /// Mid-run cap: a file that is already close to the limit must be
    /// truncated before the next complete line would exceed it — the writer
    /// tracks its own byte count, not just the size seen at open.
    #[test]
    fn trace_file_size_cap_applies_mid_run() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let nexus_home = tmp.path().join(".nexus42");
        let run_id = NexusRunId("run_midcap0000000000000000000001".to_string());
        let trace_path = nexus_home
            .join("acp")
            .join("runs")
            .join(&run_id.0)
            .join("trace.jsonl");
        std::fs::create_dir_all(trace_path.parent().unwrap()).unwrap();
        // Ten bytes below the cap: no complete event line fits.
        let prefill = TRACE_FILE_SIZE_LIMIT - 10;
        #[allow(clippy::cast_possible_truncation)]
        let prefill_len = prefill as usize;
        std::fs::write(&trace_path, vec![b'X'; prefill_len]).unwrap();

        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "orchestration.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });
        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        append_trace_event_at_nexus_home(&nexus_home, &run_id, &event).unwrap();
        flush_trace_writer();

        let size = std::fs::metadata(&trace_path).unwrap().len();
        assert!(
            size <= TRACE_FILE_SIZE_LIMIT,
            "mid-run cap must hold, got {size} bytes"
        );
        let content = std::fs::read_to_string(&trace_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "the prefill is dropped and both new events fit"
        );
        assert!(
            !content.starts_with('X'),
            "the stale tail must not survive truncation"
        );
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed["event"], "run_started");
    }

    #[test]
    fn trace_file_size_limit_truncates_oversized_file() {
        let _lock = trace_lock();
        reset_trace_writer();
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();
        let run_id = NexusRunId("run_sizelimit0000000000000000001".to_string());
        let trace_path = crate::acp_run_trace_file(home, &run_id.0);

        if let Some(parent) = trace_path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        #[allow(clippy::cast_possible_truncation)]
        let oversize_content = "X".repeat((TRACE_FILE_SIZE_LIMIT + 1) as usize);
        std::fs::write(&trace_path, oversize_content.as_bytes()).unwrap();
        assert!(
            std::fs::metadata(&trace_path).unwrap().len() > TRACE_FILE_SIZE_LIMIT,
            "pre-condition: file should exceed limit"
        );

        let event = NexusTraceEvent::RunStarted(NexusRunStarted {
            schema_version: 1,
            run_id: run_id.clone(),
            entrypoint: "acp.run".to_string(),
            agent_id: None,
            cwd: None,
            pid: None,
            timestamp: now_rfc3339(),
        });

        append_trace_event(home, &run_id, &event).unwrap();
        flush_trace_writer();

        let file_size = std::fs::metadata(&trace_path).unwrap().len();
        assert!(
            file_size <= TRACE_FILE_SIZE_LIMIT,
            "file should be capped at the limit after truncation, got {file_size} bytes"
        );

        let content = std::fs::read_to_string(&trace_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 1, "truncated file should have exactly 1 event");
        let parsed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(parsed["event"], "run_started");
    }
}
