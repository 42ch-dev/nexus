//! Test-only seams for the workspace commit authority (v1.188 P3).
//!
//! Compiled ONLY for this package's own tests or with the `test-hooks`
//! feature; the production build contains none of this. Each seam injects a
//! failure/race into a specific commit boundary so the recovery proofs are
//! deterministic instead of timing-based.
//!
//! `cargo test -p nexus-core` enables them through this package's self
//! dev-dependency on the `execution` + `test-hooks` features; the daemon
//! enables the same edge for its own tests through its dev-dependencies.

use std::sync::{Arc, Mutex};

/// Crash-barrier labels understood by [`crash_point_is`].
static CRASH_POINT: Mutex<Option<&'static str>> = Mutex::new(None);

/// Set the next commit crash point (`None` disables simulation).
///
/// # Panics
///
/// Panics if the crash-point mutex was poisoned by a previous panic.
pub fn set_crash_point(point: Option<&'static str>) {
    *CRASH_POINT.lock().expect("crash point lock") = point;
}

/// Clear any armed crash point (the retained owner does this at spawn).
pub fn clear_crash_point() {
    set_crash_point(None);
}

pub(crate) fn crash_point_is(point: &str) -> bool {
    *CRASH_POINT.lock().expect("crash point lock") == Some(point)
}

/// Hook fired immediately after a delete captures the target name and before
/// the delete is finalized.
static AFTER_DELETE_CAPTURE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// Hook fired after manifest validation and immediately before commit planning.
///
/// Tests use it to change filesystem state at the planning boundary without
/// weakening the earlier manifest-validation boundary.
static BEFORE_COMMIT_PLAN: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// Install (or clear) the before-commit-plan hook.
///
/// # Panics
///
/// Panics if the hook mutex was poisoned by a previous panic.
pub fn set_before_commit_plan_hook(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    *BEFORE_COMMIT_PLAN
        .lock()
        .expect("before-commit-plan hook lock") = hook;
}

pub(crate) fn run_before_commit_plan_hook() {
    let hook = BEFORE_COMMIT_PLAN
        .lock()
        .expect("before-commit-plan hook lock")
        .clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// Hook fired after every stage/backup artifact is written and before apply.
static BEFORE_APPLY: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// Install (or clear) the before-apply hook.
///
/// # Panics
///
/// Panics if the hook mutex was poisoned by a previous panic.
pub fn set_before_apply_hook(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    *BEFORE_APPLY.lock().expect("before-apply hook lock") = hook;
}

pub(crate) fn run_before_apply_hook() {
    let hook = BEFORE_APPLY.lock().expect("before-apply hook lock").clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// Install (or clear) the after-delete-capture hook.
///
/// # Panics
///
/// Panics if the hook mutex was poisoned by a previous panic.
pub fn set_after_delete_capture_hook(hook: Option<Arc<dyn Fn() + Send + Sync>>) {
    *AFTER_DELETE_CAPTURE.lock().expect("hook lock") = hook;
}

pub(crate) fn run_after_delete_capture_hook() {
    let hook = AFTER_DELETE_CAPTURE.lock().expect("hook lock").clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// Rendezvous at the commit owner's admission boundary, scoped to ONE session.
///
/// Lets a test prove caller-cancellation safety deterministically: the owner
/// signals `admitted` once it holds the claim, the test cancels the awaiting
/// caller, then releases `proceed` and awaits `settled`. No sleeps, no races.
///
/// The gate names the session it governs, so a gate armed by one test never
/// parks another test's commit (unit tests run in parallel).
#[derive(Debug)]
pub struct OwnerGate {
    /// The session whose owner participates in this rendezvous.
    pub session_id: String,
    /// Signalled when the owner has been admitted (claim held).
    pub admitted: Arc<tokio::sync::Notify>,
    /// The owner waits for this before continuing past admission.
    pub proceed: Arc<tokio::sync::Notify>,
    /// Signalled after the owner task settles.
    pub settled: Arc<tokio::sync::Notify>,
}

impl OwnerGate {
    /// A gate governing `session_id`.
    #[must_use]
    pub fn for_session(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            admitted: Arc::new(tokio::sync::Notify::new()),
            proceed: Arc::new(tokio::sync::Notify::new()),
            settled: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

static OWNER_GATE: Mutex<Option<Arc<OwnerGate>>> = Mutex::new(None);

/// Install (or clear) the owner gate.
///
/// # Panics
///
/// Panics if the owner-gate mutex was poisoned by a previous panic.
pub fn set_owner_gate(gate: Option<Arc<OwnerGate>>) {
    *OWNER_GATE.lock().expect("owner gate lock") = gate;
}

fn current_owner_gate(session_id: &str) -> Option<Arc<OwnerGate>> {
    let gate = OWNER_GATE
        .lock()
        .expect("owner gate lock")
        .as_ref()
        .map(Arc::clone)?;
    if gate.session_id == session_id {
        Some(gate)
    } else {
        None
    }
}

pub(crate) async fn owner_gate_admitted(session_id: &str) {
    if let Some(gate) = current_owner_gate(session_id) {
        gate.admitted.notify_one();
        gate.proceed.notified().await;
    }
}

pub(crate) fn owner_gate_settled(session_id: &str) {
    if let Some(gate) = current_owner_gate(session_id) {
        gate.settled.notify_one();
    }
}

/// Rendezvous at a recovery pass's settlement boundary.
///
/// The commit seams above are keyed by session id; a recovery pass has no
/// single session — it settles every unsettled intent of its scope — so this
/// gate is process-wide and armed by the one test that drives a pass. It lets
/// that test prove caller-cancellation safety deterministically: the pass
/// signals `admitted` once it holds its admission and is about to settle an
/// unsettled intent (the crash-consistent on-disk state), the test cancels the
/// awaiting caller, then releases `proceed` and awaits `settled`. No sleeps, no
/// races.
#[derive(Debug, Default)]
pub struct RecoveryGate {
    /// Signalled once the pass is admitted and about to settle an intent.
    pub admitted: Arc<tokio::sync::Notify>,
    /// The pass waits for this before touching that intent.
    pub proceed: Arc<tokio::sync::Notify>,
    /// Signalled after the retained pass task settles.
    pub settled: Arc<tokio::sync::Notify>,
}

impl RecoveryGate {
    /// An armed gate for one recovery pass.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

static RECOVERY_GATE: Mutex<Option<Arc<RecoveryGate>>> = Mutex::new(None);

/// Install (or clear) the recovery gate.
///
/// # Panics
///
/// Panics if the recovery-gate mutex was poisoned by a previous panic.
pub fn set_recovery_gate(gate: Option<Arc<RecoveryGate>>) {
    *RECOVERY_GATE.lock().expect("recovery gate lock") = gate;
}

fn current_recovery_gate() -> Option<Arc<RecoveryGate>> {
    RECOVERY_GATE
        .lock()
        .expect("recovery gate lock")
        .as_ref()
        .map(Arc::clone)
}

pub(crate) async fn recovery_gate_admitted() {
    if let Some(gate) = current_recovery_gate() {
        gate.admitted.notify_one();
        gate.proceed.notified().await;
    }
}

pub(crate) fn recovery_gate_settled() {
    if let Some(gate) = current_recovery_gate() {
        gate.settled.notify_one();
    }
}

/// Rendezvous at a compute run's receipt-begin boundary (v1.207 P3).
///
/// Keyed by operation id, so an armed gate parks only the callers the arming
/// test targets; every other test's run (its own id) is untouched even though
/// the seam is process-wide. It lets a test drive the post-insert
/// first-writer-wins conflict deterministically: both callers have already
/// inserted their run row and passed the receipt pre-check, they rendezvous,
/// then race `begin_operation` — so the loser's `OperationIdConflict` always
/// arrives AFTER its own insert (the cleanup path under test), never through
/// the earlier pre-check. The arming test is the barrier's last participant, so
/// nothing proceeds until every caller has arrived.
#[derive(Debug)]
pub struct ComputeBeginGate {
    /// The operation id whose callers participate in this rendezvous.
    pub operation_id: String,
    /// Arrival barrier: the compute callers plus the arming test.
    pub barrier: Arc<tokio::sync::Barrier>,
}

impl ComputeBeginGate {
    /// An armed gate for one operation id and `participants` total waiters
    /// (the callers plus the test).
    #[must_use]
    pub fn new(operation_id: impl Into<String>, participants: usize) -> Self {
        Self {
            operation_id: operation_id.into(),
            barrier: Arc::new(tokio::sync::Barrier::new(participants)),
        }
    }
}

static COMPUTE_BEGIN_GATE: Mutex<Option<Arc<ComputeBeginGate>>> = Mutex::new(None);

/// Install (or clear) the compute begin gate.
///
/// # Panics
///
/// Panics if the compute-gate mutex was poisoned by a previous panic.
pub fn set_compute_begin_gate(gate: Option<Arc<ComputeBeginGate>>) {
    *COMPUTE_BEGIN_GATE.lock().expect("compute gate lock") = gate;
}

fn current_compute_begin_gate(operation_id: &str) -> Option<Arc<ComputeBeginGate>> {
    COMPUTE_BEGIN_GATE
        .lock()
        .expect("compute gate lock")
        .as_ref()
        .filter(|gate| gate.operation_id == operation_id)
        .map(Arc::clone)
}

pub async fn compute_begin_gate_wait(operation_id: &str) {
    if let Some(gate) = current_compute_begin_gate(operation_id) {
        gate.barrier.wait().await;
    }
}

/// Rendezvous at a compute run's in-flight registration boundary (v1.207 P3
/// wave 4).
///
/// The acquired owner signals `registered` once it holds the effect AND is
/// registered in the process in-flight registry (§B.3 live-owner signal), then
/// waits for `proceed`. Keyed by operation id, so an armed gate parks only the
/// callers the arming test targets. It lets a test prove the live-owner branch
/// of the replay answer deterministically — a retry issued while the owner is
/// parked must be the typed Busy refusal (`operation_in_progress`), and the
/// same retry after the owner is dropped must be `uncertain` — with no sleeps
/// and no races.
#[derive(Debug)]
pub struct ComputeInFlightGate {
    /// The operation id whose owner participates in this rendezvous.
    pub operation_id: String,
    /// Signalled once the owner has registered and is about to run the effect.
    pub registered: Arc<tokio::sync::Notify>,
    /// The owner waits for this before continuing past registration.
    pub proceed: Arc<tokio::sync::Notify>,
}

impl ComputeInFlightGate {
    /// An armed gate for one operation id.
    #[must_use]
    pub fn new(operation_id: impl Into<String>) -> Self {
        Self {
            operation_id: operation_id.into(),
            registered: Arc::new(tokio::sync::Notify::new()),
            proceed: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

static COMPUTE_IN_FLIGHT_GATE: Mutex<Option<Arc<ComputeInFlightGate>>> = Mutex::new(None);

/// Install (or clear) the compute in-flight gate.
///
/// # Panics
///
/// Panics if the compute in-flight-gate mutex was poisoned by a previous panic.
pub fn set_compute_in_flight_gate(gate: Option<Arc<ComputeInFlightGate>>) {
    *COMPUTE_IN_FLIGHT_GATE
        .lock()
        .expect("compute in-flight gate lock") = gate;
}

fn current_compute_in_flight_gate(operation_id: &str) -> Option<Arc<ComputeInFlightGate>> {
    COMPUTE_IN_FLIGHT_GATE
        .lock()
        .expect("compute in-flight gate lock")
        .as_ref()
        .filter(|gate| gate.operation_id == operation_id)
        .map(Arc::clone)
}

pub async fn compute_in_flight_gate_wait(operation_id: &str) {
    if let Some(gate) = current_compute_in_flight_gate(operation_id) {
        gate.registered.notify_one();
        gate.proceed.notified().await;
    }
}

/// Rendezvous at the peer-control lane-resolution boundary (v1.244 fix round).
///
/// Lets a test prove a lane replacement cannot straddle an in-flight
/// `peer_control`: the call signals `admitted` before it resolves the
/// installed lane, waits for `proceed`, and the test restarts the lane while
/// it is parked. The returned snapshot and the installed lane are then read
/// back and compared. No sleeps, no races.
#[derive(Debug, Default)]
pub struct PeerControlGate {
    /// Signalled when a `peer_control` call is parked at the seam.
    pub admitted: Arc<tokio::sync::Notify>,
    /// The call waits for this before resolving the installed lane.
    pub proceed: Arc<tokio::sync::Notify>,
}

impl PeerControlGate {
    /// An armed gate for one parked `peer_control` call.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

static PEER_CONTROL_GATE: Mutex<Option<Arc<PeerControlGate>>> = Mutex::new(None);

/// Install (or clear) the peer-control gate.
///
/// # Panics
///
/// Panics if the peer-control-gate mutex was poisoned by a previous panic.
pub fn set_peer_control_gate(gate: Option<Arc<PeerControlGate>>) {
    *PEER_CONTROL_GATE.lock().expect("peer-control gate lock") = gate;
}

fn current_peer_control_gate() -> Option<Arc<PeerControlGate>> {
    PEER_CONTROL_GATE
        .lock()
        .expect("peer-control gate lock")
        .as_ref()
        .map(Arc::clone)
}

pub async fn peer_control_gate_wait() {
    if let Some(gate) = current_peer_control_gate() {
        gate.admitted.notify_one();
        gate.proceed.notified().await;
    }
}
