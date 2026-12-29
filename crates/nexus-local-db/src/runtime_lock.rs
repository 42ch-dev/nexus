//! Runtime lock acquire/release for per-Work concurrency control.
//!
//! Spec: `novel-writing/multi-work-lifecycle.md` §4 (V1.42 P0 production wiring).
//!
//! Two holder formats:
//! - `cli:<caller_info>:<uuid>` — synchronous CLI mutating commands
//! - `daemon:schedule:<schedule_id>` — daemon auto-chain schedule
//!
//! TTL stale recovery: if `runtime_lock_acquired_at` is older than the
//! configured threshold (default 2h), the daemon may clear the holder
//! before a new acquire.

use sqlx::SqlitePool;

use crate::error::LocalDbError;
use crate::works::{get_work, WorkRecord};

/// Default TTL threshold for stale lock recovery (2 hours in seconds).
pub const DEFAULT_RUNTIME_LOCK_TTL_SECS: i64 = 7200;

/// Build a CLI-format holder string: `cli:<caller_info>:<uuid>`.
#[must_use]
pub fn cli_holder(caller_info: &str) -> String {
    format!("cli:{caller_info}:{}", uuid::Uuid::new_v4())
}

/// Holder prefix of a daemon auto-chain schedule: `daemon:schedule:`.
pub const SCHEDULE_HOLDER_PREFIX: &str = "daemon:schedule:";

/// Build a daemon-format holder string: `daemon:schedule:<schedule_id>`.
#[must_use]
pub fn schedule_holder(schedule_id: &str) -> String {
    format!("{SCHEDULE_HOLDER_PREFIX}{schedule_id}")
}

/// One running schedule run's `(schedule_id, run_state_json)` row.
#[derive(Debug, Clone, sqlx::FromRow)]
struct ScheduleRunRow {
    schedule_id: String,
    run_state_json: Option<String>,
}

/// Read `in_flight.host_session_id` from a stored `run_state_json`.
fn in_flight_host_session_id(run_state_json: Option<&str>) -> Option<String> {
    let state: serde_json::Value = serde_json::from_str(run_state_json?).ok()?;
    state
        .pointer("/in_flight/host_session_id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

/// Every running schedule run for `creator_id` that records an in-flight host
/// session id, newest-updated first with `schedule_id` as a deterministic
/// tie-break.
async fn running_schedule_runs(
    pool: &SqlitePool,
    creator_id: &str,
) -> Result<Vec<(String, String)>, LocalDbError> {
    let rows = sqlx::query_as!(
        ScheduleRunRow,
        "SELECT s.schedule_id AS \"schedule_id!\", CAST(o.run_state_json AS TEXT) AS run_state_json FROM creator_schedules s JOIN orchestration_sessions o ON o.session_id = s.current_session_id WHERE s.creator_id = ? AND s.status = 'running' AND s.current_session_id IS NOT NULL ORDER BY s.updated_at DESC, s.schedule_id",
        creator_id,
    )
    .fetch_all(pool)
    .await
    .map_err(LocalDbError::from)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let host_session_id = in_flight_host_session_id(row.run_state_json.as_deref())?;
            Some((row.schedule_id, host_session_id))
        })
        .collect())
}

/// Resolve the active running schedule run for `creator_id`.
///
/// Returns `(daemon:schedule:<schedule_id>, in_flight.host_session_id)` only
/// when EXACTLY ONE running `creator_schedules` row for `creator_id` has a
/// joined `orchestration_sessions` row recording an in-flight host session id
/// in `run_state_json` — never the public
/// `creator_schedules.current_session_id`. Zero such runs, or more than one
/// (concurrent running schedules are ambiguous), yields `None`: the lookup
/// fails closed and never picks a run by `updated_at`.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn active_schedule_run(
    pool: &SqlitePool,
    creator_id: &str,
) -> Result<Option<(String, String)>, LocalDbError> {
    let runs = running_schedule_runs(pool, creator_id).await?;
    Ok(match runs.as_slice() {
        [(schedule_id, host_session_id)] => {
            Some((schedule_holder(schedule_id), host_session_id.clone()))
        }
        _ => None,
    })
}

/// Resolve the schedule-run holder bound to `session_id`.
///
/// `session_id` is the server-recorded in-flight host session id of a running
/// schedule run, read from the joined `orchestration_sessions` row's
/// `run_state_json` (`in_flight.host_session_id`) — never the public
/// `creator_schedules.current_session_id`. Returns
/// `Some(daemon:schedule:<schedule_id>)` only when a `creator_schedules` row
/// for `creator_id` is `running` and its joined session's in-flight host
/// session id equals `session_id`; a non-running schedule, any other session
/// or another creator yields `None`.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn schedule_holder_for_run(
    pool: &SqlitePool,
    creator_id: &str,
    session_id: &str,
) -> Result<Option<String>, LocalDbError> {
    Ok(running_schedule_runs(pool, creator_id)
        .await?
        .into_iter()
        .find_map(|(schedule_id, host_session_id)| {
            (host_session_id == session_id).then(|| schedule_holder(&schedule_id))
        }))
}

/// Resolve the schedule-run holder bound to the engine session id `session_id`.
///
/// `session_id` is the server-owned `creator_schedules.current_session_id` of a
/// running schedule run, so it resolves between prompts when no prompt's
/// `in_flight.host_session_id` is recorded. Returns
/// `Some((daemon:schedule:<schedule_id>, in_flight.host_session_id))` when the
/// running schedule for `creator_id` owns `session_id`; the host session id is
/// read from the joined `orchestration_sessions.run_state_json` when present
/// and is `None` between prompts. An unknown session, a non-running schedule,
/// another creator, a missing `current_session_id` or more than one running
/// schedule claiming the same session (ambiguous ownership) yields `None`.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn schedule_run_for_session(
    pool: &SqlitePool,
    creator_id: &str,
    session_id: &str,
) -> Result<Option<(String, Option<String>)>, LocalDbError> {
    let rows = sqlx::query_as!(
        ScheduleRunRow,
        "SELECT s.schedule_id AS \"schedule_id!\", CAST(o.run_state_json AS TEXT) AS run_state_json FROM creator_schedules s JOIN orchestration_sessions o ON o.session_id = s.current_session_id WHERE s.creator_id = ? AND s.status = 'running' AND s.current_session_id = ?",
        creator_id,
        session_id,
    )
    .fetch_all(pool)
    .await
    .map_err(LocalDbError::from)?;
    let [row] = rows.as_slice() else {
        return Ok(None);
    };
    let host_session_id = in_flight_host_session_id(row.run_state_json.as_deref());
    Ok(Some((schedule_holder(&row.schedule_id), host_session_id)))
}

/// Read the Work's current runtime-lock holder, if any.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn current_holder(
    pool: &SqlitePool,
    creator_id: &str,
    work_id: &str,
) -> Result<Option<String>, LocalDbError> {
    Ok(get_work(pool, creator_id, work_id)
        .await?
        .and_then(|work| work.runtime_lock_holder))
}

/// Result of a lock acquisition attempt.
#[derive(Debug, Clone)]
pub enum AcquireResult {
    /// Lock acquired successfully.
    Acquired {
        /// The holder string that was written.
        holder: String,
    },
    /// Lock is held by another process.
    Locked {
        /// The current holder.
        holder: String,
        /// When it was acquired (ISO-8601).
        acquired_at: Option<String>,
    },
}

/// Attempt to acquire the runtime lock for a Work.
///
/// If the Work is already locked, returns `AcquireResult::Locked`.
/// Acquisition is one conditional `UPDATE` predicated on the holder *and*
/// acquisition timestamp this attempt observed, so its affected-row count elects
/// exactly one winner among concurrent callers — including contenders that share
/// one holder string, whose takeover still refreshes the timestamp.
/// If `force_stale` is true and the lock is older than `ttl_secs`, the stale
/// holder is taken over by that same election.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails or the Work doesn't exist.
pub async fn acquire_runtime_lock(
    pool: &SqlitePool,
    creator_id: &str,
    work_id: &str,
    holder: &str,
    ttl_secs: i64,
    force_stale: bool,
) -> Result<AcquireResult, LocalDbError> {
    loop {
        let work = get_work(pool, creator_id, work_id).await?.ok_or_else(|| {
            LocalDbError::MissingVersionKey {
                key: format!("works/{work_id}"),
            }
        })?;

        if let Some(existing) = &work.runtime_lock_holder {
            if force_stale && is_lock_stale(&work, ttl_secs) {
                tracing::info!(
                    work_id = %work_id,
                    old_holder = %existing,
                    new_holder = %holder,
                    ttl_secs = ttl_secs,
                    "runtime_lock: clearing stale holder"
                );
            } else {
                return Ok(AcquireResult::Locked {
                    holder: existing.clone(),
                    acquired_at: work.runtime_lock_acquired_at.clone(),
                });
            }
        }

        let elected = elect_runtime_lock(
            pool,
            creator_id,
            work_id,
            holder,
            work.runtime_lock_holder.as_deref(),
            work.runtime_lock_acquired_at.as_deref(),
        )
        .await?;
        if elected {
            return Ok(AcquireResult::Acquired {
                holder: holder.to_string(),
            });
        }
    }
}

/// One compare-and-swap election against the lock state this attempt observed.
///
/// Returns `true` when this attempt owns the row it updated.
async fn elect_runtime_lock(
    pool: &SqlitePool,
    creator_id: &str,
    work_id: &str,
    holder: &str,
    observed_holder: Option<&str>,
    observed_acquired_at: Option<&str>,
) -> Result<bool, LocalDbError> {
    let now = chrono::Utc::now().to_rfc3339();
    // SAFETY: Dynamic SQL required for conditional lock acquire.
    // All values are bound parameters. `IS` matches NULL like `=`, so the
    // observed pair turns the update into a compare-and-swap: a rival that
    // wrote between our read and update leaves zero affected rows. `acquired_at`
    // is part of the predicate because the daemon reuses one schedule holder
    // string, so a takeover that refreshed only the timestamp would otherwise
    // leave a rival's stale observation matching.
    let sql =
        "UPDATE works SET runtime_lock_holder = ?, runtime_lock_acquired_at = ?, updated_at = ? \
               WHERE work_id = ? AND creator_id = ? \
                 AND ((runtime_lock_holder IS NULL AND runtime_lock_acquired_at IS NULL) \
                   OR (runtime_lock_holder IS ? AND runtime_lock_acquired_at IS ?))";
    let result = sqlx::query(sql)
        .bind(holder)
        .bind(&now)
        .bind(&now)
        .bind(work_id)
        .bind(creator_id)
        .bind(observed_holder)
        .bind(observed_acquired_at)
        .execute(pool)
        .await
        .map_err(LocalDbError::from)?;
    Ok(result.rows_affected() == 1)
}

/// Atomically verify that `holder` still owns the runtime lock and refresh its
/// acquisition timestamp.
///
/// The check and refresh are one conditional `UPDATE`, so a concurrent release
/// or stale takeover either happened before it (holder differs, zero rows) or
/// observes the refreshed timestamp and loses its own compare-and-swap. Returns
/// `Ok(true)` only when the recorded holder matched `holder` at the instant of
/// the update; `Ok(false)` when the lock is unheld or held by another holder.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn fence_runtime_lock(
    pool: &SqlitePool,
    creator_id: &str,
    work_id: &str,
    holder: &str,
) -> Result<bool, LocalDbError> {
    let now = chrono::Utc::now().to_rfc3339();
    // SAFETY: Dynamic SQL required for conditional lock fence.
    // All values are bound parameters. Refreshing `acquired_at` in the same
    // statement invalidates a stale takeover that observed the older value,
    // because its election predicate includes `runtime_lock_acquired_at`.
    let sql = "UPDATE works SET runtime_lock_acquired_at = ?, updated_at = ? \
               WHERE work_id = ? AND creator_id = ? AND runtime_lock_holder = ? \
                 AND runtime_lock_acquired_at IS NOT NULL";
    let result = sqlx::query(sql)
        .bind(&now)
        .bind(&now)
        .bind(work_id)
        .bind(creator_id)
        .bind(holder)
        .execute(pool)
        .await
        .map_err(LocalDbError::from)?;
    Ok(result.rows_affected() == 1)
}

/// Release the runtime lock for a Work.
///
/// Only releases if the current holder matches `expected_holder`.
/// This prevents one process from releasing another's lock.
///
/// Returns `Ok(true)` if the lock was released, `Ok(false)` if the
/// lock was already gone or held by a different process.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn release_runtime_lock(
    pool: &SqlitePool,
    creator_id: &str,
    work_id: &str,
    expected_holder: &str,
) -> Result<bool, LocalDbError> {
    let now = chrono::Utc::now().to_rfc3339();
    // SAFETY: Dynamic SQL required for conditional lock release.
    // Only clears if holder matches to prevent cross-process release.
    let sql = "UPDATE works SET runtime_lock_holder = NULL, runtime_lock_acquired_at = NULL, updated_at = ? \
               WHERE work_id = ? AND creator_id = ? AND runtime_lock_holder = ?";
    let result = sqlx::query(sql)
        .bind(&now)
        .bind(work_id)
        .bind(creator_id)
        .bind(expected_holder)
        .execute(pool)
        .await
        .map_err(LocalDbError::from)?;

    Ok(result.rows_affected() > 0)
}

/// Check if a Work's runtime lock is stale (older than TTL).
///
/// Returns `false` if no lock is present or no `acquired_at` timestamp.
#[must_use]
pub fn is_lock_stale(work: &WorkRecord, ttl_secs: i64) -> bool {
    let Some(ref acquired_at_str) = work.runtime_lock_acquired_at else {
        return false;
    };
    let Some(holder) = &work.runtime_lock_holder else {
        return false;
    };

    let Ok(acquired) = chrono::DateTime::parse_from_rfc3339(acquired_at_str) else {
        tracing::warn!(
            holder = %holder,
            acquired_at = %acquired_at_str,
            "runtime_lock: malformed acquired_at timestamp, treating as stale"
        );
        return true;
    };

    let elapsed = chrono::Utc::now().signed_duration_since(acquired.with_timezone(&chrono::Utc));
    elapsed.num_seconds() > ttl_secs
}

/// Clear any stale runtime locks on a Work if TTL exceeded.
///
/// Returns `Ok(true)` if a stale lock was cleared, `Ok(false)` otherwise.
///
/// # Errors
///
/// Returns `LocalDbError` if the database query fails.
pub async fn clear_stale_lock(
    pool: &SqlitePool,
    creator_id: &str,
    work_id: &str,
    ttl_secs: i64,
) -> Result<bool, LocalDbError> {
    let work = get_work(pool, creator_id, work_id).await?.ok_or_else(|| {
        LocalDbError::MissingVersionKey {
            key: format!("works/{work_id}"),
        }
    })?;

    if !is_lock_stale(&work, ttl_secs) {
        return Ok(false);
    }

    let now = chrono::Utc::now().to_rfc3339();
    let stale_holder = work.runtime_lock_holder.as_deref().unwrap_or("?");
    tracing::info!(
        work_id = %work_id,
        stale_holder = %stale_holder,
        ttl_secs = ttl_secs,
        "runtime_lock: clearing stale lock"
    );

    // SAFETY: Dynamic SQL for conditional stale lock clear.
    let sql = "UPDATE works SET runtime_lock_holder = NULL, runtime_lock_acquired_at = NULL, updated_at = ? \
               WHERE work_id = ? AND creator_id = ?";
    sqlx::query(sql)
        .bind(&now)
        .bind(work_id)
        .bind(creator_id)
        .execute(pool)
        .await
        .map_err(LocalDbError::from)?;

    Ok(true)
}

/// Read the current TTL threshold from the environment variable
/// `NEXUS_RUNTIME_LOCK_TTL_SECS`, falling back to the default.
#[must_use]
pub fn ttl_from_env() -> i64 {
    std::env::var("NEXUS_RUNTIME_LOCK_TTL_SECS")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(DEFAULT_RUNTIME_LOCK_TTL_SECS)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::test_support::{fresh_engine_pool, fresh_pool};
    use crate::works;

    fn sample_work(work_id: &str) -> WorkRecord {
        works::sample_work_for_test(work_id)
    }

    #[tokio::test]
    async fn test_acquire_and_release_lock() {
        let (_dir, pool) = fresh_pool().await;
        let record = sample_work("wrk_lock_01");
        works::create_work(&pool, &record).await.unwrap();

        let holder = cli_holder("test_caller");
        let result = acquire_runtime_lock(&pool, "ctr_test", "wrk_lock_01", &holder, 7200, false)
            .await
            .unwrap();

        match result {
            AcquireResult::Acquired { holder: h } => assert_eq!(h, holder),
            AcquireResult::Locked { .. } => panic!("should have acquired"),
        }

        let work = works::get_work(&pool, "ctr_test", "wrk_lock_01")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(work.runtime_lock_holder.as_deref(), Some(holder.as_str()));
        assert!(work.runtime_lock_acquired_at.is_some());

        let released = release_runtime_lock(&pool, "ctr_test", "wrk_lock_01", &holder)
            .await
            .unwrap();
        assert!(released);

        let work = works::get_work(&pool, "ctr_test", "wrk_lock_01")
            .await
            .unwrap()
            .unwrap();
        assert!(work.runtime_lock_holder.is_none());
        assert!(work.runtime_lock_acquired_at.is_none());
    }

    #[tokio::test]
    async fn test_second_acquire_fails_when_locked() {
        let (_dir, pool) = fresh_pool().await;
        let record = sample_work("wrk_lock_02");
        works::create_work(&pool, &record).await.unwrap();

        let holder1 = cli_holder("caller_1");
        let holder2 = cli_holder("caller_2");

        let result1 = acquire_runtime_lock(&pool, "ctr_test", "wrk_lock_02", &holder1, 7200, false)
            .await
            .unwrap();
        assert!(matches!(result1, AcquireResult::Acquired { .. }));

        let result2 = acquire_runtime_lock(&pool, "ctr_test", "wrk_lock_02", &holder2, 7200, false)
            .await
            .unwrap();
        match result2 {
            AcquireResult::Locked { holder, .. } => assert_eq!(holder, holder1),
            AcquireResult::Acquired { .. } => panic!("should not acquire when locked"),
        }
    }

    #[tokio::test]
    async fn test_release_wrong_holder_noop() {
        let (_dir, pool) = fresh_pool().await;
        let record = sample_work("wrk_lock_03");
        works::create_work(&pool, &record).await.unwrap();

        let holder = cli_holder("real_owner");
        acquire_runtime_lock(&pool, "ctr_test", "wrk_lock_03", &holder, 7200, false)
            .await
            .unwrap();

        let released = release_runtime_lock(&pool, "ctr_test", "wrk_lock_03", "wrong_owner")
            .await
            .unwrap();
        assert!(!released);

        let work = works::get_work(&pool, "ctr_test", "wrk_lock_03")
            .await
            .unwrap()
            .unwrap();
        assert!(work.runtime_lock_holder.is_some());
    }

    #[tokio::test]
    async fn test_stale_lock_recovery() {
        let (_dir, pool) = fresh_pool().await;
        let record = sample_work("wrk_lock_04");
        works::create_work(&pool, &record).await.unwrap();

        let holder = cli_holder("stale_caller");
        acquire_runtime_lock(&pool, "ctr_test", "wrk_lock_04", &holder, 7200, false)
            .await
            .unwrap();

        let three_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
        let patch = works::WorkPatch {
            runtime_lock_acquired_at: Some(Some(three_hours_ago)),
            ..Default::default()
        };
        works::patch_work(
            &pool,
            "ctr_test",
            "wrk_lock_04",
            &patch,
            &chrono::Utc::now().to_rfc3339(),
        )
        .await
        .unwrap();

        let new_holder = cli_holder("new_caller");
        let result =
            acquire_runtime_lock(&pool, "ctr_test", "wrk_lock_04", &new_holder, 7200, true)
                .await
                .unwrap();

        match result {
            AcquireResult::Acquired { holder: h } => assert_eq!(h, new_holder),
            AcquireResult::Locked { .. } => panic!("should have force-acquired stale lock"),
        }

        let work = works::get_work(&pool, "ctr_test", "wrk_lock_04")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            work.runtime_lock_holder.as_deref(),
            Some(new_holder.as_str())
        );
    }

    #[tokio::test]
    async fn fence_runtime_lock_validates_and_refreshes_the_recorded_holder() {
        let (_dir, pool) = fresh_pool().await;
        works::create_work(&pool, &sample_work("wrk_fence_01"))
            .await
            .unwrap();
        let holder = cli_holder("fence_owner");
        acquire_runtime_lock(&pool, "ctr_test", "wrk_fence_01", &holder, 7200, false)
            .await
            .unwrap();

        let three_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
        let patch = works::WorkPatch {
            runtime_lock_acquired_at: Some(Some(three_hours_ago)),
            ..Default::default()
        };
        works::patch_work(
            &pool,
            "ctr_test",
            "wrk_fence_01",
            &patch,
            &chrono::Utc::now().to_rfc3339(),
        )
        .await
        .unwrap();

        assert!(
            fence_runtime_lock(&pool, "ctr_test", "wrk_fence_01", &holder)
                .await
                .unwrap(),
            "the recorded holder fences and refreshes its stale timestamp"
        );
        let work = works::get_work(&pool, "ctr_test", "wrk_fence_01")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(work.runtime_lock_holder.as_deref(), Some(holder.as_str()));
        assert!(
            !is_lock_stale(&work, 7200),
            "the fence refreshes acquired_at"
        );

        assert!(
            !fence_runtime_lock(&pool, "ctr_test", "wrk_fence_01", "cli:other:0")
                .await
                .unwrap(),
            "a foreign holder is refused"
        );

        assert!(
            release_runtime_lock(&pool, "ctr_test", "wrk_fence_01", &holder)
                .await
                .unwrap()
        );
        assert!(
            !fence_runtime_lock(&pool, "ctr_test", "wrk_fence_01", &holder)
                .await
                .unwrap(),
            "a released holder no longer fences"
        );
    }

    #[tokio::test]
    async fn fence_runtime_lock_refuses_after_a_stale_takeover() {
        let (_dir, pool) = fresh_pool().await;
        works::create_work(&pool, &sample_work("wrk_fence_02"))
            .await
            .unwrap();
        let incumbent = cli_holder("incumbent");
        acquire_runtime_lock(&pool, "ctr_test", "wrk_fence_02", &incumbent, 7200, false)
            .await
            .unwrap();

        let three_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
        let patch = works::WorkPatch {
            runtime_lock_acquired_at: Some(Some(three_hours_ago)),
            ..Default::default()
        };
        works::patch_work(
            &pool,
            "ctr_test",
            "wrk_fence_02",
            &patch,
            &chrono::Utc::now().to_rfc3339(),
        )
        .await
        .unwrap();

        let contender = cli_holder("contender");
        let acquired =
            acquire_runtime_lock(&pool, "ctr_test", "wrk_fence_02", &contender, 7200, true)
                .await
                .unwrap();
        assert!(matches!(acquired, AcquireResult::Acquired { .. }));

        assert!(
            !fence_runtime_lock(&pool, "ctr_test", "wrk_fence_02", &incumbent)
                .await
                .unwrap(),
            "the displaced holder cannot fence after the takeover"
        );
        assert!(
            fence_runtime_lock(&pool, "ctr_test", "wrk_fence_02", &contender)
                .await
                .unwrap(),
            "the new holder fences"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_fence_and_stale_takeover_are_serialized() {
        let (_dir, pool) = fresh_pool().await;
        for i in 0..25 {
            let work_id = format!("wrk_fence_race_{i:02}");
            works::create_work(&pool, &sample_work(&work_id))
                .await
                .unwrap();
            let incumbent = cli_holder("incumbent");
            acquire_runtime_lock(&pool, "ctr_test", &work_id, &incumbent, 7200, false)
                .await
                .unwrap();

            let three_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
            let patch = works::WorkPatch {
                runtime_lock_acquired_at: Some(Some(three_hours_ago)),
                ..Default::default()
            };
            works::patch_work(
                &pool,
                "ctr_test",
                &work_id,
                &patch,
                &chrono::Utc::now().to_rfc3339(),
            )
            .await
            .unwrap();

            let contender = cli_holder("contender");
            let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
            let pool_fence = pool.clone();
            let work_fence = work_id.clone();
            let incumbent_fence = incumbent.clone();
            let barrier_fence = barrier.clone();
            let fence = tokio::spawn(async move {
                barrier_fence.wait().await;
                fence_runtime_lock(&pool_fence, "ctr_test", &work_fence, &incumbent_fence)
                    .await
                    .unwrap()
            });
            let pool_takeover = pool.clone();
            let work_takeover = work_id.clone();
            let contender_takeover = contender.clone();
            let takeover = tokio::spawn(async move {
                barrier.wait().await;
                acquire_runtime_lock(
                    &pool_takeover,
                    "ctr_test",
                    &work_takeover,
                    &contender_takeover,
                    7200,
                    true,
                )
                .await
                .unwrap()
            });

            let fence_won = fence.await.unwrap();
            let takeover_result = takeover.await.unwrap();
            let holder_now = current_holder(&pool, "ctr_test", &work_id).await.unwrap();
            if fence_won {
                assert!(
                    matches!(takeover_result, AcquireResult::Locked { .. }),
                    "iteration {i}: a successful fence blocks the stale takeover"
                );
                assert_eq!(holder_now.as_deref(), Some(incumbent.as_str()));
            } else {
                assert!(
                    matches!(takeover_result, AcquireResult::Acquired { .. }),
                    "iteration {i}: a lost fence means the takeover won"
                );
                assert_eq!(holder_now.as_deref(), Some(contender.as_str()));
            }
        }
    }

    #[tokio::test]
    async fn test_clear_stale_lock() {
        let (_dir, pool) = fresh_pool().await;
        let record = sample_work("wrk_lock_05");
        works::create_work(&pool, &record).await.unwrap();

        let holder = cli_holder("stale_owner");
        acquire_runtime_lock(&pool, "ctr_test", "wrk_lock_05", &holder, 7200, false)
            .await
            .unwrap();

        let five_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(5)).to_rfc3339();
        let patch = works::WorkPatch {
            runtime_lock_acquired_at: Some(Some(five_hours_ago)),
            ..Default::default()
        };
        works::patch_work(
            &pool,
            "ctr_test",
            "wrk_lock_05",
            &patch,
            &chrono::Utc::now().to_rfc3339(),
        )
        .await
        .unwrap();

        let cleared = clear_stale_lock(&pool, "ctr_test", "wrk_lock_05", 7200)
            .await
            .unwrap();
        assert!(cleared);

        let work = works::get_work(&pool, "ctr_test", "wrk_lock_05")
            .await
            .unwrap()
            .unwrap();
        assert!(work.runtime_lock_holder.is_none());
    }

    #[tokio::test]
    async fn test_is_lock_stale_no_lock() {
        let work = sample_work("wrk_stale_none");
        assert!(!is_lock_stale(&work, 7200));
    }

    #[tokio::test]
    async fn test_is_lock_stale_malformed_timestamp() {
        let mut work = sample_work("wrk_stale_malformed");
        work.runtime_lock_holder = Some("cli:bad:ts".to_string());
        work.runtime_lock_acquired_at = Some("not-a-timestamp".to_string());
        assert!(is_lock_stale(&work, 7200));
    }

    #[test]
    fn test_cli_holder_format() {
        let holder = cli_holder("pid123");
        assert!(holder.starts_with("cli:pid123:"));
        let parts: Vec<&str> = holder.split(':').collect();
        assert_eq!(parts.len(), 3);
        assert!(uuid::Uuid::parse_str(parts[2]).is_ok());
    }

    #[test]
    fn test_schedule_holder_format() {
        let holder = schedule_holder("ACH20260611120000123");
        assert_eq!(holder, "daemon:schedule:ACH20260611120000123");
    }

    #[tokio::test]
    #[allow(clippy::too_many_lines)] // one fixture with four lookup scenarios
    async fn schedule_holder_for_run_matches_in_flight_host_session() {
        let (_dir, pool) = fresh_engine_pool().await;
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO orchestration_sessions \
             (session_id, creator_id, preset_id, preset_version, status, context_json, \
              run_state_json, created_at, updated_at) \
             VALUES ('sess_run_1', 'ctr_test', 'test', 1, 'running', '{}', \
                     '{\"in_flight\":{\"host_session_id\":\"host-sess-1\"}}', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO creator_schedules \
             (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
              current_core_context_version, current_session_id, created_at, updated_at) \
             VALUES ('SCH20260611120000', 'ctr_test', 'test', 1, 'running', 'serial', 0, \
                     'sess_run_1', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(
            schedule_holder_for_run(&pool, "ctr_test", "host-sess-1")
                .await
                .unwrap(),
            Some(schedule_holder("SCH20260611120000")),
            "the run's in-flight host session resolves its schedule holder"
        );
        assert_eq!(
            schedule_holder_for_run(&pool, "ctr_test", "sess_run_1")
                .await
                .unwrap(),
            None,
            "the public current_session_id yields no holder"
        );
        assert_eq!(
            schedule_holder_for_run(&pool, "ctr_test", "sess_other")
                .await
                .unwrap(),
            None,
            "a session that is not the schedule's run yields no holder"
        );
        assert_eq!(
            schedule_holder_for_run(&pool, "ctr_other", "host-sess-1")
                .await
                .unwrap(),
            None,
            "another creator cannot claim the schedule holder"
        );

        sqlx::query(
            "INSERT INTO orchestration_sessions \
             (session_id, creator_id, preset_id, preset_version, status, context_json, \
              run_state_json, created_at, updated_at) \
             VALUES ('sess_blob_1', 'ctr_test', 'test', 1, 'running', '{}', ?, ?, ?)",
        )
        .bind(br#"{"in_flight":{"host_session_id":"host-sess-blob"}}"#.to_vec())
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO creator_schedules \
             (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
              current_core_context_version, current_session_id, created_at, updated_at) \
             VALUES ('SCH20260611120002', 'ctr_test', 'test', 1, 'running', 'serial', 0, \
                     'sess_blob_1', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            schedule_holder_for_run(&pool, "ctr_test", "host-sess-blob")
                .await
                .unwrap(),
            Some(schedule_holder("SCH20260611120002")),
            "a BLOB-stored run_state_json resolves its schedule holder"
        );

        sqlx::query(
            "INSERT INTO orchestration_sessions \
             (session_id, creator_id, preset_id, preset_version, status, context_json, \
              run_state_json, created_at, updated_at) \
             VALUES ('sess_done_1', 'ctr_test', 'test', 1, 'completed', '{}', \
                     '{\"in_flight\":{\"host_session_id\":\"host-sess-done\"}}', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO creator_schedules \
             (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
              current_core_context_version, current_session_id, created_at, updated_at) \
             VALUES ('SCH20260611120001', 'ctr_test', 'test', 1, 'completed', 'serial', 0, \
                     'sess_done_1', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            schedule_holder_for_run(&pool, "ctr_test", "host-sess-done")
                .await
                .unwrap(),
            None,
            "a non-running schedule yields no holder"
        );
    }

    #[tokio::test]
    async fn schedule_run_for_session_resolves_by_engine_session_id() {
        let (_dir, pool) = fresh_engine_pool().await;
        let now = chrono::Utc::now().timestamp();
        for (session_id, run_state, status) in [
            (
                "sess_engine_1",
                "{\"in_flight\":{\"host_session_id\":\"host-sess-1\"}}",
                "running",
            ),
            ("sess_between_prompts", "{}", "running"),
            ("sess_null_state", "", "running"),
            (
                "sess_completed",
                "{\"in_flight\":{\"host_session_id\":\"host-sess-done\"}}",
                "completed",
            ),
        ] {
            sqlx::query(
                "INSERT INTO orchestration_sessions \
                 (session_id, creator_id, preset_id, preset_version, status, context_json, \
                  run_state_json, created_at, updated_at) \
                 VALUES (?, 'ctr_test', 'test', 1, 'running', '{}', ?, ?, ?)",
            )
            .bind(session_id)
            .bind((!run_state.is_empty()).then(|| run_state.to_string()))
            .bind(now)
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO creator_schedules \
                 (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
                  current_core_context_version, current_session_id, created_at, updated_at) \
                 VALUES (?, 'ctr_test', 'test', 1, ?, 'serial', 0, ?, ?, ?)",
            )
            .bind(format!("SCH_{session_id}"))
            .bind(status)
            .bind(session_id)
            .bind(now)
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();
        }

        assert_eq!(
            schedule_run_for_session(&pool, "ctr_test", "sess_engine_1")
                .await
                .unwrap(),
            Some((
                schedule_holder("SCH_sess_engine_1"),
                Some("host-sess-1".to_string())
            )),
            "the running schedule's current_session_id resolves holder and in-flight host session"
        );
        assert_eq!(
            schedule_run_for_session(&pool, "ctr_test", "sess_between_prompts")
                .await
                .unwrap(),
            Some((schedule_holder("SCH_sess_between_prompts"), None)),
            "a running schedule with in_flight absent still resolves its holder"
        );
        assert_eq!(
            schedule_run_for_session(&pool, "ctr_test", "sess_null_state")
                .await
                .unwrap(),
            Some((schedule_holder("SCH_sess_null_state"), None)),
            "a running schedule with NULL run_state_json still resolves its holder"
        );
        assert_eq!(
            schedule_run_for_session(&pool, "ctr_test", "sess_completed")
                .await
                .unwrap(),
            None,
            "a non-running schedule yields no holder"
        );
        assert_eq!(
            schedule_run_for_session(&pool, "ctr_other", "sess_engine_1")
                .await
                .unwrap(),
            None,
            "another creator cannot claim the schedule holder"
        );
        assert_eq!(
            schedule_run_for_session(&pool, "ctr_test", "sess_unknown")
                .await
                .unwrap(),
            None,
            "an unknown session yields no holder"
        );
    }

    #[tokio::test]
    async fn schedule_run_for_session_fails_closed_on_ambiguous_running_schedules() {
        let (_dir, pool) = fresh_engine_pool().await;
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO orchestration_sessions \
             (session_id, creator_id, preset_id, preset_version, status, context_json, \
              run_state_json, created_at, updated_at) \
             VALUES ('sess_shared', 'ctr_test', 'test', 1, 'running', '{}', \
              '{\"in_flight\":{\"host_session_id\":\"host-sess-shared\"}}', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        for schedule_id in ["SCH_A", "SCH_B"] {
            sqlx::query(
                "INSERT INTO creator_schedules \
                 (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
                  current_core_context_version, current_session_id, created_at, updated_at) \
                 VALUES (?, 'ctr_test', 'test', 1, 'running', 'serial', 0, 'sess_shared', ?, ?)",
            )
            .bind(schedule_id)
            .bind(now)
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            schedule_run_for_session(&pool, "ctr_test", "sess_shared")
                .await
                .unwrap(),
            None,
            "two running schedules sharing current_session_id are ambiguous; fail closed"
        );
        sqlx::query(
            "UPDATE creator_schedules SET status = 'completed' WHERE schedule_id = 'SCH_B'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            schedule_run_for_session(&pool, "ctr_test", "sess_shared")
                .await
                .unwrap(),
            Some((
                schedule_holder("SCH_A"),
                Some("host-sess-shared".to_string())
            )),
            "one remaining running schedule resolves unambiguously"
        );
    }

    #[tokio::test]
    async fn active_schedule_run_returns_the_running_run_with_an_in_flight_host_session() {
        let (_dir, pool) = fresh_engine_pool().await;
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO orchestration_sessions \
             (session_id, creator_id, preset_id, preset_version, status, context_json, \
              run_state_json, created_at, updated_at) \
             VALUES ('sess_active', 'ctr_test', 'test', 1, 'running', '{}', \
                     '{\"in_flight\":{\"host_session_id\":\"host-active\"}}', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO creator_schedules \
             (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
              current_core_context_version, current_session_id, created_at, updated_at) \
             VALUES ('SCH_ACTIVE', 'ctr_test', 'test', 1, 'running', 'serial', 0, \
                     'sess_active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        // A newer running schedule without an in-flight host session is not a
        // dispatchable schedule run, so it must be skipped rather than shadow
        // the run that has one.
        sqlx::query(
            "INSERT INTO orchestration_sessions \
             (session_id, creator_id, preset_id, preset_version, status, context_json, \
              run_state_json, created_at, updated_at) \
             VALUES ('sess_no_flight', 'ctr_test', 'test', 1, 'running', '{}', '{}', ?, ?)",
        )
        .bind(now + 1)
        .bind(now + 1)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO creator_schedules \
             (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
              current_core_context_version, current_session_id, created_at, updated_at) \
             VALUES ('SCH_NO_FLIGHT', 'ctr_test', 'test', 1, 'running', 'serial', 0, \
                     'sess_no_flight', ?, ?)",
        )
        .bind(now + 1)
        .bind(now + 1)
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(
            active_schedule_run(&pool, "ctr_test").await.unwrap(),
            Some((schedule_holder("SCH_ACTIVE"), "host-active".to_string())),
            "the active running schedule run yields its holder and in-flight host session id"
        );
        assert_eq!(
            active_schedule_run(&pool, "ctr_other").await.unwrap(),
            None,
            "another creator has no active schedule run"
        );

        sqlx::query(
            "UPDATE creator_schedules SET status = 'completed' WHERE schedule_id = 'SCH_ACTIVE'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            active_schedule_run(&pool, "ctr_test").await.unwrap(),
            None,
            "a non-running schedule yields no active run"
        );
    }

    #[tokio::test]
    async fn active_schedule_run_fails_closed_on_ambiguous_running_schedules() {
        let (_dir, pool) = fresh_engine_pool().await;
        let now = chrono::Utc::now().timestamp();
        for (session_id, host_session_id, schedule_id, updated_at) in [
            ("sess_run_a", "host-sess-a", "SCH_A", now),
            ("sess_run_b", "host-sess-b", "SCH_B", now + 1),
        ] {
            sqlx::query(
                "INSERT INTO orchestration_sessions \
                 (session_id, creator_id, preset_id, preset_version, status, context_json, \
                  run_state_json, created_at, updated_at) \
                 VALUES (?, 'ctr_test', 'test', 1, 'running', '{}', ?, ?, ?)",
            )
            .bind(session_id)
            .bind(format!(
                "{{\"in_flight\":{{\"host_session_id\":\"{host_session_id}\"}}}}"
            ))
            .bind(updated_at)
            .bind(updated_at)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO creator_schedules \
                 (schedule_id, creator_id, preset_id, preset_version, status, concurrency_kind, \
                  current_core_context_version, current_session_id, created_at, updated_at) \
                 VALUES (?, 'ctr_test', 'test', 1, 'running', 'serial', 0, ?, ?, ?)",
            )
            .bind(schedule_id)
            .bind(session_id)
            .bind(updated_at)
            .bind(updated_at)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            active_schedule_run(&pool, "ctr_test").await.unwrap(),
            None,
            "two running schedules with in-flight host sessions are ambiguous; fail closed"
        );
        sqlx::query(
            "UPDATE creator_schedules SET status = 'completed' WHERE schedule_id = 'SCH_B'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            active_schedule_run(&pool, "ctr_test").await.unwrap(),
            Some((schedule_holder("SCH_A"), "host-sess-a".to_string())),
            "one remaining running run resolves unambiguously"
        );
    }

    /// Two contenders start their acquire together on one barrier.
    async fn race(
        pool: &SqlitePool,
        work_id: &str,
        force_stale: bool,
    ) -> Vec<(String, AcquireResult)> {
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let mut tasks = Vec::new();
        for slot in 0..2 {
            let pool = pool.clone();
            let barrier = barrier.clone();
            let work_id = work_id.to_string();
            let holder = cli_holder(&format!("racer_{slot}"));
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                let result =
                    acquire_runtime_lock(&pool, "ctr_test", &work_id, &holder, 7200, force_stale)
                        .await
                        .unwrap();
                (holder, result)
            }));
        }
        let mut results = Vec::new();
        for task in tasks {
            results.push(task.await.unwrap());
        }
        results
    }

    /// Exactly one contender acquired, every loser names that holder, and only
    /// the winner's holder is persisted.
    async fn assert_one_winner(
        pool: &SqlitePool,
        work_id: &str,
        results: &[(String, AcquireResult)],
    ) {
        let winners: Vec<&String> = results
            .iter()
            .filter_map(|(holder, result)| match result {
                AcquireResult::Acquired { .. } => Some(holder),
                AcquireResult::Locked { .. } => None,
            })
            .collect();
        assert_eq!(winners.len(), 1, "exactly one winner: {results:?}");
        let winner = winners[0];
        for (_, result) in results {
            if let AcquireResult::Locked { holder, .. } = result {
                assert_eq!(holder, winner, "the loser reports the winner");
            }
        }
        let work = works::get_work(pool, "ctr_test", work_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            work.runtime_lock_holder.as_ref(),
            Some(winner),
            "only the winner's holder is persisted"
        );
    }

    /// A read-then-unconditional-update acquire lets both contenders win; the
    /// conditional election must leave exactly one `Acquired` and one `Locked`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_simultaneous_acquire_elects_exactly_one_winner() {
        let (_dir, pool) = fresh_pool().await;

        for round in 0..8 {
            let work_id = format!("wrk_race_{round}");
            works::create_work(&pool, &sample_work(&work_id))
                .await
                .unwrap();
            let results = race(&pool, &work_id, false).await;
            assert_one_winner(&pool, &work_id, &results).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_simultaneous_stale_takeover_elects_exactly_one_winner() {
        let (_dir, pool) = fresh_pool().await;

        for round in 0..4 {
            let work_id = format!("wrk_race_stale_{round}");
            works::create_work(&pool, &sample_work(&work_id))
                .await
                .unwrap();
            let stale = cli_holder("stale_owner");
            acquire_runtime_lock(&pool, "ctr_test", &work_id, &stale, 7200, false)
                .await
                .unwrap();
            let three_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
            works::patch_work(
                &pool,
                "ctr_test",
                &work_id,
                &works::WorkPatch {
                    runtime_lock_acquired_at: Some(Some(three_hours_ago)),
                    ..Default::default()
                },
                &chrono::Utc::now().to_rfc3339(),
            )
            .await
            .unwrap();

            let results = race(&pool, &work_id, true).await;
            assert_one_winner(&pool, &work_id, &results).await;
        }
    }

    /// The daemon schedule caller reuses one deterministic holder string, so a
    /// stale takeover must also pin the observed acquisition timestamp: after the
    /// first contender refreshes it, the second contender's stale snapshot is no
    /// longer current even though the holder text is unchanged.
    #[tokio::test]
    async fn test_same_holder_stale_takeover_elects_exactly_one_winner() {
        let (_dir, pool) = fresh_pool().await;
        let work_id = "wrk_race_stale_same_holder";
        works::create_work(&pool, &sample_work(work_id))
            .await
            .unwrap();

        let holder = schedule_holder("SCH20260611120000");
        acquire_runtime_lock(&pool, "ctr_test", work_id, &holder, 7200, false)
            .await
            .unwrap();
        let three_hours_ago = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
        works::patch_work(
            &pool,
            "ctr_test",
            work_id,
            &works::WorkPatch {
                runtime_lock_acquired_at: Some(Some(three_hours_ago)),
                ..Default::default()
            },
            &chrono::Utc::now().to_rfc3339(),
        )
        .await
        .unwrap();

        let observed = works::get_work(&pool, "ctr_test", work_id)
            .await
            .unwrap()
            .unwrap();
        assert!(is_lock_stale(&observed, 7200), "seed row must be stale");
        let stale_holder = observed.runtime_lock_holder.as_deref();
        let stale_at = observed.runtime_lock_acquired_at.as_deref();

        let first = elect_runtime_lock(&pool, "ctr_test", work_id, &holder, stale_holder, stale_at)
            .await
            .unwrap();
        let second =
            elect_runtime_lock(&pool, "ctr_test", work_id, &holder, stale_holder, stale_at)
                .await
                .unwrap();
        assert_eq!(
            usize::from(first) + usize::from(second),
            1,
            "same-holder stale takeover elects exactly one winner"
        );

        let after = works::get_work(&pool, "ctr_test", work_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.runtime_lock_holder.as_deref(), Some(holder.as_str()));
        assert_ne!(
            after.runtime_lock_acquired_at.as_deref(),
            stale_at,
            "the takeover refreshed the ownership epoch"
        );

        let late = acquire_runtime_lock(&pool, "ctr_test", work_id, &holder, 7200, true)
            .await
            .unwrap();
        assert!(matches!(late, AcquireResult::Locked { .. }));
    }

    #[tokio::test]
    async fn test_concurrent_mutation_second_fails() {
        let (_dir, pool) = fresh_pool().await;
        let record = sample_work("wrk_concurrent");
        works::create_work(&pool, &record).await.unwrap();

        let holder_a = cli_holder("process_a");
        let holder_b = schedule_holder("SCH20260611120000");

        let result_a =
            acquire_runtime_lock(&pool, "ctr_test", "wrk_concurrent", &holder_a, 7200, false)
                .await
                .unwrap();
        assert!(matches!(result_a, AcquireResult::Acquired { .. }));

        let result_b =
            acquire_runtime_lock(&pool, "ctr_test", "wrk_concurrent", &holder_b, 7200, false)
                .await
                .unwrap();
        match result_b {
            AcquireResult::Locked { holder, .. } => {
                assert_eq!(holder, holder_a);
            }
            AcquireResult::Acquired { .. } => panic!("second acquire should fail"),
        }
    }
}
