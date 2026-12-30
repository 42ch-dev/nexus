//! ACP Command — ACP capability plane management.
//!
//! Implements the `nexus42 acp` top-level command group with subcommands:
//! - `doctor` — Diagnose local agent harnesses via `agents-hub`
//! - `probe` — Verify ACP connectivity (registry or `agents-hub` handshake)
//! - `registry list` — List available agents from the ACP registry
//! - `registry inspect` — Show details for a specific agent
//! - `agent use` — Set default agent for the workspace (persisted to TOML)
//! - `agent list` — List available agents (plus local harness summary in table mode)
//! - `run` — Run an ACP agent via `agents-hub` with fail-closed deny-all approvals
//!
//! # Architecture
//!
//! ```text
//! AcpCommand ──► acp::run()
//!     │
//!     ├─► doctor            ──► AgentsHub::doctor()
//!     ├─► probe             ──► RegistryClient / AgentsHub::probe_for()
//!     ├─► Registry(List)    ──► RegistryClient::get_registry()
//!     ├─► Registry(Inspect) ──► RegistryClient::get_registry() + find_agent()
//!     ├─► Agent(Use)        ──► write acp-default-agent.toml
//!     ├─► Agent(List)       ──► RegistryClient::get_registry() + discover_summary()
//!     └─► run               ──► AgentsHub::open_session() + turn() + ReclaimProof
//! ```
//!
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use agents_hub::{
    AcpAgentSpec, AgentsHub, ApprovalDecision, ApprovalHandler, ApprovalRequest, Cleanup,
    ClientInfo, DiscoveryOptions, DoctorEntry, DoctorOptions, DoctorReport, FrameSink,
    PermissionMode, ProbeEnv, ReclaimProof, Refusal, Refused, RuntimeHandle, RuntimeStatus,
    RuntimeSummary, SessionOptions, SessionProfile, TreeExit, TurnFrame, TurnOutcome, TurnRequest,
};

use crate::config::CliConfig;
use crate::errors::Result;
use clap::Subcommand;
use registry::{AgentEntry, DistributionExt, Platform, RegistryClient, REGISTRY_URL};

/// Minimal ACP registry manifest reader over the retained cache contract.
///
/// The registry types live in `nexus-contracts`; this module keeps the
/// CLI's local cache and CDN fetch behavior without any ACP SDK edge.
mod registry {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use anyhow::Context;
    use serde::{Deserialize, Serialize};

    pub use nexus_contracts::local::acp_runtime::registry_manifest::{
        AgentEntry, Distribution, RegistryManifest as Registry,
    };
    #[cfg(test)]
    pub use nexus_contracts::local::acp_runtime::registry_manifest::{
        BinaryDistribution, NpxDistribution,
    };

    pub const REGISTRY_URL: &str =
        "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

    const CACHE_MAX_AGE: Duration = Duration::from_hours(24);
    const CACHE_FILE: &str = "cache.json";
    const CACHE_META_FILE: &str = "cache_meta.json";

    pub trait DistributionExt {
        fn source_kind(&self) -> &str;
    }

    impl DistributionExt for Distribution {
        fn source_kind(&self) -> &str {
            if self.npx.is_some() {
                "npx"
            } else if self.binary.is_some() {
                "binary"
            } else {
                "unknown"
            }
        }
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CacheMeta {
        pub fetched_at: String,
        pub registry_version: String,
    }

    impl CacheMeta {
        fn is_fresh(&self) -> bool {
            chrono::DateTime::parse_from_rfc3339(&self.fetched_at)
                .ok()
                .map(std::time::SystemTime::from)
                .is_some_and(|fetched| {
                    std::time::SystemTime::now()
                        .duration_since(fetched)
                        .unwrap_or(Duration::ZERO)
                        < CACHE_MAX_AGE
                })
        }
    }

    /// Write `data` to a sibling temp file and rename it over `path`, so readers
    /// never observe a truncated cache file.
    fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let name = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("cache");
        let tmp = path.with_file_name(format!(
            "{name}.{}.{}.tmp",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        if let Err(e) = std::fs::write(&tmp, data) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    fn save_to_dir(dir: &Path, registry: &Registry) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let cache_data = serde_json::to_vec_pretty(registry)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        write_atomic(&dir.join(CACHE_FILE), &cache_data)?;
        let meta = CacheMeta {
            fetched_at: chrono::Utc::now().to_rfc3339(),
            registry_version: registry.version.clone(),
        };
        let meta_data = serde_json::to_vec_pretty(&meta)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        write_atomic(&dir.join(CACHE_META_FILE), &meta_data)?;
        Ok(())
    }

    /// ACP registry client over `$HOME/.nexus42/registry/`.
    pub struct RegistryClient {
        cache_dir: PathBuf,
        http: reqwest::Client,
    }

    impl RegistryClient {
        pub fn new() -> anyhow::Result<Self> {
            let home =
                dirs::home_dir().context("Cannot determine HOME directory for registry cache")?;
            let cache_dir = home.join(".nexus42").join("registry");
            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .context("Failed to build HTTP client")?;
            Ok(Self { cache_dir, http })
        }

        pub fn cache_dir(&self) -> &Path {
            &self.cache_dir
        }

        fn cache_file_path(&self) -> PathBuf {
            self.cache_dir.join(CACHE_FILE)
        }

        fn meta_file_path(&self) -> PathBuf {
            self.cache_dir.join(CACHE_META_FILE)
        }

        fn load_cached(&self) -> Option<Registry> {
            let data = std::fs::read_to_string(self.cache_file_path()).ok()?;
            serde_json::from_str(&data).ok()
        }

        fn load_meta(&self) -> Option<CacheMeta> {
            let data = std::fs::read_to_string(self.meta_file_path()).ok()?;
            serde_json::from_str(&data).ok()
        }

        fn save_cache(&self, registry: &Registry) -> std::io::Result<()> {
            save_to_dir(&self.cache_dir, registry)
        }

        async fn fetch_from_cdn(&self) -> anyhow::Result<Registry> {
            let response = self
                .http
                .get(REGISTRY_URL)
                .send()
                .await
                .context("Failed to fetch ACP Registry from CDN")?;
            if !response.status().is_success() {
                anyhow::bail!(
                    "ACP Registry fetch failed with HTTP status: {}",
                    response.status()
                );
            }
            let body = response
                .text()
                .await
                .context("Failed to read ACP Registry response body")?;
            let registry: Registry = serde_json::from_str(&body)
                .context("Failed to parse ACP Registry JSON response")?;
            Ok(registry)
        }

        async fn fetch_and_cache(&self) -> anyhow::Result<Registry> {
            let registry = self.fetch_from_cdn().await?;
            if let Err(e) = self.save_cache(&registry) {
                tracing::warn!("Failed to save registry cache: {e}");
            }
            Ok(registry)
        }

        async fn refresh_cache(http: reqwest::Client, cache_dir: PathBuf) -> anyhow::Result<()> {
            let response =
                tokio::time::timeout(Duration::from_mins(1), http.get(REGISTRY_URL).send())
                    .await
                    .context("Background fetch timed out after 60s")?
                    .context("Background fetch failed")?;
            if !response.status().is_success() {
                anyhow::bail!(
                    "Background fetch failed with HTTP status: {}",
                    response.status()
                );
            }
            let body = response.text().await?;
            let registry: Registry =
                serde_json::from_str(&body).context("Failed to parse background fetch response")?;
            save_to_dir(&cache_dir, &registry)?;
            Ok(())
        }

        pub async fn get_registry(&self) -> anyhow::Result<Registry> {
            if let Some(cached) = self.load_cached() {
                if self.load_meta().is_some_and(|meta| meta.is_fresh()) {
                    return Ok(cached);
                }
                let cache_dir = self.cache_dir.clone();
                let http = self.http.clone();
                tokio::spawn(async move {
                    if let Err(e) = Self::refresh_cache(http, cache_dir).await {
                        tracing::warn!("Background registry refresh failed: {e}");
                    }
                });
                return Ok(cached);
            }
            self.fetch_and_cache().await
        }

        pub async fn refresh(&self) -> anyhow::Result<Registry> {
            self.fetch_and_cache().await
        }

        pub fn find_agent<'a>(registry: &'a Registry, query: &str) -> Option<&'a AgentEntry> {
            let query_lower = query.to_lowercase();
            registry
                .agents
                .iter()
                .find(|agent| {
                    agent.id.to_lowercase() == query_lower
                        || agent.name.to_lowercase() == query_lower
                })
                .or_else(|| {
                    registry.agents.iter().find(|agent| {
                        agent.id.to_lowercase().starts_with(&query_lower)
                            || agent.name.to_lowercase().starts_with(&query_lower)
                    })
                })
                .or_else(|| {
                    registry.agents.iter().find(|agent| {
                        agent.id.to_lowercase().contains(&query_lower)
                            || agent.name.to_lowercase().contains(&query_lower)
                    })
                })
        }
    }

    /// Platform identifier for binary agent distribution.
    #[allow(dead_code)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Platform {
        DarwinAarch64,
        DarwinX86_64,
        LinuxAarch64,
        LinuxX86_64,
        WindowsX86_64,
    }

    impl Platform {
        /// Current platform, or `None` on unsupported targets.
        pub const CURRENT: Option<Self> = {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            {
                Some(Self::DarwinAarch64)
            }
            #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
            {
                Some(Self::DarwinX86_64)
            }
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {
                Some(Self::LinuxAarch64)
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            {
                Some(Self::LinuxX86_64)
            }
            #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
            {
                Some(Self::WindowsX86_64)
            }
            #[cfg(not(any(
                all(target_os = "macos", target_arch = "aarch64"),
                all(target_os = "macos", target_arch = "x86_64"),
                all(target_os = "linux", target_arch = "aarch64"),
                all(target_os = "linux", target_arch = "x86_64"),
                all(target_os = "windows", target_arch = "x86_64")
            )))]
            {
                None
            }
        };

        pub const fn as_str(self) -> &'static str {
            match self {
                Self::DarwinAarch64 => "darwin-aarch64",
                Self::DarwinX86_64 => "darwin-x86_64",
                Self::LinuxAarch64 => "linux-aarch64",
                Self::LinuxX86_64 => "linux-x86_64",
                Self::WindowsX86_64 => "windows-x86_64",
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn test_registry() -> Registry {
            Registry {
                version: "1.0.0".to_string(),
                agents: Vec::new(),
                extensions: None,
            }
        }

        fn leftover_temp_files(dir: &Path) -> Vec<String> {
            std::fs::read_dir(dir)
                .expect("read cache directory")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| {
                    Path::new(name)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
                })
                .collect()
        }

        #[test]
        fn save_cache_writes_both_files_without_leftover_temp_files() {
            let tmp = tempfile::tempdir().expect("tempdir");
            let client = RegistryClient {
                cache_dir: tmp.path().to_path_buf(),
                http: reqwest::Client::new(),
            };
            client.save_cache(&test_registry()).expect("save cache");
            assert!(client.cache_file_path().is_file());
            assert!(client.meta_file_path().is_file());
            assert_eq!(leftover_temp_files(tmp.path()), Vec::<String>::new());
        }

        #[test]
        fn failed_cache_rename_leaves_no_temp_files() {
            let tmp = tempfile::tempdir().expect("tempdir");
            // A directory where the cache file belongs makes the atomic rename fail.
            std::fs::create_dir(tmp.path().join(CACHE_FILE)).expect("block cache path");
            let client = RegistryClient {
                cache_dir: tmp.path().to_path_buf(),
                http: reqwest::Client::new(),
            };
            client
                .save_cache(&test_registry())
                .expect_err("rename over a directory must fail");
            assert!(
                leftover_temp_files(tmp.path()).is_empty(),
                "failed atomic write must clean its temp file, found: {:?}",
                leftover_temp_files(tmp.path())
            );
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    /// Human-readable table (default).
    Table,
    /// Machine-readable JSON.
    Json,
}

impl std::str::FromStr for OutputFormat {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "table" | "text" => Ok(Self::Table),
            "json" => Ok(Self::Json),
            _ => Err(format!("invalid format '{s}'. Use 'table' or 'json'")),
        }
    }
}

/// Registry subcommands
#[derive(Debug, Subcommand)]
pub enum RegistryCommand {
    /// List available agents from the ACP registry
    List {
        /// Output format (table or json)
        #[arg(short = 'f', long = "format", default_value = "table")]
        format: String,
    },

    /// Show details for a specific agent
    Inspect {
        /// Agent reference (partial match on id or name)
        agent_ref: String,
    },
}

/// Agent subcommands
#[derive(Debug, Subcommand)]
pub enum AgentSubcommand {
    /// Set the default agent for this workspace
    Use {
        /// Agent reference (id or name)
        agent_ref: String,
    },

    /// List available agents
    List {
        /// Output format (table or json)
        #[arg(short = 'f', long = "format", default_value = "table")]
        format: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum AcpCommand {
    /// Diagnose local agent harnesses (sanitized discovery, trust, hints & optional handshake probe)
    Doctor {
        /// Output sanitized machine-readable JSON report
        #[arg(long)]
        json: bool,
        /// Filter diagnosis to a single harness id, alias, or command
        #[arg(long)]
        agent: Option<String>,
        /// Run a prompt-free handshake probe for verified harnesses
        #[arg(long)]
        probe: bool,
        /// Use login-shell PATH enrichment during discovery
        #[arg(long)]
        login_shell: bool,
    },

    /// Verify ACP connectivity (registry or agent handshake)
    Probe {
        /// Probe registry connectivity (default when no --agent is given)
        #[arg(long)]
        registry: bool,
        /// Probe a specific agent's ACP handshake
        #[arg(long, name = "AGENT")]
        agent: Option<String>,
    },

    /// ACP registry management
    Registry {
        #[command(subcommand)]
        command: RegistryCommand,
    },

    /// Agent selection and discovery
    Agent {
        #[command(subcommand)]
        command: AgentSubcommand,
    },

    /// Run an ACP agent interactively or with a single message
    Run {
        /// Agent reference (id or name, partial match supported)
        agent_ref: String,
        /// Send a single message and exit (non-interactive mode)
        #[arg(short, long)]
        message: Option<String>,
        /// Working directory for the agent subprocess
        #[arg(short, long)]
        cwd: Option<PathBuf>,
        /// Run ID for trace correlation (auto-generated if omitted)
        #[arg(long)]
        run_id: Option<String>,
    },
}

///
/// # Errors
///
/// Returns `CliError` if:
/// - The ACP registry cannot be accessed
/// - Agent lookup fails
pub async fn run(cmd: AcpCommand, config: &CliConfig) -> Result<()> {
    match cmd {
        AcpCommand::Doctor {
            json,
            agent,
            probe,
            login_shell,
        } => cmd_doctor(json, agent, probe, login_shell).await,
        AcpCommand::Probe { registry, agent } => cmd_probe(registry, agent).await,
        AcpCommand::Registry { command } => match command {
            RegistryCommand::List { format } => cmd_registry_list(&format).await,
            RegistryCommand::Inspect { agent_ref } => cmd_registry_inspect(&agent_ref).await,
        },
        AcpCommand::Agent { command } => match command {
            AgentSubcommand::Use { agent_ref } => cmd_agent_use(&agent_ref, config),
            AgentSubcommand::List { format } => {
                let result = cmd_registry_list(&format).await;
                if result.is_ok()
                    && matches!(format.parse::<OutputFormat>(), Ok(OutputFormat::Table))
                {
                    print_local_harnesses_summary().await;
                }
                if let Some(default) = default_agent_ref(config) {
                    println!("\nDefault agent: {default}");
                }
                result
            }
        },
        AcpCommand::Run {
            agent_ref,
            message,
            cwd,
            run_id,
        } => cmd_run(&agent_ref, message, cwd, run_id).await,
    }
}

/// Normalize a registry agent id into a valid `agents-hub` custom ACP spec id
/// that never collides with built-in manifest ids, commands, or aliases.
fn cli_acp_spec_id(raw_id: &str) -> String {
    const PREFIX: &str = "nexus-cli-acp-";
    const MAX_LEN: usize = 64;

    let mut id = String::with_capacity(PREFIX.len() + raw_id.len().min(MAX_LEN - PREFIX.len()));
    id.push_str(PREFIX);
    for ch in raw_id.chars() {
        if id.len() >= MAX_LEN {
            break;
        }
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '-' || lower == '_' {
            id.push(lower);
        } else {
            id.push('-');
        }
    }
    let trimmed = id.trim_end_matches(['-', '_']).to_string();
    if trimmed.len() <= PREFIX.trim_end_matches('-').len() {
        format!("{PREFIX}agent")
    } else {
        trimmed
    }
}

/// Fail-closed approval handler for CLI ACP sessions: denies every request.
struct CliFailClosedApprovalHandler;

impl ApprovalHandler for CliFailClosedApprovalHandler {
    fn approve<'life0, 'async_trait>(
        &'life0 self,
        _request: ApprovalRequest,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<ApprovalDecision, Refused>>
                + Send
                + 'async_trait,
        >,
    >
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(ApprovalDecision::DenyOnce) })
    }
}

const fn cli_reclaim_confirmed(proof: &ReclaimProof) -> bool {
    let tree_gone = matches!(&proof.tree_exit, TreeExit::Gone | TreeExit::ZombiesOnly);
    match &proof.cleanup {
        Cleanup::Done { .. } => tree_gone,
        Cleanup::NotNeeded => proof.pgid.is_none() && matches!(&proof.tree_exit, TreeExit::Gone),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn enable_cli_child_subreaper() {
    if let Err(err) = agents_hub::enable_child_subreaper() {
        tracing::warn!(
            target: "nexus42::acp",
            refusal_code = err.code.as_str(),
            recovery_class = err.code.recovery_class().as_str(),
            failure_stage = err.stage().map(|stage| stage.as_str()),
            "child subreaper setup refused; continuing without subreaper"
        );
    }
}

#[cfg(not(target_os = "linux"))]
#[allow(clippy::missing_const_for_fn)] // Linux implementation performs a syscall.
fn enable_cli_child_subreaper() {}

/// Format only closed-set refusal fields (never raw `refused.message`, paths, or secrets).
fn format_sanitized_refusal(refused: &Refused) -> String {
    let mut parts = vec![
        format!("code={}", refused.code.as_str()),
        format!("recovery={}", refused.code.recovery_class().as_str()),
    ];
    if let Some(stage) = refused.stage() {
        parts.push(format!("stage={}", stage.as_str()));
    }
    if let Some(exit_code) = refused.exit_code() {
        parts.push(format!("exit_code={exit_code}"));
    }
    if let Some(protocol_code) = refused.protocol_code() {
        parts.push(format!("protocol_code={protocol_code}"));
    }
    parts.join(", ")
}

async fn cmd_doctor(
    json: bool,
    agent: Option<String>,
    probe: bool,
    login_shell: bool,
) -> Result<()> {
    if probe {
        enable_cli_child_subreaper();
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
    let hub = AgentsHub::new().with_cwd(cwd);
    let options = DoctorOptions::new()
        .with_probe(probe)
        .with_entry(agent)
        .with_discovery(DiscoveryOptions::new().with_login_shell(login_shell));
    let output = run_doctor_with_hub(&hub, options, json).await?;
    println!("{output}");
    Ok(())
}

async fn run_doctor_with_hub(
    hub: &AgentsHub,
    options: DoctorOptions,
    json: bool,
) -> Result<String> {
    let report = hub.doctor(options).await.map_err(|err| {
        crate::errors::CliError::Other(format!(
            "harness diagnosis failed ({})",
            format_sanitized_refusal(&err)
        ))
    })?;
    if json {
        Ok(serde_json::to_string_pretty(&report)?)
    } else {
        Ok(render_doctor_table(&report))
    }
}

fn doctor_hint_cell(entry: &DoctorEntry) -> String {
    use std::fmt::Write as _;

    let mut hint = entry
        .fix_hint
        .as_deref()
        .or(entry.install_hint.as_deref())
        .or(entry.login_hint.as_deref())
        .unwrap_or("-")
        .to_string();
    if let Some(homepage) = entry.homepage.as_deref().filter(|s| !s.is_empty()) {
        let _ = write!(hint, " ({homepage})");
    }
    if let Some(latency_ms) = entry.probe_latency_ms {
        let _ = write!(hint, " [probe={latency_ms}ms");
        if let Some(stage) = entry.probe_failure_stage {
            let _ = write!(hint, " stage={}", stage.as_str());
        }
        if let Some(refusal) = entry.probe_refusal {
            let _ = write!(hint, " refusal={}", refusal.as_str());
        }
        hint.push(']');
    }
    hint
}

fn render_doctor_table(report: &DoctorReport) -> String {
    const HEADERS: [&str; 5] = ["ENTRY", "NAME", "STATUS", "AUTH", "HINT"];
    let mut rows: Vec<[String; 5]> = Vec::with_capacity(report.entries.len() + 1);
    rows.push(HEADERS.map(str::to_owned));
    for entry in &report.entries {
        let name = entry
            .display_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&entry.entry)
            .to_owned();
        let auth = entry.probe_host_auth.unwrap_or(entry.host_auth).as_str();
        rows.push([
            entry.entry.clone(),
            name,
            entry.status.as_str().to_owned(),
            auth.to_owned(),
            doctor_hint_cell(entry),
        ]);
    }
    render_aligned_table(&rows)
}

async fn print_local_harnesses_summary() {
    let hub = AgentsHub::new();
    let Ok(summaries) = hub.discover_summary(DiscoveryOptions::new()).await else {
        return;
    };
    if summaries.is_empty() {
        return;
    }
    println!("\nLocal harnesses (agents-hub):");
    println!("{}", render_local_harnesses_table(&summaries));
}

fn render_local_harnesses_table(summaries: &[RuntimeSummary]) -> String {
    const HEADERS: [&str; 4] = ["ENTRY", "NAME", "STATUS", "HINT"];
    let mut rows: Vec<[String; 4]> = Vec::with_capacity(summaries.len() + 1);
    rows.push(HEADERS.map(str::to_owned));
    for summary in summaries {
        let name = summary
            .display_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&summary.entry)
            .to_owned();
        let hint = if summary.status == RuntimeStatus::Verified {
            summary
                .login_hint
                .as_deref()
                .or(summary.install_hint.as_deref())
        } else {
            summary
                .install_hint
                .as_deref()
                .or(summary.login_hint.as_deref())
        }
        .unwrap_or("-")
        .to_owned();
        rows.push([
            summary.entry.clone(),
            name,
            summary.status.as_str().to_owned(),
            hint,
        ]);
    }
    render_aligned_table(&rows)
}

fn render_aligned_table<const N: usize>(rows: &[[String; N]]) -> String {
    let mut widths = [0usize; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    for (row_idx, row) in rows.iter().enumerate() {
        if row_idx > 0 {
            out.push('\n');
        }
        for (col_idx, cell) in row.iter().enumerate() {
            out.push_str(cell);
            if col_idx + 1 < N {
                let pad = widths[col_idx] - cell.chars().count() + 2;
                out.push_str(&" ".repeat(pad));
            }
        }
    }
    out
}

/// Fetch the ACP registry for the `system doctor` reachability check.
pub(crate) async fn registry_probe() -> std::result::Result<(String, usize), String> {
    let client = RegistryClient::new().map_err(|e| e.to_string())?;
    let registry = client.get_registry().await.map_err(|e| e.to_string())?;
    Ok((registry.version, registry.agents.len()))
}

pub(super) async fn cmd_probe(_registry_flag: bool, agent: Option<String>) -> Result<()> {
    match agent {
        Some(agent_ref) => probe_agent(&agent_ref).await,
        None => probe_registry().await,
    }
}

/// Probe ACP Registry connectivity.
async fn probe_registry() -> Result<()> {
    eprintln!("Probing ACP Registry...");

    let start = std::time::Instant::now();

    let client = RegistryClient::new()?;
    let registry = client.refresh().await;

    let elapsed = start.elapsed();

    match registry {
        Ok(reg) => {
            let latency_ms = elapsed.as_millis();
            println!("✓ ACP Registry reachable");
            println!("  URL: {REGISTRY_URL}");
            println!("  Version: {}", reg.version);
            println!("  Agents: {}", reg.agents.len());
            println!("  Latency: {latency_ms}ms");
        }
        Err(e) => {
            println!("✗ ACP Registry unreachable");
            println!("  URL: {REGISTRY_URL}");
            println!("  Error: {e}");
            println!();
            println!("Check your network connection and try again.");
        }
    }

    Ok(())
}

/// Probe a specific agent's ACP handshake via `agents-hub`.
async fn probe_agent(agent_ref: &str) -> Result<()> {
    let client = RegistryClient::new()?;
    let registry = client.get_registry().await?;

    let agent = RegistryClient::find_agent(&registry, agent_ref).ok_or_else(|| {
        crate::errors::CliError::Other(format!(
            "Agent '{agent_ref}' not found. Run `nexus42 acp registry list` to see available agents."
        ))
    })?;

    enable_cli_child_subreaper();

    let work_dir = std::env::current_dir().unwrap_or_default();
    let canonical_work_dir = std::fs::canonicalize(&work_dir).map_err(|e| {
        crate::errors::CliError::Other(format!("failed to resolve working directory: {e}"))
    })?;
    let (program, args) = resolve_launch_command(agent)?;

    eprintln!("Probing agent: {} ({})...", agent.name, agent.id);

    let hub = AgentsHub::new().with_cwd(&canonical_work_dir);
    let spec = AcpAgentSpec::new(cli_acp_spec_id(&agent.id), program)
        .with_argv(args)
        .with_client_info(Some(ClientInfo::new("nexus42", env!("CARGO_PKG_VERSION"))));
    let handle = hub
        .register_acp_agent(spec, &ProbeEnv::current())
        .await
        .map_err(|err| {
            crate::errors::CliError::Other(format!(
                "agent registration refused ({})",
                format_sanitized_refusal(&err)
            ))
        })?;

    let probe_result = tokio::time::timeout(
        Duration::from_secs(15),
        hub.probe_for(&handle, SessionProfile::Agentic),
    )
    .await;

    handle_probe_result(agent, probe_result, &mut std::io::stdout())
}

fn handle_probe_result(
    agent: &AgentEntry,
    probe_result: std::result::Result<
        std::result::Result<agents_hub::ProbeReport, Refused>,
        tokio::time::error::Elapsed,
    >,
    stdout: &mut dyn Write,
) -> Result<()> {
    match probe_result {
        Ok(Ok(report)) => {
            let _ = writeln!(stdout, "✓ Agent probe successful");
            let _ = writeln!(stdout, "  Agent: {} v{}", agent.id, agent.version);
            let _ = writeln!(stdout, "  Distribution: {}", describe_distribution(agent));
            let _ = writeln!(stdout, "  Host auth: {}", report.host_auth.as_str());
            let _ = writeln!(
                stdout,
                "  Capabilities: streaming={}, cancel={}, permission_policy={}, mcp_injection={}, resume={}",
                report.negotiated.streaming,
                report.negotiated.cancel,
                report.negotiated.permission_policy,
                report.negotiated.mcp_injection,
                report.negotiated.resume
            );
            let _ = writeln!(stdout, "  Latency: {}ms", report.handshake.as_millis());
            Ok(())
        }
        Ok(Err(err)) => {
            let diag = format_sanitized_refusal(&err);
            let _ = writeln!(stdout, "✗ Agent probe failed");
            let _ = writeln!(stdout, "  Agent: {} v{}", agent.id, agent.version);
            let _ = writeln!(
                stdout,
                "  Distribution: {}",
                agent.distribution.source_kind()
            );
            let _ = writeln!(stdout, "  Diagnostic: {diag}");
            Err(crate::errors::CliError::Other(format!(
                "agent probe failed ({diag})"
            )))
        }
        Err(_) => {
            let _ = writeln!(stdout, "✗ Agent probe timed out after 15s");
            let _ = writeln!(stdout, "  Agent: {} v{}", agent.id, agent.version);
            Err(crate::errors::CliError::Other(
                "agent probe timed out after 15s".to_string(),
            ))
        }
    }
}

pub(super) async fn cmd_registry_list(format_str: &str) -> Result<()> {
    let output_format: OutputFormat = format_str
        .parse()
        .map_err(crate::errors::CliError::Config)?;

    let client = RegistryClient::new()?;
    let registry = client.get_registry().await?;

    match output_format {
        OutputFormat::Table => print_list_table(&registry),
        OutputFormat::Json => print_list_json(&registry, &client)?,
    }

    Ok(())
}

fn print_list_table(registry: &registry::Registry) {
    if registry.agents.is_empty() {
        println!("No agents available in the registry.");
        return;
    }

    let id_width = registry
        .agents
        .iter()
        .map(|a| a.id.len())
        .max()
        .unwrap_or(10)
        .max(10);
    let version_width = registry
        .agents
        .iter()
        .map(|a| a.version.len())
        .max()
        .unwrap_or(7)
        .max(7);

    println!(
        "{:<id_width$}  {:<version_width$}  {:<9}  DESCRIPTION",
        "ID",
        "VERSION",
        "SOURCE",
        id_width = id_width,
        version_width = version_width
    );
    println!(
        "{:-<id_width$}  {:-<version_width$}  {:-<9}  {:-<30}",
        "",
        "",
        "",
        "",
        id_width = id_width,
        version_width = version_width
    );

    for agent in &registry.agents {
        let source = agent.distribution.source_kind();
        let desc = agent.description.as_deref().map_or_default(|d| {
            if d.len() > 60 {
                format!("{}...", &d[..57])
            } else {
                d.to_string()
            }
        });
        println!(
            "{:<id_width$}  {:<version_width$}  {:<9}  {}",
            agent.id,
            agent.version,
            source,
            desc,
            id_width = id_width,
            version_width = version_width
        );
    }

    println!(
        "\n{} agents available (registry v{})",
        registry.agents.len(),
        registry.version
    );
}

fn print_list_json(registry: &registry::Registry, client: &RegistryClient) -> Result<()> {
    let meta = client.cache_dir().join("cache_meta.json");
    let cached_at = std::fs::read_to_string(&meta)
        .ok()
        .and_then(|data| serde_json::from_str::<registry::CacheMeta>(&data).ok())
        .map_or_default(|m| m.fetched_at);

    let output = serde_json::json!({
        "registry_version": registry.version,
        "cached_at": cached_at,
        "agents": registry.agents.iter().map(|a| {
            serde_json::json!({
                "id": a.id,
                "name": a.name,
                "version": a.version,
                "description": a.description,
                "source": a.distribution.source_kind(),
                "license": a.license,
            })
        }).collect::<Vec<_>>()
    });

    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

pub(super) async fn cmd_registry_inspect(agent_ref: &str) -> Result<()> {
    let client = RegistryClient::new()?;
    let registry = client.get_registry().await?;

    let agent = RegistryClient::find_agent(&registry, agent_ref).ok_or_else(|| {
        crate::errors::CliError::Other(format!(
            "Agent '{agent_ref}' not found. Run `nexus42 acp registry list` to see available agents."
        ))
    })?;

    print_show_details(agent);
    Ok(())
}

fn print_show_details(agent: &AgentEntry) {
    let source = agent.distribution.source_kind();
    let source_detail = match source {
        "npx" => agent
            .distribution
            .npx
            .as_ref()
            .map_or_else(|| "npx".to_string(), |n| format!("npx ({})", n.package)),
        "binary" => "binary".to_string(),
        _ => "unknown".to_string(),
    };

    println!("Agent: {} ({})", agent.name, agent.id);
    println!("Version: {}", agent.version);
    if let Some(ref license) = agent.license {
        println!("License: {license}");
    }
    if let Some(ref repo) = agent.repository {
        println!("Repository: {repo}");
    }
    println!(
        "Description: {}",
        agent.description.as_deref().unwrap_or("No description")
    );
    println!("Source: {source_detail}");
}

const DEFAULT_AGENT_CONFIG_FILE: &str = "acp-default-agent.toml";

const DEFAULT_AGENT_CONFIG_SCHEMA_VERSION: u32 = 1;

/// Validate that an agent reference contains only safe printable characters.
///
/// Agent refs should match patterns like `org/agent-name`, `simple-name`,
/// or `@scope/package@version`. We reject control characters, whitespace
/// (other than the leading/trailing trim already done), and path traversal.
///
/// # Errors
///
/// Returns `CliError::Other` if the agent ref contains control characters
/// or characters outside the allowed printable set.
fn validate_agent_ref(agent_ref: &str) -> Result<()> {
    if agent_ref.chars().any(char::is_control) {
        return Err(crate::errors::CliError::Other(
            "Agent reference contains control characters. \
             Only printable characters are allowed (alphanumeric, hyphens, underscores, dots, slashes, @)."
                .to_string(),
        ));
    }

    if agent_ref.contains("..") {
        return Err(crate::errors::CliError::Other(
            "Agent reference must not contain '..' (path traversal).".to_string(),
        ));
    }

    let valid = agent_ref
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '@'));

    if !valid {
        return Err(crate::errors::CliError::Other(
            "Agent reference contains invalid characters. \
             Allowed: alphanumeric, hyphens (-), underscores (_), dots (.), forward slashes (/), @."
                .to_string(),
        ));
    }

    Ok(())
}

/// Write the default agent ref to a TOML file under the active workspace directory.
///
/// The file is stored at:
/// `~/.nexus42/creators/<creator_id>/workspaces/<slug>/acp-default-agent.toml`
///
/// # Errors
///
/// Returns `CliError::Other` if the agent ref is empty, contains invalid characters,
/// or the file cannot be written.
/// Returns `CliError::CreatorNotSelected` if no creator is active.
fn cmd_agent_use(agent_ref: &str, config: &CliConfig) -> Result<()> {
    let trimmed = agent_ref.trim();
    if trimmed.is_empty() {
        return Err(crate::errors::CliError::Other(
            "Agent reference must not be empty. Usage: nexus42 acp agent use <agent-ref>"
                .to_string(),
        ));
    }

    validate_agent_ref(trimmed)?;

    let creator_id = config
        .active_creator_id
        .as_deref()
        .ok_or(crate::errors::CliError::CreatorNotSelected)?;

    let workspace_slug = config
        .active_workspace_slug_by_creator
        .get(creator_id)
        .map_or(crate::config::DEFAULT_WORKSPACE_SLUG, |s| s.as_str());

    nexus_home_layout::validate_creator_id_safe(creator_id)
        .map_err(crate::errors::CliError::Other)?;
    let workspace_slug = nexus_home_layout::sanitize_entry_id(workspace_slug)
        .map_err(crate::errors::CliError::Other)?;

    let home = dirs::home_dir().ok_or_else(|| {
        crate::errors::CliError::Other("Cannot resolve home directory.".to_string())
    })?;

    let ws_dir = nexus_home_layout::operational_workspace_dir(&home, creator_id, workspace_slug);
    std::fs::create_dir_all(&ws_dir)?;

    let config_path = ws_dir.join(DEFAULT_AGENT_CONFIG_FILE);

    let escaped_ref = trimmed.replace('\\', "\\\\").replace('"', "\\\"");
    let content = format!(
        "# Nexus ACP default agent configuration\n\
         schema_version = {DEFAULT_AGENT_CONFIG_SCHEMA_VERSION}\n\
         default_agent_ref = \"{escaped_ref}\"\n"
    );

    std::fs::write(&config_path, content)?;

    println!("Default agent set to: {trimmed}");
    println!("  Config: {}", config_path.display());

    Ok(())
}

/// Read the persisted default agent ref for the active workspace.
///
/// Returns `None` if no creator is active, no config file exists, or it cannot be parsed.
pub(crate) fn default_agent_ref(config: &CliConfig) -> Option<String> {
    let creator_id = config.active_creator_id.as_deref()?;
    let workspace_slug = config
        .active_workspace_slug_by_creator
        .get(creator_id)
        .map_or(crate::config::DEFAULT_WORKSPACE_SLUG, |s| s.as_str());

    nexus_home_layout::validate_creator_id_safe(creator_id).ok()?;
    let workspace_slug = nexus_home_layout::sanitize_entry_id(workspace_slug).ok()?;

    let home = dirs::home_dir()?;
    let config_path =
        nexus_home_layout::operational_workspace_dir(&home, creator_id, workspace_slug)
            .join(DEFAULT_AGENT_CONFIG_FILE);

    let content = std::fs::read_to_string(&config_path).ok()?;

    let doc = content.parse::<toml_edit::DocumentMut>().ok()?;
    doc.get("default_agent_ref")?
        .as_str()
        .map(std::string::ToString::to_string)
}

pub(super) fn resolve_launch_command(agent: &AgentEntry) -> Result<(String, Vec<String>)> {
    if let Some(ref npx) = agent.distribution.npx {
        let mut args = vec![npx.package.clone()];
        if let Some(ref npx_args) = npx.args {
            args.extend(npx_args.iter().cloned());
        }
        Ok(("npx".to_string(), args))
    } else if let Some(ref binary) = agent.distribution.binary {
        let platform = Platform::CURRENT.ok_or_else(|| {
            crate::errors::CliError::Other(
                "Current platform is not supported by ACP binary distribution.".to_string(),
            )
        })?;

        let platform_binary = match platform {
            Platform::DarwinAarch64 => &binary.darwin_aarch64,
            Platform::DarwinX86_64 => &binary.darwin_x86_64,
            Platform::LinuxAarch64 => &binary.linux_aarch64,
            Platform::LinuxX86_64 => &binary.linux_x86_64,
            Platform::WindowsX86_64 => &binary.windows_x86_64,
        };

        let pb = platform_binary.as_ref().ok_or_else(|| {
            crate::errors::CliError::Other(format!(
                "Agent '{}' does not provide a binary for the current platform ({}).",
                agent.id,
                platform.as_str()
            ))
        })?;

        let args = pb.args.clone().unwrap_or_default();
        Ok((pb.cmd.clone(), args))
    } else {
        Err(crate::errors::CliError::Other(format!(
            "Agent '{}' has no supported distribution method (npx or binary).",
            agent.id
        )))
    }
}

fn describe_distribution(agent: &AgentEntry) -> String {
    match agent.distribution.source_kind() {
        "npx" => agent
            .distribution
            .npx
            .as_ref()
            .map_or_else(|| "npx".to_string(), |n| format!("npx ({})", n.package)),
        "binary" => agent.distribution.binary.as_ref().map_or_else(
            || "binary".to_string(),
            |binary| {
                Platform::CURRENT.map_or_else(
                    || "binary (unsupported platform)".to_string(),
                    |platform| {
                        let has_platform = match platform {
                            Platform::DarwinAarch64 => binary.darwin_aarch64.is_some(),
                            Platform::DarwinX86_64 => binary.darwin_x86_64.is_some(),
                            Platform::LinuxAarch64 => binary.linux_aarch64.is_some(),
                            Platform::LinuxX86_64 => binary.linux_x86_64.is_some(),
                            Platform::WindowsX86_64 => binary.windows_x86_64.is_some(),
                        };
                        if has_platform {
                            format!("binary ({})", platform.as_str())
                        } else {
                            "binary (no current platform build)".to_string()
                        }
                    },
                )
            },
        ),
        _ => "unknown".to_string(),
    }
}

///
/// This is the primary ACP-first execution entry point, moved from the
/// deprecated `agent run` command.
///
/// # Errors
///
/// Returns `CliError` if:
/// - Agent lookup fails
/// - Agent subprocess cannot be spawned
/// - Agent exits with an error
pub async fn cmd_run(
    agent_ref: &str,
    message: Option<String>,
    cwd: Option<PathBuf>,
    run_id_opt: Option<String>,
) -> Result<()> {
    use nexus_contracts::local::acp_runtime::trace::{
        NexusRunStarted, NexusTraceEvent, NexusTraceStatus,
    };

    let run_id = match run_id_opt {
        Some(ref id) => {
            nexus_home_layout::validate_run_id_safe(id).map_err(crate::errors::CliError::Other)?;
            super::acp_trace::NexusRunId(id.clone())
        }
        None => super::acp_trace::generate_run_id(),
    };

    eprintln!("Run ID: {}", run_id.0);

    let home = dirs::home_dir().unwrap_or_default();
    let now_ts = chrono::Utc::now().to_rfc3339();
    let pid = std::process::id();

    let start_event = NexusTraceEvent::RunStarted(NexusRunStarted {
        schema_version: 1,
        run_id: run_id.clone(),
        entrypoint: "acp.run".to_string(),
        agent_id: None, // will be filled after lookup
        cwd: cwd.as_ref().map(|p| p.display().to_string()),
        pid: Some(pid),
        timestamp: now_ts,
    });
    super::acp_trace::append_trace_event(&home, &run_id, &start_event).ok();

    let result = cmd_run_inner(agent_ref, message, cwd, &run_id).await;

    let now_ts = chrono::Utc::now().to_rfc3339();
    let (status, error) = match &result {
        Ok(()) => (NexusTraceStatus::Completed, None),
        Err(e) => (NexusTraceStatus::Failed, Some(e.to_string())),
    };
    let finish_event = NexusTraceEvent::RunFinished(
        nexus_contracts::local::acp_runtime::trace::NexusRunFinished {
            schema_version: 1,
            run_id: run_id.clone(),
            status,
            error,
            timestamp: now_ts,
        },
    );
    super::acp_trace::append_trace_event(&home, &run_id, &finish_event).ok();

    result
}

/// Inner implementation of `cmd_run` (after run ID is resolved).
async fn cmd_run_inner(
    agent_ref: &str,
    message: Option<String>,
    cwd: Option<PathBuf>,
    run_id: &super::acp_trace::NexusRunId,
) -> Result<()> {
    if let Some(ref dir) = cwd {
        if !dir.exists() {
            return Err(crate::errors::CliError::Other(format!(
                "Working directory does not exist: {}",
                dir.display()
            )));
        }
        if !dir.is_dir() {
            return Err(crate::errors::CliError::Other(format!(
                "Path is not a directory: {}",
                dir.display()
            )));
        }
    }

    let client = RegistryClient::new()?;
    let registry = client.get_registry().await?;

    let agent = RegistryClient::find_agent(&registry, agent_ref).ok_or_else(|| {
        crate::errors::CliError::Other(format!(
            "Agent '{agent_ref}' not found. Run `nexus42 acp registry list` to see available agents."
        ))
    })?;

    enable_cli_child_subreaper();

    let work_dir = cwd.unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    let canonical_work_dir = std::fs::canonicalize(&work_dir).map_err(|e| {
        crate::errors::CliError::Other(format!("failed to resolve working directory: {e}"))
    })?;

    let (program, args) = resolve_launch_command(agent)?;

    eprintln!("Starting {} {}...", agent.name, agent.version);

    let hub = AgentsHub::new().with_cwd(&canonical_work_dir);
    let spec = AcpAgentSpec::new(cli_acp_spec_id(&agent.id), program)
        .with_argv(args)
        .with_client_info(Some(ClientInfo::new("nexus42", env!("CARGO_PKG_VERSION"))));
    let handle = hub
        .register_acp_agent(spec, &ProbeEnv::current())
        .await
        .map_err(|err| {
            crate::errors::CliError::Other(format!(
                "agent registration refused ({})",
                format_sanitized_refusal(&err)
            ))
        })?;

    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    run_acp_session_with_hub(
        &hub,
        &handle,
        &canonical_work_dir,
        &run_id.0,
        message,
        &mut stdout,
        &mut stderr,
    )
    .await
}

struct CliFrameSink<'a> {
    stdout: &'a mut (dyn Write + Send),
    stderr: &'a mut (dyn Write + Send),
}

impl FrameSink for CliFrameSink<'_> {
    fn push(&mut self, frame: TurnFrame) -> std::result::Result<(), Refused> {
        match frame {
            TurnFrame::Text { delta } => {
                write!(self.stdout, "{delta}")
                    .and_then(|()| self.stdout.flush())
                    .map_err(|_| Refused::new(Refusal::Internal, "stdout write failed"))?;
            }
            TurnFrame::Thought { delta } => {
                let _ = writeln!(self.stderr, "[thought] {delta}");
            }
            TurnFrame::ToolCall { id, name, .. } => {
                let _ = writeln!(self.stderr, "[tool_call] {name} ({id})");
            }
            TurnFrame::ToolCallUpdate {
                id,
                output,
                status,
                is_error,
                exit_code,
                ..
            } => {
                let _ = writeln!(
                    self.stderr,
                    "[tool_update] {id} status={status:?} is_error={is_error:?} exit_code={exit_code:?} bytes={}",
                    output.len()
                );
            }
            TurnFrame::Plan { text } => {
                let _ = writeln!(self.stderr, "[plan] {text}");
            }
            TurnFrame::Status { message } => {
                let _ = writeln!(self.stderr, "[status] {message}");
            }
            _ => {}
        }
        Ok(())
    }
}

async fn run_acp_session_with_hub(
    hub: &AgentsHub,
    handle: &RuntimeHandle,
    work_dir: &Path,
    run_id: &str,
    message: Option<String>,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Result<()> {
    let options = SessionOptions::new(work_dir)
        .with_profile(SessionProfile::Agentic)
        .with_permission_mode(PermissionMode::DenyAll)
        .with_approval_handler(Some(Arc::new(CliFailClosedApprovalHandler)))
        .with_env(vec![("NEXUS_RUN_ID".to_string(), run_id.to_string())]);
    let session = hub.open_session(handle, options).await.map_err(|err| {
        crate::errors::CliError::Other(format!(
            "failed to open agent session ({})",
            format_sanitized_refusal(&err)
        ))
    })?;

    let turn_result = if let Some(msg) = message {
        let _ = writeln!(stderr, "  Mode: single-shot");
        execute_turn_with_cancel(session.as_ref(), msg, stdout, stderr).await
    } else {
        let _ = writeln!(stderr, "  Mode: interactive");
        let _ = writeln!(
            stderr,
            "Type your message and press Enter. Press Ctrl+C to exit."
        );
        run_interactive_loop(session.as_ref(), stdout, stderr).await
    };

    let close_result = session.close().await;
    let reclaim_result = match close_result {
        Ok(proof) if cli_reclaim_confirmed(&proof) => Ok(()),
        Ok(proof) => Err(crate::errors::CliError::Other(format!(
            "agent process reclaim unconfirmed (tree_exit={:?}, cleanup={:?})",
            proof.tree_exit, proof.cleanup
        ))),
        Err(err) => Err(crate::errors::CliError::Other(format!(
            "agent session close failed ({})",
            format_sanitized_refusal(&err)
        ))),
    };

    match (turn_result, reclaim_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(turn_err), Ok(())) => Err(turn_err),
        (Ok(()), Err(reclaim_err)) => Err(reclaim_err),
        (Err(turn_err), Err(reclaim_err)) => Err(crate::errors::CliError::Other(format!(
            "{reclaim_err}; turn error: {turn_err}"
        ))),
    }
}

enum TurnSelect {
    Finished(std::result::Result<TurnOutcome, Refused>),
    Cancelled,
}

async fn execute_turn_with_cancel(
    session: &dyn agents_hub::Session,
    prompt: String,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Result<()> {
    let outcome = {
        let mut sink = CliFrameSink { stdout, stderr };
        tokio::select! {
            res = session.turn(TurnRequest::Agentic { prompt }, &mut sink) => {
                TurnSelect::Finished(res)
            }
            _ = tokio::signal::ctrl_c() => {
                TurnSelect::Cancelled
            }
        }
    };

    match outcome {
        TurnSelect::Finished(Ok(_)) => {
            let _ = writeln!(stdout);
            let _ = stdout.flush();
            Ok(())
        }
        TurnSelect::Finished(Err(err)) => Err(crate::errors::CliError::Other(format!(
            "agent turn failed ({})",
            format_sanitized_refusal(&err)
        ))),
        TurnSelect::Cancelled => {
            if let Err(err) = session.cancel().await {
                let _ = writeln!(
                    stderr,
                    "Cancel warning ({})",
                    format_sanitized_refusal(&err)
                );
            }
            Err(crate::errors::CliError::Other(
                "agent turn cancelled (Ctrl+C)".to_string(),
            ))
        }
    }
}

async fn run_interactive_loop_with_input<F>(
    session: &dyn agents_hub::Session,
    mut lines: tokio::sync::mpsc::Receiver<std::io::Result<Option<String>>>,
    cancel: F,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Result<()>
where
    F: std::future::Future<Output = std::io::Result<()>> + Send,
{
    tokio::pin!(cancel);
    loop {
        let _ = write!(stderr, "> ");
        let _ = stderr.flush();

        let next_line = tokio::select! {
            res = lines.recv() => res,
            _ = &mut cancel => {
                let _ = writeln!(stderr, "\nExiting (Ctrl+C).");
                break;
            }
        };

        let line = match next_line {
            Some(Ok(Some(line))) => line,
            Some(Ok(None)) | None => {
                let _ = writeln!(stderr, "\nExiting (EOF).");
                break;
            }
            Some(Err(err)) => {
                return Err(crate::errors::CliError::Other(format!(
                    "failed to read stdin: {err}"
                )));
            }
        };

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if matches!(trimmed, "/quit" | "/exit" | "quit" | "exit") {
            let _ = writeln!(stderr, "Exiting.");
            break;
        }

        execute_turn_with_cancel(session, trimmed.to_string(), stdout, stderr).await?;
    }
    Ok(())
}

async fn run_interactive_loop(
    session: &dyn agents_hub::Session,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> Result<()> {
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Option<String>>>(1);
    std::thread::Builder::new()
        .name("nexus42-acp-stdin".to_string())
        .spawn(move || {
            use std::io::BufRead;

            let stdin = std::io::stdin();
            let mut reader = stdin.lock();
            loop {
                let mut buf = String::new();
                match reader.read_line(&mut buf) {
                    Ok(0) => {
                        let _ = tx.blocking_send(Ok(None));
                        break;
                    }
                    Ok(_) => {
                        if tx.blocking_send(Ok(Some(buf))).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.blocking_send(Err(err));
                        break;
                    }
                }
            }
        })
        .map_err(|err| {
            crate::errors::CliError::Other(format!("failed to spawn stdin reader: {err}"))
        })?;

    run_interactive_loop_with_input(session, rx, tokio::signal::ctrl_c(), stdout, stderr).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use agents_hub::FailureStage;
    use async_trait::async_trait;

    #[test]
    fn output_format_parse_table() {
        let fmt: OutputFormat = "table".parse().unwrap();
        assert_eq!(fmt, OutputFormat::Table);
    }

    #[test]
    fn output_format_parse_json() {
        let fmt: OutputFormat = "json".parse().unwrap();
        assert_eq!(fmt, OutputFormat::Json);
    }

    #[test]
    fn output_format_parse_text_as_table() {
        let fmt: OutputFormat = "text".parse().unwrap();
        assert_eq!(fmt, OutputFormat::Table);
    }

    #[test]
    fn output_format_parse_invalid() {
        let result: std::result::Result<OutputFormat, _> = "xml".parse();
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("xml"));
    }

    #[test]
    fn output_format_parse_case_insensitive() {
        let fmt: OutputFormat = "JSON".parse().unwrap();
        assert_eq!(fmt, OutputFormat::Json);
    }

    #[test]
    fn describe_distribution_npx() {
        let agent = registry::AgentEntry {
            id: "test".to_string(),
            name: "Test".to_string(),
            version: "1.0.0".to_string(),
            description: None,
            repository: None,
            authors: None,
            license: None,
            icon: None,
            distribution: registry::Distribution {
                npx: Some(registry::NpxDistribution {
                    package: "@scope/pkg@1.0.0".to_string(),
                    args: None,
                    env: None,
                }),
                binary: None,
            },
        };
        let desc = describe_distribution(&agent);
        assert!(desc.starts_with("npx"));
        assert!(desc.contains("@scope/pkg@1.0.0"));
    }

    #[test]
    fn describe_distribution_binary() {
        let agent = registry::AgentEntry {
            id: "test".to_string(),
            name: "Test".to_string(),
            version: "1.0.0".to_string(),
            description: None,
            repository: None,
            authors: None,
            license: None,
            icon: None,
            distribution: registry::Distribution {
                npx: None,
                binary: Some(registry::BinaryDistribution {
                    darwin_aarch64: None,
                    darwin_x86_64: None,
                    linux_aarch64: None,
                    linux_x86_64: None,
                    windows_aarch64: None,
                    windows_x86_64: None,
                }),
            },
        };
        let desc = describe_distribution(&agent);
        assert!(desc.starts_with("binary"));
    }

    #[test]
    fn agent_use_writes_config() {
        let mut config = CliConfig::default();
        let result = cmd_agent_use("test-agent", &config);
        assert!(result.is_err());

        let _home = crate::testutil::isolated_home();
        config.active_creator_id = Some("ctr_test".to_string());
        cmd_agent_use("test-agent", &config).expect("agent use writes the config");
    }

    #[test]
    fn agent_use_rejects_empty_ref() {
        let config = CliConfig {
            active_creator_id: Some("ctr_test".to_string()),
            ..Default::default()
        };
        let result = cmd_agent_use("", &config);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("must not be empty"),
            "Error should mention empty ref: {err}"
        );
    }

    #[test]
    fn agent_use_rejects_whitespace_ref() {
        let config = CliConfig {
            active_creator_id: Some("ctr_test".to_string()),
            ..Default::default()
        };
        let result = cmd_agent_use("   ", &config);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("must not be empty"),
            "Error should mention empty ref: {err}"
        );
    }

    #[test]
    fn validate_agent_ref_accepts_valid_refs() {
        assert!(validate_agent_ref("claude-acp").is_ok());
        assert!(validate_agent_ref("org/agent-name").is_ok());
        assert!(validate_agent_ref("@scope/pkg@1.0.0").is_ok());
        assert!(validate_agent_ref("my_agent.v2").is_ok());
        assert!(validate_agent_ref("a").is_ok());
    }

    #[test]
    fn validate_agent_ref_rejects_control_chars() {
        let result = validate_agent_ref("bad\nagent");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("control characters"),
            "Should mention control characters: {err}"
        );

        assert!(validate_agent_ref("bad\tagent").is_err());
        assert!(validate_agent_ref("bad\0agent").is_err());
        assert!(validate_agent_ref("bad\u{7F}agent").is_err());
    }

    #[test]
    fn validate_agent_ref_rejects_path_traversal() {
        let result = validate_agent_ref("../etc/passwd");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("path traversal"),
            "Should mention path traversal: {err}"
        );

        assert!(validate_agent_ref("agent/../other").is_err());
    }

    #[test]
    fn validate_agent_ref_rejects_special_chars() {
        assert!(validate_agent_ref("bad agent").is_err());
        assert!(validate_agent_ref("bad;agent").is_err());
        assert!(validate_agent_ref("bad$agent").is_err());
        assert!(validate_agent_ref("bad`agent").is_err());
        assert!(validate_agent_ref("badαagent").is_err());
    }

    #[test]
    fn cli_acp_spec_id_normalizes_and_avoids_builtin_collisions() {
        for builtin in ["claude", "codex", "dsh", "omp", "pi", "opencode"] {
            let id = cli_acp_spec_id(builtin);
            assert!(id.starts_with("nexus-cli-acp-"), "prefixed: {id}");
            assert_ne!(id, builtin);
            assert!(id.len() <= 64);
            assert!(id
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_')));
        }

        let messy = cli_acp_spec_id("Org/My Agent@2026___");
        assert!(messy.starts_with("nexus-cli-acp-org-my-agent-2026"));
        assert!(!messy.ends_with(['-', '_']));
        assert!(messy.len() <= 64);

        let long = cli_acp_spec_id(&"A".repeat(120));
        assert_eq!(long.len(), 64);
        assert!(long.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));

        assert_eq!(cli_acp_spec_id(""), "nexus-cli-acp-agent");
        assert_eq!(cli_acp_spec_id("///___"), "nexus-cli-acp-agent");
    }

    #[test]
    fn format_sanitized_refusal_never_echoes_raw_message_secret() {
        let sentinel = "SECRET_CLI_REFUSAL_SENTINEL_777";
        let refused = Refused::new(Refusal::ProtocolError, sentinel).with_diagnostic(
            agents_hub::DiagnosticContext::new(FailureStage::Stream)
                .with_exit_code(137)
                .with_protocol_code(-32000),
        );
        let formatted = format_sanitized_refusal(&refused);
        assert!(formatted.contains("code=PROTOCOL_ERROR"));
        assert!(formatted.contains("recovery=retry"));
        assert!(formatted.contains("stage=stream"));
        assert!(formatted.contains("exit_code=137"));
        assert!(formatted.contains("protocol_code=-32000"));
        assert!(!formatted.contains(sentinel));
    }

    #[tokio::test]
    async fn doctor_json_reports_26_builtin_entries_with_redacted_runtime_and_filters() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = AgentsHub::new().with_cwd(tmp.path());

        let json_str = run_doctor_with_hub(&hub, DoctorOptions::new(), true)
            .await
            .expect("doctor json succeeds");
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
        let entries = parsed["entries"].as_array().expect("entries array");
        assert_eq!(entries.len(), 26, "expected 26 built-in entries");
        for entry in entries {
            assert!(
                entry["runtime"].is_null(),
                "runtime must be redacted to null: {entry}"
            );
            assert!(
                entry.get("display_name").is_some(),
                "display_name field required: {entry}"
            );
            assert!(
                entry.get("install_hint").is_some(),
                "install_hint field required: {entry}"
            );
            assert!(
                entry.get("login_hint").is_some(),
                "login_hint field required: {entry}"
            );
        }

        let omp_json = run_doctor_with_hub(
            &hub,
            DoctorOptions::new().with_entry(Some("omp".to_string())),
            true,
        )
        .await
        .expect("omp filter succeeds");
        let omp_parsed: serde_json::Value = serde_json::from_str(&omp_json).expect("valid json");
        let omp_entries = omp_parsed["entries"].as_array().expect("entries array");
        assert_eq!(omp_entries.len(), 1);
        assert_eq!(omp_entries[0]["entry"], "omp");
        assert_eq!(omp_entries[0]["display_name"], "oh-my-pi");

        let pi_json = run_doctor_with_hub(
            &hub,
            DoctorOptions::new().with_entry(Some("pi".to_string())),
            true,
        )
        .await
        .expect("pi filter succeeds");
        let pi_parsed: serde_json::Value = serde_json::from_str(&pi_json).expect("valid json");
        let pi_entries = pi_parsed["entries"].as_array().expect("entries array");
        assert_eq!(pi_entries.len(), 1);
        assert_eq!(pi_entries[0]["entry"], "pi");
        assert_eq!(pi_entries[0]["display_name"], "Pi Coding Agent");

        let err = run_doctor_with_hub(
            &hub,
            DoctorOptions::new().with_entry(Some("definitely-unknown-agent-xyz".to_string())),
            true,
        )
        .await
        .expect_err("unknown filter must fail");
        assert!(
            err.to_string().contains("code=INVALID_INPUT"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn doctor_table_renders_expected_columns_without_paths_or_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = AgentsHub::new().with_cwd(tmp.path());

        let table = run_doctor_with_hub(&hub, DoctorOptions::new(), false)
            .await
            .expect("doctor table succeeds");
        let header = table.lines().next().expect("header line");
        for col in ["ENTRY", "NAME", "STATUS", "AUTH", "HINT"] {
            assert!(header.contains(col), "missing header {col}: {header}");
        }
        assert!(table.contains("oh-my-pi"));
        assert!(table.contains("Pi Coding Agent"));
        assert!(
            !table.contains("/usr/bin/") && !table.contains("/opt/homebrew/bin/"),
            "table must not leak absolute executable paths: {table}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn register_acp_agent_rejects_world_writable_executable() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("untrusted-acp-agent");
        std::fs::write(&exe, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&exe).unwrap().permissions();
        perms.set_mode(0o777);
        std::fs::set_permissions(&exe, perms).unwrap();

        let hub = AgentsHub::new().with_cwd(tmp.path());
        let spec = AcpAgentSpec::new(cli_acp_spec_id("untrusted"), exe.to_string_lossy().as_ref());
        let err = hub
            .register_acp_agent(spec, &ProbeEnv::current())
            .await
            .expect_err("world-writable executable must be rejected");
        assert_eq!(err.code, Refusal::UntrustedFile);
        assert_eq!(err.stage(), Some(FailureStage::Trust));
    }

    #[tokio::test]
    async fn register_acp_agent_rejects_missing_executable() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = AgentsHub::new().with_cwd(tmp.path());
        let spec = AcpAgentSpec::new(
            cli_acp_spec_id("missing"),
            "nexus-definitely-missing-acp-binary-xyz",
        );
        let err = hub
            .register_acp_agent(spec, &ProbeEnv::current())
            .await
            .expect_err("missing executable must be rejected");
        assert_eq!(err.code, Refusal::NotInstalled);
    }

    struct MockCliSession {
        handle: agents_hub::SessionHandle,
        proof: ReclaimProof,
        closed: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl agents_hub::Session for MockCliSession {
        fn id(&self) -> agents_hub::SessionHandle {
            self.handle.clone()
        }

        fn capabilities(&self) -> agents_hub::Capabilities {
            agents_hub::Capabilities {
                streaming: true,
                cancel: true,
                permission_policy: true,
                mcp_injection: false,
                resume: false,
            }
        }

        async fn attest(&self) -> std::result::Result<agents_hub::Attestation, Refused> {
            Err(Refusal::Unsupported.into())
        }

        async fn turn(
            &self,
            request: TurnRequest,
            sink: &mut dyn FrameSink,
        ) -> std::result::Result<TurnOutcome, Refused> {
            let prompt = match request {
                TurnRequest::Agentic { prompt } => prompt,
                _ => "unexpected".to_string(),
            };
            sink.push(TurnFrame::Text {
                delta: format!("echo:{prompt}"),
            })?;
            Ok(TurnOutcome {
                stop: agents_hub::StopReason::EndTurn,
                usage: None,
            })
        }

        async fn set_model(
            &self,
            _selection: agents_hub::ModelSelection,
        ) -> std::result::Result<(), Refused> {
            Err(Refusal::Unsupported.into())
        }

        async fn cancel(&self) -> std::result::Result<(), Refused> {
            Ok(())
        }

        async fn close(&self) -> std::result::Result<ReclaimProof, Refused> {
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(self.proof.clone())
        }
    }

    struct MockCliDriver {
        proof: ReclaimProof,
        closed: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl agents_hub::Driver for MockCliDriver {
        fn id(&self) -> agents_hub::DriverId {
            agents_hub::DriverId::Acp
        }

        fn transport(&self) -> agents_hub::Transport {
            agents_hub::Transport::Acp { args: Vec::new() }
        }

        fn declared(&self) -> agents_hub::Capabilities {
            agents_hub::Capabilities {
                streaming: true,
                cancel: true,
                permission_policy: true,
                mcp_injection: false,
                resume: false,
            }
        }

        fn supports_session_env(&self) -> bool {
            true
        }

        async fn probe(
            &self,
            runtime: &RuntimeHandle,
            _registry: &agents_hub::RuntimeRegistry,
            profile: SessionProfile,
        ) -> std::result::Result<agents_hub::ProbeReport, Refused> {
            let declared = self.declared();
            Ok(agents_hub::ProbeReport::new(
                runtime.clone(),
                agents_hub::DriverId::Acp,
                profile,
                declared,
                agents_hub::CapabilitySupportSet::from_capabilities(declared),
                vec![SessionProfile::Agentic],
                agents_hub::PureReasoningSupport::all(
                    agents_hub::CapabilitySupport::ProtocolUnsupported,
                ),
                agents_hub::StructuredShotSupport::all(
                    agents_hub::CapabilitySupport::ProtocolUnsupported,
                ),
                agents_hub::HostAuthStatus::Ready,
                Duration::from_millis(1),
            ))
        }

        async fn open(
            &self,
            _runtime: &RuntimeHandle,
            _registry: &agents_hub::RuntimeRegistry,
            _options: SessionOptions,
        ) -> std::result::Result<Box<dyn agents_hub::Session>, Refused> {
            Ok(Box::new(MockCliSession {
                handle: agents_hub::SessionHandle::mint(),
                proof: self.proof.clone(),
                closed: Arc::clone(&self.closed),
            }))
        }
    }

    async fn run_mock_cli_turn(proof: ReclaimProof) -> (Result<()>, String, bool) {
        let tmp = tempfile::tempdir().unwrap();
        let fixture = tmp.path().join("mock-acp-bin");
        std::fs::write(&fixture, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&fixture).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&fixture, perms).unwrap();
        }
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let driver: Arc<dyn agents_hub::Driver> = Arc::new(MockCliDriver {
            proof,
            closed: Arc::clone(&closed),
        });
        let binding = agents_hub::ProfileBinding::new(
            "acp".to_string(),
            vec![SessionProfile::Agentic],
            driver.transport(),
        );
        let verified = agents_hub::VerifiedRuntime::verify(
            cli_acp_spec_id("mock"),
            vec![binding],
            None,
            &fixture,
        )
        .expect("verify fixture");
        let hub = AgentsHub::with_drivers(vec![driver], tmp.path());
        let handle = hub.registry().issue(verified);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let result = run_acp_session_with_hub(
            &hub,
            &handle,
            tmp.path(),
            "run_mock",
            Some("hello".to_string()),
            &mut stdout,
            &mut stderr,
        )
        .await;
        (
            result,
            String::from_utf8_lossy(&stdout).into_owned(),
            closed.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn run_acp_session_streams_text_and_requires_confirmed_reclaim() {
        let confirmed = ReclaimProof::new(
            None,
            agents_hub::ReclaimReason::Shutdown,
            agents_hub::LeaderExit::NotObserved,
            TreeExit::Gone,
            agents_hub::AbortObservation::NotRequested,
            Cleanup::NotNeeded,
        );
        let (ok_res, ok_out, ok_closed) = run_mock_cli_turn(confirmed).await;
        assert!(ok_res.is_ok(), "confirmed reclaim must succeed: {ok_res:?}");
        assert!(ok_closed, "session.close() must be called");
        assert!(
            ok_out.contains("echo:hello"),
            "stdout missing text: {ok_out}"
        );

        let alive = ReclaimProof::new(
            Some(42),
            agents_hub::ReclaimReason::Shutdown,
            agents_hub::LeaderExit::NotObserved,
            TreeExit::Alive {
                survivors: vec![agents_hub::Survivor::new(43, 42, "child")],
            },
            agents_hub::AbortObservation::NotRequested,
            Cleanup::Done {
                escalated_to_kill: true,
            },
        );
        let (alive_res, _, alive_closed) = run_mock_cli_turn(alive).await;
        assert!(alive_closed, "session.close() must be called");
        assert!(
            alive_res.is_err(),
            "TreeExit::Alive must fail instead of reporting success"
        );

        let unverified = ReclaimProof::new(
            Some(42),
            agents_hub::ReclaimReason::Shutdown,
            agents_hub::LeaderExit::NotObserved,
            TreeExit::Unverified,
            agents_hub::AbortObservation::NotRequested,
            Cleanup::Failed {
                detail: "unverified".to_string(),
            },
        );
        let (unv_res, _, unv_closed) = run_mock_cli_turn(unverified).await;
        assert!(unv_closed, "session.close() must be called");
        assert!(
            unv_res.is_err(),
            "TreeExit::Unverified must fail instead of reporting success"
        );
    }

    #[tokio::test]
    async fn interactive_loop_exits_immediately_on_cancel_while_input_channel_stays_open() {
        let session = MockCliSession {
            handle: agents_hub::SessionHandle::mint(),
            proof: ReclaimProof::new(
                None,
                agents_hub::ReclaimReason::Shutdown,
                agents_hub::LeaderExit::NotObserved,
                TreeExit::Gone,
                agents_hub::AbortObservation::NotRequested,
                Cleanup::NotNeeded,
            ),
            closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        };
        let (_tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Option<String>>>(1);
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        let res = run_interactive_loop_with_input(
            &session,
            rx,
            std::future::ready(Ok(())),
            &mut stdout,
            &mut stderr,
        )
        .await;

        assert!(res.is_ok(), "cancel must return Ok(()): {res:?}");
        let err_text = String::from_utf8_lossy(&stderr);
        assert!(
            err_text.contains("Exiting (Ctrl+C)."),
            "stderr missing Ctrl+C exit message: {err_text}"
        );
    }

    #[test]
    fn handle_probe_result_fails_and_sanitizes_all_refusals() {
        let agent = registry::AgentEntry {
            id: "probe-fixture".to_string(),
            name: "Probe Fixture".to_string(),
            version: "1.2.3".to_string(),
            description: None,
            repository: None,
            authors: None,
            license: None,
            icon: None,
            distribution: registry::Distribution {
                npx: Some(registry::NpxDistribution {
                    package: "@fixture/probe@1.2.3".to_string(),
                    args: None,
                    env: None,
                }),
                binary: None,
            },
        };
        let sentinel = "SECRET_PROBE_SENTINEL_919";
        for (code, expected_code) in [
            (Refusal::ProtocolError, "code=PROTOCOL_ERROR"),
            (Refusal::Timeout, "code=TIMEOUT"),
            (Refusal::UntrustedFile, "code=UNTRUSTED_FILE"),
        ] {
            let refused = Refused::new(code, sentinel)
                .with_diagnostic(agents_hub::DiagnosticContext::new(FailureStage::Initialize));
            let mut out = Vec::new();
            let res = handle_probe_result(&agent, Ok(Err(refused)), &mut out);
            let err = res.expect_err("all refusals must fail probe");
            let stdout = String::from_utf8_lossy(&out);
            assert!(
                stdout.contains("✗ Agent probe failed"),
                "stdout missing failure header for {expected_code}: {stdout}"
            );
            assert!(
                stdout.contains(expected_code),
                "stdout missing sanitized code {expected_code}: {stdout}"
            );
            assert!(
                stdout.contains("stage=initialize"),
                "stdout missing stage for {expected_code}: {stdout}"
            );
            assert!(
                !stdout.contains(sentinel),
                "stdout leaked sentinel for {expected_code}: {stdout}"
            );
            assert!(
                !err.to_string().contains(sentinel),
                "error leaked sentinel for {expected_code}: {err}"
            );
        }
    }
}
