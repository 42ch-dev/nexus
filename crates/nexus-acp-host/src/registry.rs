//! ACP Registry manifest fetcher + local cache.
//!
//! Fetches the ACP Registry from the CDN, parses agent manifests, and
//! implements local caching with stale-while-revalidate semantics.
//!
//! # Architecture
//!
//! ```text
//! RegistryCache ──► $HOME/.nexus42/registry/
//!                  ├── cache.json          # Full registry response
//!                  └── cache_meta.json     # Fetch timestamp, version
//! ```
//!
//! # Cache Policy
//!
//! | Scenario | Behavior |
//! |----------|----------|
//! | Cache exists, < 24h old | Use cache, no network |
//! | Cache exists, >= 24h old | Use cache immediately, fetch in background |
//! | Cache exists, no network | Use cache (offline mode) |
//! | No cache, no network | Error |
//!
//! # Design Notes
//!
//! The registry types are now imported from the generated `registry_manifest.rs`
//! (codegenned from `schemas/acp-runtime/registry-manifest.schema.json`).
//! This ensures consistency between the schema and the implementation.
//!
//! The `RegistryManifest` type is aliased as `Registry` for convenience.
//! Additional helper methods are added via an extension trait.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use nexus_contracts::local::acp_runtime::registry_manifest::{
    AgentEntry as GeneratedAgentEntry, BinaryDistribution as GeneratedBinaryDistribution,
    Distribution as GeneratedDistribution, NpxDistribution as GeneratedNpxDistribution,
    PlatformBinary as GeneratedPlatformBinary, RegistryManifest,
};

pub const REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";

/// Maximum cache age before stale-while-revalidate kicks in.
const CACHE_MAX_AGE: Duration = Duration::from_hours(24);

/// Cache file name for the full registry JSON.
const CACHE_FILE: &str = "cache.json";

/// Cache file name for metadata (fetch timestamp, version).
const CACHE_META_FILE: &str = "cache_meta.json";

/// Subdirectory under $HOME for nexus42 data.
const NEXUS_DIR: &str = ".nexus42";

/// Subdirectory under nexus42 dir for registry cache.
const REGISTRY_DIR: &str = "registry";

pub type Registry = RegistryManifest;

/// A single agent entry in the ACP Registry (alias for generated type).
pub type AgentEntry = GeneratedAgentEntry;

/// Agent distribution configuration (alias for generated type).
pub type Distribution = GeneratedDistribution;

/// NPX-based distribution configuration (alias for generated type).
pub type NpxDistribution = GeneratedNpxDistribution;

/// Binary distribution configuration with per-platform entries (alias for generated type).
pub type BinaryDistribution = GeneratedBinaryDistribution;

/// Platform-specific binary distribution (alias for generated type).
pub type PlatformBinary = GeneratedPlatformBinary;

pub trait DistributionExt {
    /// Returns the distribution source kind: "npx" or "binary".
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheMeta {
    /// ISO 8601 timestamp of when the cache was fetched.
    pub fetched_at: String,
    /// Registry version string from the cached response.
    pub registry_version: String,
}

impl CacheMeta {
    /// Create a new cache metadata entry.
    #[must_use]
    pub fn new(registry_version: &str) -> Self {
        Self {
            fetched_at: chrono::Utc::now().to_rfc3339(),
            registry_version: registry_version.to_string(),
        }
    }

    /// Parse `fetched_at` into a `SystemTime`. Returns `None` if parsing fails.
    #[must_use]
    pub fn fetched_time(&self) -> Option<SystemTime> {
        chrono::DateTime::parse_from_rfc3339(&self.fetched_at)
            .ok()
            .map(std::convert::Into::into)
    }

    /// Returns the age of this cache entry, or `None` if the timestamp is invalid.
    #[must_use]
    pub fn age(&self) -> Option<Duration> {
        self.fetched_time().map(|t| {
            SystemTime::now()
                .duration_since(t)
                .unwrap_or(Duration::ZERO)
        })
    }

    /// Returns `true` if the cache is within the max age (fresh).
    #[must_use]
    pub fn is_fresh(&self) -> bool {
        self.age().is_some_and(|age| age < CACHE_MAX_AGE)
    }
}

/// Write `data` to a sibling temp file and rename it over `path`, so readers
/// never observe a partially written cache file.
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

///
/// The client implements a stale-while-revalidate caching strategy:
/// - Fresh cache (< 24h): return immediately, no network
/// - Stale cache (>= 24h): return cached data, spawn background refresh
/// - No cache or network failure: appropriate error or offline fallback
pub struct RegistryClient {
    /// Path to the registry cache directory.
    cache_dir: PathBuf,
    /// HTTP client for fetching from the CDN.
    http: reqwest::Client,
    /// Registry JSON endpoint; production default is [`REGISTRY_URL`].
    endpoint: String,
}

impl RegistryClient {
    /// Create a new registry client with default settings.
    ///
    /// Uses `$HOME/.nexus42/registry/` as the cache directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the HOME directory cannot be determined or HTTP client fails.
    pub fn new() -> anyhow::Result<Self> {
        let home =
            dirs::home_dir().context("Cannot determine HOME directory for registry cache")?;
        let cache_dir = home.join(NEXUS_DIR).join(REGISTRY_DIR);
        Ok(Self {
            cache_dir,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .context("Failed to build HTTP client")?,
            endpoint: REGISTRY_URL.to_string(),
        })
    }

    /// Create a registry client with a custom cache directory (for testing).
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client fails to build.
    pub fn with_cache_dir(cache_dir: PathBuf) -> anyhow::Result<Self> {
        Ok(Self {
            cache_dir,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .context("Failed to build HTTP client")?,
            endpoint: REGISTRY_URL.to_string(),
        })
    }

    /// Create a registry client with a custom cache directory and registry endpoint.
    #[cfg(test)]
    fn with_cache_dir_and_endpoint(cache_dir: PathBuf, endpoint: String) -> anyhow::Result<Self> {
        let mut client = Self::with_cache_dir(cache_dir)?;
        client.endpoint = endpoint;
        Ok(client)
    }

    /// Return the cache directory path.
    #[must_use]
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Path to the cached registry JSON file.
    fn cache_file_path(&self) -> PathBuf {
        self.cache_dir.join(CACHE_FILE)
    }

    /// Path to the cache metadata file.
    fn meta_file_path(&self) -> PathBuf {
        self.cache_dir.join(CACHE_META_FILE)
    }

    /// Load cached registry data from disk.
    ///
    /// Returns `None` if no cache exists or the data is corrupted.
    fn load_cached(&self) -> Option<Registry> {
        let cache_path = self.cache_file_path();
        if !cache_path.exists() {
            return None;
        }

        let data = std::fs::read_to_string(&cache_path).ok()?;
        serde_json::from_str(&data).ok()
    }

    /// Load cache metadata from disk.
    ///
    /// Returns `None` if no metadata exists or it's corrupted.
    fn load_meta(&self) -> Option<CacheMeta> {
        let meta_path = self.meta_file_path();
        if !meta_path.exists() {
            return None;
        }

        let data = std::fs::read_to_string(&meta_path).ok()?;
        serde_json::from_str(&data).ok()
    }

    /// Save registry data and metadata to disk.
    fn save_cache(&self, registry: &Registry) -> std::io::Result<()> {
        Self::save_to_dir(&self.cache_dir, registry)
    }

    /// Write registry data and metadata into `dir`, replacing each file atomically.
    fn save_to_dir(dir: &Path, registry: &Registry) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let cache_data = serde_json::to_vec_pretty(registry)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        write_atomic(&dir.join(CACHE_FILE), &cache_data)?;

        let meta = CacheMeta::new(&registry.version);
        let meta_data = serde_json::to_vec_pretty(&meta)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        write_atomic(&dir.join(CACHE_META_FILE), &meta_data)?;

        Ok(())
    }

    /// Fetch the registry from the CDN over HTTP.
    async fn fetch_from_cdn(&self) -> anyhow::Result<Registry> {
        info!("Fetching ACP Registry from {}", self.endpoint);

        let response = self
            .http
            .get(&self.endpoint)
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

        let registry: Registry =
            serde_json::from_str(&body).context("Failed to parse ACP Registry JSON response")?;

        info!(
            "Fetched registry v{} with {} agents",
            registry.version,
            registry.agents.len()
        );

        Ok(registry)
    }

    /// Fetch the registry and save to cache.
    ///
    /// Cache persistence is best-effort: a successfully fetched registry is
    /// returned even when writing it to disk fails.
    async fn fetch_and_cache(&self) -> anyhow::Result<Registry> {
        let registry = self.fetch_from_cdn().await?;
        if let Err(e) = self.save_cache(&registry) {
            warn!("Failed to save registry cache: {}", e);
        }
        Ok(registry)
    }

    /// Get the registry, using cache when available.
    ///
    /// Implements stale-while-revalidate:
    /// - Fresh cache (< 24h): return cached data immediately
    /// - Stale cache (>= 24h): return cached data, spawn background refresh
    /// - No cache: fetch from CDN, blocking
    ///
    /// # Errors
    ///
    /// Returns an error if fetching from CDN fails and no cache is available.
    pub async fn get_registry(&self) -> anyhow::Result<Registry> {
        if let Some(cached) = self.load_cached() {
            if let Some(meta) = self.load_meta() {
                if meta.is_fresh() {
                    info!("Using fresh registry cache (fetched: {})", meta.fetched_at);
                    return Ok(cached);
                }
                info!(
                    "Registry cache is stale (fetched: {}), refreshing in background",
                    meta.fetched_at
                );
                let cache_dir = self.cache_dir.clone();
                let http = self.http.clone();
                let endpoint = self.endpoint.clone();
                tokio::spawn(async move {
                    match Self::fetch_and_save(http, &endpoint, &cache_dir).await {
                        Ok((version, count)) => {
                            info!(
                                "Background refresh complete: v{} ({} agents)",
                                version, count
                            );
                        }
                        Err(e) => {
                            warn!("Background registry refresh failed: {}", e);
                        }
                    }
                });
                return Ok(cached);
            }
            return Ok(cached);
        }

        self.fetch_and_cache().await
    }

    /// Fetch from CDN and save to the given directory (static helper for background refresh).
    ///
    /// The HTTP request is wrapped with a 60-second timeout to prevent resource
    /// leaks if the CDN hangs indefinitely.
    async fn fetch_and_save(
        http: reqwest::Client,
        endpoint: &str,
        cache_dir: &Path,
    ) -> anyhow::Result<(String, usize)> {
        let response = tokio::time::timeout(Duration::from_mins(1), http.get(endpoint).send())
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

        let agent_count = registry.agents.len();
        let version = registry.version.clone();

        Self::save_to_dir(cache_dir, &registry).context("Failed to write registry cache")?;

        Ok((version, agent_count))
    }

    /// Force a fresh fetch from the CDN, bypassing cache.
    ///
    /// # Errors
    ///
    /// Returns an error if the fetch fails.
    pub async fn refresh(&self) -> anyhow::Result<Registry> {
        self.fetch_and_cache().await
    }

    /// Find an agent by exact ID/name or partial match on id/name.
    ///
    /// Returns the first matching agent, or `None` if no match found.
    /// The `query` is case-insensitive. Matching is tiered, and registry order
    /// decides the winner within each tier:
    /// 1. Exact agent ID or name (e.g. "claude" matches id "claude" or name "Claude")
    /// 2. Prefix of agent ID or name (e.g. "claude" matches "claude-acp")
    /// 3. Substring of agent ID or name
    #[must_use]
    pub fn find_agent<'a>(&self, registry: &'a Registry, query: &str) -> Option<&'a AgentEntry> {
        let query_lower = query.to_lowercase();
        registry
            .agents
            .iter()
            .find(|agent| {
                agent.id.to_lowercase() == query_lower || agent.name.to_lowercase() == query_lower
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

    /// Fetch from raw JSON string (for testing without network).
    #[cfg(test)]
    fn parse_registry_json(json: &str) -> anyhow::Result<Registry> {
        let registry: Registry = serde_json::from_str(json)?;
        Ok(registry)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Sample registry JSON matching the live ACP CDN format.
    const SAMPLE_REGISTRY: &str = r#"{
        "version": "1.0.0",
        "agents": [
            {
                "id": "claude-acp",
                "name": "Claude Agent",
                "version": "0.18.0",
                "description": "ACP wrapper for Anthropic's Claude",
                "repository": "https://github.com/zed-industries/claude-agent-acp",
                "authors": ["Anthropic"],
                "license": "proprietary",
                "icon": "https://cdn.agentclientprotocol.com/registry/v1/latest/claude-acp.svg",
                "distribution": {
                    "npx": {
                        "package": "@zed-industries/claude-agent-acp@0.18.0"
                    }
                }
            },
            {
                "id": "codex-acp",
                "name": "Codex Agent",
                "version": "0.9.4",
                "description": "ACP adapter for OpenAI's Codex",
                "distribution": {
                    "binary": {
                        "darwin-aarch64": {
                            "archive": "https://example.com/codex-darwin-aarch64.tar.gz",
                            "cmd": "codex-acp"
                        },
                        "linux-x86_64": {
                            "archive": "https://example.com/codex-linux-x86_64.tar.gz",
                            "cmd": "codex-acp"
                        }
                    }
                }
            },
            {
                "id": "gemini",
                "name": "Gemini Agent",
                "version": "1.2.0",
                "description": "Google Gemini ACP agent",
                "distribution": {
                    "npx": {
                        "package": "@google/gemini-acp@1.2.0",
                        "args": ["--verbose"]
                    }
                }
            }
        ],
        "extensions": []
    }"#;

    /// An empty registry with a newer version than [`SAMPLE_REGISTRY`].
    const NEWER_REGISTRY: &str = r#"{"version": "2.0.0", "agents": [], "extensions": []}"#;

    /// Registry where only the later entry's ID matches `claude` exactly.
    const AMBIGUOUS_ID_REGISTRY: &str = r#"{
        "version": "1.0.0",
        "agents": [
            {
                "id": "claude-acp",
                "name": "Claude Agent",
                "version": "0.18.0",
                "distribution": {
                    "npx": { "package": "@zed-industries/claude-agent-acp@0.18.0" }
                }
            },
            {
                "id": "claude",
                "name": "Claude Code",
                "version": "1.0.0",
                "distribution": {
                    "npx": { "package": "claude@1.0.0" }
                }
            }
        ],
        "extensions": []
    }"#;

    /// Registry where only the later entry's name matches `claude` exactly.
    const AMBIGUOUS_NAME_REGISTRY: &str = r#"{
        "version": "1.0.0",
        "agents": [
            {
                "id": "claude-acp",
                "name": "Claude Agent",
                "version": "0.18.0",
                "distribution": {
                    "npx": { "package": "@zed-industries/claude-agent-acp@0.18.0" }
                }
            },
            {
                "id": "claude-cli",
                "name": "Claude",
                "version": "1.0.0",
                "distribution": {
                    "npx": { "package": "claude-cli@1.0.0" }
                }
            }
        ],
        "extensions": []
    }"#;

    /// Serve `body` once over a loopback HTTP listener and return its URL.
    async fn spawn_registry_server(body: &'static str) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback registry server");
        let addr = listener.local_addr().expect("read server address");
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept registry request");
            let mut buf = [0_u8; 1024];
            let _ = socket.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write registry response");
        });
        (format!("http://{addr}/registry.json"), handle)
    }

    /// Serve `body` once over a loopback HTTP listener, but hold the response
    /// until the returned release sender fires.
    ///
    /// Returns the URL, a receiver that resolves once the request has been read,
    /// and the sender that unblocks the response.
    async fn spawn_gated_registry_server(
        body: &'static str,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback registry server");
        let addr = listener.local_addr().expect("read server address");
        let (request_seen_tx, request_seen_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept registry request");
            let mut buf = [0_u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = request_seen_tx.send(());
            let _ = release_rx.await;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write registry response");
        });
        (
            format!("http://{addr}/registry.json"),
            request_seen_rx,
            release_tx,
            handle,
        )
    }

    /// List sibling `*.tmp` files left behind in a cache directory.
    fn leftover_temp_files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read cache directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| {
                std::path::Path::new(name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
            })
            .collect()
    }

    /// Poll the on-disk cache until it holds `version`, bounded to 5 seconds.
    async fn wait_for_cached_version(client: &RegistryClient, version: &str) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if client
                .load_cached()
                .is_some_and(|registry| registry.version == version)
            {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Create a registry client backed by a temp directory.
    fn make_test_client() -> (RegistryClient, TempDir) {
        let tmp = TempDir::new().expect("Failed to create temp dir");
        let client = RegistryClient::with_cache_dir(tmp.path().to_path_buf())
            .expect("Failed to create client");
        (client, tmp)
    }

    #[test]
    fn parse_valid_registry() {
        let (_client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        assert_eq!(registry.version, "1.0.0");
        assert_eq!(registry.agents.len(), 3);
        assert_eq!(registry.extensions.as_ref().map_or(0, Vec::len), 0);

        let empty = RegistryClient::parse_registry_json(
            r#"{"version": "1.0.0", "agents": [], "extensions": []}"#,
        )
        .unwrap();
        assert!(empty.agents.is_empty(), "empty agents is valid");
    }

    #[test]
    fn parse_agent_npx_distribution() {
        let (_client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let claude = &registry.agents[0];
        assert_eq!(claude.id, "claude-acp");
        assert_eq!(claude.name, "Claude Agent");
        assert_eq!(claude.version, "0.18.0");
        assert_eq!(
            claude.description.as_deref(),
            Some("ACP wrapper for Anthropic's Claude")
        );
        assert_eq!(
            claude.repository.as_deref(),
            Some("https://github.com/zed-industries/claude-agent-acp")
        );
        assert_eq!(
            claude.authors.as_deref(),
            Some(&["Anthropic".to_string()][..])
        );
        assert_eq!(claude.license.as_deref(), Some("proprietary"));

        let npx = claude.distribution.npx.as_ref().unwrap();
        assert_eq!(npx.package, "@zed-industries/claude-agent-acp@0.18.0");
        assert_eq!(DistributionExt::source_kind(&claude.distribution), "npx");
        assert!(claude.distribution.binary.is_none());
    }

    #[test]
    fn parse_agent_binary_distribution() {
        let (_client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let codex = &registry.agents[1];
        assert_eq!(codex.id, "codex-acp");
        assert_eq!(codex.name, "Codex Agent");
        assert_eq!(DistributionExt::source_kind(&codex.distribution), "binary");
        assert!(codex.distribution.npx.is_none());

        let binary = codex.distribution.binary.as_ref().unwrap();
        let darwin = binary.darwin_aarch64.as_ref().unwrap();
        assert_eq!(
            darwin.archive,
            "https://example.com/codex-darwin-aarch64.tar.gz"
        );
        assert_eq!(darwin.cmd, "codex-acp");
    }

    #[test]
    fn parse_npx_with_args() {
        let (_client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let gemini = &registry.agents[2];
        assert_eq!(gemini.id, "gemini");
        let npx = gemini.distribution.npx.as_ref().unwrap();
        assert_eq!(npx.args.as_deref(), Some(&["--verbose".to_string()][..]));
    }

    #[test]
    fn parse_minimal_agent() {
        let json = r#"{
            "version": "1.0.0",
            "agents": [
                {
                    "id": "minimal-agent",
                    "name": "Minimal",
                    "version": "0.1.0",
                    "distribution": {
                        "npx": { "package": "@scope/minimal@0.1.0" }
                    }
                }
            ]
        }"#;
        let (_client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(json).unwrap();

        assert_eq!(registry.agents.len(), 1);
        let agent = &registry.agents[0];
        assert_eq!(agent.id, "minimal-agent");
        assert!(agent.description.is_none());
        assert!(agent.repository.is_none());
        assert!(agent.authors.is_none());
        assert!(agent.license.is_none());
    }

    #[test]
    fn parse_invalid_json_fails() {
        let (_client, _tmp) = make_test_client();
        let result = RegistryClient::parse_registry_json("not json");
        assert!(result.is_err());
    }

    #[test]
    fn parse_missing_required_field_fails() {
        let json = r#"{
            "version": "1.0.0",
            "agents": [
                {
                    "id": "broken",
                    "name": "Broken",
                    "version": "0.1.0"
                }
             ]
         }"#;
        let (_client, _tmp) = make_test_client();
        let result = RegistryClient::parse_registry_json(json);
        assert!(result.is_err());

        let missing_version = r#"{"agents": []}"#;
        assert!(
            RegistryClient::parse_registry_json(missing_version).is_err(),
            "missing version must fail"
        );

        let missing_agents = r#"{"version": "1.0.0"}"#;
        assert!(
            RegistryClient::parse_registry_json(missing_agents).is_err(),
            "missing agents must fail"
        );
    }

    #[test]
    fn cache_write_and_read() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        client.save_cache(&registry).expect("Failed to save cache");

        assert!(client.cache_file_path().exists());
        assert!(client.meta_file_path().exists());

        let loaded = client.load_cached().expect("Failed to load cache");
        assert_eq!(loaded, registry);
    }

    #[test]
    fn cache_meta_stored_and_loaded() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        client.save_cache(&registry).expect("Failed to save cache");

        let meta = client.load_meta().expect("Failed to load meta");
        assert_eq!(meta.registry_version, "1.0.0");
        assert!(meta.fetched_time().is_some());
    }

    #[test]
    fn cache_miss_returns_none() {
        let (client, _tmp) = make_test_client();
        assert!(client.load_cached().is_none());
        assert!(client.load_meta().is_none());
    }

    #[test]
    fn cache_directory_created_on_save() {
        let tmp = TempDir::new().unwrap();
        let nested_dir = tmp.path().join("deeply").join("nested").join("cache");
        let client =
            RegistryClient::with_cache_dir(nested_dir.clone()).expect("Failed to create client");

        assert!(!nested_dir.exists());
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();
        client.save_cache(&registry).expect("Failed to save cache");
        assert!(nested_dir.exists());
    }

    #[test]
    fn cache_corrupted_json_returns_none() {
        let (client, _tmp) = make_test_client();

        std::fs::create_dir_all(client.cache_dir()).expect("Failed to create dir");
        std::fs::write(client.cache_file_path(), "not valid json{")
            .expect("Failed to write bad cache");

        assert!(client.load_cached().is_none());
    }

    #[test]
    fn cache_corrupted_meta_returns_none() {
        let (client, _tmp) = make_test_client();

        std::fs::create_dir_all(client.cache_dir()).expect("Failed to create dir");
        std::fs::write(client.meta_file_path(), "not valid json{")
            .expect("Failed to write bad meta");

        assert!(client.load_meta().is_none());
    }

    #[test]
    fn cache_meta_is_fresh_when_new() {
        let meta = CacheMeta::new("1.0.0");
        assert!(meta.is_fresh());
    }

    #[test]
    fn cache_meta_age_works() {
        let meta = CacheMeta::new("1.0.0");
        let age = meta.age().expect("Failed to get age");
        assert!(age < Duration::from_secs(5));
    }

    #[test]
    fn cache_meta_invalid_timestamp_not_fresh() {
        let meta = CacheMeta {
            fetched_at: "not-a-timestamp".to_string(),
            registry_version: "1.0.0".to_string(),
        };
        assert!(!meta.is_fresh());
        assert!(meta.age().is_none());
    }

    #[test]
    fn find_agent_by_exact_id() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "claude-acp");
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, "claude-acp");
    }

    #[test]
    fn find_agent_prefers_exact_id_over_earlier_prefix_match() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(AMBIGUOUS_ID_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "claude");
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, "claude");
    }

    #[test]
    fn find_agent_prefers_exact_name_over_earlier_prefix_match() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(AMBIGUOUS_NAME_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "claude");
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, "claude-cli");
    }

    #[test]
    fn find_agent_by_prefix() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "claude");
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, "claude-acp");
    }

    #[test]
    fn find_agent_by_name_prefix() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "Codex");
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, "codex-acp");
    }

    #[test]
    fn find_agent_case_insensitive() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "CLAUDE-ACP");
        assert!(found.is_some());
        assert_eq!(found.unwrap().id, "claude-acp");
    }

    #[test]
    fn find_agent_not_found() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "nonexistent");
        assert!(found.is_none());
    }

    #[test]
    fn find_agent_empty_query() {
        let (client, _tmp) = make_test_client();
        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let found = client.find_agent(&registry, "");
        assert!(found.is_some());
    }

    #[test]
    fn distribution_source_kind_npx() {
        let dist = Distribution {
            npx: Some(NpxDistribution {
                package: "pkg".to_string(),
                args: None,
                env: None,
            }),
            binary: None,
        };
        assert_eq!(DistributionExt::source_kind(&dist), "npx");
    }

    #[test]
    fn distribution_source_kind_binary() {
        let dist = Distribution {
            npx: None,
            binary: Some(BinaryDistribution {
                darwin_aarch64: None,
                darwin_x86_64: None,
                linux_aarch64: None,
                linux_x86_64: None,
                windows_aarch64: None,
                windows_x86_64: None,
            }),
        };
        assert_eq!(DistributionExt::source_kind(&dist), "binary");
    }

    #[test]
    fn distribution_source_kind_unknown() {
        let dist = Distribution {
            npx: None,
            binary: None,
        };
        assert_eq!(DistributionExt::source_kind(&dist), "unknown");
    }

    #[tokio::test]
    async fn get_registry_uses_cache_when_fresh() {
        let (client, _tmp) = make_test_client();

        let registry = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();
        client.save_cache(&registry).unwrap();

        let result = client.get_registry().await.unwrap();
        assert_eq!(result.version, "1.0.0");
        assert_eq!(result.agents.len(), 3);
    }

    #[tokio::test]
    async fn get_registry_returns_error_when_no_cache_and_no_network() {
        let tmp = TempDir::new().expect("Failed to create temp dir");
        // Port 1 is never served; the connection is refused, so the fetch fails.
        let client = RegistryClient::with_cache_dir_and_endpoint(
            tmp.path().to_path_buf(),
            "http://127.0.0.1:1/registry.json".to_string(),
        )
        .expect("Failed to create client");

        assert!(client.load_cached().is_none(), "no cache was written");

        let err = client
            .get_registry()
            .await
            .expect_err("get_registry must fail when no cache and fetch fails");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Failed to fetch ACP Registry"),
            "expected a fetch failure, got: {msg}"
        );
    }

    #[tokio::test]
    async fn stale_cache_returns_before_background_response_completes() {
        let (endpoint, request_seen, release, server) =
            spawn_gated_registry_server(NEWER_REGISTRY).await;
        let tmp = TempDir::new().expect("Failed to create temp dir");
        let client =
            RegistryClient::with_cache_dir_and_endpoint(tmp.path().to_path_buf(), endpoint)
                .expect("Failed to create client");

        let stale = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();
        client.save_cache(&stale).unwrap();
        let aged = CacheMeta {
            fetched_at: "2020-01-01T00:00:00Z".to_string(),
            registry_version: "1.0.0".to_string(),
        };
        write_atomic(
            &client.meta_file_path(),
            &serde_json::to_vec(&aged).unwrap(),
        )
        .unwrap();

        let returned = tokio::time::timeout(Duration::from_secs(2), client.get_registry())
            .await
            .expect("stale cache must be served while the background response is blocked")
            .unwrap();
        assert_eq!(returned.version, "1.0.0");

        tokio::time::timeout(Duration::from_secs(5), request_seen)
            .await
            .expect("background refresh must reach the configured endpoint")
            .expect("request notification channel");
        assert_eq!(
            client.load_cached().unwrap().version,
            "1.0.0",
            "cache must not refresh before the response is released"
        );

        release.send(()).expect("release background response");
        assert!(
            wait_for_cached_version(&client, "2.0.0").await,
            "background refresh must fetch the configured endpoint; cache holds {:?}",
            client.load_cached().map(|registry| registry.version)
        );
        assert_eq!(
            client.load_meta().unwrap().registry_version,
            "2.0.0",
            "refresh must rewrite cache metadata atomically"
        );
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    #[tokio::test]
    async fn fetch_and_save_reports_cache_write_failure_and_cleans_temp() {
        let (endpoint, server) = spawn_registry_server(SAMPLE_REGISTRY).await;
        let tmp = TempDir::new().expect("Failed to create temp dir");
        // A directory where the cache file belongs makes the atomic rename fail.
        std::fs::create_dir(tmp.path().join(CACHE_FILE)).expect("Failed to block cache path");

        let err = RegistryClient::fetch_and_save(reqwest::Client::new(), &endpoint, tmp.path())
            .await
            .expect_err("background cache write failure must surface as Err");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("Failed to write registry cache"),
            "error chain must name cache persistence, got: {msg}"
        );
        // The temp file was written before the rename; a missing temp path would
        // fail with NotFound instead, making the cleanup check vacuous.
        let io_err = err
            .chain()
            .find_map(|cause| cause.downcast_ref::<std::io::Error>())
            .expect("cache write failure must carry an io error");
        assert_ne!(
            io_err.kind(),
            std::io::ErrorKind::NotFound,
            "rename must have operated on a created temp file"
        );
        assert!(
            leftover_temp_files(tmp.path()).is_empty(),
            "failed atomic write must clean its temp file, found: {:?}",
            leftover_temp_files(tmp.path())
        );
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    #[tokio::test]
    async fn refresh_returns_registry_when_cache_write_fails() {
        let (endpoint, server) = spawn_registry_server(SAMPLE_REGISTRY).await;
        let tmp = TempDir::new().expect("Failed to create temp dir");
        let client =
            RegistryClient::with_cache_dir_and_endpoint(tmp.path().to_path_buf(), endpoint)
                .expect("Failed to create client");
        std::fs::create_dir(client.cache_file_path()).expect("Failed to block cache path");

        let registry = client
            .refresh()
            .await
            .expect("a successful fetch must be returned even when cache persistence fails");
        assert_eq!(registry.version, "1.0.0");
        assert!(client.load_cached().is_none(), "nothing was cached");
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_and_save_reports_temp_creation_failure() {
        use std::os::unix::fs::PermissionsExt;

        let (endpoint, server) = spawn_registry_server(SAMPLE_REGISTRY).await;
        let tmp = TempDir::new().expect("Failed to create temp dir");
        let dir = tmp.path().to_path_buf();
        let set_mode = |mode: u32| {
            let mut permissions = std::fs::metadata(&dir)
                .expect("stat cache directory")
                .permissions();
            permissions.set_mode(mode);
            std::fs::set_permissions(&dir, permissions).expect("chmod cache directory");
        };

        set_mode(0o555);
        if std::fs::write(dir.join("probe"), b"probe").is_ok() {
            // Privileged runners ignore directory permissions; nothing to assert.
            set_mode(0o755);
            let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
            return;
        }

        let err = RegistryClient::fetch_and_save(reqwest::Client::new(), &endpoint, &dir)
            .await
            .expect_err("temp file creation failure must surface as Err");
        assert!(
            format!("{err:#}").contains("Failed to write registry cache"),
            "error chain must name cache persistence, got: {err:#}"
        );
        set_mode(0o755);
        // EACCES blocks temp creation, so there is no leftover to assert here;
        // temp cleanup is proven by the failed-rename test.
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    #[test]
    fn registry_serialization_roundtrip() {
        let (_client, _tmp) = make_test_client();
        let original = RegistryClient::parse_registry_json(SAMPLE_REGISTRY).unwrap();

        let json = serde_json::to_string(&original).unwrap();
        let deserialized: Registry = serde_json::from_str(&json).unwrap();
        assert_eq!(original, deserialized);
    }
}
