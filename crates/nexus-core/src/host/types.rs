//! Retained product config and DTO types for the core host wiring.
//!
//! These shapes were owned by `nexus-agent-host`; they stay on the Nexus side
//! of the replacement boundary while `agents-hub` owns the harness
//! implementation. Public shapes consumed by `nexus-core-node` and existing
//! tests are preserved. See `docs/specs/agents/agent-host.md` and the
//! replacement ADR.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Result type for host configuration and readiness operations.
pub type HostResult<T> = Result<T, HostError>;

/// Unique identifier for a discovered provider.
///
/// ACP registry entries use the agent ID from the registry; native CLI
/// entries use distinct IDs like `claude-native` to avoid collision.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProviderId(pub String);

impl ProviderId {
    /// Create a new provider ID from a string.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
}

impl From<String> for ProviderId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for ProviderId {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Unique identifier for a host-managed session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HostSessionId(pub Uuid);

impl HostSessionId {
    /// Create a new random session ID.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl std::fmt::Display for HostSessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Default for HostSessionId {
    fn default() -> Self {
        Self::new()
    }
}

/// Unique identifier for a host operation within a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HostOperationId(pub Uuid);

impl HostOperationId {
    /// Create a new random operation ID.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl std::fmt::Display for HostOperationId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Default for HostOperationId {
    fn default() -> Self {
        Self::new()
    }
}

/// Host error taxonomy retained from `nexus-agent-host`.
#[derive(Debug)]
pub enum HostError {
    /// Provider unavailable: registry entry missing, command not on PATH,
    /// or health probe failed.
    ProviderUnavailable {
        provider_id: ProviderId,
        message: String,
    },

    /// Provider launch failed: spawn/stdio/connection setup error.
    LaunchFailed {
        provider_id: ProviderId,
        message: String,
        source: Option<String>,
    },

    /// Requested capability not supported by the provider.
    CapabilityUnsupported {
        provider_id: ProviderId,
        capability: String,
        message: String,
    },

    /// Operation denied by host policy.
    PolicyDenied {
        provider_id: Option<ProviderId>,
        session_id: Option<HostSessionId>,
        message: String,
    },

    /// Session cwd does not belong to the verified Creator workspace.
    OwnerWorkspaceMismatch {
        provider_id: Option<ProviderId>,
        message: String,
    },

    /// Owned process cleanup could not be confirmed reaped/quiescent.
    CleanupUnconfirmed {
        provider_id: Option<ProviderId>,
        session_id: Option<HostSessionId>,
        message: String,
    },

    /// Stage-level timeout exceeded.
    OperationTimeout {
        provider_id: Option<ProviderId>,
        session_id: Option<HostSessionId>,
        op_id: Option<HostOperationId>,
        stage: String,
        message: String,
    },

    /// Operation cancelled by host or user.
    OperationCancelled {
        provider_id: Option<ProviderId>,
        session_id: Option<HostSessionId>,
        op_id: Option<HostOperationId>,
        message: String,
    },

    /// Protocol-level error from the provider.
    ProviderProtocolError {
        provider_id: Option<ProviderId>,
        session_id: Option<HostSessionId>,
        op_id: Option<HostOperationId>,
        message: String,
        source: Option<String>,
    },

    /// Internal host invariant violation or unexpected state.
    InternalHostError {
        message: String,
        source: Option<String>,
    },
}

impl HostError {
    /// Create a provider-unavailable error.
    #[must_use]
    pub fn provider_unavailable(
        provider_id: impl Into<ProviderId>,
        message: impl std::fmt::Display,
    ) -> Self {
        Self::ProviderUnavailable {
            provider_id: provider_id.into(),
            message: message.to_string(),
        }
    }

    /// Create a launch-failed error.
    #[must_use]
    pub fn launch_failed(
        provider_id: impl Into<ProviderId>,
        message: impl std::fmt::Display,
        source: Option<String>,
    ) -> Self {
        Self::LaunchFailed {
            provider_id: provider_id.into(),
            message: message.to_string(),
            source,
        }
    }

    /// Create a capability-unsupported error.
    #[must_use]
    pub fn capability_unsupported(
        provider_id: impl Into<ProviderId>,
        capability: impl std::fmt::Display,
        message: impl std::fmt::Display,
    ) -> Self {
        Self::CapabilityUnsupported {
            provider_id: provider_id.into(),
            capability: capability.to_string(),
            message: message.to_string(),
        }
    }

    /// Create a policy-denied error.
    #[must_use]
    pub fn policy_denied(message: impl std::fmt::Display) -> Self {
        Self::PolicyDenied {
            provider_id: None,
            session_id: None,
            message: message.to_string(),
        }
    }

    /// Create an owner-workspace-mismatch error.
    #[must_use]
    pub fn owner_workspace_mismatch(message: impl std::fmt::Display) -> Self {
        Self::OwnerWorkspaceMismatch {
            provider_id: None,
            message: message.to_string(),
        }
    }

    /// Create a cleanup-unconfirmed error.
    #[must_use]
    pub fn cleanup_unconfirmed(message: impl std::fmt::Display) -> Self {
        Self::CleanupUnconfirmed {
            provider_id: None,
            session_id: None,
            message: message.to_string(),
        }
    }

    /// Create an operation-timeout error.
    #[must_use]
    pub fn timeout(stage: impl std::fmt::Display, message: impl std::fmt::Display) -> Self {
        Self::OperationTimeout {
            provider_id: None,
            session_id: None,
            op_id: None,
            stage: stage.to_string(),
            message: message.to_string(),
        }
    }

    /// Create an operation-cancelled error.
    #[must_use]
    pub fn cancelled(message: impl std::fmt::Display) -> Self {
        Self::OperationCancelled {
            provider_id: None,
            session_id: None,
            op_id: None,
            message: message.to_string(),
        }
    }

    /// Create a provider-protocol error.
    #[must_use]
    pub fn protocol_error(message: impl std::fmt::Display, source: Option<String>) -> Self {
        Self::ProviderProtocolError {
            provider_id: None,
            session_id: None,
            op_id: None,
            message: message.to_string(),
            source,
        }
    }

    /// Create an internal host error.
    #[must_use]
    pub fn internal(message: impl std::fmt::Display) -> Self {
        Self::InternalHostError {
            message: message.to_string(),
            source: None,
        }
    }

    /// Attach provider context to an error.
    #[must_use]
    pub fn with_provider(mut self, provider_id: ProviderId) -> Self {
        match &mut self {
            Self::ProviderUnavailable {
                provider_id: pid, ..
            }
            | Self::LaunchFailed {
                provider_id: pid, ..
            }
            | Self::CapabilityUnsupported {
                provider_id: pid, ..
            } => {
                *pid = provider_id;
            }
            Self::PolicyDenied {
                provider_id: pid, ..
            }
            | Self::OwnerWorkspaceMismatch {
                provider_id: pid, ..
            }
            | Self::CleanupUnconfirmed {
                provider_id: pid, ..
            }
            | Self::OperationTimeout {
                provider_id: pid, ..
            }
            | Self::ProviderProtocolError {
                provider_id: pid, ..
            } => {
                *pid = Some(provider_id);
            }
            _ => {}
        }
        self
    }

    /// Attach session context to an error.
    #[must_use]
    pub const fn with_session(mut self, session_id: HostSessionId) -> Self {
        match &mut self {
            Self::PolicyDenied {
                session_id: sid, ..
            }
            | Self::CleanupUnconfirmed {
                session_id: sid, ..
            }
            | Self::OperationTimeout {
                session_id: sid, ..
            }
            | Self::OperationCancelled {
                session_id: sid, ..
            }
            | Self::ProviderProtocolError {
                session_id: sid, ..
            } => {
                *sid = Some(session_id);
            }
            _ => {}
        }
        self
    }

    /// Attach operation context to an error.
    #[must_use]
    pub const fn with_op(mut self, op_id: HostOperationId) -> Self {
        match &mut self {
            Self::OperationTimeout { op_id: oid, .. }
            | Self::OperationCancelled { op_id: oid, .. }
            | Self::ProviderProtocolError { op_id: oid, .. } => {
                *oid = Some(op_id);
            }
            _ => {}
        }
        self
    }

    /// Return the error category name for telemetry.
    #[must_use]
    pub const fn category(&self) -> &'static str {
        match self {
            Self::ProviderUnavailable { .. } => "provider_unavailable",
            Self::LaunchFailed { .. } => "launch_failed",
            Self::CapabilityUnsupported { .. } => "capability_unsupported",
            Self::PolicyDenied { .. } => "policy_denied",
            Self::OwnerWorkspaceMismatch { .. } => "owner_workspace_mismatch",
            Self::CleanupUnconfirmed { .. } => "cleanup_unconfirmed",
            Self::OperationTimeout { .. } => "operation_timeout",
            Self::OperationCancelled { .. } => "operation_cancelled",
            Self::ProviderProtocolError { .. } => "provider_protocol_error",
            Self::InternalHostError { .. } => "internal_host_error",
        }
    }

    /// Return the sanitized diagnostic source string, when attached.
    #[must_use]
    pub fn diagnostic_source(&self) -> Option<&str> {
        match self {
            Self::LaunchFailed { source, .. }
            | Self::ProviderProtocolError { source, .. }
            | Self::InternalHostError { source, .. } => source.as_deref(),
            _ => None,
        }
    }

    /// Return the lifecycle failure stage when present.
    ///
    /// Returns the explicit `stage` field for [`Self::OperationTimeout`], or
    /// extracts `stage=<value>` from sanitized diagnostic metadata carried in
    /// `diagnostic_source()` or a trailing `(code=..., stage=...)` suffix.
    #[must_use]
    pub fn failure_stage(&self) -> Option<&str> {
        match self {
            Self::OperationTimeout { stage, .. } => Some(stage.as_str()),
            Self::LaunchFailed { source, .. }
            | Self::ProviderProtocolError { source, .. }
            | Self::InternalHostError { source, .. } => {
                source.as_deref().and_then(parse_stage_from_diagnostic)
            }
            Self::ProviderUnavailable { message, .. }
            | Self::CapabilityUnsupported { message, .. }
            | Self::PolicyDenied { message, .. }
            | Self::CleanupUnconfirmed { message, .. }
            | Self::OperationCancelled { message, .. } => parse_stage_from_message(message),
            Self::OwnerWorkspaceMismatch { .. } => None,
        }
    }
}

fn parse_stage_from_diagnostic(diagnostic: &str) -> Option<&str> {
    diagnostic.split(',').find_map(|part| {
        let value = part.trim().strip_prefix("stage=")?;
        (!value.is_empty()).then_some(value)
    })
}

fn parse_stage_from_message(message: &str) -> Option<&str> {
    let (_, suffix) = message.rsplit_once(" (")?;
    let diagnostic = suffix.strip_suffix(')')?;
    if !diagnostic.starts_with("code=") {
        return None;
    }
    parse_stage_from_diagnostic(diagnostic)
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProviderUnavailable {
                provider_id,
                message,
            } => write!(f, "provider unavailable [{provider_id}]: {message}"),
            Self::LaunchFailed {
                provider_id,
                message,
                source,
            } => {
                write!(f, "launch failed [{provider_id}]: {message}")?;
                if let Some(src) = source {
                    write!(f, " (source: {src})")?;
                }
                Ok(())
            }
            Self::CapabilityUnsupported {
                provider_id,
                capability,
                message,
            } => write!(
                f,
                "capability unsupported [{provider_id}/{capability}]: {message}"
            ),
            Self::PolicyDenied { message, .. } => write!(f, "policy denied: {message}"),
            Self::OwnerWorkspaceMismatch { message, .. } => {
                write!(f, "owner workspace mismatch: {message}")
            }
            Self::CleanupUnconfirmed { message, .. } => {
                write!(f, "cleanup unconfirmed: {message}")
            }
            Self::OperationTimeout { stage, message, .. } => {
                write!(f, "timeout [{stage}]: {message}")
            }
            Self::OperationCancelled { message, .. } => write!(f, "cancelled: {message}"),
            Self::ProviderProtocolError {
                message, source, ..
            } => {
                write!(f, "protocol error: {message}")?;
                if let Some(src) = source {
                    write!(f, " (source: {src})")?;
                }
                Ok(())
            }
            Self::InternalHostError { message, source } => {
                write!(f, "internal host error: {message}")?;
                if let Some(src) = source {
                    write!(f, " (source: {src})")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for HostError {}

/// Agent host configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHostConfig {
    /// Maximum concurrent sessions (default: 4).
    #[serde(default = "default_max_sessions")]
    pub max_sessions: usize,

    /// Maximum concurrent operations per session (default: 1).
    #[serde(default = "default_max_ops_per_session")]
    pub max_ops_per_session: usize,

    /// Timeout configuration.
    #[serde(default)]
    pub timeouts: TimeoutConfig,

    /// Policy configuration.
    #[serde(default)]
    pub policy: PolicyConfig,

    /// Explicit provider configurations.
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
}

/// Timeout configuration (all values in milliseconds).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeoutConfig {
    /// Provider launch timeout (default: 15s).
    #[serde(default = "default_launch_ms")]
    pub launch_ms: u64,

    /// ACP initialize handshake timeout (default: 15s).
    #[serde(default = "default_initialize_ms")]
    pub initialize_ms: u64,

    /// Session creation timeout (default: 30s).
    #[serde(default = "default_session_ms")]
    pub session_ms: u64,

    /// Prompt/operation execution timeout (default: 180s).
    #[serde(default = "default_prompt_ms")]
    pub prompt_ms: u64,

    /// Graceful shutdown timeout (default: 5s).
    #[serde(default = "default_shutdown_ms")]
    pub shutdown_ms: u64,
}

/// Policy configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    /// How to handle unknown (not explicitly configured) providers.
    /// "deny" or "allow" (default: "deny").
    #[serde(default = "default_unknown_provider")]
    pub unknown_provider: String,

    /// Whether to allow model fallback when `set_model` fails (default: true).
    #[serde(default = "default_allow_model_fallback")]
    pub allow_model_fallback: bool,
}

/// Per-provider configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    /// Provider ID.
    pub id: String,

    /// Protocol kind: "acp" or `native_cli`.
    pub protocol: String,

    /// Command to execute (for native CLI providers).
    pub command: Option<String>,

    /// Command arguments.
    #[serde(default)]
    pub args: Vec<String>,

    /// Environment variables.
    #[serde(default)]
    pub env: std::collections::HashMap<String, String>,

    /// Whether this provider is enabled (default: true).
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

const fn default_max_sessions() -> usize {
    4
}

const fn default_max_ops_per_session() -> usize {
    1
}

const fn default_launch_ms() -> u64 {
    15_000
}

const fn default_initialize_ms() -> u64 {
    15_000
}

const fn default_session_ms() -> u64 {
    30_000
}

const fn default_prompt_ms() -> u64 {
    180_000
}

const fn default_shutdown_ms() -> u64 {
    5_000
}

fn default_unknown_provider() -> String {
    "deny".to_string()
}

const fn default_allow_model_fallback() -> bool {
    true
}

const fn default_enabled() -> bool {
    true
}

impl Default for AgentHostConfig {
    fn default() -> Self {
        Self {
            max_sessions: default_max_sessions(),
            max_ops_per_session: default_max_ops_per_session(),
            timeouts: TimeoutConfig::default(),
            policy: PolicyConfig::default(),
            providers: Vec::new(),
        }
    }
}

impl Default for TimeoutConfig {
    fn default() -> Self {
        Self {
            launch_ms: default_launch_ms(),
            initialize_ms: default_initialize_ms(),
            session_ms: default_session_ms(),
            prompt_ms: default_prompt_ms(),
            shutdown_ms: default_shutdown_ms(),
        }
    }
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            unknown_provider: default_unknown_provider(),
            allow_model_fallback: default_allow_model_fallback(),
        }
    }
}

impl TimeoutConfig {
    /// Launch timeout as `std::time::Duration`.
    #[must_use]
    pub const fn launch_duration(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.launch_ms)
    }

    /// Initialize timeout as `std::time::Duration`.
    #[must_use]
    pub const fn initialize_duration(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.initialize_ms)
    }

    /// Session timeout as `std::time::Duration`.
    #[must_use]
    pub const fn session_duration(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.session_ms)
    }

    /// Prompt timeout as `std::time::Duration`.
    #[must_use]
    pub const fn prompt_duration(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.prompt_ms)
    }

    /// Shutdown timeout as `std::time::Duration`.
    #[must_use]
    pub const fn shutdown_duration(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.shutdown_ms)
    }
}

impl PolicyConfig {
    /// Whether unknown providers are denied.
    #[must_use]
    pub fn deny_unknown_providers(&self) -> bool {
        self.unknown_provider == "deny"
    }

    /// Whether model fallback is allowed.
    #[must_use]
    pub const fn allow_model_fallback(&self) -> bool {
        self.allow_model_fallback
    }
}

impl ProviderConfig {
    /// Get the provider ID as a typed `ProviderId`.
    #[must_use]
    pub fn provider_id(&self) -> ProviderId {
        ProviderId::new(&self.id)
    }

    /// Parse the protocol string into a `ProtocolKind`.
    ///
    /// # Errors
    ///
    /// Returns `HostError` if the protocol string is not recognized.
    pub fn protocol_kind(&self) -> HostResult<ProtocolKind> {
        match self.protocol.as_str() {
            "acp" => Ok(ProtocolKind::Acp),
            "native_cli" => Ok(ProtocolKind::NativeCli),
            other => Err(HostError::internal(format!(
                "unknown protocol '{other}' for provider '{}'",
                self.id
            ))),
        }
    }
}

/// Protocol kind for a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolKind {
    /// ACP protocol provider.
    Acp,
    /// Native CLI provider (subprocess, limited capabilities).
    NativeCli,
}

/// A single entry in the provider catalog.
#[derive(Debug, Clone)]
pub struct ProviderCatalogEntry {
    /// Provider ID.
    pub provider_id: ProviderId,
    /// Human-readable display name.
    pub display_name: String,
    /// Protocol kind.
    pub protocol_kind: ProtocolKind,
    /// Launch strategy for this provider.
    pub launch: LaunchStrategy,
    /// How this provider was discovered.
    pub source: DiscoverySource,
    /// Trust level of this provider.
    pub trust: TrustLevel,
    /// Static capabilities.
    pub capabilities: CapabilityDescriptor,
    /// Health status (initially probed or unknown).
    pub health: ProviderHealth,
}

/// How a provider was discovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoverySource {
    /// Explicitly configured in `config.toml`.
    Config,
    /// Found via PATH scan.
    PathScan,
    /// Found via ACP registry catalog.
    AcpRegistry,
}

/// Trust level for a discovered provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustLevel {
    /// Explicitly configured by user.
    Explicit,
    /// From ACP registry (curated).
    Registry,
    /// Found on local PATH (lowest trust).
    LocalPath,
}

/// Launch strategy for a provider.
#[derive(Debug, Clone)]
pub enum LaunchStrategy {
    /// ACP provider: spawn + protocol connection.
    Acp {
        /// Command to execute.
        command: String,
        /// Command arguments.
        args: Vec<String>,
        /// Environment variables.
        env: std::collections::HashMap<String, String>,
    },
    /// Native CLI provider: managed subprocess.
    NativeCli {
        /// Command to execute.
        command: String,
        /// Command arguments.
        args: Vec<String>,
        /// Environment variables.
        env: std::collections::HashMap<String, String>,
    },
}

/// Verified owner metadata bound to a Host session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOwner {
    /// The verified Creator ID that owns this session.
    pub creator_id: String,
    /// Canonical workspace root of the Creator (absolute path).
    pub workspace_root: PathBuf,
    /// Optional orchestration run ID.
    pub orchestration_run_id: Option<String>,
}

/// Request to create a new managed session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    /// Provider to use for this session.
    pub provider_id: ProviderId,
    /// Working directory for the session.
    pub cwd: PathBuf,
    /// Optional model override.
    pub model: Option<String>,
    /// Optional mode override.
    pub mode: Option<String>,
    /// MCP server configurations for the session.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Additional metadata (opaque to host).
    pub metadata: serde_json::Value,
    /// Verified owner metadata (Creator + canonical workspace).
    pub owner: SessionOwner,
}

/// MCP server configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum McpServerConfig {
    /// HTTP-based MCP server.
    Http {
        /// Server name.
        name: String,
        /// Server URL.
        url: String,
    },
    /// SSE-based MCP server.
    Sse {
        /// Server name.
        name: String,
        /// Server URL.
        url: String,
    },
    /// Stdio-based MCP server.
    Stdio {
        /// Server name.
        name: String,
        /// Command to execute.
        command: PathBuf,
        /// Command arguments.
        args: Vec<String>,
        /// Environment variables.
        env: std::collections::HashMap<String, String>,
    },
}

/// Descriptor for a provider's static capabilities.
///
/// Uses individual bool fields to match the retained capability negotiation
/// protocol and serde compatibility. Each field maps to a named capability.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityDescriptor {
    /// Supports text prompt input.
    pub text_prompt: bool,
    /// Supports streaming events.
    pub streaming: bool,
    /// Supports operation cancellation.
    pub cancellation: bool,
    /// Supports session restore (load).
    pub session_restore: bool,
    /// Supports structured tool call events.
    pub structured_tool_calls: bool,
    /// Supports HTTP MCP transport.
    pub mcp_http: bool,
    /// Supports SSE MCP transport.
    pub mcp_sse: bool,
    /// Supports stdio MCP transport.
    pub mcp_stdio: bool,
    /// Supports image input.
    pub images: bool,
    /// Supports audio input.
    pub audio: bool,
    /// Supports embedded context injection.
    pub embedded_context: bool,
    /// Supports model switching.
    pub set_model: bool,
    /// Supports mode switching.
    pub set_mode: bool,
    /// Supports diagnostic/reporting events.
    pub diagnostics: bool,
}

impl CapabilityDescriptor {
    /// Conservative ACP capability descriptor.
    ///
    /// Mirrors the retained projection of the `agents-hub` ACP driver's
    /// declared capabilities: only text/streaming/cancellation/resume/stdio
    /// MCP are advertised; fields without a proven driver surface stay false.
    #[must_use]
    pub const fn acp_full() -> Self {
        Self {
            text_prompt: true,
            streaming: true,
            cancellation: true,
            session_restore: true,
            structured_tool_calls: false,
            mcp_http: false,
            mcp_sse: false,
            mcp_stdio: true,
            images: false,
            audio: false,
            embedded_context: false,
            set_model: false,
            set_mode: false,
            diagnostics: false,
        }
    }

    /// Native CLI capability descriptor with multi-turn session restore.
    #[must_use]
    pub const fn native_cli_limited() -> Self {
        Self {
            text_prompt: true,
            streaming: true,
            cancellation: true,
            session_restore: true,
            structured_tool_calls: false,
            mcp_http: false,
            mcp_sse: false,
            mcp_stdio: false,
            images: false,
            audio: false,
            embedded_context: false,
            set_model: false,
            set_mode: false,
            diagnostics: false,
        }
    }

    /// Narrower descriptor for the DSH native driver.
    #[must_use]
    pub const fn dsh_limited() -> Self {
        Self {
            text_prompt: true,
            streaming: true,
            cancellation: false,
            session_restore: true,
            structured_tool_calls: false,
            mcp_http: false,
            mcp_sse: false,
            mcp_stdio: false,
            images: false,
            audio: false,
            embedded_context: false,
            set_model: false,
            set_mode: false,
            diagnostics: false,
        }
    }

    /// Disabled descriptor — all capabilities off.
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            text_prompt: false,
            streaming: false,
            cancellation: false,
            session_restore: false,
            structured_tool_calls: false,
            mcp_http: false,
            mcp_sse: false,
            mcp_stdio: false,
            images: false,
            audio: false,
            embedded_context: false,
            set_model: false,
            set_mode: false,
            diagnostics: false,
        }
    }

    /// Projects conservative agents-hub capabilities onto the retained
    /// descriptor: only proven capabilities become `true`.
    ///
    /// `agents-hub` reports five capabilities; the retained descriptor fields
    /// with no agents-hub equivalent stay `false` so the descriptor never
    /// claims an unproven feature.
    #[must_use]
    pub const fn from_capabilities(capabilities: &agents_hub::Capabilities) -> Self {
        Self {
            text_prompt: capabilities.streaming,
            streaming: capabilities.streaming,
            cancellation: capabilities.cancel,
            session_restore: capabilities.resume,
            structured_tool_calls: false,
            mcp_http: false,
            mcp_sse: false,
            mcp_stdio: capabilities.mcp_injection,
            images: false,
            audio: false,
            embedded_context: false,
            set_model: false,
            set_mode: false,
            diagnostics: false,
        }
    }

    /// Projects honest `agents-hub` support levels onto the retained
    /// descriptor. Only `CapabilitySupport::Supported` becomes `true`.
    #[must_use]
    pub const fn from_support_set(support: &agents_hub::CapabilitySupportSet) -> Self {
        Self::from_capabilities(&support.to_capabilities())
    }

    /// Projects `agents-hub` capabilities together with a binding adaptation
    /// row so `set_model` reflects driver capability honestly.
    #[must_use]
    pub const fn from_capabilities_and_adaptation(
        capabilities: &agents_hub::Capabilities,
        adaptation: &agents_hub::ProfileBindingAdaptation,
    ) -> Self {
        let mut descriptor = Self::from_capabilities(capabilities);
        descriptor.set_model = adaptation.supports_set_model;
        descriptor
    }

    /// Projects an `agents-hub` [`agents_hub::ProfileBindingAdaptation`] onto
    /// the retained descriptor, keeping `set_model` aligned with
    /// `adaptation.supports_set_model`.
    #[must_use]
    pub const fn from_profile_binding_adaptation(
        adaptation: &agents_hub::ProfileBindingAdaptation,
    ) -> Self {
        let mut descriptor = Self::from_support_set(&adaptation.support);
        descriptor.set_model = adaptation.supports_set_model;
        descriptor
    }
}

/// Static descriptor for a discovered provider.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDescriptor {
    /// Provider ID.
    pub provider_id: ProviderId,
    /// Human-readable display name.
    pub display_name: String,
    /// Protocol kind.
    pub protocol_kind: ProtocolKind,
    /// Static capabilities.
    pub capabilities: CapabilityDescriptor,
}

/// Provider health status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderHealth {
    /// Provider ID.
    pub provider_id: ProviderId,
    /// Whether the provider is available.
    pub available: bool,
    /// Optional latency hint (milliseconds).
    pub latency_ms: Option<u64>,
    /// Optional status message.
    pub message: Option<String>,
}

/// Probe request for checking provider availability.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRequest {
    /// Timeout in milliseconds.
    pub timeout_ms: u64,
    /// Canonical cwd for the bounded handshake probe.
    pub cwd: PathBuf,
    /// Verified session owner (Creator + workspace) for the probe child.
    pub owner: SessionOwner,
}

/// Launch specification for starting a provider session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchSpec {
    /// Working directory for the session.
    pub cwd: PathBuf,
    /// Optional model override.
    pub model: Option<String>,
    /// Optional mode override.
    pub mode: Option<String>,
    /// MCP server configurations.
    pub mcp_servers: Vec<McpServerConfig>,
    /// Verified owner metadata (Creator + canonical workspace).
    pub owner: SessionOwner,
}

/// Configuration for starting the host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostStartConfig {
    /// Path to the config file.
    pub config_path: PathBuf,
    /// Workspace root for the host.
    pub workspace_root: PathBuf,
    /// Maximum concurrent sessions.
    pub max_sessions: usize,
    /// Maximum concurrent operations per session.
    pub max_ops_per_session: usize,
    /// Timeout configuration.
    pub timeouts: TimeoutConfig,
    /// Pre-validated config retained from boot (avoids a second disk read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_config: Option<AgentHostConfig>,
    /// Pre-admitted provider catalog from open-time PATH/recipe discovery.
    #[serde(skip)]
    pub admitted_catalog: Option<Vec<ProviderCatalogEntry>>,
    /// Verified owner for bounded readiness probes at start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_owner: Option<SessionOwner>,
}

/// Retained wire host event re-exported for the host runtime boundary.
pub use nexus_contracts::generated::core::provider_host_event::{
    ProviderHostEventFinishReason as FinishReason,
    ProviderHostEventOpFailed as OperationFailedEvent,
    ProviderHostEventOpFinished as OperationFinishedEvent,
    ProviderHostEventOpStarted as OperationStartedEvent,
    ProviderHostEventPlanUpdate as PlanUpdateEvent,
    ProviderHostEventSessionCreated as SessionCreatedEvent,
    ProviderHostEventSessionStopReason as SessionStopReason,
    ProviderHostEventSessionStopped as SessionStoppedEvent, ProviderHostEventStatus as StatusEvent,
    ProviderHostEventStatusLevel as StatusLevel, ProviderHostEventTextDelta as TextDeltaEvent,
    ProviderHostEventToolCall as ToolCallEvent,
    ProviderHostEventToolCallUpdate as ToolCallUpdateEvent,
};
/// Retained host event sum type (the wire `ProviderHostEvent` contract).
pub use nexus_contracts::ProviderHostEvent as HostEvent;

/// Stream of retained wire host events produced by a host operation.
pub type HostEventStream =
    std::pin::Pin<Box<dyn futures_util::Stream<Item = HostResult<HostEvent>> + Send + 'static>>;

/// Narrowing permission scope for a Host prompt operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptPermissionScope {
    /// Read-only tools allowed.
    pub allow_read: bool,
    /// Write tools allowed.
    pub allow_write: bool,
    /// Destructive tools allowed.
    pub allow_destructive: bool,
}

/// Content block for host prompts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HostContentBlock {
    /// Plain text content.
    Text {
        /// The text content.
        text: String,
    },
    /// Resource link content.
    ResourceLink {
        /// Resource name.
        name: Option<String>,
        /// Resource URI.
        uri: String,
    },
}

/// Host operation — execution-scoped variants.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum HostOperation {
    /// Send a prompt with content blocks.
    Prompt {
        /// Unique operation ID for tracking.
        op_id: HostOperationId,
        /// Content blocks comprising the prompt.
        content: Vec<HostContentBlock>,
        /// Narrowing permission scope.
        permission_scope: Option<PromptPermissionScope>,
    },
    /// Switch the model for the current session.
    SetModel {
        /// Unique operation ID for tracking.
        op_id: HostOperationId,
        /// Model identifier.
        model: String,
    },
    /// Switch the mode for the current session.
    SetMode {
        /// Mode identifier.
        mode: String,
    },
}

/// Opaque owned-process identity (PID plus process-birth and group).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedProcessIdentity {
    /// Process id.
    pub pid: u32,
    /// Platform process-birth identity for reuse detection.
    pub process_birth: Option<String>,
    /// Owned process-group identity for tree cleanup.
    pub group_id: Option<String>,
}

/// Host-level health report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostHealth {
    /// Whether the host is running.
    pub running: bool,
    /// Number of active sessions.
    pub active_sessions: usize,
    /// Number of active operations.
    pub active_operations: usize,
}

/// Host session state machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Session created, not yet started.
    Created,
    /// Session starting.
    Starting,
    /// Session ready for operations.
    Ready,
    /// Session busy with an operation.
    Busy(HostOperationId),
    /// Session cancelling an operation.
    Cancelling(HostOperationId),
    /// Session stopping.
    Stopping,
    /// Session stopped (terminal).
    Stopped,
    /// Recoverable error state.
    ErrorRecoverable,
    /// Terminal error state.
    ErrorTerminal,
}

impl SessionState {
    /// Whether the session is in a terminal state.
    #[must_use]
    pub const fn is_terminal(&self) -> bool {
        matches!(self, Self::Stopped)
    }

    /// Whether the session can accept a new operation.
    #[must_use]
    pub const fn can_exec(&self) -> bool {
        matches!(self, Self::Ready)
    }

    /// Whether the session has an active operation.
    #[must_use]
    pub const fn is_busy(&self) -> bool {
        matches!(self, Self::Busy(_) | Self::Cancelling(_))
    }

    /// Get the active operation ID, if any.
    #[must_use]
    pub const fn active_op_id(&self) -> Option<&HostOperationId> {
        match self {
            Self::Busy(op_id) | Self::Cancelling(op_id) => Some(op_id),
            _ => None,
        }
    }
}

/// A host-managed session row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostSession {
    /// Session ID.
    pub id: HostSessionId,
    /// Provider ID for this session.
    pub provider_id: ProviderId,
    /// Current session state.
    pub state: SessionState,
    /// When the session was created.
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// Active operation ID (if in Busy/Cancelling state).
    pub active_op_id: Option<HostOperationId>,
    /// Every live operation ID on this session. With
    /// `max_ops_per_session > 1` a session can carry more than the single
    /// `active_op_id`; consumers that authorize or report per-operation
    /// state must match this set.
    #[serde(default)]
    pub active_op_ids: Vec<HostOperationId>,
    /// Negotiated capabilities for this session.
    pub negotiated_capabilities: CapabilityDescriptor,
    /// Verified owner metadata.
    pub owner: SessionOwner,
    /// Opaque owned-process identity captured at launch.
    pub process_identity: Option<OwnedProcessIdentity>,
}

impl HostSession {
    /// Whether `op_id` is one of this session's live operations.
    #[must_use]
    pub fn has_active_op(&self, op_id: &HostOperationId) -> bool {
        self.active_op_ids.contains(op_id) || self.active_op_id.as_ref() == Some(op_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agents_hub::{Capabilities, CapabilitySupport, CapabilitySupportSet};

    #[test]
    fn default_config_values() {
        let config = AgentHostConfig::default();
        assert_eq!(config.max_sessions, 4);
        assert_eq!(config.max_ops_per_session, 1);
        assert_eq!(config.timeouts.launch_ms, 15_000);
        assert_eq!(config.timeouts.initialize_ms, 15_000);
        assert_eq!(config.timeouts.session_ms, 30_000);
        assert_eq!(config.timeouts.prompt_ms, 180_000);
        assert_eq!(config.timeouts.shutdown_ms, 5_000);
        assert_eq!(config.policy.unknown_provider, "deny");
        assert!(config.policy.allow_model_fallback);
        assert!(config.providers.is_empty());
    }

    #[test]
    fn default_timeouts_as_durations() {
        let timeouts = TimeoutConfig::default();
        assert_eq!(
            timeouts.launch_duration(),
            std::time::Duration::from_secs(15)
        );
        assert_eq!(
            timeouts.initialize_duration(),
            std::time::Duration::from_secs(15)
        );
        assert_eq!(
            timeouts.session_duration(),
            std::time::Duration::from_secs(30)
        );
        assert_eq!(
            timeouts.prompt_duration(),
            std::time::Duration::from_mins(3)
        );
        assert_eq!(
            timeouts.shutdown_duration(),
            std::time::Duration::from_secs(5)
        );
    }

    #[test]
    fn policy_config_helpers() {
        let policy = PolicyConfig::default();
        assert!(policy.deny_unknown_providers());
        assert!(policy.allow_model_fallback());
    }

    #[test]
    fn provider_config_protocol_kind() {
        let acp_config = ProviderConfig {
            id: "test-acp".to_string(),
            protocol: "acp".to_string(),
            command: None,
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
        };
        assert_eq!(acp_config.protocol_kind().unwrap(), ProtocolKind::Acp);

        let native_config = ProviderConfig {
            id: "test-native".to_string(),
            protocol: "native_cli".to_string(),
            command: Some("claude".to_string()),
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
        };
        assert_eq!(
            native_config.protocol_kind().unwrap(),
            ProtocolKind::NativeCli
        );
    }

    #[test]
    fn provider_config_unknown_protocol() {
        let config = ProviderConfig {
            id: "test-bad".to_string(),
            protocol: "unknown_proto".to_string(),
            command: None,
            args: vec![],
            env: std::collections::HashMap::new(),
            enabled: true,
        };
        assert!(config.protocol_kind().is_err());
    }

    #[test]
    fn acp_full_set_model_is_false_dynamic_discovery() {
        assert!(!CapabilityDescriptor::acp_full().set_model);
    }

    #[test]
    fn acp_full_never_claims_unproven_capabilities() {
        let desc = CapabilityDescriptor::acp_full();
        assert!(!desc.structured_tool_calls);
        assert!(!desc.mcp_http);
        assert!(!desc.set_mode);
    }

    #[test]
    fn native_cli_limited_no_model_or_mode() {
        let desc = CapabilityDescriptor::native_cli_limited();
        assert!(!desc.set_model);
        assert!(!desc.set_mode);
    }

    #[test]
    fn native_cli_limited_no_structured_tool_calls() {
        assert!(!CapabilityDescriptor::native_cli_limited().structured_tool_calls);
    }

    #[test]
    fn dsh_limited_is_narrower_descriptor() {
        let desc = CapabilityDescriptor::dsh_limited();
        assert!(desc.text_prompt);
        assert!(desc.streaming);
        assert!(!desc.cancellation);
        assert!(desc.session_restore);
        let native = CapabilityDescriptor::native_cli_limited();
        assert_eq!(desc.structured_tool_calls, native.structured_tool_calls);
        assert_eq!(desc.mcp_http, native.mcp_http);
        assert_eq!(desc.mcp_sse, native.mcp_sse);
        assert_eq!(desc.mcp_stdio, native.mcp_stdio);
        assert_eq!(desc.images, native.images);
        assert_eq!(desc.audio, native.audio);
        assert_eq!(desc.embedded_context, native.embedded_context);
        assert_eq!(desc.set_model, native.set_model);
        assert_eq!(desc.set_mode, native.set_mode);
        assert_eq!(desc.diagnostics, native.diagnostics);
    }

    #[test]
    fn disabled_all_off() {
        let desc = CapabilityDescriptor::disabled();
        assert!(!desc.text_prompt);
        assert!(!desc.streaming);
        assert!(!desc.cancellation);
        assert!(!desc.session_restore);
        assert!(!desc.structured_tool_calls);
        assert!(!desc.mcp_http);
        assert!(!desc.mcp_sse);
        assert!(!desc.mcp_stdio);
        assert!(!desc.images);
        assert!(!desc.audio);
        assert!(!desc.embedded_context);
        assert!(!desc.set_model);
        assert!(!desc.set_mode);
        assert!(!desc.diagnostics);
    }

    #[test]
    fn acp_full_core_capabilities_present() {
        let desc = CapabilityDescriptor::acp_full();
        assert!(desc.text_prompt);
        assert!(desc.streaming);
        assert!(desc.cancellation);
        assert!(desc.session_restore);
        assert!(!desc.structured_tool_calls);
    }

    #[test]
    fn translated_capabilities_never_claim_unproven_fields() {
        let capabilities = Capabilities {
            streaming: true,
            cancel: true,
            permission_policy: false,
            mcp_injection: false,
            resume: true,
        };
        let desc = CapabilityDescriptor::from_capabilities(&capabilities);
        assert!(desc.text_prompt);
        assert!(desc.streaming);
        assert!(desc.cancellation);
        assert!(desc.session_restore);
        assert!(!desc.mcp_stdio);
        assert!(!desc.structured_tool_calls);
        assert!(!desc.set_model);
        assert!(!desc.set_mode);
        assert!(!desc.images);

        let support = CapabilitySupportSet {
            streaming: CapabilitySupport::Supported,
            cancel: CapabilitySupport::Unobserved,
            permission_policy: CapabilitySupport::NotImplemented,
            mcp_injection: CapabilitySupport::ProtocolUnsupported,
            resume: CapabilitySupport::Unobserved,
        };
        let from_support = CapabilityDescriptor::from_support_set(&support);
        assert!(from_support.streaming);
        assert!(!from_support.cancellation);
        assert!(!from_support.session_restore);
        assert!(!from_support.mcp_stdio);
    }

    #[test]
    fn host_error_failure_stage_and_diagnostic_source_helpers() {
        let timeout = HostError::timeout("initialize", "operation timed out");
        assert_eq!(timeout.failure_stage(), Some("initialize"));
        assert_eq!(timeout.diagnostic_source(), None);

        let launch = HostError::launch_failed(
            "agents-hub",
            "launch failed",
            Some("code=SPAWN_FAILED, recovery=retry, stage=spawn, exit_code=127".to_string()),
        );
        assert_eq!(launch.failure_stage(), Some("spawn"));
        assert_eq!(
            launch.diagnostic_source(),
            Some("code=SPAWN_FAILED, recovery=retry, stage=spawn, exit_code=127")
        );

        let protocol = HostError::protocol_error(
            "provider unavailable",
            Some(
                "code=PROTOCOL_ERROR, recovery=retry, stage=stream, protocol_code=-32602"
                    .to_string(),
            ),
        );
        assert_eq!(protocol.failure_stage(), Some("stream"));
        assert!(protocol
            .diagnostic_source()
            .is_some_and(|src| src.contains("protocol_code=-32602")));

        let unavailable = HostError::provider_unavailable(
            "agents-hub",
            "not installed (code=NOT_INSTALLED, recovery=external_action, stage=discovery)",
        );
        assert_eq!(unavailable.failure_stage(), Some("discovery"));
        assert_eq!(unavailable.diagnostic_source(), None);

        let plain = HostError::policy_denied("session limit reached (stage=fake)");
        assert_eq!(plain.failure_stage(), None);
        assert_eq!(plain.diagnostic_source(), None);
    }

    #[test]
    fn capability_descriptor_from_adaptation_projects_set_model() {
        let support = CapabilitySupportSet {
            streaming: CapabilitySupport::Supported,
            cancel: CapabilitySupport::Supported,
            permission_policy: CapabilitySupport::NotImplemented,
            mcp_injection: CapabilitySupport::ProtocolUnsupported,
            resume: CapabilitySupport::Supported,
        };
        let adaptation = agents_hub::ProfileBindingAdaptation::new(
            "agentic".to_string(),
            agents_hub::SessionProfile::Agentic,
            agents_hub::AdaptationStatus::Ready,
            agents_hub::AdaptationReason::None,
            Some(agents_hub::DriverId::PiRpc),
            support,
            true,
            false,
            false,
            false,
            false,
            false,
            agents_hub::PureReasoningSupport::all(CapabilitySupport::ProtocolUnsupported),
            agents_hub::StructuredShotSupport::all(CapabilitySupport::ProtocolUnsupported),
            agents_hub::HostAuthStatus::Unobserved,
        )
        .with_supports_set_model(true);

        let from_adaptation = CapabilityDescriptor::from_profile_binding_adaptation(&adaptation);
        assert!(from_adaptation.set_model);
        assert!(from_adaptation.streaming);
        assert!(from_adaptation.cancellation);
        assert!(from_adaptation.session_restore);
        assert!(!from_adaptation.mcp_stdio);

        let capabilities = Capabilities {
            streaming: true,
            cancel: false,
            permission_policy: false,
            mcp_injection: true,
            resume: false,
        };
        let combined = CapabilityDescriptor::from_capabilities_and_adaptation(
            &capabilities,
            &adaptation.clone().with_supports_set_model(false),
        );
        assert!(!combined.set_model);
        assert!(combined.streaming);
        assert!(!combined.cancellation);
        assert!(combined.mcp_stdio);
        assert!(!combined.session_restore);
    }
}
