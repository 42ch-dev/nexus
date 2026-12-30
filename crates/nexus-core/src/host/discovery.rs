//! Provider discovery, catalog merge, config validation and readiness mapping
//! on the `agents-hub` surfaces.
//!
//! Discovery keeps the retained product rules while `agents-hub` owns the
//! manifest, PATH scan, PATH enrichment and probe handshake:
//! 1. explicit config (`config.toml`) has highest priority;
//! 2. PATH scan over the `agents-hub` built-in manifest comes next;
//! 3. ACP registry candidates come last.
//!
//! Deduplication is per `provider_id`; a disabled config entry suppresses any
//! matching auto-discovered entry. Ordering is deterministic: config order,
//! then PATH entries sorted by id, then registry entries sorted by id.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use agents_hub::manifest::Entry;
use agents_hub::{
    AcpAgentSpec, AgentsHub, CapabilitySupportSet, Discovered, Discovery, DiscoveryOptions,
    FailureStage, HostAuthStatus, PathEnrichment, ProbeEnv, ProbeReport, ProfileBindingAdaptation,
    Refusal, Refused, RuntimeHandle, RuntimeStatus, SessionProfile, Transport,
};
use nexus_contracts::local::acp_runtime::registry_manifest::{
    AgentEntry as RegistryAgentEntry, BinaryDistribution, RegistryManifest,
};

use super::types::{
    AgentHostConfig, CapabilityDescriptor, DiscoverySource, HostError, HostResult, LaunchStrategy,
    ProbeRequest, ProtocolKind, ProviderCatalogEntry, ProviderConfig, ProviderHealth, ProviderId,
    SessionOwner, TimeoutConfig, TrustLevel,
};

/// Native provider IDs accepted by explicit config (retained product catalog).
pub const NATIVE_PROVIDER_IDS: &[&str] = &["dsh-native", "codex-native", "claude-native"];

/// Health for a configured/discovered candidate that has not yet passed probe.
#[must_use]
pub fn candidate_unavailable_health(provider_id: &ProviderId, message: &str) -> ProviderHealth {
    ProviderHealth {
        provider_id: provider_id.clone(),
        available: false,
        latency_ms: None,
        message: Some(message.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Config loading and path validation
// ---------------------------------------------------------------------------

/// Validate that a user-supplied workspace path is absolute and does not
/// contain directory traversal components (`..`).
///
/// # Errors
///
/// Returns `HostError::PolicyDenied` when the path is relative, contains
/// `..` components, or does not exist on disk.
pub fn validate_workspace_path(workspace_root: &Path) -> HostResult<PathBuf> {
    if !workspace_root.is_absolute() {
        return Err(HostError::policy_denied(format!(
            "workspace root must be an absolute path: {}",
            workspace_root.display()
        )));
    }

    if workspace_root
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(HostError::policy_denied(format!(
            "workspace root must not contain '..' traversal components: {}",
            workspace_root.display()
        )));
    }

    let canonical = std::path::Path::canonicalize(workspace_root).map_err(|e| {
        HostError::policy_denied(format!(
            "workspace root cannot be resolved: {} ({})",
            workspace_root.display(),
            e
        ))
    })?;

    Ok(canonical)
}

/// Validate that a candidate workspace path (e.g. a session cwd) is under a
/// trusted boundary directory.
///
/// # Errors
///
/// Returns `HostError::PolicyDenied` when the candidate is not under the
/// boundary or either path cannot be resolved.
pub fn validate_workspace_path_under(candidate: &Path, boundary: &Path) -> HostResult<PathBuf> {
    if !candidate.is_absolute() {
        return Err(HostError::policy_denied(format!(
            "session cwd must be an absolute path: {}",
            candidate.display()
        )));
    }

    if candidate
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(HostError::policy_denied(format!(
            "session cwd must not contain '..' traversal components: {}",
            candidate.display()
        )));
    }

    let canonical_candidate = std::path::Path::canonicalize(candidate).map_err(|e| {
        HostError::policy_denied(format!(
            "session cwd cannot be resolved: {} ({})",
            candidate.display(),
            e
        ))
    })?;

    let canonical_boundary = std::path::Path::canonicalize(boundary).map_err(|e| {
        HostError::policy_denied(format!(
            "workspace boundary cannot be resolved: {} ({})",
            boundary.display(),
            e
        ))
    })?;

    if !canonical_candidate.starts_with(&canonical_boundary) {
        return Err(HostError::policy_denied(format!(
            "session cwd '{}' is outside workspace boundary '{}'",
            canonical_candidate.display(),
            canonical_boundary.display()
        )));
    }

    Ok(canonical_candidate)
}

/// Validate that a probe owner's workspace is under the host workspace root
/// and return the canonical probe cwd.
///
/// # Errors
///
/// Returns `HostError::PolicyDenied` when the owner workspace escapes the host
/// workspace root or cannot be resolved.
pub fn validate_probe_owner(owner: &SessionOwner, workspace_root: &Path) -> HostResult<PathBuf> {
    validate_workspace_path_under(&owner.workspace_root, workspace_root)
}

/// Build a retained probe request from verified owner context and timeout.
#[must_use]
pub fn probe_request_for_owner(
    owner: &SessionOwner,
    probe_cwd: &Path,
    timeout_ms: u64,
) -> ProbeRequest {
    ProbeRequest {
        timeout_ms,
        cwd: probe_cwd.to_path_buf(),
        owner: owner.clone(),
    }
}

/// Load agent host config from a specific file path.
///
/// A missing file returns safe defaults; other read errors and invalid TOML
/// return a structured internal error.
///
/// # Errors
///
/// Returns `HostError::InternalHostError` if the config file exists but cannot
/// be read or parsed.
pub fn load_config_from_path(config_path: &Path) -> HostResult<AgentHostConfig> {
    let content = match std::fs::read_to_string(config_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!(
                path = %config_path.display(),
                "Config file not found, using defaults"
            );
            return Ok(AgentHostConfig::default());
        }
        Err(e) => {
            return Err(HostError::internal(format!(
                "failed to read config from {}: {e}",
                config_path.display()
            )));
        }
    };

    let config: AgentHostConfig = toml::from_str(&content).map_err(|e| {
        HostError::internal(format!(
            "failed to parse config from {}: {e}",
            config_path.display()
        ))
    })?;

    tracing::info!(
        path = %config_path.display(),
        max_sessions = config.max_sessions,
        providers = config.providers.len(),
        "Loaded agent host config"
    );

    Ok(config)
}

/// Get the agent-host config directory under the Nexus home.
#[must_use]
pub fn agent_host_config_dir(home: &Path) -> PathBuf {
    nexus_home_layout::nexus_root_from_home(home).join("agent-host")
}

/// Get the agent-host config file path.
#[must_use]
pub fn agent_host_config_path(home: &Path) -> PathBuf {
    agent_host_config_dir(home).join("config.toml")
}

/// Load agent host config from the Nexus home layout.
///
/// # Errors
///
/// Returns `HostError::InternalHostError` if the config file exists but cannot
/// be read or parsed.
pub fn load_config(home: &Path) -> HostResult<AgentHostConfig> {
    let config_path = agent_host_config_path(home);

    if !config_path.exists() {
        tracing::info!(
            path = %config_path.display(),
            "Config file not found, using defaults"
        );
        return Ok(AgentHostConfig::default());
    }

    let content = std::fs::read_to_string(&config_path).map_err(|e| {
        HostError::internal(format!(
            "failed to read config from {}: {e}",
            config_path.display()
        ))
    })?;

    let config: AgentHostConfig = toml::from_str(&content).map_err(|e| {
        HostError::internal(format!(
            "failed to parse config from {}: {e}",
            config_path.display()
        ))
    })?;

    tracing::info!(
        path = %config_path.display(),
        max_sessions = config.max_sessions,
        providers = config.providers.len(),
        "Loaded agent host config"
    );

    Ok(config)
}

/// Persist agent host config to the Nexus home layout atomically.
///
/// # Errors
///
/// Returns `HostError::InternalHostError` if the directory cannot be created,
/// the config cannot be serialized, or the write/rename fails.
pub fn save_config(home: &Path, config: &AgentHostConfig) -> HostResult<()> {
    let config_dir = agent_host_config_dir(home);
    let config_path = agent_host_config_path(home);

    std::fs::create_dir_all(&config_dir).map_err(|e| {
        HostError::internal(format!(
            "failed to create config directory {}: {e}",
            config_dir.display()
        ))
    })?;

    let content = toml::to_string_pretty(config)
        .map_err(|e| HostError::internal(format!("failed to serialize agent host config: {e}")))?;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let tmp_path = config_dir.join(format!(".config.toml.{}.{unique}.tmp", std::process::id()));

    std::fs::write(&tmp_path, content).map_err(|e| {
        HostError::internal(format!(
            "failed to write config to {}: {e}",
            tmp_path.display()
        ))
    })?;

    std::fs::rename(&tmp_path, &config_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        HostError::internal(format!(
            "failed to replace config at {}: {e}",
            config_path.display()
        ))
    })?;

    tracing::info!(
        path = %config_path.display(),
        providers = config.providers.len(),
        "Saved agent host config"
    );

    Ok(())
}

// ---------------------------------------------------------------------------
// Explicit provider config validation
// ---------------------------------------------------------------------------

/// Map an `agents-hub` manifest entry id to the retained product provider id.
///
/// Shared roster entries keep their historical product ids; entries only
/// declared by `agents-hub` keep their manifest id.
#[must_use]
pub fn product_provider_id(entry_id: &str) -> &str {
    match entry_id {
        "claude" => "claude-native",
        "codex" => "codex-native",
        "dsh" => "dsh-native",
        "cursor-agent" => "cursor",
        "qwen" => "qwen-code",
        "copilot" => "github-copilot-cli",
        "amp" => "amp-acp",
        "kiro-cli" => "kiro",
        "vibe-acp" => "vibe",
        "agy" => "antigravity-acp",
        "codebuddy" => "codebuddy-code",
        other => other,
    }
}

fn agentic_binding(entry: &Entry) -> Option<&agents_hub::ProfileBinding> {
    entry
        .bindings
        .iter()
        .find(|binding| binding.profiles.contains(&SessionProfile::Agentic))
        .or_else(|| entry.bindings.first())
}

/// Protocol kind and launch args for one manifest entry's agentic binding.
fn entry_protocol(entry: &Entry) -> (ProtocolKind, Vec<String>) {
    match agentic_binding(entry).map(|binding| &binding.transport) {
        Some(Transport::Acp { args }) => (ProtocolKind::Acp, args.clone()),
        Some(
            Transport::NativeSdk { args, .. }
            | Transport::Rpc { args, .. }
            | Transport::Headless { args, .. },
        ) => (ProtocolKind::NativeCli, args.clone()),
        _ => (ProtocolKind::NativeCli, Vec::new()),
    }
}

/// Provider IDs the built-in manifest maps to native (non-ACP) rows.
///
/// Consumed by [`validate_provider_config`] so a configured native provider
/// passes the same validation as the built-in trio.
#[must_use]
pub fn known_native_cli_provider_ids() -> Vec<String> {
    static IDS: LazyLock<Vec<String>> = LazyLock::new(|| {
        let Ok(manifest) = Discovery::builtin_manifest() else {
            return Vec::new();
        };
        manifest
            .entries
            .iter()
            .filter(|entry| entry_protocol(entry).0 == ProtocolKind::NativeCli)
            .map(|entry| product_provider_id(&entry.id).to_string())
            .collect()
    });
    IDS.clone()
}

/// Validate one provider config entry.
///
/// Rejects empty ids, unknown protocols, enabled providers without a command,
/// unknown native ids, and configured argv for native providers.
///
/// # Errors
///
/// Returns `HostError::InternalHostError` for invalid combinations.
pub fn validate_provider_config(pc: &ProviderConfig) -> HostResult<()> {
    if pc.id.trim().is_empty() {
        return Err(HostError::internal("provider id must be non-empty"));
    }
    if !pc.enabled {
        return Ok(());
    }
    let protocol = pc.protocol.as_str();
    if protocol != "acp" && protocol != "native_cli" {
        return Err(HostError::internal(format!(
            "unsupported protocol '{}' for provider '{}'",
            pc.protocol, pc.id
        )));
    }
    if pc
        .command
        .as_deref()
        .is_none_or(|command| command.trim().is_empty())
    {
        return Err(HostError::internal(format!(
            "enabled provider '{}' requires a non-empty command",
            pc.id
        )));
    }
    if protocol == "native_cli"
        && !NATIVE_PROVIDER_IDS.contains(&pc.id.as_str())
        && !known_native_cli_provider_ids()
            .iter()
            .any(|id| id == &pc.id)
    {
        return Err(HostError::internal(format!(
            "unsupported native_cli provider id '{}'; expected one of {} or a \
             manifest-declared native id",
            pc.id,
            NATIVE_PROVIDER_IDS.join(", ")
        )));
    }
    if protocol == "native_cli" && !pc.args.is_empty() {
        return Err(HostError::internal(format!(
            "native provider '{}' does not accept configured args",
            pc.id
        )));
    }
    Ok(())
}

/// Validate every provider row in a loaded config.
///
/// # Errors
///
/// Returns on the first invalid enabled provider entry.
pub fn validate_agent_host_config_providers(config: &AgentHostConfig) -> HostResult<()> {
    for pc in &config.providers {
        validate_provider_config(pc)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Config / PATH / registry catalog merge
// ---------------------------------------------------------------------------

fn config_entry(pc: &ProviderConfig) -> HostResult<ProviderCatalogEntry> {
    validate_provider_config(pc)?;
    let protocol_kind = pc.protocol_kind()?;
    let launch = match protocol_kind {
        ProtocolKind::Acp => LaunchStrategy::Acp {
            command: pc.command.clone().unwrap_or_default(),
            args: pc.args.clone(),
            env: pc.env.clone(),
        },
        ProtocolKind::NativeCli => LaunchStrategy::NativeCli {
            command: pc.command.clone().unwrap_or_default(),
            args: pc.args.clone(),
            env: pc.env.clone(),
        },
    };
    let caps = match (protocol_kind, pc.id.as_str()) {
        (ProtocolKind::Acp, _) => CapabilityDescriptor::acp_full(),
        (ProtocolKind::NativeCli, "dsh-native") => CapabilityDescriptor::dsh_limited(),
        (ProtocolKind::NativeCli, _) => CapabilityDescriptor::native_cli_limited(),
    };
    let pid = pc.provider_id();
    Ok(ProviderCatalogEntry {
        provider_id: pid.clone(),
        display_name: pc.id.clone(),
        protocol_kind,
        launch,
        source: DiscoverySource::Config,
        trust: TrustLevel::Explicit,
        capabilities: caps,
        health: candidate_unavailable_health(&pid, "configured candidate; bounded probe required"),
    })
}

/// Parse explicit provider config entries into catalog entries.
///
/// Only enabled providers are returned; disabled entries are reported by
/// [`suppressed_ids`].
///
/// # Errors
///
/// Returns an error if any enabled provider config is invalid.
pub fn entries_from_config(config: &AgentHostConfig) -> HostResult<Vec<ProviderCatalogEntry>> {
    let mut entries = Vec::new();
    for pc in &config.providers {
        if !pc.enabled {
            continue;
        }
        entries.push(config_entry(pc)?);
    }
    Ok(entries)
}

/// Return provider IDs that should be suppressed from auto-discovery.
#[must_use]
pub fn suppressed_ids(config: &AgentHostConfig) -> Vec<ProviderId> {
    config
        .providers
        .iter()
        .filter(|pc| !pc.enabled)
        .map(ProviderConfig::provider_id)
        .collect()
}

/// Builder that merges config, PATH, and registry entries deterministically.
#[derive(Debug, Clone, Default)]
pub struct ProviderCatalog {
    /// All discovered provider entries (deterministic order).
    pub entries: Vec<ProviderCatalogEntry>,
}

impl ProviderCatalog {
    /// Create an empty catalog.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a catalog from explicit config, PATH scan, and ACP registry entries.
    ///
    /// Merging rules:
    /// 1. Config entries are added first (in config order).
    /// 2. PATH entries not colliding with config ids are added sorted by id.
    /// 3. Registry entries not colliding with config or PATH ids are added sorted by id.
    /// 4. Disabled config entries suppress matching auto-discovered entries.
    ///
    /// # Errors
    ///
    /// Returns `HostError` if any enabled config provider is invalid.
    pub fn build_from_sources(
        config: &AgentHostConfig,
        path_entries: Vec<ProviderCatalogEntry>,
        registry_entries: Vec<ProviderCatalogEntry>,
    ) -> HostResult<Self> {
        let mut entries = Vec::new();
        let mut seen_ids = HashSet::new();
        let mut suppressed = HashSet::new();

        for provider_config in &config.providers {
            let pid = provider_config.provider_id();
            if provider_config.enabled {
                entries.push(config_entry(provider_config)?);
                seen_ids.insert(pid);
            } else {
                suppressed.insert(pid);
            }
        }

        let mut sorted_path = path_entries;
        sorted_path.sort_by(|a, b| a.provider_id.0.cmp(&b.provider_id.0));
        for entry in sorted_path {
            if seen_ids.contains(&entry.provider_id) || suppressed.contains(&entry.provider_id) {
                continue;
            }
            seen_ids.insert(entry.provider_id.clone());
            entries.push(entry);
        }

        let mut sorted_registry = registry_entries;
        sorted_registry.sort_by(|a, b| a.provider_id.0.cmp(&b.provider_id.0));
        for entry in sorted_registry {
            if seen_ids.contains(&entry.provider_id) || suppressed.contains(&entry.provider_id) {
                continue;
            }
            seen_ids.insert(entry.provider_id.clone());
            entries.push(entry);
        }

        Ok(Self { entries })
    }

    /// Find an entry by provider ID.
    #[must_use]
    pub fn find(&self, provider_id: &ProviderId) -> Option<&ProviderCatalogEntry> {
        self.entries
            .iter()
            .find(|entry| entry.provider_id == *provider_id)
    }

    /// Return entries filtered by protocol kind.
    #[must_use]
    pub fn by_protocol(&self, kind: ProtocolKind) -> Vec<&ProviderCatalogEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.protocol_kind == kind)
            .collect()
    }
}

/// Map one `agents-hub` ACP agent registration to a registry catalog entry.
#[must_use]
pub fn registry_entry_from_spec(spec: &AcpAgentSpec) -> ProviderCatalogEntry {
    let pid = ProviderId::new(&spec.id);
    ProviderCatalogEntry {
        provider_id: pid.clone(),
        display_name: spec.id.clone(),
        protocol_kind: ProtocolKind::Acp,
        launch: LaunchStrategy::Acp {
            command: spec.program.clone(),
            args: spec.argv.clone(),
            env: HashMap::new(),
        },
        source: DiscoverySource::AcpRegistry,
        trust: TrustLevel::Registry,
        capabilities: CapabilityDescriptor::acp_full(),
        health: candidate_unavailable_health(&pid, "registry candidate; bounded probe required"),
    }
}

/// Canonical upstream ACP Registry index endpoint.
pub const ACP_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const REGISTRY_CACHE_MAX_AGE: Duration = Duration::from_hours(24);
const REGISTRY_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const REGISTRY_CACHE_FILE: &str = "cache.json";
const REGISTRY_CACHE_META_FILE: &str = "cache_meta.json";
/// In-memory registry entry snapshot lifetime; expired entries re-read the
/// disk cache (and trigger a refresh when it is stale).
const REGISTRY_ENTRIES_CACHE_TTL: Duration = Duration::from_secs(300);

type RegistryEntriesCache =
    tokio::sync::Mutex<Option<(PathBuf, Vec<ProviderCatalogEntry>, Instant)>>;

static REGISTRY_ENTRIES_CACHE: LazyLock<RegistryEntriesCache> =
    LazyLock::new(|| tokio::sync::Mutex::new(None));

fn registry_cache_dir(home: &Path) -> PathBuf {
    home.join(".nexus42").join("registry")
}

fn registry_cache_is_fresh(meta: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(meta)
        .ok()
        .and_then(|value| value.get("fetched_at")?.as_str().map(str::to_owned))
        .and_then(|fetched| chrono::DateTime::parse_from_rfc3339(&fetched).ok())
        .map(std::time::SystemTime::from)
        .is_some_and(|fetched| {
            std::time::SystemTime::now()
                .duration_since(fetched)
                .unwrap_or(Duration::ZERO)
                < REGISTRY_CACHE_MAX_AGE
        })
}

fn load_registry_cache(dir: &Path) -> Option<(RegistryManifest, bool)> {
    let data = std::fs::read_to_string(dir.join(REGISTRY_CACHE_FILE)).ok()?;
    let manifest: RegistryManifest = serde_json::from_str(&data).ok()?;
    let fresh = std::fs::read_to_string(dir.join(REGISTRY_CACHE_META_FILE))
        .is_ok_and(|meta| registry_cache_is_fresh(&meta));
    Some((manifest, fresh))
}

fn save_registry_cache(dir: &Path, manifest: &RegistryManifest) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(data) = serde_json::to_vec_pretty(manifest) else {
        return;
    };
    let _ = std::fs::write(dir.join(REGISTRY_CACHE_FILE), data);
    let meta = serde_json::json!({
        "fetched_at": chrono::Utc::now().to_rfc3339(),
        "registry_version": manifest.version,
    });
    if let Ok(meta_data) = serde_json::to_vec_pretty(&meta) {
        let _ = std::fs::write(dir.join(REGISTRY_CACHE_META_FILE), meta_data);
    }
}

async fn fetch_registry() -> Option<RegistryManifest> {
    let client = reqwest::Client::builder()
        .timeout(REGISTRY_FETCH_TIMEOUT)
        .build()
        .ok()?;
    let response =
        tokio::time::timeout(REGISTRY_FETCH_TIMEOUT, client.get(ACP_REGISTRY_URL).send())
            .await
            .ok()?
            .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = tokio::time::timeout(REGISTRY_FETCH_TIMEOUT, response.text())
        .await
        .ok()?
        .ok()?;
    serde_json::from_str(&body).ok()
}

fn registry_entries_cache_is_fresh(cached_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(cached_at) < REGISTRY_ENTRIES_CACHE_TTL
}

async fn publish_refreshed_registry(home: &Path, manifest: &RegistryManifest) {
    save_registry_cache(&registry_cache_dir(home), manifest);
    let entries = registry_entries_from_manifest(manifest);
    *REGISTRY_ENTRIES_CACHE.lock().await = Some((home.to_path_buf(), entries, Instant::now()));
}

/// Retrieve ACP Registry candidates through the local cache and a bounded,
/// non-fatal fetch.
///
/// A missing or unreachable registry yields no registry rows rather than
/// fabricated candidates, and failures are never cached.
pub async fn discover_registry_entries(env: &ProbeEnv) -> Vec<ProviderCatalogEntry> {
    let now = Instant::now();
    {
        let cached = REGISTRY_ENTRIES_CACHE.lock().await;
        if let Some((home, entries, cached_at)) = cached.as_ref() {
            if home == &env.home && registry_entries_cache_is_fresh(*cached_at, now) {
                return entries.clone();
            }
        }
    }
    let cache_dir = registry_cache_dir(&env.home);
    let (entries, publish) = if let Some((manifest, fresh)) = load_registry_cache(&cache_dir) {
        if !fresh {
            let refresh_home = env.home.clone();
            tokio::spawn(async move {
                if let Some(manifest) = fetch_registry().await {
                    publish_refreshed_registry(&refresh_home, &manifest).await;
                }
            });
        }
        (registry_entries_from_manifest(&manifest), true)
    } else {
        fetch_registry().await.map_or_else(
            || (Vec::new(), false),
            |manifest| {
                save_registry_cache(&cache_dir, &manifest);
                (registry_entries_from_manifest(&manifest), true)
            },
        )
    };
    if publish {
        *REGISTRY_ENTRIES_CACHE.lock().await =
            Some((env.home.clone(), entries.clone(), Instant::now()));
    }
    entries
}

/// Map one ACP Registry manifest to registry catalog entries.
#[must_use]
pub fn registry_entries_from_manifest(manifest: &RegistryManifest) -> Vec<ProviderCatalogEntry> {
    manifest
        .agents
        .iter()
        .map(registry_entry_from_agent)
        .collect()
}

fn registry_entry_from_agent(agent: &RegistryAgentEntry) -> ProviderCatalogEntry {
    let pid = ProviderId::new(&agent.id);
    let (command, args, env) = agent.distribution.npx.as_ref().map_or_else(
        || {
            agent.distribution.binary.as_ref().map_or_else(
                || (agent.id.clone(), Vec::new(), HashMap::new()),
                |binary| {
                    (
                        pick_platform_binary(binary).to_string(),
                        Vec::new(),
                        HashMap::new(),
                    )
                },
            )
        },
        |npx| {
            let mut argv = vec![npx.package.clone()];
            if let Some(extra) = &npx.args {
                argv.extend(extra.iter().cloned());
            }
            ("npx".to_string(), argv, npx.env.clone().unwrap_or_default())
        },
    );
    ProviderCatalogEntry {
        provider_id: pid.clone(),
        display_name: agent.name.clone(),
        protocol_kind: ProtocolKind::Acp,
        launch: LaunchStrategy::Acp { command, args, env },
        source: DiscoverySource::AcpRegistry,
        trust: TrustLevel::Registry,
        capabilities: CapabilityDescriptor::acp_full(),
        health: candidate_unavailable_health(&pid, "registry candidate; bounded probe required"),
    }
}

const fn platform_key() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "darwin-aarch64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "darwin-x86_64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x86_64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-aarch64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x86_64"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        "unknown"
    }
}

fn pick_platform_binary(binary: &BinaryDistribution) -> &str {
    let platform_binary = match platform_key() {
        "darwin-aarch64" => binary.darwin_aarch64.as_ref(),
        "darwin-x86_64" => binary.darwin_x86_64.as_ref(),
        "linux-aarch64" => binary.linux_aarch64.as_ref(),
        "linux-x86_64" => binary.linux_x86_64.as_ref(),
        "windows-aarch64" => binary.windows_aarch64.as_ref(),
        "windows-x86_64" => binary.windows_x86_64.as_ref(),
        _ => None,
    };
    if let Some(found) = platform_binary {
        return &found.cmd;
    }
    [
        binary.darwin_aarch64.as_ref(),
        binary.darwin_x86_64.as_ref(),
        binary.linux_aarch64.as_ref(),
        binary.linux_x86_64.as_ref(),
    ]
    .into_iter()
    .flatten()
    .next()
    .map_or("unknown", |found| found.cmd.as_str())
}

/// Merge `extra_dirs` into a probe environment's `PATH` through the
/// `agents-hub` login-equivalent [`PathEnrichment`] merge.
#[must_use]
pub fn probe_env_with_extra_dirs(env: &ProbeEnv, extra_dirs: &[PathBuf]) -> ProbeEnv {
    if extra_dirs.is_empty() {
        return env.clone();
    }
    let caller = env
        .env
        .get("PATH")
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"))
        .unwrap_or_default();
    let Ok(merged) = PathEnrichment::detect(&env.home, &env.env)
        .with_extra_dirs(extra_dirs.to_vec())
        .merge_path(&caller)
    else {
        return env.clone();
    };
    let mut probe_env = env.clone();
    probe_env
        .env
        .insert("PATH".to_owned(), merged.to_string_lossy().into_owned());
    probe_env
}

fn unavailable_health(provider_id: &ProviderId, message: impl Into<String>) -> ProviderHealth {
    ProviderHealth {
        provider_id: provider_id.clone(),
        available: false,
        latency_ms: None,
        message: Some(message.into()),
    }
}

/// Discover PATH-scan catalog entries through the `agents-hub` manifest and
/// discovery surface.
///
/// Emits the full manifest roster in manifest order: a verified command
/// becomes a candidate row; an absent or untrusted command still produces an
/// unavailable row so callers can render the whole priority list.
///
/// # Errors
///
/// Returns `HostError` when explicit config validation fails, the built-in
/// manifest cannot be parsed, or `agents-hub` discovery refuses.
pub async fn discover_path_entries(
    config: &AgentHostConfig,
    suppressed_ids: &[ProviderId],
    env: &ProbeEnv,
    options: &DiscoveryOptions,
) -> HostResult<Vec<ProviderCatalogEntry>> {
    validate_agent_host_config_providers(config)?;

    let manifest = Discovery::builtin_manifest()
        .map_err(|error| HostError::internal(format!("agents-hub manifest invalid: {error}")))?;
    let hub = AgentsHub::new().with_manifest(manifest.clone());

    let report = if options.login_shell {
        hub.discover_with_options(options.clone()).await
    } else {
        let probe_env = probe_env_with_extra_dirs(env, &options.extra_dirs);
        hub.discover(&probe_env).await
    }
    .map_err(|refused| {
        let diagnostic = format_sanitized_diagnostic(&refused);
        tracing::warn!(
            target: "nexus_core::host::discovery",
            refusal_code = refused.code.as_str(),
            recovery_class = refused.code.recovery_class().as_str(),
            stage = refused.stage().as_ref().map(FailureStage::as_str),
            exit_code = refused.exit_code(),
            protocol_code = refused.protocol_code(),
            "agents-hub discovery refused"
        );
        HostError::InternalHostError {
            message: safe_refusal_message(&refused),
            source: Some(diagnostic),
        }
    })?;

    let classification = report.classify(&manifest);
    let verdicts: HashMap<&str, &Discovered> = classification
        .entries
        .iter()
        .map(|(id, verdict)| (id.as_str(), verdict))
        .collect();

    let configured: HashSet<ProviderId> = config
        .providers
        .iter()
        .filter(|pc| pc.enabled)
        .map(ProviderConfig::provider_id)
        .collect();
    let suppressed: HashSet<ProviderId> = suppressed_ids.iter().cloned().collect();

    let mut entries = Vec::with_capacity(manifest.entries.len());
    for entry in &manifest.entries {
        let pid = ProviderId::new(product_provider_id(&entry.id));
        if configured.contains(&pid) || suppressed.contains(&pid) {
            continue;
        }
        let discovered = verdicts
            .get(entry.id.as_str())
            .copied()
            .unwrap_or(&Discovered::NotInstalled);
        entries.push(build_path_entry(entry, pid, discovered, &hub));
    }
    Ok(entries)
}

fn build_path_entry(
    entry: &Entry,
    pid: ProviderId,
    discovered: &Discovered,
    hub: &AgentsHub,
) -> ProviderCatalogEntry {
    let (protocol_kind, args) = entry_protocol(entry);
    let command = entry.command.clone().unwrap_or_else(|| entry.id.clone());
    let display_name = entry
        .display_name
        .clone()
        .unwrap_or_else(|| match protocol_kind {
            ProtocolKind::Acp => format!("{command} (ACP)"),
            ProtocolKind::NativeCli => format!("{command} (native CLI)"),
        });
    let adaptation = agents_hub::classify(entry, discovered, hub);
    let mut capabilities = adaptation
        .profile_bindings
        .iter()
        .find(|row| row.profile == SessionProfile::Agentic && row.driver.is_some())
        .map_or_else(
            || match (protocol_kind, pid.0.as_str()) {
                (ProtocolKind::Acp, _) => CapabilityDescriptor::acp_full(),
                (ProtocolKind::NativeCli, "dsh-native") => CapabilityDescriptor::dsh_limited(),
                (ProtocolKind::NativeCli, _) => CapabilityDescriptor::native_cli_limited(),
            },
            CapabilityDescriptor::from_profile_binding_adaptation,
        );
    if pid.0 == "dsh-native" {
        capabilities.cancellation = false;
    }

    let (launch_command, health) = match discovered {
        Discovered::Verified(handle) => {
            let resolved = hub.registry().resolve(handle).map_or_else(
                |_| command.clone(),
                |runtime| runtime.canonical.to_string_lossy().into_owned(),
            );
            (
                resolved,
                candidate_unavailable_health(&pid, "path candidate; bounded probe required"),
            )
        }
        Discovered::ProbeFailed(_) => (
            command,
            unavailable_health(&pid, "PATH discovery probe failed"),
        ),
        Discovered::UntrustedFile(_) => (
            command,
            unavailable_health(&pid, "PATH file failed trust checks"),
        ),
        Discovered::NotInstalled => (
            command.clone(),
            unavailable_health(&pid, format!("{command} not found on PATH")),
        ),
        _ => (
            command,
            unavailable_health(&pid, "path candidate unavailable"),
        ),
    };

    let launch = match protocol_kind {
        ProtocolKind::Acp => LaunchStrategy::Acp {
            command: launch_command,
            args,
            env: HashMap::new(),
        },
        ProtocolKind::NativeCli => LaunchStrategy::NativeCli {
            command: launch_command,
            args: Vec::new(),
            env: HashMap::new(),
        },
    };

    ProviderCatalogEntry {
        provider_id: pid,
        display_name,
        protocol_kind,
        launch,
        source: DiscoverySource::PathScan,
        trust: TrustLevel::LocalPath,
        capabilities,
        health,
    }
}

/// Discover and admit the provider catalog with explicit environment, options
/// and registry candidates.
///
/// # Errors
///
/// Returns `HostError` when the configured provider set is invalid, discovery
/// refuses, or the catalog merge rejects an entry.
pub async fn discover_provider_catalog_with(
    host_config: &AgentHostConfig,
    env: &ProbeEnv,
    options: &DiscoveryOptions,
    registry_entries: Vec<ProviderCatalogEntry>,
) -> HostResult<Vec<ProviderCatalogEntry>> {
    validate_agent_host_config_providers(host_config)?;
    let suppressed = suppressed_ids(host_config);
    let path_entries = discover_path_entries(host_config, &suppressed, env, options).await?;
    let catalog = ProviderCatalog::build_from_sources(host_config, path_entries, registry_entries)?;
    Ok(catalog.entries)
}

/// Discover and admit the provider catalog against the current process
/// environment.
///
/// # Errors
///
/// Returns `HostError` when the configured provider set is invalid, discovery
/// refuses, or the catalog merge rejects an entry.
pub async fn discover_provider_catalog(
    host_config: &AgentHostConfig,
) -> HostResult<Vec<ProviderCatalogEntry>> {
    let env = ProbeEnv::current();
    let options = DiscoveryOptions::new();
    let registry_entries = discover_registry_entries(&env).await;
    discover_provider_catalog_with(host_config, &env, &options, registry_entries).await
}

// ---------------------------------------------------------------------------
// Readiness / probe mapping
// ---------------------------------------------------------------------------

/// Translate a successful `agents-hub` probe report into the retained product
/// capability descriptor without claiming unproven capabilities.
#[must_use]
pub fn capability_descriptor_from_probe(report: &ProbeReport) -> CapabilityDescriptor {
    let mut descriptor = CapabilityDescriptor::from_capabilities(&report.negotiated);
    descriptor.text_prompt = report.supported_profiles.contains(&report.profile);
    descriptor
}

/// Translate honest `agents-hub` support levels into the retained descriptor.
#[must_use]
pub const fn capability_descriptor_from_support(
    support: &CapabilitySupportSet,
) -> CapabilityDescriptor {
    CapabilityDescriptor::from_support_set(support)
}

/// Safe static diagnostic category for a refused probe (no subprocess, env or
/// config text).
#[must_use]
pub fn safe_refusal_message(refused: &Refused) -> String {
    match refused.code {
        Refusal::NotInstalled => "not installed",
        Refusal::UntrustedFile => "untrusted file",
        Refusal::HostAuthUnavailable => "host_auth_unavailable",
        Refusal::SpawnFailed => "launch failed",
        Refusal::Timeout => "operation timed out",
        Refusal::DescendantsAlive | Refusal::ReclaimUnverified => "cleanup unconfirmed",
        Refusal::ProbeFailed => "probe failed",
        Refusal::Unsupported | Refusal::CapabilityUnproven => "capability unsupported",
        _ => "provider unavailable",
    }
    .to_string()
}

/// Returns the attached `agents-hub` failure stage literal, or `fallback` when
/// no stage was recorded on `refused`.
#[must_use]
pub fn refusal_stage_or<'a>(refused: &Refused, fallback: &'a str) -> &'a str {
    refused.stage().map_or(fallback, |stage| stage.as_str())
}

/// Formats closed-set, secret-free diagnostic metadata from a `Refused` value.
///
/// Never includes `refused.message`, paths, environment values, prompts, or
/// subprocess stderr.
#[must_use]
pub fn format_sanitized_diagnostic(refused: &Refused) -> String {
    use std::fmt::Write;
    let mut out = format!(
        "code={}, recovery={}",
        refused.code.as_str(),
        refused.code.recovery_class().as_str()
    );
    if let Some(stage) = refused.stage() {
        let _ = write!(out, ", stage={}", stage.as_str());
    }
    if let Some(exit_code) = refused.exit_code() {
        let _ = write!(out, ", exit_code={exit_code}");
    }
    if let Some(protocol_code) = refused.protocol_code() {
        let _ = write!(out, ", protocol_code={protocol_code}");
    }
    out
}

/// Combines the static safe refusal category with closed-set diagnostic fields.
#[must_use]
pub fn safe_refusal_message_with_diagnostic(refused: &Refused) -> String {
    format!(
        "{} ({})",
        safe_refusal_message(refused),
        format_sanitized_diagnostic(refused)
    )
}

/// Joined discovery summary projected from `agents-hub`'s `RuntimeSummary`.
#[derive(Debug, Clone)]
pub struct HarnessDiscoverySummary {
    /// Product provider ID mapped from the manifest entry ID.
    pub provider_id: ProviderId,
    /// Canonical manifest entry ID.
    pub entry: String,
    /// Human-readable harness display name.
    pub display_name: Option<String>,
    /// Official project homepage.
    pub homepage: Option<String>,
    /// Short login hint when installed.
    pub login_hint: Option<String>,
    /// Short installation hint when missing.
    pub install_hint: Option<String>,
    /// Sanitized discovery status verdict.
    pub status: RuntimeStatus,
    /// Observed host authentication status.
    pub host_auth: HostAuthStatus,
    /// Profiles supported by registered drivers for this entry.
    pub supported_profiles: Vec<SessionProfile>,
    /// Per-binding, per-profile adaptation rows.
    pub profile_bindings: Vec<ProfileBindingAdaptation>,
    /// Whether any binding supports persistent sessions.
    pub supports_persist_session: bool,
    /// Whether any binding supports `set_model` on an open session.
    pub supports_set_model: bool,
}

/// Discover joined harness summaries through `AgentsHub::discover_summary`.
///
/// # Errors
///
/// Returns a sanitized `HostError::InternalHostError` when `agents-hub`
/// refuses discovery.
pub async fn discover_harness_summaries(
    options: &DiscoveryOptions,
) -> HostResult<Vec<HarnessDiscoverySummary>> {
    let summaries = AgentsHub::new()
        .discover_summary(options.clone())
        .await
        .map_err(|refused| HostError::InternalHostError {
            message: safe_refusal_message(&refused),
            source: Some(format_sanitized_diagnostic(&refused)),
        })?;
    Ok(summaries
        .into_iter()
        .map(|summary| {
            let supports_persist_session = summary
                .profile_bindings
                .iter()
                .any(|row| row.supports_persist_session);
            let supports_set_model = summary
                .profile_bindings
                .iter()
                .any(|row| row.supports_set_model);
            HarnessDiscoverySummary {
                provider_id: ProviderId::new(product_provider_id(&summary.entry)),
                entry: summary.entry,
                display_name: summary.display_name,
                homepage: summary.homepage,
                login_hint: summary.login_hint,
                install_hint: summary.install_hint,
                status: summary.status,
                host_auth: summary.host_auth,
                supported_profiles: summary.adaptation.supported_profiles,
                profile_bindings: summary.profile_bindings,
                supports_persist_session,
                supports_set_model,
            }
        })
        .collect())
}

/// Resolve the manifest `login_hint` (when installed) or `install_hint` (when
/// missing) for either a raw manifest entry ID or a mapped product provider ID.
#[must_use]
pub fn harness_entry_hint(entry_id: &str, installed: bool) -> Option<String> {
    let manifest = Discovery::builtin_manifest().ok()?;
    let entry = manifest.entries.iter().find(|candidate| {
        candidate.id == entry_id || product_provider_id(&candidate.id) == entry_id
    })?;
    if installed {
        entry.login_hint.clone()
    } else {
        entry.install_hint.clone()
    }
}

/// Map one probe outcome to retained provider health.
///
/// A successful handshake whose observed host authentication is unavailable is
/// not ready. A failed probe or unconfirmed cleanup stays unavailable with the
/// static safe category retained as evidence.
#[must_use]
pub fn health_from_probe_result(
    provider_id: &ProviderId,
    result: &Result<ProbeReport, Refused>,
    latency_ms: u64,
) -> ProviderHealth {
    match result {
        Ok(report) if report.host_auth == HostAuthStatus::Unavailable => ProviderHealth {
            provider_id: provider_id.clone(),
            available: false,
            latency_ms: None,
            message: Some("host_auth_unavailable".to_string()),
        },
        Ok(_) => ProviderHealth {
            provider_id: provider_id.clone(),
            available: true,
            latency_ms: Some(latency_ms),
            message: Some("initialize handshake succeeded".to_string()),
        },
        Err(refused) => {
            tracing::warn!(
                target: "nexus_core::host::probe",
                provider_id = %provider_id.0,
                refusal_code = refused.code.as_str(),
                recovery_class = refused.code.recovery_class().as_str(),
                stage = refused.stage().as_ref().map(FailureStage::as_str),
                exit_code = refused.exit_code(),
                protocol_code = refused.protocol_code(),
                "provider readiness probe refused"
            );
            ProviderHealth {
                provider_id: provider_id.clone(),
                available: false,
                latency_ms: None,
                message: Some(safe_refusal_message(refused)),
            }
        }
    }
}

/// Result of one bounded, owner-verified readiness probe through the hub.
#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    /// Retained provider health.
    pub health: ProviderHealth,
    /// Translated capability descriptor, present only when the probe succeeded.
    pub capabilities: Option<CapabilityDescriptor>,
    /// Host authentication status observed for the probed binding.
    pub host_auth: HostAuthStatus,
}

/// Perform one bounded probe through `agents-hub` and map it to retained
/// health/capability semantics.
///
/// Uses `probe_for` or `probe_for_binding` and reads the recorded host auth
/// through `host_auth_status_for` / `host_auth_status_for_binding`.
#[must_use]
pub async fn probe_runtime(
    hub: &AgentsHub,
    provider_id: &ProviderId,
    runtime: &RuntimeHandle,
    profile: SessionProfile,
    binding_id: Option<&str>,
    timeout_ms: u64,
) -> ProbeOutcome {
    let started = Instant::now();
    let budget = Duration::from_millis(timeout_ms.max(1));
    let probe = async {
        match binding_id {
            Some(binding) => hub.probe_for_binding(runtime, binding, profile).await,
            None => hub.probe_for(runtime, profile).await,
        }
    };
    let result: Result<ProbeReport, Refused> = tokio::time::timeout(budget, probe)
        .await
        .unwrap_or_else(|_| Err(Refused::new(Refusal::Timeout, "probe deadline elapsed")));
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let recorded = binding_id.map_or_else(
        || hub.host_auth_status_for(runtime, profile).ok(),
        |binding| {
            hub.host_auth_status_for_binding(runtime, binding, profile)
                .ok()
        },
    );
    let host_auth = recorded.unwrap_or_else(|| {
        result
            .as_ref()
            .map_or(HostAuthStatus::Unobserved, |report| report.host_auth)
    });

    let health = health_from_probe_result(provider_id, &result, latency_ms);
    let capabilities = result.as_ref().ok().map(capability_descriptor_from_probe);
    ProbeOutcome {
        health,
        capabilities,
        host_auth,
    }
}

/// Map probe/launch failures to safe diagnostic text (no subprocess/env dumps).
#[must_use]
pub fn safe_provider_message(error: &HostError) -> String {
    match error.category() {
        "operation_timeout" => "operation timed out".to_string(),
        "cleanup_unconfirmed" => "cleanup unconfirmed".to_string(),
        "launch_failed" => "launch failed".to_string(),
        "provider_unavailable" => "provider unavailable".to_string(),
        _ => error.category().to_string(),
    }
}

fn is_launch_stage(stage: &str) -> bool {
    matches!(
        stage,
        "launch"
            | "initialize"
            | "session"
            | "discovery"
            | "trust"
            | "spawn"
            | "startup"
            | "session_new"
            | "auth_check"
            | "prelude_seal"
    )
}

/// Whether a session launch failure should invalidate provider readiness.
///
/// Launch/initialize/session failures invalidate; a prompt-content timeout or
/// post-launch protocol/internal error does not.
#[must_use]
pub fn is_launch_class_failure(error: &HostError) -> bool {
    match error {
        HostError::LaunchFailed { .. }
        | HostError::CleanupUnconfirmed { .. }
        | HostError::ProviderUnavailable { .. } => true,
        HostError::OperationTimeout { .. }
        | HostError::ProviderProtocolError { .. }
        | HostError::InternalHostError { .. } => error.failure_stage().is_some_and(is_launch_stage),
        HostError::CapabilityUnsupported { .. }
        | HostError::PolicyDenied { .. }
        | HostError::OwnerWorkspaceMismatch { .. }
        | HostError::OperationCancelled { .. } => false,
    }
}

/// Apply the health invalidation rule to one provider health row.
///
/// Returns `true` when the failure invalidated health. A non-launch-class
/// failure (for example a prompt-content timeout) leaves the row untouched.
#[must_use]
pub fn invalidate_health(health: &mut ProviderHealth, error: &HostError) -> bool {
    if !is_launch_class_failure(error) {
        return false;
    }
    health.available = false;
    health.latency_ms = None;
    health.message = Some(safe_provider_message(error));
    true
}

/// Mark a provider unavailable when no verified probe owner was supplied.
pub fn mark_probe_context_unavailable(health: &mut ProviderHealth) {
    health.available = false;
    health.latency_ms = None;
    health.message = Some("probe_context_unavailable".to_string());
}

/// Re-export of [`TimeoutConfig`] default lookup helper for callers building
/// probe budgets from retained config.
#[must_use]
pub const fn probe_timeout_ms(timeouts: &TimeoutConfig) -> u64 {
    timeouts.initialize_ms
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_hub::{
        Capabilities, CapabilitySupport, CapabilitySupportSet, Driver, DriverId, ProfileBinding,
        PureReasoningSupport, RuntimeRegistry, SessionOptions, StructuredShotSupport,
        VerifiedRuntime,
    };
    use async_trait::async_trait;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn provider(id: &str, protocol: &str, command: Option<&str>, enabled: bool) -> ProviderConfig {
        ProviderConfig {
            id: id.to_string(),
            protocol: protocol.to_string(),
            command: command.map(str::to_string),
            args: Vec::new(),
            env: HashMap::new(),
            enabled,
        }
    }

    fn config_with(providers: Vec<ProviderConfig>) -> AgentHostConfig {
        AgentHostConfig {
            providers,
            ..AgentHostConfig::default()
        }
    }

    fn path_entry(id: &str) -> ProviderCatalogEntry {
        ProviderCatalogEntry {
            provider_id: ProviderId::new(id),
            display_name: id.to_string(),
            protocol_kind: ProtocolKind::NativeCli,
            launch: LaunchStrategy::NativeCli {
                command: id.to_string(),
                args: vec![],
                env: HashMap::new(),
            },
            source: DiscoverySource::PathScan,
            trust: TrustLevel::LocalPath,
            capabilities: CapabilityDescriptor::native_cli_limited(),
            health: ProviderHealth {
                provider_id: ProviderId::new(id),
                available: true,
                latency_ms: None,
                message: None,
            },
        }
    }

    fn registry_entry(id: &str) -> ProviderCatalogEntry {
        ProviderCatalogEntry {
            provider_id: ProviderId::new(id),
            display_name: format!("{id} (registry)"),
            protocol_kind: ProtocolKind::Acp,
            launch: LaunchStrategy::Acp {
                command: format!("npx {id}"),
                args: vec![],
                env: HashMap::new(),
            },
            source: DiscoverySource::AcpRegistry,
            trust: TrustLevel::Registry,
            capabilities: CapabilityDescriptor::acp_full(),
            health: ProviderHealth {
                provider_id: ProviderId::new(id),
                available: true,
                latency_ms: None,
                message: None,
            },
        }
    }

    #[cfg(unix)]
    fn write_executable(path: &Path, contents: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, contents).expect("write fixture");
        let mut perms = std::fs::metadata(path).expect("metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("set executable");
    }

    #[cfg(not(unix))]
    fn write_executable(path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("write fixture");
    }

    fn isolated_probe_env(home: &Path, path_dirs: &[PathBuf]) -> ProbeEnv {
        let current = ProbeEnv::current();
        let path = std::env::join_paths(path_dirs)
            .expect("valid PATH")
            .to_string_lossy()
            .into_owned();
        let env = HashMap::from([
            ("PATH".to_string(), path),
            ("HOME".to_string(), home.to_string_lossy().into_owned()),
        ]);
        ProbeEnv::new("/bin/sh", home, current.uid, Duration::from_secs(2), env)
    }

    // -- config tests migrated from nexus-agent-host/src/config.rs ----------

    #[test]
    fn load_config_missing_file_returns_defaults() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config = load_config(temp_dir.path()).expect("defaults");
        assert_eq!(config.max_sessions, 4);
        assert!(config.providers.is_empty());
    }

    #[test]
    fn load_config_valid_file() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let home = temp_dir.path();
        let config_path = agent_host_config_path(home);
        std::fs::create_dir_all(config_path.parent().expect("parent")).expect("dir");
        std::fs::write(
            &config_path,
            r#"
max_sessions = 8
max_ops_per_session = 2

[timeouts]
launch_ms = 20000
initialize_ms = 20000
session_ms = 60000
prompt_ms = 300000
shutdown_ms = 10000

[policy]
unknown_provider = "allow"
allow_model_fallback = false

[[providers]]
id = "claude-native"
protocol = "native_cli"
command = "claude"
args = ["-p"]
enabled = true
"#,
        )
        .expect("write config");

        let config = load_config(home).expect("load config");
        assert_eq!(config.max_sessions, 8);
        assert_eq!(config.max_ops_per_session, 2);
        assert_eq!(config.timeouts.launch_ms, 20_000);
        assert_eq!(config.policy.unknown_provider, "allow");
        assert!(!config.policy.allow_model_fallback);
        assert_eq!(config.providers.len(), 1);
        assert_eq!(config.providers[0].id, "claude-native");
        assert_eq!(config.providers[0].protocol, "native_cli");
    }

    #[test]
    fn load_config_invalid_toml_returns_error() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let home = temp_dir.path();
        let config_path = agent_host_config_path(home);
        std::fs::create_dir_all(config_path.parent().expect("parent")).expect("dir");
        std::fs::write(&config_path, "this is not valid toml {{{{").expect("write config");

        let result = load_config(home);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.category(), "internal_host_error");
        assert!(err.to_string().contains("failed to parse config"));
    }

    #[test]
    fn load_config_partial_toml_uses_defaults() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let home = temp_dir.path();
        let config_path = agent_host_config_path(home);
        std::fs::create_dir_all(config_path.parent().expect("parent")).expect("dir");
        std::fs::write(&config_path, "max_sessions = 2\n").expect("write config");

        let config = load_config(home).expect("partial config");
        assert_eq!(config.max_sessions, 2);
        assert_eq!(config.max_ops_per_session, 1);
        assert_eq!(config.timeouts.launch_ms, 15_000);
        assert_eq!(config.policy.unknown_provider, "deny");
    }

    #[test]
    fn save_config_drops_retired_tool_risk_policy() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_path = agent_host_config_path(temp_dir.path());
        std::fs::create_dir_all(config_path.parent().expect("parent")).expect("dir");
        std::fs::write(
            &config_path,
            "[policy]\nunknown_provider = \"deny\"\nunknown_tool_risk = \"deny\"\n",
        )
        .expect("write config");

        let config = load_config(temp_dir.path()).expect("legacy document remains readable");
        save_config(temp_dir.path(), &config).expect("save normalized config");
        let saved = std::fs::read_to_string(&config_path).expect("read saved config");
        assert!(!saved.contains("unknown_tool_risk"));
        assert!(saved.contains("unknown_provider = \"deny\""));
    }

    #[test]
    fn agent_host_config_path_layout() {
        let home = PathBuf::from("/fake/home");
        assert_eq!(
            agent_host_config_path(&home),
            PathBuf::from("/fake/home/.nexus42/agent-host/config.toml")
        );
    }

    #[test]
    fn validate_workspace_path_accepts_absolute() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        assert!(validate_workspace_path(temp_dir.path()).is_ok());
    }

    #[test]
    fn validate_workspace_path_rejects_relative() {
        let err = validate_workspace_path(Path::new("relative/path")).unwrap_err();
        assert_eq!(err.category(), "policy_denied");
        assert!(err.to_string().contains("absolute path"));
    }

    #[test]
    fn validate_workspace_path_rejects_traversal() {
        let traversal = std::env::temp_dir()
            .join("workspace")
            .join("..")
            .join("etc")
            .join("passwd");
        let err = validate_workspace_path(&traversal).unwrap_err();
        assert_eq!(err.category(), "policy_denied");
        assert!(err.to_string().contains("traversal"));
    }

    #[test]
    fn validate_workspace_path_rejects_nonexistent() {
        let result = validate_workspace_path(Path::new("/nonexistent/path/that/does/not/exist"));
        assert_eq!(result.unwrap_err().category(), "policy_denied");
    }

    #[test]
    fn validate_workspace_path_under_accepts_child_and_boundary() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let child = temp_dir.path().join("workspace");
        std::fs::create_dir_all(&child).expect("create child dir");
        let canonical_boundary = temp_dir.path().canonicalize().expect("canonical boundary");

        let result = validate_workspace_path_under(&child, temp_dir.path()).expect("child");
        assert!(result.starts_with(&canonical_boundary));
        assert!(validate_workspace_path_under(temp_dir.path(), temp_dir.path()).is_ok());
    }

    #[test]
    fn validate_workspace_path_under_rejects_escapes() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let child = temp_dir.path().join("workspace");
        std::fs::create_dir_all(&child).expect("create child dir");

        assert_eq!(
            validate_workspace_path_under(Path::new("/tmp"), temp_dir.path())
                .unwrap_err()
                .category(),
            "policy_denied"
        );
        assert_eq!(
            validate_workspace_path_under(Path::new("relative/path"), temp_dir.path())
                .unwrap_err()
                .category(),
            "policy_denied"
        );
        let traversal = temp_dir.path().join("../../../etc/passwd");
        assert_eq!(
            validate_workspace_path_under(&traversal, temp_dir.path())
                .unwrap_err()
                .category(),
            "policy_denied"
        );
        let nonexistent = temp_dir.path().join("does/not/exist");
        assert_eq!(
            validate_workspace_path_under(&nonexistent, temp_dir.path())
                .unwrap_err()
                .category(),
            "policy_denied"
        );
    }

    #[cfg(unix)]
    #[test]
    fn validate_workspace_path_under_rejects_symlink_escape() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let child = temp_dir.path().join("workspace");
        std::fs::create_dir_all(&child).expect("create child dir");
        let link = child.join("escape_link");
        std::os::unix::fs::symlink("/tmp", &link).expect("create symlink");
        assert_eq!(
            validate_workspace_path_under(&link, &child)
                .unwrap_err()
                .category(),
            "policy_denied"
        );
    }

    #[test]
    fn load_config_from_path_missing_returns_defaults() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_path = temp_dir.path().join("nonexistent.toml");
        let config = load_config_from_path(&config_path).expect("defaults");
        assert_eq!(config.max_sessions, 4);
        assert!(config.providers.is_empty());
    }

    #[test]
    fn load_config_from_path_valid_and_invalid() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_path = temp_dir.path().join("config.toml");
        std::fs::write(&config_path, "max_sessions = 8\n").expect("write");
        assert_eq!(
            load_config_from_path(&config_path)
                .expect("valid")
                .max_sessions,
            8
        );

        std::fs::write(&config_path, "this is not valid toml {{{{").expect("write");
        assert_eq!(
            load_config_from_path(&config_path).unwrap_err().category(),
            "internal_host_error"
        );
    }

    #[test]
    fn save_config_round_trips_through_load() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let mut config = AgentHostConfig {
            max_sessions: 2,
            ..AgentHostConfig::default()
        };
        config.providers.push(ProviderConfig {
            id: "claude".to_string(),
            protocol: "acp".to_string(),
            command: Some("claude-agent-acp".to_string()),
            args: vec!["--stdio".to_string()],
            env: HashMap::from([("MODE".to_string(), "test".to_string())]),
            enabled: true,
        });

        save_config(temp_dir.path(), &config).expect("save");
        let loaded = load_config(temp_dir.path()).expect("load");
        assert_eq!(loaded.max_sessions, 2);
        assert_eq!(loaded.providers.len(), 1);
        assert_eq!(loaded.providers[0].id, "claude");
        assert_eq!(
            loaded.providers[0].command.as_deref(),
            Some("claude-agent-acp")
        );
        assert_eq!(loaded.providers[0].args, vec!["--stdio".to_string()]);
        assert!(loaded.providers[0].enabled);
    }

    #[test]
    fn save_config_creates_dir_and_leaves_no_temp_file() {
        let temp_dir = tempfile::tempdir().expect("temp dir");
        save_config(temp_dir.path(), &AgentHostConfig::default()).expect("save");
        assert!(agent_host_config_dir(temp_dir.path()).is_dir());
        assert!(agent_host_config_path(temp_dir.path()).is_file());
        let leftovers: Vec<_> = std::fs::read_dir(agent_host_config_dir(temp_dir.path()))
            .expect("read config dir")
            .filter_map(std::result::Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "tmp")
            })
            .collect();
        assert!(leftovers.is_empty());
    }

    // -- explicit config validation tests ----------------------------------

    #[test]
    fn validate_provider_config_rules() {
        assert!(validate_provider_config(&provider(
            "claude-native",
            "native_cli",
            Some("claude"),
            true
        ))
        .is_ok());
        assert!(
            validate_provider_config(&provider("claude-native", "native_cli", None, true)).is_err()
        );
        assert!(validate_provider_config(&provider(
            "claude-native",
            "native_cli",
            Some(" "),
            true
        ))
        .is_err());
        assert!(validate_provider_config(&provider(
            "unknown-native",
            "native_cli",
            Some("cmd"),
            true
        ))
        .is_err());
        assert!(validate_provider_config(&provider("bad", "unknown", Some("cmd"), true)).is_err());
        assert!(validate_provider_config(&provider("", "acp", Some("cmd"), true)).is_err());
        assert!(validate_provider_config(&provider(
            "claude-native",
            "native_cli",
            Some("claude"),
            false
        ))
        .is_ok());

        let mut with_args = provider("claude-native", "native_cli", Some("claude"), true);
        with_args.args = vec!["-p".to_string()];
        assert!(validate_provider_config(&with_args).is_err());
    }

    #[test]
    fn no_providers_returns_empty() {
        let entries = entries_from_config(&AgentHostConfig::default()).expect("ok");
        assert!(entries.is_empty());
    }

    #[test]
    fn enabled_provider_produces_entry() {
        let with_args = config_with(vec![ProviderConfig {
            id: "claude-native".to_string(),
            protocol: "native_cli".to_string(),
            command: Some("claude".to_string()),
            args: vec!["-p".to_string()],
            env: HashMap::new(),
            enabled: true,
        }]);
        let err = entries_from_config(&with_args).expect_err("native args rejected");
        assert_eq!(err.category(), "internal_host_error");

        let config = config_with(vec![provider(
            "claude-native",
            "native_cli",
            Some("claude"),
            true,
        )]);
        let entries = entries_from_config(&config).expect("ok");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].provider_id.0, "claude-native");
        assert_eq!(entries[0].source, DiscoverySource::Config);
        assert_eq!(entries[0].trust, TrustLevel::Explicit);
        assert_eq!(entries[0].protocol_kind, ProtocolKind::NativeCli);
        assert!(!entries[0].health.available);
    }

    #[test]
    fn disabled_provider_skipped_and_suppressed() {
        let config = config_with(vec![
            provider("enabled", "acp", Some("cmd"), true),
            provider("disabled", "native_cli", Some("cmd"), false),
        ]);
        let entries = entries_from_config(&config).expect("ok");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].provider_id.0, "enabled");

        let suppressed = suppressed_ids(&config);
        assert_eq!(suppressed.len(), 1);
        assert_eq!(suppressed[0].0, "disabled");
    }

    #[test]
    fn invalid_protocol_returns_error() {
        let config = config_with(vec![provider("bad", "unknown", None, true)]);
        assert!(entries_from_config(&config).is_err());
    }

    // -- catalog merge tests migrated from discovery/catalog.rs ------------

    #[test]
    fn empty_sources_produce_empty_catalog() {
        let catalog =
            ProviderCatalog::build_from_sources(&AgentHostConfig::default(), vec![], vec![])
                .expect("ok");
        assert!(catalog.entries.is_empty());
    }

    #[test]
    fn config_entries_appear_first() {
        let config = config_with(vec![provider("my-provider", "acp", Some("test-cmd"), true)]);
        let catalog = ProviderCatalog::build_from_sources(
            &config,
            vec![path_entry("path-provider")],
            vec![registry_entry("reg-provider")],
        )
        .expect("ok");
        assert_eq!(catalog.entries.len(), 3);
        assert_eq!(catalog.entries[0].provider_id.0, "my-provider");
        assert_eq!(catalog.entries[0].source, DiscoverySource::Config);
        assert_eq!(catalog.entries[1].provider_id.0, "path-provider");
        assert_eq!(catalog.entries[2].provider_id.0, "reg-provider");
    }

    #[test]
    fn path_and_registry_sorted_by_id() {
        let catalog = ProviderCatalog::build_from_sources(
            &AgentHostConfig::default(),
            vec![path_entry("z-path"), path_entry("a-path")],
            vec![registry_entry("z-reg"), registry_entry("a-reg")],
        )
        .expect("ok");
        let ids: Vec<&str> = catalog
            .entries
            .iter()
            .map(|entry| entry.provider_id.0.as_str())
            .collect();
        assert_eq!(ids, vec!["a-path", "z-path", "a-reg", "z-reg"]);
    }

    #[test]
    fn disabled_config_suppresses_matching_auto_discovery() {
        let config = config_with(vec![provider(
            "claude-native",
            "native_cli",
            Some("cmd"),
            false,
        )]);
        let catalog = ProviderCatalog::build_from_sources(
            &config,
            vec![path_entry("claude-native")],
            vec![registry_entry("claude-native")],
        )
        .expect("ok");
        assert!(catalog.entries.is_empty());
    }

    #[test]
    fn config_wins_over_path_collision() {
        let config = config_with(vec![provider(
            "claude-native",
            "native_cli",
            Some("cmd"),
            true,
        )]);
        let catalog =
            ProviderCatalog::build_from_sources(&config, vec![path_entry("claude-native")], vec![])
                .expect("ok");
        assert_eq!(catalog.entries.len(), 1);
        assert_eq!(catalog.entries[0].source, DiscoverySource::Config);
    }

    #[test]
    fn distinct_ids_coexist_and_lookup_helpers_work() {
        let catalog = ProviderCatalog::build_from_sources(
            &AgentHostConfig::default(),
            vec![path_entry("claude-native")],
            vec![registry_entry("claude")],
        )
        .expect("ok");
        assert_eq!(catalog.entries.len(), 2);
        assert!(catalog.find(&ProviderId::new("claude")).is_some());
        assert!(catalog.find(&ProviderId::new("nonexistent")).is_none());
        assert_eq!(catalog.by_protocol(ProtocolKind::NativeCli).len(), 1);
        assert_eq!(catalog.by_protocol(ProtocolKind::Acp).len(), 1);
    }

    #[test]
    fn registry_entries_from_manifest_maps_npx_and_binary_agents() {
        use nexus_contracts::local::acp_runtime::registry_manifest::{
            AgentEntry, Distribution, NpxDistribution, PlatformBinary,
        };
        let manifest = RegistryManifest {
            version: "1.0.0".to_string(),
            agents: vec![
                AgentEntry {
                    id: "npx-agent".to_string(),
                    name: "NPX Agent".to_string(),
                    version: "1.0.0".to_string(),
                    description: None,
                    repository: None,
                    authors: None,
                    license: None,
                    icon: None,
                    distribution: Distribution {
                        npx: Some(NpxDistribution {
                            package: "@scope/agent@1.0.0".to_string(),
                            args: Some(vec!["--flag".to_string()]),
                            env: None,
                        }),
                        binary: None,
                    },
                },
                AgentEntry {
                    id: "bin-agent".to_string(),
                    name: "Binary Agent".to_string(),
                    version: "2.0.0".to_string(),
                    description: None,
                    repository: None,
                    authors: None,
                    license: None,
                    icon: None,
                    distribution: Distribution {
                        npx: None,
                        binary: Some(BinaryDistribution {
                            darwin_aarch64: Some(PlatformBinary {
                                archive: "https://example.invalid/bin.tar.gz".to_string(),
                                cmd: "bin-agent".to_string(),
                                args: None,
                            }),
                            darwin_x86_64: None,
                            linux_aarch64: None,
                            linux_x86_64: None,
                            windows_aarch64: None,
                            windows_x86_64: None,
                        }),
                    },
                },
            ],
            extensions: None,
        };
        let entries = registry_entries_from_manifest(&manifest);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].provider_id.0, "npx-agent");
        assert_eq!(entries[0].source, DiscoverySource::AcpRegistry);
        assert_eq!(entries[0].trust, TrustLevel::Registry);
        assert!(!entries[0].capabilities.set_mode);
        assert!(!entries[0].health.available);
        match &entries[0].launch {
            LaunchStrategy::Acp { command, args, .. } => {
                assert_eq!(command, "npx");
                assert_eq!(
                    args,
                    &vec!["@scope/agent@1.0.0".to_string(), "--flag".to_string()]
                );
            }
            LaunchStrategy::NativeCli { .. } => panic!("registry entries use ACP"),
        }
        assert_eq!(entries[1].provider_id.0, "bin-agent");
        match &entries[1].launch {
            LaunchStrategy::Acp { command, args, .. } => {
                assert_eq!(command, "bin-agent");
                assert_eq!(args.as_slice(), &[] as &[String]);
            }
            LaunchStrategy::NativeCli { .. } => panic!("registry entries use ACP"),
        }
    }

    #[test]
    fn registry_entry_from_spec_maps_acp_registration() {
        let spec = AcpAgentSpec::new("claude-acp", "npx")
            .with_argv(vec!["@anthropic/claude-acp".to_string()]);
        let entry = registry_entry_from_spec(&spec);
        assert_eq!(entry.provider_id.0, "claude-acp");
        assert_eq!(entry.protocol_kind, ProtocolKind::Acp);
        assert_eq!(entry.source, DiscoverySource::AcpRegistry);
        assert_eq!(entry.trust, TrustLevel::Registry);
        assert!(!entry.capabilities.set_mode);
        assert!(!entry.health.available);
        match entry.launch {
            LaunchStrategy::Acp { command, args, .. } => {
                assert_eq!(command, "npx");
                assert_eq!(args, vec!["@anthropic/claude-acp".to_string()]);
            }
            LaunchStrategy::NativeCli { .. } => panic!("registry entry must use ACP launch"),
        }
    }

    // -- agents-hub PATH discovery contract tests --------------------------

    // Unix-only: the fixtures rely on executable-bit and canonical-path
    // semantics; agents-hub is the SSOT for Windows PATHEXT discovery.
    #[cfg(unix)]
    #[tokio::test]
    async fn discover_path_entries_uses_agents_hub_manifest_and_fixture_stub() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let codex_stub = bin.join("codex");
        let omp_stub = bin.join("omp");
        write_executable(&codex_stub, "stub executable\n");
        write_executable(&omp_stub, "stub executable\n");
        // A non-executable file must never resolve to a launchable candidate.
        let muse_file = bin.join("muse");
        std::fs::write(&muse_file, "not executable\n").expect("write non-exec");

        let env = isolated_probe_env(tmp.path(), std::slice::from_ref(&bin));
        let entries = discover_provider_catalog_with(
            &AgentHostConfig::default(),
            &env,
            &DiscoveryOptions::new(),
            vec![],
        )
        .await
        .expect("discovery succeeds");

        let by_id = |id: &str| {
            entries
                .iter()
                .find(|entry| entry.provider_id.0 == id)
                .unwrap_or_else(|| panic!("{id} row missing"))
        };

        let codex = by_id("codex-native");
        assert_eq!(codex.protocol_kind, ProtocolKind::NativeCli);
        assert_eq!(codex.source, DiscoverySource::PathScan);
        assert_eq!(codex.trust, TrustLevel::LocalPath);
        assert!(!codex.health.available);
        assert!(codex
            .health
            .message
            .as_deref()
            .is_some_and(|message| message.contains("bounded probe required")));
        let canonical_codex = std::fs::canonicalize(&codex_stub).expect("canonical stub");
        match &codex.launch {
            LaunchStrategy::NativeCli { command, args, .. } => {
                assert_eq!(command, &canonical_codex.to_string_lossy());
                assert_eq!(args.as_slice(), &[] as &[String]);
            }
            LaunchStrategy::Acp { .. } => panic!("codex-native must launch natively"),
        }

        let omp = by_id("omp");
        assert_eq!(omp.protocol_kind, ProtocolKind::Acp);
        assert!(!omp.capabilities.set_mode);
        match &omp.launch {
            LaunchStrategy::Acp { command, args, .. } => {
                assert_eq!(
                    command,
                    &std::fs::canonicalize(&omp_stub).expect("canonical")
                );
                assert_eq!(args, &vec!["--mode".to_string(), "acp".to_string()]);
            }
            LaunchStrategy::NativeCli { .. } => panic!("omp must launch via ACP"),
        }

        let muse = by_id("muse");
        assert!(!muse.health.available);
        let muse_launch = match &muse.launch {
            LaunchStrategy::Acp { command, .. } | LaunchStrategy::NativeCli { command, .. } => {
                command.clone()
            }
        };
        assert_ne!(
            muse_launch,
            muse_file.to_string_lossy(),
            "a non-executable file must not resolve as a launch candidate"
        );
    }

    // Unix-only: the fixture relies on executable-bit and canonical-path
    // semantics; agents-hub is the SSOT for Windows PATHEXT discovery.
    #[cfg(unix)]
    #[tokio::test]
    async fn discover_path_entries_applies_extra_dirs_through_path_enrichment() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let bin = tmp.path().join("extra-bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let codex_stub = bin.join("codex");
        write_executable(&codex_stub, "stub executable\n");

        // Caller PATH is empty; the extra dir must come from PathEnrichment.
        let env = isolated_probe_env(tmp.path(), &[]);
        let options = DiscoveryOptions::new().with_extra_dirs(vec![bin.clone()]);
        let entries =
            discover_provider_catalog_with(&AgentHostConfig::default(), &env, &options, vec![])
                .await
                .expect("discovery succeeds");

        let codex = entries
            .iter()
            .find(|entry| entry.provider_id.0 == "codex-native")
            .expect("codex-native row");
        match &codex.launch {
            LaunchStrategy::NativeCli { command, .. } => {
                assert_eq!(
                    command,
                    &std::fs::canonicalize(&codex_stub)
                        .expect("canonical")
                        .to_string_lossy()
                );
            }
            LaunchStrategy::Acp { .. } => panic!("codex-native must launch natively"),
        }
    }

    #[tokio::test]
    async fn contract_config_precedence_path_merge_and_disabled_suppression() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        let codex_stub = bin.join("codex");
        let claude_stub = bin.join("claude");
        let omp_stub = bin.join("omp");
        write_executable(&codex_stub, "stub executable\n");
        write_executable(&claude_stub, "stub executable\n");
        write_executable(&omp_stub, "stub executable\n");

        let config = config_with(vec![
            provider("codex-native", "native_cli", Some("codex"), true),
            provider("claude-native", "native_cli", Some("claude"), false),
            ProviderConfig {
                id: "mock-acp".to_string(),
                protocol: "acp".to_string(),
                command: Some("/opt/mock-acp".to_string()),
                args: vec!["--stdio".to_string()],
                env: HashMap::new(),
                enabled: true,
            },
        ]);
        let env = isolated_probe_env(tmp.path(), std::slice::from_ref(&bin));
        let registry = vec![
            registry_entry("claude-native"),
            registry_entry("codex-native"),
            registry_entry("zeta-reg"),
            registry_entry("alpha-reg"),
            registry_entry("omp"),
        ];
        let entries =
            discover_provider_catalog_with(&config, &env, &DiscoveryOptions::new(), registry)
                .await
                .expect("catalog discovery succeeds");

        // Config entries first, in config order; config wins over PATH/registry.
        assert_eq!(entries[0].provider_id.0, "codex-native");
        assert_eq!(entries[0].source, DiscoverySource::Config);
        assert_eq!(entries[0].trust, TrustLevel::Explicit);
        match &entries[0].launch {
            LaunchStrategy::NativeCli { command, .. } => assert_eq!(command, "codex"),
            LaunchStrategy::Acp { .. } => panic!("codex-native must launch natively"),
        }
        assert_eq!(entries[1].provider_id.0, "mock-acp");
        assert_eq!(entries[1].source, DiscoverySource::Config);

        // Disabled config suppresses both PATH and registry candidates.
        assert!(
            entries
                .iter()
                .all(|entry| entry.provider_id.0 != "claude-native"),
            "disabled config must suppress claude-native"
        );

        // PATH entries come before registry entries and are sorted by id.
        let first_registry = entries
            .iter()
            .position(|entry| entry.source == DiscoverySource::AcpRegistry)
            .expect("registry entries present");
        let path_slice = &entries[2..first_registry];
        assert!(
            path_slice
                .iter()
                .all(|entry| entry.source == DiscoverySource::PathScan),
            "all path entries precede registry entries"
        );
        let mut path_ids: Vec<&str> = path_slice
            .iter()
            .map(|entry| entry.provider_id.0.as_str())
            .collect();
        let sorted_path = {
            let mut sorted = path_ids.clone();
            sorted.sort_unstable();
            sorted
        };
        assert_eq!(path_ids, sorted_path, "PATH entries sorted by id");
        path_ids.clear();

        // PATH wins over a colliding registry entry.
        let omp = entries
            .iter()
            .find(|entry| entry.provider_id.0 == "omp")
            .expect("omp row");
        assert_eq!(omp.source, DiscoverySource::PathScan);

        // Registry entries are sorted by id and follow PATH rows.
        let registry_ids: Vec<&str> = entries[first_registry..]
            .iter()
            .map(|entry| entry.provider_id.0.as_str())
            .collect();
        assert_eq!(registry_ids, vec!["alpha-reg", "zeta-reg"]);
    }

    // -- readiness / probe mapping tests -----------------------------------

    fn sample_report(host_auth: HostAuthStatus) -> ProbeReport {
        let declared = Capabilities {
            streaming: true,
            cancel: true,
            permission_policy: false,
            mcp_injection: false,
            resume: true,
        };
        ProbeReport::new(
            RuntimeHandle::mint(),
            DriverId::Acp,
            SessionProfile::Agentic,
            declared,
            CapabilitySupportSet::from_capabilities(declared),
            vec![SessionProfile::Agentic],
            PureReasoningSupport::all(CapabilitySupport::ProtocolUnsupported),
            StructuredShotSupport::all(CapabilitySupport::ProtocolUnsupported),
            host_auth,
            Duration::from_millis(2),
        )
    }

    #[test]
    fn health_from_probe_result_maps_success_host_auth_and_refusals() {
        let pid = ProviderId::new("mock");
        let ready = health_from_probe_result(&pid, &Ok(sample_report(HostAuthStatus::Ready)), 7);
        assert!(ready.available);
        assert_eq!(ready.latency_ms, Some(7));
        assert_eq!(
            ready.message.as_deref(),
            Some("initialize handshake succeeded")
        );

        let unavailable_auth =
            health_from_probe_result(&pid, &Ok(sample_report(HostAuthStatus::Unavailable)), 7);
        assert!(!unavailable_auth.available);
        assert_eq!(
            unavailable_auth.message.as_deref(),
            Some("host_auth_unavailable")
        );

        let timeout = health_from_probe_result(
            &pid,
            &Err(Refused::new(Refusal::Timeout, "deadline elapsed")),
            7,
        );
        assert!(!timeout.available);
        assert_eq!(timeout.message.as_deref(), Some("operation timed out"));

        let cleanup = health_from_probe_result(
            &pid,
            &Err(Refused::new(Refusal::ReclaimUnverified, "reclaim")),
            7,
        );
        assert!(!cleanup.available);
        assert_eq!(cleanup.message.as_deref(), Some("cleanup unconfirmed"));

        let spawn =
            health_from_probe_result(&pid, &Err(Refused::new(Refusal::SpawnFailed, "spawn")), 7);
        assert_eq!(spawn.message.as_deref(), Some("launch failed"));
    }

    #[test]
    fn capability_descriptor_from_probe_never_claims_unproven_fields() {
        let report = sample_report(HostAuthStatus::Ready);
        let descriptor = capability_descriptor_from_probe(&report);
        assert!(descriptor.text_prompt);
        assert!(descriptor.streaming);
        assert!(descriptor.cancellation);
        assert!(descriptor.session_restore);
        assert!(!descriptor.structured_tool_calls);
        assert!(!descriptor.mcp_http);
        assert!(!descriptor.mcp_sse);
        assert!(!descriptor.mcp_stdio);
        assert!(!descriptor.images);
        assert!(!descriptor.audio);
        assert!(!descriptor.embedded_context);
        assert!(!descriptor.set_model);
        assert!(!descriptor.set_mode);
        assert!(!descriptor.diagnostics);
    }

    #[test]
    fn launch_class_failure_and_health_invalidation_rules() {
        assert!(is_launch_class_failure(&HostError::timeout(
            "launch",
            "launch timed out"
        )));
        assert!(is_launch_class_failure(&HostError::timeout(
            "initialize",
            "init timed out"
        )));
        assert!(is_launch_class_failure(&HostError::timeout(
            "session",
            "session timed out"
        )));
        assert!(!is_launch_class_failure(&HostError::timeout(
            "prompt",
            "content timed out"
        )));
        assert!(is_launch_class_failure(&HostError::cleanup_unconfirmed(
            "reclaim unverified"
        )));
        assert!(is_launch_class_failure(&HostError::provider_unavailable(
            "mock", "missing"
        )));
        assert!(is_launch_class_failure(&HostError::launch_failed(
            "mock",
            "spawn failed",
            None
        )));
        assert!(!is_launch_class_failure(
            &HostError::capability_unsupported("mock", "x", "no")
        ));
        assert!(!is_launch_class_failure(&HostError::policy_denied(
            "denied"
        )));
        assert!(!is_launch_class_failure(&HostError::internal("boom")));

        assert_eq!(
            safe_provider_message(&HostError::timeout("prompt", "content timed out")),
            "operation timed out"
        );
        assert_eq!(
            safe_provider_message(&HostError::cleanup_unconfirmed("x")),
            "cleanup unconfirmed"
        );
        assert_eq!(
            safe_provider_message(&HostError::policy_denied("x")),
            "policy_denied"
        );

        let mut health = ProviderHealth {
            provider_id: ProviderId::new("mock"),
            available: true,
            latency_ms: Some(5),
            message: Some("initialize handshake succeeded".to_string()),
        };
        assert!(!invalidate_health(
            &mut health,
            &HostError::timeout("prompt", "content timed out")
        ));
        assert!(health.available, "prompt timeout must keep provider ready");
        assert_eq!(health.latency_ms, Some(5));

        assert!(invalidate_health(
            &mut health,
            &HostError::timeout("initialize", "initialize handshake timed out")
        ));
        assert!(!health.available);
        assert_eq!(health.latency_ms, None);
        assert_eq!(health.message.as_deref(), Some("operation timed out"));

        // A failed/unconfirmed cleanup stays unavailable with retained evidence.
        let mut cleanup = ProviderHealth {
            provider_id: ProviderId::new("mock"),
            available: true,
            latency_ms: Some(3),
            message: None,
        };
        assert!(invalidate_health(
            &mut cleanup,
            &HostError::cleanup_unconfirmed("reclaim unverified")
        ));
        assert!(!cleanup.available);
        assert_eq!(cleanup.message.as_deref(), Some("cleanup unconfirmed"));
        assert!(!invalidate_health(
            &mut cleanup,
            &HostError::timeout("prompt", "content timed out")
        ));
        assert_eq!(
            cleanup.message.as_deref(),
            Some("cleanup unconfirmed"),
            "a later content timeout must not erase retained cleanup evidence"
        );
    }

    #[test]
    fn probe_owner_validation_and_probe_context_unavailable() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let workspace = tmp.path().join("workspace");
        let creator = workspace.join("creator-a");
        std::fs::create_dir_all(&creator).expect("creator ws");

        let owner = SessionOwner {
            creator_id: "creator-a".to_string(),
            workspace_root: creator,
            orchestration_run_id: None,
        };
        assert!(validate_probe_owner(&owner, &workspace).is_ok());

        let outside = SessionOwner {
            creator_id: "creator-a".to_string(),
            workspace_root: tmp.path().join("elsewhere"),
            orchestration_run_id: None,
        };
        std::fs::create_dir_all(&outside.workspace_root).expect("outside ws");
        assert_eq!(
            validate_probe_owner(&outside, &workspace)
                .unwrap_err()
                .category(),
            "policy_denied"
        );

        let mut existing = ProviderHealth {
            provider_id: ProviderId::new("mock"),
            available: true,
            latency_ms: Some(1),
            message: None,
        };
        mark_probe_context_unavailable(&mut existing);
        assert!(!existing.available);
        assert_eq!(
            existing.message.as_deref(),
            Some("probe_context_unavailable")
        );
    }

    // -- agents-hub probe_for / host_auth contract tests -------------------

    struct MockDriver {
        transport: Transport,
        declared: Capabilities,
        host_auth: HostAuthStatus,
        probe_error: Option<Refusal>,
        delay: Duration,
    }

    impl MockDriver {
        fn new(host_auth: HostAuthStatus) -> Self {
            Self {
                transport: Transport::Acp { args: Vec::new() },
                declared: Capabilities {
                    streaming: true,
                    cancel: true,
                    permission_policy: false,
                    mcp_injection: false,
                    resume: true,
                },
                host_auth,
                probe_error: None,
                delay: Duration::ZERO,
            }
        }
    }

    #[async_trait]
    impl Driver for MockDriver {
        fn id(&self) -> DriverId {
            DriverId::Acp
        }

        fn transport(&self) -> Transport {
            self.transport.clone()
        }

        fn declared(&self) -> Capabilities {
            self.declared
        }

        async fn probe(
            &self,
            runtime: &RuntimeHandle,
            _registry: &RuntimeRegistry,
            profile: SessionProfile,
        ) -> Result<ProbeReport, Refused> {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            if let Some(code) = self.probe_error {
                return Err(Refused::new(code, "mock probe refusal"));
            }
            Ok(ProbeReport::new(
                runtime.clone(),
                DriverId::Acp,
                profile,
                self.declared,
                CapabilitySupportSet::from_capabilities(self.declared),
                vec![SessionProfile::Agentic],
                PureReasoningSupport::all(CapabilitySupport::ProtocolUnsupported),
                StructuredShotSupport::all(CapabilitySupport::ProtocolUnsupported),
                self.host_auth,
                Duration::from_millis(1),
            ))
        }

        async fn open(
            &self,
            _runtime: &RuntimeHandle,
            _registry: &RuntimeRegistry,
            _options: SessionOptions,
        ) -> Result<Box<dyn agents_hub::Session>, Refused> {
            Err(Refusal::Unsupported.into())
        }
    }

    fn mock_hub(driver: Arc<dyn Driver>) -> (tempfile::TempDir, AgentsHub, RuntimeHandle) {
        let tmp = tempfile::tempdir().expect("temp dir");
        let path = tmp.path().join("mock-agent");
        write_executable(&path, "stub executable\n");
        let binding = ProfileBinding::new(
            "agentic".to_string(),
            vec![SessionProfile::Agentic],
            driver.transport(),
        );
        let verified =
            VerifiedRuntime::verify("mock-entry".to_string(), vec![binding], None, &path)
                .expect("verify fixture runtime");
        let hub = AgentsHub::with_drivers(vec![driver], tmp.path().to_path_buf());
        let handle = hub.registry().issue(verified);
        (tmp, hub, handle)
    }

    #[tokio::test]
    async fn probe_runtime_uses_probe_for_and_records_ready_host_auth() {
        let (_tmp, hub, handle) = mock_hub(Arc::new(MockDriver::new(HostAuthStatus::Ready)));
        let pid = ProviderId::new("mock-acp");
        let outcome =
            probe_runtime(&hub, &pid, &handle, SessionProfile::Agentic, None, 1_000).await;
        assert!(outcome.health.available);
        assert!(outcome.health.latency_ms.is_some());
        assert_eq!(
            outcome.health.message.as_deref(),
            Some("initialize handshake succeeded")
        );
        assert_eq!(outcome.host_auth, HostAuthStatus::Ready);
        let capabilities = outcome.capabilities.expect("probe capabilities");
        assert!(capabilities.text_prompt);
        assert!(capabilities.streaming);
        assert!(capabilities.cancellation);
        assert!(capabilities.session_restore);
        assert!(!capabilities.structured_tool_calls);
        assert_eq!(
            hub.host_auth_status_for(&handle, SessionProfile::Agentic)
                .expect("host auth status"),
            HostAuthStatus::Ready
        );

        // Named binding path uses probe_for_binding + host_auth_status_for_binding.
        let bound = probe_runtime(
            &hub,
            &pid,
            &handle,
            SessionProfile::Agentic,
            Some("agentic"),
            1_000,
        )
        .await;
        assert!(bound.health.available);
        assert_eq!(bound.host_auth, HostAuthStatus::Ready);
        assert_eq!(
            hub.host_auth_status_for_binding(&handle, "agentic", SessionProfile::Agentic)
                .expect("binding host auth status"),
            HostAuthStatus::Ready
        );
    }

    #[tokio::test]
    async fn probe_runtime_maps_unavailable_host_auth_and_refusals() {
        let pid = ProviderId::new("mock-acp");

        let (_tmp, hub, handle) = mock_hub(Arc::new(MockDriver::new(HostAuthStatus::Unavailable)));
        let outcome =
            probe_runtime(&hub, &pid, &handle, SessionProfile::Agentic, None, 1_000).await;
        assert!(!outcome.health.available);
        assert_eq!(
            outcome.health.message.as_deref(),
            Some("host_auth_unavailable")
        );
        assert_eq!(outcome.host_auth, HostAuthStatus::Unavailable);

        let mut refusing = MockDriver::new(HostAuthStatus::Unobserved);
        refusing.probe_error = Some(Refusal::HostAuthUnavailable);
        let (_tmp, hub, handle) = mock_hub(Arc::new(refusing));
        let outcome =
            probe_runtime(&hub, &pid, &handle, SessionProfile::Agentic, None, 1_000).await;
        assert!(!outcome.health.available);
        assert_eq!(
            outcome.health.message.as_deref(),
            Some("host_auth_unavailable")
        );
        assert!(outcome.capabilities.is_none());
        assert_eq!(outcome.host_auth, HostAuthStatus::Unavailable);
    }

    #[tokio::test]
    async fn probe_runtime_enforces_bounded_timeout() {
        let mut slow = MockDriver::new(HostAuthStatus::Ready);
        slow.delay = Duration::from_millis(500);
        let (_tmp, hub, handle) = mock_hub(Arc::new(slow));
        let pid = ProviderId::new("mock-acp");

        let outcome = probe_runtime(&hub, &pid, &handle, SessionProfile::Agentic, None, 10).await;
        assert!(!outcome.health.available);
        assert_eq!(
            outcome.health.message.as_deref(),
            Some("operation timed out")
        );
        assert!(outcome.capabilities.is_none());
        assert_eq!(outcome.host_auth, HostAuthStatus::Unobserved);
    }

    fn test_registry_manifest(version: &str, agent_id: &str) -> RegistryManifest {
        use nexus_contracts::local::acp_runtime::registry_manifest::{
            AgentEntry, Distribution, NpxDistribution,
        };
        RegistryManifest {
            version: version.to_string(),
            agents: vec![AgentEntry {
                id: agent_id.to_string(),
                name: agent_id.to_string(),
                version: "1.0.0".to_string(),
                description: None,
                repository: None,
                authors: None,
                license: None,
                icon: None,
                distribution: Distribution {
                    npx: Some(NpxDistribution {
                        package: format!("@fixture/{agent_id}"),
                        args: None,
                        env: None,
                    }),
                    binary: None,
                },
            }],
            extensions: None,
        }
    }

    #[test]
    fn registry_entries_cache_ttl_bounds_freshness() {
        let start = Instant::now();
        assert!(registry_entries_cache_is_fresh(
            start,
            (start + REGISTRY_ENTRIES_CACHE_TTL)
                .checked_sub(Duration::from_secs(1))
                .expect("ttl minus one second")
        ));
        assert!(!registry_entries_cache_is_fresh(
            start,
            start + REGISTRY_ENTRIES_CACHE_TTL
        ));
    }

    #[tokio::test]
    async fn registry_entries_cache_expires_and_publishes_refresh() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let home = tmp.path();
        let cache_dir = registry_cache_dir(home);
        save_registry_cache(&cache_dir, &test_registry_manifest("1.0.0", "cached-a"));
        let env = isolated_probe_env(home, &[]);

        let first = discover_registry_entries(&env).await;
        assert_eq!(first[0].provider_id.0, "cached-a");

        save_registry_cache(&cache_dir, &test_registry_manifest("2.0.0", "cached-b"));
        let cached = discover_registry_entries(&env).await;
        assert_eq!(
            cached[0].provider_id.0, "cached-a",
            "a fresh in-memory snapshot is reused before its TTL"
        );

        {
            let mut guard = REGISTRY_ENTRIES_CACHE.lock().await;
            if let Some((_, _, cached_at)) = guard.as_mut() {
                *cached_at = Instant::now()
                    .checked_sub(REGISTRY_ENTRIES_CACHE_TTL + Duration::from_secs(1))
                    .expect("instant before ttl");
            }
        }
        let refreshed = discover_registry_entries(&env).await;
        assert_eq!(
            refreshed[0].provider_id.0, "cached-b",
            "an expired snapshot re-reads the refreshed disk cache"
        );

        let manifest_c = test_registry_manifest("3.0.0", "cached-c");
        publish_refreshed_registry(home, &manifest_c).await;
        let published = discover_registry_entries(&env).await;
        assert_eq!(
            published[0].provider_id.0, "cached-c",
            "a background refresh publishes its entries into memory"
        );
    }

    #[test]
    fn sanitized_diagnostic_formats_closed_fields_without_secret_echo() {
        let secret = "SUPER_SECRET_RAW_REFUSAL_TEXT_123";
        let refused = Refused::new(Refusal::SpawnFailed, secret).with_diagnostic(
            agents_hub::DiagnosticContext::new(FailureStage::Spawn)
                .with_exit_code(127)
                .with_protocol_code(-32001),
        );
        let diagnostic = format_sanitized_diagnostic(&refused);
        assert_eq!(
            diagnostic,
            "code=SPAWN_FAILED, recovery=retry, stage=spawn, exit_code=127, protocol_code=-32001"
        );
        assert!(!diagnostic.contains(secret));
        let combined = safe_refusal_message_with_diagnostic(&refused);
        assert!(combined.starts_with("launch failed ("));
        assert!(!combined.contains(secret));
        assert_eq!(refusal_stage_or(&refused, "fallback"), "spawn");

        let unstaged = Refused::new(Refusal::Timeout, secret);
        assert_eq!(refusal_stage_or(&unstaged, "prompt"), "prompt");
        assert_eq!(
            format_sanitized_diagnostic(&unstaged),
            "code=TIMEOUT, recovery=retry"
        );
    }

    #[test]
    fn launch_class_failure_accepts_legacy_and_failure_stage_values() {
        for stage in [
            "launch",
            "initialize",
            "session",
            "discovery",
            "trust",
            "spawn",
            "startup",
            "session_new",
            "auth_check",
            "prelude_seal",
        ] {
            assert!(
                is_launch_class_failure(&HostError::timeout(stage, "timed out")),
                "stage {stage} must be launch-class"
            );
        }
        for stage in [
            "prompt",
            "prompt_dispatch",
            "stream",
            "approval",
            "cancel",
            "reclaim",
            "catalog",
        ] {
            assert!(
                !is_launch_class_failure(&HostError::timeout(stage, "timed out")),
                "stage {stage} must not be launch-class"
            );
        }
    }

    #[test]
    fn launch_class_failure_classifies_protocol_and_non_launch_errors_by_stage() {
        let ready_health = || ProviderHealth {
            provider_id: ProviderId::new("mock"),
            available: true,
            latency_ms: Some(12),
            message: Some("initialize handshake succeeded".to_string()),
        };

        for stage in [
            "initialize",
            "session_new",
            "spawn",
            "startup",
            "auth_check",
        ] {
            let err = HostError::protocol_error(
                "protocol failure",
                Some(format!(
                    "code=protocol_error, recovery=retryable, stage={stage}"
                )),
            );
            assert!(
                is_launch_class_failure(&err),
                "protocol error at stage {stage} must be launch-class"
            );
            let mut health = ready_health();
            assert!(
                invalidate_health(&mut health, &err),
                "protocol error at stage {stage} must invalidate health"
            );
            assert!(!health.available);
        }

        for stage in [
            "prompt_dispatch",
            "stream",
            "approval",
            "cancel",
            "reclaim",
            "catalog",
        ] {
            let err = HostError::protocol_error(
                "protocol failure",
                Some(format!(
                    "code=protocol_error, recovery=retryable, stage={stage}"
                )),
            );
            assert!(
                !is_launch_class_failure(&err),
                "protocol error at stage {stage} must not be launch-class"
            );
            let mut health = ready_health();
            assert!(
                !invalidate_health(&mut health, &err),
                "protocol error at stage {stage} must not invalidate health"
            );
            assert!(health.available);
        }

        let unstaged = HostError::protocol_error("protocol failure", None);
        assert!(!is_launch_class_failure(&unstaged));
        let mut health = ready_health();
        assert!(!invalidate_health(&mut health, &unstaged));
        assert!(health.available);

        for err in [
            HostError::policy_denied("policy denied (code=policy_denied, stage=session_new)"),
            HostError::capability_unsupported(
                ProviderId::new("mock"),
                "streaming",
                "unsupported (code=unsupported, stage=session_new)",
            ),
            HostError::cancelled("cancelled (code=cancelled, stage=session_new)"),
        ] {
            assert!(
                !is_launch_class_failure(&err),
                "non-launch error variant must not be launch-class: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn discover_harness_summaries_reports_new_drivers_and_capability_honesty() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        write_executable(&bin.join("omp"), "stub\n");
        write_executable(&bin.join("pi"), "stub\n");

        let options = DiscoveryOptions::new().with_extra_dirs(vec![bin.clone()]);
        let summaries = discover_harness_summaries(&options)
            .await
            .expect("summaries");
        let by_entry = |id: &str| {
            summaries
                .iter()
                .find(|row| row.entry == id)
                .unwrap_or_else(|| panic!("missing summary for {id}"))
        };

        let omp = by_entry("omp");
        assert_eq!(omp.display_name.as_deref(), Some("oh-my-pi"));
        assert!(omp.supported_profiles.contains(&SessionProfile::Agentic));
        assert!(omp
            .supported_profiles
            .contains(&SessionProfile::PureReasoning));
        assert!(omp
            .supported_profiles
            .contains(&SessionProfile::StructuredShot));
        assert!(omp
            .profile_bindings
            .iter()
            .any(|row| { row.driver == Some(agents_hub::DriverId::OmpRpc) }));
        assert!(omp
            .profile_bindings
            .iter()
            .any(|row| { row.driver == Some(agents_hub::DriverId::OmpStructuredShot) }));
        assert!(omp.supports_set_model);
        assert!(!omp.supports_persist_session);

        let pi = by_entry("pi");
        assert_eq!(pi.display_name.as_deref(), Some("Pi Coding Agent"));
        assert!(pi
            .profile_bindings
            .iter()
            .any(|row| { row.driver == Some(agents_hub::DriverId::PiRpc) }));
        assert!(pi.supports_set_model);
        assert!(pi.supports_persist_session);

        let codex = by_entry("codex");
        assert_eq!(codex.provider_id.0, "codex-native");
        assert!(codex.supports_set_model);
        assert!(!codex.supports_persist_session);

        let claude = by_entry("claude");
        assert_eq!(claude.provider_id.0, "claude-native");
        assert!(!claude.supports_set_model);
        assert!(!claude.supports_persist_session);

        // `dsh` has both native_sdk (dsh) and acp bindings; check the native row specifically.
        let dsh = by_entry("dsh");
        assert_eq!(dsh.provider_id.0, "dsh-native");
        let dsh_native = dsh
            .profile_bindings
            .iter()
            .find(|row| row.driver == Some(agents_hub::DriverId::Dsh))
            .expect("dsh native binding");
        assert!(!dsh_native.supports_set_model);
        assert!(!dsh_native.supports_persist_session);

        // Verify hints resolve by both raw manifest entry id and product provider id.
        assert_eq!(
            harness_entry_hint("claude", true),
            harness_entry_hint("claude-native", true)
        );
        assert!(harness_entry_hint("claude-native", true).is_some());
        assert!(harness_entry_hint("claude-native", false).is_some());
        assert!(harness_entry_hint("pi", false).is_some());
        assert!(harness_entry_hint("nonexistent-harness-id", false).is_none());

        // Verify discover_path_entries reflects honest set_model & dsh cancellation=false.
        let env = isolated_probe_env(tmp.path(), &[bin]);
        let path_entries = discover_path_entries(
            &AgentHostConfig::default(),
            &[],
            &env,
            &DiscoveryOptions::new(),
        )
        .await
        .expect("path entries");
        let path_by_id = |id: &str| {
            path_entries
                .iter()
                .find(|entry| entry.provider_id.0 == id)
                .unwrap_or_else(|| panic!("missing path entry {id}"))
        };
        assert!(path_by_id("codex-native").capabilities.set_model);
        assert!(path_by_id("pi").capabilities.set_model);
        assert!(path_by_id("omp").capabilities.set_model);
        assert!(!path_by_id("claude-native").capabilities.set_model);
        assert!(!path_by_id("dsh-native").capabilities.set_model);
        assert!(!path_by_id("dsh-native").capabilities.cancellation);
        assert_eq!(path_by_id("omp").display_name, "oh-my-pi");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn agents_hub_tracing_emits_closed_set_events_without_secret_echo() {
        use std::sync::{Arc, Mutex};

        type CapturedDiscoveryEvents = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;

        struct EventCapture {
            events: CapturedDiscoveryEvents,
        }

        struct Visitor(Vec<(String, String)>);

        impl tracing::field::Visit for Visitor {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                self.0.push((field.name().to_owned(), value.to_owned()));
            }
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                self.0.push((field.name().to_owned(), value.to_string()));
            }
            fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
                self.0.push((field.name().to_owned(), value.to_string()));
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.push((field.name().to_owned(), format!("{value:?}")));
            }
        }

        impl tracing::Subscriber for EventCapture {
            fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {
            }
            fn event(&self, event: &tracing::Event<'_>) {
                let mut visitor = Visitor(Vec::new());
                event.record(&mut visitor);
                self.events
                    .lock()
                    .expect("lock")
                    .push((event.metadata().target().to_owned(), visitor.0));
            }
            fn enter(&self, _span: &tracing::span::Id) {}
            fn exit(&self, _span: &tracing::span::Id) {}
        }

        let secret = "SECRET_PROMPT_SENTINEL_DISCOVER_772";
        let events = Arc::new(Mutex::new(Vec::new()));
        let subscriber = EventCapture {
            events: Arc::clone(&events),
        };
        let dispatch = tracing::Dispatch::new(subscriber);
        // Keep two live Dispatches so tracing-core does not take the
        // `has_just_one` path where another thread's NoSubscriber caches
        // `Interest::never()`.
        let _multi_dispatch_guard = tracing::Dispatch::new(EventCapture {
            events: Arc::new(Mutex::new(Vec::new())),
        });
        let _guard = tracing::dispatcher::set_default(&dispatch);
        tracing::callsite::rebuild_interest_cache();

        let _ = discover_harness_summaries(&DiscoveryOptions::new())
            .await
            .expect("discover summaries");
        let _ = health_from_probe_result(
            &ProviderId::new("mock"),
            &Err(Refused::new(Refusal::ProbeFailed, secret).with_diagnostic(
                agents_hub::DiagnosticContext::new(FailureStage::Initialize).with_exit_code(7),
            )),
            5,
        );

        let captured = events.lock().expect("lock");
        assert!(
            captured.iter().any(|(target, fields)| {
                target == "agents_hub"
                    && fields
                        .iter()
                        .any(|(key, value)| key == "operation" && value == "discover")
            }),
            "expected closed-set agents_hub discover event: {captured:?}"
        );
        assert!(
            captured.iter().any(|(target, fields)| {
                target == "nexus_core::host::probe"
                    && fields
                        .iter()
                        .any(|(key, value)| key == "refusal_code" && value == "PROBE_FAILED")
            }),
            "expected sanitized probe refusal event"
        );
        for (_, fields) in captured.iter() {
            for (_, value) in fields {
                assert!(
                    !value.contains(secret),
                    "tracing leaked secret sentinel: {value}"
                );
            }
        }
    }
}
