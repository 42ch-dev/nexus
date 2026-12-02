//! P2-T3 `LocalSet` shutdown integration: tracked tasks, bounds, control-channel bypass.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nexus_acp_host::localset_bridge::{
    LocalSetBridge, MAX_ACTIVE_TASKS, MAX_PENDING_BYTES, MAX_PENDING_REQUESTS, SHUTDOWN_JOIN_BUDGET,
};

/// Bound on every readiness wait: a missing state change fails the test instead
/// of hanging it.
const READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded wait for a state the bridge reports, so a broken implementation
/// fails loudly instead of hanging or passing on a fixed sleep.
async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    while !ready() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::task::yield_now().await;
    }
}

/// Wait for a `TaskSlot` install, bounded so a missing install fails the test.
async fn wait_slot_installed(bridge: &LocalSetBridge) {
    tokio::time::timeout(READY_TIMEOUT, bridge.wait_task_slot_installed())
        .await
        .expect("timed out waiting for a TaskSlot install");
}

/// Spawn `count` work requests that never finish. `started` is incremented from
/// inside the hung future, so it proves the `LocalSet` task actually began.
fn spawn_hung(
    bridge: &LocalSetBridge,
    count: usize,
    started: &Arc<AtomicUsize>,
) -> Vec<tokio::task::JoinHandle<()>> {
    (0..count)
        .map(|_| {
            let b = bridge.clone();
            let started = started.clone();
            tokio::spawn(async move {
                let _ = b
                    .execute(4, move || {
                        let started = started;
                        Box::pin(async move {
                            started.fetch_add(1, Ordering::SeqCst);
                            std::future::pending::<()>().await;
                        })
                    })
                    .await;
            })
        })
        .collect()
}

/// Fill the active cap and prove every active future actually started.
async fn saturate_active(bridge: &LocalSetBridge) -> Vec<tokio::task::JoinHandle<()>> {
    let started = Arc::new(AtomicUsize::new(0));
    let handles = spawn_hung(bridge, MAX_ACTIVE_TASKS, &started);
    wait_until("the active task cap to saturate and start", || {
        bridge.stats().active_tasks == MAX_ACTIVE_TASKS
            && started.load(Ordering::SeqCst) == MAX_ACTIVE_TASKS
    })
    .await;
    handles
}

/// Fill the active cap, then the pending queue, proving the requests reached
/// `deferred` (not merely reserved admission) before returning.
async fn saturate_bridge(bridge: &LocalSetBridge) -> Vec<tokio::task::JoinHandle<()>> {
    let mut handles = saturate_active(bridge).await;
    let pending_started = Arc::new(AtomicUsize::new(0));
    handles.extend(spawn_hung(bridge, MAX_PENDING_REQUESTS, &pending_started));
    wait_until("the pending request queue to reach deferred", || {
        bridge.stats().deferred_requests == MAX_PENDING_REQUESTS
    })
    .await;
    let stats = bridge.stats();
    assert_eq!(
        stats.pending_requests, MAX_PENDING_REQUESTS,
        "a full deferred queue must hold a full admission queue"
    );
    assert_eq!(stats.active_tasks, MAX_ACTIVE_TASKS);
    assert_eq!(
        pending_started.load(Ordering::SeqCst),
        0,
        "a deferred request must never start"
    );
    handles
}

/// Fill the active cap and prove one extra request lands in `deferred`.
async fn saturate_active_and_defer_one(
    bridge: &LocalSetBridge,
) -> Vec<tokio::task::JoinHandle<()>> {
    let mut handles = saturate_active(bridge).await;
    let extra_started = Arc::new(AtomicUsize::new(0));
    handles.extend(spawn_hung(bridge, 1, &extra_started));
    wait_until("the extra request to reach deferred", || {
        bridge.stats().deferred_requests == 1
    })
    .await;
    assert_eq!(
        bridge.stats().pending_requests,
        1,
        "a deferred request still holds its admission reservation"
    );
    assert_eq!(
        bridge.stats().active_tasks,
        MAX_ACTIVE_TASKS,
        "deferred work must not exceed the active cap"
    );
    assert_eq!(
        extra_started.load(Ordering::SeqCst),
        0,
        "a deferred request must never start"
    );
    handles
}

#[tokio::test]
async fn execute_shutdown_cycles_settle_repeatedly() {
    for cycle in 0..100 {
        let bridge = LocalSetBridge::new();
        let payload = format!("cycle-{cycle}");
        let byte_charge = payload.len();
        let n: i32 = bridge
            .execute(byte_charge, move || Box::pin(async move { cycle }))
            .await
            .expect("execute in cycle");
        assert_eq!(n, cycle);
        let evidence = bridge.shutdown().await;
        assert!(
            evidence.is_settled(),
            "cycle {cycle}: thread must settle cleanly, evidence={evidence:?}"
        );
        assert_eq!(evidence.active_tasks, 0, "cycle {cycle}");
        assert_eq!(evidence.pending_requests, 0, "cycle {cycle}");
    }
}

#[tokio::test]
async fn cancelled_waiter_aborts_its_tracked_task() {
    let bridge = LocalSetBridge::new();
    let started = Arc::new(AtomicUsize::new(0));
    let stopped = Arc::new(AtomicUsize::new(0));
    let started_clone = started.clone();
    let stopped_clone = stopped.clone();
    let b = bridge.clone();
    let pending = tokio::spawn(async move {
        let result = b
            .execute(8, move || {
                let started = started_clone;
                let stopped = stopped_clone;
                Box::pin(async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    stopped.fetch_add(1, Ordering::SeqCst);
                    1
                })
            })
            .await;
        assert!(result.is_err(), "cancelled waiter must not succeed");
    });
    wait_slot_installed(&bridge).await;
    wait_until("the tracked task to start", || {
        started.load(Ordering::SeqCst) == 1
    })
    .await;
    pending.abort();
    let _ = pending.await;
    wait_until("the aborted task to release its active slot", || {
        bridge.stats().active_tasks == 0
    })
    .await;
    assert_eq!(
        stopped.load(Ordering::SeqCst),
        0,
        "cancelled task must not continue"
    );
    let evidence = bridge.shutdown().await;
    assert!(evidence.is_settled(), "{evidence:?}");
}

#[tokio::test]
async fn shutdown_bypasses_a_full_work_queue() {
    let bridge = LocalSetBridge::new();
    let handles = saturate_bridge(&bridge).await;
    assert_eq!(
        bridge.stats().pending_requests,
        MAX_PENDING_REQUESTS,
        "the queue must be full before shutdown is asked to bypass it"
    );
    assert_eq!(
        bridge.stats().deferred_requests,
        MAX_PENDING_REQUESTS,
        "every queued request must be provably deferred before shutdown"
    );

    let shutdown_started = std::time::Instant::now();
    let evidence = bridge.shutdown().await;
    let elapsed = shutdown_started.elapsed();
    assert!(
        elapsed <= SHUTDOWN_JOIN_BUDGET + Duration::from_millis(500),
        "shutdown bypassed full queue in {elapsed:?}, evidence={evidence:?}"
    );
    assert_eq!(
        evidence.queued_at_shutdown, MAX_PENDING_REQUESTS,
        "shutdown must drain the queued requests it bypassed: {evidence:?}"
    );
    assert_eq!(evidence.active_at_shutdown, MAX_ACTIVE_TASKS);
    assert_eq!(
        evidence.pending_requests, 0,
        "queue must be drained: {evidence:?}"
    );
    assert_eq!(evidence.active_tasks, 0);
    assert_eq!(
        bridge.stats().deferred_requests,
        0,
        "shutdown must drain the deferred queue"
    );
    assert!(evidence.is_settled(), "{evidence:?}");
    for handle in handles {
        handle.abort();
    }
}

#[tokio::test]
async fn concurrent_shutdowns_share_one_settlement() {
    let bridge = LocalSetBridge::new();
    let _ = bridge
        .execute(1, || {
            Box::pin(async { tokio::time::sleep(Duration::from_millis(20)).await })
        })
        .await;
    let b1 = bridge.clone();
    let b2 = bridge.clone();
    let (e1, e2) = tokio::join!(b1.shutdown(), b2.shutdown());
    assert!(e1.is_settled(), "{e1:?}");
    assert!(e2.is_settled(), "{e2:?}");
    assert_eq!(
        e1, e2,
        "concurrent shutdowns must share one published settlement"
    );
}

#[tokio::test]
async fn shutdown_aborts_hung_task_and_settles() {
    let bridge = LocalSetBridge::new();
    let started = Arc::new(AtomicUsize::new(0));
    let hung = spawn_hung(&bridge, 1, &started);
    wait_until("the hung task future to start", || {
        started.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(
        bridge.stats().active_tasks,
        1,
        "the started future must hold its active slot"
    );
    let evidence = bridge.shutdown().await;
    for handle in hung {
        handle.abort();
    }
    assert_eq!(
        evidence.active_at_shutdown, 1,
        "shutdown must see the live task: {evidence:?}"
    );
    assert_eq!(evidence.active_tasks, 0);
    assert!(evidence.is_settled(), "{evidence:?}");
}

#[tokio::test]
async fn active_cap_saturation_defers_extra_work() {
    let bridge = LocalSetBridge::new();
    let handles = saturate_active_and_defer_one(&bridge).await;
    for handle in handles {
        handle.abort();
    }
    wait_until("aborted work to release its slots", || {
        let stats = bridge.stats();
        stats.active_tasks == 0 && stats.pending_requests == 0 && stats.deferred_requests == 0
    })
    .await;
    let evidence = bridge.shutdown().await;
    assert!(evidence.is_settled(), "{evidence:?}");
}

#[tokio::test]
async fn oversize_payload_is_rejected_at_admission() {
    let bridge = LocalSetBridge::new();
    let oversize = MAX_PENDING_BYTES + 1;
    let err = bridge.execute(oversize, || Box::pin(async { 1 })).await;
    assert!(
        err.is_err(),
        "oversize payload must be rejected at admission"
    );
    let _ = bridge.shutdown().await;
}

#[tokio::test]
async fn multibyte_oversize_payload_fails_admission() {
    let bridge = LocalSetBridge::new();
    let multibyte = "🎉".repeat((MAX_PENDING_BYTES / 4) + 1);
    let err = bridge
        .execute(multibyte.len(), move || {
            Box::pin(async move { multibyte.len() })
        })
        .await;
    assert!(err.is_err(), "utf-8 multibyte oversize must fail admission");
    let _ = bridge.shutdown().await;
}

#[tokio::test]
async fn shutdown_records_aborted_task_ids() {
    let bridge = LocalSetBridge::new();
    let started = Arc::new(AtomicUsize::new(0));
    let hung = spawn_hung(&bridge, 1, &started);
    wait_until("the hung task future to start", || {
        started.load(Ordering::SeqCst) == 1
    })
    .await;
    assert_eq!(
        bridge.stats().active_tasks,
        1,
        "the started future must hold its active slot"
    );
    let evidence = bridge.shutdown().await;
    for handle in hung {
        handle.abort();
    }
    assert_eq!(
        evidence.active_at_shutdown, 1,
        "the live task must be in the shutdown snapshot: {evidence:?}"
    );
    assert!(
        !evidence.aborted_task_ids.is_empty(),
        "shutdown must record aborted live task ids: {evidence:?}"
    );
    assert_eq!(evidence.active_tasks, 0);
}

#[tokio::test]
async fn deferred_work_never_exceeds_active_cap() {
    let bridge = LocalSetBridge::new();
    let handles = saturate_active_and_defer_one(&bridge).await;
    for handle in handles {
        handle.abort();
    }
    wait_until("aborted work to release its slots", || {
        let stats = bridge.stats();
        stats.active_tasks == 0 && stats.pending_requests == 0 && stats.deferred_requests == 0
    })
    .await;
    let evidence = bridge.shutdown().await;
    assert!(evidence.is_settled(), "{evidence:?}");
}

#[tokio::test]
async fn pre_poll_cancel_releases_active_slot_once() {
    let bridge = LocalSetBridge::new();
    let b = bridge.clone();
    let exec = tokio::spawn(async move {
        let _ = b
            .execute(8, || Box::pin(async { std::future::pending::<()>().await }))
            .await;
    });
    wait_slot_installed(&bridge).await;
    assert_eq!(
        bridge.stats().active_tasks,
        1,
        "TaskSlot must reserve active slot"
    );
    bridge.cancel_task(1).await.expect("cancel task 1");
    let _ = exec.await;
    assert_eq!(
        bridge.stats().active_tasks,
        0,
        "pre-poll cancel must release active reservation exactly once"
    );
    let evidence = bridge.shutdown().await;
    assert_eq!(evidence.active_tasks, 0, "shutdown evidence: {evidence:?}");
    let mut handles = Vec::new();
    for _ in 0..MAX_ACTIVE_TASKS {
        let br = bridge.clone();
        handles.push(tokio::spawn(async move {
            let _ = br.execute(1, || Box::pin(async { 1 })).await;
        }));
    }
    for h in handles {
        let _ = h.await;
    }
    assert_eq!(bridge.stats().active_tasks, 0);
}

#[tokio::test]
async fn control_work_bypasses_saturated_queue() {
    let bridge = LocalSetBridge::new();
    let blockers = saturate_bridge(&bridge).await;
    assert_eq!(bridge.stats().active_tasks, MAX_ACTIVE_TASKS);
    assert_eq!(bridge.stats().pending_requests, MAX_PENDING_REQUESTS);
    assert_eq!(bridge.stats().deferred_requests, MAX_PENDING_REQUESTS);

    let control_ran = Arc::new(AtomicUsize::new(0));
    let control_flag = control_ran.clone();
    bridge
        .execute_control(4, move || {
            let flag = control_flag;
            Box::pin(async move {
                flag.fetch_add(1, Ordering::SeqCst);
            })
        })
        .await
        .expect("control work must not be blocked by a full work queue");
    assert_eq!(control_ran.load(Ordering::SeqCst), 1);

    bridge.begin_drain();
    let refused = bridge.execute(4, || Box::pin(async { 1 })).await;
    assert!(refused.is_err(), "a draining bridge must refuse new work");

    let evidence = bridge.shutdown().await;
    assert_eq!(
        evidence.queued_at_shutdown, MAX_PENDING_REQUESTS,
        "close snapshot must report the queued requests it drained: {evidence:?}"
    );
    assert!(
        evidence.queued_bytes_at_shutdown > 0,
        "close snapshot must report charged bytes: {evidence:?}"
    );
    assert_eq!(evidence.active_at_shutdown, MAX_ACTIVE_TASKS);
    assert_eq!(evidence.pending_requests, 0, "queue must be drained");
    assert_eq!(evidence.active_tasks, 0);
    assert_eq!(evidence.control_tasks, 0);
    assert_eq!(
        bridge.stats().deferred_requests,
        0,
        "shutdown must drain the deferred queue"
    );
    assert!(
        !evidence.aborted_task_ids.is_empty(),
        "aborted work and ownership tasks must be reported: {evidence:?}"
    );
    assert!(evidence.is_settled(), "{evidence:?}");
    for h in blockers {
        h.abort();
    }
}

#[tokio::test]
async fn pending_queue_fills_independently_of_active_cap() {
    let bridge = LocalSetBridge::new();
    let blockers = saturate_bridge(&bridge).await;
    assert_eq!(
        bridge.stats().active_tasks,
        MAX_ACTIVE_TASKS,
        "must saturate active cap before pending admission proof"
    );
    assert_eq!(
        bridge.stats().pending_requests,
        MAX_PENDING_REQUESTS,
        "pending queue must fill independently of active cap"
    );
    assert_eq!(
        bridge.stats().deferred_requests,
        MAX_PENDING_REQUESTS,
        "every queued request must be deferred behind the active cap"
    );
    for h in blockers {
        h.abort();
    }
    let _ = bridge.shutdown().await;
}

#[tokio::test]
async fn bounded_join_retains_handle_for_a_later_join() {
    let bridge = LocalSetBridge::new();
    let entered = Arc::new(AtomicBool::new(false));
    let entered_flag = entered.clone();
    let bridge_ref = bridge.clone();
    let blocker = tokio::spawn(async move {
        let _ = bridge_ref
            .execute(4, move || {
                Box::pin(async move {
                    entered_flag.store(true, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(700));
                    1
                })
            })
            .await;
    });
    wait_slot_installed(&bridge).await;
    wait_until("the blocking task to occupy the LocalSet thread", || {
        entered.load(Ordering::SeqCst)
    })
    .await;
    let evidence = tokio::task::spawn_blocking({
        let bridge = bridge.clone();
        move || bridge.shutdown_sync_with_deadline(std::time::Instant::now())
    })
    .await
    .expect("sync shutdown");
    assert!(
        evidence.thread_alive,
        "expired join budget must report thread_alive: {evidence:?}"
    );
    assert!(
        !evidence.aborted_task_ids.is_empty() || evidence.active_at_shutdown >= 1,
        "shutdown evidence must name the live task that outlived the budget: {evidence:?}"
    );
    assert!(
        bridge.has_retained_runtime_thread(),
        "the runtime thread handle must be retained, never detached"
    );
    assert!(
        !evidence.is_settled(),
        "a timed-out join is not settlement: {evidence:?}"
    );
    assert!(
        evidence
            .unsettled_pending()
            .iter()
            .any(|entry| entry == "localset-thread-alive"),
        "{:?}",
        evidence.unsettled_pending()
    );
    let handle = bridge
        .take_retained_runtime_thread()
        .expect("retained handle");
    assert!(
        !handle.is_finished(),
        "retained handle must reference the still-running LocalSet thread"
    );
    blocker.abort();
    let _ = blocker.await;
    let joined = tokio::task::spawn_blocking(move || handle.join().is_ok())
        .await
        .expect("join helper");
    assert!(joined, "retained LocalSet thread handle must join cleanly");
}
