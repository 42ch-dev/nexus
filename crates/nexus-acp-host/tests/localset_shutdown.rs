//! P2-T3 `LocalSet` shutdown integration: tracked tasks, bounds, control-channel bypass.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nexus_acp_host::localset_bridge::{
    LocalSetBridge, MAX_ACTIVE_TASKS, MAX_PENDING_BYTES, MAX_PENDING_REQUESTS, SHUTDOWN_JOIN_BUDGET,
};

/// Bounded wait for a state the bridge reports, so a broken implementation
/// fails loudly instead of hanging or passing on a fixed sleep.
async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::task::yield_now().await;
    }
}

/// Spawn `count` work requests that never finish, so each holds its slot.
fn spawn_hung(bridge: &LocalSetBridge, count: usize) -> Vec<tokio::task::JoinHandle<()>> {
    (0..count)
        .map(|_| {
            let b = bridge.clone();
            tokio::spawn(async move {
                let _ = b
                    .execute(4, || Box::pin(async { std::future::pending::<()>().await }))
                    .await;
            })
        })
        .collect()
}

/// Fill the active cap, then the pending queue, proving both states.
async fn saturate_bridge(bridge: &LocalSetBridge) -> Vec<tokio::task::JoinHandle<()>> {
    let handles = spawn_hung(bridge, MAX_ACTIVE_TASKS + MAX_PENDING_REQUESTS);
    wait_until("the active task cap to saturate", || {
        bridge.stats().active_tasks == MAX_ACTIVE_TASKS
    })
    .await;
    wait_until("the pending request queue to fill", || {
        bridge.stats().pending_requests == MAX_PENDING_REQUESTS
    })
    .await;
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
    bridge.wait_task_slot_installed().await;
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

    // A control task is only polled when the LocalSet loop has no buffered work,
    // so awaiting one proves the full queue is deferred, not still in the channel;
    // control work is uncharged, so the queue stays full.
    bridge
        .execute_control(0, || Box::pin(async {}))
        .await
        .expect("control barrier");
    assert_eq!(
        bridge.stats().pending_requests,
        MAX_PENDING_REQUESTS,
        "the barrier must not drain the full queue"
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
    let hung = spawn_hung(&bridge, 1);
    bridge.wait_task_slot_installed().await;
    wait_until("the hung task to hold its active slot", || {
        bridge.stats().active_tasks == 1
    })
    .await;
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
    let mut handles = spawn_hung(&bridge, MAX_ACTIVE_TASKS);
    wait_until("the active task cap to saturate", || {
        bridge.stats().active_tasks == MAX_ACTIVE_TASKS
    })
    .await;

    handles.extend(spawn_hung(&bridge, 1));
    wait_until("the extra request to defer", || {
        bridge.stats().pending_requests == 1
    })
    .await;
    assert_eq!(
        bridge.stats().active_tasks,
        MAX_ACTIVE_TASKS,
        "extra work must defer instead of exceeding the active cap"
    );

    for handle in handles {
        handle.abort();
    }
    wait_until("aborted work to release its slots", || {
        let stats = bridge.stats();
        stats.active_tasks == 0 && stats.pending_requests == 0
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
    let hung = spawn_hung(&bridge, 1);
    bridge.wait_task_slot_installed().await;
    wait_until("the hung task to hold its active slot", || {
        bridge.stats().active_tasks == 1
    })
    .await;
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
    let mut handles = spawn_hung(&bridge, MAX_ACTIVE_TASKS);
    wait_until("the active task cap to saturate", || {
        bridge.stats().active_tasks == MAX_ACTIVE_TASKS
    })
    .await;

    handles.extend(spawn_hung(&bridge, 1));
    wait_until("the extra request to be admitted and deferred", || {
        bridge.stats().pending_requests == 1
    })
    .await;
    assert_eq!(
        bridge.stats().active_tasks,
        MAX_ACTIVE_TASKS,
        "deferred must not exceed cap"
    );
    for handle in handles {
        handle.abort();
    }
    let _ = bridge.shutdown().await;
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
    bridge.wait_task_slot_installed().await;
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
    bridge.wait_task_slot_installed().await;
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
