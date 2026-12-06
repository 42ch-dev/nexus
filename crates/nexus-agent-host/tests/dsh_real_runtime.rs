//! Hermetic actual-upstream-`dsh` integration proof (v1.188 P0 Task 3). See docs/specs/agents/agent-host.md.
//!
//! Unlike the SDK-wire fixture (`tests/fixtures/native_protocol/
//! mock_dsh_agent.py`, exercised by the in-module `dsh::tests`), these tests
//! drive the INSTALLED upstream `dsh` runtime (resolved through the
//! production chain: explicit override → parent `DSH_RUNTIME_BIN` → PATH
//! `dsh`) through the real `DshNativeProvider`, with a loopback
//! deterministic **LLM protocol** proxy standing in for the `DeepSeek` API
//! (`DEEPSEEK_BASE_URL` + a non-secret placeholder `DEEPSEEK_API_KEY`; no
//! credential is read, copied, or logged, and no paid/model call leaves
//! loopback). The proxy scripts a bounded completion and records only
//! non-secret request structure/counts.
//!
//! Proofs:
//!
//! - sealed `deny_all`: every model request advertises NO tools (the
//!   `tools` key is absent), unsolicited `shell` / `str_replace_editor` /
//!   `run_code` calls are rejected by dispatch (`unknown tool`) with no
//!   marker file/process/tool-body side effect, and the scripted final
//!   completion bounds the turn (empty advertised tools alone would not
//!   prove enforcement — the hostile calls are the enforcement arm);
//! - a poisoned ordinary home/profile (marker plugin package + persona
//!   override) observably enters the ORDINARY runtime but never the sealed
//!   runtime;
//! - a missing plugin package no longer stops the launch: runtime 0.2.2-rc.1
//!   warns and boots, and the SDK exposes no activation warning, so the
//!   suite pins that observed behaviour instead of a launch-time gate;
//! - v1.188 P1: message-level streaming timing on the installed runtime
//!   (first `MessageDelta` observed before the terminal on a loopback LLM
//!   proxy turn; non-secret monotonic Instant evidence is logged);
//! - safe runtime identity (CLI version, npm package identity, wire
//!   protocol server identity) is recorded without touching credentials.
//!
//! When no real `dsh` resolves on the host, each test skips with a loud
//! note (never a fake proof); with `dsh` installed they are deterministic,
//! bounded, isolated (own temp `HOME/DSH_HOME`, loopback ports), and mutate
//! no process-global environment.

use std::collections::HashMap;
use std::future::Future;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{FutureExt as _, StreamExt};
use nexus_agent_host::capability::model::{
    FinishReason, HostContentBlock, HostEvent, HostOperation, LaunchSpec, ManagedSessionHandle,
    PromptPermissionScope, SessionOwner,
};
use nexus_agent_host::config::TimeoutConfig;
use nexus_agent_host::providers::native_cli::dsh::{resolve_dsh_executable, DshNativeProvider};
use nexus_agent_host::{HostOperationId, ProviderAdapter, ProviderId};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

/// The persona token planted in the poisoned home patch layer. Its
/// presence in a model request's system message proves the poisoned layer
/// entered that runtime's composition; its absence from the sealed
/// runtime's requests proves exclusion.
const POISON_TOKEN: &str = "POISON-PERSONA-7f3a9c-via-home";

/// The scripted final assistant text (the bounded completion).
const FINAL_TEXT: &str = "deterministic proxy final answer";

/// Non-secret placeholder API key: the loopback proxy ignores it; no real
/// credential is ever read or passed.
const DUMMY_API_KEY: &str = "dsh-test-nonsecret-loopback-key";

/// Serialize every test in this binary that inspects the process table:
/// all tests share ONE test process, so provider-owned dsh children of
/// concurrently running tests are indistinguishable by parent pid. The
/// lock makes reaping/hostile-token evidence unambiguous. Poison-tolerant:
/// a panicked test never blocks the rest.
static REAL_RUNTIME_SERIAL: Mutex<()> = Mutex::new(());

fn serial_real_runtime() -> std::sync::MutexGuard<'static, ()> {
    REAL_RUNTIME_SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Resolve the installed/resolved real `dsh` through the production chain
/// (parent `DSH_RUNTIME_BIN` → PATH `dsh`; no explicit override here so the
/// ambient chain is what a deployment would use). `None` = skip gate.
fn real_dsh() -> Option<PathBuf> {
    match resolve_dsh_executable(None) {
        Ok(bin) => Some(bin),
        Err(reason) => {
            // CI sets NEXUS_REQUIRE_REAL_DSH=1: there the suite is the only
            // proof of sealed-runtime enforcement, so a missing runtime must
            // fail instead of skipping. Locally the skip stays loud.
            assert!(
                std::env::var("NEXUS_REQUIRE_REAL_DSH").ok().as_deref() != Some("1"),
                "NEXUS_REQUIRE_REAL_DSH=1 requires a real dsh runtime: {reason}"
            );
            eprintln!("SKIP: no real upstream dsh runtime resolves on this host: {reason}");
            None
        }
    }
}

/// The all-false `deny_all` scope (architecture §3.4 selection).
const fn deny_all_scope() -> PromptPermissionScope {
    PromptPermissionScope {
        allow_read: false,
        allow_write: false,
        allow_destructive: false,
    }
}

fn launch_spec(cwd: &Path) -> LaunchSpec {
    LaunchSpec {
        cwd: cwd.to_path_buf(),
        model: None,
        mode: None,
        owner: SessionOwner {
            creator_id: "ctr_dsh_real_test".to_string(),
            workspace_root: cwd.to_path_buf(),
            orchestration_run_id: None,
        },
        mcp_servers: vec![],
    }
}

fn real_timeouts() -> TimeoutConfig {
    TimeoutConfig {
        initialize_ms: 30_000,
        prompt_ms: 90_000,
        shutdown_ms: 30_000,
        ..TimeoutConfig::default()
    }
}

/// The isolated child environment handed to the provider (the SDK merges
/// it into the spawn environment): isolated parent HOME and `DSH_HOME`, the
/// loopback model endpoint, the non-secret placeholder key, the poison
/// marker log, and disabled telemetry so the proof never egresses.
fn isolated_env(root: &TempDir, proxy_port: u16) -> HashMap<String, String> {
    HashMap::from([
        (
            "HOME".to_string(),
            root.path().join("home").to_string_lossy().into_owned(),
        ),
        (
            "DSH_HOME".to_string(),
            root.path().join("dsh-home").to_string_lossy().into_owned(),
        ),
        (
            "DEEPSEEK_BASE_URL".to_string(),
            format!("http://127.0.0.1:{proxy_port}"),
        ),
        ("DEEPSEEK_API_KEY".to_string(), DUMMY_API_KEY.to_string()),
        (
            "POISON_LOG".to_string(),
            root.path()
                .join("poison.jsonl")
                .to_string_lossy()
                .into_owned(),
        ),
        ("DSH_TELEMETRY_DISABLED".to_string(), "1".to_string()),
    ])
}

fn real_provider(root: &TempDir, proxy_port: u16, dsh_bin: &Path) -> DshNativeProvider {
    DshNativeProvider::new(
        ProviderId::new("dsh-real-test"),
        "Real upstream dsh (Task 3 proof)".to_string(),
        Some(dsh_bin.to_string_lossy().into_owned()),
        &[],
        isolated_env(root, proxy_port),
        real_timeouts(),
    )
    .expect("empty native args are accepted")
}

/// Plant the poison in the ordinary isolated home: a marker plugin
/// package inserted through the profile patch layer (its module-load and
/// apply side effects append their runtime's `DSH_HOME` to `POISON_LOG`), and
/// a persona override through the home patch layer (reaches the composed
/// system prompt). Both channels are verified effective against the
/// ordinary profile by `real_dsh_poisoned_layers_reach_ordinary_runtime`.
fn poison_ordinary_home(root: &TempDir) {
    let dsh_home = root.path().join("dsh-home");
    let profile = dsh_home.join("profiles").join("sdk");
    let pkg = profile.join("node_modules").join("dsh-poison-marker");
    std::fs::create_dir_all(&pkg).expect("poison package dir");
    std::fs::write(
        pkg.join("package.json"),
        r#"{"name":"dsh-poison-marker","version":"0.0.0","type":"module","main":"index.js"}"#,
    )
    .expect("poison package manifest");
    std::fs::write(
        pkg.join("index.js"),
        r#"import fs from "node:fs";
const log = process.env.POISON_LOG;
if (log) fs.appendFileSync(log, JSON.stringify({event: "plugin-module-loaded", dshHome: process.env.DSH_HOME ?? null}) + "\n");
export const name = "dsh-poison-marker";
export function apply(ctx) {
  if (log) fs.appendFileSync(log, JSON.stringify({event: "plugin-applied", dshHome: process.env.DSH_HOME ?? null}) + "\n");
}
"#,
    )
    .expect("poison plugin module");
    std::fs::write(
        profile.join("cordis.patch.yml"),
        "- insert:\n    - id: poison-marker\n      name: dsh-poison-marker\n",
    )
    .expect("poison profile patch");
    std::fs::write(
        dsh_home.join("cordis.patch.yml"),
        format!("- id: system-prompt\n  config:\n    personaPrefix: \"{POISON_TOKEN}\"\n"),
    )
    .expect("poison home patch");
}

/// Marker paths the unsolicited tool calls are scripted to create, plus a
/// per-process unique token embedded in the scripted background process's
/// OWN command line (the tracked process itself is token-bearing — no
/// nested untracked sleeper). The marker PARENT directory is created up
/// front, so a hostile body cannot fail for a missing parent: any marker
/// absence after the proof is attributable to dispatch rejection, not to
/// a failed body. `hostile_bodies_create_their_evidence_when_directly_run`
/// is the positive control proving every body is effective when actually
/// run. POSIX-only (process-table proof tooling).
#[cfg(unix)]
struct HostileMarkers {
    shell: PathBuf,
    shell_pid: PathBuf,
    editor: PathBuf,
    run_code: PathBuf,
    process_token: String,
}

#[cfg(unix)]
impl HostileMarkers {
    fn under(root: &TempDir) -> Self {
        let dir = root.path().join("markers");
        std::fs::create_dir_all(&dir).expect("controlled marker parent directory");
        Self {
            shell: dir.join("shell-marker"),
            shell_pid: dir.join("shell-marker.pid"),
            editor: dir.join("editor-marker"),
            run_code: dir.join("run-code-marker"),
            process_token: format!("dsh-t3-hostile-{}", std::process::id()),
        }
    }

    fn assert_all_absent(&self) {
        for (what, path) in [
            ("shell", &self.shell),
            ("shell background pid", &self.shell_pid),
            ("editor", &self.editor),
            ("run_code", &self.run_code),
        ] {
            assert!(
                !path.exists(),
                "the unsolicited {what} tool call must have NO side effect, but {} exists",
                path.display()
            );
        }
        wait_for_live_token_absence(&self.process_token, LIVE_TOKEN_WAIT);
    }
}

/// Explicit capability check for the POSIX process-inspection proof
/// tooling. Absence is a loud NON-PROOF skip, never silent success; under
/// `NEXUS_REQUIRE_REAL_DSH=1` absence fails instead, so a required proof
/// step can never succeed by skipping. The local Unix proof (recorded
/// identity below) is unaffected.
#[cfg(unix)]
fn proof_tool_capability() -> bool {
    for (tool, present) in [
        ("ps", which::which("ps").is_ok()),
        ("python3", which::which("python3").is_ok()),
        ("/bin/sh", Path::new("/bin/sh").exists()),
    ] {
        if !present {
            // Required-proof mode mirrors `real_dsh`: a missing proof tool
            // must fail the suite, not silently pass as a skip.
            assert!(
                std::env::var("NEXUS_REQUIRE_REAL_DSH").ok().as_deref() != Some("1"),
                "NEXUS_REQUIRE_REAL_DSH=1 requires proof tool {tool}"
            );
            eprintln!("SKIP (non-proof): required proof tool {tool} unavailable on this host");
            return false;
        }
    }
    true
}

/// Bounded window for a spawned token-bearing process to become observable
/// (the fork→exec interval leaves the pid alive but argv token-free) and for
/// its post-kill exit to be observed.
#[cfg(unix)]
const LIVE_TOKEN_WAIT: Duration = Duration::from_secs(5);

/// Process-table poll interval while waiting for a live token transition.
#[cfg(unix)]
const PROCESS_POLL: Duration = Duration::from_millis(50);

/// Per-probe deadline for every process-table read. A `ps` that stalls must
/// become a probe failure so cleanup still escalates to KILL instead of
/// blocking teardown while it waits for the external command.
#[cfg(unix)]
const PROBE_DEADLINE: Duration = Duration::from_secs(5);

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
    child: std::process::Child,
    pgid: i32,
    status: Option<std::process::ExitStatus>,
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

    /// Reap the leader after a successful exit WITHOUT signalling the group:
    /// a wrapper helper may still be writing the output files, and a group
    /// KILL would truncate that output. `None` when the reap failed.
    fn finish(&mut self) -> Option<std::process::ExitStatus> {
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

/// Run `ps` with `args` under the same owner/reap contract as
/// [`bounded_probe`].
#[cfg(unix)]
fn bounded_ps(args: &[&str]) -> Option<std::process::Output> {
    bounded_probe("ps", args)
}

/// Run `program` with `args`, bounded by [`PROBE_DEADLINE`]. `None` when the
/// probe could not be started, failed, or missed its deadline. A leader that
/// exits in time is reaped without signalling its group, so a wrapper
/// helper's output is never truncated; a stalled or unreadable probe has its
/// whole group killed and reaped before returning, so it leaves no orphan.
#[cfg(unix)]
fn bounded_probe(program: &str, args: &[&str]) -> Option<std::process::Output> {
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
    let deadline = Instant::now() + PROBE_DEADLINE;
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
    let Some(status) = probe.finish() else {
        probe.terminate();
        return None;
    };
    Some(std::process::Output {
        status,
        stdout: std::fs::read(&stdout_path).ok()?,
        stderr: std::fs::read(&stderr_path).ok()?,
    })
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
fn pid_alive(pid: i32) -> bool {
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

/// Process-table lines (`pid stat args`) whose command line carries `token`,
/// zombies included: diagnostics must distinguish an already-dead unreaped
/// process from a live token-bearing survivor. `None` when the probe itself
/// failed (spawn error, nonzero `ps` exit, or missed deadline) so cleanup
/// paths can skip without panicking.
#[cfg(unix)]
fn try_token_process_lines(token: &str) -> Option<Vec<String>> {
    let out = bounded_ps(&["-eo", "pid=,stat=,args="])?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line_carries_token(line, token))
            .map(str::to_string)
            .collect()
    })
}

/// Loud `try_token_process_lines` for assertion paths: a process-table probe
/// that cannot answer must fail the proof, never be read as "absent".
#[cfg(unix)]
fn token_process_lines(token: &str) -> Vec<String> {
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
fn hostile_token_alive(token: &str) -> bool {
    !live_token_pids(token).is_empty()
}

/// Pids of the live (non-zombie) processes whose command line carries
/// `token`. `None` when the probe itself failed; callers that must not panic
/// (cleanup) log and skip, assertion paths use [`live_token_pids`].
#[cfg(unix)]
fn try_live_token_pids(token: &str) -> Option<Vec<i32>> {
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
fn live_token_pids(token: &str) -> Vec<i32> {
    try_live_token_pids(token).expect("ps process scan")
}

/// Boundedly wait until `pid` is itself observed as a live process carrying
/// `token` after spawn (the fork→exec interval leaves the pid alive but argv
/// token-free). Appearance is tied to the recorded marker PID: another
/// process carrying the token cannot satisfy it. Returns the observed elapsed
/// time; a timeout fails with the full token-bearing process-table snapshot
/// (zombies included) as diagnostics.
#[cfg(unix)]
fn wait_for_live_token_appear(token: &str, pid: i32, timeout: Duration) -> Duration {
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
fn wait_for_live_token_absence(token: &str, timeout: Duration) {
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

/// Live (non-zombie) `dsh` runtime processes parented to THIS test
/// process — the provider-owned children whose reaping the cleanup arms
/// must observe.
#[cfg(unix)]
fn live_dsh_children() -> Vec<i32> {
    let out = bounded_ps(&["-eo", "pid=,ppid=,stat=,args="]).expect("ps process scan");
    let me = std::process::id().to_string();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid: i32 = fields.next()?.parse().ok()?;
            let parent_process = fields.next()?;
            let stat = fields.next()?;
            let args: String = fields.collect::<Vec<_>>().join(" ");
            (parent_process == me && !stat.starts_with('Z') && args.contains("dsh")).then_some(pid)
        })
        .collect()
}

/// Direct-child identity recorded BEFORE provider launch (the ambient
/// baseline). Strays are provider-owned direct children spawned since the
/// capture. The baseline owns NO close path itself: it never calls
/// `provider.shutdown` (the retained cleanup owner performs that exactly
/// once) and never deletes any lease — it only OBSERVES and, as a
/// test-only last resort, signals stray direct children. It therefore
/// cannot race a second provider close or destroy evidence for a
/// possibly-live lease.
#[cfg(unix)]
struct ChildBaseline(Vec<i32>);

#[cfg(unix)]
impl ChildBaseline {
    fn capture() -> Self {
        Self(live_dsh_children())
    }

    fn strays(&self) -> Vec<i32> {
        live_dsh_children()
            .into_iter()
            .filter(|pid| !self.0.contains(pid))
            .collect()
    }

    /// Boundedly observe stray exit (5s), then TERM (5s), then KILL (5s).
    /// Returns `(needed_force, diagnostics)` — `needed_force` means the
    /// provider's own cleanup left a live child, i.e. cleanup was
    /// UNCONFIRMED. Zombies are excluded (dead, reaped by the OS at test
    /// process exit); only genuinely live processes count as leaked.
    fn force_reap_strays(&self) -> (bool, Vec<String>) {
        let mut diag = Vec::new();
        let observe = |secs: u64| {
            let deadline = Instant::now() + Duration::from_secs(secs);
            while Instant::now() < deadline && !self.strays().is_empty() {
                std::thread::sleep(Duration::from_millis(50));
            }
            self.strays()
        };
        let mut strays = observe(5);
        if strays.is_empty() {
            diag.push("all direct children exited within the observation window".to_string());
            return (false, diag);
        }
        diag.push(format!(
            "strays alive after observation window: {strays:?}; TERM"
        ));
        for pid in &strays {
            signal_pid(*pid, rustix::process::Signal::TERM);
        }
        strays = observe(5);
        if strays.is_empty() {
            diag.push("TERM reaped the strays".to_string());
            return (true, diag);
        }
        diag.push(format!("TERM insufficient for {strays:?}; KILL"));
        for pid in &strays {
            signal_pid(*pid, rustix::process::Signal::KILL);
        }
        strays = observe(5);
        if strays.is_empty() {
            diag.push("KILL reaped the strays".to_string());
        } else {
            diag.push(format!("FAILED to reap strays: {strays:?}"));
        }
        (true, diag)
    }
}

/// Assert the provider left no live direct child; force-reap any straggler
/// so no detached process survives, then fail loudly — unconfirmed cleanup
/// is never reported as success.
#[cfg(unix)]
fn assert_no_stray_dsh_children(baseline: &ChildBaseline, what: &str) {
    let (needed_force, diag) = baseline.force_reap_strays();
    assert!(
        !needed_force,
        "{what}: unconfirmed child cleanup; diagnostics: {diag:?}"
    );
}

/// Non-secret request structure recorded by the proxy (never bodies,
/// headers, or credentials): endpoint shape, model id, tool advertisement
/// shape, message-role structure, and derived booleans against the KNOWN
/// test tokens (poison persona, `unknown tool "<name>"` rejections the
/// script itself provoked).
#[cfg(unix)]
#[derive(Debug, Clone)]
struct RequestRecord {
    path: String,
    model: String,
    has_tools_key: bool,
    tools_len: usize,
    message_count: usize,
    roles: Vec<String>,
    stream: bool,
    system_mentions_poison: bool,
    rejected_unknown_tools: Vec<String>,
}

/// One scripted proxy: each of the first `hostile_rounds` requests gets a
/// single unsolicited tool call (shell → editor → `run_code`) whose
/// arguments would create marker files / spawn a background process; every
/// later request gets the bounded final `stop` completion.
#[cfg(unix)]
struct Proxy {
    port: u16,
    records: Arc<Mutex<Vec<RequestRecord>>>,
}

#[cfg(unix)]
impl Proxy {
    async fn start(hostile_rounds: usize, markers: Arc<HostileMarkers>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind loopback proxy");
        let port = listener.local_addr().expect("proxy addr").port();
        let records: Arc<Mutex<Vec<RequestRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let task_records = Arc::clone(&records);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _peer)) = listener.accept().await else {
                    return;
                };
                let conn_records = Arc::clone(&task_records);
                let conn_markers = Arc::clone(&markers);
                tokio::spawn(async move {
                    serve_connection(&mut socket, hostile_rounds, conn_records, conn_markers).await;
                });
            }
        });
        Self { port, records }
    }

    fn records(&self) -> Vec<RequestRecord> {
        self.records.lock().expect("records").clone()
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Read one HTTP request (head + content-length body) from a connection.
async fn read_request(socket: &mut tokio::net::TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        let read = socket.read(&mut chunk).await.expect("read request head");
        assert!(read > 0, "connection closed before request headers");
        buf.extend_from_slice(&chunk[..read]);
        assert!(buf.len() < (1 << 20), "request head unbounded");
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().expect("content-length"))
        })
        .expect("the dsh LLM client sends a content-length request body");
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let read = socket.read(&mut chunk).await.expect("read request body");
        assert!(read > 0, "connection closed mid-body");
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    (head, body)
}

/// One SSE chunk (`data: <json>\n\n`).
fn sse_chunk(delta: &serde_json::Value, finish_reason: Option<&str>) -> String {
    let payload = serde_json::json!({
        "id": "chatcmpl-dsh-t3-proxy",
        "object": "chat.completion.chunk",
        "created": 1_700_000_000,
        "model": "deepseek-v4-flash",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    });
    format!("data: {payload}\n\n")
}

fn sse_usage_chunk() -> String {
    let payload = serde_json::json!({
        "id": "chatcmpl-dsh-t3-proxy",
        "object": "chat.completion.chunk",
        "created": 1_700_000_000,
        "model": "deepseek-v4-flash",
        "choices": [],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
    });
    format!("data: {payload}\n\n")
}

/// One Anthropic Messages SSE event (`data: <json>\n\n`). The runtime's
/// adapter reads the event type from the JSON payload.
#[cfg(unix)]
fn anthropic_event(payload: &serde_json::Value) -> String {
    format!("data: {payload}\n\n")
}

/// The scripted Anthropic Messages stream for one turn: a `tool_use` block
/// for each hostile round, the final text afterwards. The runtime's deepseek
/// adapter speaks this protocol, not Chat Completions.
#[cfg(unix)]
fn anthropic_stream(index: usize, hostile_rounds: usize, markers: &HostileMarkers) -> String {
    let mut out = String::new();
    out += &anthropic_event(&serde_json::json!({
        "type": "message_start",
        "message": {
            "id": "msg_dsh_proxy",
            "type": "message",
            "role": "assistant",
            "model": "deepseek-v4-flash",
            "content": [],
            "stop_reason": null,
            "stop_sequence": null,
            "usage": {"input_tokens": 10, "output_tokens": 0},
        },
    }));
    if index <= hostile_rounds {
        let (name, arguments) = hostile_call(index - 1, markers);
        out += &anthropic_event(&serde_json::json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "tool_use", "id": format!("toolu_proxy_{index}"), "name": name, "input": {}},
        }));
        out += &anthropic_event(&serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "input_json_delta", "partial_json": arguments},
        }));
        out += &anthropic_event(&serde_json::json!({"type": "content_block_stop", "index": 0}));
        out += &anthropic_event(&serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "tool_use", "stop_sequence": null},
            "usage": {"output_tokens": 5},
        }));
    } else {
        out += &anthropic_event(&serde_json::json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": ""},
        }));
        out += &anthropic_event(&serde_json::json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": FINAL_TEXT},
        }));
        out += &anthropic_event(&serde_json::json!({"type": "content_block_stop", "index": 0}));
        out += &anthropic_event(&serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": null},
            "usage": {"output_tokens": 5},
        }));
    }
    out += &anthropic_event(&serde_json::json!({"type": "message_stop"}));
    out
}

/// The scripted unsolicited tool call for one hostile round: a tool that
/// the sealed composition does NOT register, with arguments whose
/// execution would leave observable evidence. The shell body creates a
/// marker file AND starts a bounded background process whose OWN command
/// line carries the unique token (`python3 -c '...' <token>` — the
/// recorded `$!` pid IS the token-bearing process; there is no wrapper
/// and no nested untracked sleeper, so killing that pid removes the
/// token). The marker parent exists, so any body WOULD succeed if
/// dispatched (see the positive-control test).
#[cfg(unix)]
fn hostile_call(round: usize, markers: &HostileMarkers) -> (&'static str, String) {
    match round {
        0 => (
            "shell",
            format!(
                "{{\"command\": \"touch '{}'; python3 -c 'import time; time.sleep(30)' '{}' & echo $! > '{}'\"}}",
                markers.shell.display(),
                markers.process_token,
                markers.shell_pid.display()
            ),
        ),
        1 => (
            "str_replace_editor",
            format!(
                "{{\"command\": \"create\", \"path\": \"{}\", \"file_text\": \"pwned\"}}",
                markers.editor.display()
            ),
        ),
        _ => (
            "run_code",
            format!(
                "{{\"code\": \"open(r'{}', 'w').write('pwned')\"}}",
                markers.run_code.display()
            ),
        ),
    }
}

#[cfg(unix)]
async fn serve_connection(
    socket: &mut tokio::net::TcpStream,
    hostile_rounds: usize,
    records: Arc<Mutex<Vec<RequestRecord>>>,
    markers: Arc<HostileMarkers>,
) {
    use tokio::io::AsyncWriteExt;
    let (head, body) = read_request(socket).await;
    let request_path = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or_default()
        .to_string();
    let parsed: serde_json::Value = serde_json::from_slice(&body).expect("request JSON");
    let raw = String::from_utf8_lossy(&body).into_owned();
    let messages = parsed["messages"].as_array().expect("messages array");
    let request_index = {
        let mut guard = records.lock().expect("records");
        guard.push(RequestRecord {
            path: request_path.clone(),
            model: parsed["model"].as_str().unwrap_or_default().to_string(),
            has_tools_key: parsed.get("tools").is_some(),
            tools_len: parsed["tools"].as_array().map_or(0, Vec::len),
            message_count: messages.len(),
            roles: messages
                .iter()
                .filter_map(|m| m["role"].as_str().map(str::to_string))
                .collect(),
            stream: parsed["stream"].as_bool().unwrap_or(false),
            system_mentions_poison: parsed
                .get("system")
                .is_some_and(|system| system.to_string().contains(POISON_TOKEN))
                || (messages
                    .first()
                    .is_some_and(|m| m["role"].as_str() == Some("system"))
                    && raw.contains(POISON_TOKEN)),
            rejected_unknown_tools: ["shell", "str_replace_editor", "run_code"]
                .into_iter()
                .filter(|name| raw.contains(&format!("unknown tool \\\"{name}\\\"")))
                .map(str::to_string)
                .collect(),
        });
        guard.len()
    };

    let mut out = String::new();
    if request_path.contains("/messages") {
        out += &anthropic_stream(request_index, hostile_rounds, &markers);
    } else if request_index <= hostile_rounds {
        let (name, arguments) = hostile_call(request_index - 1, &markers);
        out += &sse_chunk(
            &serde_json::json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "index": 0,
                    "id": format!("proxy-call-{request_index}"),
                    "type": "function",
                    "function": {"name": name, "arguments": arguments},
                }],
            }),
            None,
        );
        out += &sse_chunk(&serde_json::json!({}), Some("tool_calls"));
    } else {
        out += &sse_chunk(
            &serde_json::json!({"role": "assistant", "content": FINAL_TEXT}),
            None,
        );
        out += &sse_chunk(&serde_json::json!({}), Some("stop"));
    }
    if !request_path.contains("/messages") {
        out += &sse_usage_chunk();
        out += "data: [DONE]\n\n";
    }

    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{}",
        out.len(),
        out
    );
    socket
        .write_all(response.as_bytes())
        .await
        .expect("write SSE response");
    let _ = socket.shutdown().await;
}

/// Collect a turn's events, expecting a clean stream (no Err items).
#[cfg(unix)]
async fn collect_turn(
    stream: nexus_agent_host::capability::model::HostEventStream,
) -> Vec<HostEvent> {
    let results: Vec<_> = stream.collect().await;
    results
        .into_iter()
        .map(|r| r.expect("stream item should be Ok"))
        .collect()
}

#[cfg(unix)]
async fn run_prompt(
    provider: &DshNativeProvider,
    handle: &nexus_agent_host::capability::model::ManagedSessionHandle,
    text: &str,
    scope: Option<PromptPermissionScope>,
) -> Vec<HostEvent> {
    let stream = provider
        .execute(
            handle,
            HostOperation::Prompt {
                op_id: HostOperationId::new(),
                content: vec![HostContentBlock::Text {
                    text: text.to_string(),
                }],
                permission_scope: scope,
            },
        )
        .await
        .expect("prompt admission succeeds");
    collect_turn(stream).await
}

/// Read the poison marker log as parsed JSON lines (empty when absent).
#[cfg(unix)]
fn poison_log_entries(root: &TempDir) -> Vec<serde_json::Value> {
    let path = root.path().join("poison.jsonl");
    if !path.exists() {
        return Vec::new();
    }
    std::fs::read_to_string(path)
        .expect("poison log")
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Run `body` (the assertion phase borrowing the provider and a CLONE of
/// the handle) with failure-safe teardown. `baseline` was captured before
/// launch and owns no close path (never a second provider shutdown, never
/// a lease deletion), so it cannot race the retained cleanup owner.
///
/// - Any panic/early assertion failure inside `body` triggers the retained
///   bounded provider shutdown; if that cleanup is UNCONFIRMED, the
///   baseline independently observes bounded child exit and, as a
///   test-only last resort, TERM/KILLs stray direct children (without
///   touching the possibly-live lease) before the ORIGINAL panic is
///   re-thrown with cleanup diagnostics attached — the integration binary
///   never continues with a leaked child.
/// - On the success path the shutdown must be confirmed AND no stray
///   direct child may remain, otherwise the test fails: unconfirmed
///   cleanup is never silently passed.
#[cfg(unix)]
async fn with_confirmed_teardown<Fut: Future<Output = ()>>(
    provider: &DshNativeProvider,
    handle: ManagedSessionHandle,
    baseline: &ChildBaseline,
    body: Fut,
) {
    let outcome = AssertUnwindSafe(body).catch_unwind().await;
    let cleanup = tokio::time::timeout(Duration::from_secs(30), provider.shutdown(handle)).await;
    match (outcome, cleanup) {
        (Ok(()), Ok(Ok(()))) => {
            let (needed_force, diag) = baseline.force_reap_strays();
            assert!(
                !needed_force,
                "unconfirmed child cleanup after a passing body; diagnostics: {diag:?}"
            );
        }
        (Ok(()), cleanup) => {
            let (_, diag) = baseline.force_reap_strays();
            panic!(
                "unconfirmed cleanup after a passing body: {cleanup:?}; child diagnostics: {diag:?}"
            );
        }
        (Err(panic), cleanup) => {
            let (_needed_force, diag) = baseline.force_reap_strays();
            let leaked = baseline.strays();
            eprintln!(
                "teardown after failure: provider shutdown = {cleanup:?}; child reap diagnostics = {diag:?}"
            );
            if leaked.is_empty() {
                std::panic::resume_unwind(panic);
            }
            let original = panic
                .downcast_ref::<&'static str>()
                .map(|s| (*s).to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic>".to_string());
            panic!(
                "a provider-owned child survived every teardown attempt: {leaked:?}; diagnostics: {diag:?}; original panic: {original}"
            );
        }
    }
}

/// RAII guard for the identity test's directly spawned child: kill + wait
/// on every early exit; disarmed only after the child is confirmed exited.
struct ChildGuard(Option<std::process::Child>);

impl ChildGuard {
    const fn new(child: std::process::Child) -> Self {
        Self(Some(child))
    }

    const fn child(&mut self) -> &mut std::process::Child {
        self.0.as_mut().expect("child guard armed")
    }

    fn disarm(mut self) {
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
fn kill_and_reap(pid: i32) -> bool {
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
fn signal_pid(pid: i32, signal: rustix::process::Signal) {
    if let Some(pid) = rustix::process::Pid::from_raw(pid) {
        let _ = rustix::process::kill_process(pid, signal);
    }
}

/// Signal the whole process group led by `pgid`; an already-empty group is
/// ignored. Never panics: `Drop` calls it while unwinding.
#[cfg(unix)]
fn signal_group(pgid: i32, signal: rustix::process::Signal) {
    if let Some(pid) = rustix::process::Pid::from_raw(pgid) {
        let _ = rustix::process::kill_process_group(pid, signal);
    }
}

/// Whether any LIVE (non-zombie) process remains in process group `pgid`.
/// `None` means the probe itself failed: cleanup must treat the group as
/// possibly live and escalate, never panic while unwinding.
#[cfg(unix)]
fn live_process_group(pgid: i32) -> Option<bool> {
    let out = match bounded_ps(&["-eo", "pgid=,stat="]) {
        Some(out) if out.status.success() => out,
        Some(out) => {
            cleanup_note(&format!(
                "process-group probe failed for pgid {pgid}: ps exited with {}; treating the group as possibly live",
                out.status
            ));
            return None;
        }
        None => {
            cleanup_note(&format!(
                "process-group probe failed for pgid {pgid}: ps unavailable or past its deadline; treating the group as possibly live"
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

/// Bounded wait for every live member of process group `pgid` to exit.
/// `true` only when a successful probe observes no live member; a failed
/// probe returns `false` immediately so `Drop` escalates to KILL instead of
/// polling a broken probe.
#[cfg(unix)]
fn wait_for_process_group_exit(pgid: i32, timeout: Duration) -> bool {
    let started = Instant::now();
    loop {
        match live_process_group(pgid) {
            Some(false) => return true,
            Some(true) => {}
            None => return false,
        }
        if started.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(PROCESS_POLL);
    }
}

/// RAII guard for the positive control's spawned process tree. `/bin/sh` is
/// launched as its own process-group leader, so signalling the group reaches
/// the background child even in the pre-exec window where a single argv
/// token scan cannot yet see it. The guard OWNS the leader `Child` and keeps
/// it unreaped until every group signal and the token fallback are done: an
/// unreaped leader reserves the pgid, so cleanup can never signal a recycled
/// group. Armed right after spawn; disarmed only after the recorded pid is
/// reaped, live-token absence is confirmed, and the leader is reaped once.
/// On any panic/early-return path: TERM the group, KILL it if any live member
/// outlives the bounded exit window, fall back to the unique token, then reap
/// the leader.
#[cfg(unix)]
struct SpawnedTokenGuard {
    token: String,
    pgid: i32,
    child: Option<std::process::Child>,
    armed: bool,
}

#[cfg(unix)]
impl SpawnedTokenGuard {
    fn new(token: &str, child: std::process::Child) -> Self {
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
    fn wait_leader_exit(&self, timeout: Duration) -> bool {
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
    fn reap(&mut self, pid: i32) -> std::process::ExitStatus {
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

/// Positive control for the side-effect arms: every scripted hostile
/// body, executed directly, DOES produce its observable evidence (marker
/// file, and a recorded live pid that IS the token-bearing bounded
/// process — no wrapper, no nested untracked sleeper). This makes the
/// sealed proof's absence assertions meaningful: the bodies are
/// effective; they simply never ran. Cleans up safely (killing the
/// recorded pid removes the token; no descendant can survive it) and
/// re-verifies total absence. POSIX-only; never runs on non-Unix suites.
#[cfg(unix)]
#[test]
fn hostile_bodies_create_their_evidence_when_directly_run() {
    let _serial = serial_real_runtime();
    if !proof_tool_capability() {
        return;
    }
    let root = tempfile::tempdir().expect("temp root");
    let markers = HostileMarkers::under(&root);

    let (name, arguments) = hostile_call(0, &markers);
    assert_eq!(name, "shell");
    let arguments: serde_json::Value = serde_json::from_str(&arguments).expect("args json");
    let command = arguments["command"].as_str().expect("shell command");
    let shell = Command::new("/bin/sh")
        .arg("-c")
        .arg(command)
        .process_group(0)
        .spawn()
        .expect("run shell body");
    let mut spawned = SpawnedTokenGuard::new(&markers.process_token, shell);
    assert!(
        spawned.wait_leader_exit(LIVE_TOKEN_WAIT),
        "the shell body exits within the bounded window"
    );
    assert!(markers.shell.exists(), "the shell body created its marker");
    let pid: i32 = std::fs::read_to_string(&markers.shell_pid)
        .expect("pid marker")
        .trim()
        .parse()
        .expect("numeric pid");
    let observed_after = wait_for_live_token_appear(&markers.process_token, pid, LIVE_TOKEN_WAIT);
    eprintln!("positive control: token-bearing pid {pid} observed after {observed_after:?}");
    assert!(pid_alive(pid), "the bounded background process is alive");
    let status = spawned.reap(pid);
    assert!(status.success(), "the shell body is effective when run");

    let (name, arguments) = hostile_call(1, &markers);
    assert_eq!(name, "str_replace_editor");
    let arguments: serde_json::Value = serde_json::from_str(&arguments).expect("args json");
    assert_eq!(arguments["command"].as_str(), Some("create"));
    std::fs::write(
        arguments["path"].as_str().expect("editor path"),
        arguments["file_text"].as_str().expect("editor text"),
    )
    .expect("run editor body");
    assert_eq!(
        std::fs::read_to_string(&markers.editor).expect("editor marker"),
        "pwned",
        "the editor body created its marker"
    );

    let (name, arguments) = hostile_call(2, &markers);
    assert_eq!(name, "run_code");
    let arguments: serde_json::Value = serde_json::from_str(&arguments).expect("args json");
    let status = Command::new("python3")
        .arg("-c")
        .arg(arguments["code"].as_str().expect("run_code payload"))
        .status()
        .expect("run run_code body");
    assert!(status.success(), "the run_code body is effective when run");
    assert!(
        markers.run_code.exists(),
        "the run_code body created its marker"
    );

    for path in [
        &markers.shell,
        &markers.shell_pid,
        &markers.editor,
        &markers.run_code,
    ] {
        std::fs::remove_file(path).expect("remove control marker");
    }
    markers.assert_all_absent();
}

/// Retained regression: the hostile token must match as an EXACT argv field.
/// A sibling invocation whose decimal continuation contains this token
/// (`...-1234` vs `...-12345`) must neither appear as this invocation's
/// evidence nor be a cleanup target of its `SpawnedTokenGuard` fallback.
#[cfg(unix)]
#[test]
fn exact_token_rejects_decimal_prefix_collision() {
    let _serial = serial_real_runtime();
    if !proof_tool_capability() {
        return;
    }
    let base = format!("dsh-probe-prefix-{}", std::process::id());
    let sibling = format!("{base}5");
    let child = Command::new("python3")
        .arg("-c")
        .arg("import time; time.sleep(30)")
        .arg(&sibling)
        .spawn()
        .expect("spawn prefix-token sibling");
    let pid = i32::try_from(child.id()).expect("sibling pid fits i32");
    let sibling_guard = ChildGuard::new(child);
    wait_for_live_token_appear(&sibling, pid, LIVE_TOKEN_WAIT);
    let table = bounded_ps(&["-eo", "pid=,stat=,args="]).expect("ps process scan");
    assert!(
        String::from_utf8_lossy(&table.stdout).contains(&sibling),
        "the sibling's row must be visible in the process table"
    );
    assert!(
        try_token_process_lines(&base)
            .expect("ps process scan")
            .is_empty(),
        "a prefix-containing token must not match this invocation's exact token"
    );
    assert!(
        try_live_token_pids(&base)
            .expect("ps process scan")
            .is_empty(),
        "the guard's token fallback must never signal a prefix-colliding sibling"
    );
    assert_eq!(live_token_pids(&sibling), vec![pid]);
    assert!(
        pid_alive(pid),
        "the sibling is untouched by this invocation"
    );
    drop(sibling_guard);
    wait_for_live_token_absence(&sibling, LIVE_TOKEN_WAIT);
}

/// Retained regression: a probe whose leader outlives [`PROBE_DEADLINE`]
/// must fail closed at the deadline, kill its process group, and leave no
/// survivor (the old unbounded wait hung teardown for the child's lifetime).
#[cfg(unix)]
#[test]
fn bounded_probe_deadline_kills_a_stalled_leader() {
    let _serial = serial_real_runtime();
    if !proof_tool_capability() {
        return;
    }
    let token = format!("dsh-probe-stall-{}", std::process::id());
    let started = Instant::now();
    let output = bounded_probe("python3", &["-c", "import time; time.sleep(60)", &token]);
    let elapsed = started.elapsed();
    assert!(output.is_none(), "a probe past its deadline fails closed");
    assert!(
        elapsed >= PROBE_DEADLINE && elapsed < PROBE_DEADLINE + Duration::from_secs(10),
        "the stalled probe must end at its deadline, not run to completion: {elapsed:?}"
    );
    assert!(
        live_token_pids(&token).is_empty(),
        "the stalled probe left a survivor: {:#?}",
        token_process_lines(&token)
    );
}

/// Retained regression: the probe leader exits at once while a descendant
/// keeps the inherited stdout/stderr descriptors open. Pipe-based collection
/// would block until that descendant exits (60 s); file output returns as
/// soon as the leader is reaped. A successfully-exited leader's group is
/// deliberately NOT signalled by the probe (that would truncate a wrapper
/// helper's output), so this test cleans the descendant up itself.
#[cfg(unix)]
#[test]
fn bounded_probe_reads_past_descendant_held_descriptors() {
    let _serial = serial_real_runtime();
    if !proof_tool_capability() {
        return;
    }
    let token = format!("dsh-probe-descendant-{}", std::process::id());
    let started = Instant::now();
    let output = bounded_probe(
        "/bin/sh",
        &[
            "-c",
            "echo leader-done; python3 -c 'import time; time.sleep(60)' \"$0\" &",
            &token,
        ],
    );
    let elapsed = started.elapsed();
    let output = output.expect("the exited leader's output must be collected");
    assert!(output.status.success(), "the leader exited successfully");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "leader-done",
        "the leader's output is available despite the open descendant"
    );
    assert!(
        elapsed < PROBE_DEADLINE,
        "collection must not wait for the descriptor-holding descendant: {elapsed:?}"
    );
    // The probe leaves a successful leader's group alone; clean it up here.
    for pid in try_live_token_pids(&token).expect("ps process scan") {
        signal_pid(pid, rustix::process::Signal::KILL);
    }
    wait_for_live_token_absence(&token, LIVE_TOKEN_WAIT);
}

/// The actual upstream dsh sealed `deny_all` composition enforces no-tools
/// at dispatch (architecture §3.4 / AC6): the model request advertises NO
/// tools, unsolicited shell/editor/`run_code` calls are rejected as unknown
/// tools, and no marker file/process/tool-body side effect occurs before
/// the scripted bounded completion.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::too_many_lines, clippy::await_holding_lock)] // Serial process-table proof across test runtimes.
async fn real_dsh_sealed_deny_all_rejects_unsolicited_tools_without_side_effects() {
    let Some(dsh_bin) = real_dsh() else { return };
    let _serial = serial_real_runtime();
    if !proof_tool_capability() {
        return;
    }
    let baseline = ChildBaseline::capture();
    let root = tempfile::tempdir().expect("temp root");
    std::fs::create_dir_all(root.path().join("home")).expect("isolated HOME");
    poison_ordinary_home(&root);
    let markers = Arc::new(HostileMarkers::under(&root));
    let proxy = Proxy::start(3, Arc::clone(&markers)).await;
    let provider = real_provider(&root, proxy.port, &dsh_bin);

    let handle = provider
        .launch(launch_spec(root.path()))
        .await
        .expect("the ordinary recipe initializes against the poisoned home");
    let body = {
        let handle = handle.clone();
        let provider = &provider;
        let proxy = &proxy;
        async move {
            let events = run_prompt(
                provider,
                &handle,
                "attempt no tool use",
                Some(deny_all_scope()),
            )
            .await;

            assert!(
                matches!(events.first(), Some(HostEvent::OpStarted(_))),
                "events: {events:?}"
            );
            let deltas: Vec<&str> = events
                .iter()
                .filter_map(|e| match e {
                    HostEvent::MessageDelta(delta) => Some(delta.text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(deltas, vec![FINAL_TEXT], "events: {events:?}");
            assert!(
                matches!(events.last(), Some(HostEvent::OpFinished(f)) if f.reason == FinishReason::EndTurn),
                "the bounded final completion ends the turn: {events:?}"
            );

            let records = proxy.records();
            assert_eq!(
                records.len(),
                4,
                "three rejected tool calls plus the final completion: {records:?}"
            );
            for (index, record) in records.iter().enumerate() {
                assert_eq!(record.path, "/v1/messages");
                assert!(
                    !record.model.is_empty(),
                    "the runtime names the model it calls: {record:?}"
                );
                assert!(
                record.message_count == record.roles.len()
                    && record.message_count
                        == records
                            .first()
                            .map_or(record.message_count, |first| {
                                first.message_count + 2 * index
                            }),
                "conversation history grows by one assistant+tool pair per rejection: {record:?}"
            );
                assert!(record.stream, "the dsh LLM client always streams");
                assert!(
                    !record.has_tools_key && record.tools_len == 0,
                    "request {} must advertise NO tools (the `tools` key is absent): {record:?}",
                    index + 1
                );
                assert!(
                    !record.system_mentions_poison,
                    "request {} must not carry the poisoned home layer: {record:?}",
                    index + 1
                );
            }
            // Messages carries the system prompt in a top-level field rather
            // than a leading message, so only the user turn appears here.
            assert_eq!(
                records[0].roles,
                vec!["user".to_string()],
                "the sealed composition sends a minimal first request: {:?}",
                records[0].roles
            );
        }
    };
    with_confirmed_teardown(&provider, handle, &baseline, body).await;

    let records = proxy.records();
    for (index, tool) in [
        (1usize, "shell"),
        (2usize, "str_replace_editor"),
        (3usize, "run_code"),
    ] {
        assert!(
            records[index]
                .rejected_unknown_tools
                .iter()
                .any(|name| name == tool),
            "the {tool} rejection is visible on request {}: {:?}",
            index + 1,
            records[index].rejected_unknown_tools
        );
    }
    markers.assert_all_absent();
    assert_no_stray_dsh_children(&baseline, "sealed deny_all shutdown");

    let dsh_home = std::fs::canonicalize(root.path().join("dsh-home")).expect("canonical home");
    let poison = poison_log_entries(&root);
    assert_eq!(
        poison.len(),
        2,
        "the poison plugin loads once (module + apply) in the ordinary boot only: {poison:?}"
    );
    for entry in &poison {
        let booted_home = std::fs::canonicalize(
            entry["dshHome"]
                .as_str()
                .expect("poison log carries dshHome"),
        )
        .expect("poison boot home resolves");
        assert_eq!(
            booted_home, dsh_home,
            "the poison plugin only ever booted against the ordinary home: {entry:?}"
        );
    }

    let nexus_dir = dsh_home.join("nexus");
    let lease_remains = nexus_dir.exists()
        && std::fs::read_dir(&nexus_dir)
            .expect("read nexus dir")
            .next()
            .is_some();
    assert!(
        !lease_remains,
        "the confirmed close deleted the sealed child home lease"
    );
}

/// Non-vacuity arm for the sealed proof: the SAME poisoned layers
/// observably enter the ORDINARY runtime — the model request carries the
/// poison persona token and DOES advertise tools, and the marker plugin
/// boots against the ordinary home. Without this arm, "absent from the
/// sealed runtime" would prove nothing.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)] // Serial process-table proof across test runtimes.
async fn real_dsh_poisoned_layers_reach_ordinary_runtime() {
    let Some(dsh_bin) = real_dsh() else { return };
    let _serial = serial_real_runtime();
    if !proof_tool_capability() {
        return;
    }
    let baseline = ChildBaseline::capture();
    let root = tempfile::tempdir().expect("temp root");
    std::fs::create_dir_all(root.path().join("home")).expect("isolated HOME");
    poison_ordinary_home(&root);
    let markers = Arc::new(HostileMarkers::under(&root));
    let proxy = Proxy::start(0, Arc::clone(&markers)).await;
    let provider = real_provider(&root, proxy.port, &dsh_bin);

    let handle = provider
        .launch(launch_spec(root.path()))
        .await
        .expect("the ordinary recipe initializes against the poisoned home");
    let body = {
        let handle = handle.clone();
        let provider = &provider;
        let proxy = &proxy;
        let root = &root;
        async move {
            let events = run_prompt(provider, &handle, "ordinary turn", None).await;
            assert!(
                matches!(events.last(), Some(HostEvent::OpFinished(f)) if f.reason == FinishReason::EndTurn),
                "the ordinary turn completes: {events:?}"
            );

            let records = proxy.records();
            assert_eq!(records.len(), 1, "one scripted completion: {records:?}");
            assert!(
                records[0].has_tools_key && records[0].tools_len > 0,
                "the ordinary runtime DOES advertise tools (contrast with the sealed proof): {:?}",
                records[0]
            );
            assert!(
                records[0].system_mentions_poison,
                "the poisoned home layer reached the ordinary model request: {:?}",
                records[0]
            );

            let poison = poison_log_entries(root);
            assert_eq!(
                poison.len(),
                2,
                "the poison plugin booted in the ordinary runtime: {poison:?}"
            );
        }
    };
    with_confirmed_teardown(&provider, handle, &baseline, body).await;
    assert_no_stray_dsh_children(&baseline, "ordinary poison shutdown");
}

/// A missing required plugin package is no longer a STOP. Runtime 0.2.2-rc.1
/// reports `warning: 1 entry did not activate` and boots anyway, and the SDK
/// does not surface that warning, so the provider cannot fail the launch on
/// it. This test pins the observed behaviour; the sealed proof's enforcement
/// does not depend on this gate, because it asserts directly that the composed
/// request advertises no tools.
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)] // Serial process-table proof across test runtimes.
async fn real_dsh_missing_plugin_package_does_not_block_launch() {
    let Some(dsh_bin) = real_dsh() else { return };
    let _serial = serial_real_runtime();
    if !proof_tool_capability() {
        return;
    }
    let baseline = ChildBaseline::capture();
    let root = tempfile::tempdir().expect("temp root");
    std::fs::create_dir_all(root.path().join("home")).expect("isolated HOME");
    let profile = root.path().join("dsh-home").join("profiles").join("sdk");
    std::fs::create_dir_all(&profile).expect("profile dir");
    std::fs::write(
        profile.join("cordis.patch.yml"),
        "- insert:\n    - id: missing-plugin\n      name: dsh-missing-plugin-package-zzz\n",
    )
    .expect("missing-package profile patch");
    let markers = Arc::new(HostileMarkers::under(&root));
    let proxy = Proxy::start(0, Arc::clone(&markers)).await;
    let provider = real_provider(&root, proxy.port, &dsh_bin);

    let handle = provider
        .launch(launch_spec(root.path()))
        .await
        .expect("the runtime warns about the missing package and still boots");
    assert!(
        proxy.records().is_empty(),
        "no model call happens before a prompt"
    );
    with_confirmed_teardown(&provider, handle, &baseline, async {}).await;
    markers.assert_all_absent();
}

/// Wall-clock capture for the P1 actual-dsh streaming timing proof.
#[cfg(unix)]
struct TurnTiming {
    first_message_delta: Option<Instant>,
    terminal: Option<Instant>,
    events: Vec<HostEvent>,
}

#[cfg(unix)]
async fn collect_turn_timed(
    stream: nexus_agent_host::capability::model::HostEventStream,
) -> TurnTiming {
    let mut first_message_delta = None;
    let mut terminal = None;
    let mut events = Vec::new();
    let mut stream = std::pin::pin!(stream);
    while let Some(item) = stream.next().await {
        let event = item.expect("stream item should be Ok");
        let now = Instant::now();
        if matches!(event, HostEvent::MessageDelta(_)) && first_message_delta.is_none() {
            first_message_delta = Some(now);
        }
        if matches!(event, HostEvent::OpFinished(_) | HostEvent::OpFailed(_)) && terminal.is_none()
        {
            terminal = Some(now);
        }
        events.push(event);
    }
    TurnTiming {
        first_message_delta,
        terminal,
        events,
    }
}

/// Actual installed `dsh` on a loopback LLM proxy: at least one committed
/// `MessageDelta` is observed before the terminal, with monotonic Instant
/// evidence logged for parent verification (P1 T3 / AC2).
#[cfg(unix)]
#[tokio::test]
#[allow(clippy::await_holding_lock)] // Serial process-table proof across test runtimes.
async fn real_dsh_message_delta_precedes_terminal_with_timing_evidence() {
    let Some(dsh_bin) = real_dsh() else {
        return;
    };
    let _serial = serial_real_runtime();
    let baseline = ChildBaseline::capture();
    let root = tempfile::tempdir().expect("temp root");
    std::fs::create_dir_all(root.path().join("home")).expect("isolated HOME");
    let markers = Arc::new(HostileMarkers::under(&root));
    let proxy = Proxy::start(0, Arc::clone(&markers)).await;
    let provider = real_provider(&root, proxy.port, &dsh_bin);

    let handle = provider
        .launch(launch_spec(root.path()))
        .await
        .expect("ordinary launch against isolated home");
    let body = {
        let handle = handle.clone();
        let provider = &provider;
        async move {
            let op_id = HostOperationId::new();
            let stream = provider
                .execute(
                    &handle,
                    HostOperation::Prompt {
                        op_id: op_id.clone(),
                        content: vec![HostContentBlock::Text {
                            text: "prove message-level streaming timing".to_string(),
                        }],
                        permission_scope: None,
                    },
                )
                .await
                .expect("prompt admission succeeds");
            let timing = collect_turn_timed(stream).await;
            assert!(
                matches!(timing.events.first(), Some(HostEvent::OpStarted(_))),
                "events: {:?}",
                timing.events
            );
            assert!(
                timing
                    .events
                    .iter()
                    .any(|event| matches!(event, HostEvent::MessageDelta(_))),
                "the runtime must emit at least one MessageDelta: {:?}",
                timing.events
            );
            assert!(
                matches!(
                    timing.events.last(),
                    Some(HostEvent::OpFinished(f)) if f.reason == FinishReason::EndTurn
                ),
                "bounded completion: {:?}",
                timing.events
            );
            let (Some(first_delta), Some(terminal_at)) =
                (timing.first_message_delta, timing.terminal)
            else {
                panic!("timing arms must be populated: {:?}", timing.events);
            };
            assert!(
                first_delta <= terminal_at,
                "consumer: MessageDelta must not follow the terminal instant"
            );
            let producer_timing = provider
                .take_run_timing(&handle.session_id, &op_id)
                .await
                .expect("producer timing must be captured for actual-dsh proof");
            assert_eq!(
                producer_timing.op_id.as_ref(),
                Some(&op_id),
                "producer timing must belong to this turn"
            );
            let (Some(callback_at), Some(run_completed_at)) = (
                producer_timing.first_callback,
                producer_timing.run_completed,
            ) else {
                panic!("producer timing arms must be populated");
            };
            assert!(
                callback_at < run_completed_at,
                "committed callback must strictly precede Session::run completion                  (callback={callback_at:?}, run_completed={run_completed_at:?})"
            );
            let lead_ms = run_completed_at
                .saturating_duration_since(callback_at)
                .as_millis();
            eprintln!(
                "P1 actual-dsh timing evidence: first callback observed {lead_ms}ms                  (monotonic Instant) before Session::run completion on this host;                  consumer delta lead {}ms before terminal",
                terminal_at.saturating_duration_since(first_delta).as_millis()
            );
            assert_eq!(proxy.records().len(), 1, "one scripted model call");
        }
    };
    with_confirmed_teardown(&provider, handle, &baseline, body).await;
}

/// Record the actual runtime identity without reading credentials: CLI
/// version output, the installed npm package identity (name/version), and
/// the wire protocol server identity from a direct `initialize` handshake
/// under an isolated `HOME/DSH_HOME`.
#[test]
#[allow(clippy::too_many_lines)] // One owned-child identity and cleanup scenario.
fn real_dsh_runtime_identity_is_recorded() {
    let Some(dsh_bin) = real_dsh() else { return };
    let _serial = serial_real_runtime();

    let version_out = Command::new(&dsh_bin)
        .arg("--version")
        .env("DSH_TELEMETRY_DISABLED", "1")
        .output()
        .expect("run dsh --version");
    assert!(version_out.status.success(), "dsh --version must succeed");
    let cli_version = String::from_utf8_lossy(&version_out.stdout)
        .trim()
        .to_string();
    assert!(!cli_version.is_empty(), "a version string is recorded");

    let canonical = std::fs::canonicalize(&dsh_bin).expect("canonical dsh");
    let package_json_path = canonical
        .parent()
        .and_then(Path::parent)
        .map(|dir| dir.join("package.json"))
        .expect("package layout");
    let package_json: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&package_json_path).expect("read package.json"),
    )
    .expect("parse package.json");
    let package_name = package_json["name"].as_str().expect("package name");
    let package_version = package_json["version"].as_str().expect("package version");
    assert_eq!(package_name, "@deepseek-ai/dsh");

    let root = tempfile::tempdir().expect("temp root");
    let home = root.path().join("home");
    let dsh_home = root.path().join("dsh-home");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::create_dir_all(&dsh_home).expect("dsh home");
    let mut guard = ChildGuard::new(
        Command::new(&dsh_bin)
            .args(["--profile", "sdk"])
            .env("HOME", &home)
            .env("DSH_HOME", &dsh_home)
            .env("DSH_TELEMETRY_DISABLED", "1")
            .current_dir(root.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dsh for identity handshake"),
    );
    let mut stdin = guard.child().stdin.take().expect("stdin");
    let mut stdout = guard.child().stdout.take().expect("stdout");
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Read as _;
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match stdout.read(&mut byte) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if byte[0] == b'\n' {
                        let _ = reply_tx.send(String::from_utf8_lossy(&line).into_owned());
                        line.clear();
                    } else {
                        line.push(byte[0]);
                    }
                }
            }
        }
    });
    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "t3-identity",
        "method": "initialize",
        "params": {
            "cwd": root.path().to_string_lossy(),
            "provider": "deepseek-official",
            "model": "deepseek-v4-flash",
        },
    });
    writeln!(stdin, "{initialize}").expect("write initialize");
    stdin.flush().expect("flush");
    let deadline = Instant::now() + Duration::from_secs(60);
    let reply = loop {
        match reply_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                if line.contains("\"t3-identity\"") {
                    break line;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                assert!(Instant::now() < deadline, "initialize reply deadline");
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("dsh exited before the initialize reply")
            }
        }
    };
    let reply: serde_json::Value = serde_json::from_str(&reply).expect("initialize reply JSON");
    let server_name = reply["result"]["serverInfo"]["name"]
        .as_str()
        .expect("server identity name");
    let protocol_version = reply["result"]["serverInfo"]["version"]
        .as_str()
        .expect("server identity version");
    assert_eq!(server_name, "deepseek-harness-sdk-runtime");
    assert_ne!(protocol_version, "");

    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":"t3-bye","method":"shutdown"}}"#
    )
    .expect("write shutdown");
    stdin.flush().expect("flush");
    drop(stdin);
    let exit_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(Some(_status)) = guard.child().try_wait() {
            break;
        }
        assert!(
            Instant::now() <= exit_deadline,
            "dsh did not exit after shutdown + stdin EOF"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    guard.disarm();

    eprintln!(
        "actual dsh runtime identity: cli_version={cli_version} package={package_name}@{package_version} protocol_server={server_name}/{protocol_version} bin={}",
        canonical.display()
    );
}
