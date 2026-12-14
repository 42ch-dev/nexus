//! C-111: the REAL `nexus42` binary's `creator memory list|show` reads the
//! PINNED provider selected in `[memory_provider]`.
//!
//! The local arm spawns the actual binary against a hermetic `HOME` and asserts
//! the pinned local provider serves the row. Without the non-default
//! `memory-remote` feature a second test asserts a remote pin refuses without
//! reading local; with that feature enabled only the local arm runs.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const WORKSPACE: &str = "default";
const SLUG: &str = "c111-pinned-memory";
const KIND: &str = "story_summary";
const BODY: &str = "C111MARKER the pinned provider served this row to the real CLI";
#[cfg(not(feature = "memory-remote"))]
const CREDENTIAL_ID: &str = "cred-c111-remote";
/// Bound on one spawned CLI child, covering startup, dial and output drain.
const CLI_BOUND: Duration = Duration::from_secs(180);
/// Bound on observing a killed/errored child's exit status (never a bare wait).
const SETTLE_BOUND: Duration = Duration::from_secs(5);

#[path = "common/cli_support.rs"]
mod cli_support;
#[path = "common/direct.rs"]
mod direct;
#[path = "common/direct_actor.rs"]
mod direct_actor;

use cli_support::{stderr, stdout};
use direct_actor::DirectActor;

/// Spawn the real binary and bound the WHOLE child/output lifecycle.
///
/// Child output goes to regular temp files (not inherited pipes), so a
/// descendant that keeps an inherited pipe open can never block the test after
/// the direct child exits or is killed. On timeout the direct child is killed
/// and reaped before the failure is returned; a normal exit is already reaped
/// by `try_wait`.
fn run_cli(home: &Path, args: &[&str]) -> Result<Output, String> {
    run_cli_with(home, args, CLI_BOUND)
}

fn run_cli_with(home: &Path, args: &[&str], bound: Duration) -> Result<Output, String> {
    let mut out_file = tempfile::tempfile().map_err(|error| format!("stdout temp: {error}"))?;
    let mut err_file = tempfile::tempfile().map_err(|error| format!("stderr temp: {error}"))?;
    let child_out = out_file
        .try_clone()
        .map_err(|error| format!("stdout clone: {error}"))?;
    let child_err = err_file
        .try_clone()
        .map_err(|error| format!("stderr clone: {error}"))?;

    let mut child = Command::new(env!("CARGO_BIN_EXE_nexus42"))
        .args(args)
        .env("HOME", home)
        .env("RUST_LOG", "off")
        .stdin(Stdio::null())
        .stdout(Stdio::from(child_out))
        .stderr(Stdio::from(child_err))
        .spawn()
        .map_err(|error| format!("spawn nexus42 {args:?}: {error}"))?;

    let deadline = Instant::now() + bound;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                return Err(settle_failed_child(
                    &mut child,
                    &format!("wait nexus42 {args:?}: {error}"),
                ));
            }
        }
        if Instant::now() >= deadline {
            return Err(settle_failed_child(
                &mut child,
                &format!("nexus42 {args:?} exceeded {bound:?}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    };

    let mut stdout = Vec::new();
    out_file
        .seek(SeekFrom::Start(0))
        .map_err(|error| format!("seek stdout: {error}"))?;
    out_file
        .read_to_end(&mut stdout)
        .map_err(|error| format!("read stdout: {error}"))?;
    let mut stderr = Vec::new();
    err_file
        .seek(SeekFrom::Start(0))
        .map_err(|error| format!("seek stderr: {error}"))?;
    err_file
        .read_to_end(&mut stderr)
        .map_err(|error| format!("read stderr: {error}"))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Settle an owned child after a wait/timeout failure without an unbounded
/// `wait()`. `kill` and every later `try_wait` are checked; the message never
/// claims "reaped" unless an exit status was actually observed, and an OS
/// failure is preserved verbatim.
fn settle_failed_child(child: &mut std::process::Child, context: &str) -> String {
    let kill_error = child.kill().err().map(|error| error.to_string());
    let deadline = Instant::now() + SETTLE_BOUND;
    let mut exit_seen = false;
    let mut wait_error = None;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                exit_seen = true;
                break;
            }
            Ok(None) => {}
            Err(error) => {
                wait_error = Some(error.to_string());
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let outcome = match (&kill_error, &wait_error, exit_seen) {
        (None, None, true) => "child killed and reaped".to_string(),
        (Some(kill), None, true) => format!(
            "kill failed ({kill}); the child had already exited and its status was reaped"
        ),
        (Some(kill), None, false) => format!(
            "kill failed ({kill}); no exit observed within {SETTLE_BOUND:?}; child NOT confirmed reaped"
        ),
        (None, None, false) => format!(
            "kill issued, but no exit observed within {SETTLE_BOUND:?}; child NOT confirmed reaped"
        ),
        (None, Some(wait), _) => {
            format!("wait failed ({wait}); child reaped state unknown")
        }
        (Some(kill), Some(wait), _) => format!(
            "kill failed ({kill}) and wait failed ({wait}); child NOT confirmed reaped"
        ),
    };
    format!("{context}; {outcome}")
}

fn cli_ok(home: &Path, args: &[&str]) -> Output {
    let output = run_cli(home, args).unwrap_or_else(|error| panic!("{error}"));
    assert!(output.status.success(), "cli {args:?}: {}", stderr(&output));
    output
}

/// The provider's physical markdown projection files for this workspace.
fn provider_store(home: &Path, creator: &str) -> PathBuf {
    nexus_home_layout::operational_workspace_dir(home, creator, WORKSPACE).join("memory-store")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c_111_creator_cli_uses_pinned_provider_local() {
    let actor = DirectActor::new().await;
    let home = actor.home();
    let creator = actor.creator_id();

    cli_ok(
        home,
        &[
            "creator",
            "memory",
            "create",
            SLUG,
            "--kind",
            KIND,
            "--content",
            BODY,
        ],
    );

    let store = provider_store(home, creator);
    let projections = walk_markdown(&store);
    assert_eq!(
        projections.len(),
        1,
        "one provider record projection: {projections:?}"
    );
    let published = std::fs::read_to_string(store.join(&projections[0])).expect("readable");
    assert!(
        published.contains(BODY),
        "the projection carries the body: {published}"
    );
    assert!(
        published.contains("kind:"),
        "the projection has kind frontmatter"
    );
    assert!(
        !legacy_memory_dir(home, creator).exists(),
        "the CLI writes no legacy long-term memory file"
    );

    let list = stdout(&cli_ok(home, &["creator", "memory", "list"]));
    assert!(list.contains(SLUG), "list shows the provider row: {list}");
    assert!(list.contains(KIND), "list shows the kind: {list}");
    assert!(
        list.contains("1 memories"),
        "list counts one provider row: {list}"
    );

    let show = stdout(&cli_ok(home, &["creator", "memory", "show", SLUG]));
    assert!(show.contains(&format!("slug: {SLUG}")), "show: {show}");
    assert!(
        show.contains(&format!("memory_kind: {KIND}")),
        "show: {show}"
    );
    assert!(
        show.contains("memory_id: "),
        "show carries the provider id: {show}"
    );
    assert!(show.contains(BODY), "show serves the provider body: {show}");
}

fn legacy_memory_dir(home: &Path, creator: &str) -> PathBuf {
    home.join(".nexus42")
        .join("creators")
        .join(creator)
        .join("memory")
        .join("long-term")
}

fn walk_markdown(root: &Path) -> Vec<String> {
    fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(root, &path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
                out.push(
                    path.strip_prefix(root)
                        .unwrap_or(&path)
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = Vec::new();
    collect(root, root, &mut out);
    out.sort();
    out
}

#[cfg(not(feature = "memory-remote"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c_111_remote_selection_without_client_refuses_and_never_reads_local() {
    let actor = DirectActor::new().await;
    let home = actor.home();
    let creator = actor.creator_id();

    cli_ok(
        home,
        &[
            "creator",
            "memory",
            "create",
            SLUG,
            "--kind",
            KIND,
            "--content",
            BODY,
        ],
    );
    assert_eq!(walk_markdown(&provider_store(home, creator)).len(), 1);

    cli_ok(
        home,
        &[
            "creator",
            "memory",
            "provider",
            "use",
            "remote",
            "--space-id",
            "space-alpha",
            "--credential-id",
            CREDENTIAL_ID,
            "--connect-endpoint",
            "ws://127.0.0.1:9",
            "--remote-pubkey-hex",
            &"01".repeat(32),
            "--allowlist",
            "12D3KooWPeer",
        ],
    );
    let refused =
        run_cli(home, &["creator", "memory", "list"]).unwrap_or_else(|error| panic!("{error}"));
    assert!(!refused.status.success(), "the remote pin refuses");
    let err = stderr(&refused);
    assert!(err.contains("memory_remote_disabled"), "refusal: {err}");
    assert!(!stdout(&refused).contains(BODY), "no local fallback row");
    let shown = run_cli(home, &["creator", "memory", "show", SLUG])
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(!shown.status.success(), "the remote pin refuses show too");
    assert!(
        !stdout(&shown).contains(BODY),
        "no local fallback body on show"
    );
}
