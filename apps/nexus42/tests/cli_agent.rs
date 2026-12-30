//! Integration Tests — CLI ACP Command Output.
//!
//! Tests that the `nexus42 acp` commands produce correct output
//! in various formats (text and JSON).

use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::TempDir;

#[path = "common/cli_help.rs"]
mod cli_help;

/// Agent id the seeded registry cache advertises.
const CACHED_AGENT_ID: &str = "fixture-agent";
/// Version of that agent in the seeded manifest.
const CACHED_AGENT_VERSION: &str = "9.9.9";
/// Registry manifest version in the seeded cache.
const REGISTRY_VERSION: &str = "1.0.0";

/// Seed a fresh ACP registry cache under `home`, so `acp registry list` serves
/// `registry/cache.json` instead of reaching the CDN.
fn seed_registry_cache(home: &Path) {
    let cache_dir = home.join(".nexus42").join("registry");
    std::fs::create_dir_all(&cache_dir).expect("create registry cache dir");

    let manifest = serde_json::json!({
        "version": REGISTRY_VERSION,
        "agents": [{
            "id": CACHED_AGENT_ID,
            "name": "Fixture Agent",
            "version": CACHED_AGENT_VERSION,
            "description": "hermetic registry fixture",
            "distribution": { "npx": { "package": "@fixture/agent" } },
        }],
    });
    std::fs::write(cache_dir.join("cache.json"), manifest.to_string()).expect("write cache.json");

    let meta = serde_json::json!({
        "fetched_at": chrono::Utc::now().to_rfc3339(),
        "registry_version": REGISTRY_VERSION,
    });
    std::fs::write(cache_dir.join("cache_meta.json"), meta.to_string())
        .expect("write cache_meta.json");
}

#[test]
fn acp_registry_list_json_format() {
    let tmp = TempDir::new().expect("Failed to create temp dir");
    seed_registry_cache(tmp.path());

    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("registry")
        .arg("list")
        .arg("--format")
        .arg("json")
        .env("HOME", tmp.path())
        .output()
        .expect("Failed to execute command");

    assert!(
        output.status.success(),
        "acp registry list --format json failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value =
        serde_json::from_str(&stdout).expect("registry list --format json emits JSON");

    assert_eq!(json["registry_version"], REGISTRY_VERSION);
    let agents = json["agents"]
        .as_array()
        .expect("agents should be an array");
    let agent = agents
        .iter()
        .find(|agent| agent["id"] == CACHED_AGENT_ID)
        .expect("cached agent should be listed");
    assert_eq!(agent["name"], "Fixture Agent");
    assert_eq!(agent["version"], CACHED_AGENT_VERSION);
}

#[test]
fn acp_registry_inspect_shows_help() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("registry")
        .arg("inspect")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("inspect"))
        .stdout(predicate::str::contains("<AGENT_REF>"));
}

#[test]
fn acp_registry_inspect_unknown_agent() {
    let tmp = TempDir::new().expect("Failed to create temp dir");

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("registry")
        .arg("inspect")
        .arg("nonexistent-agent-xyz")
        .env("HOME", tmp.path())
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found").or(predicate::str::contains("error")));
}

#[test]
fn acp_probe_shows_help() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("probe")
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("probe"))
        .stdout(predicate::str::contains("--registry"))
        .stdout(predicate::str::contains("--agent"));
}

/// v1.193 P1-T4: the daemon-health leaves `status` and `doctor` are removed
/// from the group; the local ACP parser groups survive.
#[test]
fn acp_command_group_shows_subcommands() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("--help")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8_lossy(&output);
    for subcmd in ["probe", "registry", "agent", "run"] {
        assert!(
            cli_help::advertises(&help, subcmd),
            "acp help must advertise '{subcmd}': {help}"
        );
    }
    for removed in ["session", "policy", "permission"] {
        assert!(
            !cli_help::advertises(&help, removed),
            "acp help must not advertise removed '{removed}': {help}"
        );
    }
}

#[test]
fn acp_registry_list_invalid_format() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("registry")
        .arg("list")
        .arg("--format")
        .arg("invalid-format")
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid").or(predicate::str::contains("error")));
}

#[test]
fn acp_registry_list_explicit_text_format() {
    let tmp = TempDir::new().expect("Failed to create temp dir");
    seed_registry_cache(tmp.path());

    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("registry")
        .arg("list")
        .arg("--format")
        .arg("text")
        .env("HOME", tmp.path())
        .output()
        .expect("Failed to execute command");

    assert!(
        output.status.success(),
        "acp registry list --format text failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("ID") && stdout.contains("VERSION"),
        "text format should render the table header: {stdout}"
    );
    assert!(
        stdout.contains(CACHED_AGENT_ID),
        "text format should list the cached agent: {stdout}"
    );
    assert!(
        stdout.contains(CACHED_AGENT_VERSION),
        "text format should list the cached agent version: {stdout}"
    );
    assert!(
        stdout.contains(&format!("(registry v{REGISTRY_VERSION})")),
        "text format should report the registry version: {stdout}"
    );
}

#[test]
fn acp_agent_use_success() {
    let tmp = TempDir::new().expect("Failed to create temp dir");

    let nexus_home = tmp.path().join(".nexus42");
    std::fs::create_dir_all(&nexus_home).expect("create nexus home");

    let config_content = r#"active_creator_id = "ctr_test"
[active_workspace_slug_by_creator]
ctr_test = "default"
"#;
    std::fs::write(nexus_home.join("config.toml"), config_content).expect("write config");

    let ws_dir = nexus_home
        .join("creators")
        .join("ctr_test")
        .join("workspaces")
        .join("default");
    std::fs::create_dir_all(&ws_dir).expect("create workspace dir");

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("agent")
        .arg("use")
        .arg("claude-acp")
        .env("HOME", tmp.path())
        .assert()
        .success()
        .stdout(predicate::str::contains("Default agent set to: claude-acp"));

    let config_file = ws_dir.join("acp-default-agent.toml");
    assert!(config_file.exists(), "Config file should exist");
    let content = std::fs::read_to_string(&config_file).expect("read config");
    assert!(content.contains("schema_version = 1"));
    assert!(content.contains("default_agent_ref = \"claude-acp\""));
}

#[test]
fn acp_agent_use_requires_arg() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("agent")
        .arg("use")
        .assert()
        .failure();
}

#[test]
fn acp_agent_use_persistence() {
    let tmp = TempDir::new().expect("Failed to create temp dir");

    let nexus_home = tmp.path().join(".nexus42");
    std::fs::create_dir_all(&nexus_home).expect("create nexus home");

    let config_content = r#"active_creator_id = "ctr_persist"
[active_workspace_slug_by_creator]
ctr_persist = "default"
"#;
    std::fs::write(nexus_home.join("config.toml"), config_content).expect("write config");

    let ws_dir = nexus_home
        .join("creators")
        .join("ctr_persist")
        .join("workspaces")
        .join("default");
    std::fs::create_dir_all(&ws_dir).expect("create workspace dir");

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("agent")
        .arg("use")
        .arg("my-test-agent@1.0")
        .env("HOME", tmp.path())
        .assert()
        .success();

    let config_file = ws_dir.join("acp-default-agent.toml");
    let content = std::fs::read_to_string(&config_file).expect("read config");
    assert!(content.contains("my-test-agent@1.0"));

    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("acp")
        .arg("agent")
        .arg("use")
        .arg("other-agent")
        .env("HOME", tmp.path())
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Default agent set to: other-agent",
        ));

    let content_after = std::fs::read_to_string(&config_file).expect("read config after");
    assert!(content_after.contains("other-agent"));
    assert!(!content_after.contains("my-test-agent"));
}

/// v1.193 P1-T4 (AC2/AC5): the daemon-health leaf `acp status` (loopback
/// `DaemonClient` probe) and the dead `session`/`policy`/`permission`
/// control-plane groups are removed — unknown, not hidden. `acp doctor` is
/// retained as local `agents-hub` harness diagnostics (not a loopback daemon
/// probe) and must parse.
#[test]
fn acp_daemon_health_leaves_are_unknown_and_retained_groups_parse() {
    for leaf in ["status", "session", "policy", "permission"] {
        Command::cargo_bin("nexus42")
            .unwrap()
            .args(["acp", leaf])
            .assert()
            .code(2)
            .stderr(predicate::str::contains("unrecognized subcommand"));
    }

    Command::cargo_bin("nexus42")
        .unwrap()
        .args(["acp", "doctor", "--help"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--json"));

    for args in [["acp", "registry", "--help"], ["acp", "agent", "--help"]] {
        Command::cargo_bin("nexus42")
            .unwrap()
            .args(args)
            .assert()
            .success();
    }
}

/// Test `nexus42 --help` no longer shows agent/session/policy/permission as top-level.
#[test]
fn help_no_longer_shows_old_top_level_commands() {
    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .arg("--help")
        .output()
        .expect("Failed to execute command");

    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        !stdout.contains("Agent management (ACP integration)"),
        "Old 'Agent' help text should be removed"
    );
    assert!(
        !stdout.contains("Permission policy management (ACP-R7)"),
        "Old 'Policy' help text should be removed"
    );
    assert!(
        !stdout.contains("Agent-scoped permission management"),
        "Old 'Permission' help text should be removed"
    );
}

#[test]
fn help_shows_acp_top_level() {
    Command::cargo_bin("nexus42")
        .unwrap()
        .arg("--help")
        .assert()
        .success()
        .stdout(predicate::str::contains("ACP capability plane"));
}

#[test]
fn acp_doctor_json_with_verbose_emits_valid_json_stdout() {
    let tmp = TempDir::new().expect("Failed to create temp dir");

    let output = Command::cargo_bin("nexus42")
        .unwrap()
        .args(["--verbose", "acp", "doctor", "--json"])
        .env("HOME", tmp.path())
        .output()
        .expect("Failed to execute command");

    assert!(
        output.status.success(),
        "acp doctor --json with --verbose failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "stdout must be valid JSON even with --verbose: {err}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        )
    });
    assert!(
        parsed["entries"].is_array(),
        "doctor JSON report must contain entries array: {parsed}"
    );
}
