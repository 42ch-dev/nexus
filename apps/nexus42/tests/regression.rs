//! Regression test suite for V1.2 release gate
//!
//! Covers R1-R3, R5 (R4 already verified in T6)
//!
//! Run with: cargo test --test regression

#[path = "common/cli_help.rs"]
mod cli_help;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

/// Regression R1: Anonymous identity works and sync is blocked in `local_only` mode
#[test]
fn r1_anonymous_identity_e2e() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("create")
        .arg("--kind")
        .arg("anonymous")
        .arg("--name")
        .arg("TestAnon")
        .env("HOME", home)
        .assert()
        .success();

    output
        .stdout(predicate::str::contains("ctr_"))
        .stdout(predicate::str::contains("Created anonymous identity"));

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("show")
        .env("HOME", home)
        .assert()
        .success()
        .stdout(predicate::str::contains("local_only"));

    // `platform sync` is the parser entrance; the top-level alias is gone)
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("platform")
        .arg("sync")
        .arg("push")
        .env("HOME", home)
        .assert()
        .failure()
        .stderr(predicate::str::contains("not available in local_only mode"));
}

/// Regression R1: Anonymous identity shows as active (ephemeral - not persisted)
#[test]
fn r1_anonymous_identity_active_session() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("create")
        .arg("--kind")
        .arg("anonymous")
        .arg("--name")
        .arg("TestAnon")
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("show")
        .env("HOME", home)
        .assert()
        .success()
        .stdout(predicate::str::contains("local_only"));
}

/// Regression R2: Local persistent identity persists across sessions
#[test]
fn r2_persistent_identity_e2e() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("create")
        .arg("--kind")
        .arg("persistent")
        .arg("--name")
        .arg("TestWriter")
        .env("HOME", home)
        .assert()
        .success();

    output.stdout(predicate::str::contains("Created persistent identity"));

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("list")
        .env("HOME", home)
        .assert()
        .success()
        .stdout(predicate::str::contains("TestWriter"));

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("show")
        .env("HOME", home)
        .assert()
        .success()
        .stdout(predicate::str::contains("local_only"));
}

/// Regression R2: Persistent identity persists in `SQLite` state.db
#[test]
fn r2_persistent_identity_config_persists() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("create")
        .arg("--kind")
        .arg("persistent")
        .arg("--name")
        .arg("PersistentUser")
        .env("HOME", home)
        .assert()
        .success();

    let db_path = home.join(".nexus42/state.db");
    assert!(
        db_path.exists(),
        "state.db should exist after creating persistent identity"
    );

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("list")
        .env("HOME", home)
        .assert()
        .success()
        .stdout(predicate::str::contains("PersistentUser"));
}

/// Regression R3: Local truth chain - SOUL → memory → context assembly
#[test]
fn r3_local_truth_chain() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("create")
        .arg("--kind")
        .arg("persistent")
        .arg("--name")
        .arg("TruthChainUser")
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("workspace")
        .arg("init")
        .arg("workspace")
        .arg("--creative-root")
        .arg(&workspace)
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("soul")
        .arg("init")
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("soul")
        .arg("show")
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("memory")
        .arg("create")
        .arg("world_building")
        .arg("--content")
        .arg("Test world setting for fantasy realm")
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("memory")
        .arg("list")
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success()
        .stdout(predicate::str::contains("world_building"));
}

/// Regression R3: context assemble-moment executes without panic or skip
///
/// Validates the clap -h flag collision fix (hint short alias removed)
/// and that assemble-moment runs successfully in a `local_only` workspace.
#[test]
fn r3_context_assemble_moment_executes_without_placeholder_skip() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("create")
        .arg("--kind")
        .arg("persistent")
        .arg("--name")
        .arg("AssembleTestUser")
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("workspace")
        .arg("init")
        .arg("workspace")
        .arg("--creative-root")
        .arg(&workspace)
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("soul")
        .arg("init")
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    // The refusal is now pinned at the CLI exit path by
    // `r3_context_assemble_moment_worldless_refuses` (I-000039), closing the
    // v1.194 P2-T2 finding F-T2-1 coverage gap on
    // `apps/nexus42/src/commands/platform/context.rs:562`.
    let world_out = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("world")
        .arg("create")
        .arg("--title")
        .arg("R3 World")
        .env("HOME", home)
        .current_dir(&workspace)
        .output()
        .expect("world create");
    assert!(
        world_out.status.success(),
        "world create failed: {}",
        String::from_utf8_lossy(&world_out.stderr)
    );
    let world_id = String::from_utf8_lossy(&world_out.stdout)
        .split("World created: ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .expect("created world id")
        .to_string();

    Command::cargo_bin("nexus42")
        .unwrap()
        .args([
            "platform",
            "context",
            "assemble-moment",
            "--world-id",
            &world_id,
            "--max-tokens",
            "1200",
        ])
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();
}

/// Regression R3 (I-000039): a worldless `assemble-moment` fails closed.
///
/// v1.191 P1 T9 made the admitted knowledge view World-scoped: the
/// `creator_view_scope` guard in `commands/platform/context.rs` refuses a
/// missing `--world-id` with "an admitted knowledge view requires a World"
/// instead of widening the read or fabricating a container. Pinned at the CLI
/// exit path so a refactor cannot silently drop the refusal.
#[test]
fn r3_context_assemble_moment_worldless_refuses() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    Command::cargo_bin("nexus42")
        .unwrap()
        .args([
            "system",
            "identity",
            "create",
            "--kind",
            "persistent",
            "--name",
            "WorldlessRefusal",
        ])
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .args([
            "creator",
            "workspace",
            "init",
            "workspace",
            "--creative-root",
        ])
        .arg(&workspace)
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .args(["platform", "context", "assemble-moment"])
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "an admitted knowledge view requires a World",
        ));
}

#[test]
fn r3_soul_validation() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("identity")
        .arg("create")
        .arg("--kind")
        .arg("persistent")
        .arg("--name")
        .arg("SoulValidator")
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("workspace")
        .arg("init")
        .arg("workspace")
        .arg("--creative-root")
        .arg(&workspace)
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("soul")
        .arg("init")
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("soul")
        .arg("validate")
        .env("HOME", home)
        .current_dir(&workspace)
        .assert()
        .success()
        .stdout(predicate::str::contains("valid").or(predicate::str::contains("Valid")));
}

/// Regression R5: Platform sync push blocked in `local_only` mode
#[test]
fn r5_platform_guard_blocks_sync_push() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("set")
        .arg("local_only")
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("platform")
        .arg("sync")
        .arg("push")
        .env("HOME", home)
        .assert()
        .failure()
        .stderr(predicate::str::contains("not available in local_only mode"));
}

/// Regression R5 (v1.193 P2-T12): the deferred `platform explore` leaf was
/// removed in P1-T5, so no `local_only` guard question survives for it — the
/// parser rejects before any runtime-mode branch, and every invocation is
/// clap's unrecognized-subcommand error rather than a help page.
#[test]
fn r5_platform_guard_explore_is_unknown() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("set")
        .arg("local_only")
        .env("HOME", home)
        .assert()
        .success();

    for args in [
        ["platform", "explore", "--help"],
        ["platform", "explore", "browse"],
    ] {
        Command::cargo_bin("nexus42")
            .unwrap()
            .env("HOME", home)
            .args(args)
            .assert()
            .code(2)
            .stdout(predicate::str::is_empty())
            .stderr(predicate::str::contains("unrecognized subcommand"));
    }
}

/// Regression R5: local sync status works in `local_only` mode
#[test]
fn r5_platform_guard_sync_status_works() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("set")
        .arg("local_only")
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("platform")
        .arg("sync")
        .arg("status")
        .env("HOME", home)
        .assert()
        .success()
        .stdout(predicate::str::contains("Sync Status"));
}

#[test]
fn r5_local_only_mode_persists() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("set")
        .arg("local_only")
        .env("HOME", home)
        .assert()
        .success();

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("system")
        .arg("runtime-mode")
        .arg("show")
        .env("HOME", home)
        .assert()
        .success()
        .stdout(predicate::str::contains("local_only"));
}

/// Verify `creator memory pending list --help` returns usage without error.
#[test]
fn v1_29_pending_list_help() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("memory")
        .arg("pending-list")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("pending-list"));
}

/// Verify `creator memory pending show --help` returns usage without error.
#[test]
fn v1_29_pending_show_help() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("memory")
        .arg("pending-show")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("PENDING_ID"));
}

/// Verify `creator memory pending dismiss --help` returns usage without error.
#[test]
fn v1_29_pending_dismiss_help() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("memory")
        .arg("pending-dismiss")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("PENDING_ID"));
}

/// Verify `creator memory --help` shows pending subcommands.
#[test]
fn v1_29_memory_help_shows_pending_commands() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("creator")
        .arg("memory")
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8(output).unwrap();
    for sub in ["pending-list", "pending-show", "pending-dismiss"] {
        assert!(
            cli_help::advertises(&help, sub),
            "creator memory --help must list '{sub}': {help}"
        );
    }
}
