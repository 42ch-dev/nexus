//! Cross-platform assessment of the `agents-hub 0.6.0` DSH launch path under
//! `deepseek-harness-sdk 0.2.6` (Windows dsh launch risk).
//!
//! The 0.2.6 SDK rejects non-PE Windows launch programs (`.cmd`/`.ps1` shims)
//! inside `deepseek_harness_sdk::runtime::resolve_runtime`, which the old
//! `nexus-agent-host` adapter called. `agents-hub`'s `DshDriver` only consumes
//! the SDK's protocol types; it discovers and spawns the runtime through its
//! own PATH scan (PATHEXT on Windows), `VerifiedRuntime::verify`, and
//! `Supervisor` (`CREATE_NO_WINDOW` + Job Object on Windows, batch-argv
//! validation for `.cmd`/`.bat`).
//!
//! This fixture drives that exact path with a hermetic stdio stub and no live
//! provider: discovery finds `dsh` (Windows: `dsh.cmd`), `DshDriver::probe`
//! spawns `--profile sdk --dump-config` and then `--profile sdk`, and the stub
//! records the argv it actually received.

#![cfg(feature = "provider-host")]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use agents_hub::{
    AgentsHub, Discovered, Discovery, DshDriver, HostAuthStatus, ProbeEnv, SessionProfile,
};

const STUB: &str = r#"import json, os, sys

here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "argv.log"), "a", encoding="utf-8") as handle:
    handle.write(json.dumps(sys.argv[1:]) + "\n")

if "--dump-config" in sys.argv:
    print("- id: agent-default-model")
    print("  name: '@deepseek-ai/dsh-agent-default-model'")
    print("  config:")
    print("    provider: fixture-provider")
    print("    model: fixture-model")
    sys.exit(0)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        request = json.loads(line)
    except ValueError:
        continue
    if request.get("method") == "initialize":
        print(
            json.dumps(
                {
                    "jsonrpc": "2.0",
                    "id": request.get("id"),
                    "result": {
                        "serverInfo": {
                            "name": "deepseek-harness-sdk-runtime",
                            "version": "fixture",
                        }
                    },
                }
            ),
            flush=True,
        )
"#;

/// Resolves a directly executable Python interpreter for the stub wrapper.
fn python_interpreter() -> PathBuf {
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[
            ("py", &["-3", "-c", "import sys; print(sys.executable)"]),
            ("python", &["-c", "import sys; print(sys.executable)"]),
        ]
    } else {
        &[("python3", &["-c", "import sys; print(sys.executable)"])]
    };
    for (program, args) in candidates {
        let output = Command::new(program).args(*args).output();
        if let Ok(output) = output {
            if output.status.success() {
                let path = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if !path.is_empty() {
                    return PathBuf::from(path);
                }
            }
        }
    }
    panic!("python interpreter is unavailable for the dsh launch fixture");
}

fn write_executable(path: &Path, contents: &str) {
    std::fs::write(path, contents).expect("write fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("set executable");
    }
}

/// Writes the stub and its launchable entry point into `dir`.
///
/// Unix: a `dsh` shell wrapper (`#!/bin/sh`) exec'ing the resolved Python
/// interpreter. Windows: `dsh_stub.py` plus a `dsh.cmd` batch wrapper, the
/// exact non-PE shim shape `deepseek-harness-sdk 0.2.6` rejects.
fn install_fixture(dir: &Path) -> PathBuf {
    let python = python_interpreter();
    let script = dir.join("dsh_stub.py");
    std::fs::write(&script, STUB).expect("write dsh stub");
    #[cfg(unix)]
    {
        let _ = python;
        let launcher = dir.join("dsh");
        write_executable(
            &launcher,
            &format!(
                "#!/bin/sh\nexec {} {} \"$@\"\n",
                shell_quote(&python.to_string_lossy()),
                shell_quote(&script.to_string_lossy()),
            ),
        );
        launcher
    }
    #[cfg(windows)]
    {
        let launcher = dir.join("dsh.cmd");
        std::fs::write(
            &launcher,
            format!(
                "@echo off\r\n\"{}\" \"{}\" %*\r\n",
                python.display(),
                script.display()
            ),
        )
        .expect("write dsh.cmd wrapper");
        launcher
    }
}

#[cfg(unix)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn probe_env(home: &Path, fixture_dir: &Path) -> ProbeEnv {
    let mut env = ProbeEnv::current();
    env.home = home.to_path_buf();
    // windows-latest runners cold-start the stub shim much slower than unix CI,
    // so the test probe budget is raised there without touching production defaults.
    env.deadline = std::time::Duration::from_secs(if cfg!(windows) { 60 } else { 10 });
    let mut vars = HashMap::new();
    vars.insert(
        "PATH".to_owned(),
        fixture_dir.to_string_lossy().into_owned(),
    );
    #[cfg(windows)]
    vars.insert("PATHEXT".to_owned(), ".COM;.EXE;.BAT;.CMD".to_owned());
    env.env = vars;
    env
}

fn batch_hazard(argument: &str) -> bool {
    argument.chars().any(|ch| {
        matches!(
            ch,
            '&' | '|' | '<' | '>' | '^' | '%' | '!' | '"' | '\r' | '\n'
        )
    })
}

#[tokio::test]
async fn dsh_launch_discovery_and_probe_use_agents_hub_supervisor_and_sealed_argv() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let home = tmp.path().join("home");
    let workspace = tmp.path().join("workspace");
    let fixture_dir = tmp.path().join("bin");
    for dir in [&home, &workspace, &fixture_dir] {
        std::fs::create_dir_all(dir).expect("fixture dir");
    }
    let launcher = install_fixture(&fixture_dir);
    let expected_name = if cfg!(windows) { "dsh.cmd" } else { "dsh" };
    assert_eq!(
        launcher.file_name().and_then(|name| name.to_str()),
        Some(expected_name)
    );

    let manifest = Discovery::builtin_manifest().expect("built-in manifest");
    let hub = AgentsHub::with_drivers(vec![std::sync::Arc::new(DshDriver::new())], &workspace)
        .with_manifest(manifest.clone());
    let env = probe_env(&home, &fixture_dir);
    let report = hub.discover(&env).await.expect("dsh discovery");
    let classification = report.classify(&manifest);
    let handle = classification
        .entries
        .iter()
        .find_map(|(id, verdict)| match (id.as_str(), verdict) {
            ("dsh", Discovered::Verified(handle)) => Some(handle.clone()),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "dsh fixture must resolve as verified: {:?}",
                classification.entries
            )
        });

    // On Windows this proves the `.cmd` shim passed agents-hub's own trust
    // verification (DACL/owner, no PE requirement) rather than the SDK 0.2.6
    // `validate_launch_program` gate.
    let resolved = hub
        .registry()
        .resolve(&handle)
        .expect("resolved verified runtime");
    assert_eq!(
        resolved
            .canonical
            .file_name()
            .and_then(|name| name.to_str()),
        Some(expected_name),
        "canonical launch target: {}",
        resolved.canonical.display()
    );

    let probe = hub
        .probe_for(&handle, SessionProfile::Agentic)
        .await
        .expect("dsh probe handshake");
    assert_eq!(probe.host_auth, HostAuthStatus::Unobserved);

    let log = std::fs::read_to_string(fixture_dir.join("argv.log")).expect("argv log");
    let invocations: Vec<Vec<String>> = log
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).expect("argv json"))
        .collect();
    assert_eq!(invocations.len(), 2, "argv log: {invocations:?}");
    for argv in &invocations {
        assert_eq!(
            &argv[..2],
            ["--profile".to_owned(), "sdk".to_owned()],
            "sealed launch argv: {argv:?}"
        );
        for argument in argv {
            assert!(
                !batch_hazard(argument),
                "launch argv must stay batch-safe: {argument:?}"
            );
        }
    }
    let dump_config = invocations
        .iter()
        .filter(|argv| argv.iter().any(|arg| arg == "--dump-config"))
        .count();
    assert_eq!(
        dump_config, 1,
        "one model-discovery invocation: {invocations:?}"
    );
    let handshake = invocations
        .iter()
        .find(|argv| !argv.iter().any(|arg| arg == "--dump-config"))
        .expect("handshake invocation");
    assert_eq!(handshake, &vec!["--profile".to_owned(), "sdk".to_owned()]);
}
