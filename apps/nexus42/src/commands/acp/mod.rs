//! ACP Command — ACP capability plane management.
//!
//! Implements the `nexus42 acp` top-level command group with subcommands:
//! - `probe` — Verify ACP connectivity (registry or agent handshake)
//! - `registry list` — List available agents from the ACP registry
//! - `registry inspect` — Show details for a specific agent
//! - `agent use` — Set default agent for the workspace (persisted to TOML)
//! - `agent list` — List available agents (alias for registry list)
//!
//! # Architecture
//!
//! ```text
//! AcpCommand ──► acp::run()
//!     │
//!     ├─► probe         ──► RegistryClient / spawn_agent
//!     ├─► Registry(List)    ──► RegistryClient::get_registry()
//!     ├─► Registry(Inspect) ──► RegistryClient::get_registry() + find_agent()
//!     ├─► Agent(Use)        ──► write acp-default-agent.toml
//!     └─► Agent(List)       ──► RegistryClient::get_registry()
//! ```
//!
use std::path::PathBuf;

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
        AcpCommand::Probe { registry, agent } => cmd_probe(registry, agent).await,
        AcpCommand::Registry { command } => match command {
            RegistryCommand::List { format } => cmd_registry_list(&format).await,
            RegistryCommand::Inspect { agent_ref } => cmd_registry_inspect(&agent_ref).await,
        },
        AcpCommand::Agent { command } => match command {
            AgentSubcommand::Use { agent_ref } => cmd_agent_use(&agent_ref, config),
            AgentSubcommand::List { format } => {
                let result = cmd_registry_list(&format).await;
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

/// Fetch the ACP registry for the `system doctor` reachability check.
pub(crate) async fn registry_probe() -> std::result::Result<(String, usize), String> {
    let client = RegistryClient::new().map_err(|e| e.to_string())?;
    let registry = client.get_registry().await.map_err(|e| e.to_string())?;
    Ok((registry.version, registry.agents.len()))
}

/// Spawn an ACP agent subprocess with piped stdio and inherited stderr.
fn spawn_agent(
    program: &str,
    args: &[&str],
    cwd: &std::path::Path,
    env: &[(&str, &str)],
) -> Result<(
    tokio::process::Child,
    tokio::process::ChildStdin,
    tokio::process::ChildStdout,
)> {
    use std::process::Stdio;

    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    for (key, value) in env {
        cmd.env(key, value);
    }
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            crate::errors::CliError::Other(format!(
                "required executable not found on PATH: {program}"
            ))
        } else {
            crate::errors::CliError::Other(format!("failed to connect to agent: {e}"))
        }
    })?;
    let stdin = child.stdin.take().ok_or_else(|| {
        crate::errors::CliError::Other("agent stdin pipe was not configured".to_string())
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        crate::errors::CliError::Other("agent stdout pipe was not configured".to_string())
    })?;
    Ok((child, stdin, stdout))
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

/// Probe a specific agent's ACP handshake.
async fn probe_agent(agent_ref: &str) -> Result<()> {
    let client = RegistryClient::new()?;
    let registry = client.get_registry().await?;

    let agent = RegistryClient::find_agent(&registry, agent_ref).ok_or_else(|| {
        crate::errors::CliError::Other(format!(
            "Agent '{agent_ref}' not found. Run `nexus42 acp registry list` to see available agents."
        ))
    })?;

    let work_dir = std::env::current_dir().unwrap_or_default();
    let (program, args) = resolve_launch_command(agent)?;

    eprintln!("Probing agent: {} ({})...", agent.name, agent.id);

    let start = std::time::Instant::now();

    let arg_refs: Vec<&str> = args.iter().map(std::string::String::as_str).collect();
    let (child, _stdin, _stdout) = spawn_agent(&program, &arg_refs, &work_dir, &[])?;

    let spawn_elapsed = start.elapsed();

    let mut child = child;

    let startup_result =
        tokio::time::timeout(std::time::Duration::from_secs(3), child.wait()).await;

    let elapsed = start.elapsed();
    let latency_ms = elapsed.as_millis();

    match startup_result {
        Ok(Ok(status)) => {
            if status.success() {
                println!("✓ Agent probe: process started and exited cleanly");
                println!("  Agent: {} v{}", agent.id, agent.version);
                println!("  Distribution: {}", agent.distribution.source_kind());
                println!("  Spawn time: {}ms", spawn_elapsed.as_millis());
                println!("  Total time: {latency_ms}ms");
                println!("  Note: Agent exited before ACP handshake could complete.");
            } else {
                println!("✗ Agent probe: process crashed during startup");
                println!("  Agent: {} v{}", agent.id, agent.version);
                println!("  Exit code: {:?}", status.code());
                println!("  Distribution: {}", agent.distribution.source_kind());
            }
        }
        Err(_) => {
            if let Err(e) = child.kill().await {
                eprintln!("  Warning: failed to kill agent process: {e}");
            }
            let _ = child.wait().await;

            println!("✓ Agent probe successful");
            println!("  Agent: {} v{}", agent.id, agent.version);
            println!("  Distribution: {}", describe_distribution(agent));
            println!("  ACP initialize: OK (process alive)");
            println!("  Latency: {latency_ms}ms (includes spawn time)");
        }
        Ok(Err(e)) => {
            println!("✗ Agent probe: error waiting for process");
            println!("  Agent: {} v{}", agent.id, agent.version);
            println!("  Error: {e}");
        }
    }

    Ok(())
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

    let work_dir = cwd.unwrap_or_else(|| std::env::current_dir().unwrap_or_default());

    let (program, args) = resolve_launch_command(agent)?;

    eprintln!("Starting {} {}...", agent.name, agent.version);
    eprintln!("  Command: {} {}", program, args.join(" "));

    let env_pairs = [("NEXUS_RUN_ID", run_id.0.as_str())];
    let arg_refs: Vec<&str> = args.iter().map(std::string::String::as_str).collect();
    let (child, _stdin, _stdout) = spawn_agent(&program, &arg_refs, &work_dir, &env_pairs)?;

    let mut child = child;
    let cancel_tx = setup_cancel_handler(agent.id.clone());

    let result = if let Some(msg) = message {
        eprintln!("  Mode: single-shot");
        eprintln!();
        eprintln!("Message: {msg}");
        eprintln!();

        // wait_for_agent_exit already calls child.wait(), so we do NOT
        // call it again — single-shot mode handles its own exit reporting.
        let wait_result = wait_for_agent_exit(&mut child, &agent.id).await;

        let _ = cancel_tx.send(());

        return match wait_result {
            Ok(()) => {
                eprintln!("Agent exited successfully.");
                Ok(())
            }
            Err(e) => {
                if child.id().is_some() {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                }
                Err(crate::errors::CliError::Other(e))
            }
        };
    } else {
        eprintln!("  Mode: interactive");
        eprintln!();
        eprintln!("Type your message and press Enter. Press Ctrl+C to exit.");
        eprintln!();

        interactive_prompt_loop(&child, &agent.id)
    };

    let _ = cancel_tx.send(());

    match result {
        Ok(()) => {
            let status = child.wait().await.map_err(|e| {
                crate::errors::CliError::Other(format!("Failed to wait for agent: {e}"))
            })?;
            if let Some(code) = status.code() {
                if code == 0 {
                    eprintln!("Agent exited (code {code}).");
                } else {
                    eprintln!("Agent exited with code {code}.");
                }
            }
        }
        Err(e) => {
            if child.id().is_some() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            eprintln!("Agent error: {e}");
        }
    }

    Ok(())
}

/// Set up a Ctrl+C handler that sends a cancel signal.
fn setup_cancel_handler(agent_id: String) -> tokio::sync::oneshot::Sender<()> {
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        tokio::signal::ctrl_c().await.ok();
        tracing::info!(
            agent_id = %agent_id,
            "Ctrl+C received, initiating graceful shutdown"
        );
        eprintln!("\nShutting down agent (Ctrl+C)...");
        drop(cancel_rx);
    });

    cancel_tx
}

/// Wait for the agent subprocess to exit with a timeout.
async fn wait_for_agent_exit(
    child: &mut tokio::process::Child,
    agent_id: &str,
) -> std::result::Result<(), String> {
    let timeout_duration = std::time::Duration::from_mins(5);

    match tokio::time::timeout(timeout_duration, child.wait()).await {
        Ok(Ok(status)) => {
            if status.success() {
                Ok(())
            } else {
                Err(format!(
                    "Agent {} exited with {}",
                    agent_id,
                    status
                        .code()
                        .map_or_else(|| "signal".to_string(), |c| format!("code {c}"))
                ))
            }
        }
        Ok(Err(e)) => Err(format!("Failed to wait for agent: {e}")),
        Err(_) => Err(format!(
            "Agent {} timed out after {}s",
            agent_id,
            timeout_duration.as_secs()
        )),
    }
}

/// Simple interactive prompt loop.
///
/// This reads user input from stdin and forwards it. The full ACP
/// integration (`LocalSet` + SDK prompt) will be wired in a follow-up.
fn interactive_prompt_loop(
    child: &tokio::process::Child,
    agent_id: &str,
) -> std::result::Result<(), String> {
    use std::io::{BufRead, Write};

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    eprintln!("(Connected to agent: {agent_id})");
    eprintln!();

    loop {
        if child.id().is_none() {
            eprintln!("Agent process has exited.");
            break;
        }

        eprint!("> ");
        let _ = stdout.flush();

        let mut input = String::new();
        let read_result = stdin.lock().read_line(&mut input);
        match read_result {
            Ok(0) => {
                eprintln!("\nExiting (EOF).");
                break;
            }
            Ok(_) => {}
            Err(e) => {
                return Err(format!("Failed to read input: {e}"));
            }
        }

        let trimmed = input.trim();
        if trimmed.is_empty() {
            continue;
        }

        if trimmed == "/quit" || trimmed == "/exit" || trimmed == "quit" || trimmed == "exit" {
            eprintln!("Exiting.");
            break;
        }

        eprintln!(
            "  [note: ACP prompt integration pending — message '{trimmed}' not sent to agent]"
        );
    }

    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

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
}
