//! Generic POSIX process-probe, signal and cleanup-guard machinery for
//! integration tests that must observe or reap real child processes.
//!
//! Every probe is deadline-bounded, waits for its owned process group to
//! quiesce before reading output, and every destructor-reachable helper is
//! panic-free, so cleanup still escalates to KILL while unwinding. The
//! serial lock is platform-independent: a binary's provider-owned children
//! are just as ambiguous on Windows as on Unix.

#[cfg(unix)]
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::process::Child;
#[cfg(unix)]
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
#[cfg(unix)]
use std::time::{Duration, Instant};

/// Serialize every test in this binary that inspects the process table:
/// all tests share ONE test process, so provider-owned children of
/// concurrently running tests are indistinguishable by parent pid. The
/// lock makes reaping/token evidence unambiguous. Poison-tolerant:
/// a panicked test never blocks the rest.
static REAL_RUNTIME_SERIAL: Mutex<()> = Mutex::new(());

pub fn serial_real_runtime() -> MutexGuard<'static, ()> {
    REAL_RUNTIME_SERIAL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Bounded window for a spawned token-bearing process to become observable
/// (the fork→exec interval leaves the pid alive but argv token-free) and for
/// its post-kill exit to be observed.
#[cfg(unix)]
pub const LIVE_TOKEN_WAIT: Duration = Duration::from_secs(5);

/// Process-table poll interval while waiting for a live token transition.
#[cfg(unix)]
pub const PROCESS_POLL: Duration = Duration::from_millis(50);

/// Per-probe deadline for every process-table read. A `ps` that stalls must
/// become a probe failure so cleanup still escalates to KILL instead of
/// blocking teardown while it waits for the external command.
#[cfg(unix)]
pub const PROBE_DEADLINE: Duration = Duration::from_secs(5);

/// Absolute, PATH-independent process-table tool used to decide whether a
/// probe group is quiescent. A PATH-resolved `ps` may BE the wrapper under
/// test, so quiescence must never depend on it: `/bin/ps` is the trusted
/// OS binary whose only job is to observe the group.
#[cfg(unix)]
pub const GROUP_SCAN_TOOL: &str = "/bin/ps";

/// Whether the child `pid` has exited, WITHOUT reaping it (`WNOWAIT`). The
/// zombie keeps its pid and process group reserved, so a later group signal
/// cannot reach a recycled group. `None` when the wait itself failed.
#[cfg(unix)]
fn exited_without_reaping(pid: i32) -> Option<bool> {
    let pid = rustix::process::Pid::from_raw(pid)?;
    let options = rustix::process::WaitIdOptions::NOHANG
        | rustix::process::WaitIdOptions::EXITED
        | rustix::process::WaitIdOptions::NOWAIT;
    match rustix::process::waitid(rustix::process::WaitId::Pid(pid), options) {
        Ok(None) => Some(false),
        Ok(Some(_)) => Some(true),
        Err(_) => None,
    }
}

/// The probe's process group, owned by the leader `Child`. Its stdio goes to
/// files, not pipes: a PATH-resolved `ps` wrapper can fork a helper that
/// inherits the descriptors and outlive the leader, so output collection must
/// never wait for a writer to close its end.
#[cfg(unix)]
struct OwnedProbe {
    child: Child,
    pgid: i32,
    status: Option<ExitStatus>,
    reaped: bool,
}

#[cfg(unix)]
impl OwnedProbe {
    /// Whether the leader has exited, WITHOUT reaping it: `WNOWAIT` leaves the
    /// leader a zombie, so its pgid stays reserved until the group KILL below
    /// has been sent. `None` when the wait itself failed.
    fn exited(&self) -> Option<bool> {
        exited_without_reaping(self.pgid)
    }

    /// Reap the leader once its group has provably quiesced, so every writer
    /// of the output files has finished. Never called before
    /// [`wait_for_group_quiescence`] succeeds. `None` when the reap failed.
    fn finish(&mut self) -> Option<ExitStatus> {
        let status = self.child.wait().ok()?;
        self.status = Some(status);
        self.reaped = true;
        Some(status)
    }

    /// SIGKILL the whole probe group, then reap the leader exactly once.
    /// Only timeout, wait-error and panic paths use this. Never panics:
    /// `Drop` may call it while unwinding.
    fn terminate(&mut self) {
        if self.reaped {
            return;
        }
        signal_group(self.pgid, rustix::process::Signal::KILL);
        self.status = self.child.wait().ok();
        self.reaped = true;
    }
}

#[cfg(unix)]
impl Drop for OwnedProbe {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Run the trusted [`GROUP_SCAN_TOOL`] with `args` under the same owner/reap
/// contract as [`bounded_probe`]. Never PATH-resolved: a PATH `ps` may be
/// the wrapper under test, so liveness must not depend on it.
#[cfg(unix)]
fn bounded_ps(args: &[&str]) -> Option<Output> {
    bounded_probe(GROUP_SCAN_TOOL, args)
}

/// Column layout of a requested full process table. A full table is
/// all-or-nothing evidence: every row must match the requested format, so a
/// table that is empty, malformed or of another shape fails the probe instead
/// of being read as "no matching process".
#[cfg(unix)]
#[derive(Clone, Copy)]
pub enum TableShape {
    /// `-eo pid=,stat=,args=` — numeric pid, real `ps` state, then args. The
    /// args column may be empty, so a row needs only the two mandatory fields.
    PidStatArgs,
    /// `-eo pid=,ppid=,stat=,args=` — numeric pid and parent pid, real state.
    PidPpidStatArgs,
    /// `-eo pgid=,stat=` — exactly the two requested columns.
    GroupStat,
}

/// [`bounded_ps`] for a FULL process table: a zero-exit probe whose stdout
/// carries no row, or any row that does not match `shape`, proves nothing
/// about the system, so it fails closed (`None`) instead of reading as an
/// empty table. Public so the regressions can drive a command that exits
/// successfully without printing a usable table.
#[cfg(unix)]
pub fn bounded_table_probe(program: &str, args: &[&str], shape: TableShape) -> Option<Output> {
    table_probe(program, args, Instant::now() + PROBE_DEADLINE, true, shape)
}

/// Run `program` with `args`, bounded by [`PROBE_DEADLINE`].
///
/// The leader is reaped only after the whole owned group has stopped
/// writing: a wrapper helper inherits the output files, so reading on leader
/// exit would accept a partial snapshot as a successful observation. A group
/// that does not quiesce by the deadline is killed and the probe returns
/// `None`, never a truncated success. An exited leader's nonzero status is
/// preserved (after quiescence) for the caller to judge.
#[cfg(unix)]
pub fn bounded_probe(program: &str, args: &[&str]) -> Option<Output> {
    let deadline = Instant::now() + PROBE_DEADLINE;
    run_probe(program, args, deadline, true)
}

/// [`bounded_probe`] body under ONE absolute `deadline`, shared by the owner
/// wait and the quiescence wait (the group scans reuse it, so no scan can
/// extend the caller's budget). `wait_for_group` is `false` only for the
/// trusted group scanner itself: it must not wait on a group of its own,
/// which would recurse into a scan of its own scan.
#[cfg(unix)]
fn run_probe(
    program: &str,
    args: &[&str],
    deadline: Instant,
    wait_for_group: bool,
) -> Option<Output> {
    let dir = tempfile::tempdir().ok()?;
    let stdout_path = dir.path().join("stdout");
    let stderr_path = dir.path().join("stderr");
    let stdout_file = std::fs::File::create(&stdout_path).ok()?;
    let stderr_file = std::fs::File::create(&stderr_path).ok()?;
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .process_group(0)
        .spawn()
        .ok()?;
    let mut probe = OwnedProbe {
        pgid: i32::try_from(child.id()).expect("probe pid fits i32"),
        child,
        status: None,
        reaped: false,
    };
    let exited = loop {
        match probe.exited() {
            Some(true) => break true,
            Some(false) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => break false,
        }
    };
    if !exited {
        probe.terminate();
        return None;
    }
    if wait_for_group && !wait_for_group_quiescence(probe.pgid, deadline) {
        probe.terminate();
        return None;
    }
    let Some(status) = probe.finish() else {
        probe.terminate();
        return None;
    };
    Some(Output {
        status,
        stdout: std::fs::read(&stdout_path).ok()?,
        stderr: std::fs::read(&stderr_path).ok()?,
    })
}

/// [`run_probe`] that additionally rejects a successful run whose rows do not
/// ALL match `shape` or that has no row: absence may only be derived from a
/// complete observation, never from an empty, malformed or mixed one.
#[cfg(unix)]
fn table_probe(
    program: &str,
    args: &[&str],
    deadline: Instant,
    wait_for_group: bool,
    shape: TableShape,
) -> Option<Output> {
    let out = run_probe(program, args, deadline, wait_for_group)?;
    (out.status.success() && table_has_rows(&out.stdout, shape)).then_some(out)
}

/// Best-effort stderr note for destructor-reachable paths: a failed write
/// must not panic before the owed cleanup (KILL) runs.
#[cfg(unix)]
fn cleanup_note(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

/// Whether a process with `pid` currently exists and is not a zombie. A
/// zombie keeps `ps -p` succeeding until its parent reaps it, so state must
/// be parsed: counting `Z` as alive turns a reaping delay into a timeout.
#[cfg(unix)]
pub fn pid_alive(pid: i32) -> bool {
    let out = bounded_ps(&["-p", &pid.to_string(), "-o", "stat="]).expect("ps process state");
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// Whether a `ps -eo pid=,stat=,args=` line carries `token` as an EXACT argv
/// field. Substring matching would also accept another test invocation whose
/// runner pid has this one as a decimal prefix (`...-123` vs `...-1234`).
#[cfg(unix)]
fn line_carries_token(line: &str, token: &str) -> bool {
    line.split_whitespace().any(|field| field == token)
}

/// Real `ps` state codes and suffixes across macOS and Linux. `?` is the
/// code macOS prints when a state cannot be read; anything else
/// (`not-a-state`) is not a state column.
#[cfg(unix)]
const PS_STATE_CODES: &str = "DIRSTtUWXZP?";
#[cfg(unix)]
const PS_STATE_FLAGS: &str = "<>AELNSslVWX+";

/// Whether `stat` is a real `ps` state column: one state code plus optional
/// flag suffixes.
#[cfg(unix)]
fn ps_stat_is_valid(stat: &str) -> bool {
    let mut chars = stat.chars();
    chars
        .next()
        .is_some_and(|state| PS_STATE_CODES.contains(state))
        && chars.all(|flag| PS_STATE_FLAGS.contains(flag))
}

/// Whether EVERY row of a full process-table snapshot matches `shape`, with at
/// least one row. A zero-exit probe with zero rows, a malformed row, or a row
/// of another requested shape proves nothing about the system, so absence must
/// never be derived from it.
#[cfg(unix)]
fn table_has_rows(stdout: &[u8], shape: TableShape) -> bool {
    let text = String::from_utf8_lossy(stdout);
    let numeric = match shape {
        TableShape::PidStatArgs | TableShape::GroupStat => 1,
        TableShape::PidPpidStatArgs => 2,
    };
    let mut any = false;
    for line in text.lines() {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        let width_ok = match shape {
            TableShape::GroupStat => fields.len() == numeric + 1,
            TableShape::PidStatArgs | TableShape::PidPpidStatArgs => fields.len() > numeric,
        };
        if !width_ok
            || fields[..numeric]
                .iter()
                .any(|field| field.parse::<i32>().is_err())
            || !ps_stat_is_valid(fields[numeric])
        {
            return false;
        }
        any = true;
    }
    any
}

/// Process-table lines (`pid stat args`) whose command line carries `token`,
/// zombies included: diagnostics must distinguish an already-dead unreaped
/// process from a live token-bearing survivor. `None` when the probe itself
/// failed (spawn error, nonzero `ps` exit, or missed deadline) so cleanup
/// paths can skip without panicking.
#[cfg(unix)]
pub fn try_token_process_lines(token: &str) -> Option<Vec<String>> {
    let out = bounded_table_probe(
        GROUP_SCAN_TOOL,
        &["-eo", "pid=,stat=,args="],
        TableShape::PidStatArgs,
    )?;
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line_carries_token(line, token))
            .map(str::to_string)
            .collect(),
    )
}

/// Loud `try_token_process_lines` for assertion paths: a process-table probe
/// that cannot answer must fail the proof, never be read as "absent".
#[cfg(unix)]
pub fn token_process_lines(token: &str) -> Vec<String> {
    try_token_process_lines(token).expect("ps process scan")
}

/// Whether a `ps -eo pid=,stat=,args=` line belongs to a zombie.
#[cfg(unix)]
fn is_zombie_line(line: &str) -> bool {
    line.split_whitespace()
        .nth(1)
        .is_some_and(|stat| stat.starts_with('Z'))
}

/// Whether any LIVE process command line carries the unique hostile token.
/// A zombie (`stat` starting with `Z`) is already dead: on macOS its argv is
/// replaced by `<defunct>`, and it can never run again on any host.
#[cfg(unix)]
pub fn hostile_token_alive(token: &str) -> bool {
    !live_token_pids(token).is_empty()
}

/// Pids of the live (non-zombie) processes whose command line carries
/// `token`. `None` when the probe itself failed; callers that must not panic
/// (cleanup) log and skip, assertion paths use [`live_token_pids`].
#[cfg(unix)]
pub fn try_live_token_pids(token: &str) -> Option<Vec<i32>> {
    try_token_process_lines(token).map(|lines| {
        lines
            .iter()
            .filter(|line| !is_zombie_line(line))
            .filter_map(|line| line.split_whitespace().next()?.parse().ok())
            .collect()
    })
}

/// Loud [`try_live_token_pids`] for assertion paths.
#[cfg(unix)]
pub fn live_token_pids(token: &str) -> Vec<i32> {
    try_live_token_pids(token).expect("ps process scan")
}

/// Boundedly wait until `pid` is itself observed as a live process carrying
/// `token` after spawn (the fork→exec interval leaves the pid alive but argv
/// token-free). Appearance is tied to the recorded marker PID: another
/// process carrying the token cannot satisfy it. Returns the observed elapsed
/// time; a timeout fails with the full token-bearing process-table snapshot
/// (zombies included) as diagnostics.
#[cfg(unix)]
pub fn wait_for_live_token_appear(token: &str, pid: i32, timeout: Duration) -> Duration {
    let started = Instant::now();
    loop {
        if live_token_pids(token).contains(&pid) {
            return started.elapsed();
        }
        assert!(
            started.elapsed() < timeout,
            "pid {pid} was not observed as a live process carrying token {token:?} within {timeout:?}; process-table snapshot: {:#?}",
            token_process_lines(token)
        );
        std::thread::sleep(PROCESS_POLL);
    }
}

/// Boundedly wait for the live token-bearing process to be gone. A live
/// survivor after the whole bounded window is a hard failure (never
/// sleep-only success); zombies do not count because they are already dead.
#[cfg(unix)]
pub fn wait_for_live_token_absence(token: &str, timeout: Duration) {
    let started = Instant::now();
    loop {
        if !hostile_token_alive(token) {
            return;
        }
        assert!(
            started.elapsed() < timeout,
            "no live process may carry token {token:?} after cleanup; survivors: {:#?}",
            token_process_lines(token)
        );
        std::thread::sleep(PROCESS_POLL);
    }
}

/// RAII guard for a directly spawned child: kill + wait on every early exit;
/// disarmed only after the child is confirmed exited.
pub struct ChildGuard(Option<Child>);

impl ChildGuard {
    pub const fn new(child: Child) -> Self {
        Self(Some(child))
    }

    pub const fn child(&mut self) -> &mut Child {
        self.0.as_mut().expect("child guard armed")
    }

    pub fn disarm(mut self) {
        self.0.take();
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// TERM then KILL a recorded pid, bounded (5 s per phase), and report whether
/// it is confirmed gone.
#[cfg(unix)]
pub fn kill_and_reap(pid: i32) -> bool {
    signal_pid(pid, rustix::process::Signal::TERM);
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(PROCESS_POLL);
    }
    if pid_alive(pid) {
        signal_pid(pid, rustix::process::Signal::KILL);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) && Instant::now() < deadline {
        std::thread::sleep(PROCESS_POLL);
    }
    !pid_alive(pid)
}

/// Signal one pid; never panics (`Drop` calls it while unwinding).
#[cfg(unix)]
pub fn signal_pid(pid: i32, signal: rustix::process::Signal) {
    if let Some(pid) = rustix::process::Pid::from_raw(pid) {
        let _ = rustix::process::kill_process(pid, signal);
    }
}

/// Signal the whole process group led by `pgid`; an already-empty group is
/// ignored. Never panics: `Drop` calls it while unwinding.
#[cfg(unix)]
pub fn signal_group(pgid: i32, signal: rustix::process::Signal) {
    if let Some(pid) = rustix::process::Pid::from_raw(pgid) {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}

/// Whether any LIVE (non-zombie) process remains in process group `pgid`,
/// read through the trusted [`GROUP_SCAN_TOOL`] within the caller's absolute
/// `deadline`. The scan runs as a leaf probe: it never waits for its own
/// group, so a group scan cannot recurse into itself. `None` means the scan
/// failed; cleanup must treat the group as possibly live and escalate, never
/// panic while unwinding.
#[cfg(unix)]
fn live_process_group(pgid: i32, deadline: Instant) -> Option<bool> {
    let out = match table_probe(
        GROUP_SCAN_TOOL,
        &["-eo", "pgid=,stat="],
        deadline,
        false,
        TableShape::GroupStat,
    ) {
        Some(out) => out,
        None if Instant::now() >= deadline => return None,
        None => {
            cleanup_note(&format!(
                "process-group probe failed for pgid {pgid} (nonzero exit or empty process table); treating the group as possibly live"
            ));
            return None;
        }
    };
    Some(String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        line.split_whitespace()
            .next()
            .is_some_and(|group| group.parse::<i32>().is_ok_and(|group| group == pgid))
            && !is_zombie_line(line)
    }))
}

/// Bounded wait until no live member of process group `pgid` remains (the
/// unreaped leader's zombie does not count). Every scan reuses the same
/// absolute `deadline`, so no scan can extend the caller's budget; no scan is
/// even started once the budget is gone. `false` when the deadline passes or
/// a scan fails, so callers escalate to KILL instead of polling a broken
/// probe.
#[cfg(unix)]
fn wait_for_group_quiescence(pgid: i32, deadline: Instant) -> bool {
    loop {
        if Instant::now() >= deadline {
            return false;
        }
        match live_process_group(pgid, deadline) {
            Some(false) => return true,
            Some(true) => std::thread::sleep(PROCESS_POLL),
            None => return false,
        }
    }
}

/// [`wait_for_group_quiescence`] with a relative timeout.
#[cfg(unix)]
fn wait_for_process_group_exit(pgid: i32, timeout: Duration) -> bool {
    wait_for_group_quiescence(pgid, Instant::now() + timeout)
}

/// RAII guard for a spawned process tree. The leader is launched as its own
/// process-group leader, so signalling the group reaches the background child
/// even in the pre-exec window where a single argv token scan cannot yet see
/// it. The guard OWNS the leader `Child` and keeps it unreaped until every
/// group signal and the token fallback are done: an unreaped leader reserves
/// the pgid, so cleanup can never signal a recycled group. Armed right after
/// spawn; disarmed only after the recorded pid is reaped, live-token absence
/// is confirmed, and the leader is reaped once.
/// On any panic/early-return path: TERM the group, KILL it if any live member
/// outlives the bounded exit window, fall back to the unique token, then reap
/// the leader.
#[cfg(unix)]
pub struct SpawnedTokenGuard {
    token: String,
    pgid: i32,
    child: Option<Child>,
    armed: bool,
}

#[cfg(unix)]
impl SpawnedTokenGuard {
    pub fn new(token: &str, child: Child) -> Self {
        let pgid = i32::try_from(child.id()).expect("group leader pid fits i32");
        Self {
            token: token.to_string(),
            pgid,
            child: Some(child),
            armed: true,
        }
    }

    /// Bounded wait for the leader to exit, observing with `WNOWAIT` so it
    /// stays a zombie (pgid reserved) for the group cleanup that follows.
    pub fn wait_leader_exit(&self, timeout: Duration) -> bool {
        let started = Instant::now();
        loop {
            match exited_without_reaping(self.pgid) {
                Some(true) => return true,
                Some(false) if started.elapsed() < timeout => {
                    std::thread::sleep(PROCESS_POLL);
                }
                _ => return false,
            }
        }
    }

    /// Kill the recorded pid, confirm live-token absence, reap the leader
    /// once, then disarm. A failed confirmation panics while still armed, so
    /// `Drop` gets the process-group last resort.
    pub fn reap(&mut self, pid: i32) -> ExitStatus {
        assert!(
            kill_and_reap(pid),
            "the control process was reaped within the bounded kill window"
        );
        wait_for_live_token_absence(&self.token, LIVE_TOKEN_WAIT);
        let status = self
            .child
            .take()
            .expect("leader child owned")
            .wait()
            .expect("reap the group leader");
        self.armed = false;
        status
    }
}

#[cfg(unix)]
impl Drop for SpawnedTokenGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        signal_group(self.pgid, rustix::process::Signal::TERM);
        if !wait_for_process_group_exit(self.pgid, LIVE_TOKEN_WAIT) {
            signal_group(self.pgid, rustix::process::Signal::KILL);
            let _ = wait_for_process_group_exit(self.pgid, LIVE_TOKEN_WAIT);
        }
        // A descendant that escaped the group is still caught by the token.
        // The process-group TERM/KILL above already ran; if the token probe
        // itself is unavailable, log and skip rather than panic in Drop.
        match try_live_token_pids(&self.token) {
            Some(pids) => {
                for pid in pids {
                    signal_pid(pid, rustix::process::Signal::KILL);
                }
            }
            None => cleanup_note(&format!(
                "token fallback skipped for {:?}: ps probe unavailable; the process-group TERM/KILL already ran",
                self.token
            )),
        }
        // The leader (still a zombie while `pgid` is reserved) is reaped last.
        let _ = self.child.take().map(|mut child| child.wait());
    }
}
