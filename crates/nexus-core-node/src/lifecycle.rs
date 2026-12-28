use std::path::{Path, PathBuf};

use std::time::{Duration, Instant};

const CLOSE_BUDGET: Duration = Duration::from_secs(5);
const CLOSE_CANCEL_PHASE: Duration = Duration::from_secs(2);

use std::sync::Arc;

use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
use nexus_contracts::{CoreCloseReport, CoreCloseReportState, NativeOpenOptions};
use nexus_core::host::discovery::{
    agent_host_config_path, discover_provider_catalog, load_config_from_path,
    validate_workspace_path,
};
use nexus_core::host::types::{
    AgentHostConfig, HostError, HostStartConfig, ProviderCatalogEntry, SessionOwner,
};
use nexus_core::host::{start_host_runtime, HostProviderPort, HostRuntime, HostRuntimeSlot};
use nexus_core::{CoreAccess, CoreError, CoreOpenOptions, CoreService, HostHandle};
use nexus_home_layout::active_context::{
    try_resolve_state_db_path, try_resolve_state_db_path_read_only, CliConfigSnapshot,
};
use nexus_home_layout::nexus_root_from_home;
use nexus_provider_ports::ProviderPort;

use super::admitting_provider_port::AdmittingProviderPort;
use super::core_error;

use super::env_state::{EnvLifecyclePhase, EnvState};

fn open_err(err: CoreError) -> String {
    core_error::open_reason_from_domain(err)
}

fn validate_initialized_prerequisites(
    user_home: &Path,
    access: CoreAccess,
) -> Result<(), CoreError> {
    let nexus_home = nexus_root_from_home(user_home);
    let read_only = access == CoreAccess::ReadOnly;
    let snapshot = if read_only {
        CliConfigSnapshot::load_read_only(&nexus_home)
    } else {
        CliConfigSnapshot::load(&nexus_home)
    };
    let cfg = snapshot.map_err(|e| CoreError::Internal {
        category: format!("config_load: {e}"),
    })?;
    let creator_id = cfg
        .active_creator_id
        .clone()
        .ok_or(CoreError::AuthRequired)?;
    let workspace_slug = cfg.workspace_slug_for_creator(&creator_id);
    if workspace_slug.trim().is_empty() {
        return Err(CoreError::AuthRequired);
    }
    let db_path = if read_only {
        try_resolve_state_db_path_read_only(user_home, &nexus_home)
    } else {
        try_resolve_state_db_path(user_home, &nexus_home)
    }
    .ok_or(CoreError::Uninitialized)?;
    if !db_path.exists() && access == CoreAccess::ReadOnly {
        return Err(CoreError::Uninitialized);
    }
    Ok(())
}

fn is_genuinely_uninitialized(user_home: &Path, access: CoreAccess) -> bool {
    match validate_initialized_prerequisites(user_home, access) {
        Ok(()) => false,
        Err(CoreError::Uninitialized) | Err(CoreError::AuthRequired) => true,
        Err(_) => false,
    }
}

pub(crate) struct ValidatedHostAdmission {
    pub(crate) config_path: PathBuf,
    pub(crate) host_config: AgentHostConfig,
    pub(crate) admitted_catalog: Vec<ProviderCatalogEntry>,
}

fn host_err(err: HostError) -> nexus_contracts::CoreError {
    core_error::wire_core_error_from_host(err)
}

pub(crate) async fn validate_host_admission(
    user_home: &Path,
) -> Result<ValidatedHostAdmission, nexus_contracts::CoreError> {
    validate_workspace_path(user_home).map_err(host_err)?;
    let config_path = agent_host_config_path(user_home);
    let host_config = load_config_from_path(&config_path).map_err(host_err)?;
    let admitted_catalog = discover_provider_catalog(&host_config)
        .await
        .map_err(host_err)?;
    Ok(ValidatedHostAdmission {
        config_path,
        host_config,
        admitted_catalog,
    })
}

/// The Host lifetime a close or a rollback claims.
///
/// An adopted open attaches the core Host authority (technical contract §3), so
/// the normal case is the attached authority: its `close_before` is the ONE
/// manager + `LocalSet` settlement and its `quiesce_actor_sessions` owns the
/// Actor drains. The unattached case exists only for a failed open whose manager
/// was never adopted — there is no authority to quiesce, so that rollback
/// settles the manager it started.
enum HostOwner {
    Attached(Arc<HostHandle>),
    Unattached(Arc<dyn HostRuntime>),
}

/// Snapshot active session/operation ids for native close reports.
async fn pending_lifecycle_snapshot(runtime: &dyn HostRuntime) -> Vec<String> {
    let Ok(sessions) = runtime.list_sessions().await else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for session in sessions {
        pending.push(format!("session:{}", session.id));
        if let Some(op_id) = &session.active_op_id {
            pending.push(format!("op:{op_id}"));
        }
        if session.state.is_busy() {
            pending.push(format!("session-busy:{}", session.id));
        }
    }
    pending
}

async fn abort_opening(
    state: Arc<EnvState>,
    core: Option<Arc<CoreService>>,
    host: Option<HostOwner>,
    js_port: Option<Arc<dyn ProviderPort>>,
) {
    if core.is_some() || host.is_some() || js_port.is_some() {
        let (released, _) = cleanup_owners(
            state.clone(),
            core,
            host,
            js_port,
            Instant::now() + close_budget(),
            true,
        )
        .await;
        if released {
            state.publish_closed().await;
        } else {
            state.mark_interrupted();
        }
    } else {
        state.publish_closed().await;
    }
}

/// How a failed full-core publication rolls back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenMode {
    /// Normal startup: nothing is being served yet, so a failed open ends the
    /// environment `Closed` (a retry may reopen).
    Startup,
    /// In-process promotion from the service-only shell: the shell is already
    /// serving home control, so a failure releases the candidate owners and
    /// leaves the shell open for a retry instead of closing the environment.
    Promotion,
}

/// Roll back a failed full-core publication according to its mode.
async fn abort_failed_open(
    state: Arc<EnvState>,
    mode: OpenMode,
    core: Option<Arc<CoreService>>,
    host: Option<HostOwner>,
    js_port: Option<Arc<dyn ProviderPort>>,
) {
    if mode == OpenMode::Startup {
        abort_opening(state, core, host, js_port).await;
        return;
    }
    if core.is_none() && host.is_none() {
        return;
    }
    let (released, _) = cleanup_owners(
        state.clone(),
        core,
        host,
        js_port,
        Instant::now() + close_budget(),
        false,
    )
    .await;
    if !released {
        state.mark_interrupted();
    }
}

/// Test-only forcing of an unconfirmed cleanup.
mod forcing {
    use std::sync::atomic::{AtomicBool, Ordering};

    static FORCE_UNCONFIRMED: AtomicBool = AtomicBool::new(false);

    pub fn set(enable: bool) {
        FORCE_UNCONFIRMED.store(enable, Ordering::SeqCst);
    }

    pub fn get() -> bool {
        FORCE_UNCONFIRMED.load(Ordering::SeqCst)
    }

    /// Injected cleanup latency, test builds only. It is injected AFTER the
    /// retained core is claimed, so a close cancelled on its budget is observed
    /// with the core in hand — the shape a held `CoreService::close` has.
    #[cfg(test)]
    pub mod delay {
        use std::sync::atomic::{AtomicU64, Ordering};

        static CLEANUP_DELAY_MS: AtomicU64 = AtomicU64::new(0);

        pub fn set(ms: u64) {
            CLEANUP_DELAY_MS.store(ms, Ordering::SeqCst);
        }

        pub fn get() -> u64 {
            CLEANUP_DELAY_MS.load(Ordering::SeqCst)
        }
    }

    /// Test-only close-budget override, so timeout/retry checks stay short and
    /// deterministic (0 = the frozen production budget).
    #[cfg(test)]
    pub mod budget {
        use std::sync::atomic::{AtomicU64, Ordering};

        static CLOSE_BUDGET_MS: AtomicU64 = AtomicU64::new(0);

        pub fn set(ms: u64) {
            CLOSE_BUDGET_MS.store(ms, Ordering::SeqCst);
        }

        pub fn get() -> u64 {
            CLOSE_BUDGET_MS.load(Ordering::SeqCst)
        }
    }

    /// Test-only forcing of an unconfirmed ACTOR quiesce.
    ///
    /// The native fixture has no Actor lane — an unconfirmed verdict needs a
    /// supported cancel that failed, or an expired join, on a real Actor
    /// operation — so it is injected here to drive the ordered close's
    /// composition: the withheld core close, the authority retained as one unit
    /// with it, and the retry that must re-enter the quiesce instead of closing
    /// core. The path around the verdict stays production code.
    #[cfg(test)]
    pub mod quiesce {
        use std::sync::atomic::{AtomicBool, Ordering};

        static FORCE_QUIESCE_UNCONFIRMED: AtomicBool = AtomicBool::new(false);

        pub fn set(enable: bool) {
            FORCE_QUIESCE_UNCONFIRMED.store(enable, Ordering::SeqCst);
        }

        pub fn get() -> bool {
            FORCE_QUIESCE_UNCONFIRMED.load(Ordering::SeqCst)
        }
    }

    /// Test-only forcing of a failed Host attach, so the open rollback owner is
    /// exercised without forging an unadoptable core service.
    #[cfg(test)]
    pub mod attach {
        use std::sync::atomic::{AtomicBool, Ordering};

        static FORCE_ATTACH_FAILURE: AtomicBool = AtomicBool::new(false);

        pub fn set(enable: bool) {
            FORCE_ATTACH_FAILURE.store(enable, Ordering::SeqCst);
        }

        pub fn get() -> bool {
            FORCE_ATTACH_FAILURE.load(Ordering::SeqCst)
        }
    }

    /// Test-only forcing of a forced settlement failure.
    ///
    /// The promotion path must keep the environment service-only until every
    /// owner slot holds the published core; this seam makes the settlement
    /// refuse so the regression can prove a retry re-runs the promotion
    /// instead of no-oping to `Ok`.
    #[cfg(test)]
    pub mod settle {
        use std::sync::atomic::{AtomicBool, Ordering};

        static FORCE_SETTLE_FAILURE: AtomicBool = AtomicBool::new(false);

        pub fn set(enable: bool) {
            FORCE_SETTLE_FAILURE.store(enable, Ordering::SeqCst);
        }

        pub fn get() -> bool {
            FORCE_SETTLE_FAILURE.load(Ordering::SeqCst)
        }
    }

    /// The forcing seams above are process-global, so the tests that arm them
    /// must not interleave: this lock is their single serialization point.
    #[cfg(test)]
    pub mod seam_lock {
        use tokio::sync::{Mutex, MutexGuard};

        static LOCK: Mutex<()> = Mutex::const_new(());

        pub async fn acquire() -> MutexGuard<'static, ()> {
            LOCK.lock().await
        }
    }
}

/// Enable/disable forced unconfirmed cleanup.
pub fn set_force_unconfirmed(enable: bool) {
    forcing::set(enable);
}

/// Test-only: inject async delay after `cleanup_owners` claims the core.
#[cfg(test)]
pub fn set_force_cleanup_delay_ms(ms: u64) {
    forcing::delay::set(ms);
}

/// Test-only: override the close budget (0 = the frozen production budget).
#[cfg(test)]
pub fn set_force_close_budget_ms(ms: u64) {
    forcing::budget::set(ms);
}

/// Test-only: force the next Host attach to fail.
#[cfg(test)]
pub fn set_force_attach_failure(enable: bool) {
    forcing::attach::set(enable);
}

/// Test-only: force an unconfirmed Actor quiesce verdict (see
/// [`forcing::quiesce`]).
#[cfg(test)]
pub fn set_force_actor_quiesce_unconfirmed(enable: bool) {
    forcing::quiesce::set(enable);
}

/// The close budget: the frozen production value unless a test build overrides
/// it, so timeout checks do not have to wait out real seconds.
fn close_budget() -> Duration {
    #[cfg(test)]
    {
        let ms = forcing::budget::get();
        if ms > 0 {
            return Duration::from_millis(ms);
        }
    }
    CLOSE_BUDGET
}

fn forced_unconfirmed() -> bool {
    forcing::get()
}

struct RestoreCore {
    value: Option<Arc<CoreService>>,
    state: Arc<EnvState>,
    disarmed: bool,
}

impl RestoreCore {
    fn disarm(&mut self) {
        self.disarmed = true;
        self.value = None;
    }
}

impl Drop for RestoreCore {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if let Some(v) = self.value.take() {
            let mut guard = self.state.core.lock().expect("core mutex poisoned");
            if guard.is_none() {
                *guard = Some(v);
            }
        }
    }
}

struct RestoreHost {
    value: Option<HostOwner>,
    state: Arc<EnvState>,
    disarmed: bool,
}

impl RestoreHost {
    fn disarm(&mut self) {
        self.disarmed = true;
        self.value = None;
    }
}

impl Drop for RestoreHost {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if let Some(v) = self.value.take() {
            match v {
                HostOwner::Attached(authority) => {
                    let mut guard = self.state.host.lock().expect("core mutex poisoned");
                    if guard.is_none() {
                        *guard = Some(authority);
                    }
                }
                HostOwner::Unattached(_runtime) => {
                    self.state.mark_interrupted();
                }
            }
        }
    }
}

struct RestorePort {
    value: Option<Arc<dyn ProviderPort>>,
    state: Arc<EnvState>,
    disarmed: bool,
}

impl RestorePort {
    fn disarm(&mut self) {
        self.disarmed = true;
        self.value = None;
    }
}

impl Drop for RestorePort {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if let Some(v) = self.value.take() {
            let mut guard = self
                .state
                .provider_port
                .lock()
                .expect("core mutex poisoned");
            if guard.is_none() {
                *guard = Some(v);
            }
        }
    }
}

fn interrupted_report(pending: Vec<String>) -> CoreCloseReport {
    CoreCloseReport {
        state: CoreCloseReportState::Interrupted,
        cleanup_confirmed: false,
        pending_operations: pending,
        reason: None,
    }
}

fn closed_report() -> CoreCloseReport {
    CoreCloseReport {
        state: CoreCloseReportState::Closed,
        cleanup_confirmed: true,
        pending_operations: vec![],
        reason: None,
    }
}

/// A close releases cleanup ownership only when it is closed *and* confirmed.
#[must_use]
fn close_released(report: &CoreCloseReport) -> bool {
    report.state == CoreCloseReportState::Closed && report.cleanup_confirmed
}

/// True when a provider reply proves the session's owned process is gone.
///
/// The TS adapter's `cancel` is a full release for a session with a live
/// operation: it cancels the prompt, reaps the owned child and drops the
/// session. Its early-return path (the operation already had a terminal) only
/// reports the cancel, so an ok cancel alone is not proof — the follow-up
/// shutdown is. `session_not_found` from that shutdown is the adapter telling us
/// the session was already released.
fn js_session_released(reply: &nexus_contracts::ProviderReply) -> bool {
    if reply.ok {
        return true;
    }
    reply
        .error
        .as_ref()
        .is_some_and(|error| error.message == "session_not_found")
}

/// Release the JS provider's owned sessions while its callback bridge is alive.
///
/// The TS adapter owns the ACP child it spawns, so native close must ask it to
/// release: there is no native handle to terminate. This runs inside the close's
/// cancel/drain window, before the admission fence rises, because a release call
/// the fence rejects leaks a child. Each session gets a bounded cancel followed
/// by a bounded shutdown, and only an observable release reply counts. Anything
/// unconfirmed stays registered and forces an Interrupted close, so a leaked
/// child can never be reported as a confirmed cleanup.
async fn release_js_provider_sessions(state: &Arc<EnvState>, deadline: Instant) -> Vec<String> {
    let port = state
        .provider_port
        .lock()
        .expect("port mutex poisoned")
        .clone();
    let Some(port) = port else {
        return state.js_session_ids();
    };

    let sessions = state.js_sessions_snapshot();
    let mut unconfirmed = Vec::new();
    let total = sessions.len();
    for (index, (session_id, operation_id)) in sessions.iter().enumerate() {
        let outstanding = u32::try_from(total - index).unwrap_or(1);
        let slice = deadline.saturating_duration_since(Instant::now()) / outstanding;
        if slice.is_zero() {
            unconfirmed.push(session_id.clone());
            continue;
        }

        if let Some(operation_id) = operation_id {
            let request = nexus_contracts::ProviderCall {
                request_id: format!("close-cancel-{session_id}"),
                method: nexus_contracts::provider_call::ProviderCallMethod::Cancel,
                session_id: Some(session_id.clone()),
                operation_id: Some(operation_id.clone()),
                deadline_ms: u64::try_from((slice / 2).as_millis()).unwrap_or(u64::MAX),
                payload: serde_json::Map::new(),
            };
            let _ = tokio::time::timeout(slice / 2, port.call(request)).await;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            unconfirmed.push(session_id.clone());
            continue;
        }
        let request = nexus_contracts::ProviderCall {
            request_id: format!("close-release-{session_id}"),
            method: nexus_contracts::provider_call::ProviderCallMethod::Shutdown,
            session_id: Some(session_id.clone()),
            operation_id: None,
            deadline_ms: u64::try_from(remaining.as_millis()).unwrap_or(u64::MAX),
            payload: serde_json::Map::new(),
        };
        match tokio::time::timeout(remaining, port.call(request)).await {
            Ok(Ok(reply)) if js_session_released(&reply) => state.forget_js_session(session_id),
            _ => unconfirmed.push(session_id.clone()),
        }
    }
    unconfirmed
}

/// Attempt cleanup over the retained owners, using the same ownership discipline
/// for a rollback, an explicit close, and an admission-fence settlement.
///
/// The order is technical contract §3: the attached authority quiesces its Actor
/// sessions while the core is still open, the existing core/execution owner
/// closes, and the SAME authority then settles the manager + `LocalSet` once
/// through `close_before` — never a second shutdown of that manager.
///
/// `release_environment` publishes the `Closed` phase (with the service-only
/// marker cleared) on a confirmed release. A promotion rollback passes `false`:
/// its candidate owners are released, but the shell stays `Open` and service-only
/// so home control keeps working and a retry can promote again.
async fn cleanup_owners(
    state: Arc<EnvState>,
    inject_core: Option<Arc<CoreService>>,
    inject_host: Option<HostOwner>,
    inject_port: Option<Arc<dyn ProviderPort>>,
    deadline: Instant,
    release_environment: bool,
) -> (bool, CoreCloseReport) {
    let forced = forced_unconfirmed();
    let mut pending: Vec<String> = Vec::new();

    let host_taken = match inject_host {
        Some(host) => Some(host),
        None => state.take_host().map(HostOwner::Attached),
    };
    let mut host_guard = RestoreHost {
        value: host_taken,
        state: state.clone(),
        disarmed: false,
    };

    let mut actor_quiesce_confirmed = true;
    if let Some(HostOwner::Attached(authority)) = host_guard.value.as_ref() {
        match tokio::time::timeout_at(
            tokio::time::Instant::from_std(deadline),
            authority.quiesce_actor_sessions(),
        )
        .await
        {
            Ok(Ok(report)) => {
                actor_quiesce_confirmed = report.cleanup_confirmed;
                pending.extend(report.pending_operations);
            }
            Ok(Err(err)) => {
                actor_quiesce_confirmed = false;
                pending.push(format!("actor-quiesce: {err}"));
            }
            Err(_) => {
                actor_quiesce_confirmed = false;
                pending.push("actor-quiesce-deadline".to_string());
            }
        }
        #[cfg(test)]
        if forcing::quiesce::get() {
            actor_quiesce_confirmed = false;
        }
    }

    let core_taken = match inject_core {
        Some(core) => Some(core),
        None => state.core.lock().expect("core mutex poisoned").take(),
    };
    let mut core_guard = RestoreCore {
        value: core_taken,
        state: state.clone(),
        disarmed: false,
    };

    let core_report = match core_guard.value.as_ref().map(Arc::clone) {
        Some(_) if !actor_quiesce_confirmed => {
            // Order from technical contract §3: the Actor side quiesces while
            // the core is still open, so an unconfirmed quiesce withholds the
            // core close entirely. The guard hands the core owner back (it is
            // never disarmed below, because the report is not released), the
            // environment reports the withheld close, and a retry re-runs the
            // ordered quiesce instead of releasing the SQL pool/writer fences
            // under a drain that is still about to be registered.
            pending.push("core-close-withheld: actor-quiesce-unconfirmed".to_string());
            interrupted_report(vec![])
        }
        Some(service) => {
            #[cfg(test)]
            {
                let delay_ms = forcing::delay::get();
                if delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                }
            }
            match service.close().await {
                Ok(report) => {
                    pending.extend(report.pending_operations.iter().cloned());
                    report
                }
                Err(_) => interrupted_report(vec![]),
            }
        }
        None => closed_report(),
    };
    let core_released = !forced && close_released(&core_report);
    if core_released {
        core_guard.disarm();
    }

    // Contract §3's close order is ONE sequence — Actor quiesce (while the core
    // authority is still open), the existing core/execution owner, then this
    // authority's manager + `LocalSet` settlement — so the authority is released
    // as the LAST step of that sequence, never on its own. A quiesce that could
    // not prove the Actor side (or a core close that did not settle) therefore
    // keeps BOTH owners: the state a withheld attempt leaves is "the authority is
    // still here", which is what makes the retry re-enter the ordered close —
    // quiesce included — instead of reading an absent authority as proof that the
    // Actor side settled and closing core with no Actor proof at all.
    let ordered_close_unconfirmed = !actor_quiesce_confirmed || !core_released;

    let host_released = match host_guard.value.as_ref() {
        Some(HostOwner::Attached(authority)) if !ordered_close_unconfirmed => {
            // Not wrapped in an inner timeout: `close_before` honors this same
            // absolute deadline itself, and an inner wrapper could cancel a
            // join that had already taken the `LocalSet` thread handle —
            // detaching the thread instead of handing it to tracked cleanup.
            // The whole cleanup stays bounded by the close's outer budget.
            let confirmed = match authority.close_before(deadline).await {
                Ok(report) => {
                    let confirmed = report.cleanup_confirmed;
                    pending.extend(report.pending_operations);
                    confirmed
                }
                Err(err) => {
                    pending.push(format!("host-close: {err}"));
                    false
                }
            };
            if !forced && confirmed {
                host_guard.disarm();
                true
            } else {
                false
            }
        }
        Some(HostOwner::Attached(_)) => {
            pending.push("host-close-withheld: ordered-close-unconfirmed".to_string());
            false
        }
        Some(HostOwner::Unattached(runtime)) => {
            pending.extend(pending_lifecycle_snapshot(runtime.as_ref()).await);
            let shutdown_ok = matches!(
                tokio::time::timeout_at(
                    tokio::time::Instant::from_std(deadline),
                    runtime.shutdown(),
                )
                .await,
                Ok(Ok(()))
            );
            if !forced && shutdown_ok {
                host_guard.disarm();
                true
            } else {
                if !shutdown_ok {
                    pending.push("host-shutdown-unconfirmed".to_string());
                }
                false
            }
        }
        None => true,
    };

    if !pending.is_empty() {
        let mut recorded = state.pending_operations_snapshot().await;
        recorded.extend(pending);
        state.record_pending_operations(recorded).await;
    }

    let port_taken = match inject_port {
        Some(port) => Some(port),
        None => state
            .provider_port
            .lock()
            .expect("port mutex poisoned")
            .take(),
    };
    let mut port_guard = RestorePort {
        value: port_taken,
        state: state.clone(),
        disarmed: false,
    };

    let unreleased_js = state.js_session_ids();
    let released = core_released && host_released && unreleased_js.is_empty();
    if released {
        port_guard.disarm();
        state.clear_interrupted();
        state.closing.store(0, std::sync::atomic::Ordering::SeqCst);
        state
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if release_environment {
            state.publish_closed().await;
        }
        let drained = state.pending_operations_snapshot().await;
        let report = CoreCloseReport {
            state: CoreCloseReportState::Closed,
            cleanup_confirmed: true,
            pending_operations: drained,
            reason: None,
        };
        (true, report)
    } else {
        state.mark_interrupted();
        let mut pending = state.pending_operations_snapshot().await;
        pending.extend(
            unreleased_js
                .iter()
                .map(|session_id| format!("js-provider-session:{session_id}")),
        );
        state.record_pending_operations(pending.clone()).await;
        (false, interrupted_report(pending))
    }
}

/// Settlement of whatever a previous failed rollback or interrupted close retained.
///
/// This RETRIES rather than replaying the retained verdict: a JS-provider session
/// whose owned child was never released gets a fresh bounded release attempt, and
/// then the retained owners are re-run to settlement. Claiming a confirmed close
/// still requires every JS session to report released, so a retry that fails
/// keeps the environment interrupted instead of upgrading an unconfirmed result.
///
/// The retry is bounded by the SAME outer budget as the first close (R10): an
/// admitted durable commit may be applying, and `CoreService::close` drains it
/// through a retained task, so a retry that waits for it must not wait without
/// a budget of its own. Expiry cancels only this caller — the retained drain
/// keeps running, the owners stay retained, and the report stays interrupted
/// until a later retry observes the settlement that actually happened.
async fn settle_retained(state: Arc<EnvState>) -> (bool, CoreCloseReport) {
    let started = Instant::now();
    let deadline = started + close_budget();
    if !state.js_session_ids().is_empty() {
        release_js_provider_sessions(&state, started + CLOSE_CANCEL_PHASE).await;
    }
    let settled = tokio::time::timeout_at(
        tokio::time::Instant::from_std(deadline),
        cleanup_owners(state.clone(), None, None, None, deadline, true),
    )
    .await;
    match settled {
        Ok(settled) => settled,
        Err(_) => {
            state.mark_interrupted();
            let mut pending = state.pending_operations_snapshot().await;
            if state.owner_slots_present() {
                pending.push("cleanup-owners-retained".to_string());
            }
            state.record_pending_operations(pending.clone()).await;
            (false, interrupted_report(pending))
        }
    }
}

/// Open the native core.
pub async fn open_core(
    state: Arc<EnvState>,
    options: NativeOpenOptions,
    js_port: Option<Arc<dyn ProviderPort>>,
) -> Result<(), String> {
    if state.is_env_dead() {
        return Err("dead_env".to_string());
    }
    if state.is_interrupted() {
        let report = close_core(state.clone()).await;
        if !report.cleanup_confirmed {
            return Err(
                "interrupted: retained cleanup owner requires a confirmed close".to_string(),
            );
        }
    }
    if state.settled_close.lock().await.is_some() && !state.is_interrupted() {
        state.settled_close.lock().await.take();
        *state.close_in_flight.lock().await = false;
        state.closing.store(0, std::sync::atomic::Ordering::SeqCst);
    }
    if state.is_closing() && state.settled_close.lock().await.is_none() {
        return Err("closing".to_string());
    }
    if state.core.lock().expect("core mutex poisoned").is_some() {
        return Err("already open".to_string());
    }
    state.try_begin_open().await?;
    let access = match options.access {
        NativeOpenOptionsAccess::ReadOnly => CoreAccess::ReadOnly,
        NativeOpenOptionsAccess::DirectWriter => CoreAccess::DirectWriter,
        NativeOpenOptionsAccess::EngineOwner => CoreAccess::EngineOwner,
    };
    let user_home = PathBuf::from(options.user_home);
    *state
        .user_home
        .lock()
        .map_err(|_| "user home mutex poisoned".to_string())? = Some(user_home.clone());
    *state
        .open_access
        .lock()
        .map_err(|_| "open access mutex poisoned".to_string())? = Some(access);
    *state
        .js_provider_port
        .lock()
        .map_err(|_| "js provider port mutex poisoned".to_string())? = js_port.clone();

    if options.allow_uninitialized && is_genuinely_uninitialized(&user_home, access) {
        state.clear_service_only_uninitialized();
        state.mark_service_only_uninitialized();
        state.publish_open().await;
        return Ok(());
    }

    publish_full_core(state, user_home, access, js_port, OpenMode::Startup).await
}

/// Promote the service-only shell to the full core after a successful
/// workspace selection, performing the SAME admission and publication the
/// startup open would (prerequisites, host admission, core open, principal,
/// Host/probe owner, provider port, adopted authority, orphan settlement,
/// publication). Idempotent once the full core is published.
///
/// # Errors
/// Refuses when the environment is not an open shell (closed/closing/dead or
/// already interrupted). A failed promotion releases its candidate owners and
/// keeps the shell open, so home control stays usable and a later selection can
/// retry.
pub async fn promote_core(state: Arc<EnvState>) -> Result<(), String> {
    if state.is_env_dead() {
        return Err("dead_env".to_string());
    }
    if state.is_interrupted() {
        return Err("interrupted: retained cleanup owner requires a confirmed close".to_string());
    }
    if state.is_closing() {
        return Err("closing".to_string());
    }
    if state.lifecycle_phase() != EnvLifecyclePhase::Open {
        return Err("native environment not open".to_string());
    }
    if !state.is_service_only_uninitialized() {
        return Ok(());
    }
    let user_home = state
        .user_home
        .lock()
        .map_err(|_| "user home mutex poisoned".to_string())?
        .clone()
        .ok_or_else(|| "native environment has no user home".to_string())?;
    let access = state
        .open_access
        .lock()
        .map_err(|_| "open access mutex poisoned".to_string())?
        .ok_or_else(|| "native environment has no access mode".to_string())?;
    let js_port = state
        .js_provider_port
        .lock()
        .map_err(|_| "js provider port mutex poisoned".to_string())?
        .clone();
    publish_full_core(state, user_home, access, js_port, OpenMode::Promotion).await
}

/// Admit and publish the full core (the shared body of the startup open and the
/// in-process promotion).
async fn publish_full_core(
    state: Arc<EnvState>,
    user_home: PathBuf,
    access: CoreAccess,
    js_port: Option<Arc<dyn ProviderPort>>,
    mode: OpenMode,
) -> Result<(), String> {
    if let Err(err) = validate_initialized_prerequisites(&user_home, access) {
        let reason = open_err(err);
        abort_failed_open(state.clone(), mode, None, None, js_port.clone()).await;
        return Err(reason);
    }

    let admission = match validate_host_admission(&user_home).await {
        Ok(admission) => admission,
        Err(err) => {
            let reason = core_error::open_reason_from_wire(err);
            abort_failed_open(state.clone(), mode, None, None, js_port.clone()).await;
            return Err(reason);
        }
    };

    let core = match CoreService::open(CoreOpenOptions {
        user_home: user_home.clone(),
        access,
    })
    .await
    {
        Ok(core) => core,
        Err(err) => {
            let reason = open_err(err);
            abort_failed_open(state.clone(), mode, None, None, js_port.clone()).await;
            return Err(reason);
        }
    };

    let principal = match core.active_principal().await {
        Ok(principal) => principal,
        Err(err) => {
            let reason = open_err(err);
            abort_failed_open(
                state.clone(),
                mode,
                Some(Arc::new(core)),
                None,
                js_port.clone(),
            )
            .await;
            return Err(reason);
        }
    };

    // The root is the CORE'S OPEN-TIME PIN (`admission_creative_root`), not a
    // second read of the selection: the hosted factory composes its workspace
    // ports from that same pinned value, so a metadata write landing between
    // this probe and the owner's composition cannot bind the Host to one root
    // while the execution/commit authority binds another. An admission with no
    // usable pinned root gets NO probe owner: the Host keeps the open boundary
    // it already had and marks every selected candidate
    // `probe_context_unavailable`, so a selected provider can never be
    // reported ready off a fabricated boundary while the core's own factory
    // refuses the missing root (which would publish a ready lane over a null
    // engine epoch). Probing is bound to the pinned creative root or it does
    // not happen.
    let probe_owner = if access == CoreAccess::EngineOwner {
        core.admission_creative_root().map(|root| SessionOwner {
            creator_id: principal.creator_id().to_string(),
            workspace_root: root.to_path_buf(),
            orchestration_run_id: None,
        })
    } else {
        None
    };
    // Without an admitted workspace root there is no probe owner and no
    // session can be admitted (the core refuses session creation without the
    // pin); keep the Host boundary at the Nexus root rather than widening it to
    // the whole user home.
    let workspace_root = probe_owner.as_ref().map_or_else(
        || core.nexus_home().to_path_buf(),
        |owner| owner.workspace_root.clone(),
    );
    let start_config = HostStartConfig {
        config_path: admission.config_path,
        workspace_root: workspace_root.clone(),
        max_sessions: admission.host_config.max_sessions,
        max_ops_per_session: admission.host_config.max_ops_per_session,
        timeouts: admission.host_config.timeouts.clone(),
        host_config: Some(admission.host_config),
        admitted_catalog: Some(admission.admitted_catalog),
        probe_owner,
    };
    let host: Arc<dyn HostRuntime> = match start_host_runtime(start_config).await {
        Ok(host) => host,
        Err(err) => {
            let reason = core_error::open_reason_from_host(err);
            abort_failed_open(
                state.clone(),
                mode,
                Some(Arc::new(core)),
                None,
                js_port.clone(),
            )
            .await;
            return Err(reason);
        }
    };

    let runtime_slot = HostRuntimeSlot::new(host);
    let provider_port: Arc<dyn ProviderPort> = if let Some(port) = js_port.clone() {
        Arc::new(AdmittingProviderPort::new(
            runtime_slot.clone(),
            workspace_root,
            port,
            state.clone(),
        ))
    } else {
        Arc::new(HostProviderPort::new(runtime_slot.clone()))
    };

    let core = Arc::new(core);
    // Adopt the started manager as the ONE core Host authority (contract §3
    // Open). The exact manager and port are retained: attach starts no second
    // Host and runs no second readiness probe, so the admitted pinned-root
    // configuration, the recipe admission over that manager, and the
    // provider-only JS tracking all stay the same instances. A failed attach
    // enters the same rollback owner as every other open failure.
    let authority = match attach_adopted_host(&core, runtime_slot.clone(), provider_port.clone()) {
        Ok(authority) => Arc::new(authority),
        Err(err) => {
            let reason = open_err(err);
            abort_failed_open(
                state.clone(),
                mode,
                Some(core),
                Some(HostOwner::Unattached(runtime_slot.current())),
                js_port.clone(),
            )
            .await;
            return Err(reason);
        }
    };

    // A read-only open owns no write authority, so settlement is not its to
    // perform: the provider journal refuses the write, and failing the open on
    // that refusal would make every read-only native open impossible. The next
    // writer open settles the orphans.
    #[cfg(test)]
    let settlement = if forcing::settle::get() {
        Err(CoreError::Internal {
            category: "forced settlement failure".to_string(),
        })
    } else if access == CoreAccess::ReadOnly {
        Ok(0)
    } else {
        core.settle_provider_orphans().await
    };
    #[cfg(not(test))]
    let settlement = if access == CoreAccess::ReadOnly {
        Ok(0)
    } else {
        core.settle_provider_orphans().await
    };
    if let Err(err) = settlement {
        let reason = format!("journal settlement failed: {err}");
        abort_failed_open(
            state.clone(),
            mode,
            Some(core),
            Some(HostOwner::Attached(authority)),
            js_port.clone(),
        )
        .await;
        return Err(reason);
    }
    state
        .core
        .lock()
        .expect("core mutex poisoned")
        .replace(core);
    state
        .host
        .lock()
        .expect("host mutex poisoned")
        .replace(authority);
    state
        .provider_port
        .lock()
        .expect("port mutex poisoned")
        .replace(provider_port);
    state.clear_service_only_uninitialized();
    state.publish_open().await;
    Ok(())
}

/// Adopt the started manager as the core Host authority.
///
/// The attach is the open's one adoption step; a test build can force it to fail
/// so the rollback owner is exercised end to end (the forced path performs no
/// adoption at all, which is exactly the shape the rollback must handle).
fn attach_adopted_host(
    core: &Arc<CoreService>,
    host: HostRuntimeSlot,
    port: Arc<dyn ProviderPort>,
) -> Result<HostHandle, CoreError> {
    #[cfg(test)]
    if forcing::attach::get() {
        return Err(CoreError::Internal {
            category: "forced_attach_failure".into(),
        });
    }
    core.attach_host_slot(host, port)
}

/// Wait for the close currently in flight to publish its report.
///
/// The waiter registers BEFORE it re-checks the in-flight boundary, so a
/// settlement that lands in between is still delivered — `notify_waiters`
/// leaves no permit behind for a late waiter, and registering first is what
/// makes this handoff lossless instead of able to strand a caller.
async fn await_settled_close(state: &Arc<EnvState>) -> CoreCloseReport {
    loop {
        let notified = state.close_notify_settled.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !*state.close_in_flight.lock().await {
            return state
                .settled_close
                .lock()
                .await
                .clone()
                .unwrap_or_else(|| interrupted_report(vec![]));
        }
        notified.await;
    }
}

/// The close body: release the JS sessions, then run ONE bounded cleanup over
/// the retained owners. The settlement owner publishes the result.
async fn run_close(state: Arc<EnvState>) -> CoreCloseReport {
    let started = Instant::now();
    let deadline = started + close_budget();

    let unreleased_js = release_js_provider_sessions(&state, started + CLOSE_CANCEL_PHASE).await;
    if !unreleased_js.is_empty() {
        let mut pending = state.pending_operations_snapshot().await;
        pending.extend(
            unreleased_js
                .iter()
                .map(|session_id| format!("js-provider-session:{session_id}")),
        );
        state.record_pending_operations(pending).await;
    }

    state.begin_close();
    state.begin_closing_phase().await;

    let host_snapshot = state.host.lock().expect("host mutex poisoned").clone();
    if let Some(authority) = host_snapshot {
        state
            .record_pending_operations(
                pending_lifecycle_snapshot(authority.runtime().as_ref()).await,
            )
            .await;
    }

    let settled = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), async {
        let drain_budget = CLOSE_CANCEL_PHASE.min(close_budget().saturating_sub(started.elapsed()));
        if !drain_budget.is_zero() {
            tokio::time::sleep(Duration::from_millis(25).min(drain_budget)).await;
        }
        let (_, report) = cleanup_owners(state.clone(), None, None, None, deadline, true).await;
        report
    })
    .await;
    match settled {
        Ok(report) => report,
        Err(_) => {
            state.mark_interrupted();
            let mut pending = state.pending_operations_snapshot().await;
            if state.owner_slots_present() {
                pending.push("cleanup-owners-retained".to_string());
            }
            interrupted_report(pending)
        }
    }
}

/// The claimed settlement: replay a settled confirmed verdict, retry what a
/// previous close retained, otherwise close for the first time.
async fn settle_claimed(state: Arc<EnvState>) -> CoreCloseReport {
    let retained = state.settled_close.lock().await.clone();
    match retained {
        Some(settled) if settled.cleanup_confirmed => settled,
        Some(retained) => {
            let (released, retried) = settle_retained(state.clone()).await;
            if released {
                retried
            } else {
                retained
            }
        }
        None => run_close(state.clone()).await,
    }
}

/// Publish a settlement: the report first, then the boundary, then the waiters.
///
/// A waiter re-checks `close_in_flight` before it reads `settled_close`, so the
/// report must be visible by the time the boundary is released.
async fn publish_settled_close(state: &Arc<EnvState>, report: CoreCloseReport) {
    *state.settled_close.lock().await = Some(report.clone());
    *state.close_in_flight.lock().await = false;
    if !report.cleanup_confirmed {
        state.mark_interrupted();
    }
    state.close_notify_settled.notify_waiters();
}

/// The retained close owner: the ONE settlement of a claimed boundary.
///
/// It is a task of its own, so the caller that claimed the boundary can be
/// cancelled without cancelling the settlement: the retained owners stay
/// claimed by a live future until the cleanup really runs, and the boundary is
/// always released with a report for the waiters.
///
/// The settlement runs in its own task too, so a panic inside the cleanup (a
/// poisoned owner lock, a provider release that unwinds) is observed here as a
/// failed join — after the runtime has unwound it and its guards have handed
/// every claimed owner back. It publishes an unconfirmed Interrupted close: a
/// failed settlement never fabricates a confirmed one, and it never strands the
/// boundary or the waiters.
async fn own_close(state: Arc<EnvState>) {
    let report = match tokio::spawn(settle_claimed(state.clone())).await {
        Ok(report) => report,
        Err(_) => {
            let mut pending = state.pending_operations_snapshot().await;
            if state.owner_slots_present() {
                pending.push("cleanup-owners-retained".to_string());
            }
            interrupted_report(pending)
        }
    };
    publish_settled_close(&state, report).await;
}

/// Claim the close boundary and hand the settlement to its retained owner.
///
/// The claim and the handoff sit in ONE synchronous region of the boundary
/// lock: nothing is awaited between setting `close_in_flight` and spawning the
/// task that owns publication, so no cancellation can land in between and leave
/// the boundary claimed with nobody left to settle it.
async fn claim_close(state: &Arc<EnvState>) {
    let mut in_flight = state.close_in_flight.lock().await;
    if !*in_flight {
        *in_flight = true;
        tokio::spawn(own_close(state.clone()));
    }
}

/// Close the environment with a 5s phased budget and one concurrent settlement.
///
/// Requires a Tokio runtime context: the claimed settlement is owned by a
/// retained task rather than by this caller.
pub async fn close_core(state: Arc<EnvState>) -> CoreCloseReport {
    let cached = state.settled_close.lock().await.clone();
    if let Some(report) = cached {
        if report.cleanup_confirmed {
            return report;
        }
    }
    claim_close(&state).await;
    await_settled_close(&state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(state: CoreCloseReportState, cleanup_confirmed: bool) -> CoreCloseReport {
        CoreCloseReport {
            state,
            cleanup_confirmed,
            pending_operations: vec![],
            reason: None,
        }
    }

    #[test]
    fn confirmed_close_releases_cleanup_ownership() {
        assert!(close_released(&report(CoreCloseReportState::Closed, true)));
    }

    #[test]
    fn unconfirmed_or_interrupted_close_retains_cleanup_ownership() {
        assert!(!close_released(&report(
            CoreCloseReportState::Closed,
            false
        )));
        assert!(!close_released(&report(
            CoreCloseReportState::Interrupted,
            true
        )));
        assert!(!close_released(&report(
            CoreCloseReportState::Interrupted,
            false
        )));
    }

    #[test]
    fn interrupted_report_is_never_released() {
        assert!(!close_released(&interrupted_report(vec![])));
        assert!(close_released(&closed_report()));
    }

    #[test]
    fn forced_unconfirmed_is_off_in_a_fresh_process() {
        assert!(!forced_unconfirmed());
    }

    #[tokio::test]
    async fn failed_host_config_open_resets_and_reopens() {
        use crate::env_state::EnvLifecyclePhase;
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let agent_host_dir = dir.path().join(".nexus42/agent-host");
        std::fs::create_dir_all(&agent_host_dir).expect("agent-host dir");
        let bad_config = agent_host_dir.join("config.toml");
        std::fs::write(&bad_config, "not = [valid").expect("bad config");

        let state = Arc::new(EnvState::new());
        let failed = open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await;
        assert!(failed.is_err(), "invalid host config must fail open");
        assert_eq!(state.lifecycle_phase(), EnvLifecyclePhase::Closed);

        std::fs::remove_file(&bad_config).expect("remove bad config");
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await
        .expect("reopen after corrected host config");
        assert!(state.owner_slots_present());
        let _ = close_core(state).await;
    }

    #[tokio::test]
    async fn open_retains_admitted_catalog_snapshot() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use nexus_core::host::discovery::{
            agent_host_config_path, discover_provider_catalog, load_config_from_path,
        };
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let config_path = agent_host_config_path(dir.path());
        let host_config = load_config_from_path(&config_path).expect("host config");
        let expected = discover_provider_catalog(&host_config)
            .await
            .expect("admit catalog");

        let state = Arc::new(EnvState::new());
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await
        .expect("open");

        let authority = state.host_authority().expect("host authority");
        let catalog = authority
            .runtime()
            .provider_catalog()
            .await
            .expect("catalog");
        assert_eq!(catalog.entries.len(), expected.len());
        let expected_ids = expected
            .iter()
            .map(|e| e.provider_id.to_string())
            .collect::<std::collections::BTreeSet<_>>();
        let actual_ids = catalog
            .entries
            .iter()
            .map(|e| e.provider_id.to_string())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(expected_ids, actual_ids);
        let _ = close_core(state).await;
    }

    #[tokio::test]
    async fn service_only_uninitialized_open_denies_effects_and_closes() {
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        let state = Arc::new(EnvState::new());
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::DirectWriter,
                allow_uninitialized: true,
            },
            None,
        )
        .await
        .expect("service-only open");

        assert!(state.is_service_only_uninitialized());
        assert!(!state.owner_slots_present());

        let report = close_core(state.clone()).await;
        assert_eq!(report.state, CoreCloseReportState::Closed);
        assert!(report.cleanup_confirmed);
        assert!(!state.is_service_only_uninitialized());
    }

    /// A settlement refusal during promotion must leave the environment
    /// service-only: the marker is cleared only once every owner slot holds the
    /// published core, so a retry re-runs the promotion instead of no-oping to
    /// `Ok` while the caller claims readiness no core backs (final review Low).
    #[tokio::test]
    async fn promotion_settlement_failure_keeps_the_shell_for_retry() {
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;

        let dir = tempdir().expect("tempdir");
        let user_home = dir.path().to_path_buf();
        let creator = "ctr_localaaaaaaaa";
        std::fs::create_dir_all(nexus_home_layout::operational_workspace_dir(
            &user_home, creator, "default",
        ))
        .expect("workspace dir");

        let state = Arc::new(EnvState::new());
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: user_home.to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::DirectWriter,
                allow_uninitialized: true,
            },
            None,
        )
        .await
        .expect("service-only shell opens");
        assert!(state.is_service_only_uninitialized());

        nexus_core::CoreHomeService::open(user_home.clone())
            .expect("home entry")
            .select_workspace(
                nexus_contracts::daemon_api::workspace::SetActiveWorkspaceRequest {
                    creator_id: Some(creator.to_string()),
                    workspace_slug: "default".to_string(),
                },
            )
            .await
            .expect("select default");
        assert!(state.is_service_only_uninitialized());

        forcing::settle::set(true);
        let first = promote_core(state.clone()).await;
        assert!(
            first.is_err(),
            "a settlement refusal must fail the promotion"
        );
        assert!(
            state.is_service_only_uninitialized(),
            "the shell marker must survive a failed publication"
        );

        let retry = promote_core(state.clone()).await;
        assert!(
            retry.is_err(),
            "a retry must re-run the promotion, never no-op to Ok"
        );

        forcing::settle::set(false);
        promote_core(state.clone())
            .await
            .expect("promotion succeeds once settlement works");
        assert!(!state.is_service_only_uninitialized());

        let report = close_core(state).await;
        assert!(report.cleanup_confirmed);
    }

    /// R10: a retried settlement is bounded by the SAME outer budget as the
    /// first close. While the cleanup is still blocked, a retry reports
    /// interrupted inside its own budget and RETAINS the owners/lease; it
    /// confirms only after the block is gone and the real settlement ran.
    #[tokio::test]
    async fn settle_retained_retry_is_bounded_and_honest() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        set_force_close_budget_ms(300);
        set_force_cleanup_delay_ms(10_000);
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await
        .expect("open");
        assert!(state.owner_slots_present());

        let first = close_core(state.clone()).await;
        assert_eq!(first.state, CoreCloseReportState::Interrupted);
        assert!(!first.cleanup_confirmed);
        assert!(
            first
                .pending_operations
                .iter()
                .any(|entry| entry == "cleanup-owners-retained"),
            "the expired close must name its retained owners: {first:?}"
        );
        assert!(state.owner_slots_present(), "expiry must retain the owners");

        let retried_at = Instant::now();
        let second = close_core(state.clone()).await;
        let retried_in = retried_at.elapsed();
        assert_eq!(second.state, CoreCloseReportState::Interrupted);
        assert!(!second.cleanup_confirmed);
        assert!(
            state.owner_slots_present(),
            "the bounded retry must retain the owners, never release on expiry"
        );
        assert!(
            retried_in < Duration::from_secs(2),
            "the retry must be bounded by its own budget, took {retried_in:?}"
        );

        set_force_cleanup_delay_ms(0);
        set_force_close_budget_ms(0);
        let third = close_core(state.clone()).await;
        assert_eq!(third.state, CoreCloseReportState::Closed, "{third:?}");
        assert!(third.cleanup_confirmed);
        assert!(!state.owner_slots_present());

        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await
        .expect("reopen after settlement");
        let final_report = close_core(state.clone()).await;
        assert_eq!(final_report.state, CoreCloseReportState::Closed);
        assert!(final_report.cleanup_confirmed);
    }

    /// C2/C3: concurrent close callers share ONE settlement. A rival retry must
    /// never read an emptied owner slot as "already closed" and publish a
    /// confirmed report over the settlement still running, and a caller that
    /// arrives while a close is in flight must be handed that close's real
    /// report inside its budget instead of sleeping through the notification.
    #[tokio::test]
    async fn concurrent_closes_share_one_settlement() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        set_force_close_budget_ms(1_200);
        set_force_cleanup_delay_ms(10_000);
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await
        .expect("open");

        let first = close_core(state.clone()).await;
        assert!(!first.cleanup_confirmed, "{first:?}");
        assert!(state.owner_slots_present());

        // Exactly one owns the settlement; the others must be handed its real
        // report. None may upgrade an emptied owner slot into a confirmation.
        let joined_at = Instant::now();
        let (a, b, c) = tokio::join!(
            close_core(state.clone()),
            close_core(state.clone()),
            close_core(state.clone())
        );
        let joined_in = joined_at.elapsed();
        for (label, report) in [("a", &a), ("b", &b), ("c", &c)] {
            assert_eq!(
                report.state,
                CoreCloseReportState::Interrupted,
                "{label} must report the blocked cleanup: {report:?}"
            );
            assert!(
                !report.cleanup_confirmed,
                "{label} fabricated a confirmed close over a running settlement: {report:?}"
            );
        }
        assert!(
            state.owner_slots_present(),
            "every owner must stay retained while the cleanup is blocked"
        );
        assert!(
            state.core.lock().expect("core mutex poisoned").is_some(),
            "the retained core must stay in its slot"
        );
        assert!(
            state.host.lock().expect("host mutex poisoned").is_some(),
            "the retained host must stay in its slot"
        );
        assert!(
            joined_in < Duration::from_secs(3),
            "every caller must return inside the close budget, took {joined_in:?}"
        );

        set_force_cleanup_delay_ms(0);
        set_force_close_budget_ms(0);
        let settled = close_core(state.clone()).await;
        assert_eq!(settled.state, CoreCloseReportState::Closed, "{settled:?}");
        assert!(settled.cleanup_confirmed);
        assert!(!state.owner_slots_present());
        assert!(state.core.lock().expect("core mutex poisoned").is_none());
        assert!(state.host.lock().expect("host mutex poisoned").is_none());
    }

    /// The frozen L2 Critical: the boundary belongs to the claimed settlement,
    /// not to the caller that claimed it.
    ///
    /// A close caller DROPPED after the claim (the waiter is cancelled) must not
    /// strand the environment: the settlement still runs to publication, later
    /// closers are handed that real report inside their own budget, and an
    /// interrupted open is released with the honest verdict instead of hanging on
    /// a boundary nobody will release. An unsettled close retains the whole
    /// attached authority, never a bare manager.
    #[tokio::test]
    async fn native_actor_owner_dropped_close_waiter_keeps_the_settlement_owner() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        let options = || NativeOpenOptions {
            user_home: dir.path().to_string_lossy().to_string(),
            access: NativeOpenOptionsAccess::EngineOwner,
            allow_uninitialized: false,
        };
        set_force_close_budget_ms(300);
        set_force_cleanup_delay_ms(10_000);
        open_core(state.clone(), options(), None)
            .await
            .expect("open");
        assert!(state.owner_slots_present());

        let caller = tokio::spawn(close_core(state.clone()));
        let claim_deadline = Instant::now() + Duration::from_secs(5);
        while !*state.close_in_flight.lock().await {
            assert!(
                Instant::now() < claim_deadline,
                "the close never claimed the boundary"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        caller.abort();
        assert!(
            caller.await.is_err(),
            "the outer caller must really have been cancelled, not completed"
        );

        let settle_deadline = Instant::now() + Duration::from_secs(2);
        while *state.close_in_flight.lock().await {
            assert!(
                Instant::now() < settle_deadline,
                "a cancelled caller stranded the close boundary"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let published = state
            .settled_close
            .lock()
            .await
            .clone()
            .expect("the surviving settlement must publish a report");
        assert_eq!(
            published.state,
            CoreCloseReportState::Interrupted,
            "the blocked cleanup must publish the honest verdict: {published:?}"
        );
        assert!(!published.cleanup_confirmed);
        assert!(
            state.owner_slots_present(),
            "an interrupted settlement retains its owners"
        );
        assert!(
            state.host_authority().is_some(),
            "and it retains the ATTACHED authority, never a bare manager"
        );

        let second = tokio::time::timeout(Duration::from_secs(3), close_core(state.clone()))
            .await
            .expect("a cancelled caller must not strand a later closer");
        assert_eq!(
            second.state,
            CoreCloseReportState::Interrupted,
            "{second:?}"
        );
        assert!(
            !second.cleanup_confirmed,
            "no caller may confirm a cleanup that never ran: {second:?}"
        );
        assert!(state.owner_slots_present());

        let interrupted_open = tokio::time::timeout(
            Duration::from_secs(3),
            open_core(state.clone(), options(), None),
        )
        .await
        .expect("an interrupted open must not hang on the close boundary");
        assert!(
            interrupted_open.is_err(),
            "an unconfirmed cleanup must not admit a new owner"
        );

        set_force_cleanup_delay_ms(0);
        set_force_close_budget_ms(0);
        let settled = close_core(state.clone()).await;
        assert_eq!(settled.state, CoreCloseReportState::Closed, "{settled:?}");
        assert!(settled.cleanup_confirmed);
        assert!(!state.owner_slots_present());
        open_core(state.clone(), options(), None)
            .await
            .expect("a settled environment admits a new owner");
        let reopened = close_core(state.clone()).await;
        assert_eq!(reopened.state, CoreCloseReportState::Closed, "{reopened:?}");
        assert!(reopened.cleanup_confirmed);
    }

    /// A panic inside the cleanup is not a licence to fabricate a close or to
    /// strand the boundary: the retained owner publishes an unconfirmed verdict
    /// with every owner still retained, and a later close confirms only the
    /// cleanup that really ran.
    #[tokio::test]
    async fn panicking_settlement_owner_publishes_unconfirmed() {
        use crate::wire_fixture::seed_wire_home;
        use async_trait::async_trait;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::{
            CoreError, CoreErrorCode, NativeOpenOptions, ProviderCall, ProviderEventBatch,
            ProviderReply,
        };
        use nexus_provider_ports::{ProviderPort, ProviderResult};
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
        use tempfile::tempdir;

        /// A provider whose release unwinds: the shape of an adapter that panics
        /// inside the close's release window. It stops unwinding once disarmed,
        /// so the retry can settle the session it left behind.
        struct PanickingReleasePort {
            armed: AtomicBool,
        }

        #[async_trait]
        impl ProviderPort for PanickingReleasePort {
            async fn call(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
                if self.armed.load(AtomicOrdering::SeqCst) {
                    panic!("provider release panics while armed");
                }
                Ok(ProviderReply {
                    request_id: request.request_id.clone(),
                    ok: true,
                    session_id: request.session_id.clone(),
                    operation_id: None,
                    health: None,
                    error: None,
                })
            }

            async fn next(
                &self,
                _operation_id: String,
                _max_events: u32,
                _max_bytes: u32,
            ) -> ProviderResult<ProviderEventBatch> {
                Err(CoreError {
                    code: CoreErrorCode::Internal,
                    message: "not used".into(),
                    details: Default::default(),
                    http_status: Some(500),
                })
            }
        }

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        let options = || NativeOpenOptions {
            user_home: dir.path().to_string_lossy().to_string(),
            access: NativeOpenOptionsAccess::EngineOwner,
            allow_uninitialized: false,
        };
        let port = Arc::new(PanickingReleasePort {
            armed: AtomicBool::new(true),
        });
        open_core(state.clone(), options(), Some(port.clone()))
            .await
            .expect("open");
        state.record_js_session("sess-panic".to_string(), "mock-provider".to_string());
        assert!(state.owner_slots_present());

        let report = tokio::time::timeout(Duration::from_secs(5), close_core(state.clone()))
            .await
            .expect("a panicking settlement must still publish");
        assert_eq!(
            report.state,
            CoreCloseReportState::Interrupted,
            "a panic must fail unconfirmed, never closed: {report:?}"
        );
        assert!(!report.cleanup_confirmed);
        assert!(
            !*state.close_in_flight.lock().await,
            "a panicking settlement must still release the boundary"
        );
        assert!(
            state.owner_slots_present(),
            "a panicked cleanup retains the core/host owners"
        );
        assert_eq!(
            state.js_session_ids(),
            vec!["sess-panic".to_string()],
            "the session whose release panicked stays registered"
        );

        port.armed.store(false, AtomicOrdering::SeqCst);
        let settled = tokio::time::timeout(Duration::from_secs(5), close_core(state.clone()))
            .await
            .expect("the retry must not hang");
        assert_eq!(settled.state, CoreCloseReportState::Closed, "{settled:?}");
        assert!(settled.cleanup_confirmed);
        assert!(state.js_session_ids().is_empty());
        assert!(!state.owner_slots_present());
        open_core(state.clone(), options(), None)
            .await
            .expect("a settled environment admits a new owner");
        let _ = close_core(state.clone()).await;
    }

    #[tokio::test]
    async fn close_timeout_retains_owners_settle_then_reopen() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        set_force_cleanup_delay_ms(10_000);
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await
        .expect("open");
        assert!(state.owner_slots_present());

        let report = close_core(state.clone()).await;
        assert_eq!(report.state, CoreCloseReportState::Interrupted);
        assert!(!report.cleanup_confirmed);
        assert!(state.owner_slots_present(), "timeout must retain owners");

        set_force_cleanup_delay_ms(0);
        let (released, settled) = settle_retained(state.clone()).await;
        assert!(released, "settlement must confirm cleanup");
        assert_eq!(settled.state, CoreCloseReportState::Closed);
        assert!(!state.owner_slots_present());

        let reopened = open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            None,
        )
        .await;
        assert!(reopened.is_ok(), "reopen after settlement must succeed");
        let final_report = close_core(state.clone()).await;
        assert_eq!(final_report.state, CoreCloseReportState::Closed);
        assert!(final_report.cleanup_confirmed);
    }

    /// F-001 (plan QC fix round 2): contract §3's close order is ONE sequence,
    /// so a quiesce that could not prove the Actor side must keep the WHOLE
    /// authority — core AND host. Discarding the authority on its own settlement
    /// while the core is retained leaves a retry with nothing to re-enter the
    /// quiesce with: it reads the absent authority as "the Actor side settled"
    /// and closes core storage with no Actor proof at all.
    ///
    /// The native fixture carries no Actor lane (the unconfirmed verdict needs a
    /// supported cancel that failed, or an expired join, on a real Actor
    /// operation), so the verdict is injected through the `forcing::quiesce`
    /// seam. Everything else here is the production path: the real core service,
    /// the real attached authority and manager/`LocalSet` settlement, the
    /// bounded retry through `close_core`'s retained-cleanup owner, and the
    /// final confirmed completion.
    #[tokio::test]
    async fn native_retry_reenters_the_actor_quiesce_instead_of_closing_core() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::NativeOpenOptions;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        let options = || NativeOpenOptions {
            user_home: dir.path().to_string_lossy().to_string(),
            access: NativeOpenOptionsAccess::EngineOwner,
            allow_uninitialized: false,
        };
        open_core(state.clone(), options(), None)
            .await
            .expect("open");
        assert!(state.owner_slots_present());
        set_force_actor_quiesce_unconfirmed(true);

        let first = close_core(state.clone()).await;
        assert_eq!(first.state, CoreCloseReportState::Interrupted, "{first:?}");
        assert!(!first.cleanup_confirmed);
        assert!(
            state.core.lock().expect("core mutex poisoned").is_some(),
            "the withheld core stays in its slot"
        );

        let retry_had_authority = state.host_authority().is_some();
        let retry = close_core(state.clone()).await;
        assert!(
            !retry.cleanup_confirmed,
            "a retry may not close core with the Actor side unproven \
             (attached authority at retry: {retry_had_authority}): {retry:?}"
        );
        assert!(
            state.core.lock().expect("core mutex poisoned").is_some(),
            "the core stays retained while the Actor side is unproven"
        );
        assert!(
            state.host_authority().is_some(),
            "the authority stays retained with the core it belongs to"
        );
        assert!(
            first
                .pending_operations
                .iter()
                .any(|entry| entry.starts_with("host-close-withheld:")),
            "the first attempt names the authority it withheld: {first:?}"
        );

        set_force_actor_quiesce_unconfirmed(false);
        let settled = close_core(state.clone()).await;
        assert_eq!(settled.state, CoreCloseReportState::Closed, "{settled:?}");
        assert!(settled.cleanup_confirmed, "{settled:?}");
        assert!(
            !state.owner_slots_present(),
            "the settled close released every owner"
        );
        open_core(state.clone(), options(), None)
            .await
            .expect("a settled environment admits a new owner");
        let _ = close_core(state.clone()).await;
    }

    /// Q1-C2: a JS session whose owned child was never released must be RETRIED
    /// by a later close, instead of the cached Interrupted verdict being replayed
    /// forever. The port here releases only on a request that carries a live
    /// deadline, which is what the retry path supplies.
    #[tokio::test]
    async fn later_close_retries_retained_js_session_release() {
        use crate::wire_fixture::seed_wire_home;
        use async_trait::async_trait;
        use nexus_contracts::native_open_options::NativeOpenOptionsAccess;
        use nexus_contracts::{
            CoreError, CoreErrorCode, NativeOpenOptions, ProviderCall, ProviderEventBatch,
            ProviderReply,
        };
        use nexus_provider_ports::{ProviderPort, ProviderResult};
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use tempfile::tempdir;

        struct DeferredReleasePort {
            attempts: AtomicUsize,
            released: std::sync::atomic::AtomicBool,
            /// Fail the first `release_attempts_before_success` shutdowns, as an
            /// adapter that hangs/errors on its first release attempt would.
            release_attempts_before_success: usize,
        }

        #[async_trait]
        impl ProviderPort for DeferredReleasePort {
            async fn call(&self, request: ProviderCall) -> ProviderResult<ProviderReply> {
                match request.method {
                    nexus_contracts::provider_call::ProviderCallMethod::Shutdown => {
                        let attempt = self.attempts.fetch_add(1, AtomicOrdering::SeqCst);
                        if attempt < self.release_attempts_before_success {
                            return Err(CoreError {
                                code: CoreErrorCode::Busy,
                                message: "release_unconfirmed".into(),
                                details: Default::default(),
                                http_status: Some(503),
                            });
                        }
                        self.released.store(true, AtomicOrdering::SeqCst);
                        Ok(ProviderReply {
                            request_id: request.request_id.clone(),
                            ok: true,
                            session_id: request.session_id.clone(),
                            operation_id: None,
                            health: None,
                            error: None,
                        })
                    }
                    _ => Err(CoreError {
                        code: CoreErrorCode::Internal,
                        message: "not used".into(),
                        details: Default::default(),
                        http_status: Some(500),
                    }),
                }
            }

            async fn next(
                &self,
                _operation_id: String,
                _max_events: u32,
                _max_bytes: u32,
            ) -> ProviderResult<ProviderEventBatch> {
                Err(CoreError {
                    code: CoreErrorCode::Internal,
                    message: "not used".into(),
                    details: Default::default(),
                    http_status: Some(500),
                })
            }
        }

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        let port = Arc::new(DeferredReleasePort {
            attempts: AtomicUsize::new(0),
            released: std::sync::atomic::AtomicBool::new(false),
            release_attempts_before_success: 1,
        });
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: dir.path().to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            Some(port.clone()),
        )
        .await
        .expect("open");

        state.record_js_session("sess-retained".to_string(), "mock-provider".to_string());
        state.record_js_session_operation("sess-retained", "op-live".to_string());

        let first = close_core(state.clone()).await;
        assert!(
            !first.cleanup_confirmed,
            "a failed release must not confirm cleanup: {first:?}"
        );

        let second = close_core(state.clone()).await;
        assert!(
            second.cleanup_confirmed,
            "a later close must retry the retained JS session, not replay Interrupted: {second:?}"
        );
        assert!(
            state.js_session_ids().is_empty(),
            "the released session must be forgotten, not retained forever"
        );
        assert!(
            port.released.load(AtomicOrdering::SeqCst),
            "the retry must actually drive the adapter release"
        );
        assert!(
            port.attempts.load(AtomicOrdering::SeqCst) >= 2,
            "the retry must be a second, real release attempt"
        );
    }

    #[derive(Default)]
    struct RecordingJsPort {
        calls: std::sync::Mutex<Vec<nexus_contracts::provider_call::ProviderCallMethod>>,
    }

    impl RecordingJsPort {
        fn calls(&self) -> Vec<nexus_contracts::provider_call::ProviderCallMethod> {
            self.calls.lock().expect("calls").clone()
        }
    }

    #[async_trait::async_trait]
    impl ProviderPort for RecordingJsPort {
        async fn call(
            &self,
            request: nexus_contracts::ProviderCall,
        ) -> nexus_provider_ports::ProviderResult<nexus_contracts::ProviderReply> {
            self.calls.lock().expect("calls").push(request.method);
            Ok(nexus_contracts::ProviderReply {
                request_id: request.request_id.clone(),
                ok: true,
                session_id: request.session_id.clone(),
                operation_id: None,
                health: None,
                error: None,
            })
        }

        async fn next(
            &self,
            _operation_id: String,
            _max_events: u32,
            _max_bytes: u32,
        ) -> nexus_provider_ports::ProviderResult<nexus_contracts::ProviderEventBatch> {
            Err(nexus_contracts::CoreError {
                code: nexus_contracts::CoreErrorCode::Internal,
                message: "not used".into(),
                details: Default::default(),
                http_status: Some(500),
            })
        }
    }

    /// Open `state` as the engine owner over a seeded disposable home.
    async fn open_seeded(
        state: &Arc<EnvState>,
        home: &Path,
        js_port: Option<Arc<dyn ProviderPort>>,
    ) -> Result<(), String> {
        open_core(
            state.clone(),
            NativeOpenOptions {
                user_home: home.to_string_lossy().to_string(),
                access: NativeOpenOptionsAccess::EngineOwner,
                allow_uninitialized: false,
            },
            js_port,
        )
        .await
    }

    #[tokio::test]
    async fn native_actor_owner_open_adopts_one_configured_manager() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_core::host::discovery::{
            agent_host_config_path, discover_provider_catalog, load_config_from_path,
        };
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let config_path = agent_host_config_path(dir.path());
        std::fs::create_dir_all(config_path.parent().expect("config dir")).expect("agent-host dir");
        std::fs::write(&config_path, "max_sessions = 7\n").expect("write host config");
        let expected =
            discover_provider_catalog(&load_config_from_path(&config_path).expect("host config"))
                .await
                .expect("admit catalog");

        let state = Arc::new(EnvState::new());
        open_seeded(&state, dir.path(), None).await.expect("open");

        let authority = state.host_authority().expect("attached authority");
        let runtime = authority.runtime();
        assert_eq!(
            runtime.agent_config().max_sessions,
            7,
            "the Host slot holds the runtime this open started with the admitted document"
        );
        assert_eq!(
            runtime
                .provider_catalog()
                .await
                .expect("catalog")
                .entries
                .len(),
            expected.len(),
            "the admitted pinned-root catalog survives adoption unchanged"
        );
        assert!(
            runtime.health().await.expect("health").running,
            "the adopted runtime is the started one"
        );

        let first = close_core(state.clone()).await;
        assert_eq!(first.state, CoreCloseReportState::Closed, "{first:?}");
        assert!(first.cleanup_confirmed, "{first:?}");
        assert!(
            state.host_authority().is_none(),
            "a confirmed close releases the Host authority slot"
        );
        let health = runtime.health().await.expect("health");
        assert_eq!(
            health.active_sessions, 0,
            "the ONE adopted runtime was settled"
        );
        assert!(
            !health.running,
            "shutdown latches the adopted runtime as not running"
        );
        let second = close_core(state.clone()).await;
        assert_eq!(second.state, CoreCloseReportState::Closed, "{second:?}");
        assert!(second.cleanup_confirmed);
    }

    #[tokio::test]
    async fn native_actor_owner_failed_attach_rolls_back_to_closed() {
        use crate::cleanup_registry;
        use crate::env_state::EnvLifecyclePhase;
        use crate::wire_fixture::seed_wire_home;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());

        set_force_attach_failure(true);
        let failed = open_seeded(&state, dir.path(), None).await;
        set_force_attach_failure(false);
        assert!(failed.is_err(), "a failed attach fails the open");
        assert_eq!(state.lifecycle_phase(), EnvLifecyclePhase::Closed);
        assert!(
            !state.owner_slots_present(),
            "the rollback retains no owner: {failed:?}"
        );
        assert!(
            !state.is_interrupted(),
            "a rollback whose settlement confirmed is not interrupted"
        );
        assert_eq!(
            cleanup_registry::registry_snapshot().0,
            0,
            "the rolled-back manager leaves no tracked LocalSet thread"
        );

        open_seeded(&state, dir.path(), None)
            .await
            .expect("reopen after a rolled-back attach");
        assert!(state.host_authority().is_some());
        let closed = close_core(state.clone()).await;
        assert_eq!(closed.state, CoreCloseReportState::Closed, "{closed:?}");
        assert!(closed.cleanup_confirmed);
    }

    #[tokio::test]
    async fn native_actor_owner_close_settles_actor_and_provider_only_owners() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::provider_call::ProviderCallMethod;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        let js = Arc::new(RecordingJsPort::default());
        open_seeded(&state, dir.path(), Some(js.clone()))
            .await
            .expect("open");
        let authority = state.host_authority().expect("authority");
        let runtime = authority.runtime();
        let principal = state
            .journal_core()
            .expect("core")
            .active_principal()
            .await
            .expect("principal");

        state.record_js_session("sess-js".to_string(), "mock-acp".to_string());
        state.record_js_session_operation("sess-js", "op-js".to_string());
        assert_eq!(state.js_session_ids(), vec!["sess-js".to_string()]);

        let report = close_core(state.clone()).await;
        assert_eq!(report.state, CoreCloseReportState::Closed, "{report:?}");
        assert!(report.cleanup_confirmed, "{report:?}");

        let calls = js.calls();
        assert!(
            calls.contains(&ProviderCallMethod::Cancel),
            "the live JS operation was cancelled: {calls:?}"
        );
        assert!(
            calls.contains(&ProviderCallMethod::Shutdown),
            "the JS-owned child was released: {calls:?}"
        );
        assert!(
            state.js_session_ids().is_empty(),
            "a confirmed close forgets the released JS session"
        );
        assert!(
            state.provider_port.lock().expect("port").is_none(),
            "the provider-only owner is released"
        );

        assert!(
            state.host_authority().is_none(),
            "the Actor authority is released"
        );
        let health = runtime.health().await.expect("health");
        assert_eq!(health.active_sessions, 0, "the Actor runtime is settled");
        assert!(
            !health.running,
            "shutdown latches the Actor runtime as not running"
        );
        let refused = authority
            .character_operation(
                &principal,
                "00000000-0000-0000-0000-0000000000aa".to_string(),
            )
            .await;
        assert!(
            matches!(refused, Err(nexus_core::CoreError::Closing)),
            "a closed authority refuses Actor reads: {refused:?}"
        );
    }

    #[tokio::test]
    async fn native_actor_owner_timed_out_close_retains_then_retries() {
        use crate::wire_fixture::seed_wire_home;
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        set_force_close_budget_ms(300);
        set_force_cleanup_delay_ms(10_000);
        open_seeded(&state, dir.path(), None).await.expect("open");
        let runtime = state.host_authority().expect("authority").runtime();

        let timed_out = close_core(state.clone()).await;
        assert_eq!(
            timed_out.state,
            CoreCloseReportState::Interrupted,
            "{timed_out:?}"
        );
        assert!(!timed_out.cleanup_confirmed);
        assert!(
            state.host_authority().is_some(),
            "an expired close retains the WHOLE authority, never a bare manager"
        );
        assert!(
            state.core.lock().expect("core mutex poisoned").is_some(),
            "and the existing core owner with it"
        );
        assert!(
            state.host_authority().is_some(),
            "the retained authority keeps its runtime alive"
        );

        set_force_cleanup_delay_ms(0);
        set_force_close_budget_ms(0);
        let settled = close_core(state.clone()).await;
        assert_eq!(settled.state, CoreCloseReportState::Closed, "{settled:?}");
        assert!(settled.cleanup_confirmed);
        assert!(!state.owner_slots_present());
        let health = runtime.health().await.expect("health");
        assert_eq!(health.active_sessions, 0);
        assert!(
            !health.running,
            "the settled retry runtime is latched not running"
        );
    }

    /// The environment-finalizer path settles the attached authority and —
    /// the dead-environment rule — never invokes a JS callback.
    #[test]
    fn native_actor_owner_finalizer_settles_without_invoking_js() {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(bounded_native_finalize_body());
    }

    /// Async body of the bounded-finalize dead-environment test.
    async fn bounded_native_finalize_body() {
        use crate::wire_fixture::seed_wire_home;
        use tempfile::tempdir;

        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        let js = Arc::new(RecordingJsPort::default());
        open_seeded(&state, dir.path(), Some(js.clone()))
            .await
            .expect("open");

        let finalize_state = state.clone();
        tokio::task::spawn_blocking(move || {
            EnvState::run_bounded_native_finalize(finalize_state);
        })
        .await
        .expect("finalize call");

        let settle_deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < settle_deadline && state.host_authority().is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        assert!(
            js.calls().is_empty(),
            "dead-environment cleanup must never invoke a JS callback: {:?}",
            js.calls()
        );
        assert!(
            state.host_authority().is_none(),
            "the finalize settles the ATTACHED authority"
        );
        assert!(
            state.core.lock().expect("core mutex poisoned").is_none(),
            "the finalize settles the core owner"
        );
        assert!(
            state.settled_close.lock().await.is_none(),
            "the native finalize does not publish a JS settled-close report"
        );
    }

    #[test]
    fn bounded_native_finalize_completes_within_absolute_budget() {
        use crate::env_state::FINALIZE_BUDGET;
        use std::time::Instant;

        let state = Arc::new(EnvState::new());
        let started = Instant::now();
        state.tombstone_env();
        EnvState::run_bounded_native_finalize(state);
        let elapsed = started.elapsed();
        assert!(
            elapsed <= FINALIZE_BUDGET + Duration::from_millis(500),
            "native finalize must respect the absolute 5s budget, got {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn no_js_open_composes_the_runtime_backed_provider_port() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::provider_call::ProviderCallMethod;
        use nexus_contracts::{CoreErrorCode, ProviderCall};
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let state = Arc::new(EnvState::new());
        open_seeded(&state, dir.path(), None)
            .await
            .expect("open without JS callbacks");
        let port = state
            .provider_port
            .lock()
            .expect("port")
            .clone()
            .expect("the no-JS open installs a provider port");

        let mut probe_payload = serde_json::Map::new();
        probe_payload.insert(
            "provider_id".into(),
            serde_json::Value::String("missing-provider".into()),
        );
        let err = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Probe,
                operation_id: None,
                payload: probe_payload,
                request_id: "r-probe".to_string(),
                session_id: None,
            })
            .await
            .expect_err("an unknown provider is NotFound, not not_supported");
        assert_eq!(err.code, CoreErrorCode::NotFound);
        assert_eq!(err.http_status, Some(404));
        assert_eq!(err.message, "provider missing-provider not registered");

        let err = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload: serde_json::Map::new(),
                request_id: "r-execute".to_string(),
                session_id: None,
            })
            .await
            .expect_err("execute without a session id is invalid input");
        assert_eq!(err.code, CoreErrorCode::InvalidInput);
        assert_eq!(err.http_status, Some(400));

        let err = port
            .next("op-missing".to_string(), 16, 4096)
            .await
            .expect_err("unknown operation is NotFound");
        assert_eq!(err.code, CoreErrorCode::NotFound);
        assert_eq!(err.http_status, Some(404));

        let closed = close_core(state).await;
        assert_eq!(closed.state, CoreCloseReportState::Closed);
        assert!(closed.cleanup_confirmed);
    }

    struct FixedHostRuntime {
        config: AgentHostConfig,
        catalog: nexus_core::host::discovery::ProviderCatalog,
        sessions: std::sync::Mutex<Vec<nexus_core::host::types::HostSession>>,
    }

    #[async_trait::async_trait]
    impl HostRuntime for FixedHostRuntime {
        async fn create_session(
            &self,
            request: nexus_core::host::types::CreateSessionRequest,
        ) -> nexus_core::host::types::HostResult<nexus_core::host::types::HostSession> {
            let session = nexus_core::host::types::HostSession {
                id: nexus_core::host::types::HostSessionId::new(),
                provider_id: request.provider_id,
                state: nexus_core::host::types::SessionState::Ready,
                created_at: Default::default(),
                active_op_id: None,
                active_op_ids: Vec::new(),
                negotiated_capabilities: nexus_core::host::types::CapabilityDescriptor::acp_full(),
                owner: request.owner,
                process_identity: None,
            };
            self.sessions
                .lock()
                .expect("sessions")
                .push(session.clone());
            Ok(session)
        }

        async fn exec(
            &self,
            session_id: nexus_core::host::types::HostSessionId,
            op: nexus_core::host::types::HostOperation,
        ) -> nexus_core::host::types::HostResult<nexus_core::host::types::HostEventStream> {
            let op_id = match &op {
                nexus_core::host::types::HostOperation::Prompt { op_id, .. }
                | nexus_core::host::types::HostOperation::SetModel { op_id, .. } => op_id.clone(),
                nexus_core::host::types::HostOperation::SetMode { .. } => {
                    nexus_core::host::types::HostOperationId::new()
                }
            };
            let events = vec![
                Ok(nexus_core::host::types::HostEvent::MessageDelta(
                    nexus_core::host::types::TextDeltaEvent {
                        session_id: session_id.to_string(),
                        op_id: op_id.to_string(),
                        text: "transformed:probe".to_string(),
                    },
                )),
                Ok(nexus_core::host::types::HostEvent::OpFinished(
                    nexus_core::host::types::OperationFinishedEvent {
                        session_id: session_id.to_string(),
                        op_id: op_id.to_string(),
                        reason: nexus_core::host::types::FinishReason::EndTurn,
                    },
                )),
            ];
            Ok(Box::pin(futures_util::stream::iter(events)))
        }

        async fn cancel(
            &self,
            _op_id: nexus_core::host::types::HostOperationId,
        ) -> nexus_core::host::types::HostResult<()> {
            Ok(())
        }

        async fn health(
            &self,
        ) -> nexus_core::host::types::HostResult<nexus_core::host::types::HostHealth> {
            Ok(nexus_core::host::types::HostHealth {
                running: true,
                active_sessions: 0,
                active_operations: 0,
            })
        }

        async fn shutdown(&self) -> nexus_core::host::types::HostResult<()> {
            Ok(())
        }

        async fn shutdown_session(
            &self,
            _session_id: nexus_core::host::types::HostSessionId,
        ) -> nexus_core::host::types::HostResult<()> {
            Ok(())
        }

        async fn list_sessions(
            &self,
        ) -> nexus_core::host::types::HostResult<Vec<nexus_core::host::types::HostSession>>
        {
            Ok(self.sessions.lock().expect("sessions").clone())
        }

        async fn provider_catalog(
            &self,
        ) -> nexus_core::host::types::HostResult<nexus_core::host::discovery::ProviderCatalog>
        {
            Ok(self.catalog.clone())
        }

        async fn probe_provider(
            &self,
            provider_id: nexus_core::host::types::ProviderId,
            _request: nexus_core::host::types::ProbeRequest,
        ) -> nexus_core::host::types::HostResult<nexus_core::host::types::ProviderHealth> {
            self.catalog
                .find(&provider_id)
                .map(|entry| entry.health.clone())
                .ok_or_else(|| {
                    HostError::provider_unavailable(provider_id, "provider not registered")
                })
        }

        fn subscribe_events(
            &self,
            _session_id: nexus_core::host::types::HostSessionId,
        ) -> tokio::sync::broadcast::Receiver<nexus_contracts::ProviderHostEvent> {
            tokio::sync::broadcast::channel(1).0.subscribe()
        }

        fn agent_config(&self) -> AgentHostConfig {
            self.config.clone()
        }
    }

    async fn provider_ready_for_catalog(available: bool) -> bool {
        use crate::wire_fixture::seed_wire_home;
        use nexus_core::host::discovery::ProviderCatalog;
        use nexus_core::host::types::{
            CapabilityDescriptor, DiscoverySource, LaunchStrategy, ProtocolKind,
            ProviderCatalogEntry, ProviderConfig, ProviderHealth, ProviderId, TrustLevel,
        };
        use nexus_core::{CoreAccess, CoreOpenOptions, CoreService};
        use tempfile::tempdir;

        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let core = Arc::new(
            CoreService::open(CoreOpenOptions {
                user_home: dir.path().to_path_buf(),
                access: CoreAccess::EngineOwner,
                memory: None,
            })
            .await
            .expect("open core"),
        );
        let provider_id = ProviderId::new("mock-acp");
        let config = AgentHostConfig {
            providers: vec![ProviderConfig {
                id: "mock-acp".to_string(),
                protocol: "acp".to_string(),
                command: Some("/bin/true".to_string()),
                args: Vec::new(),
                env: std::collections::HashMap::new(),
                enabled: true,
            }],
            ..AgentHostConfig::default()
        };
        let catalog = ProviderCatalog {
            entries: vec![ProviderCatalogEntry {
                provider_id: provider_id.clone(),
                display_name: "mock-acp".to_string(),
                protocol_kind: ProtocolKind::Acp,
                launch: LaunchStrategy::Acp {
                    command: "/bin/true".to_string(),
                    args: Vec::new(),
                    env: std::collections::HashMap::new(),
                },
                source: DiscoverySource::Config,
                trust: TrustLevel::Explicit,
                capabilities: CapabilityDescriptor::acp_full(),
                health: ProviderHealth {
                    provider_id,
                    available,
                    latency_ms: None,
                    message: None,
                },
            }],
        };
        let runtime = Arc::new(FixedHostRuntime {
            config,
            catalog,
            sessions: std::sync::Mutex::new(Vec::new()),
        });
        let slot = HostRuntimeSlot::new(runtime);
        let port: Arc<dyn ProviderPort> = Arc::new(HostProviderPort::new(slot.clone()));
        let handle = Arc::new(core.attach_host_slot(slot, port.clone()).expect("attach"));
        let state = Arc::new(EnvState::new());
        *state.core.lock().expect("core") = Some(core.clone());
        *state.host.lock().expect("host") = Some(handle);
        *state.provider_port.lock().expect("port") = Some(port);
        let native = crate::NativeCore {
            inner: state.clone(),
        };
        let buffer = native
            .start_execution_owner()
            .await
            .expect("start execution owner");
        let value: serde_json::Value =
            serde_json::from_slice(buffer.as_ref()).expect("owner facts");
        let ready = value
            .get("provider_ready")
            .and_then(serde_json::Value::as_bool)
            .expect("provider_ready bool");
        let _ = close_core(state.clone()).await;
        ready
    }

    #[tokio::test]
    async fn start_execution_owner_reports_provider_ready_from_catalog_health() {
        let _seams = forcing::seam_lock::acquire().await;
        assert!(
            provider_ready_for_catalog(true).await,
            "a selected provider whose catalog health is available is ready"
        );
        assert!(
            !provider_ready_for_catalog(false).await,
            "a selected provider whose catalog health is unavailable is not ready"
        );
    }

    #[tokio::test]
    async fn no_js_provider_port_launch_execute_next_streams_text_and_terminal() {
        use crate::wire_fixture::seed_wire_home;
        use nexus_contracts::generated::core::provider_event_batch::{
            NexusProviderHostEvent, ProviderEventBatchEventsItemOpFinishedReason,
        };
        use nexus_contracts::provider_call::ProviderCallMethod;
        use nexus_contracts::ProviderCall;
        use nexus_core::host::discovery::ProviderCatalog;
        use nexus_core::host::types::{
            CapabilityDescriptor, DiscoverySource, HostContentBlock, HostOperation,
            HostOperationId, LaunchStrategy, ProtocolKind, ProviderConfig, ProviderHealth,
            ProviderId, TrustLevel,
        };
        use tempfile::tempdir;

        let _seams = forcing::seam_lock::acquire().await;
        let dir = tempdir().expect("tempdir");
        seed_wire_home(dir.path()).await;
        let core = Arc::new(
            CoreService::open(CoreOpenOptions {
                user_home: dir.path().to_path_buf(),
                access: CoreAccess::EngineOwner,
                memory: None,
            })
            .await
            .expect("open core"),
        );
        let provider_id = ProviderId::new("mock-acp");
        let config = AgentHostConfig {
            providers: vec![ProviderConfig {
                id: "mock-acp".to_string(),
                protocol: "acp".to_string(),
                command: Some("/bin/true".to_string()),
                args: Vec::new(),
                env: std::collections::HashMap::new(),
                enabled: true,
            }],
            ..AgentHostConfig::default()
        };
        let catalog = ProviderCatalog {
            entries: vec![ProviderCatalogEntry {
                provider_id: provider_id.clone(),
                display_name: "mock-acp".to_string(),
                protocol_kind: ProtocolKind::Acp,
                launch: LaunchStrategy::Acp {
                    command: "/bin/true".to_string(),
                    args: Vec::new(),
                    env: std::collections::HashMap::new(),
                },
                source: DiscoverySource::Config,
                trust: TrustLevel::Explicit,
                capabilities: CapabilityDescriptor::acp_full(),
                health: ProviderHealth {
                    provider_id,
                    available: true,
                    latency_ms: None,
                    message: None,
                },
            }],
        };
        let runtime = Arc::new(FixedHostRuntime {
            config,
            catalog,
            sessions: std::sync::Mutex::new(Vec::new()),
        });
        let slot = HostRuntimeSlot::new(runtime);
        let port: Arc<dyn ProviderPort> = Arc::new(HostProviderPort::new(slot.clone()));
        let handle = Arc::new(core.attach_host_slot(slot, port.clone()).expect("attach"));
        let state = Arc::new(EnvState::new());
        *state.core.lock().expect("core") = Some(core.clone());
        *state.host.lock().expect("host") = Some(handle);
        *state.provider_port.lock().expect("port") = Some(port.clone());

        let mut launch_payload = serde_json::Map::new();
        launch_payload.insert(
            "provider_id".into(),
            serde_json::Value::String("mock-acp".into()),
        );
        launch_payload.insert(
            "cwd".into(),
            serde_json::Value::String(dir.path().to_string_lossy().into_owned()),
        );
        launch_payload.insert("mcp_servers".into(), serde_json::Value::Array(Vec::new()));
        launch_payload.insert(
            "owner".into(),
            serde_json::to_value(SessionOwner {
                creator_id: "ctr_test".into(),
                workspace_root: dir.path().to_path_buf(),
                orchestration_run_id: None,
            })
            .expect("owner"),
        );
        let launch = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Launch,
                operation_id: None,
                payload: launch_payload,
                request_id: "r-launch".to_string(),
                session_id: None,
            })
            .await
            .expect("launch succeeds");
        assert!(launch.ok);
        let session_id = launch.session_id.expect("launch returns session id");

        let op_id = HostOperationId::new();
        let op_str = op_id.to_string();
        let payload = serde_json::to_value(HostOperation::Prompt {
            op_id: op_id.clone(),
            content: vec![HostContentBlock::Text {
                text: "probe".to_string(),
            }],
            permission_scope: None,
        })
        .expect("prompt payload")
        .as_object()
        .expect("payload object")
        .clone();
        let execute = port
            .call(ProviderCall {
                deadline_ms: 1_000,
                method: ProviderCallMethod::Execute,
                operation_id: None,
                payload,
                request_id: "r-execute".to_string(),
                session_id: Some(session_id.clone()),
            })
            .await
            .expect("execute succeeds");
        assert!(execute.ok);
        assert_eq!(execute.session_id.as_deref(), Some(session_id.as_str()));
        assert_eq!(execute.operation_id.as_deref(), Some(op_str.as_str()));

        let batch = port
            .next(op_str.clone(), 16, 4096)
            .await
            .expect("next streams the operation events");
        assert!(!batch.has_more);
        assert_eq!(batch.events.len(), 2);
        assert!(matches!(
            &batch.events[0],
            NexusProviderHostEvent::MessageDelta { text, op_id, .. }
                if text == "transformed:probe" && op_id == &op_str
        ));
        assert!(matches!(
            &batch.events[1],
            NexusProviderHostEvent::OpFinished { reason, op_id, .. }
                if *reason == ProviderEventBatchEventsItemOpFinishedReason::EndTurn
                    && op_id == &op_str
        ));
        assert_eq!(
            batch
                .events
                .iter()
                .filter(|event| matches!(
                    event,
                    NexusProviderHostEvent::OpFinished { .. }
                        | NexusProviderHostEvent::OpFailed { .. }
                ))
                .count(),
            1,
            "exactly one terminal event"
        );

        let _ = close_core(state.clone()).await;
    }
}
