# Concurrency — Master Specification

## Scope

Multi-writer concurrency control for the local-first daemon + CLI model — advisory file lock + heartbeat + zombie detection + CLI integration.

## Current state

**Status**: Normative — advisory file lock + heartbeat + zombie detection + per-row OCC + workspace-session OCC
**Document class**: Master
**Created**: 2026-06-18
**Scope**: Multi-writer concurrency control for the local-first daemon + CLI model — advisory file lock + heartbeat + zombie detection + CLI integration.
**Coordinates with**:

- [novel-writing/multi-work-lifecycle.md](../novel-writing/multi-work-lifecycle.md) — §4-§5 DB-level `runtime_lock_holder`
- [novel-writing/workflow-profile.md](../novel-writing/workflow-profile.md) — completion locking; §11 cron staggering
- [cli-spec.md](../cli/cli-spec.md) — `creator works cron set`, `creator run`, `creator world kb adopt`
- [daemon-runtime.md](../../../.agents/adr/archived/architecture/2026-09-21-daemon-runtime.md) (historical record) — daemon tick / cron supervisor

---

### 1. Problem Statement

The DB-level `works.runtime_lock_holder` column + `RuntimeLockGuard` RAII in `nexus_local_db::runtime_lock` provides a single-process concurrency guard using SQLite's transactional semantics. The single-writer service model uses atomic temp+rename as the safe default; a single service instance owns the daemon role (`apps/nexus-service` over `nexus-core`).

Cron staggering (three-role per-Work automated scheduling) creates **real multi-writer contention**:

- The cron evaluator (`nexus-orchestration` cron supervisor) fires `novel-brainstorm` / `novel-write` / `novel-review-master` on a 1-minute tick.
- The author concurrently runs CLI commands like `creator works cron set` or `creator works reconcile-chapters`.

The DB-level lock (`runtime_lock_holder`) is process-local — it cannot protect against two independent processes (service/scheduler + CLI) racing on `works.schedule_json`. A CAS fix (`set_schedule_json_tx`) provides transactional compare-and-swap on `schedule_json`, but the broader class of cross-process races remains:

| Race class | Source | Risk |
|------------|--------|------|
| `schedule_json` read-modify-write | CLI `cron set` vs scheduler cron-fire enqueue | Lost update |
| `kb_extract_jobs` status mutation | CLI `kb adopt` vs scheduler-driven review-time extract | Duplicate extract |
| `works` row mutation | CLI `creator works` mutations vs scheduler auto-chain | Inconsistent state |

A **hard cross-process advisory lock** (`flock` on `Works/<work_ref>/.lock`) closes this.

The reading/annotations, findings, work-scope KB index and
reference-source read authorities live in the guarded `nexus-core` service (one
engine-owner `CoreService` per daemon; the CLI composes against it). The
concurrency rules in this document are unchanged by that ownership: the core
joins the same writer-protocol pools and file locks, takes the same per-Work
runtime locks, and adds no new mutation path.

---

### 2. Lock Pattern

#### 2.1 File-based Advisory Lock

A companion file `Works/<work_ref>/.lock` serves as the cross-process mutual exclusion point:

- **Acquire**: `flock(LOCK_EX | LOCK_NB)` — exclusive, non-blocking. If the lock is held by another process, `try_acquire` returns immediately with conflict information.
- **Release**: `flock(LOCK_UN)` on drop (RAII). The OS releases `flock` automatically if the process crashes.
- **Metadata**: The lock file body contains plaintext `<pid>:<holder_name>:<expires_at_ms>` for visibility and zombie detection (§6).

#### 2.2 Lock File Format

```
<pid>:<holder_name>:<expires_at_ms>
```

- `<pid>` — OS process ID (decimal)
- `<holder_name>` — human-readable holder identity, one of:
  - `cli:<command_name>` — CLI mutating path (e.g., `cli:cron-set`, `cli:run-outline-chapter`)
  - `daemon:schedule:<schedule_id>` — daemon cron-fire enqueue
- `<expires_at_ms>` — Unix epoch milliseconds when the heartbeat expires (current time + 60 000 ms at acquisition; refreshed every 30 s)

Example: `12345:daemon:schedule:SCH20260618120000:1718700000000`

#### 2.3 Acquisition Contract

```rust
/// Try to acquire the advisory file lock for a Work.
///
/// On success, returns a `FileLockGuard` that releases on drop.
/// On conflict, returns `FileLockError::Locked` with holder details (pid, name, staleness).
/// On I/O failure, returns `FileLockError::Io(io::Error)` (permission denied, disk full, etc.).
///
/// Never blocks — returns immediately.
pub fn try_acquire(work_dir: &Path, holder_name: &str) -> Result<FileLockGuard, FileLockError>;
```

Where `work_dir` is the resolved `Works/<work_ref>/` directory.

#### 2.4 Lock Ordering and Exit-Code Contract

To prevent deadlocks:

1. **File lock BEFORE DB lock.** Acquire `FileLockGuard` before beginning any SQLite transaction that mutates `works` or related rows.
2. **Never acquire two file locks simultaneously** in the same process (single-Work scope per operation).

The CLI maps `try_acquire` failures to distinct exit codes so operators can distinguish temporary contention from persistent I/O failures:

| Error | Stable code | Exit code | Meaning |
|-------|-------------|-----------|---------|
| `FileLockError::Locked` | `E_LOCK` | 75 (`EX_TEMPFAIL`) | Temporary contention — another process holds the lock; retry later. |
| `FileLockError::Io` | `E_LOCK_IO` | 78 (`EX_CONFIG`) | Persistent I/O failure — permission denied, disk full, or missing parent directory; operator intervention required. |

These error types are surfaced through the `CliError` enum:

- `CliError::Locked { holder_pid, holder_name, stale }` → `E_LOCK` + exit 75
- `CliError::LockIo(io::Error)` → `E_LOCK_IO` + exit 78

Callers must **never** map an I/O failure to `E_LOCK` or exit 75 — that would mislead operators into retrying against a permanent environment problem.

#### 2.5 Relationship to DB-Level Runtime Lock

The file-based lock is a **companion** to the DB-level `runtime_lock_holder`. Both must be acquired for mutating paths:

| Layer | Mechanism | Scope | Purpose |
|-------|-----------|-------|---------|
| File lock | `flock` on `.lock` | Cross-process | Prevent daemon ↔ CLI races |
| DB lock | `runtime_lock_holder` column | Single-process | Prevent intra-process concurrency (two CLI commands) |

Acquiring the file lock does **not** automatically acquire the DB lock — callers must acquire both, in order (file lock first, then DB lock inside the transaction).

---

### 3. Daemon-Side Cron Integration

#### 3.1 Cron-Fire Enqueue (try_fire_role)

Before enqueuing a cron-triggered schedule (via `auto_chain::enqueue_cron_schedule`), the daemon must acquire the file lock for the target Work:

1. Resolve `Works/<work_ref>/` directory from the Work record.
2. Call `try_acquire(work_dir, holder_name)` where `holder_name` is `daemon:schedule:<new_schedule_id>`.
3. On success: proceed to enqueue; the `FileLockGuard` must remain alive through the enqueue + DB write.
4. On `FileLockError::Locked`: skip this fire with `info!("cron-supervisor: work is file-locked by {holder}, skipping fire")`; increment `skipped_gated` counter.

#### 3.2 Cron Evaluator (Read-Only)

The cron evaluator (`cron_fires_at_minute`, `has_active_role_schedule`) is **read-only** on `works.schedule_json` and `creator_schedules`. It does **not** need the file lock. This is documented here for clarity — the CAS fix ensures the evaluator never mutates `schedule_json`.

#### 3.3 Per-Work Cron Evaluator Reads

All per-Work cron evaluator reads (schedule_json parse, idempotency guard COUNT) are **read-only** and do not acquire the file lock.

---

### 4. CLI-Side Integration

#### 4.1 Mutating Commands (Lock Required)

The following CLI paths must acquire the file lock before mutating any `works` or `kb_extract_jobs` rows:

| Command | Crate path | Holder name |
|---------|------------|-------------|
| `creator works cron set` | `nexus42::commands::creator::works::cron::handle_set` | `cli:cron-set` |
| `creator run` (all subcommands that mutate) | `nexus42::commands::creator::run::handle_run` | `cli:run` |
| `creator world kb adopt` | `nexus42::commands::creator::world::handle_adopt` | `cli:kb-adopt` |

#### 4.2 Contention and I/O Error Behavior

When a CLI command cannot acquire the file lock because another process holds it:

- Return `CliError::Locked { holder_pid, holder_name, stale }` — a stable error variant.
- Exit with code **75** (`EX_TEMPFAIL`). This is the canonical sysexits code for temporary failure due to resource contention.
- Print a user-friendly message: `E_LOCK: work is held by <holder_name> pid=<holder_pid>; retry after the holder releases`.

When a CLI command cannot acquire the file lock because of an I/O failure (permission denied, disk full, missing parent directory):

- Return `CliError::LockIo(io::Error)` — a stable error variant.
- Exit with code **78** (`EX_CONFIG`). This signals a persistent environment/configuration error that requires operator intervention, **not** a retry.
- Print a user-friendly message: `E_LOCK_IO: could not acquire file lock (<error>); check filesystem permissions and disk space`.

Callers must **never** map an I/O failure to `E_LOCK` or exit 75 — temporary contention and persistent I/O failure are distinct failure modes with distinct exit codes.

#### 4.3 Read-Only Commands (Lock NOT Required)

Commands that only read state do **not** acquire the file lock:
- `creator works cron show`
- `creator works cron list`
- `creator works status` (informational: displays lock holder if present, but does not acquire)

---

### 5. Heartbeat Protocol

#### 5.1 Refresh Interval

The holder must refresh the `expires_at_ms` field in the lock file every **30 seconds** while the lock is held. This is managed by a background tokio task spawned inside `FileLockGuard::new`.

#### 5.2 Write Protocol

The heartbeat task refreshes metadata via the `.lock` **path**, not by seeking or writing the file descriptor that holds `flock`:
1. Builds `<pid>:<holder_name>:<expires_at_ms>` where `expires_at_ms = now_ms + 60_000`.
2. Calls `write_lock_metadata_to_path` in `crates/nexus-local-db/src/file_lock.rs`, which uses `std::fs::write` to overwrite the path's contents. It does not explicitly flush the held lock descriptor.

If the write fails (e.g., disk full), the heartbeat task logs at `error!` and continues retrying. The lock validity window is 60 s — a single missed heartbeat is tolerated.

#### 5.3 Shutdown

When `FileLockGuard` is dropped:
1. The heartbeat task is cancelled (abort handle).
2. `flock(LOCK_UN)` is called on the file descriptor.
3. The lock file is **not** deleted — the content serves as a tombstone for the next acquirer to detect zombie state (§6).

---

### 6. Zombie Detection

#### 6.1 Definition

A lock is **stale** (zombie) when `expires_at_ms` in the lock file content is more than 60 seconds in the past. This indicates:

- The holder process crashed (OS released `flock` automatically).
- The holder's heartbeat thread died.
- The system clock jumped.

#### 6.2 Detection on Acquire

When `try_acquire` succeeds (i.e., `flock` returns without contention), the acquirer reads the existing lock file content:

1. **Fresh / empty** — no lock file, or content parses as empty → fresh lock; no detection log; write metadata and proceed.
2. **Stale (zombie)** — content parses and `expires_at_ms < now_ms − 60_000` → the previous holder was a zombie. Log at `warn!` with the stale holder details (prior `pid`, `holder_name`, `expires_at_ms`). Overwrite with fresh metadata and proceed (the lock was already released by the OS).
3. **Cleanly released** — content parses and `expires_at_ms ≥ now_ms − 60_000` → the previous holder released cleanly but didn't delete the file. Normal — no warning; overwrite and proceed.
4. **Unparseable** — content is non-empty but malformed (a crash between metadata write and flush can leave a partial `<pid>:<holder_name>:<expires_at_ms>` body) → log at `warn!` noting the unparseable prior holder, then overwrite and proceed. Takeover is already authorized by the uncontended `flock`; a parse failure never blocks or fails the acquire (conservative handling mirrors the conflict-path NB, R-V151Q1-09).

Binding clarifications for implementers and reviewers (register `core-and-spoke` / R-DOCS-001):

- **Read before overwrite.** The classification read happens after the successful `flock` and *before* `write_lock_metadata_to_path` writes the fresh body — reading after the overwrite would always classify the new holder.
- **Diagnostics only.** §2.3's pinned signature `try_acquire(work_dir, holder_name) -> Result<FileLockGuard, FileLockError>` is unchanged; detection adds a log event, not a return path, an error variant, or a takeover condition. Lock-taking behavior is identical in all four cases (the OS `flock` arbitrates; the 60 s heartbeat and conflict-path stale reporting of §6.3 are untouched).
- **Stale arithmetic.** `expires_at_ms < now_ms − 60_000` (equivalently `now_ms − expires_at_ms > 60_000` under saturating unsigned subtraction, the form used by the conflict path and `read_lock_holder_info`).
- **Regression observability.** The zombie and clean-release paths must be machine-asserted via the crate's `src/test_tracing.rs` capture (extended from INFO-only to include WARN): warn-emitted-with-holder-details on case 2, warn-on-unparseable on case 4, and silence on cases 1 and 3. The pre-existing expectations — stale file overwritten on acquire, and reacquire-after-clean-drop succeeds — are the case-2 and case-3 outcomes and remain valid, extended (not inverted) by the detection assertions.

#### 6.3 Detection on Conflict

When `try_acquire` fails (i.e., `flock` returns `EAGAIN` or `EWOULDBLOCK`), the caller reads the lock file content to report holder information:

- Parse `<pid>:<holder_name>:<expires_at_ms>` from the file.
- If `expires_at_ms` < `now_ms - 60_000` → set `Locked::stale = true`.
- If `expires_at_ms` ≥ `now_ms - 60_000` → set `Locked::stale = false`.
- Set `Locked::holder_pid` and `Locked::holder_name` from the file.

The `stale` flag is **informational** — the caller cannot break another process's `flock`. The flag signals to the user/operator that the holder has not refreshed its heartbeat and may be deadlocked.

#### 6.4 Stale Lock Recovery

The only safe recovery for a zombie lock is to kill the holder process (SIGTERM) so the OS releases `flock`. The `stale` flag in `Locked` is informational only; the documented action is to terminate the holder (SIGTERM) so the OS releases the lock.

---

### 7. Per-Row Optimistic Concurrency Control (OCC)

#### 7.1 Rationale

The advisory file lock (§2) serialises **intra-Work** mutating paths across processes, but does not guard against **logical state divergence** within the locked scope: if the daemon reads a row's state, then a concurrent internal path (e.g. an inline extractor) modifies the same row before the daemon's write lands, a stale preimage can overwrite a fresher write — even under the file lock.

Per-row OCC adds a **version column** (`INTEGER NOT NULL DEFAULT 0`) to contention-prone tables. Every mutating UPDATE that carries semantic intent (state transition, payload refresh) must:

1. Read the current version from the row (the **preimage**).
2. Issue `UPDATE ... SET ..., version = version + 1 WHERE id = ? AND version = ?`.
3. If `rows_affected == 0`, the version changed between read and write → retry or surface `E_VERSION` (exit 76).

#### 7.2 Versioned Tables

| Table | Version column | Migration | Rationale |
|---|---|---|---|
| `kb_extract_jobs` | `version` | `202606190001` | Promotion status transitions (`mark_confirmed`, `upsert_pending_candidate`), LLM payload refresh (`insert_pending_with_llm`), and cron-side extract job mutation are multi-actor paths where a stale preimage can produce duplicate extracts or lost confirmations. |
| `novel_pool_entries` | `version` | `202606190001` | Pool promote/demote is an `INSERT ... ON CONFLICT DO UPDATE` that can race with concurrent `archive`/`completed` transitions from the FL-E completion hook. |

`works.schedule_json` remains under its own column-value CAS (`set_schedule_json_tx`) because the compare-and-swap target is the JSON content itself, not a monotonic version counter.

#### 7.3 CAS Helper (`nexus-local-db::cas`)

The `cas` module provides two primitives (source: `crates/nexus-local-db/src/cas.rs`):

- **`cas_check(pool, rows_affected, table, id_col, id_val, expected_version) -> Result<(), LocalDbError>`** — call after `UPDATE ... WHERE version = ?`. On `rows_affected == 0`, re-reads the current version and returns `VersionMismatch`.
- **`with_cas_retry(max_attempts, backoff_ms, name, f) -> Result<T, LocalDbError>`** — retries the closure `f` up to `max_attempts` times (default 3, 100 ms) when a `VersionMismatch` is caught. Logs `warn!` on each retry. Any other error is returned immediately without retrying.

#### 7.4 KB-Side CAS Integration (adopt / rescan)

The `creator world kb adopt` path is the primary CAS consumer:

```
1. Read promotion row → version = V
2. Validate canonical_name + block_type → KnowledgeEntry
3. Call mark_confirmed_in_tx_with_cas(tx, job_id, V)
   - UPDATE ... SET promotion_status='confirmed', version=version+1
     WHERE job_id = ? AND promotion_status='pending' AND version = V
4. rows_affected == 0 → check cause:
   - Row is confirmed/rejected → Ok(false) (already handled)
   - Version mismatch → Err(VersionMismatch) → E_VERSION exit 76
5. On success → commit KnowledgeEntry + flip atomically
```

`upsert_pending_candidate` refreshes `proposed_payload` for an existing `pending` row. Cross-chapter rescan and missing-KB detection **must** pass the version from their preimage read through this path to close the TOCTOU window.

#### 7.5 Cron-Side CAS Retry

The daemon cron-fire enqueue path (`cron_supervisor::try_fire_role`) wraps `enqueue_cron_schedule` in a retry loop (3 attempts, 100 ms backoff). When a `VersionMismatch` propagates from a versioned-table mutation inside the fire scope, the loop re-reads the preimage and retries.

**Acquire-order discipline:** file lock → DB lock → CAS (never reverse). The CAS always executes **inside** the file-lock scope (§2.4). Two CAS-protected writes to different tables are sequenced by the file lock; no two-phase commit or distributed consensus is needed (local-only).

#### 7.6 Exit Code Contract

| Error | Code | Exit | Meaning |
|---|---|---|---|
| `LocalDbError::VersionMismatch` | `E_VERSION` | 76 | Row was modified by another writer between read and write; retry the operation. |
| `FileLockError::Locked` | `E_LOCK` | 75 | Temporary file-lock contention; retry later. |
| `FileLockError::Io` | `E_LOCK_IO` | 78 | Persistent I/O failure; operator intervention required. |

All three codes are mapped in `apps/nexus42/src/main.rs` §Exit mapping.

#### 7.7 Anti-Patterns

- **DO NOT** CAS-guard a write that is already fully serialised by the file lock and performs only INSERT (no read-modify-write). The `version` column adds a monotonic counter; INSERT is not a TOCTOU surface.
- **DO NOT** increment `version` on purely informational/read-path queries.
- **DO NOT** add a `version` column to tables outside the versioned scope (`kb_extract_jobs` + `novel_pool_entries`).
- **DO NOT** use `unsafe` for any CAS code.

---

### 8. Status Visibility

#### 8.1 `creator works status --json`

The JSON output includes an optional `lock_holder` field:

```json
{
  "work_id": "...",
  "lock_holder": null,
  ...
}
```

When a lock is held:

```json
{
  "work_id": "...",
  "lock_holder": {
    "pid": 12345,
    "holder_name": "daemon:schedule:SCH20260618120000",
    "expires_at_ms": 1718700000000
  },
  ...
}
```

#### 8.2 `creator world show <work_ref>`

Same `lock_holder` field included in the output.

#### 8.3 Implementation

The lock holder is read from the `.lock` file content only — it does not require acquiring the lock. The read is best-effort: if the file doesn't exist or is unreadable, `lock_holder` is `null`.

---

### 9. Workspace Session OCC

#### 9.1 One authority

HTTP workspace routes and orchestration `workspace.open` / `workspace.commit`
use the same daemon-owned workspace session manager and local-DB authority.
Contracts own the shared camelCase DTOs; orchestration consumes an injected
async `WorkspaceExecutor`. An absent executor is an explicit failure, never
a synthetic path, consumed-only success or fabricated revision.

`open({path})` resolves a safe scope, scans regular-file SHA-256 pre-images,
persists the session and returns
`{sessionId,snapshot:{workspaceRoot,path,existed,fileHashes}}`.
Snapshot and change paths are relative to that opened scope.

#### 9.2 Target-content commit

`commit({sessionId,changes:[{path,op,expectedHash,contentBase64}]})` carries
target bytes for create/modify and opened pre-image hashes for modify/delete.
Create requires absence; delete forbids content. Only regular files with
existing parents are supported. Validate the whole manifest before staging:
at most 128 changes, 1 MiB decoded per file and 8 MiB total; reject malformed,
duplicate, ancestor-overlapping, unsafe or symlink paths and corrupt snapshots.

The transition is: validate pre-images → exclusively stage sibling target
files and original backups with fsync → persist intent and stable revision →
apply atomic per-file replacements plus directory fsync → atomically record
committed and consume the session → return `{revision,committed:true}`.
The same committed request after a lost response returns the same revision
without repeating effects; another request on that session conflicts.

#### 9.3 Retained recovery

Ordinary apply failure durably selects rollback and restores pre-images before
reporting rolled back. Before admitting new writes, restart recovery finishes
applying or undoes rolling-back intents idempotently using pre/post hashes.
The recovery owner survives client/workflow cancellation. Open-session TTL
gates a new intent only; it does not discard admitted recovery.

Validation failure before intent leaves the open session usable. A rolled-back
intent closes it to another attempt; restart between open and commit preserves
a usable open session. A third-state file, changed ancestor, or missing/corrupt
recovery material becomes actionable `recovery_conflict`: retain evidence and
backups, block writes and never overwrite unrelated bytes or publish committed.

#### 9.4 Visibility and external-writer boundary

This is recoverable multi-file commit, **not multi-file filesystem atomic
visibility**: external readers can observe a short inter-file transition.
Nexus locks/CAS do not prevent unrelated writers racing the final check/rename.
Guaranteed completion/rollback requires those writers' quiescence. Exceptional
recovery conflict can leave transitioned bytes until repaired; it must not
claim “nothing changed.” Clients reopen after pre-image conflict rather than
receiving an automatic retry. This file-content domain remains separate from
DB row-version OCC (§7).

## Invariants

The normative constraints for this surface are stated in §Current state; a change must not break them.

## Where it lives

- `apps/nexus-service`
- `crates/nexus-local-db/src/file_lock.rs`
- `crates/nexus-local-db/src/cas.rs`
- `apps/nexus42/src/main.rs`

## Change obligations

Any change that alters the behavior, paths, contracts, or commands described in §Current state updates this page in the same PR.
