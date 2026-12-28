//! V1.16 Command Surface Contract — V2 Target Tests
//!
//! Plan: `2026-05-12-v1.16-command-surface-contract`
//!
//! This file defines the expected V2 command topology (the visible four-group
//! lock plus the canonical subcommand shapes). Every test in this file is an
//! active `#[test]` — there are no `#[ignore]`s: the restructuring landed
//! (v1.193 P2 retired the daemon group, so the target contract now runs for
//! real rather than as a to-be-un-ignored list).
//!
//! The V1.15 current-state snapshot half is gone: it spawned the same binary
//! with the same arguments and asserted a subset of the V2 tests below.

use assert_cmd::Command;

#[path = "common/cli_help.rs"]
mod cli_help;

//
// These define the V2 command surface. Each test asserts that a canonical
// top-level group exists with its expected subcommands. They were `#[ignore]`d
// while the CLI restructuring was pending; every one is now an active `#[test]`
// and the migration list below is kept only as history:
//   - Plan 2 (daemon/acp): `v2_target_daemon_subcommands` (daemon group retired
//     in v1.193 P2) and `v2_target_acp_exists`
//   - Plan 3 (system/platform): `v2_target_system_subcommands`
//     and `v2_target_platform_exists`
//   - Plan 4 (creator/knowledge): `v2_target_creator_subcommands`
//   - Plan 2–4 together: `v2_only_five_visible_command_groups`

/// The shared parser reads only `Commands:` rows: description words, wrapped
/// description lines, sibling rows, a prose `Commands:` mention and the
/// `Options:` section never satisfy a name contract.
#[test]
fn help_parser_reads_only_commands_rows() {
    let help = "\
A page whose description mentions the registry, the agent surfaces and the Commands: heading.

Usage: fake [OPTIONS] [COMMAND]

  early   Row-shaped decoy before the Commands heading

Commands:
  probe   Probe the registry and agent handshake; does not set anything
          registry agent
  unset   Reset a key
  help    Print this message or the help of the given subcommand(s)

Options:
  -v, --verbose  Include debug-level detail

  late    Row-shaped decoy after the Options section
";

    assert_eq!(
        cli_help::help_command_names(help),
        ["probe", "unset", "help"]
    );
    for name in ["probe", "unset", "help"] {
        assert!(
            cli_help::advertises(help, name),
            "row '{name}' must be advertised"
        );
    }
    for word in [
        "registry",
        "agent",
        "handshake",
        "set",
        "--verbose",
        "early",
        "late",
    ] {
        assert!(
            !cli_help::advertises(help, word),
            "'{word}' is description, decoy or Options text, not a row name"
        );
    }
}

/// V2 Target: the user-visible top-level command groups:
/// `acp`, `creator`, `platform`, `system`
///
/// Active since Plans 2-4 completed the CLI restructuring. v1.193 P1-T6
/// removed the hidden top-level `sync` alias and v1.193 P2-T2 removed the
/// `daemon` group with the legacy daemon composition.
///
/// Command-surface lock (`docs/specs/cli/cli-spec.md` §6): hidden retained
/// groups are `preset`, `compute`, `capability`, `ops`, `desktop`. Hiding is
/// `--help`/completion only; the groups stay callable.
#[test]
fn v2_canonical_visible_command_groups() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();

    let v2_groups = ["acp", "creator", "platform", "system"];

    for group in &v2_groups {
        assert!(
            cli_help::advertises(&help_text, group),
            "V2 target: expected top-level group '{group}' in --help"
        );
    }

    let mut top_level = cli_help::help_command_names_checked(&help_text);
    top_level.retain(|name| name != "help");
    let mut expected_top_level = v2_groups.to_vec();
    #[cfg(feature = "connect-host")]
    expected_top_level.push("connect");
    expected_top_level.sort_unstable();
    top_level.sort_unstable();
    assert_eq!(
        top_level, expected_top_level,
        "command-surface lock: root --help must advertise only creator/acp/platform/system (+ feature-gated connect)"
    );

    let hidden_retained_groups = ["preset", "compute", "capability", "ops", "desktop"];
    for group in &hidden_retained_groups {
        assert!(
            !cli_help::advertises(&help_text, group),
            "command-surface lock: hidden retained group '{group}' must not appear in root --help"
        );
        Command::cargo_bin("nexus42")
            .unwrap()
            .args([*group, "--help"])
            .assert()
            .success();
    }

    // These should all be moved under the V2 groups or removed.
    let legacy_commands = [
        "auth",
        "clone",
        "config",
        "context",
        "db",
        "debug",
        "doctor",
        "explore",
        "identity",
        "init",
        "memory",
        "permission",
        "policy",
        "runtime-mode",
        "schedule",
        "session",
        "soul",
        "sync",
        "world",
        "agent",
    ];

    for legacy in &legacy_commands {
        assert!(
            !cli_help::advertises(&help_text, legacy),
            "V2 target: legacy command '{legacy}' should not be a top-level command"
        );
    }
}

/// V2 Target: `creator` command group subcommands (extended).
///
/// Expected: register, status, use, list, pair, unpair, logout,
///   credentials (rotate), workspace (list/create/use/init),
///   soul, memory, kb
///
/// Active since Plan 4 landed the creator/knowledge surface.
#[test]
fn v2_target_creator_subcommands() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();

    for subcmd in &[
        "register",
        "status",
        "use",
        "list",
        "pair",
        "unpair",
        "logout",
        "credentials",
        "workspace",
        "soul",
        "memory",
    ] {
        assert!(
            cli_help::advertises(&help_text, subcmd),
            "V2 creator: expected subcommand '{subcmd}'"
        );
    }
}

/// V2 Target: `platform` top-level command group exists.
///
/// Expected subcommands: auth (login/logout/status), context (assemble-moment),
///   sync (push/pull/status/resolve).
///
/// Active since Plan 3 created the `platform` group. v1.193 P1-T5 removed the
/// deferred `explore` and `publish` leaves along with the `context assemble`
/// guidance leaf, so those names must no longer be advertised.
#[test]
fn v2_target_platform_subcommands() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("platform")
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();

    for subcmd in &["auth", "context", "sync"] {
        assert!(
            cli_help::advertises(&help_text, subcmd),
            "V2 platform: expected subcommand '{subcmd}'"
        );
    }
}

/// V2 Target: `system` command group subcommands (extended).
///
/// Expected: version, doctor, completion,
///   config (get/set/unset/path), debug (dump-workspace), identity, runtime-mode
///
/// Active since Plan 3 extended the `system` group.
#[test]
fn v2_target_system_subcommands() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();

    for subcmd in &[
        "version",
        "doctor",
        "completion",
        "config",
        "debug",
        "identity",
        "runtime-mode",
    ] {
        assert!(
            cli_help::advertises(&help_text, subcmd),
            "V2 system: expected subcommand '{subcmd}'"
        );
    }
}

/// Removed control-plane groups: `acp session`, `acp policy`, and
/// `acp permission` are unknown leaves, not advertised in `acp --help`.
#[test]
fn v2_target_acp_persistent_permission_groups_are_removed() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["acp", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();
    for removed in &["session", "policy", "permission"] {
        assert!(
            !cli_help::advertises(&help_text, removed),
            "removed acp group '{removed}' must not be advertised"
        );
        Command::cargo_bin("nexus42")
            .unwrap()
            .args(["acp", removed])
            .assert()
            .code(2);
    }
}

/// Verify `acp run --help` includes `--run-id` flag.
#[test]
fn acp_run_shows_run_id_flag() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["acp", "run", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();
    assert!(
        help_text.contains("--run-id"),
        "acp run --help must contain --run-id flag"
    );
}

/// AC5 (V1.41 QA blocker): `creator works pool inspiration add --help` must document
/// that the pool is distinct from per-Work `works.inspiration_log`.
#[test]
fn v141_pool_inspiration_help_disambiguates_from_work_log() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["creator", "works", "pool", "inspiration", "add", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();
    assert!(
        help_text.contains("inspiration_log"),
        "AC5: 'creator works pool inspiration add --help' must mention 'inspiration_log' to disambiguate from per-Work log"
    );
}

/// `platform sync push --force` was parsed but ignored: the handler bound the
/// flag as `_` and never consulted precheck, so the option promised a bypass
/// that did not exist. It must be an unknown argument.
#[test]
fn v193_sync_push_force_is_removed() {
    let home = tempfile::tempdir().expect("temp home");
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["platform", "sync", "push", "--force"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unexpected argument '--force'"),
        "sync push --force must be an unexpected argument: {stderr}"
    );
}

/// V1.35 P2: `platform sync --help` shows the four real sync leaves.
#[test]
fn v135_platform_sync_subcommands() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["platform", "sync", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();

    for subcmd in &["pull", "push", "status", "resolve"] {
        assert!(
            cli_help::advertises(&help_text, subcmd),
            "V1.35 platform sync: expected subcommand '{subcmd}'"
        );
    }
    for retired in ["world", "retry"] {
        assert!(
            !cli_help::advertises(&help_text, retired),
            "platform sync must not advertise the retired '{retired}' leaf: {help_text}"
        );
    }
}

/// Plan 2026-09-20-v1.193-p1 (QC1 F-001): root help and `connect --help` must
/// describe the served Connect surface — world-scoped ops, World/module/Actor-
/// gated `compute`, and the two host-level reads — with only `project`/unknown
/// refused. Red at BASE, whose `Commands::Connect` doc called the group a read
/// half and claimed `compute` is refused.
#[cfg(feature = "connect-host")]
#[test]
fn v1193_connect_help_describes_served_compute_surface() {
    fn flattened(args: &[&str]) -> String {
        let output = Command::cargo_bin("nexus42")
            .unwrap()
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(output)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }

    let root = flattened(&["--help"]);
    assert!(
        !root.contains("read half"),
        "root help: Connect must not be described as a read half (F-001)"
    );
    assert!(
        root.contains(
            "peer surface for third-party reasoners \
             (world-scoped ops, gated compute, host-level reads)"
        ),
        "root help: Connect must describe the served set (F-001): {root}"
    );

    let connect = flattened(&["connect", "--help"]);
    for phrase in [
        "peer surface for third-party reasoners (world-scoped ops, gated compute, host-level reads)",
        "`compute` under the stored world/module/actor gates",
        "tools.nexus.list_observed_peers",
        "tools.nexus.list_modules",
        "only `project` and unknown ops are refused (`op_unsupported`)",
    ] {
        assert!(
            connect.contains(phrase),
            "connect help: expected served-surface phrase {phrase:?}: {connect}"
        );
    }
}

/// V1.35 P2: Root `--long-about` mentions `creator works status` and `workspace init`.
#[test]
fn v135_root_long_about_mentions_creator_works_and_workspace() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let help_text = String::from_utf8(output).unwrap();

    assert!(
        help_text.contains("creator works status"),
        "V1.35: root help must mention 'creator works status'"
    );
    assert!(
        help_text.contains("workspace init"),
        "V1.35: root help must mention 'workspace init'"
    );
}

/// v231: the retired `creator kb` / `creator knowledge` / `creator reference`
/// groups are unregistered, so the parser rejects them as unknown subcommands.
#[test]
fn v231_retired_creator_knowledge_and_reference_groups_are_unknown() {
    for group in ["kb", "knowledge", "reference"] {
        Command::cargo_bin("nexus42")
            .unwrap()
            .args(["creator", group, "--help"])
            .assert()
            .code(2);
    }
}

/// Invalid bundle fixture: `preset.initial` names a state that does not
/// exist — the structural defect `loader_validate_manifest_compat` rejects.
/// The directory name must equal `preset.id`.
const INVALID_BUNDLE_YAML: &str = r"
preset:
  id: tiny-broken
  version: 1
  kind: creator
  description: invalid fixture for the local-only validator
  requires_capabilities: []
  run_intents:
    - work_init
  initial: missing_state
  terminal: b
states:
  - id: a
    enter: []
    exit_when: { kind: manual }
    next: b
  - id: b
    terminal: true
";

/// v1.193 P1-T1 (AC1/AC2/AC5): `preset validate <path>` is the sole local
/// validator. An invalid bundle is rejected with the retained validation
/// failure — exit 1 and no local service — while the bundle is left
/// untouched; the removed `preset run` subcommand and `--offline` switch are
/// clap usage errors (exit 2), not silently accepted synonyms — including the
/// preset-id-bearing `--help` shape, which the deleted pre-parse interceptor
/// used to answer with exit 0
/// (`R-V1193-P1T1-PRESET-RUN-HELP-INTERCEPT`).
#[test]
fn preset_validation_rejects_invalid_bundle_without_daemon() {
    let home = tempfile::tempdir().unwrap();
    let bundle = home.path().join("tiny-broken");
    std::fs::create_dir_all(&bundle).unwrap();
    let manifest = bundle.join("preset.yaml");
    std::fs::write(&manifest, INVALID_BUNDLE_YAML).unwrap();
    let before = std::fs::read(&manifest).unwrap();

    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .args(["preset", "validate", bundle.to_str().unwrap()])
        .assert()
        .code(1)
        .get_output()
        .clone();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stdout.contains("Invalid preset"),
        "v1.193 P1-T1: the local validator must report the invalid verdict, got: {stdout}"
    );
    assert!(
        stdout.contains("unknown state"),
        "v1.193 P1-T1: the retained validation failure must survive the cutover, got: {stdout}"
    );
    assert!(
        stderr.contains("preset validation failed"),
        "v1.193 P1-T1: the failure must be the retained validation verdict, not a transport error, got: {stderr}"
    );

    assert_eq!(
        std::fs::read(&manifest).unwrap(),
        before,
        "v1.193 P1-T1: validation must not rewrite the bundle it inspects"
    );
    let entries: Vec<String> = std::fs::read_dir(&bundle)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries,
        vec!["preset.yaml".to_string()],
        "v1.193 P1-T1: validation must not add files to the bundle"
    );

    for args in [
        &["preset", "run", "--help"][..],
        &["preset", "run", "novel-manuscript-audit-review", "--help"][..],
    ] {
        let run = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .args(args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
        assert!(
            stderr.contains("unrecognized subcommand"),
            "v1.193 P1-T1: `{}` must be an unknown subcommand: {stderr}",
            args.join(" ")
        );
        assert!(
            run.stdout.is_empty(),
            "v1.193 P1-T1: `{}` must not render a pre-parse help page: {}",
            args.join(" "),
            String::from_utf8_lossy(&run.stdout)
        );
    }

    let offline = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .args(["preset", "validate", bundle.to_str().unwrap(), "--offline"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&offline.stderr).contains("--offline"),
        "v1.193 P1-T1: `--offline` must be an unexpected argument"
    );
}

/// v1.193 P1-T4 (AC2/AC5): `system debug dump-workspace` is a purely local
/// snapshot. The `daemon_status` block was removed together with its loopback
/// probe, so the configured `daemon_url` is never contacted and the snapshot
/// carries no daemon key.
///
/// Discriminating regression: the fixture points `daemon_url` at a counting
/// loopback trap. Pre-fix, `dump_workspace` built a `DaemonClient` for that URL
/// and issued `/v1/daemon/runtime/health` (observed as a connection) before
/// inserting `daemon_status`; post-fix the dump stays local with zero observed
/// connections and no `daemon_status` entry.
#[test]
fn workspace_dump_never_queries_local_service() {
    use std::io::ErrorKind;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let home = tempfile::tempdir().expect("temp home");
    let cwd = tempfile::tempdir().expect("temp cwd");

    // Accept-and-close: a probe is counted, never answered.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind probe listener");
    listener
        .set_nonblocking(true)
        .expect("nonblocking listener");
    let daemon_url = format!("http://{}", listener.local_addr().expect("probe addr"));
    let probes = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let accept_loop = {
        let probes = Arc::clone(&probes);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        probes.fetch_add(1, Ordering::SeqCst);
                        drop(stream);
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        })
    };

    let nexus_dir = home.path().join(".nexus42");
    std::fs::create_dir_all(&nexus_dir).expect("create .nexus42");
    std::fs::write(
        nexus_dir.join("config.toml"),
        format!("daemon_url = \"{daemon_url}\"\n"),
    )
    .expect("seed config.toml");

    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .current_dir(cwd.path())
        .args(["system", "debug", "dump-workspace"])
        .assert()
        .success()
        .get_output()
        .clone();

    std::thread::sleep(Duration::from_millis(100));
    stop.store(true, Ordering::SeqCst);
    accept_loop.join().expect("join probe listener");

    let stdout = String::from_utf8(output.stdout).expect("utf8 dump");
    let snapshot: serde_json::Value =
        serde_json::from_str(&stdout).expect("dump-workspace emits JSON");
    assert!(
        snapshot.get("config").is_some() && snapshot.get("nexus_home").is_some(),
        "v1.193 P1-T4: the dump must keep the local config and home snapshot: {stdout}"
    );
    assert!(
        snapshot.get("daemon_status").is_none(),
        "v1.193 P1-T4: dump-workspace must not carry a daemon_status block: {stdout}"
    );
    assert_eq!(
        probes.load(Ordering::SeqCst),
        0,
        "v1.193 P1-T4: dump-workspace must not open any connection to the configured local service ({daemon_url})"
    );
}

#[test]
fn retired_system_db_is_unknown() {
    let removed = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["system", "db", "--help"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&removed.stderr).contains("unrecognized subcommand"),
        "`system db` must be an unknown subcommand"
    );
}

#[test]
fn retired_preset_export_ir_is_unknown() {
    let removed = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["preset", "export-ir", "bundle", "--out", "twin.json"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&removed.stderr).contains("unrecognized subcommand"),
        "`preset export-ir` must be an unknown subcommand"
    );
}

#[test]
fn retired_pool_inspiration_archive_is_unknown() {
    let removed = Command::cargo_bin("nexus42")
        .unwrap()
        .args([
            "creator",
            "works",
            "pool",
            "inspiration",
            "archive",
            "npi_1",
        ])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&removed.stderr).contains("unrecognized subcommand"),
        "`creator works pool inspiration archive` must be an unknown subcommand"
    );
}

/// v1.193 P1-T4 (AC2): the daemon-HTTP delta replay leaf is removed while the
/// local dump leaf remains the only `system debug` subcommand.
#[test]
fn system_debug_replay_delta_is_removed() {
    let removed = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["system", "debug", "replay-delta", "delta-1"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert!(
        String::from_utf8_lossy(&removed.stderr).contains("unrecognized subcommand"),
        "v1.193 P1-T4: `system debug replay-delta` must be an unknown subcommand"
    );

    let help = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["system", "debug", "--help"])
        .assert()
        .success()
        .get_output()
        .clone();
    let help_text = String::from_utf8_lossy(&help.stdout).into_owned();
    assert!(
        cli_help::advertises(&help_text, "dump-workspace"),
        "v1.193 P1-T4: `system debug` must retain the local dump leaf: {help_text}"
    );
    assert!(
        !cli_help::advertises(&help_text, "replay-delta"),
        "v1.193 P1-T4: `system debug` must not advertise the removed replay leaf: {help_text}"
    );
}

/// v1.193 P1-T5 (AC2/AC3/AC5): the `platform` group keeps only its real leaves —
/// the cloud transport (`auth` login/logout/status + hidden token, `sync`
/// push/pull/status/resolve) and the local `context assemble-moment`
/// SSOT. The deferred `explore` and `publish` leaves, the exit-2
/// `context assemble` guidance leaf, and the non-functional `sync world` /
/// `sync retry` leaves are gone, and no local launcher or replacement service
/// group took their place.
///
/// Discriminating regression: before this change `platform explore …`,
/// `platform publish` and `platform context assemble --world-id …` all parsed;
/// afterwards each is an unknown subcommand on the real binary. Parser only —
/// the retained groups are exercised through `--help`, so no network call and no
/// credential is involved.
#[allow(clippy::too_many_lines)] // one parser-surface sweep asserted in place
#[test]
fn platform_retains_cloud_groups_without_local_launcher() {
    let home = tempfile::tempdir().expect("temp home");

    let auth = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["platform", "auth", "--help"])
        .assert()
        .success()
        .get_output()
        .clone();
    let auth_help = String::from_utf8_lossy(&auth.stdout).into_owned();
    for leaf in ["login", "logout", "status"] {
        assert!(
            cli_help::advertises(&auth_help, leaf),
            "v1.193 P1-T5: `platform auth` must retain the '{leaf}' leaf: {auth_help}"
        );
    }
    Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["platform", "auth", "token", "--help"])
        .assert()
        .success();

    let sync = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["platform", "sync", "--help"])
        .assert()
        .success()
        .get_output()
        .clone();
    let sync_help = String::from_utf8_lossy(&sync.stdout).into_owned();
    for leaf in ["push", "pull", "status", "resolve"] {
        assert!(
            cli_help::advertises(&sync_help, leaf),
            "v1.193 P1-T5: `platform sync` must retain the '{leaf}' leaf: {sync_help}"
        );
    }
    for leaf in ["world", "retry"] {
        assert!(
            !cli_help::advertises(&sync_help, leaf),
            "platform sync must not advertise the retired '{leaf}' leaf: {sync_help}"
        );
    }

    let context = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["platform", "context", "--help"])
        .assert()
        .success()
        .get_output()
        .clone();
    let context_help = String::from_utf8_lossy(&context.stdout).into_owned();
    assert!(
        cli_help::advertises(&context_help, "assemble-moment"),
        "v1.193 P1-T5: `platform context` must retain the local assemble-moment SSOT: {context_help}"
    );

    let removed: [&[&str]; 9] = [
        &["platform", "explore", "browse"],
        &["platform", "explore", "search"],
        &["platform", "explore", "--help"],
        &["platform", "publish"],
        &["platform", "publish", "--help"],
        &["platform", "context", "assemble", "--world-id", "wld_test"],
        &["platform", "context", "assemble", "--help"],
        &["platform", "sync", "world", "fork"],
        &["platform", "sync", "retry"],
    ];
    for args in removed {
        let output = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .env_remove("NEXUS_API_KEY")
            .args(args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            stderr.contains("unrecognized subcommand"),
            "v1.193 P1-T5: `{}` must be an unknown subcommand: {stderr}",
            args.join(" ")
        );
    }

    let platform = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["platform", "--help"])
        .assert()
        .success()
        .get_output()
        .clone();
    let platform_help = String::from_utf8_lossy(&platform.stdout).into_owned();
    for retained in ["auth", "context", "sync"] {
        assert!(
            cli_help::advertises(&platform_help, retained),
            "v1.193 P1-T5: `platform` must keep the '{retained}' group: {platform_help}"
        );
    }
    for forbidden in [
        "explore", "publish", "assemble", "serve", "service", "launcher", "launch", "daemon",
    ] {
        assert!(
            !cli_help::advertises(&platform_help, forbidden),
            "v1.193 P1-T5: `platform` must not advertise '{forbidden}': {platform_help}"
        );
    }
}

/// v1.193 P1-T6 (AC1/AC2/AC3): the Model A MCP bridge (`mcp serve`), the raw
/// `host-call` debug entry and the hidden top-level `sync` alias are no longer
/// parser entrances — each invocation is an unknown subcommand (clap exit 2),
/// never a local service launcher, a deprecated forwarding alias, or a raw
/// daemon-tool HTTP client. The hidden `ops inspect` operator entry stays
/// callable, and the generic ACP `mcp_servers` descriptor path is covered by
/// the nexus-core host wiring tests (`crates/nexus-core/src/host/agents_hub.rs`).
#[test]
fn retired_operator_entrances_are_unknown() {
    let home = tempfile::tempdir().expect("temp home");

    let removed: [&[&str]; 4] = [
        &["mcp", "serve"],
        &["mcp", "--help"],
        &["host-call", "nexus.context.whoami", "--args", "{}"],
        &["sync", "status"],
    ];
    for args in removed {
        let output = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .args(args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            stderr.contains("unrecognized subcommand"),
            "v1.193 P1-T6: `{}` must be an unknown subcommand: {stderr}",
            args.join(" ")
        );
    }

    Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .args(["ops", "inspect", "--help"])
        .assert()
        .success();
}

/// v1.193 P2-T1 (AC1/AC2/AC5): the incomplete Creator runner (`creator run`,
/// `creator bootstrap`) and the Work execution entrances (`creator works
/// intake`, `creator works resume-chain`, `creator works start`,
/// `creator works create`) are unknown parser entries — not success-shaped
/// stubs, not hidden variants that answer with guidance, and not help pages.
///
/// Discriminating regression: pre-cutover `creator run <preset> --help` exited
/// 0 with the manifest-enriched help page (the deleted
/// `creator_run_preset_help.rs` smoke test) and `creator works start` parsed
/// into a hidden variant whose handler answered exit 1 with a "use bootstrap
/// instead" message; post-cutover every listed invocation is clap's
/// unrecognized-subcommand error (exit 2, empty stdout), while the retained
/// `creator` / `creator works` leaves still parse.
#[test]
fn retired_creator_execution_is_unknown() {
    let home = tempfile::tempdir().expect("temp home");

    let removed: [&[&str]; 8] = [
        &["creator", "run", "novel-writing"],
        &["creator", "run", "--help"],
        &["creator", "bootstrap", "--idea", "a new novel"],
        &["creator", "bootstrap", "--help"],
        &["creator", "works", "intake", "wrk_1"],
        &["creator", "works", "resume-chain", "wrk_1"],
        &["creator", "works", "start", "--idea", "x"],
        &["creator", "works", "create"],
    ];
    for args in removed {
        let output = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .env_remove("NEXUS_API_KEY")
            .args(args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            stderr.contains("unrecognized subcommand"),
            "v1.193 P2-T1: `{}` must be an unknown subcommand: {stderr}",
            args.join(" ")
        );
        assert!(
            output.stdout.is_empty(),
            "v1.193 P2-T1: `{}` must not answer with a success-shaped stub: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout)
        );
    }

    let creator = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["creator", "--help"])
        .assert()
        .success()
        .get_output()
        .clone();
    let creator_names = cli_help::help_command_names(&String::from_utf8_lossy(&creator.stdout));
    for leaf in ["run", "bootstrap"] {
        let advertised = creator_names.iter().any(|name| name == leaf);
        assert!(
            !advertised,
            "v1.193 P2-T1: `creator` must not advertise '{leaf}': {creator_names:?}"
        );
    }
    for leaf in ["works", "register", "status", "list", "world"] {
        assert!(
            creator_names.iter().any(|name| name == leaf),
            "v1.193 P2-T1: `creator` must keep '{leaf}': {creator_names:?}"
        );
    }

    let works = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .args(["creator", "works", "--help"])
        .assert()
        .success()
        .get_output()
        .clone();
    let works_names = cli_help::help_command_names(&String::from_utf8_lossy(&works.stdout));
    for leaf in ["intake", "resume-chain", "start", "create"] {
        let advertised = works_names.iter().any(|name| name == leaf);
        assert!(
            !advertised,
            "v1.193 P2-T1: `creator works` must not advertise '{leaf}': {works_names:?}"
        );
    }
    for leaf in [
        "list",
        "status",
        "use",
        "inspire",
        "reopen",
        "pool",
        "completion-lock",
        "chronology",
        "cron",
    ] {
        assert!(
            works_names.iter().any(|name| name == leaf),
            "v1.193 P2-T1: `creator works` must keep '{leaf}': {works_names:?}"
        );
    }
}

/// v1.193 P2-T2 (AC1/AC4): the whole `daemon` command group (service
/// lifecycle, `ui`/`web`, and the `schedule` orchestration leaves) and the
/// hidden `daemon-run` self-spawn entry are gone from the parser — every
/// invocation is clap's unrecognized-subcommand error (exit 2, empty stdout),
/// never a success-shaped stub, a hidden alias, a replacement `nexus42
/// service` launcher or an HTTP fallback. The retained `creator` / `acp` /
/// `platform` groups still parse, and the root help neither advertises the
/// group nor teaches `nexus42 daemon schedule`.
///
/// Discriminating regression: pre-cutover `daemon --help` printed the daemon
/// group page (exit 0), `daemon status`/`logs`/`ui` reached the loopback
/// daemon HTTP client, `daemon schedule …` parsed the orchestration leaves,
/// `daemon-run [--port …]` booted the runtime in-process, and `nexus42 --help`
/// carried the `nexus42 daemon schedule --preset <id>` long-about line.
#[test]
fn daemon_tree_is_unknown() {
    let home = tempfile::tempdir().expect("temp home");

    let removed: [&[&str]; 15] = [
        &["daemon", "--help"],
        &["daemon", "start"],
        &["daemon", "stop"],
        &["daemon", "restart"],
        &["daemon", "status"],
        &["daemon", "logs"],
        &["daemon", "doctor"],
        &["daemon", "ui"],
        &["daemon", "web"],
        &["daemon", "orchestrate", "run"],
        &["daemon", "schedule", "list"],
        &["daemon", "schedule", "start", "--preset", "novel-writing"],
        &["daemon-run"],
        &["daemon-run", "--help"],
        &["daemon-run", "--port", "8420"],
    ];
    for args in removed {
        let output = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .env_remove("NEXUS_API_KEY")
            .args(args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            stderr.contains("unrecognized subcommand"),
            "v1.193 P2-T2: `{}` must be an unknown subcommand: {stderr}",
            args.join(" ")
        );
        assert!(
            output.stdout.is_empty(),
            "v1.193 P2-T2: `{}` must not answer with a success-shaped stub: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout)
        );
    }

    let root = Command::cargo_bin("nexus42")
        .unwrap()
        .env("HOME", home.path())
        .env_remove("NEXUS_API_KEY")
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .clone();
    let root_help = String::from_utf8_lossy(&root.stdout).into_owned();
    let root_names = cli_help::help_command_names_checked(&root_help);
    assert!(
        !root_names.iter().any(|name| name == "daemon"),
        "v1.193 P2-T2: root help must not advertise the 'daemon' group: {root_names:?}"
    );
    assert!(
        !root_help.contains("daemon schedule"),
        "v1.193 P2-T2: root help must not teach the removed daemon schedule leaf"
    );

    for args in [
        ["creator", "--help"],
        ["acp", "--help"],
        ["platform", "--help"],
    ] {
        Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .env_remove("NEXUS_API_KEY")
            .args(args)
            .assert()
            .success();
    }
}

/// v1.215 P1-T5 (compass D8): the three `creator` leaves whose only required
/// object id is the command's primary target take that id as a positional
/// argument — `world event-add <WORLD_ID>`, `character binding list
/// <CHARACTER_ID>` and `character knowledge list <CHARACTER_ID>`. The old
/// `--world-id` / `--character-id` spellings are removed outright, with no
/// dual form or alias (cli-spec.md:8 「无 no-op alias」), so each old spelling is
/// clap's usage error (exit 2) whose page advertises the new positional.
///
/// Discriminating regression: pre-cutover all three declared the id as a
/// required long flag and accepted no positional, so every assertion below was
/// inverted — the `<ID>` invocation was clap's `unexpected argument` (exit 2)
/// and the `--id` invocation parsed through to the direct-core seam.
#[test]
fn v1215_creator_primary_id_is_positional() {
    let home = tempfile::tempdir().expect("temp home");

    let leaves: [(&[&str], &str, &str); 3] = [
        (
            &["creator", "world", "event-add"],
            "<WORLD_ID>",
            "--world-id",
        ),
        (
            &["creator", "character", "binding", "list"],
            "<CHARACTER_ID>",
            "--character-id",
        ),
        (
            &["creator", "character", "knowledge", "list"],
            "<CHARACTER_ID>",
            "--character-id",
        ),
    ];

    for (leaf, placeholder, removed_flag) in leaves {
        let leaf_label = leaf.join(" ");

        let help = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .env_remove("NEXUS_API_KEY")
            .args(leaf)
            .arg("--help")
            .assert()
            .success()
            .get_output()
            .clone();
        let help_text = String::from_utf8_lossy(&help.stdout).into_owned();
        assert!(
            help_text.contains(placeholder),
            "v1.215 P1-T5: `{leaf_label}` must advertise the {placeholder} positional: {help_text}"
        );
        assert!(
            !help_text.contains(removed_flag),
            "v1.215 P1-T5: `{leaf_label}` must not advertise the removed \
             {removed_flag}: {help_text}"
        );

        let positional = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .env_remove("NEXUS_API_KEY")
            .args(leaf)
            .arg("obj_probe")
            .assert()
            .get_output()
            .clone();
        let positional_stderr = String::from_utf8_lossy(&positional.stderr).into_owned();
        assert!(
            !positional_stderr.contains("unexpected argument"),
            "v1.215 P1-T5: `{leaf_label} <id>` must be accepted by clap: {positional_stderr}"
        );
        assert_eq!(
            positional.status.code(),
            Some(1),
            "v1.215 P1-T5: past clap, `{leaf_label} <id>` reaches the unnamed-creator \
             refusal: {positional_stderr}"
        );
        assert!(
            positional_stderr.contains("Creator not selected"),
            "v1.215 P1-T5: the declared refusal for `{leaf_label} <id>`: {positional_stderr}"
        );

        let old = Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home.path())
            .env_remove("NEXUS_API_KEY")
            .args(leaf)
            .args([removed_flag, "obj_probe"])
            .assert()
            .code(2)
            .get_output()
            .clone();
        let old_stderr = String::from_utf8_lossy(&old.stderr).into_owned();
        assert!(
            old_stderr.contains(removed_flag) && old_stderr.contains(placeholder),
            "v1.215 P1-T5: `{leaf_label} {removed_flag} …` must be a clap usage error \
             naming the new {placeholder} positional: {old_stderr}"
        );
        assert!(
            old.stdout.is_empty(),
            "v1.215 P1-T5: the removed spelling must answer with no stdout: {}",
            String::from_utf8_lossy(&old.stdout)
        );
    }
}
