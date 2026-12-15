//! Shared operational path layout (`ADR-014`) under the user home directory.
//!
//! Used by `nexus42` CLI, the `nexus-core`/`nexus-core-node` host stack, and local persistence/execution crates so `SQLite` and workspace dirs resolve identically.

use std::path::{Path, PathBuf};

/// Device ID generation and persistence (`~/.nexus42/device-id`, UUID v4).
///
/// V1.148 P3 N-C0: moved here from `nexus-cloud-sync` so the path-layout SSOT
/// also owns the value; `nexus-cloud-sync::device_id` re-exports it.
pub mod active_context;
pub mod config_lock;
pub mod device_id;
pub mod strategy_intake;
/// Shared ACP run/capability-call trace writer (`acp/runs/<run_id>/trace.jsonl`).
pub mod trace;

pub use active_context::MemoryProviderConfig;

const NEXUS_DIR: &str = ".nexus42";

/// Create the `~/.nexus42/` system directory layout and config skeleton if they
/// do not exist. Safe to call repeatedly — existing files are not overwritten.
///
/// Creates the following structure:
///
/// ```text
/// ~/.nexus42/
/// ├── config.toml          (empty/absent → default empty)
/// ├── skills/              (embedded skill sync target)
/// ├── presets/             (user-installed presets)
/// ├── modules/             (user-installed WASM modules)
/// ├── tls/                 (TLS cert + key)
/// ├── shared/              (global shared DB)
/// ├── acp/runs/            (ACP run trace storage)
/// └── rules/               (user writing-craft rules)
/// ```
///
/// If `config.toml` does not exist, an empty default is published through the
/// same atomic publisher every other writer uses
/// ([`config_lock::publish_document`]), so a failed first publication leaves no
/// document and no staging residue instead of exposing a truncated skeleton.
///
/// # Errors
///
/// Returns an I/O error if directory creation or config publication fails. A
/// failed publication is never swallowed and never reported as success.
pub fn ensure_system_layout(nexus_home: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(nexus_home)?;

    std::fs::create_dir_all(nexus_home.join("skills"))?;
    std::fs::create_dir_all(nexus_home.join("presets"))?;
    std::fs::create_dir_all(nexus_home.join("modules"))?;
    std::fs::create_dir_all(nexus_home.join("tls"))?;
    std::fs::create_dir_all(nexus_home.join("shared"))?;
    std::fs::create_dir_all(nexus_home.join("acp").join("runs"))?;
    std::fs::create_dir_all(nexus_home.join("rules"))?;

    let toml_path = nexus_home.join("config.toml");
    let json_path = nexus_home.join("config.json");
    if !toml_path.exists() && !json_path.exists() {
        #[cfg(test)]
        tests::after_existence_check(nexus_home);
        let _lock = config_lock::acquire(nexus_home)?;
        if !toml_path.exists() && !json_path.exists() {
            config_lock::publish_document(nexus_home, "")?;
        }
    }

    Ok(())
}

/// Resolve `~/.nexus42` from the user's home directory.
#[must_use]
pub fn nexus_root_from_home(home: &Path) -> PathBuf {
    home.join(NEXUS_DIR)
}

/// `$HOME/.nexus42/creators/<creator_id>/workspaces/`
#[must_use]
pub fn creator_workspaces_root(home: &Path, creator_id: &str) -> PathBuf {
    nexus_root_from_home(home)
        .join("creators")
        .join(creator_id)
        .join("workspaces")
}

/// `$HOME/.nexus42/creators/<creator_id>/workspaces/<workspace_slug>/`
#[must_use]
pub fn operational_workspace_dir(home: &Path, creator_id: &str, workspace_slug: &str) -> PathBuf {
    creator_workspaces_root(home, creator_id).join(workspace_slug)
}

/// Workspace-local `SQLite`: `.../workspaces/<slug>/state.db`
#[must_use]
pub fn workspace_state_db_path(home: &Path, creator_id: &str, workspace_slug: &str) -> PathBuf {
    operational_workspace_dir(home, creator_id, workspace_slug).join("state.db")
}

/// Shared global `SQLite`: `$HOME/.nexus42/shared/global_state.db`
#[must_use]
pub fn shared_global_db_path(home: &Path) -> PathBuf {
    nexus_root_from_home(home)
        .join("shared")
        .join("global_state.db")
}

/// `$HOME/.nexus42/skills/` — directory for synced embedded skills.
///
/// See `crates/nexus-orchestration/src/skill_sync.rs` for the sync logic that
/// populates this directory.
#[must_use]
pub fn user_skills_dir(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("skills")
}

/// `$HOME/.nexus42/presets/` — base directory for user-installed presets.
///
/// Each subdirectory under this path is expected to contain a `preset.yaml`.
/// See `crates/nexus-orchestration/src/user_preset_dir.rs` for scanning logic.
/// Directories starting with `_` or `.` are reserved and skipped by the scanner.
#[must_use]
pub fn user_preset_base_dir(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("presets")
}

/// `$HOME/.nexus42/modules/` — base directory for user-installed compute
/// modules (V1.61 P-last T3; compass Q2 User layer).
///
/// Each subdirectory `<id>/` is expected to contain `<id>.wasm` +
/// `manifest.json`. The daemon warms these into the daemon-wide module cache
/// at boot (see `nexus_wasm_host::ModuleCache::warm_dir`). A missing
/// directory is treated as empty (user modules are optional).
#[must_use]
pub fn user_modules_dir(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("modules")
}

/// `$HOME/.nexus42/capabilities/` — base directory for user-authored
/// capability descriptors (V1.172 P0, DR-10; AR-35).
///
/// Each subdirectory `<name>/` is expected to contain the descriptor
/// `capability.json` + the module's `manifest.json` + `<module-id>.wasm`
/// trio (same contract as P2 `install`). The daemon scans this directory at
/// boot (see `nexus-orchestration` capability scan); a missing directory is
/// treated as empty (user capabilities are optional).
///
/// Callers pass the **raw user home** (`state.nexus_home().parent()`, the
/// boot.rs L293-297 double-nest precedent) — never the nested `nexus_home`.
#[must_use]
pub fn user_capabilities_dir(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("capabilities")
}

/// `$HOME/.nexus42/presets/<name>/` — path to a specific user preset bundle.
#[must_use]
pub fn user_preset_bundle_dir(home: &Path, name: &str) -> PathBuf {
    user_preset_base_dir(home).join(name)
}

/// List user preset IDs (directory names containing `preset.yaml`) under the presets directory.
///
/// Returns an empty vector if the presets directory doesn't exist or can't be read.
/// Directories starting with `_` or `.` are skipped.
#[must_use]
pub fn list_user_preset_ids(nexus_home: &Path) -> Vec<String> {
    let user_dir = user_preset_base_dir(nexus_home);

    if !user_dir.exists() {
        return Vec::new();
    }

    let Ok(entries) = std::fs::read_dir(&user_dir) else {
        return Vec::new();
    };

    entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('_') || name.starts_with('.') {
                return None;
            }
            if e.path().join("preset.yaml").exists() {
                Some(name)
            } else {
                None
            }
        })
        .collect()
}

/// `$HOME/.nexus42/creators/<creator_id>/workspaces/<workspace_slug>/Pool/Ideas/`
///
/// Creator-scoped inspiration items; lives under the operational workspace
/// (NOT under Works/, because inspiration is a creator-level concern that
/// outlives any single Work).
#[must_use]
pub fn creator_inspiration_dir(home: &Path, creator_id: &str, workspace_slug: &str) -> PathBuf {
    operational_workspace_dir(home, creator_id, workspace_slug)
        .join("Pool")
        .join("Ideas")
}

/// `$HOME/.nexus42/tls/` — directory for persistent TLS certificate + key.
///
/// The daemon creates this directory with mode `0o700` on first boot.
/// Cert and key files are written with `0o600` (owner-only read).
/// Fingerprint is SHA-256 of the DER-encoded certificate, colon-hex.
#[must_use]
pub fn tls_dir(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("tls")
}

/// `$HOME/.nexus42/tls/cert.pem` — persistent self-signed TLS certificate.
#[must_use]
pub fn tls_cert_path(home: &Path) -> PathBuf {
    tls_dir(home).join("cert.pem")
}

/// `$HOME/.nexus42/tls/key.pem` — persistent TLS private key.
#[must_use]
pub fn tls_key_path(home: &Path) -> PathBuf {
    tls_dir(home).join("key.pem")
}

/// `$HOME/.nexus42/device-id` — persistent machine identifier (`UUID` v4).
#[must_use]
pub fn device_id_path(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("device-id")
}

/// `$HOME/.nexus42/connect/` — Connect Host (DF-72 N-C0) state directory.
#[must_use]
pub fn connect_dir(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("connect")
}

/// `$HOME/.nexus42/connect/identity.key` — Connect Host Ed25519 identity key
/// (libp2p protobuf encoding; created once with 0600).
#[must_use]
pub fn connect_identity_key_path(home: &Path) -> PathBuf {
    connect_dir(home).join("identity.key")
}

/// `$HOME/.nexus42/connect/allowlist.json` — Connect Host peer allowlist
/// (`{ "peer_ids": ["12D3…", …] }`; missing file ⇒ empty ⇒ fail-closed).
#[must_use]
pub fn connect_allowlist_path(home: &Path) -> PathBuf {
    connect_dir(home).join("allowlist.json")
}

/// `$HOME/.nexus42/connect/issuer.key` — Connect Host capability-token issuer key.
///
/// Ed25519 libp2p protobuf encoding; created once with 0600; DISTINCT from
/// `identity.key` — the node identity and the token issuer are different
/// trust roles (V1.155 P1 architect lock #4).
#[must_use]
pub fn connect_issuer_key_path(home: &Path) -> PathBuf {
    connect_dir(home).join("issuer.key")
}

/// `$HOME/.nexus42/connect/config.json` — Connect Host operator config.
///
/// V1.155 P1 capability-token surface (`trusted_issuers` /
/// `require_capability_token` / `capability_token_provider`); absent file ⇒
/// current defaults. `allowlist.json` stays the peer/scope file.
#[must_use]
pub fn connect_config_path(home: &Path) -> PathBuf {
    connect_dir(home).join("config.json")
}
/// `$HOME/.nexus42/connect/daemon.json` — peer-tools accept-loop config.
///
/// (V1.174 P0, AR-67): listen host/port, `max_sessions`, invoke timeout,
/// envelope cap. DISTINCT from `config.json` (the connect-host
/// capability-token file) — the daemon-side lane never touches token
/// policy. Absent file ⇒ defaults (loopback + the daemon-side defaults).
#[must_use]
pub fn connect_daemon_config_path(home: &Path) -> PathBuf {
    connect_dir(home).join("daemon.json")
}

/// `$HOME/.nexus42/connect/peer_keys.json` — preconfigured dialer keys.
///
/// Ed25519 public keys (`{ "peer_keys": { "<peer-id>": "<64-hex-chars>" }
/// }`); missing file ⇒ empty map ⇒ fail-closed (no dialer passes the
/// responder handshake without a preconfigured key).
#[must_use]
pub fn connect_peer_keys_path(home: &Path) -> PathBuf {
    connect_dir(home).join("peer_keys.json")
}

/// `$HOME/.nexus42/creators/<creator_id>/SOUL.md` (`ADR-014`, `ADR-016` D1).
///
/// # Defense-in-depth
///
/// If `creator_id` contains path traversal components (`..`, `/`, `\`), this
/// function panics rather than silently resolving to an unexpected path.
/// Callers (e.g., `soul_io::validate_creator_id()`) should validate `creator_id`
/// before calling this, but this acts as a safety net.
#[must_use]
pub fn creator_soul_md_path(home: &Path, creator_id: &str) -> PathBuf {
    assert_creator_id_safe(creator_id);
    nexus_root_from_home(home)
        .join("creators")
        .join(creator_id)
        .join("SOUL.md")
}

/// `$HOME/.nexus42/creators/<owner_creator_id>/characters/<character_id>/`
///
/// Home root for one Character bearer (v1.184 P3; character-memory spec §2).
/// Character SOUL and long-term memory files live under this directory,
/// nested inside the owning Creator's tree — never in a top-level
/// `characters/` directory and never in the Creator's own SOUL/memory paths.
///
/// # Defense-in-depth
///
/// Panics if `owner_creator_id` or `character_id` contains path traversal
/// components. Callers (e.g., `nexus_creator_memory::bearer`) validate both
/// ids before calling; this is the safety net.
#[must_use]
pub fn character_root(home: &Path, owner_creator_id: &str, character_id: &str) -> PathBuf {
    assert_creator_id_safe(owner_creator_id);
    assert_character_id_safe(character_id);
    nexus_root_from_home(home)
        .join("creators")
        .join(owner_creator_id)
        .join("characters")
        .join(character_id)
}

/// `$HOME/.nexus42/creators/<owner_creator_id>/characters/<character_id>/SOUL.md`
///
/// Character counterpart to [`creator_soul_md_path`] (character-memory spec §2).
///
/// # Defense-in-depth
///
/// Panics on traversal components in either id (assertions are applied in
/// [`character_root`]).
#[must_use]
pub fn character_soul_md_path(home: &Path, owner_creator_id: &str, character_id: &str) -> PathBuf {
    character_root(home, owner_creator_id, character_id).join("SOUL.md")
}

/// `$HOME/.nexus42/creators/<owner_creator_id>/characters/<character_id>/memory/long-term/`
///
/// Character long-term memory directory; individual memory files are
/// `<slug>.md` inside it (slug safety is enforced by
/// `nexus_creator_memory::long_term_memory::slug_is_safe`, same as the
/// Creator arm).
///
/// # Defense-in-depth
///
/// Panics on traversal components in either id (assertions are applied in
/// [`character_root`]).
#[must_use]
pub fn character_long_term_memory_dir(
    home: &Path,
    owner_creator_id: &str,
    character_id: &str,
) -> PathBuf {
    character_root(home, owner_creator_id, character_id)
        .join("memory")
        .join("long-term")
}

/// Assert that `creator_id` does not contain path-traversal characters.
///
/// This is a low-overhead sanity check; `nexus-domain::is_valid_creator_id()`
/// is the authoritative validator. This catches the most dangerous patterns:
/// `/`, `\`, `..`, and control characters.
fn assert_creator_id_safe(id: &str) {
    for ch in id.chars() {
        assert!(
            ch != '/' && ch != '\\',
            "creator_id contains path separator: {id:?} — this would be a path-traversal vulnerability"
        );
    }
    assert!(
        !id.contains(".."),
        "creator_id contains '..': {id:?} — this would be a path-traversal vulnerability"
    );
    assert!(
        !id.chars().any(char::is_control),
        "creator_id contains control characters: {id:?} — this would be a path-traversal vulnerability"
    );
}

/// Non-panicking path-traversal validation for `creator_id`.
///
/// Returns `Ok(())` if the ID is safe, or `Err` with a description.
/// Same checks as [`assert_creator_id_safe`] but suitable for fallible call sites
/// (e.g. KB path construction) where panicking is undesirable.
///
/// # Errors
///
/// Returns `Err` if the ID contains `/`, `\`, `..`, or control characters.
pub fn validate_creator_id_safe(id: &str) -> std::result::Result<(), String> {
    for ch in id.chars() {
        if ch == '/' || ch == '\\' {
            return Err(format!(
                "creator_id contains path separator: {id:?} — rejected for safety"
            ));
        }
    }
    if id.contains("..") {
        return Err(format!(
            "creator_id contains '..': {id:?} — rejected for safety"
        ));
    }
    if id.chars().any(char::is_control) {
        return Err(format!(
            "creator_id contains control characters: {id:?} — rejected for safety"
        ));
    }
    Ok(())
}

/// Assert that `character_id` does not contain path-traversal characters.
///
/// Same safety checks as [`assert_creator_id_safe`]: rejects empty strings,
/// `/`, `\`, `..`, and control characters.
fn assert_character_id_safe(id: &str) {
    assert!(!id.is_empty(), "character_id must not be empty");
    for ch in id.chars() {
        assert!(
            ch != '/' && ch != '\\',
            "character_id contains path separator: {id:?} — this would be a path-traversal vulnerability"
        );
    }
    assert!(
        !id.contains(".."),
        "character_id contains '..': {id:?} — this would be a path-traversal vulnerability"
    );
    assert!(
        !id.chars().any(char::is_control),
        "character_id contains control characters: {id:?} — this would be a path-traversal vulnerability"
    );
}

/// Non-panicking path-traversal validation for `character_id`.
///
/// Returns `Ok(())` if the ID is safe, or `Err` with a description.
/// Same checks as [`assert_character_id_safe`] but suitable for fallible
/// call sites where panicking is undesirable.
///
/// # Errors
///
/// Returns `Err` if the ID is empty or contains `/`, `\`, `..`, or control
/// characters.
pub fn validate_character_id_safe(id: &str) -> std::result::Result<(), String> {
    if id.is_empty() {
        return Err("character_id must not be empty".to_string());
    }
    for ch in id.chars() {
        if ch == '/' || ch == '\\' {
            return Err(format!(
                "character_id contains path separator: {id:?} — rejected for safety"
            ));
        }
    }
    if id.contains("..") {
        return Err(format!(
            "character_id contains '..': {id:?} — rejected for safety"
        ));
    }
    if id.chars().any(char::is_control) {
        return Err(format!(
            "character_id contains control characters: {id:?} — rejected for safety"
        ));
    }
    Ok(())
}

/// Validate a string matches the minted `CharacterId` format
/// `^chr_[0-9a-f]{32}$` (see `nexus_local_db::character::mint_character_id`).
///
/// This is the authoritative Character-id format check for the memory
/// pipeline; path-traversal safety alone ([`validate_character_id_safe`])
/// accepts shapes the actor domain never mints.
#[must_use]
pub fn is_valid_character_id(s: &str) -> bool {
    let Some(hex) = s.strip_prefix("chr_") else {
        return false;
    };
    hex.len() == 32
        && hex
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// `$HOME/.nexus42/rules/writing-craft.md` — user override for Layer 1 rules.
#[must_use]
pub fn user_writing_craft_rules_path(home: &Path) -> PathBuf {
    nexus_root_from_home(home)
        .join("rules")
        .join("writing-craft.md")
}

/// Workspace-relative: `Works/<work_ref>/AGENTS.md` (V1.47 normative Layer 2).
///
/// V1.48 P2: `AGENTS.md` at the Work root is the preferred Layer 2 location
/// per [novel-writing/workflow-profile.md §5.5.4]. The legacy
/// [`work_novel_rules_path`] is retained for read-only fallback only.
#[must_use]
pub fn work_agents_md_path(workspace_dir: &Path, work_ref: &str) -> PathBuf {
    workspace_dir.join("Works").join(work_ref).join("AGENTS.md")
}

/// Workspace-relative: `Works/<work_ref>/Rules/novel-rules.md` (legacy Layer 2).
///
/// V1.48 P2: this path is read-only fallback for Works scaffolded before
/// the `AGENTS.md` migration. New scaffolds write [`work_agents_md_path`]
/// instead. See [novel-writing/workflow-profile.md §5.5.4].
#[must_use]
pub fn work_novel_rules_path(workspace_dir: &Path, work_ref: &str) -> PathBuf {
    workspace_dir
        .join("Works")
        .join(work_ref)
        .join("Rules")
        .join("novel-rules.md")
}

/// Workspace-relative: `Works/<work_ref>/Rules/novel-rules-history.md` (Layer 3 audit trail).
#[must_use]
pub fn work_novel_rules_history_path(workspace_dir: &Path, work_ref: &str) -> PathBuf {
    workspace_dir
        .join("Works")
        .join(work_ref)
        .join("Rules")
        .join("novel-rules-history.md")
}

/// Workspace-relative: `Works/<work_ref>/Logs/<subdir>/` (DF-66).
///
/// Returns the path for one of the four Logs subdirectories.
/// `subdir` must be one of: `brainstorm`, `write`, `review`, `publish`.
#[must_use]
pub fn work_logs_subdir(workspace_dir: &Path, work_ref: &str, subdir: &str) -> PathBuf {
    workspace_dir
        .join("Works")
        .join(work_ref)
        .join("Logs")
        .join(subdir)
}

/// `$HOME/.nexus42/acp/runs` — base directory for run trace storage.
#[must_use]
pub fn acp_runs_dir(home: &Path) -> PathBuf {
    nexus_root_from_home(home).join("acp").join("runs")
}

/// `$HOME/.nexus42/acp/runs/<run_id>/` — directory for a specific run.
#[must_use]
pub fn acp_run_dir(home: &Path, run_id: &str) -> PathBuf {
    acp_runs_dir(home).join(run_id)
}

/// `$HOME/.nexus42/acp/runs/<run_id>/trace.jsonl` — trace event log for a run.
#[must_use]
pub fn acp_run_trace_file(home: &Path, run_id: &str) -> PathBuf {
    acp_run_dir(home, run_id).join("trace.jsonl")
}

/// `$NEXUS_HOME/acp/runs/` where `nexus_home` is the ALREADY-resolved
/// `~/.nexus42` root.
///
/// The `*_from_home` helpers above take the user's home and append
/// `.nexus42`; this family takes the nexus root itself so a caller that
/// already owns `engine.nexus_home` never doubles the segment.
#[must_use]
pub fn acp_runs_dir_at_nexus_home(nexus_home: &Path) -> PathBuf {
    nexus_home.join("acp").join("runs")
}

/// `$NEXUS_HOME/acp/runs/<run_id>/` — caller passes the resolved nexus root.
#[must_use]
pub fn acp_run_dir_at_nexus_home(nexus_home: &Path, run_id: &str) -> PathBuf {
    acp_runs_dir_at_nexus_home(nexus_home).join(run_id)
}

/// `$NEXUS_HOME/acp/runs/<run_id>/trace.jsonl` for a resolved nexus root.
#[must_use]
pub fn acp_run_trace_file_at_nexus_home(nexus_home: &Path, run_id: &str) -> PathBuf {
    acp_run_dir_at_nexus_home(nexus_home, run_id).join("trace.jsonl")
}

/// Validate that a workspace-relative `path` is safe to use.
///
/// Rejects:
/// - Empty strings
/// - Absolute paths (starting with `/` or `\`)
/// - Path traversal sequences (`..`)
/// - Control characters
///
/// This is a **local path-safety guard** for the DF-31 workspace.open /
/// workspace.commit skeleton. It does NOT check whether the path exists
/// on disk — callers must do that separately.
///
/// # Errors
///
/// Returns `Err` with a human-readable reason if validation fails.
///
/// # Future expansion (DF-31 → DF-42)
///
/// The current skeleton only validates path-safety. Future iterations
/// (DF-42 full Daemon API redesign — pre-V1.90 historical reference) may add:
/// - Workspace root boundary enforcement (canonicalize + prefix check)
/// - Wildcard / glob pattern support
/// - Symlink resolution
/// - Whitelist-based path allowlisting
pub fn validate_workspace_path_safe(path: &str) -> std::result::Result<(), String> {
    if path.is_empty() {
        return Err("workspace path must not be empty".to_string());
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(format!(
            "workspace path must be relative, got absolute path: {path:?} — rejected for safety"
        ));
    }
    if path.contains("..") {
        return Err(format!(
            "workspace path contains '..': {path:?} — rejected for safety"
        ));
    }
    if path.chars().any(char::is_control) {
        return Err(format!(
            "workspace path contains control characters: {path:?} — rejected for safety"
        ));
    }
    Ok(())
}

/// Validate that a user-supplied run/capability-call ID is safe to use as a
/// single path component under any platform.
///
/// Rejects empty strings, path separators (`/`, `\`), drive/UNC/alternate-stream
/// prefixes (`:`), traversal sequences (`..`), control characters, and any value
/// that is not exactly one ordinary path component (absolute paths, roots,
/// prefixes) — so `Path::join(root, id)` can never discard or escape the
/// trusted root, even on Windows where `C:foo` is a drive-relative prefix.
///
/// Generated ids (`run_<32 hex>`, `cap_<32 hex>`) and ordinary user ids
/// (`my-run.1`) stay valid.
///
/// # Errors
///
/// Returns `Err` if the ID is empty, is not one normal path component, or
/// contains `:`, `/`, `\`, `..`, or control characters.
pub fn validate_run_id_safe(id: &str) -> std::result::Result<(), String> {
    if id.is_empty() {
        return Err("run_id must not be empty".to_string());
    }
    for ch in id.chars() {
        if ch == '/' || ch == '\\' {
            return Err(format!(
                "run_id contains path separator: {id:?} — rejected for safety"
            ));
        }
        // Windows drive/UNC/alternate-stream prefixes (`C:foo`, `C:\foo`) and
        // any path prefix would let `join` replace the trusted root.
        if ch == ':' {
            return Err(format!(
                "run_id contains a path prefix/colon: {id:?} — rejected for safety"
            ));
        }
        if char::is_control(ch) {
            return Err(format!(
                "run_id contains control characters: {id:?} — rejected for safety"
            ));
        }
    }
    if id == "." {
        return Err("run_id must not be '.'".to_string());
    }
    if id.contains("..") {
        return Err(format!(
            "run_id contains '..': {id:?} — rejected for safety"
        ));
    }
    if std::path::Path::new(id).is_absolute() {
        return Err(format!(
            "run_id must be a relative component: {id:?} — rejected for safety"
        ));
    }
    let mut components = std::path::Path::new(id).components();
    let one_normal = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if !one_normal {
        return Err(format!(
            "run_id must be a single ordinary path component: {id:?} — rejected for safety"
        ));
    }
    Ok(())
}

/// Sanitize a user-supplied `entry_id` for use in a file path.
///
/// Rejects path separators (`/`, `\`), traversal sequences (`..`), and control characters.
/// This prevents path-traversal attacks in KB entry operations.
///
/// On success the original borrow is returned unchanged — no normalization and no
/// allocation. Callers must consume the returned borrow for every path or location
/// query, so the value that reaches `Path::join` is the sanitized one rather than the
/// raw argument.
///
/// # Errors
///
/// Returns `Err` if the ID is empty, contains `/`, `\`, `..`, or control characters.
pub fn sanitize_entry_id(id: &str) -> std::result::Result<&str, String> {
    if id.is_empty() {
        return Err("entry_id must not be empty".to_string());
    }
    for ch in id.chars() {
        if ch == '/' || ch == '\\' {
            return Err(format!(
                "entry_id contains path separator: {id:?} — rejected for safety"
            ));
        }
    }
    if id.contains("..") {
        return Err(format!(
            "entry_id contains '..': {id:?} — rejected for safety"
        ));
    }
    if id.chars().any(char::is_control) {
        return Err(format!(
            "entry_id contains control characters: {id:?} — rejected for safety"
        ));
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only rendezvous at the pre-lock existence check: the startup path
    /// calls it before acquiring `config.toml.lock`, so a test can order a
    /// concurrent document write strictly into the acquisition wait — the
    /// window the under-lock re-check exists to cover — with no fixed wait.
    static AFTER_EXISTENCE_CHECK: std::sync::Mutex<
        Option<(std::path::PathBuf, std::sync::Arc<std::sync::Barrier>)>,
    > = std::sync::Mutex::new(None);

    /// Blocks the startup caller until the test that installed the rendezvous
    /// for this home arrives.
    pub fn after_existence_check(home: &std::path::Path) {
        let barrier = AFTER_EXISTENCE_CHECK
            .lock()
            .expect("rendezvous")
            .as_ref()
            .filter(|(path, _)| path == home)
            .map(|(_, barrier)| std::sync::Arc::clone(barrier));
        if let Some(barrier) = barrier {
            barrier.wait();
        }
    }

    #[test]
    fn operational_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            operational_workspace_dir(&home, "ctr_test", "default"),
            PathBuf::from("/fake/home/.nexus42/creators/ctr_test/workspaces/default")
        );
    }

    #[test]
    fn workspace_state_db_path_layout() {
        let home = PathBuf::from("/h");
        assert_eq!(
            workspace_state_db_path(&home, "c", "w"),
            PathBuf::from("/h/.nexus42/creators/c/workspaces/w/state.db")
        );
    }

    #[test]
    fn db_separation_workspace_state_and_shared_global_are_distinct() {
        let home = PathBuf::from("/h");
        let workspace_db = workspace_state_db_path(&home, "c", "w");
        let shared_db = shared_global_db_path(&home);
        assert_ne!(
            workspace_db, shared_db,
            "workspace DB and shared global DB must never resolve to the same path"
        );
    }

    #[test]
    fn user_preset_base_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            user_preset_base_dir(&home),
            PathBuf::from("/fake/home/.nexus42/presets")
        );
    }

    #[test]
    fn user_preset_bundle_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            user_preset_bundle_dir(&home, "my-strategy"),
            PathBuf::from("/fake/home/.nexus42/presets/my-strategy")
        );
    }

    #[test]
    fn user_skills_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            user_skills_dir(&home),
            PathBuf::from("/fake/home/.nexus42/skills")
        );
    }

    #[test]
    fn user_capabilities_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            user_capabilities_dir(&home),
            PathBuf::from("/fake/home/.nexus42/capabilities")
        );
    }

    #[test]
    fn device_id_path_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            device_id_path(&home),
            PathBuf::from("/fake/home/.nexus42/device-id")
        );
    }

    #[test]
    fn connect_path_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            connect_dir(&home),
            PathBuf::from("/fake/home/.nexus42/connect")
        );
        assert_eq!(
            connect_identity_key_path(&home),
            PathBuf::from("/fake/home/.nexus42/connect/identity.key")
        );
        assert_eq!(
            connect_allowlist_path(&home),
            PathBuf::from("/fake/home/.nexus42/connect/allowlist.json")
        );
        assert_eq!(
            connect_issuer_key_path(&home),
            PathBuf::from("/fake/home/.nexus42/connect/issuer.key")
        );
        assert_eq!(
            connect_config_path(&home),
            PathBuf::from("/fake/home/.nexus42/connect/config.json")
        );
        assert_ne!(
            connect_config_path(&home),
            connect_allowlist_path(&home),
            "config.json is DISTINCT from allowlist.json (V1.155 P1 lock #1)"
        );
        assert_ne!(
            connect_issuer_key_path(&home),
            connect_identity_key_path(&home),
            "issuer.key is DISTINCT from identity.key (V1.155 P1 lock #4)"
        );
    }

    #[test]
    fn tls_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(tls_dir(&home), PathBuf::from("/fake/home/.nexus42/tls"));
    }

    #[test]
    fn tls_cert_path_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            tls_cert_path(&home),
            PathBuf::from("/fake/home/.nexus42/tls/cert.pem")
        );
    }

    #[test]
    fn tls_key_path_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            tls_key_path(&home),
            PathBuf::from("/fake/home/.nexus42/tls/key.pem")
        );
    }

    #[test]
    fn soul_md_path_layout() {
        let home = PathBuf::from("/h");
        assert_eq!(
            creator_soul_md_path(&home, "ctr_test"),
            PathBuf::from("/h/.nexus42/creators/ctr_test/SOUL.md")
        );
    }

    #[test]
    fn creator_inspiration_dir_layout() {
        let home = PathBuf::from("/h");
        assert_eq!(
            creator_inspiration_dir(&home, "ctr_test", "ws1"),
            PathBuf::from("/h/.nexus42/creators/ctr_test/workspaces/ws1/Pool/Ideas")
        );
    }

    #[test]
    #[should_panic(expected = "path separator")]
    fn soul_md_path_rejects_forward_slash() {
        let home = PathBuf::from("/h");
        let _ = creator_soul_md_path(&home, "../../etc/passwd");
    }

    #[test]
    #[should_panic(expected = "path separator")]
    fn soul_md_path_rejects_backslash() {
        let home = PathBuf::from("/h");
        let _ = creator_soul_md_path(&home, "ctr_bad\\etc");
    }

    #[test]
    #[should_panic(expected = "'..'")]
    fn soul_md_path_rejects_dotdot() {
        let home = PathBuf::from("/h");
        let _ = creator_soul_md_path(&home, "ctr_.._secret");
    }

    #[test]
    #[should_panic(expected = "control characters")]
    fn soul_md_path_rejects_control_chars() {
        let home = PathBuf::from("/h");
        let _ = creator_soul_md_path(&home, "ctr_\x00null");
    }

    #[test]
    fn validate_creator_id_safe_accepts_valid() {
        assert!(validate_creator_id_safe("crt_abc123").is_ok());
    }

    #[test]
    fn validate_creator_id_safe_rejects_forward_slash() {
        let err = validate_creator_id_safe("../../etc/passwd").unwrap_err();
        assert!(err.contains("path separator"));
    }

    #[test]
    fn validate_creator_id_safe_rejects_backslash() {
        let err = validate_creator_id_safe("ctr_bad\\etc").unwrap_err();
        assert!(err.contains("path separator"));
    }

    #[test]
    fn validate_creator_id_safe_rejects_dotdot() {
        let err = validate_creator_id_safe("ctr_.._secret").unwrap_err();
        assert!(err.contains("'..'"));
    }

    #[test]
    fn validate_creator_id_safe_rejects_control_chars() {
        let err = validate_creator_id_safe("ctr_\x00null").unwrap_err();
        assert!(err.contains("control characters"));
    }

    #[test]
    fn sanitize_entry_id_returns_valid_borrow() {
        assert_eq!(
            sanitize_entry_id("kb_a1b2c3d4").unwrap(),
            "kb_a1b2c3d4",
            "sanitizer must carry the original id through unchanged"
        );
    }

    #[test]
    fn sanitize_entry_id_rejects_empty() {
        let err = sanitize_entry_id("").unwrap_err();
        assert!(err.contains("must not be empty"));
    }

    #[test]
    fn sanitize_entry_id_rejects_dotdot() {
        let err = sanitize_entry_id("kb_.._secret").unwrap_err();
        assert!(err.contains("'..'"));
    }

    #[test]
    fn sanitize_entry_id_rejects_forward_slash() {
        let err = sanitize_entry_id("kb_foo/bar").unwrap_err();
        assert!(err.contains("path separator"));
    }

    #[test]
    fn sanitize_entry_id_rejects_backslash() {
        let err = sanitize_entry_id("kb_foo\\bar").unwrap_err();
        assert!(err.contains("path separator"));
    }

    #[test]
    fn sanitize_entry_id_rejects_control_chars() {
        let err = sanitize_entry_id("kb_\x01ctrl").unwrap_err();
        assert!(err.contains("control characters"));
    }

    #[test]
    fn acp_runs_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            acp_runs_dir(&home),
            PathBuf::from("/fake/home/.nexus42/acp/runs")
        );
    }

    #[test]
    fn acp_run_dir_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            acp_run_dir(&home, "run_abc"),
            PathBuf::from("/fake/home/.nexus42/acp/runs/run_abc")
        );
    }

    #[test]
    fn acp_run_trace_file_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            acp_run_trace_file(&home, "run_abc"),
            PathBuf::from("/fake/home/.nexus42/acp/runs/run_abc/trace.jsonl")
        );
    }

    /// The nexus-root family never appends a second `.nexus42` segment.
    #[test]
    fn acp_run_trace_file_at_nexus_home_layout() {
        let nexus_home = PathBuf::from("/fake/home/.nexus42");
        assert_eq!(
            acp_run_trace_file_at_nexus_home(&nexus_home, "run_abc"),
            PathBuf::from("/fake/home/.nexus42/acp/runs/run_abc/trace.jsonl")
        );
    }

    #[test]
    fn validate_run_id_safe_rejects_cross_platform_escapes() {
        for id in [
            "C:foo",
            "C:\\foo",
            "C:",
            "/foo",
            "\\foo",
            "\\\\server\\share",
            "//server/share",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            "with\u{7f}control",
        ] {
            assert!(
                validate_run_id_safe(id).is_err(),
                "{id:?} must be rejected as a path escape"
            );
        }
    }

    #[test]
    fn validate_run_id_safe_keeps_ordinary_ids() {
        for id in [
            "run_0123456789abcdef0123456789abcdef",
            "cap_0123456789abcdef0123456789abcdef",
            "custom-run.1_x",
        ] {
            assert!(validate_run_id_safe(id).is_ok(), "{id:?} must stay valid");
        }
    }

    #[test]
    fn validate_run_id_safe_accepts_valid() {
        assert!(validate_run_id_safe("run_abcdef0123456789").is_ok());
    }

    #[test]
    fn validate_run_id_safe_rejects_empty() {
        let err = validate_run_id_safe("").unwrap_err();
        assert!(err.contains("must not be empty"));
    }

    #[test]
    fn validate_run_id_safe_rejects_forward_slash() {
        let err = validate_run_id_safe("../../etc/passwd").unwrap_err();
        assert!(err.contains("path separator"));
    }

    #[test]
    fn validate_run_id_safe_rejects_backslash() {
        let err = validate_run_id_safe("run_bad\\etc").unwrap_err();
        assert!(err.contains("path separator"));
    }

    #[test]
    fn validate_run_id_safe_rejects_dotdot() {
        let err = validate_run_id_safe("run_.._secret").unwrap_err();
        assert!(err.contains("'..'"));
    }

    #[test]
    fn validate_run_id_safe_rejects_control_chars() {
        let err = validate_run_id_safe("run_\x00null").unwrap_err();
        assert!(err.contains("control characters"));
    }

    #[test]
    fn validate_workspace_path_safe_accepts_valid() {
        assert!(validate_workspace_path_safe("Works/my-novel").is_ok());
        assert!(validate_workspace_path_safe("data/config.json").is_ok());
        assert!(validate_workspace_path_safe("subdir").is_ok());
    }

    #[test]
    fn validate_workspace_path_safe_rejects_empty() {
        let err = validate_workspace_path_safe("").unwrap_err();
        assert!(err.contains("must not be empty"));
    }

    #[test]
    fn validate_workspace_path_safe_rejects_absolute() {
        let err = validate_workspace_path_safe("/etc/passwd").unwrap_err();
        assert!(err.contains("absolute path"));
    }

    #[test]
    fn validate_workspace_path_safe_rejects_absolute_backslash() {
        let err = validate_workspace_path_safe("\\windows\\system32").unwrap_err();
        assert!(err.contains("absolute path"));
    }

    #[test]
    fn validate_workspace_path_safe_rejects_dotdot() {
        let err = validate_workspace_path_safe("../../etc/passwd").unwrap_err();
        assert!(err.contains("'..'"));
    }

    #[test]
    fn validate_workspace_path_safe_rejects_control_chars() {
        let err = validate_workspace_path_safe("path_\x00null").unwrap_err();
        assert!(err.contains("control characters"));
    }

    #[test]
    fn user_writing_craft_rules_path_layout() {
        let home = PathBuf::from("/h");
        assert_eq!(
            user_writing_craft_rules_path(&home),
            PathBuf::from("/h/.nexus42/rules/writing-craft.md")
        );
    }

    #[test]
    fn work_novel_rules_path_layout() {
        let ws = PathBuf::from("/ws");
        assert_eq!(
            work_novel_rules_path(&ws, "my-novel"),
            PathBuf::from("/ws/Works/my-novel/Rules/novel-rules.md")
        );
    }

    #[test]
    fn work_agents_md_path_layout() {
        let ws = PathBuf::from("/ws");
        assert_eq!(
            work_agents_md_path(&ws, "my-novel"),
            PathBuf::from("/ws/Works/my-novel/AGENTS.md")
        );
    }

    #[test]
    fn work_novel_rules_history_path_layout() {
        let ws = PathBuf::from("/ws");
        assert_eq!(
            work_novel_rules_history_path(&ws, "my-novel"),
            PathBuf::from("/ws/Works/my-novel/Rules/novel-rules-history.md")
        );
    }

    #[test]
    fn work_logs_subdir_layout() {
        let ws = PathBuf::from("/ws");
        assert_eq!(
            work_logs_subdir(&ws, "my-novel", "brainstorm"),
            PathBuf::from("/ws/Works/my-novel/Logs/brainstorm")
        );
        assert_eq!(
            work_logs_subdir(&ws, "my-novel", "write"),
            PathBuf::from("/ws/Works/my-novel/Logs/write")
        );
    }

    #[test]
    fn character_root_layout() {
        let home = PathBuf::from("/h");
        assert_eq!(
            character_root(&home, "ctr_owner", "chr_0123456789abcdef0123456789abcdef"),
            PathBuf::from(
                "/h/.nexus42/creators/ctr_owner/characters/chr_0123456789abcdef0123456789abcdef"
            )
        );
    }

    #[test]
    fn character_soul_md_path_layout() {
        let home = PathBuf::from("/h");
        assert_eq!(
            character_soul_md_path(&home, "ctr_owner", "chr_0123456789abcdef0123456789abcdef"),
            PathBuf::from(
                "/h/.nexus42/creators/ctr_owner/characters/chr_0123456789abcdef0123456789abcdef/SOUL.md"
            )
        );
    }

    #[test]
    fn character_long_term_memory_dir_layout() {
        let home = PathBuf::from("/h");
        assert_eq!(
            character_long_term_memory_dir(
                &home,
                "ctr_owner",
                "chr_0123456789abcdef0123456789abcdef"
            ),
            PathBuf::from(
                "/h/.nexus42/creators/ctr_owner/characters/chr_0123456789abcdef0123456789abcdef/memory/long-term"
            )
        );
    }

    #[test]
    fn character_paths_stay_inside_character_root_for_normal_ids() {
        let home = PathBuf::from("/h");
        let root = character_root(&home, "ctr_owner", "chr_aabbccddee00112233445566778899ff");
        let soul =
            character_soul_md_path(&home, "ctr_owner", "chr_aabbccddee00112233445566778899ff");
        let mem = character_long_term_memory_dir(
            &home,
            "ctr_owner",
            "chr_aabbccddee00112233445566778899ff",
        );
        assert!(
            soul.starts_with(&root),
            "SOUL path must stay under the Character root"
        );
        assert!(
            mem.starts_with(&root),
            "memory dir must stay under the Character root"
        );
        let owner_root = PathBuf::from("/h/.nexus42/creators/ctr_owner");
        assert!(root.starts_with(&owner_root));
        assert!(!root.starts_with("/h/.nexus42/creators/ctr_other"));
    }

    #[test]
    fn character_paths_panic_on_traversal_character_id() {
        let home = PathBuf::from("/h");
        let owner = "ctr_owner";
        for bad in [
            "..",
            "../..",
            "chr_../escape",
            "chr_a/b",
            "chr_a\\b",
            "",
            "chr_\u{0}null",
        ] {
            let result = std::panic::catch_unwind(|| {
                let _ = character_soul_md_path(&home, owner, bad);
            });
            assert!(result.is_err(), "character id {bad:?} must be rejected");
            let result = std::panic::catch_unwind(|| {
                let _ = character_long_term_memory_dir(&home, owner, bad);
            });
            assert!(result.is_err(), "character id {bad:?} must be rejected");
        }
    }

    #[test]
    fn character_paths_panic_on_traversal_owner_id() {
        let home = PathBuf::from("/h");
        let chr = "chr_0123456789abcdef0123456789abcdef";
        for bad in ["..", "../ctr_x", "ctr_a/b", "ctr_a\\b", "ctr_\u{7}bell"] {
            let result = std::panic::catch_unwind(|| {
                let _ = character_soul_md_path(&home, bad, chr);
            });
            assert!(result.is_err(), "owner id {bad:?} must be rejected");
        }
    }

    #[test]
    fn validate_character_id_safe_accepts_minted_shape() {
        assert!(validate_character_id_safe("chr_0123456789abcdef0123456789abcdef").is_ok());
    }

    #[test]
    fn validate_character_id_safe_rejects_traversal() {
        for bad in [
            "",
            "..",
            "chr_../escape",
            "chr_a/b",
            "chr_a\\b",
            "chr_\u{0}null",
            "chr_\u{7}bell",
        ] {
            assert!(
                validate_character_id_safe(bad).is_err(),
                "character id {bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn is_valid_character_id_matches_minted_format() {
        assert!(is_valid_character_id(
            "chr_0123456789abcdef0123456789abcdef"
        ));
        assert!(is_valid_character_id(
            "chr_aabbccddee00112233445566778899ff"
        ));
        assert!(!is_valid_character_id(
            "ctr_0123456789abcdef0123456789abcdef"
        ));
        assert!(!is_valid_character_id("chr_"));
        assert!(!is_valid_character_id("chr_0123456789abcdef")); // too short
        assert!(!is_valid_character_id(
            "chr_0123456789abcdef0123456789abcdef00"
        )); // too long
        assert!(!is_valid_character_id(
            "chr_0123456789ABCDEF0123456789ABCDEF"
        )); // uppercase
        assert!(!is_valid_character_id(
            "chr_0123456789abcdef0123456789abcdeg"
        )); // non-hex
        assert!(!is_valid_character_id("chr_../escape"));
        assert!(!is_valid_character_id("chr_a/b"));
        assert!(!is_valid_character_id("chr_a\\b"));
        assert!(!is_valid_character_id(
            "chr_\u{0}null456789abcdef0123456789ab"
        ));
        assert!(!is_valid_character_id(""));
        assert!(!is_valid_character_id(
            "chr_0123456789abcdef0123456789abcdeff"
        ));
    }

    /// I-000113: the startup skeleton write is the fifth `config.toml` writer,
    /// so it waits for a foreign holder of `config.toml.lock` instead of
    /// writing beside it.
    #[test]
    fn ensure_system_layout_waits_for_a_foreign_holder_of_the_config_lock() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        std::fs::create_dir_all(&home).expect("home");
        let lock = home.join("config.toml.lock");
        std::fs::write(&lock, format!("{} foreign\n", std::process::id())).expect("foreign lock");

        let done = Arc::new(AtomicBool::new(false));
        let boot = {
            let done = Arc::clone(&done);
            let home = home.clone();
            std::thread::spawn(move || {
                ensure_system_layout(&home).expect("system layout");
                done.store(true, Ordering::SeqCst);
            })
        };

        std::thread::sleep(Duration::from_millis(200));
        assert!(
            !done.load(Ordering::SeqCst),
            "the startup write must wait for config.toml.lock"
        );
        assert!(!home.join("config.toml").exists());

        std::fs::remove_file(&lock).expect("release foreign lock");
        boot.join().expect("boot thread");
        assert!(done.load(Ordering::SeqCst));
        assert!(home.join("config.toml").exists());
        assert!(!lock.exists(), "the startup write released its own lock");
    }

    /// The existence check is repeated under the lock: a document committed
    /// while the startup acquisition waited must not be overwritten with the
    /// empty skeleton. The rendezvous orders the commit strictly after the
    /// pre-lock check and before the lock acquisition, so the window is
    /// exercised deterministically instead of raced against a sleep.
    #[test]
    fn ensure_system_layout_keeps_a_document_committed_while_it_waited() {
        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();
        std::fs::create_dir_all(&home).expect("home");
        let lock = home.join("config.toml.lock");
        std::fs::write(&lock, format!("{} foreign\n", std::process::id())).expect("foreign lock");

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        *AFTER_EXISTENCE_CHECK.lock().expect("rendezvous") =
            Some((home.clone(), std::sync::Arc::clone(&barrier)));

        let boot = {
            let home = home.clone();
            std::thread::spawn(move || ensure_system_layout(&home).expect("system layout"))
        };

        barrier.wait();
        std::fs::write(
            home.join("config.toml"),
            "active_creator_id = \"ctr_kept\"\n",
        )
        .expect("writer document");
        std::fs::remove_file(&lock).expect("release foreign lock");

        boot.join().expect("boot thread");
        *AFTER_EXISTENCE_CHECK.lock().expect("rendezvous") = None;
        let stored = std::fs::read_to_string(home.join("config.toml")).expect("config");
        assert!(
            stored.contains("ctr_kept"),
            "the committed document was overwritten by the empty skeleton"
        );
    }

    /// A failure after the staging file exists must not be reported as a
    /// published skeleton: the startup writer propagates the error, leaves no
    /// `config.toml` and no staging residue, and releases its own lock.
    #[cfg(unix)]
    #[test]
    fn a_failed_first_publication_leaves_no_skeleton_and_no_residue() {
        use std::sync::mpsc;
        use std::time::Duration;

        let _serial = config_lock::STAGING_TESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tmp = tempfile::tempdir().expect("temp home");
        let home = tmp.path().to_path_buf();

        let (arrived, arrival) = mpsc::channel();
        let (release, released) = mpsc::channel();
        {
            let mut slot = config_lock::AFTER_STAGING
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(slot.is_none(), "no other test armed the rendezvous");
            *slot = Some((home.clone(), arrived, released));
        }

        let boot = {
            let home = home.clone();
            std::thread::spawn(move || ensure_system_layout(&home))
        };

        arrival
            .recv_timeout(Duration::from_secs(30))
            .expect("the startup writer reached the staging boundary");
        let staging: Vec<_> = std::fs::read_dir(&home)
            .expect("home listing")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(".nexus42-"))
            })
            .collect();
        assert_eq!(staging.len(), 1, "exactly one staging directory exists");
        std::fs::remove_file(staging[0].join("config.toml"))
            .expect("the staged file was removed at the boundary");
        release.send(()).expect("release the startup writer");

        let error = boot
            .join()
            .expect("boot thread")
            .expect_err("a failed publication is not reported as success");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound, "{error}");
        assert!(
            !home.join("config.toml").exists(),
            "the failed first publication published no skeleton"
        );
        let residue: Vec<_> = std::fs::read_dir(&home)
            .expect("home listing")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".nexus42-"))
            .collect();
        assert!(residue.is_empty(), "staging residue remains: {residue:?}");
        assert!(
            !home.join("config.toml.lock").exists(),
            "the startup writer released its own lock"
        );
    }
}
