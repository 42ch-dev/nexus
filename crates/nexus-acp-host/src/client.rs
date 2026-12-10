//! ACP Client adapter trait and SDK wrapper.
//!
//! This module defines [`NexusAcpClient`] — the abstraction layer through which
//! all nexus42 CLI code interacts with ACP agents. The concrete implementation
//! ([`AcpSdkAdapter`]) wraps the `agent-client-protocol` SDK's
//! `ConnectionTo<Agent>`, isolating the internal connection model behind
//! the trait boundary.
//!
//! # Design Rationale
//!
//! The adapter pattern (spec §2.2) ensures that:
//! - All SDK usage is encapsulated in one place, making a future migration to
//!   `sacp` (or a hand-rolled JSON-RPC client) straightforward.
//! - The SDK's internal connection model does not leak into the rest of
//!   the nexus42 codebase.
//! - Unit testing can swap the adapter with a mock implementation.
//!
//! # DTO Boundary
//!
//! The `NexusAcpClient` trait uses Nexus-owned DTO types from
//! `nexus_contracts::local::acp` (e.g. `NexusInitializeRequest`,
//! `NexusInitializeResponse`). SDK types (`agent_client_protocol::v1::schema::`) are
//! confined to `AcpSdkAdapter` implementation blocks and `FromSdk` conversion
//! methods. This decoupling allows future SDK migration without changing
//! consumers.
//!
//! # `subscribe()` Design Decision
//!
//! `subscribe()` returned `async_broadcast::StreamReceiver` which was tightly
//! coupled to the old SDK's broadcast channel implementation. In SDK v0.11.0,
//! the streaming model changed to `ActiveSession::read_update()`. The subscribe
//! mechanism has been removed and will be replaced with a proper DTO-wrapped
//! streaming API in a future task.
//!
//! # SDK v2.1 stable-v1 Architecture
//!
//! The ACP SDK v2.1 stable-v1 API uses a component/channel-based architecture:
//! - `Client` is a zero-sized role struct (no longer a trait).
//! - Connections are created via `Client.v1().connect_with(transport, |cx| {...})`.
//! - The `ConnectionTo<Agent>` handle is Clone + Send, allowing it to be stored
//!   and used from outside the connection callback.
//! - The old `Client` trait (for handling agent requests) is replaced by
//!   `Builder::on_receive_request_from` handlers.
//!
//! # Threading Model
//!
//! All SDK operations run inside a [`LocalSetBridge`] — a dedicated OS thread
//! running a `tokio::task::LocalSet`. This is required because the SDK produces
//! `!Send` futures. The bridge serializes all operations through a single
//! `mpsc` channel, guaranteeing exclusive access to [`SdkConnection`] state
//! (including `ActiveSession` handles) without additional synchronization.
// see docs/specs/agents/acp-client-tech-spec.md.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol as acp;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::util::MatchDispatch;
use agent_client_protocol::v1::schema::AgentCapabilities;
use agent_client_protocol::v1::schema::AuthMethod;
use agent_client_protocol::v1::schema::CancelNotification;
use agent_client_protocol::v1::schema::InitializeResponse;
use agent_client_protocol::v1::schema::ListSessionsRequest;
use agent_client_protocol::v1::schema::ListSessionsResponse;
use agent_client_protocol::v1::schema::SessionInfo;
use agent_client_protocol::v1::schema::SessionModeState;
use agent_client_protocol::v1::schema::SetSessionConfigOptionRequest;
use agent_client_protocol::v1::schema::SetSessionConfigOptionResponse;
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, Implementation, InitializeRequest, McpServer, McpServerHttp,
    McpServerSse, McpServerStdio, NewSessionRequest, PermissionOption, PermissionOptionKind,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionId, SessionModeId, SessionNotification, SessionUpdate,
    SetSessionModeRequest, StopReason, ToolCallContent, ToolCallStatus,
};
use agent_client_protocol::v1::{ActiveSession, ConnectionTo, SessionMessage, SessionSetup};
use agent_client_protocol::{Agent, ByteStreams};
use tokio::sync::RwLock;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

use crate::error::{AcpError, AcpResult};

use tokio_util::sync::CancellationToken;

struct SdkSpawnCancel(CancellationToken);

impl Drop for SdkSpawnCancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

const fn sdk_op_charge(label: &str) -> usize {
    label.len()
}

use crate::localset_bridge::LocalSetBridge;
use nexus_contracts::local::acp::{
    NexusAgentCapabilities, NexusAgentInfo, NexusAuthMethod, NexusCancelResult, NexusConfigKind,
    NexusConfigOption, NexusConfigOptionCategory, NexusConfigSelect, NexusConfigSelectGroup,
    NexusConfigSelectOption, NexusConfigSelectOptions, NexusContentBlock, NexusInitializeRequest,
    NexusInitializeResponse, NexusListSessionsRequest, NexusListSessionsResponse, NexusMcpServer,
    NexusNewSessionRequest, NexusPromptCompleted, NexusPromptRequest, NexusProtocolVersion,
    NexusSessionCreated, NexusSessionId, NexusSessionInfo, NexusSessionModeState,
    NexusSetConfigOptionRequest, NexusSetConfigOptionResponse, NexusStopReason,
};

//
// The LocalSetBridge pattern relies on v1::ConnectionTo<Agent> being Send
// so it can be extracted from the !Send LocalSet context and stored in
// Arc<RwLock<...>> accessible from the async tokio world. This const
// block fails to compile if the SDK ever changes that guarantee.
const _: fn() = || {
    const fn assert_send<T: Send>() {}
    assert_send::<agent_client_protocol::v1::ConnectionTo<agent_client_protocol::Agent>>();
};

//
// These are free functions (not trait impls) to avoid orphan rule violations
// since both the SDK types and Nexus DTOs are defined in external crates.

fn nexus_protocol_version_from_sdk(version: ProtocolVersion) -> NexusProtocolVersion {
    NexusProtocolVersion::new(version.to_string())
}

const fn nexus_stop_reason_from_sdk(reason: StopReason) -> NexusStopReason {
    match reason {
        StopReason::MaxTokens => NexusStopReason::MaxTokens,
        StopReason::MaxTurnRequests => NexusStopReason::MaxTurnRequests,
        StopReason::Refusal => NexusStopReason::Refusal,
        StopReason::Cancelled => NexusStopReason::Cancelled,
        _ => NexusStopReason::EndTurn, // fallback for future variants
    }
}

fn nexus_auth_method_from_sdk(method: &AuthMethod) -> NexusAuthMethod {
    match method {
        AuthMethod::Agent(agent) => NexusAuthMethod {
            id: agent.id.to_string(),
            name: agent.name.clone(),
            description: agent.description.clone(),
        },
        _ => NexusAuthMethod {
            id: "unknown".to_string(),
            name: "unknown".to_string(),
            description: None,
        },
    }
}

fn nexus_agent_info_from_sdk(impl_: &Implementation) -> NexusAgentInfo {
    NexusAgentInfo {
        name: impl_.name.clone(),
        title: impl_.title.clone(),
        version: impl_.version.clone(),
    }
}

const fn nexus_agent_capabilities_from_sdk(caps: &AgentCapabilities) -> NexusAgentCapabilities {
    NexusAgentCapabilities {
        load_session: caps.load_session,
    }
}

fn nexus_session_mode_state_from_sdk(state: &SessionModeState) -> NexusSessionModeState {
    NexusSessionModeState {
        current_mode_id: state.current_mode_id.to_string(),
        available_modes: state
            .available_modes
            .iter()
            .map(|m| nexus_contracts::local::acp::NexusSessionMode {
                id: m.id.to_string(),
                name: m.name.clone(),
                description: m.description.clone(),
            })
            .collect(),
    }
}

fn nexus_initialize_response_from_sdk(resp: &InitializeResponse) -> NexusInitializeResponse {
    NexusInitializeResponse {
        protocol_version: nexus_protocol_version_from_sdk(resp.protocol_version),
        agent_capabilities: nexus_agent_capabilities_from_sdk(&resp.agent_capabilities),
        agent_info: resp.agent_info.as_ref().map(nexus_agent_info_from_sdk),
        auth_methods: resp
            .auth_methods
            .iter()
            .map(nexus_auth_method_from_sdk)
            .collect(),
    }
}

fn sdk_initialize_request_from_nexus(req: NexusInitializeRequest) -> InitializeRequest {
    let protocol_version = sdk_protocol_version_from_nexus(&req.protocol_version);
    let mut builder = InitializeRequest::new(protocol_version);
    if let Some(info) = req.client_info {
        builder = builder.client_info(Implementation::new(info.name, info.version));
    }
    builder
}

fn sdk_protocol_version_from_nexus(version: &NexusProtocolVersion) -> ProtocolVersion {
    // Any other value — including a numeric string like "2" that ACP's numeric
    // `ProtocolVersion` newtype would silently accept — is rejected back to
    // the explicit stable `ProtocolVersion::V1` fallback (never `LATEST`), so
    // neither a crate bump nor a caller-supplied draft/unknown version can opt
    // the product into an unsupported protocol.
    if version.0.trim() != "1" {
        tracing::warn!(
            version = %version.0,
            "Unsupported ACP protocol version (stable v1 only); using stable V1"
        );
    }
    ProtocolVersion::V1
}

fn sdk_new_session_request_from_nexus(req: NexusNewSessionRequest) -> NewSessionRequest {
    let sdk_servers: Vec<McpServer> = req
        .mcp_servers
        .into_iter()
        .map(nexus_mcp_server_to_sdk)
        .collect();
    NewSessionRequest::new(req.cwd).mcp_servers(sdk_servers)
}

fn nexus_mcp_server_to_sdk(server: NexusMcpServer) -> McpServer {
    match server {
        NexusMcpServer::Http(h) => McpServer::Http(McpServerHttp::new(h.name, h.url)),
        NexusMcpServer::Sse(s) => McpServer::Sse(McpServerSse::new(s.name, s.url)),
        NexusMcpServer::Stdio(s) => {
            McpServer::Stdio(McpServerStdio::new(s.name, s.command).args(s.args))
        }
    }
}

fn prompt_text_from_nexus(blocks: &[NexusContentBlock]) -> String {
    blocks
        .iter()
        .map(|block| match block {
            NexusContentBlock::Text(t) => t.text.clone(),
            NexusContentBlock::ResourceLink(r) => format!("resource:{}", r.uri),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Max characters of a diff path rendered in a tool call update.
const TOOL_CALL_DIFF_PATH_CHARS: usize = 512;
/// Max characters of each diff side (old/new body) rendered.
const TOOL_CALL_DIFF_SIDE_CHARS: usize = 1024;
/// Marker appended when rendered diff text is cut.
const TRUNCATION_MARKER: &str = "… (truncated)";

/// Truncate `text` to `max_chars` characters, appending
/// [`TRUNCATION_MARKER`] when cut and returning it unchanged otherwise.
///
/// Character-based so multi-byte text is never split mid-character.
fn truncate_chars(text: &str, max_chars: usize) -> Cow<'_, str> {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => Cow::Owned(format!("{}{}", &text[..cut], TRUNCATION_MARKER)),
        None => Cow::Borrowed(text),
    }
}

/// Render the text carried by a tool call update's content items.
///
/// Text blocks are emitted as-is, file diffs as a bounded snippet of their
/// path, old, and new text, and terminals as their terminal reference. Item
/// kinds with no textual rendering (images, resources, session links) are
/// skipped.
fn tool_call_content_text(items: &[ToolCallContent]) -> String {
    items
        .iter()
        .filter_map(|item| match item {
            ToolCallContent::Content(content) => match &content.content {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            },
            ToolCallContent::Diff(diff) => Some(format!(
                "diff {}\n-{}\n+{}",
                truncate_chars(&diff.path.display().to_string(), TOOL_CALL_DIFF_PATH_CHARS),
                truncate_chars(
                    diff.old_text.as_deref().unwrap_or_default(),
                    TOOL_CALL_DIFF_SIDE_CHARS
                ),
                truncate_chars(&diff.new_text, TOOL_CALL_DIFF_SIDE_CHARS)
            )),
            ToolCallContent::Terminal(terminal) => {
                Some(format!("terminal:{}", terminal.terminal_id))
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Render an execution status as its protocol name.
fn tool_call_status_text(status: Option<ToolCallStatus>) -> String {
    match status {
        Some(ToolCallStatus::Pending) => "pending".to_string(),
        Some(ToolCallStatus::InProgress) => "in_progress".to_string(),
        Some(ToolCallStatus::Completed) => "completed".to_string(),
        Some(ToolCallStatus::Failed) => "failed".to_string(),
        _ => String::new(),
    }
}

fn sdk_list_sessions_request_from_nexus(req: NexusListSessionsRequest) -> ListSessionsRequest {
    let mut builder = ListSessionsRequest::new();
    if let Some(cwd) = req.cwd {
        builder = builder.cwd(cwd);
    }
    if let Some(cursor) = req.cursor {
        builder = builder.cursor(cursor);
    }
    builder
}

fn sdk_session_info_to_nexus(info: &SessionInfo) -> NexusSessionInfo {
    NexusSessionInfo::new(
        NexusSessionId::new(info.session_id.to_string()),
        info.cwd.clone(),
    )
    .title_opt(info.title.clone())
    .updated_at_opt(info.updated_at.clone())
}

fn sdk_list_sessions_response_to_nexus(resp: &ListSessionsResponse) -> NexusListSessionsResponse {
    let sessions = resp
        .sessions
        .iter()
        .map(sdk_session_info_to_nexus)
        .collect();
    NexusListSessionsResponse::new(sessions).next_cursor_opt(resp.next_cursor.clone())
}

fn sdk_set_config_option_request_from_nexus(
    req: NexusSetConfigOptionRequest,
) -> SetSessionConfigOptionRequest {
    SetSessionConfigOptionRequest::new(req.session_id.0, req.config_id, req.value.as_str())
}

fn sdk_config_option_category_to_nexus(
    cat: &agent_client_protocol::v1::schema::SessionConfigOptionCategory,
) -> NexusConfigOptionCategory {
    match cat {
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::Mode => {
            NexusConfigOptionCategory::Mode
        }
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::Model => {
            NexusConfigOptionCategory::Model
        }
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::ThoughtLevel => {
            NexusConfigOptionCategory::ThoughtLevel
        }
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::Other(s) => {
            NexusConfigOptionCategory::Other(s.clone())
        }
        _ => NexusConfigOptionCategory::Other("unknown".to_string()),
    }
}

fn sdk_config_select_option_to_nexus(
    opt: &agent_client_protocol::v1::schema::SessionConfigSelectOption,
) -> NexusConfigSelectOption {
    NexusConfigSelectOption {
        value: opt.value.to_string(),
        name: opt.name.clone(),
        description: opt.description.clone(),
    }
}

fn sdk_config_select_options_to_nexus(
    opts: &agent_client_protocol::v1::schema::SessionConfigSelectOptions,
) -> NexusConfigSelectOptions {
    match opts {
        agent_client_protocol::v1::schema::SessionConfigSelectOptions::Ungrouped(items) => {
            NexusConfigSelectOptions::Ungrouped(
                items
                    .iter()
                    .map(sdk_config_select_option_to_nexus)
                    .collect(),
            )
        }
        agent_client_protocol::v1::schema::SessionConfigSelectOptions::Grouped(groups) => {
            NexusConfigSelectOptions::Grouped(
                groups
                    .iter()
                    .map(|g| NexusConfigSelectGroup {
                        group: g.group.to_string(),
                        name: g.name.clone(),
                        options: g
                            .options
                            .iter()
                            .map(sdk_config_select_option_to_nexus)
                            .collect(),
                    })
                    .collect(),
            )
        }
        _ => NexusConfigSelectOptions::Ungrouped(vec![]),
    }
}

fn sdk_config_select_to_nexus(
    sel: &agent_client_protocol::v1::schema::SessionConfigSelect,
) -> NexusConfigSelect {
    NexusConfigSelect {
        current_value: sel.current_value.to_string(),
        options: sdk_config_select_options_to_nexus(&sel.options),
    }
}

fn sdk_config_option_to_nexus(
    opt: &agent_client_protocol::v1::schema::SessionConfigOption,
) -> NexusConfigOption {
    use agent_client_protocol::v1::schema::SessionConfigKind;
    let kind = match &opt.kind {
        SessionConfigKind::Select(sel) => NexusConfigKind::Select(sdk_config_select_to_nexus(sel)),
        other => {
            tracing::warn!(
                config_id = %opt.id,
                kind = ?other,
                "Unknown SessionConfigKind variant, falling back to empty Select"
            );
            NexusConfigKind::Select(NexusConfigSelect {
                current_value: String::new(),
                options: NexusConfigSelectOptions::Ungrouped(vec![]),
            })
        }
    };
    NexusConfigOption {
        id: opt.id.to_string(),
        name: opt.name.clone(),
        description: opt.description.clone(),
        category: opt
            .category
            .as_ref()
            .map(sdk_config_option_category_to_nexus),
        kind,
    }
}

fn sdk_set_config_option_response_to_nexus(
    resp: &SetSessionConfigOptionResponse,
) -> NexusSetConfigOptionResponse {
    let config_options = resp
        .config_options
        .iter()
        .map(sdk_config_option_to_nexus)
        .collect();
    NexusSetConfigOptionResponse::new(config_options)
}

/// Streaming update from an ACP prompt operation.
///
/// Emitted by [`NexusAcpClient::stream_prompt`] as the agent processes a prompt.
/// Each update carries the session ID for routing. A live receiver observes
/// exactly one terminal update: [`AcpStreamUpdate::Stopped`] on normal
/// completion or [`AcpStreamUpdate::Failed`] on failure — never both. If the
/// receiver is dropped, no terminal update is guaranteed.
#[derive(Debug, Clone)]
pub enum AcpStreamUpdate {
    /// Agent emitted a text delta (partial output).
    TextDelta {
        /// The session ID that produced this delta.
        session_id: String,
        /// Incremental text content.
        text: String,
    },
    /// Agent emitted a thinking/reasoning delta.
    ThoughtDelta {
        /// The session ID that produced this delta.
        session_id: String,
        /// Incremental thinking content.
        text: String,
    },
    /// Agent initiated a tool call.
    ToolCall {
        /// The session ID for the tool call.
        session_id: String,
        /// Tool call ID (provider-assigned).
        tool_call_id: String,
        /// Tool name.
        tool_name: String,
    },
    /// Agent updated a tool call (result or status).
    ToolCallUpdate {
        /// The session ID for the tool call update.
        session_id: String,
        /// Tool call ID.
        tool_call_id: String,
        /// Update content: tool text, a bounded diff snippet, or a terminal
        /// reference; otherwise the tool title; otherwise the status.
        content: String,
    },
    /// Agent emitted a plan update.
    PlanUpdate {
        /// The session ID for the plan update.
        session_id: String,
        /// Plan content (structured or free text).
        content: String,
    },
    /// Prompt processing completed with a stop reason.
    Stopped {
        /// The session ID that completed.
        session_id: String,
        /// Why the agent stopped generating.
        stop_reason: NexusStopReason,
    },
    /// Prompt streaming failed.
    ///
    /// Emitted only when no [`AcpStreamUpdate::Stopped`] was delivered; the
    /// two terminal updates are mutually exclusive.
    Failed {
        /// The session ID whose prompt failed.
        session_id: String,
        /// Stable failure category for host mapping.
        error_category: String,
        /// Human-readable protocol or transport failure.
        error_message: String,
    },
    /// Permission request was evaluated and responded to.
    ///
    /// Emitted for observability: the permission was already handled by the
    /// SDK adapter's `on_receive_request` handler. This event lets the host
    /// layer know a permission decision was made.
    PermissionResult {
        /// The session ID for the permission request.
        session_id: String,
        /// Tool name from the permission request.
        tool_name: String,
        /// Whether the permission was approved.
        approved: bool,
    },
}

/// Permission evaluation outcome for ACP permission requests.
///
/// Returned by the host-level permission callback to indicate whether
/// the tool operation should be approved or denied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpPermissionOutcome {
    /// Approve the permission request.
    Approve,
    /// Deny the permission request.
    Deny,
}

/// Type alias for the boxed permission evaluation callback.
type PermissionHandlerFn = Arc<dyn Fn(&str, &str) -> AcpPermissionOutcome + Send + Sync>;

/// How a streaming prompt turn ended, as observed by the SDK producer.
///
/// Delivered independently of whether the consumer polls the stream: the
/// producer sees completion, failure, or a dropped receiver on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptTermination {
    /// The agent returned a terminal stop reason.
    Completed,
    /// The prompt source failed, including transport errors.
    Failed,
    /// The consumer dropped its receiver before the turn was drained.
    ReceiverDropped,
}

/// Exactly-once lifecycle callback for a streaming prompt turn.
pub type PromptTerminationHook = Arc<dyn Fn(PromptTermination) + Send + Sync>;

/// Producer-observed turn lifecycle; the first observation wins.
struct TerminationSignal {
    hook: Option<PromptTerminationHook>,
    fired: AtomicBool,
}

impl TerminationSignal {
    fn new(hook: Option<PromptTerminationHook>) -> Self {
        Self {
            hook,
            fired: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    fn none() -> Self {
        Self::new(None)
    }

    fn fire(&self, reason: PromptTermination) {
        if self.fired.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(hook) = &self.hook {
            hook(reason);
        }
    }
}

/// The nexus42 ACP client abstraction.
///
/// All ACP communication from the CLI goes through this trait. The methods
/// mirror the ACP protocol lifecycle: initialize → session → prompt → cancel.
///
/// **DTO boundary**: All types in trait signatures are Nexus-owned DTOs from
/// `nexus_contracts::local::acp`. SDK types are confined to `AcpSdkAdapter`.
#[allow(async_fn_in_trait)]
pub trait NexusAcpClient: Send + Sync {
    /// Perform the ACP `initialize` handshake with the agent.
    fn initialize(
        &self,
        request: NexusInitializeRequest,
    ) -> impl Future<Output = AcpResult<NexusInitializeResponse>> + Send;

    /// Create a new ACP session on the agent.
    fn create_session(
        &self,
        request: NexusNewSessionRequest,
    ) -> impl Future<Output = AcpResult<NexusSessionCreated>> + Send;

    /// Send a prompt to the agent within an existing session (one-shot).
    ///
    /// Blocks until the prompt completes and returns the final result.
    /// For streaming results, use [`stream_prompt`](Self::stream_prompt).
    fn prompt(
        &self,
        request: NexusPromptRequest,
    ) -> impl Future<Output = AcpResult<NexusPromptCompleted>> + Send;

    /// Send a prompt and stream updates as they arrive.
    ///
    /// Returns a channel receiver that emits [`AcpStreamUpdate`] items.
    /// A live receiver is guaranteed exactly one terminal update before the
    /// channel closes: `Stopped` on normal completion or `Failed` on failure,
    /// never both. A dropped receiver has no terminal-update guarantee.
    fn stream_prompt(
        &self,
        request: NexusPromptRequest,
        on_termination: Option<PromptTerminationHook>,
    ) -> impl Future<Output = AcpResult<tokio::sync::mpsc::Receiver<AcpStreamUpdate>>> + Send;

    /// Cancel an in-progress prompt operation.
    fn cancel(
        &self,
        session_id: NexusSessionId,
    ) -> impl Future<Output = AcpResult<NexusCancelResult>> + Send;

    /// List sessions on the agent.
    ///
    /// Supports filtering by working directory and cursor-based pagination.
    fn list_sessions(
        &self,
        request: NexusListSessionsRequest,
    ) -> impl Future<Output = AcpResult<NexusListSessionsResponse>> + Send;

    /// Set a session configuration option.
    ///
    /// Sends a `session/set_config_option` request to the agent and returns
    /// the full set of configuration options with their updated values.
    fn set_config_option(
        &self,
        request: NexusSetConfigOptionRequest,
    ) -> impl Future<Output = AcpResult<NexusSetConfigOptionResponse>> + Send;

    /// Set the session mode via the stable `session/set_mode` RPC.
    ///
    /// Sends a `SetSessionModeRequest` with the given session and mode IDs.
    fn set_mode(
        &self,
        session_id: NexusSessionId,
        mode_id: String,
    ) -> impl Future<Output = AcpResult<()>> + Send;
}

/// Internal state for the SDK adapter.
///
/// All fields are accessed exclusively from the [`LocalSetBridge`] thread,
/// so no additional synchronization (Mutex, etc.) is needed for the session
/// map or init response.
struct SdkConnection {
    /// The ACP SDK connection handle to the agent.
    connection: ConnectionTo<Agent>,
    /// Cached initialize response (populated after first `initialize()` call).
    init_response: Option<InitializeResponse>,
    /// Active sessions keyed by session ID string.
    ///
    /// `v1::ActiveSession<'static, Agent>` is `'static` when obtained from
    /// `SessionBuilder::start_session()` (via `SessionSetup.session`), so it
    /// can be stored here. The bridge's single-threaded guarantee means
    /// exclusive `&mut` access.
    sessions: HashMap<String, ActiveSession<'static, Agent>>,
    /// Sessions whose previous turn was cancelled after its stream consumer
    /// disappeared but whose terminal response was not consumed yet, mapped to
    /// the deferred-drain attempts already spent on them.
    ///
    /// The next prompt drains this turn before sending; a failed drain keeps
    /// the mark (incrementing the count) so a later prompt retries. Once
    /// [`MAX_DEFERRED_DRAIN_ATTEMPTS`] is reached the session is discarded as
    /// unusable instead of retrying forever.
    needs_drain: HashMap<String, u8>,
    /// Sessions discarded after exhausting their deferred-drain attempts.
    ///
    /// A later prompt for one of these ids must fail with a distinct,
    /// actionable error instead of the generic missing-session message.
    /// Creating a new session with the same id clears the tombstone.
    unusable_sessions: HashSet<String>,
}

/// Concrete adapter wrapping the `agent-client-protocol` SDK.
///
/// This struct uses the SDK v5 `Client.v1().connect_with()` pattern
/// to establish a connection to the agent. The `v1::ConnectionTo<Agent>`
/// handle is stored and reused for all subsequent operations.
///
/// The adapter uses [`LocalSetBridge`] to execute operations that may require
/// !Send futures, bridging them to the async tokio world.
pub struct AcpSdkAdapter {
    /// The agent's resolved binary path or command string (for error messages).
    agent_path: PathBuf,
    /// Agent ID for logging context.
    agent_id: String,
    /// `LocalSet` bridge for executing !Send futures.
    bridge: LocalSetBridge,
    /// The ACP SDK connection (wrapped for thread-safe access).
    /// This is `Some` after `with_connection()` is called.
    connection: Arc<RwLock<Option<SdkConnection>>>,
    /// Connection handle used by control-plane notifications such as cancel.
    ///
    /// Kept outside `connection` so cancellation cannot deadlock behind a
    /// streaming prompt that mutably owns the active SDK session.
    control_connection: Arc<RwLock<Option<ConnectionTo<Agent>>>>,
    /// Handle to the tracked connection-loop task on the bridge's `LocalSet`
    /// thread (aborted on session cleanup).
    setup_owned: Option<crate::localset_bridge::OwnedTaskHandle>,
    /// Permission evaluation callback, set by the host layer.
    ///
    /// When an ACP agent sends a `session/request_permission` request, the
    /// SDK's `on_receive_request` handler calls this callback with the tool
    /// name. The callback returns `Approve` or `Deny`, and the handler
    /// selects the matching `PermissionOption` from the request.
    /// If `None`, all permission requests are cancelled (safe default).
    permission_handler: Arc<RwLock<Option<PermissionHandlerFn>>>,
    /// Broadcast of permission result events produced by the SDK's
    /// `on_receive_request` handler.
    ///
    /// Every `stream_prompt` operation subscribes at its start and forwards
    /// only the `PermissionResult` updates whose session matches its own into
    /// its output channel, so concurrent sessions never observe each other's
    /// permission decisions and results remain observable across serial
    /// prompts on the same session (never one-shot per adapter).
    permission_events_tx: Arc<tokio::sync::broadcast::Sender<AcpStreamUpdate>>,
}

/// One step of a streaming prompt, already extracted from the SDK message.
enum StreamEvent {
    /// Forwardable updates (possibly none for messages we ignore).
    Updates(Vec<AcpStreamUpdate>),
    /// The prompt response ended the turn.
    Terminal(NexusStopReason),
    /// The prompt response ended the turn with an agent-side error.
    ///
    /// Kept as an event, not an `Err`, so a drain can observe that the turn
    /// terminated and clear its mark even though no stop reason was produced.
    TerminalError(AcpError),
}

/// Source of [`StreamEvent`]s for [`AcpSdkAdapter::pump_stream`].
///
/// Production uses the SDK session; tests use a fake source so the producer's
/// stop-on-closed-receiver behavior is observable without an agent process.
// Justification: mirrors the existing `NexusAcpClient` async-trait pattern so
// the SDK session is consumed directly without boxing at every read.
#[allow(async_fn_in_trait)]
trait StreamEventSource {
    /// Read and extract the next event. Waits for the next agent message.
    async fn next_event(&mut self) -> AcpResult<StreamEvent>;
}

impl StreamEventSource for ActiveSession<'static, Agent> {
    async fn next_event(&mut self) -> AcpResult<StreamEvent> {
        let update = self
            .read_update()
            .await
            .map_err(|e| crate::AcpError::sdk(&e))?;
        match update {
            SessionMessage::Message(dispatch) => {
                let session_id = self.session_id().to_string();
                let updates =
                    AcpSdkAdapter::extract_updates_from_dispatch(dispatch, &session_id).await;
                Ok(StreamEvent::Updates(updates))
            }
            // ACP 5.0 (upstream #474): a `session/prompt` error arrives on the
            // session stream instead of closing the connection — surface it
            // as a terminal event so the consumer still observes `Failed`.
            SessionMessage::PromptResponse(result) => match result {
                Ok(response) => Ok(StreamEvent::Terminal(nexus_stop_reason_from_sdk(
                    response.stop_reason,
                ))),
                Err(error) => Ok(StreamEvent::TerminalError(AcpError::sdk(&error))),
            },
            _ => {
                tracing::trace!("Received unknown session message variant in streaming loop");
                Ok(StreamEvent::Updates(Vec::new()))
            }
        }
    }
}

/// Cancels the turn whose stream consumer went away.
///
/// Production sends ACP `session/cancel` through the adapter control
/// connection; tests record the request so the stop path is observable
/// without an agent process.
// Justification: same async-trait shape as `StreamEventSource`; implementations
// are used only through the generic pump and never need boxed futures.
#[allow(async_fn_in_trait)]
trait TurnCanceller {
    /// Ask the agent to cancel the in-progress turn for `session_id`.
    async fn cancel_turn(&mut self, session_id: &str) -> AcpResult<()>;
}

/// [`TurnCanceller`] backed by the SDK control connection.
///
/// Deliberately separate from [`SdkConnection`]: the streaming prompt holds
/// its write lock, so cancelling must not acquire it.
struct StreamTurnCanceller {
    control_connection: Arc<RwLock<Option<ConnectionTo<Agent>>>>,
}

impl TurnCanceller for StreamTurnCanceller {
    async fn cancel_turn(&mut self, session_id: &str) -> AcpResult<()> {
        let connection_handle = self
            .control_connection
            .read()
            .await
            .as_ref()
            .cloned()
            .ok_or_else(|| crate::AcpError::connection_failed("Connection not established"))?;
        let notification = CancelNotification::new(SessionId::new(session_id.to_string()));
        connection_handle
            .send_notification_to(Agent, notification)
            .map_err(|e| crate::AcpError::sdk(&e))?;
        tracing::info!(
            session_id = %session_id,
            "Cancel notification sent for ACP session"
        );
        Ok(())
    }
}

/// Upper bound on waiting for a cancelled turn's terminal response while
/// draining the session whose consumer disappeared.
const STREAM_CANCEL_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum deferred-drain attempts before a session is considered unusable.
const MAX_DEFERRED_DRAIN_ATTEMPTS: u8 = 3;

/// Why [`AcpSdkAdapter::pump_stream`] stopped.
#[derive(Debug)]
enum PumpError {
    /// Reading the agent's session stream failed.
    Source(AcpError),
    /// The consumer left and the turn could not be cancelled or drained.
    ClosedReceiver(AcpError),
}

impl AcpSdkAdapter {
    /// Get a clone of the inner `ConnectionTo<Agent>` handle, acquiring the read
    /// lock for the minimum time needed. Returns an error if not yet connected.
    #[allow(clippy::significant_drop_tightening)]
    async fn get_connection_handle(
        connection: &Arc<RwLock<Option<SdkConnection>>>,
    ) -> crate::AcpResult<ConnectionTo<Agent>> {
        let guard = connection.read().await;
        let Some(conn) = guard.as_ref() else {
            return Err(crate::AcpError::connection_failed(
                "Connection not established",
            ));
        };
        Ok(conn.connection.clone())
    }

    /// Check if an init response is cached, returning it if so.
    #[allow(clippy::significant_drop_tightening)]
    async fn get_cached_init(
        connection: &Arc<RwLock<Option<SdkConnection>>>,
    ) -> Option<InitializeResponse> {
        let guard = connection.read().await;
        guard.as_ref().and_then(|conn| conn.init_response.clone())
    }
    /// Create a new adapter without an established connection.
    ///
    /// Use [`with_connection()`] to establish the actual SDK connection.
    #[must_use]
    pub fn new(agent_id: &str, agent_path: PathBuf, bridge: LocalSetBridge) -> Self {
        let (permission_events_tx, _) = tokio::sync::broadcast::channel(64);
        Self {
            agent_path,
            agent_id: agent_id.to_string(),
            bridge,
            connection: Arc::new(RwLock::new(None)),
            control_connection: Arc::new(RwLock::new(None)),
            setup_owned: None,
            permission_handler: Arc::new(RwLock::new(None)),
            permission_events_tx: Arc::new(permission_events_tx),
        }
    }

    /// Create adapter with established connection.
    ///
    /// This method establishes the ACP SDK connection using the provided
    /// stdin/stdout pipes from the agent subprocess. The connection uses
    /// the SDK's `Client.v1().connect_with()` pattern.
    ///
    /// We store this handle for use by trait methods. The connection is kept
    /// alive by the callback returning a pending future.
    #[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
    pub fn with_connection(
        agent_id: String,
        agent_path: PathBuf,
        stdin: tokio::process::ChildStdin,
        stdout: tokio::process::ChildStdout,
        bridge: LocalSetBridge,
    ) -> Self {
        let connection = Arc::new(RwLock::new(None));
        let control_connection = Arc::new(RwLock::new(None));
        let permission_handler: Arc<RwLock<Option<PermissionHandlerFn>>> =
            Arc::new(RwLock::new(None));
        let (permission_events_tx, _) = tokio::sync::broadcast::channel(64);

        tracing::info!(
            agent_id = %agent_id,
            "Creating ACP SDK adapter with connection (v0.11.0)"
        );

        let connection_clone = connection.clone();
        let control_connection_clone = control_connection.clone();
        let agent_id_for_log = agent_id.clone();
        let permission_handler_clone = permission_handler.clone();
        let permission_events_for_handler = permission_events_tx.clone();

        let bridge_clone = bridge.clone();
        let owned = bridge_clone.spawn_owned(move || {
            let connection_clone = connection_clone.clone();
            let agent_id = agent_id_for_log;
            let perm_handler = permission_handler_clone;
            let perm_events = permission_events_for_handler;

            let stdin_compat = stdin.compat_write(); // ChildStdin → AsyncWrite (outgoing)
            let stdout_compat = stdout.compat(); // ChildStdout → AsyncRead (incoming)

            Box::pin(async move {
                let transport = ByteStreams::new(stdin_compat, stdout_compat);

                // `Client.v1()` replaces the removed `Client.builder()`).
                let builder = acp::Client.v1().name(&agent_id);

                // The agent sends `session/request_permission` when it needs
                // approval for a tool operation. The handler evaluates using
                // the host-level permission callback and responds.
                let builder = builder.on_receive_request(
                    async move |request: RequestPermissionRequest, responder, _connection| {
                        let request_session_id = request.session_id.to_string();
                        let tool_name = request.tool_call.fields.title.clone().unwrap_or_default();

                        tracing::info!(
                                    session_id = %request_session_id,
                                    tool_name = %tool_name,
                                    option_count = request.options.len(),
                                    "ACP permission request received"
                        );

                        let outcome = {
                            let handler_guard = perm_handler.read().await;
                            handler_guard.as_ref().map_or_else(
                                || {
                                    tracing::warn!(
                                        tool_name = %tool_name,
                                        "No permission handler registered, denying"
                                    );
                                    AcpPermissionOutcome::Deny
                                },
                                |handler| handler(&request_session_id, &tool_name),
                            )
                        };

                        let (response, approved) =
                            Self::build_permission_response(&request.options, outcome);

                        tracing::info!(
                        session_id = %request_session_id,
                        tool_name = %tool_name,
                        approved = approved,
                        "Permission response sent"
                        );

                        let _ = perm_events.send(AcpStreamUpdate::PermissionResult {
                            session_id: request_session_id.clone(),
                            tool_name: tool_name.clone(),
                            approved,
                        });

                        let _ = responder.respond(response);
                        Ok(())
                    },
                    acp::on_receive_request!(),
                );

                let connection_for_callback = connection_clone.clone();
                let control_connection_for_callback = control_connection_clone.clone();
                let agent_id_for_connect = agent_id.clone();
                let connect_result = builder
                    .connect_with(transport, async move |cx| {
                        {
                            let mut control = control_connection_for_callback.write().await;
                            *control = Some(cx.clone());
                        }
                        let mut guard = connection_for_callback.write().await;
                        *guard = Some(SdkConnection {
                            connection: cx,
                            init_response: None,
                            sessions: HashMap::new(),
                            needs_drain: HashMap::new(),
                            unusable_sessions: HashSet::new(),
                        });
                        drop(guard);

                        tracing::info!(
                            agent_id = %agent_id_for_connect,
                            "ACP SDK connection established, ConnectionTo<Agent> stored"
                        );

                        std::future::pending::<()>().await;
                        Ok(())
                    })
                    .await;

                if let Err(e) = connect_result {
                    tracing::error!(
                        agent_id = %agent_id,
                        error = %e,
                        "ACP SDK connection failed"
                    );
                }
            })
        });

        let setup_owned = match owned {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(
                    agent_id = %agent_id,
                    error = %e,
                    "Failed to register ACP connection loop on the LocalSet bridge"
                );
                None
            }
        };

        Self {
            agent_path,
            agent_id,
            bridge,
            connection,
            control_connection,
            setup_owned,
            permission_handler,
            permission_events_tx: Arc::new(permission_events_tx),
        }
    }

    /// Return a reference to the agent path (for error reporting).
    #[must_use]
    pub fn agent_path(&self) -> &Path {
        &self.agent_path
    }

    /// Whether the SDK connection has been established.
    ///
    /// `with_connection` spawns the connection setup asynchronously; callers
    /// that need the connection immediately (e.g. a lazy session spawn) poll
    /// this with a bounded deadline before issuing requests.
    pub async fn is_connected(&self) -> bool {
        self.connection.read().await.is_some()
    }
    /// Abort the long-lived SDK connection loop so owned transport pipes close.
    pub fn abort_connection_loop(&self) {
        if let Some(handle) = &self.setup_owned {
            handle.abort();
        }
    }

    /// Return the agent ID.
    #[must_use]
    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// Set the permission evaluation callback.
    ///
    /// Must be called before any prompt operations. The callback receives the
    /// ACP request's session ID and tool description and returns `Approve` or
    /// `Deny` per request; nothing is persisted. If never called, all
    /// permission requests are cancelled (safe default).
    pub async fn set_permission_handler(&self, handler: PermissionHandlerFn) {
        let mut guard = self.permission_handler.write().await;
        *guard = Some(handler);
    }

    /// Build a permission response from the evaluation outcome and available options.
    ///
    /// Returns the wire response and whether that effective response is an
    /// approval: the second value is `true` only when an `AllowOnce` option was
    /// actually selected. Approval never selects `AllowAlways`: no ACP
    /// permission is persisted, so approval cancels when `AllowOnce` is not
    /// offered. Denial prefers `RejectOnce`, falling back to `RejectAlways`;
    /// it grants nothing either way.
    /// If no matching option is found, the response is `Cancelled`.
    fn build_permission_response(
        options: &[PermissionOption],
        outcome: AcpPermissionOutcome,
    ) -> (RequestPermissionResponse, bool) {
        let target_kinds: &[PermissionOptionKind] = match outcome {
            AcpPermissionOutcome::Approve => &[PermissionOptionKind::AllowOnce],
            AcpPermissionOutcome::Deny => &[
                PermissionOptionKind::RejectOnce,
                PermissionOptionKind::RejectAlways,
            ],
        };

        for target_kind in target_kinds {
            if let Some(option) = options.iter().find(|opt| opt.kind == *target_kind) {
                let approved = matches!(outcome, AcpPermissionOutcome::Approve)
                    && *target_kind == PermissionOptionKind::AllowOnce;
                return (
                    RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
                        SelectedPermissionOutcome::new(option.option_id.clone()),
                    )),
                    approved,
                );
            }
        }

        tracing::warn!(
            available_kinds = ?options.iter().map(|o| &o.kind).collect::<Vec<_>>(),
            ?outcome,
            "No matching permission option, cancelling"
        );
        (
            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled),
            false,
        )
    }

    /// Send a prompt to an existing session and stream until completion.
    ///
    /// The write lock must span the entire streaming loop because
    /// `active_session` borrows mutably from `conn.sessions`. A session marked
    /// for deferred drain is drained here first, still under that lock.
    #[allow(clippy::significant_drop_tightening)]
    async fn run_prompt(
        connection: Arc<RwLock<Option<SdkConnection>>>,
        control_connection: Arc<RwLock<Option<ConnectionTo<Agent>>>>,
        session_id_str: String,
        prompt_text: String,
    ) -> AcpResult<NexusPromptCompleted> {
        let mut guard = connection.write().await;
        let Some(conn) = guard.as_mut() else {
            return Err(crate::AcpError::connection_failed(
                "Connection not established",
            ));
        };

        let SdkConnection {
            sessions,
            needs_drain,
            unusable_sessions,
            ..
        } = conn;

        let Some(active_session) = sessions.get_mut(&session_id_str) else {
            return Err(Self::session_lookup_error(
                unusable_sessions,
                &session_id_str,
            ));
        };

        let drain_result = Self::drain_before_prompt(
            active_session,
            needs_drain,
            &session_id_str,
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;
        if let Err(error) = drain_result {
            let exhausted = Self::discard_unusable_session(
                sessions,
                needs_drain,
                unusable_sessions,
                &session_id_str,
                &error,
            );
            // Only the exhausted path removed the session above; releasing
            // the connection lock keeps the final cancel's bound from stacking
            // on the drain's lock-hold bound.
            drop(guard);
            if exhausted {
                Self::final_cancel_attempt(&control_connection, &session_id_str).await;
            }
            return Err(error);
        }

        tracing::info!(
            session_id = %session_id_str,
            "Sending prompt to agent"
        );

        active_session
            .send_prompt(&prompt_text)
            .map_err(|e| crate::AcpError::sdk(&e))?;

        loop {
            let update = active_session
                .read_update()
                .await
                .map_err(|e| crate::AcpError::sdk(&e))?;

            match update {
                SessionMessage::Message(_dispatch) => {
                    tracing::trace!(
                        session_id = %session_id_str,
                        "Received streaming update"
                    );
                }
                // ACP 5.0 (upstream #474): a `session/prompt` error arrives
                // on the session stream instead of closing the connection —
                // map it to the existing error path (never silent).
                SessionMessage::PromptResponse(result) => {
                    let response = result.map_err(|e| crate::AcpError::sdk(&e))?;
                    let nexus_reason = nexus_stop_reason_from_sdk(response.stop_reason);
                    tracing::info!(
                        session_id = %session_id_str,
                        stop_reason = ?nexus_reason,
                        "Prompt completed"
                    );
                    return Ok(NexusPromptCompleted {
                        stop_reason: nexus_reason,
                    });
                }
                _ => {
                    tracing::trace!(
                        session_id = %session_id_str,
                        "Received unknown session message variant"
                    );
                }
            }
        }
    }

    /// Streaming variant of [`run_prompt`]: sends the prompt and forwards
    /// `AcpStreamUpdate` items through the provided sender.
    ///
    /// The caller supplies an `mpsc::Sender` so it controls the channel
    /// capacity. `Ok` means the turn finished without a producer error. A live
    /// receiver gets exactly one terminal update: `Stopped` on normal
    /// completion or the single `Failed` emitted by the caller on an earlier
    /// error — never both. A dropped receiver gets no terminal update and the
    /// cancelled turn is drained or deferred as described below.
    ///
    /// A session marked for deferred drain (a previous receiver disappeared
    /// before its cancelled turn's terminal response was consumed) is drained
    /// here before the new prompt is sent. If the receiver is dropped early,
    /// the in-progress turn is cancelled over the control connection and its
    /// terminal response is drained before the write lock is released. A
    /// failed cancellation or drain marks the session and the next prompt
    /// retries; after `MAX_DEFERRED_DRAIN_ATTEMPTS` failures the session is
    /// discarded as unusable, one final bounded `session/cancel` is attempted,
    /// and later prompts for that id receive a distinct unusable-session error
    /// until a new session with the same id is created.
    ///
    /// # Lock exposure
    ///
    /// The bounded drain holds the connection write lock for up to
    /// `STREAM_CANCEL_DRAIN_TIMEOUT`, so other connection operations serialize
    /// behind it. Narrowing that scope is not safe: `active_session` borrows
    /// mutably from the session map for the whole turn, and re-looking it up
    /// mid-turn would alias an `ActiveSession` that must stay exclusive. The
    /// serialization is therefore intentional.
    #[allow(clippy::significant_drop_tightening)]
    async fn run_stream_prompt(
        connection: Arc<RwLock<Option<SdkConnection>>>,
        control_connection: Arc<RwLock<Option<ConnectionTo<Agent>>>>,
        session_id_str: String,
        prompt_text: String,
        tx: tokio::sync::mpsc::Sender<AcpStreamUpdate>,
        terminal_sent: Arc<AtomicBool>,
        signal: Arc<TerminationSignal>,
    ) -> AcpResult<()> {
        let mut guard = connection.write().await;
        let Some(conn) = guard.as_mut() else {
            return Err(crate::AcpError::connection_failed(
                "Connection not established",
            ));
        };

        let SdkConnection {
            sessions,
            needs_drain,
            unusable_sessions,
            ..
        } = conn;

        let Some(active_session) = sessions.get_mut(&session_id_str) else {
            return Err(Self::session_lookup_error(
                unusable_sessions,
                &session_id_str,
            ));
        };

        let drain_result = Self::drain_before_prompt(
            active_session,
            needs_drain,
            &session_id_str,
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;
        if let Err(error) = drain_result {
            let exhausted = Self::discard_unusable_session(
                sessions,
                needs_drain,
                unusable_sessions,
                &session_id_str,
                &error,
            );
            // Only the exhausted path removed the session above; releasing
            // the connection lock keeps the final cancel's bound from stacking
            // on the drain's lock-hold bound.
            drop(guard);
            if exhausted {
                Self::final_cancel_attempt(&control_connection, &session_id_str).await;
            }
            return Err(error);
        }

        tracing::info!(
            session_id = %session_id_str,
            "Sending streaming prompt to agent"
        );

        active_session
            .send_prompt(&prompt_text)
            .map_err(|e| crate::AcpError::sdk(&e))?;

        let mut canceller = StreamTurnCanceller { control_connection };
        let pump_result = Self::pump_stream_with_signal(
            active_session,
            &mut canceller,
            &session_id_str,
            &tx,
            &terminal_sent,
            STREAM_CANCEL_DRAIN_TIMEOUT,
            &signal,
        )
        .await;

        match pump_result {
            Ok(()) => Ok(()),
            Err(PumpError::Source(error)) => Err(error),
            Err(PumpError::ClosedReceiver(error)) => {
                // The turn's terminal response was not consumed. Keep the
                // session and its attempt count so the next prompt drains the
                // stale turn before sending, until the bounded attempts run
                // out.
                tracing::warn!(
                    session_id = %session_id_str,
                    reason = %error,
                    "Stream receiver closed before the turn was drained; deferring drain to the next prompt"
                );
                needs_drain.entry(session_id_str.clone()).or_insert(0);
                Err(error)
            }
        }
    }

    /// Forward stream events to `tx` until the prompt ends or the consumer
    /// drops the receiver.
    ///
    /// Closed-receiver detection races each session read against
    /// [`tokio::sync::mpsc::Sender::closed`], so a consumer that goes away
    /// while the source is blocked still stops the producer immediately.
    /// The stop path cancels the in-progress turn through the control
    /// connection and then drains the same session source until its terminal
    /// response arrives (bounded by `drain_timeout`, updates ignored), so the
    /// cancelled turn is not left queued for the next prompt. Both steps run
    /// before returning, and therefore before the connection write lock is
    /// released. A normal terminal response sends exactly one `Stopped`,
    /// records it through `terminal_sent`, and never cancels; a dropped
    /// receiver is not a producer error when the
    /// turn was cancelled and drained. If cancellation or draining fails, the
    /// error surfaces as [`PumpError::ClosedReceiver`] so the caller can mark
    /// the session for a deferred retry.
    #[cfg(test)]
    async fn pump_stream<S, C>(
        source: &mut S,
        canceller: &mut C,
        session_id_str: &str,
        tx: &tokio::sync::mpsc::Sender<AcpStreamUpdate>,
        terminal_sent: &AtomicBool,
        drain_timeout: Duration,
    ) -> Result<(), PumpError>
    where
        S: StreamEventSource,
        C: TurnCanceller,
    {
        let signal = TerminationSignal::none();
        Self::pump_stream_with_signal(
            source,
            canceller,
            session_id_str,
            tx,
            terminal_sent,
            drain_timeout,
            &signal,
        )
        .await
    }

    async fn pump_stream_with_signal<S, C>(
        source: &mut S,
        canceller: &mut C,
        session_id_str: &str,
        tx: &tokio::sync::mpsc::Sender<AcpStreamUpdate>,
        terminal_sent: &AtomicBool,
        drain_timeout: Duration,
        signal: &TerminationSignal,
    ) -> Result<(), PumpError>
    where
        S: StreamEventSource,
        C: TurnCanceller,
    {
        loop {
            let event = tokio::select! {
                biased;
                event = source.next_event() => match event {
                    Ok(event) => event,
                    Err(error) => {
                        signal.fire(PromptTermination::Failed);
                        return Err(PumpError::Source(error));
                    }
                },
                () = tx.closed() => {
                    signal.fire(PromptTermination::ReceiverDropped);
                    return Self::stop_for_closed_receiver(
                        source,
                        canceller,
                        session_id_str,
                        drain_timeout,
                    )
                    .await;
                }
            };

            match event {
                StreamEvent::Updates(updates) => {
                    // Empty batches (unknown messages) never touch `tx.send`,
                    // so a closed receiver must be detected here or a
                    // never-idle source would spin forever.
                    if tx.is_closed() {
                        signal.fire(PromptTermination::ReceiverDropped);
                        return Self::stop_for_closed_receiver(
                            source,
                            canceller,
                            session_id_str,
                            drain_timeout,
                        )
                        .await;
                    }
                    for acp_update in updates {
                        if tx.send(acp_update).await.is_err() {
                            signal.fire(PromptTermination::ReceiverDropped);
                            return Self::stop_for_closed_receiver(
                                source,
                                canceller,
                                session_id_str,
                                drain_timeout,
                            )
                            .await;
                        }
                    }
                }
                StreamEvent::Terminal(stop_reason) => {
                    // Fire before enqueueing `Stopped`: authority ends when the
                    // producer observes completion, not when the consumer polls.
                    signal.fire(PromptTermination::Completed);
                    tracing::info!(
                        session_id = %session_id_str,
                        stop_reason = ?stop_reason,
                        "Streaming prompt completed"
                    );
                    let stopped = AcpStreamUpdate::Stopped {
                        session_id: session_id_str.to_string(),
                        stop_reason,
                    };
                    if tx.send(stopped).await.is_ok() {
                        terminal_sent.store(true, Ordering::Release);
                    } else {
                        tracing::debug!(
                            session_id = %session_id_str,
                            "Stream receiver dropped before terminal update"
                        );
                    }
                    return Ok(());
                }
                StreamEvent::TerminalError(error) => {
                    // Preserve the previous outward behavior: the wrapper
                    // turns this into exactly one `Failed` update.
                    signal.fire(PromptTermination::Failed);
                    return Err(PumpError::Source(error));
                }
            }
        }
    }

    /// Send the single `Failed` terminal update unless `Stopped` already went
    /// out.
    ///
    /// A bridge-level failure can arrive after the producer delivered
    /// `Stopped`; suppressing that late `Failed` keeps the public contract's
    /// "exactly one terminal update, never both" promise.
    async fn send_failed_unless_terminal(
        tx: &tokio::sync::mpsc::Sender<AcpStreamUpdate>,
        terminal_sent: &AtomicBool,
        session_id: String,
        error_message: String,
    ) {
        if terminal_sent.load(Ordering::Acquire) {
            tracing::warn!(
                session_id = %session_id,
                error = %error_message,
                "Suppressing Failed after Stopped terminal update"
            );
            return;
        }
        let _ = tx
            .send(AcpStreamUpdate::Failed {
                session_id,
                error_category: "protocol_error".to_string(),
                error_message,
            })
            .await;
    }

    /// Cancel and drain a turn whose stream consumer is gone.
    ///
    /// Cancellation is requested over the control connection, then the same
    /// source is drained until its terminal response. Any failure — cancel
    /// rejected, drain read error, or drain timeout — is surfaced so the
    /// caller can mark the session for a deferred drain and retry on the
    /// next prompt instead of reusing a stale turn.
    async fn stop_for_closed_receiver<S, C>(
        source: &mut S,
        canceller: &mut C,
        session_id_str: &str,
        drain_timeout: Duration,
    ) -> Result<(), PumpError>
    where
        S: StreamEventSource,
        C: TurnCanceller,
    {
        tracing::debug!(
            session_id = %session_id_str,
            "Stream receiver dropped; cancelling the in-progress turn"
        );
        canceller
            .cancel_turn(session_id_str)
            .await
            .map_err(PumpError::ClosedReceiver)?;

        match tokio::time::timeout(drain_timeout, Self::drain_until_terminal(source)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(PumpError::ClosedReceiver(error)),
            Err(_) => Err(PumpError::ClosedReceiver(AcpError::timeout(
                "draining the cancelled prompt's terminal response",
                drain_timeout,
            ))),
        }
    }

    /// Discard updates until the cancelled turn's terminal response arrives.
    ///
    /// A `TerminalError` is a consumed terminal: the turn ended even though
    /// it produced no stop reason, so the drain succeeds and the session
    /// becomes reusable.
    async fn drain_until_terminal<S: StreamEventSource>(source: &mut S) -> AcpResult<()> {
        loop {
            match source.next_event().await? {
                StreamEvent::Updates(_) => {}
                StreamEvent::Terminal(_) => return Ok(()),
                StreamEvent::TerminalError(error) => {
                    tracing::debug!(
                        error = %error,
                        "Drained cancelled turn ended with a prompt error"
                    );
                    return Ok(());
                }
            }
        }
    }

    /// Drain a marked session's stale turn before sending a new prompt.
    ///
    /// The mark is cleared only after the previous turn's terminal response
    /// has been consumed. A read error or bounded timeout increments the
    /// attempt count and keeps the mark, so a later prompt retries instead of
    /// consuming the stale terminal as its own result. Once the count reaches
    /// [`MAX_DEFERRED_DRAIN_ATTEMPTS`], a distinct protocol error reports that
    /// the session is unusable and a new session is required.
    async fn drain_before_prompt<S: StreamEventSource>(
        source: &mut S,
        needs_drain: &mut HashMap<String, u8>,
        session_id_str: &str,
        drain_timeout: Duration,
    ) -> AcpResult<()> {
        let Some(attempts) = needs_drain.get(session_id_str).copied() else {
            return Ok(());
        };

        tracing::info!(
            session_id = %session_id_str,
            attempts = attempts + 1,
            "Draining the previous turn before sending a new prompt"
        );

        let result =
            match tokio::time::timeout(drain_timeout, Self::drain_until_terminal(source)).await {
                Ok(Ok(())) => {
                    needs_drain.remove(session_id_str);
                    tracing::info!(
                        session_id = %session_id_str,
                        "Deferred drain complete; session is reusable"
                    );
                    return Ok(());
                }
                Ok(Err(error)) => error,
                Err(_) => AcpError::timeout(
                    "draining the previous turn before the next prompt",
                    drain_timeout,
                ),
            };

        let attempts = attempts.saturating_add(1);
        needs_drain.insert(session_id_str.to_string(), attempts);
        if attempts >= MAX_DEFERRED_DRAIN_ATTEMPTS {
            return Err(AcpError::protocol(format!(
                "session {session_id_str} became unusable after {attempts} failed deferred drains ({result}); a new session is required"
            )));
        }
        Err(result)
    }

    /// Discard a session that exhausted its deferred-drain attempts.
    ///
    /// Called after [`Self::drain_before_prompt`] fails; sessions below the
    /// bound keep their mark so a later prompt can retry. At the bound the id
    /// is tombstoned so later prompts report a distinct unusable-session
    /// error, and `true` is returned so the caller can attempt a final cancel.
    fn discard_unusable_session(
        sessions: &mut HashMap<String, ActiveSession<'static, Agent>>,
        needs_drain: &mut HashMap<String, u8>,
        unusable_sessions: &mut HashSet<String>,
        session_id_str: &str,
        error: &AcpError,
    ) -> bool {
        let exhausted = needs_drain
            .get(session_id_str)
            .is_some_and(|attempts| *attempts >= MAX_DEFERRED_DRAIN_ATTEMPTS);
        if !exhausted {
            return false;
        }

        tracing::warn!(
            session_id = %session_id_str,
            attempts = MAX_DEFERRED_DRAIN_ATTEMPTS,
            error = %error,
            "Deferred drain attempts exhausted; removing unusable session, a new session is required"
        );
        unusable_sessions.insert(session_id_str.to_string());
        sessions.remove(session_id_str);
        needs_drain.remove(session_id_str);
        true
    }

    /// Error returned when the session for a prompt id cannot be found.
    ///
    /// Tombstoned ids report that the session became unusable after deferred
    /// drain failures; unknown ids keep the generic missing-session message.
    fn session_lookup_error(unusable_sessions: &HashSet<String>, session_id_str: &str) -> AcpError {
        if unusable_sessions.contains(session_id_str) {
            return AcpError::protocol(format!(
                "session {session_id_str} became unusable after deferred drain failures; a new session is required"
            ));
        }
        AcpError::protocol(format!(
            "No active session found for session_id: {session_id_str}"
        ))
    }

    /// Last bounded `session/cancel` attempt before an unusable session is
    /// returned to the caller.
    ///
    /// Best-effort: the outcome is logged, never propagated, because the
    /// session has already been discarded.
    async fn final_cancel_attempt(
        control_connection: &Arc<RwLock<Option<ConnectionTo<Agent>>>>,
        session_id_str: &str,
    ) {
        let mut canceller = StreamTurnCanceller {
            control_connection: control_connection.clone(),
        };
        match tokio::time::timeout(
            STREAM_CANCEL_DRAIN_TIMEOUT,
            canceller.cancel_turn(session_id_str),
        )
        .await
        {
            Ok(Ok(())) => {
                tracing::info!(
                    session_id = %session_id_str,
                    "Final cancel sent for discarded session"
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(
                    session_id = %session_id_str,
                    error = %error,
                    "Final cancel failed for discarded session"
                );
            }
            Err(_) => {
                tracing::warn!(
                    session_id = %session_id_str,
                    "Final cancel timed out for discarded session"
                );
            }
        }
    }

    /// Extract streaming events from an SDK `Dispatch` using `MatchDispatch`.
    ///
    /// Returns a list of `AcpStreamUpdate` items extracted from the notification.
    /// Handles all `SessionUpdate` variants: text, thought, tool calls, plans.
    async fn extract_updates_from_dispatch(
        dispatch: acp::v1::Dispatch,
        session_id: &str,
    ) -> Vec<AcpStreamUpdate> {
        let captured: std::sync::Arc<std::sync::Mutex<Vec<AcpStreamUpdate>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured_clone = captured.clone();
        let sid = session_id.to_string();

        let result = MatchDispatch::new(dispatch.into_raw())
            .if_notification(async move |notif: SessionNotification| {
                let updates = Self::session_update_to_acp_updates(notif.update, &sid);
                if !updates.is_empty() {
                    let mut guard = captured_clone.lock().expect("mutex not poisoned");
                    guard.extend(updates);
                }
                Ok(())
            })
            .await
            .otherwise_ignore();

        let _ = result;
        let mut guard = captured.lock().expect("mutex not poisoned");
        std::mem::take(&mut *guard)
    }

    /// Convert an SDK `SessionUpdate` to zero or more `AcpStreamUpdate` items.
    fn session_update_to_acp_updates(
        update: SessionUpdate,
        session_id: &str,
    ) -> Vec<AcpStreamUpdate> {
        match update {
            SessionUpdate::AgentMessageChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) => vec![AcpStreamUpdate::TextDelta {
                session_id: session_id.to_string(),
                text: text.text,
            }],
            SessionUpdate::AgentThoughtChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) => vec![AcpStreamUpdate::ThoughtDelta {
                session_id: session_id.to_string(),
                text: text.text,
            }],
            SessionUpdate::ToolCall(tool_call) => vec![AcpStreamUpdate::ToolCall {
                session_id: session_id.to_string(),
                tool_call_id: tool_call.tool_call_id.to_string(),
                tool_name: tool_call.title,
            }],
            SessionUpdate::ToolCallUpdate(tool_call_update) => {
                let mut content = tool_call_content_text(
                    tool_call_update
                        .fields
                        .content
                        .as_deref()
                        .unwrap_or_default(),
                );
                if content.is_empty() {
                    content = tool_call_update.fields.title.clone().unwrap_or_default();
                }
                if content.is_empty() {
                    content = tool_call_status_text(tool_call_update.fields.status);
                }
                vec![AcpStreamUpdate::ToolCallUpdate {
                    session_id: session_id.to_string(),
                    tool_call_id: tool_call_update.tool_call_id.to_string(),
                    content,
                }]
            }
            SessionUpdate::Plan(plan) => {
                let content = plan
                    .entries
                    .iter()
                    .map(|e| e.content.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                vec![AcpStreamUpdate::PlanUpdate {
                    session_id: session_id.to_string(),
                    content,
                }]
            }
            _ => vec![],
        }
    }

    /// Whether an adapter-wide permission broadcast update belongs to `session_id`.
    ///
    /// The broadcast is adapter-scoped, so every `stream_prompt` subscriber sees
    /// every session's events; only the matching session may forward one.
    fn permission_belongs_to_session(update: &AcpStreamUpdate, session_id: &str) -> bool {
        matches!(
            update,
            AcpStreamUpdate::PermissionResult {
                session_id: event_session,
                ..
            } if event_session == session_id
        )
    }

    /// Forward the permission events of `session_id` into `tx` while the stream
    /// is active.
    ///
    /// The task ends when the prompt's completion signal (`done_rx`) resolves
    /// or when the output receiver closes. Lagged or closed permission
    /// broadcasts are ignored until one of those termination conditions.
    async fn forward_permission_events(
        mut permission_rx: tokio::sync::broadcast::Receiver<AcpStreamUpdate>,
        session_id: String,
        tx: tokio::sync::mpsc::Sender<AcpStreamUpdate>,
        mut done_rx: tokio::sync::oneshot::Receiver<()>,
    ) {
        loop {
            tokio::select! {
                Ok(update) = permission_rx.recv() => {
                    if !Self::permission_belongs_to_session(&update, &session_id) {
                        continue;
                    }
                    if tx.send(update).await.is_err() {
                        break;
                    }
                }
                _ = &mut done_rx => break,
                else => break,
            }
        }
    }
}

impl Drop for AcpSdkAdapter {
    fn drop(&mut self) {
        if let Some(handle) = self.setup_owned.take() {
            handle.abort();
        }
    }
}

impl NexusAcpClient for AcpSdkAdapter {
    fn initialize(
        &self,
        request: NexusInitializeRequest,
    ) -> impl Future<Output = AcpResult<NexusInitializeResponse>> + Send {
        let connection = self.connection.clone();
        let bridge = self.bridge.clone();
        let agent_id = self.agent_id.clone();

        async move {
            bridge
                .execute(sdk_op_charge("initialize"), move || {
                    let connection = connection.clone();

                    Box::pin(async move {
                        if let Some(resp) = Self::get_cached_init(&connection).await {
                            tracing::debug!(
                                agent_id = %agent_id,
                                "initialize() returning cached response"
                            );
                            return Ok(nexus_initialize_response_from_sdk(&resp));
                        }

                        let sdk_req = sdk_initialize_request_from_nexus(request);
                        tracing::info!(
                            agent_id = %agent_id,
                            "Sending initialize request to agent"
                        );

                        let connection_handle = Self::get_connection_handle(&connection).await?;
                        let cancel = CancellationToken::new();
                        let cancel_watch = cancel.clone();
                        let connection_for_spawn = connection_handle.clone();
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        connection_handle
                            .spawn(async move {
                                tokio::select! {
                                    () = cancel_watch.cancelled() => {}
                                    res = async {
                                        connection_for_spawn
                                            .send_request_to(Agent, sdk_req)
                                            .block_task()
                                            .await
                                    } => {
                                        let _ = tx.send(res);
                                    }
                                }
                                Ok(())
                            })
                            .map_err(|e| crate::AcpError::sdk(&e))?;
                        let _sdk_cancel = SdkSpawnCancel(cancel);
                        let init_result = rx
                            .await
                            .map_err(|_| {
                                crate::AcpError::connection_failed(
                                    "Initialize response channel closed",
                                )
                            })?
                            .map_err(|e| crate::AcpError::sdk(&e))?;

                        let nexus_response = nexus_initialize_response_from_sdk(&init_result);
                        {
                            let mut guard = connection.write().await;
                            if let Some(conn) = guard.as_mut() {
                                conn.init_response = Some(init_result);
                            }
                        }

                        tracing::info!(
                            agent_id = %agent_id,
                            "Initialize handshake completed"
                        );

                        Ok(nexus_response)
                    })
                })
                .await
                .and_then(|r| r)
        }
    }

    fn create_session(
        &self,
        request: NexusNewSessionRequest,
    ) -> impl Future<Output = AcpResult<NexusSessionCreated>> + Send {
        let connection = self.connection.clone();
        let bridge = self.bridge.clone();
        let agent_id = self.agent_id.clone();

        async move {
            bridge
                .execute(sdk_op_charge("create_session"), move || {
                    let connection = connection.clone();

                    Box::pin(async move {
                        let sdk_req = sdk_new_session_request_from_nexus(request);
                        tracing::info!(
                            agent_id = %agent_id,
                            cwd = %sdk_req.cwd.display(),
                            "Creating new session"
                        );

                        let connection_handle = Self::get_connection_handle(&connection).await?;
                        let cancel = CancellationToken::new();
                        let cancel_watch = cancel.clone();
                        let connection_for_spawn = connection_handle.clone();
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        connection_handle
                            .spawn(async move {
                                tokio::select! {
                                    () = cancel_watch.cancelled() => {}
                                    res = async {
                                        connection_for_spawn
                                            .build_session_from(sdk_req)
                                            .block_task()
                                            .start_session()
                                            .await
                                    } => {
                                        let _ = tx.send(res);
                                    }
                                }
                                Ok(())
                            })
                            .map_err(|e| crate::AcpError::sdk(&e))?;
                        let _sdk_cancel = SdkSpawnCancel(cancel);
                        let session_result = rx
                            .await
                            .map_err(|_| {
                                crate::AcpError::connection_failed(
                                    "Create session response channel closed",
                                )
                            })?
                            .map_err(|e| crate::AcpError::sdk(&e))?;

                        let SessionSetup {
                            session, response, ..
                        } = session_result;

                        let session_id_str = session.session_id().to_string();

                        let nexus_modes = response
                            .modes
                            .map(|state| nexus_session_mode_state_from_sdk(&state));

                        let nexus_config_options = response
                            .config_options
                            .map(|opts| opts.iter().map(sdk_config_option_to_nexus).collect());

                        {
                            let mut guard = connection.write().await;
                            if let Some(conn) = guard.as_mut() {
                                conn.unusable_sessions.remove(&session_id_str);
                                conn.sessions.insert(session_id_str.clone(), session);
                            }
                        }

                        tracing::info!(
                            agent_id = %agent_id,
                            session_id = %session_id_str,
                            has_config_options = nexus_config_options.is_some(),
                            "Session created successfully"
                        );

                        Ok(NexusSessionCreated {
                            session_id: NexusSessionId::new(session_id_str),
                            modes: nexus_modes,
                            config_options: nexus_config_options,
                        })
                    })
                })
                .await
                .and_then(|r| r)
        }
    }

    fn prompt(
        &self,
        request: NexusPromptRequest,
    ) -> impl Future<Output = AcpResult<NexusPromptCompleted>> + Send {
        let connection = self.connection.clone();
        let control_connection = self.control_connection.clone();
        let bridge = self.bridge.clone();

        async move {
            let session_id_str = request.session_id.0.clone();

            let prompt_text = prompt_text_from_nexus(&request.prompt);

            bridge
                .execute(sdk_op_charge("stream_prompt"), move || {
                    let connection = connection.clone();
                    let control_connection = control_connection.clone();

                    Box::pin(Self::run_prompt(
                        connection,
                        control_connection,
                        session_id_str,
                        prompt_text,
                    ))
                })
                .await
                .and_then(|r| r)
        }
    }

    fn stream_prompt(
        &self,
        request: NexusPromptRequest,
        on_termination: Option<PromptTerminationHook>,
    ) -> impl Future<Output = AcpResult<tokio::sync::mpsc::Receiver<AcpStreamUpdate>>> + Send {
        let connection = self.connection.clone();
        let control_connection = self.control_connection.clone();
        let bridge = self.bridge.clone();
        let permission_events_tx = self.permission_events_tx.clone();

        async move {
            let session_id_str = request.session_id.0.clone();
            let prompt_text = prompt_text_from_nexus(&request.prompt);

            let (tx, rx) = tokio::sync::mpsc::channel(64);
            let tx_for_perm = tx.clone();
            let tx_for_error = tx.clone();
            let stream_session_id = session_id_str.clone();
            let terminal_sent = Arc::new(AtomicBool::new(false));
            let terminal_sent_for_task = Arc::clone(&terminal_sent);
            let signal = Arc::new(TerminationSignal::new(on_termination));
            let signal_for_task = Arc::clone(&signal);
            let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

            let permission_rx = permission_events_tx.subscribe();
            let permission_session_id = session_id_str.clone();
            tokio::spawn(Self::forward_permission_events(
                permission_rx,
                permission_session_id,
                tx_for_perm,
                done_rx,
            ));

            tokio::spawn(async move {
                let result = bridge
                    .execute(sdk_op_charge("cancel"), move || {
                        let connection = connection.clone();
                        let control_connection = control_connection.clone();
                        Box::pin(Self::run_stream_prompt(
                            connection,
                            control_connection,
                            session_id_str,
                            prompt_text,
                            tx,
                            terminal_sent_for_task,
                            signal_for_task,
                        ))
                    })
                    .await
                    .and_then(|result| result);

                if let Err(error) = result {
                    // Any producer failure that did not already signal a
                    // terminal observation ends the turn's authority now.
                    signal.fire(PromptTermination::Failed);
                    Self::send_failed_unless_terminal(
                        &tx_for_error,
                        &terminal_sent,
                        stream_session_id,
                        error.to_string(),
                    )
                    .await;
                }
                let _ = done_tx.send(());
            });

            Ok(rx)
        }
    }

    fn cancel(
        &self,
        session_id: NexusSessionId,
    ) -> impl Future<Output = AcpResult<NexusCancelResult>> + Send {
        let control_connection = self.control_connection.clone();
        let bridge = self.bridge.clone();
        let agent_id = self.agent_id.clone();

        async move {
            bridge
                .execute_control(sdk_op_charge("cancel"), move || {
                    let control_connection = control_connection.clone();

                    Box::pin(async move {
                        let session_id_str = session_id.0.clone();

                        tracing::info!(
                            agent_id = %agent_id,
                            session_id = %session_id_str,
                            "Sending cancel notification to agent"
                        );

                        let notification =
                            CancelNotification::new(SessionId::new(session_id_str.clone()));
                        let connection_handle = control_connection
                            .read()
                            .await
                            .as_ref()
                            .cloned()
                            .ok_or_else(|| {
                            crate::AcpError::connection_failed("Connection not established")
                        })?;
                        connection_handle
                            .send_notification_to(Agent, notification)
                            .map_err(|e| crate::AcpError::sdk(&e))?;

                        tracing::info!(
                            agent_id = %agent_id,
                            session_id = %session_id_str,
                            "Cancel notification sent"
                        );

                        Ok(NexusCancelResult {
                            session_id: NexusSessionId::new(session_id_str),
                        })
                    })
                })
                .await
                .and_then(|r| r)
        }
    }

    fn list_sessions(
        &self,
        request: NexusListSessionsRequest,
    ) -> impl Future<Output = AcpResult<NexusListSessionsResponse>> + Send {
        let connection = self.connection.clone();
        let bridge = self.bridge.clone();
        let agent_id = self.agent_id.clone();

        async move {
            bridge
                .execute(sdk_op_charge("list_sessions"), move || {
                    let connection = connection.clone();

                    Box::pin(async move {
                        let sdk_req = sdk_list_sessions_request_from_nexus(request);

                        tracing::info!(
                            agent_id = %agent_id,
                            cwd = ?sdk_req.cwd,
                            cursor = ?sdk_req.cursor,
                            "Listing sessions"
                        );

                        let connection_handle = Self::get_connection_handle(&connection).await?;
                        let cancel = CancellationToken::new();
                        let cancel_watch = cancel.clone();
                        let connection_for_spawn = connection_handle.clone();
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        connection_handle
                            .spawn(async move {
                                tokio::select! {
                                    () = cancel_watch.cancelled() => {}
                                    res = async {
                                        connection_for_spawn
                                            .send_request_to(Agent, sdk_req)
                                            .block_task()
                                            .await
                                    } => {
                                        let _ = tx.send(res);
                                    }
                                }
                                Ok(())
                            })
                            .map_err(|e| crate::AcpError::sdk(&e))?;
                        let _sdk_cancel = SdkSpawnCancel(cancel);

                        let list_result = rx
                            .await
                            .map_err(|_| {
                                crate::AcpError::connection_failed(
                                    "List sessions response channel closed",
                                )
                            })?
                            .map_err(|e| crate::AcpError::sdk(&e))?;

                        let nexus_response = sdk_list_sessions_response_to_nexus(&list_result);

                        tracing::info!(
                            agent_id = %agent_id,
                            session_count = nexus_response.sessions.len(),
                            has_next_cursor = nexus_response.next_cursor.is_some(),
                            "List sessions completed"
                        );

                        Ok(nexus_response)
                    })
                })
                .await
                .and_then(|r| r)
        }
    }

    fn set_config_option(
        &self,
        request: NexusSetConfigOptionRequest,
    ) -> impl Future<Output = AcpResult<NexusSetConfigOptionResponse>> + Send {
        let connection = self.connection.clone();
        let bridge = self.bridge.clone();
        let agent_id = self.agent_id.clone();

        async move {
            bridge
                .execute(sdk_op_charge("set_config_option"), move || {
                    let connection = connection.clone();

                    Box::pin(async move {
                        let sdk_req = sdk_set_config_option_request_from_nexus(request);

                        tracing::info!(
                            agent_id = %agent_id,
                            session_id = %sdk_req.session_id,
                            config_id = %sdk_req.config_id,
                            "Setting session config option"
                        );

                        let connection_handle = Self::get_connection_handle(&connection).await?;
                        let cancel = CancellationToken::new();
                        let cancel_watch = cancel.clone();
                        let connection_for_spawn = connection_handle.clone();
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        connection_handle
                            .spawn(async move {
                                tokio::select! {
                                    () = cancel_watch.cancelled() => {}
                                    res = async {
                                        connection_for_spawn
                                            .send_request_to(Agent, sdk_req)
                                            .block_task()
                                            .await
                                    } => {
                                        let _ = tx.send(res);
                                    }
                                }
                                Ok(())
                            })
                            .map_err(|e| crate::AcpError::sdk(&e))?;
                        let _sdk_cancel = SdkSpawnCancel(cancel);

                        let set_result = rx
                            .await
                            .map_err(|_| {
                                crate::AcpError::connection_failed(
                                    "Set config option response channel closed",
                                )
                            })?
                            .map_err(|e| crate::AcpError::sdk(&e))?;

                        let nexus_response = sdk_set_config_option_response_to_nexus(&set_result);

                        tracing::info!(
                            agent_id = %agent_id,
                            option_count = nexus_response.config_options.len(),
                            "Set config option completed"
                        );

                        Ok(nexus_response)
                    })
                })
                .await
                .and_then(|r| r)
        }
    }

    fn set_mode(
        &self,
        session_id: NexusSessionId,
        mode_id: String,
    ) -> impl Future<Output = AcpResult<()>> + Send {
        let connection = self.connection.clone();
        let bridge = self.bridge.clone();
        let agent_id = self.agent_id.clone();

        async move {
            bridge
                .execute(sdk_op_charge("load_session"), move || {
                    let connection = connection.clone();

                    Box::pin(async move {
                        let session_id_str = session_id.0.clone();

                        tracing::info!(
                            agent_id = %agent_id,
                            session_id = %session_id_str,
                            mode_id = %mode_id,
                            "Sending set_mode request to agent"
                        );

                        let sdk_req = SetSessionModeRequest::new(
                            SessionId::new(session_id_str.clone()),
                            SessionModeId::new(mode_id),
                        );

                        let connection_handle = Self::get_connection_handle(&connection).await?;
                        let cancel = CancellationToken::new();
                        let cancel_watch = cancel.clone();
                        let connection_for_spawn = connection_handle.clone();
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        connection_handle
                            .spawn(async move {
                                tokio::select! {
                                    () = cancel_watch.cancelled() => {}
                                    res = async {
                                        connection_for_spawn
                                            .send_request_to(Agent, sdk_req)
                                            .block_task()
                                            .await
                                    } => {
                                        let _ = tx.send(res);
                                    }
                                }
                                Ok(())
                            })
                            .map_err(|e| crate::AcpError::sdk(&e))?;
                        let _sdk_cancel = SdkSpawnCancel(cancel);

                        rx.await
                            .map_err(|_| {
                                crate::AcpError::connection_failed(
                                    "Set mode response channel closed",
                                )
                            })?
                            .map_err(|e| crate::AcpError::sdk(&e))?;

                        tracing::info!(
                            agent_id = %agent_id,
                            session_id = %session_id_str,
                            "Set mode completed"
                        );

                        Ok(())
                    })
                })
                .await
                .and_then(|r| r)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use agent_client_protocol::v1::schema::{Diff, Terminal, ToolCallUpdate, ToolCallUpdateFields};

    #[test]
    fn protocol_version_from_sdk() {
        let sdk_version = ProtocolVersion::V1;
        let nexus_version = nexus_protocol_version_from_sdk(sdk_version);
        assert_eq!(nexus_version.0, "1");
    }

    #[test]
    fn stop_reason_from_sdk() {
        use agent_client_protocol::v1::schema::StopReason;
        assert_eq!(
            nexus_stop_reason_from_sdk(StopReason::EndTurn),
            NexusStopReason::EndTurn
        );
        assert_eq!(
            nexus_stop_reason_from_sdk(StopReason::Cancelled),
            NexusStopReason::Cancelled
        );
        assert_eq!(
            nexus_stop_reason_from_sdk(StopReason::MaxTokens),
            NexusStopReason::MaxTokens
        );
        assert_eq!(
            nexus_stop_reason_from_sdk(StopReason::MaxTurnRequests),
            NexusStopReason::MaxTurnRequests
        );
        assert_eq!(
            nexus_stop_reason_from_sdk(StopReason::Refusal),
            NexusStopReason::Refusal
        );
    }

    #[test]
    fn agent_info_from_sdk() {
        let sdk_impl = Implementation::new("claude-code", "1.0.0");
        let nexus_info = nexus_agent_info_from_sdk(&sdk_impl);
        assert_eq!(nexus_info.name, "claude-code");
        assert_eq!(nexus_info.version, "1.0.0");
    }

    #[test]
    fn agent_capabilities_from_sdk() {
        let sdk_caps = AgentCapabilities::new().load_session(true);
        let nexus_caps = nexus_agent_capabilities_from_sdk(&sdk_caps);
        assert!(nexus_caps.load_session);

        let sdk_caps_false = AgentCapabilities::new().load_session(false);
        let nexus_caps_false = nexus_agent_capabilities_from_sdk(&sdk_caps_false);
        assert!(!nexus_caps_false.load_session);
    }

    #[test]
    fn auth_method_from_sdk_agent_variant() {
        let sdk_method = AuthMethod::Agent(
            agent_client_protocol::v1::schema::AuthMethodAgent::new("oauth", "OAuth 2.0")
                .description("Authenticate via OAuth"),
        );
        let nexus_method = nexus_auth_method_from_sdk(&sdk_method);
        assert_eq!(nexus_method.id, "oauth");
        assert_eq!(nexus_method.name, "OAuth 2.0");
        assert_eq!(
            nexus_method.description,
            Some("Authenticate via OAuth".to_string())
        );
    }

    #[test]
    fn auth_method_from_sdk_unknown_variant_fallback() {
        let sdk_method = AuthMethod::Agent(
            agent_client_protocol::v1::schema::AuthMethodAgent::new("test-id", "Test"),
        );
        let nexus_method = nexus_auth_method_from_sdk(&sdk_method);
        assert_eq!(nexus_method.id, "test-id");
        assert_eq!(nexus_method.name, "Test");
        assert!(nexus_method.description.is_none());
    }

    #[test]
    fn session_mode_state_from_sdk() {
        use agent_client_protocol::v1::schema::SessionMode;
        let sdk_state = SessionModeState::new(
            agent_client_protocol::v1::schema::SessionModeId::new("act"),
            vec![
                SessionMode::new(
                    agent_client_protocol::v1::schema::SessionModeId::new("act"),
                    "Act",
                ),
                SessionMode::new(
                    agent_client_protocol::v1::schema::SessionModeId::new("ask"),
                    "Ask",
                ),
            ],
        );
        let nexus_state = nexus_session_mode_state_from_sdk(&sdk_state);
        assert_eq!(nexus_state.current_mode_id, "act");
        assert_eq!(nexus_state.available_modes.len(), 2);
        assert_eq!(nexus_state.available_modes[0].id, "act");
        assert_eq!(nexus_state.available_modes[0].name, "Act");
    }

    #[test]
    fn initialize_response_from_sdk() {
        let sdk_resp = InitializeResponse::new(ProtocolVersion::V1);
        let nexus_resp = nexus_initialize_response_from_sdk(&sdk_resp);
        assert_eq!(nexus_resp.protocol_version.0, "1");
        assert!(!nexus_resp.agent_capabilities.load_session);
        assert!(nexus_resp.agent_info.is_none());
        assert_eq!(
            nexus_resp.auth_methods,
            [] as [nexus_contracts::local::acp::NexusAuthMethod; 0]
        );
    }

    #[test]
    fn initialize_request_to_sdk_does_not_advertise_unhandled_capabilities() {
        let nexus_req = NexusInitializeRequest::new();
        let sdk_req = sdk_initialize_request_from_nexus(nexus_req);
        assert_eq!(sdk_req.protocol_version, ProtocolVersion::V1);
        // No `fs/*` or `terminal/*` request handler is registered, so the
        // handshake must not invite agents to call those methods.
        assert!(!sdk_req.client_capabilities.fs.read_text_file);
        assert!(!sdk_req.client_capabilities.fs.write_text_file);
        assert!(!sdk_req.client_capabilities.terminal);
    }

    #[test]
    fn initialize_request_to_sdk_with_client_info() {
        let nexus_req = NexusInitializeRequest::new().client_info(NexusAgentInfo {
            name: "nexus42".to_string(),
            title: Some("Nexus CLI".to_string()),
            version: "0.1.0".to_string(),
        });
        let sdk_req = sdk_initialize_request_from_nexus(nexus_req);
        assert_eq!(
            sdk_req.client_info.as_ref().map(|i| i.name.as_str()),
            Some("nexus42")
        );
        assert_eq!(
            sdk_req.client_info.as_ref().map(|i| i.version.as_str()),
            Some("0.1.0")
        );
    }

    #[test]
    fn new_session_request_propagates_mcp_servers() {
        let nexus_req = NexusNewSessionRequest::new("/tmp/workspace").mcp_servers(vec![
            NexusMcpServer::Http(nexus_contracts::local::acp::NexusMcpServerHttp {
                name: "http-server".to_string(),
                url: "https://example.com/mcp".to_string(),
            }),
            NexusMcpServer::Sse(nexus_contracts::local::acp::NexusMcpServerSse {
                name: "sse-server".to_string(),
                url: "https://example.com/sse".to_string(),
            }),
            NexusMcpServer::Stdio(nexus_contracts::local::acp::NexusMcpServerStdio {
                name: "local-server".to_string(),
                command: std::path::PathBuf::from("/usr/bin/mcp-server"),
                args: vec!["serve".to_string()],
            }),
        ]);

        let sdk_req = sdk_new_session_request_from_nexus(nexus_req);
        assert_eq!(sdk_req.mcp_servers.len(), 3);

        match &sdk_req.mcp_servers[0] {
            McpServer::Http(h) => {
                assert_eq!(h.name, "http-server");
                assert_eq!(h.url, "https://example.com/mcp");
                assert_eq!(
                    h.headers,
                    [] as [agent_client_protocol::v1::schema::HttpHeader; 0]
                );
            }
            _ => panic!("Expected Http variant"),
        }

        match &sdk_req.mcp_servers[1] {
            McpServer::Sse(s) => {
                assert_eq!(s.name, "sse-server");
                assert_eq!(s.url, "https://example.com/sse");
            }
            _ => panic!("Expected Sse variant"),
        }

        match &sdk_req.mcp_servers[2] {
            McpServer::Stdio(s) => {
                assert_eq!(s.name, "local-server");
                assert_eq!(s.command, std::path::PathBuf::from("/usr/bin/mcp-server"));
                assert_eq!(s.args, vec!["serve".to_string()]);
            }
            _ => panic!("Expected Stdio variant"),
        }
    }

    #[test]
    fn new_session_request_empty_mcp_servers() {
        let nexus_req = NexusNewSessionRequest::new("/tmp/workspace");
        let sdk_req = sdk_new_session_request_from_nexus(nexus_req);
        assert_eq!(
            sdk_req.mcp_servers,
            [] as [agent_client_protocol::v1::schema::McpServer; 0]
        );
    }

    #[test]
    fn prompt_text_only_preserves_text() {
        let blocks = vec![NexusContentBlock::Text(
            nexus_contracts::local::acp::NexusTextContent {
                text: "Hello, agent!".to_string(),
            },
        )];
        assert_eq!(prompt_text_from_nexus(&blocks), "Hello, agent!");
    }

    #[test]
    fn prompt_text_joins_blocks_with_newline() {
        let blocks = vec![
            NexusContentBlock::Text(nexus_contracts::local::acp::NexusTextContent {
                text: "first".to_string(),
            }),
            NexusContentBlock::Text(nexus_contracts::local::acp::NexusTextContent {
                text: "second".to_string(),
            }),
        ];
        assert_eq!(prompt_text_from_nexus(&blocks), "first\nsecond");
    }

    #[test]
    fn prompt_text_renders_resource_link_without_name() {
        let blocks = vec![
            NexusContentBlock::Text(nexus_contracts::local::acp::NexusTextContent {
                text: "Look at this resource".to_string(),
            }),
            NexusContentBlock::ResourceLink(nexus_contracts::local::acp::NexusResourceLink {
                uri: "file:///path/to/file".to_string(),
                name: Some("my-file".to_string()),
            }),
        ];
        let text = prompt_text_from_nexus(&blocks);
        assert_eq!(text, "Look at this resource\nresource:file:///path/to/file");
        assert!(!text.contains("my-file"));
    }

    #[test]
    fn protocol_version_valid_string() {
        let version = NexusProtocolVersion::new("1");
        let sdk_version = sdk_protocol_version_from_nexus(&version);
        assert_eq!(sdk_version.to_string(), "1");
    }

    #[test]
    fn protocol_version_invalid_string_defaults_to_latest() {
        let version = NexusProtocolVersion::new("not-a-number");
        let sdk_version = sdk_protocol_version_from_nexus(&version);
        assert_eq!(sdk_version, ProtocolVersion::V1);
    }

    #[test]
    fn protocol_version_empty_string_defaults_to_latest() {
        let version = NexusProtocolVersion::new("");
        let sdk_version = sdk_protocol_version_from_nexus(&version);
        assert_eq!(sdk_version, ProtocolVersion::V1);
    }

    #[test]
    fn protocol_version_numeric_two_falls_back_to_stable_v1() {
        let version = NexusProtocolVersion::new("2");
        let sdk_version = sdk_protocol_version_from_nexus(&version);
        assert_eq!(sdk_version, ProtocolVersion::V1);
    }

    #[test]
    fn protocol_version_unknown_numeric_falls_back_to_stable_v1() {
        let version = NexusProtocolVersion::new("99");
        let sdk_version = sdk_protocol_version_from_nexus(&version);
        assert_eq!(sdk_version, ProtocolVersion::V1);
    }

    #[tokio::test]
    async fn adapter_new_creates_bridge() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        assert_eq!(adapter.agent_id(), "test-agent");
        assert_eq!(adapter.agent_path(), Path::new("/usr/bin/test-agent"));

        assert!(adapter.connection.read().await.is_none());
    }

    #[tokio::test]
    async fn adapter_initialize_without_connection_fails() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        let request = NexusInitializeRequest::new();

        let result = adapter.initialize(request).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn adapter_create_session_without_connection_fails() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        let request = NexusNewSessionRequest::new("/tmp/workspace");
        let result = adapter.create_session(request).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn adapter_prompt_without_connection_fails() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        let request = NexusPromptRequest::new(NexusSessionId::new("nonexistent"), vec![]);
        let result = adapter.prompt(request).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn adapter_cancel_without_connection_fails() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        let result = adapter.cancel(NexusSessionId::new("nonexistent")).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn adapter_prompt_nonexistent_session_fails() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        // We can't easily create a real ConnectionTo without a transport,
        // so just verify the error path when connection is None.
        {
            let _guard = adapter.connection.write().await;
        }

        let request = NexusPromptRequest::new(
            NexusSessionId::new("nonexistent-session"),
            vec![nexus_contracts::local::acp::NexusContentBlock::Text(
                nexus_contracts::local::acp::NexusTextContent {
                    text: "test".to_string(),
                },
            )],
        );
        let result = adapter.prompt(request).await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn adapter_list_sessions_without_connection_fails() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        let request = NexusListSessionsRequest::new();
        let result = adapter.list_sessions(request).await;
        assert!(result.is_err());
    }

    #[test]
    fn list_sessions_request_to_sdk_empty() {
        let nexus_req = NexusListSessionsRequest::new();
        let sdk_req = sdk_list_sessions_request_from_nexus(nexus_req);
        assert!(sdk_req.cwd.is_none());
        assert!(sdk_req.cursor.is_none());
    }

    #[test]
    fn list_sessions_request_to_sdk_with_filters() {
        let nexus_req = NexusListSessionsRequest::new()
            .cwd("/tmp/workspace")
            .cursor("next-page-token");
        let sdk_req = sdk_list_sessions_request_from_nexus(nexus_req);
        assert_eq!(sdk_req.cwd, Some(PathBuf::from("/tmp/workspace")));
        assert_eq!(sdk_req.cursor, Some("next-page-token".to_string()));
    }

    #[test]
    fn session_info_to_nexus_basic() {
        let sdk_info = SessionInfo::new(
            agent_client_protocol::v1::schema::SessionId::new("session-abc"),
            PathBuf::from("/home/user/project"),
        );
        let nexus_info = sdk_session_info_to_nexus(&sdk_info);
        assert_eq!(nexus_info.session_id.0, "session-abc");
        assert_eq!(nexus_info.cwd, PathBuf::from("/home/user/project"));
        assert!(nexus_info.title.is_none());
        assert!(nexus_info.updated_at.is_none());
    }

    #[test]
    fn session_info_to_nexus_with_optional_fields() {
        let sdk_info = SessionInfo::new(
            agent_client_protocol::v1::schema::SessionId::new("session-def"),
            PathBuf::from("/var/app"),
        )
        .title("Production Session")
        .updated_at("2026-04-21T10:00:00Z");
        let nexus_info = sdk_session_info_to_nexus(&sdk_info);
        assert_eq!(nexus_info.title, Some("Production Session".to_string()));
        assert_eq!(
            nexus_info.updated_at,
            Some("2026-04-21T10:00:00Z".to_string())
        );
    }

    #[test]
    fn list_sessions_response_to_nexus_empty() {
        let sdk_resp = ListSessionsResponse::new(vec![]);
        let nexus_resp = sdk_list_sessions_response_to_nexus(&sdk_resp);
        assert!(nexus_resp.sessions.is_empty());
        assert!(nexus_resp.next_cursor.is_none());
    }

    #[test]
    fn list_sessions_response_to_nexus_with_sessions() {
        let sdk_sessions = vec![
            SessionInfo::new(
                agent_client_protocol::v1::schema::SessionId::new("sess-1"),
                PathBuf::from("/tmp/a"),
            )
            .title("Session A"),
            SessionInfo::new(
                agent_client_protocol::v1::schema::SessionId::new("sess-2"),
                PathBuf::from("/tmp/b"),
            ),
        ];
        let sdk_resp = ListSessionsResponse::new(sdk_sessions).next_cursor("page-2");
        let nexus_resp = sdk_list_sessions_response_to_nexus(&sdk_resp);
        assert_eq!(nexus_resp.sessions.len(), 2);
        assert_eq!(nexus_resp.sessions[0].session_id.0, "sess-1");
        assert_eq!(nexus_resp.sessions[0].title, Some("Session A".to_string()));
        assert_eq!(nexus_resp.next_cursor, Some("page-2".to_string()));
    }

    #[test]
    fn set_config_option_request_to_sdk() {
        let nexus_req = NexusSetConfigOptionRequest::new(
            NexusSessionId::new("sess-1"),
            "model",
            "claude-3-opus",
        );
        let sdk_req = sdk_set_config_option_request_from_nexus(nexus_req);
        assert_eq!(sdk_req.session_id.to_string(), "sess-1");
        assert_eq!(sdk_req.config_id.to_string(), "model");
        assert_eq!(
            sdk_req.value.as_value_id().map(ToString::to_string),
            Some("claude-3-opus".to_string())
        );
    }

    #[test]
    fn config_option_category_to_nexus_all_variants() {
        use agent_client_protocol::v1::schema::SessionConfigOptionCategory;
        assert_eq!(
            sdk_config_option_category_to_nexus(&SessionConfigOptionCategory::Mode),
            NexusConfigOptionCategory::Mode
        );
        assert_eq!(
            sdk_config_option_category_to_nexus(&SessionConfigOptionCategory::Model),
            NexusConfigOptionCategory::Model
        );
        assert_eq!(
            sdk_config_option_category_to_nexus(&SessionConfigOptionCategory::ThoughtLevel),
            NexusConfigOptionCategory::ThoughtLevel
        );
        assert_eq!(
            sdk_config_option_category_to_nexus(&SessionConfigOptionCategory::Other(
                "custom".to_string()
            )),
            NexusConfigOptionCategory::Other("custom".to_string())
        );
    }

    #[test]
    fn config_select_option_to_nexus() {
        let sdk_opt = agent_client_protocol::v1::schema::SessionConfigSelectOption::new(
            "opt-1",
            "Option One",
        )
        .description("First option");
        let nexus_opt = sdk_config_select_option_to_nexus(&sdk_opt);
        assert_eq!(nexus_opt.value, "opt-1");
        assert_eq!(nexus_opt.name, "Option One");
        assert_eq!(nexus_opt.description, Some("First option".to_string()));
    }

    #[test]
    fn config_select_options_ungrouped_to_nexus() {
        let sdk_opts =
            agent_client_protocol::v1::schema::SessionConfigSelectOptions::Ungrouped(vec![
                agent_client_protocol::v1::schema::SessionConfigSelectOption::new("a", "A"),
            ]);
        let nexus_opts = sdk_config_select_options_to_nexus(&sdk_opts);
        match nexus_opts {
            NexusConfigSelectOptions::Ungrouped(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0].value, "a");
            }
            NexusConfigSelectOptions::Grouped(_) => panic!("Expected Ungrouped"),
        }
    }

    #[test]
    fn config_select_to_nexus() {
        let sdk_sel = agent_client_protocol::v1::schema::SessionConfigSelect::new(
            "claude-3-opus",
            vec![
                agent_client_protocol::v1::schema::SessionConfigSelectOption::new(
                    "claude-3-opus",
                    "Claude 3 Opus",
                ),
            ],
        );
        let nexus_sel = sdk_config_select_to_nexus(&sdk_sel);
        assert_eq!(nexus_sel.current_value, "claude-3-opus");
        match &nexus_sel.options {
            NexusConfigSelectOptions::Ungrouped(items) => {
                assert_eq!(items[0].value, "claude-3-opus");
            }
            NexusConfigSelectOptions::Grouped(_) => panic!("Expected Ungrouped"),
        }
    }

    #[test]
    fn config_option_to_nexus_select() {
        let sdk_opt = agent_client_protocol::v1::schema::SessionConfigOption::select(
            "model",
            "Model",
            "claude-3-opus",
            vec![
                agent_client_protocol::v1::schema::SessionConfigSelectOption::new(
                    "claude-3-opus",
                    "Claude 3 Opus",
                ),
            ],
        )
        .description("Select the model")
        .category(agent_client_protocol::v1::schema::SessionConfigOptionCategory::Model);
        let nexus_opt = sdk_config_option_to_nexus(&sdk_opt);
        assert_eq!(nexus_opt.id, "model");
        assert_eq!(nexus_opt.name, "Model");
        assert_eq!(nexus_opt.description, Some("Select the model".to_string()));
        assert_eq!(nexus_opt.category, Some(NexusConfigOptionCategory::Model));
    }

    #[test]
    fn set_config_option_response_to_nexus_empty() {
        let sdk_resp = SetSessionConfigOptionResponse::new(vec![]);
        let nexus_resp = sdk_set_config_option_response_to_nexus(&sdk_resp);
        assert_eq!(
            nexus_resp.config_options,
            [] as [nexus_contracts::local::acp::NexusConfigOption; 0]
        );
    }

    #[test]
    fn set_config_option_response_to_nexus_with_options() {
        let sdk_resp = SetSessionConfigOptionResponse::new(vec![
            agent_client_protocol::v1::schema::SessionConfigOption::select(
                "mode",
                "Mode",
                "act",
                vec![
                    agent_client_protocol::v1::schema::SessionConfigSelectOption::new("act", "Act"),
                    agent_client_protocol::v1::schema::SessionConfigSelectOption::new("ask", "Ask"),
                ],
            ),
        ]);
        let nexus_resp = sdk_set_config_option_response_to_nexus(&sdk_resp);
        assert_eq!(nexus_resp.config_options.len(), 1);
        assert_eq!(nexus_resp.config_options[0].id, "mode");
        assert_eq!(nexus_resp.config_options[0].name, "Mode");
    }

    #[tokio::test]
    async fn adapter_set_config_option_without_connection_fails() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        let request = NexusSetConfigOptionRequest::new(
            NexusSessionId::new("nonexistent"),
            "model",
            "claude-3-opus",
        );
        let result = adapter.set_config_option(request).await;
        assert!(result.is_err());
    }

    #[test]
    fn build_permission_response_approve_prefers_allow_once() {
        let options = vec![
            PermissionOption::new(
                agent_client_protocol::v1::schema::PermissionOptionId::new("opt-1"),
                "Allow Once",
                PermissionOptionKind::AllowOnce,
            ),
            PermissionOption::new(
                agent_client_protocol::v1::schema::PermissionOptionId::new("opt-2"),
                "Allow Always",
                PermissionOptionKind::AllowAlways,
            ),
        ];

        let (response, approved) =
            AcpSdkAdapter::build_permission_response(&options, AcpPermissionOutcome::Approve);

        match response.outcome {
            RequestPermissionOutcome::Selected(sel) => {
                assert_eq!(sel.option_id.to_string(), "opt-1");
            }
            _ => panic!("Expected Selected outcome"),
        }
        assert!(approved, "an AllowOnce selection is an effective approval");
    }

    #[test]
    fn build_permission_response_approve_without_allow_once_cancels() {
        let options = vec![PermissionOption::new(
            agent_client_protocol::v1::schema::PermissionOptionId::new("opt-1"),
            "Allow Always",
            PermissionOptionKind::AllowAlways,
        )];

        let (response, approved) =
            AcpSdkAdapter::build_permission_response(&options, AcpPermissionOutcome::Approve);

        assert!(
            matches!(response.outcome, RequestPermissionOutcome::Cancelled),
            "a persistent always-grant must never be selected for approval"
        );
        assert!(
            !approved,
            "a cancelled wire response is not an approval, even for an Approve decision"
        );
    }

    #[test]
    fn build_permission_response_deny_prefers_reject_once() {
        let options = vec![
            PermissionOption::new(
                agent_client_protocol::v1::schema::PermissionOptionId::new("opt-1"),
                "Reject Once",
                PermissionOptionKind::RejectOnce,
            ),
            PermissionOption::new(
                agent_client_protocol::v1::schema::PermissionOptionId::new("opt-2"),
                "Reject Always",
                PermissionOptionKind::RejectAlways,
            ),
        ];

        let (response, approved) =
            AcpSdkAdapter::build_permission_response(&options, AcpPermissionOutcome::Deny);

        match response.outcome {
            RequestPermissionOutcome::Selected(sel) => {
                assert_eq!(sel.option_id.to_string(), "opt-1");
            }
            _ => panic!("Expected Selected outcome"),
        }
        assert!(!approved, "a rejection selection is never an approval");
    }

    #[test]
    fn build_permission_response_no_matching_option_cancels() {
        let options = vec![PermissionOption::new(
            agent_client_protocol::v1::schema::PermissionOptionId::new("opt-1"),
            "Allow Once",
            PermissionOptionKind::AllowOnce,
        )];

        let (response, approved) =
            AcpSdkAdapter::build_permission_response(&options, AcpPermissionOutcome::Deny);

        assert!(matches!(
            response.outcome,
            RequestPermissionOutcome::Cancelled
        ));
        assert!(!approved);
    }

    #[test]
    fn acp_permission_outcome_equality() {
        assert_eq!(AcpPermissionOutcome::Approve, AcpPermissionOutcome::Approve);
        assert_eq!(AcpPermissionOutcome::Deny, AcpPermissionOutcome::Deny);
        assert_ne!(AcpPermissionOutcome::Approve, AcpPermissionOutcome::Deny);
    }

    #[test]
    fn acp_stream_update_permission_result_fields() {
        let update = AcpStreamUpdate::PermissionResult {
            session_id: "sess-1".to_string(),
            tool_name: "terminal.create".to_string(),
            approved: true,
        };

        match update {
            AcpStreamUpdate::PermissionResult {
                session_id,
                tool_name,
                approved,
            } => {
                assert_eq!(session_id, "sess-1");
                assert_eq!(tool_name, "terminal.create");
                assert!(approved);
            }
            _ => panic!("Expected PermissionResult variant"),
        }
    }

    #[test]
    fn acp_stream_update_thought_delta_fields() {
        let update = AcpStreamUpdate::ThoughtDelta {
            session_id: "sess-1".to_string(),
            text: "I should check the file first".to_string(),
        };

        match update {
            AcpStreamUpdate::ThoughtDelta { session_id, text } => {
                assert_eq!(session_id, "sess-1");
                assert_eq!(text, "I should check the file first");
            }
            _ => panic!("Expected ThoughtDelta variant"),
        }
    }

    #[test]
    fn acp_stream_update_tool_call_fields() {
        let update = AcpStreamUpdate::ToolCall {
            session_id: "sess-1".to_string(),
            tool_call_id: "tc-1".to_string(),
            tool_name: "file_read".to_string(),
        };

        match update {
            AcpStreamUpdate::ToolCall {
                session_id,
                tool_call_id,
                tool_name,
            } => {
                assert_eq!(session_id, "sess-1");
                assert_eq!(tool_call_id, "tc-1");
                assert_eq!(tool_name, "file_read");
            }
            _ => panic!("Expected ToolCall variant"),
        }
    }

    #[test]
    fn session_update_tool_call_update_uses_content_not_title() {
        let fields = ToolCallUpdateFields::new()
            .title("Read src/main.rs")
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::from("fn main() {}")]);
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("tc-1", fields));

        let updates = AcpSdkAdapter::session_update_to_acp_updates(update, "sess-1");

        match updates.as_slice() {
            [AcpStreamUpdate::ToolCallUpdate {
                session_id,
                tool_call_id,
                content,
            }] => {
                assert_eq!(session_id, "sess-1");
                assert_eq!(tool_call_id, "tc-1");
                assert_eq!(content, "fn main() {}");
            }
            other => panic!("Expected one ToolCallUpdate, got {other:?}"),
        }
    }

    #[test]
    fn session_update_tool_call_update_falls_back_to_status() {
        let fields = ToolCallUpdateFields::new().status(ToolCallStatus::Failed);
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("tc-2", fields));

        let updates = AcpSdkAdapter::session_update_to_acp_updates(update, "sess-1");

        match updates.as_slice() {
            [AcpStreamUpdate::ToolCallUpdate {
                tool_call_id,
                content,
                ..
            }] => {
                assert_eq!(tool_call_id, "tc-2");
                assert_eq!(content, "failed");
            }
            other => panic!("Expected one ToolCallUpdate, got {other:?}"),
        }
    }

    #[test]
    fn session_update_tool_call_update_renders_diff_content() {
        let fields = ToolCallUpdateFields::new()
            .title("Edit src/main.rs")
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::Diff(
                Diff::new("/repo/src/main.rs", "fn main() {}").old_text("fn old() {}"),
            )]);
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("tc-3", fields));

        let updates = AcpSdkAdapter::session_update_to_acp_updates(update, "sess-1");

        match updates.as_slice() {
            [AcpStreamUpdate::ToolCallUpdate { content, .. }] => {
                assert_eq!(
                    content,
                    "diff /repo/src/main.rs\n-fn old() {}\n+fn main() {}"
                );
            }
            other => panic!("Expected one ToolCallUpdate, got {other:?}"),
        }
    }

    #[test]
    fn session_update_tool_call_update_bounds_large_diff_content() {
        let old_text = format!("{}TAIL_OLD", "é".repeat(4000));
        let new_text = format!("{}TAIL_NEW", "漢".repeat(4000));
        let fields = ToolCallUpdateFields::new()
            .title("Edit big.rs")
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::Diff(
                Diff::new("/repo/big.rs", new_text).old_text(old_text),
            )]);
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("tc-big", fields));

        let updates = AcpSdkAdapter::session_update_to_acp_updates(update, "sess-1");

        match updates.as_slice() {
            [AcpStreamUpdate::ToolCallUpdate { content, .. }] => {
                let overhead =
                    "diff \n-\n+".chars().count() + 2 * TRUNCATION_MARKER.chars().count();
                let max_chars =
                    TOOL_CALL_DIFF_PATH_CHARS + 2 * TOOL_CALL_DIFF_SIDE_CHARS + overhead;
                assert!(
                    content.chars().count() <= max_chars,
                    "content not bounded: {} chars > {}",
                    content.chars().count(),
                    max_chars
                );
                assert!(content.contains(TRUNCATION_MARKER));
                assert_eq!(content.matches(TRUNCATION_MARKER).count(), 2);
                assert!(!content.contains("TAIL_OLD"));
                assert!(!content.contains("TAIL_NEW"));
                assert!(content.starts_with("diff /repo/big.rs\n-"));
            }
            other => panic!("Expected one ToolCallUpdate, got {other:?}"),
        }
    }

    #[test]
    fn session_update_tool_call_update_renders_terminal_content() {
        let fields = ToolCallUpdateFields::new()
            .title("Run tests")
            .status(ToolCallStatus::InProgress)
            .content(vec![ToolCallContent::Terminal(Terminal::new("term-1"))]);
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("tc-4", fields));

        let updates = AcpSdkAdapter::session_update_to_acp_updates(update, "sess-1");

        match updates.as_slice() {
            [AcpStreamUpdate::ToolCallUpdate { content, .. }] => {
                assert_eq!(content, "terminal:term-1");
            }
            other => panic!("Expected one ToolCallUpdate, got {other:?}"),
        }
    }

    #[test]
    fn session_update_tool_call_update_falls_back_to_title() {
        let fields = ToolCallUpdateFields::new()
            .title("Read src/main.rs")
            .status(ToolCallStatus::Completed);
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate::new("tc-5", fields));

        let updates = AcpSdkAdapter::session_update_to_acp_updates(update, "sess-1");

        match updates.as_slice() {
            [AcpStreamUpdate::ToolCallUpdate { content, .. }] => {
                assert_eq!(content, "Read src/main.rs");
            }
            other => panic!("Expected one ToolCallUpdate, got {other:?}"),
        }
    }

    #[test]
    fn acp_stream_update_plan_update_fields() {
        let update = AcpStreamUpdate::PlanUpdate {
            session_id: "sess-1".to_string(),
            content: "Step 1; Step 2".to_string(),
        };

        match update {
            AcpStreamUpdate::PlanUpdate {
                session_id,
                content,
            } => {
                assert_eq!(session_id, "sess-1");
                assert_eq!(content, "Step 1; Step 2");
            }
            _ => panic!("Expected PlanUpdate variant"),
        }
    }

    #[tokio::test]
    async fn permission_events_route_only_to_matching_session() {
        let session_a = "sess-a";
        let session_b = "sess-b";

        let (events_tx, _) = tokio::sync::broadcast::channel::<AcpStreamUpdate>(16);
        let (tx_a, mut rx_a) = tokio::sync::mpsc::channel(16);
        let (tx_b, mut rx_b) = tokio::sync::mpsc::channel(16);
        let (finish_a, finished_a) = tokio::sync::oneshot::channel::<()>();
        let (finish_b, finished_b) = tokio::sync::oneshot::channel::<()>();

        let forward_a = tokio::spawn(AcpSdkAdapter::forward_permission_events(
            events_tx.subscribe(),
            session_a.to_string(),
            tx_a,
            finished_a,
        ));
        let forward_b = tokio::spawn(AcpSdkAdapter::forward_permission_events(
            events_tx.subscribe(),
            session_b.to_string(),
            tx_b,
            finished_b,
        ));

        let permission = |session_id: &str, tool_name: &str| AcpStreamUpdate::PermissionResult {
            session_id: session_id.to_string(),
            tool_name: tool_name.to_string(),
            approved: true,
        };

        // Two events per session; each subscriber sees them in broadcast order.
        events_tx
            .send(permission(session_a, "tool-a1"))
            .expect("session a subscriber is alive");
        events_tx
            .send(permission(session_b, "tool-b1"))
            .expect("session b subscriber is alive");
        events_tx
            .send(permission(session_a, "tool-a2"))
            .expect("session a subscriber is alive");
        events_tx
            .send(permission(session_b, "tool-b2"))
            .expect("session b subscriber is alive");

        let expect_permission = |update: AcpStreamUpdate, session: &str, tool: &str| match update {
            AcpStreamUpdate::PermissionResult {
                session_id,
                tool_name,
                approved,
            } => {
                assert_eq!(session_id, session);
                assert_eq!(tool_name, tool);
                assert!(approved);
            }
            other => panic!("expected PermissionResult, got {other:?}"),
        };

        let update = rx_a.recv().await.expect("session a first event");
        expect_permission(update, session_a, "tool-a1");
        let update = rx_b.recv().await.expect("session b first event");
        expect_permission(update, session_b, "tool-b1");
        let update = rx_a.recv().await.expect("session a second event");
        expect_permission(update, session_a, "tool-a2");
        let update = rx_b.recv().await.expect("session b second event");
        expect_permission(update, session_b, "tool-b2");

        // Both forwarders processed every broadcast before delivering these;
        // a cross-session leak would already fail the identity assertions above.
        assert!(matches!(
            rx_a.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            rx_b.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));

        drop(finish_a);
        drop(finish_b);
        forward_a.await.expect("session a forwarding task");
        forward_b.await.expect("session b forwarding task");
    }

    /// Scripted stream source: yields queued events, then blocks forever.
    struct ScriptedSource {
        events: std::collections::VecDeque<StreamEvent>,
        reads: usize,
        terminal_reads: usize,
    }

    impl ScriptedSource {
        fn new(events: Vec<StreamEvent>) -> Self {
            Self {
                events: events.into(),
                reads: 0,
                terminal_reads: 0,
            }
        }
    }

    impl StreamEventSource for ScriptedSource {
        async fn next_event(&mut self) -> AcpResult<StreamEvent> {
            self.reads += 1;
            match self.events.pop_front() {
                Some(StreamEvent::Terminal(stop_reason)) => {
                    self.terminal_reads += 1;
                    Ok(StreamEvent::Terminal(stop_reason))
                }
                Some(StreamEvent::TerminalError(error)) => {
                    self.terminal_reads += 1;
                    Ok(StreamEvent::TerminalError(error))
                }
                Some(StreamEvent::Updates(updates)) => Ok(StreamEvent::Updates(updates)),
                None => std::future::pending().await,
            }
        }
    }

    /// What a source produces after its first read blocks.
    enum AfterBlock {
        Terminal(NexusStopReason),
        Fail(&'static str),
    }

    /// Blocks on the first read, then produces `after` on every later read.
    struct BlockOnceThen {
        after: AfterBlock,
        reads: usize,
        terminal_reads: usize,
    }

    impl StreamEventSource for BlockOnceThen {
        async fn next_event(&mut self) -> AcpResult<StreamEvent> {
            self.reads += 1;
            if self.reads == 1 {
                std::future::pending::<()>().await;
            }
            match &self.after {
                AfterBlock::Terminal(stop_reason) => {
                    self.terminal_reads += 1;
                    Ok(StreamEvent::Terminal(*stop_reason))
                }
                AfterBlock::Fail(message) => Err(AcpError::protocol(*message)),
            }
        }
    }

    /// Records the session ids whose turns the producer asked to cancel.
    #[derive(Default)]
    struct RecordingCanceller {
        cancelled: Vec<String>,
    }

    impl TurnCanceller for RecordingCanceller {
        // Justification: the trait method is async by contract; the recorder
        // has nothing to await.
        #[allow(clippy::unused_async_trait_impl)]
        async fn cancel_turn(&mut self, session_id: &str) -> AcpResult<()> {
            self.cancelled.push(session_id.to_string());
            Ok(())
        }
    }

    #[tokio::test]
    async fn stream_producer_cancels_and_drains_when_receiver_closes_while_blocked() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        let mut source = BlockOnceThen {
            after: AfterBlock::Terminal(NexusStopReason::Cancelled),
            reads: 0,
            terminal_reads: 0,
        };
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream(
                &mut source,
                &mut canceller,
                "session-1",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
            ),
        )
        .await
        .expect("producer must notice the closed receiver while blocked in next_event");

        assert!(result.is_ok());
        assert_eq!(canceller.cancelled, vec!["session-1".to_string()]);
        assert_eq!(
            source.terminal_reads, 1,
            "the cancelled turn's terminal response must be consumed before returning"
        );
        assert_eq!(source.reads, 2, "one blocked read, then one draining read");
        assert!(
            !terminal_sent.load(Ordering::Acquire),
            "a closed-receiver drain must not mark a terminal update as sent"
        );
    }

    #[tokio::test]
    async fn producer_signals_completion_without_consumer_polling() {
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let mut source = ScriptedSource::new(vec![StreamEvent::Terminal(NexusStopReason::EndTurn)]);
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_for_hook = Arc::clone(&seen);
        let signal = TerminationSignal::new(Some(Arc::new(move |reason| {
            seen_for_hook.lock().expect("signal log").push(reason);
        })));

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream_with_signal(
                &mut source,
                &mut canceller,
                "session-1",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
                &signal,
            ),
        )
        .await
        .expect("producer must return after the terminal even with an unpolled receiver");

        assert!(result.is_ok());
        assert_eq!(
            *seen.lock().expect("signal log"),
            vec![PromptTermination::Completed],
            "completion must be signalled from the producer, not consumer polling"
        );
    }

    #[tokio::test]
    async fn dropped_receiver_signals_revocation_before_draining() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        let mut source = BlockOnceThen {
            after: AfterBlock::Terminal(NexusStopReason::Cancelled),
            reads: 0,
            terminal_reads: 0,
        };
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_for_hook = Arc::clone(&seen);
        let signal = TerminationSignal::new(Some(Arc::new(move |reason| {
            seen_for_hook.lock().expect("signal log").push(reason);
        })));

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream_with_signal(
                &mut source,
                &mut canceller,
                "session-1",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
                &signal,
            ),
        )
        .await
        .expect("producer must notice the dropped receiver");

        assert!(result.is_ok());
        assert_eq!(
            *seen.lock().expect("signal log"),
            vec![PromptTermination::ReceiverDropped]
        );
    }

    #[tokio::test]
    async fn producer_signals_failure_on_terminal_error() {
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let mut source = ScriptedSource::new(vec![StreamEvent::TerminalError(AcpError::protocol(
            "prompt failed",
        ))]);
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_for_hook = Arc::clone(&seen);
        let signal = TerminationSignal::new(Some(Arc::new(move |reason| {
            seen_for_hook.lock().expect("signal log").push(reason);
        })));

        let result = AcpSdkAdapter::pump_stream_with_signal(
            &mut source,
            &mut canceller,
            "session-1",
            &tx,
            &terminal_sent,
            STREAM_CANCEL_DRAIN_TIMEOUT,
            &signal,
        )
        .await;

        assert!(result.is_err());
        assert_eq!(
            *seen.lock().expect("signal log"),
            vec![PromptTermination::Failed]
        );
    }

    #[tokio::test]
    async fn stream_producer_drains_after_update_send_fails() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        let mut source = ScriptedSource::new(vec![
            StreamEvent::Updates(vec![AcpStreamUpdate::TextDelta {
                session_id: "s".to_string(),
                text: "hello".to_string(),
            }]),
            StreamEvent::Terminal(NexusStopReason::Cancelled),
        ]);
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream(
                &mut source,
                &mut canceller,
                "s",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
            ),
        )
        .await
        .expect("producer must exit after the first failed send");

        assert!(result.is_ok());
        assert_eq!(canceller.cancelled, vec!["s".to_string()]);
        assert_eq!(
            source.terminal_reads, 1,
            "the cancelled turn's terminal response must be consumed"
        );
        assert_eq!(source.reads, 2, "no reads beyond the drain terminal");
        assert!(
            !terminal_sent.load(Ordering::Acquire),
            "a dropped receiver drain must not mark a terminal update as sent"
        );
    }

    #[tokio::test]
    async fn stream_producer_emits_single_terminal_and_does_not_cancel() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut source = ScriptedSource::new(vec![StreamEvent::Terminal(NexusStopReason::EndTurn)]);
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream(
                &mut source,
                &mut canceller,
                "session-2",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
            ),
        )
        .await
        .expect("producer must return after the terminal event");

        assert!(result.is_ok());
        assert!(
            canceller.cancelled.is_empty(),
            "a normal terminal response must not cancel the turn"
        );
        assert_eq!(source.terminal_reads, 1);
        assert_eq!(source.reads, 1, "no draining after a normal terminal");
        assert!(
            terminal_sent.load(Ordering::Acquire),
            "a delivered Stopped must mark the terminal update as sent"
        );

        let update = rx.recv().await.expect("terminal update");
        assert!(matches!(
            update,
            AcpStreamUpdate::Stopped { session_id, stop_reason }
                if session_id == "session-2" && stop_reason == NexusStopReason::EndTurn
        ));
        drop(tx);
        assert!(
            rx.recv().await.is_none(),
            "channel must close after the single terminal update"
        );
    }

    #[tokio::test]
    async fn stream_producer_stops_when_terminal_send_fails() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        let mut source = ScriptedSource::new(vec![StreamEvent::Terminal(NexusStopReason::EndTurn)]);
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream(
                &mut source,
                &mut canceller,
                "s",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
            ),
        )
        .await
        .expect("producer must exit after the terminal send fails");

        assert!(result.is_ok());
        assert_eq!(
            source.terminal_reads, 1,
            "terminal event must be consumed once"
        );
        assert_eq!(source.reads, 1);
        assert!(
            canceller.cancelled.is_empty(),
            "a finished turn must not be cancelled when only the terminal send fails"
        );
        assert!(
            !terminal_sent.load(Ordering::Acquire),
            "a failed Stopped send must not mark a terminal update as sent"
        );
    }

    #[tokio::test]
    async fn stream_producer_surfaces_drain_timeout_for_closed_receiver() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        let mut source = ScriptedSource::new(Vec::new());
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream(
                &mut source,
                &mut canceller,
                "session-timeout",
                &tx,
                &terminal_sent,
                std::time::Duration::from_millis(50),
            ),
        )
        .await
        .expect("the bounded drain must end the producer well before the outer timeout");

        assert_eq!(canceller.cancelled, vec!["session-timeout".to_string()]);
        match result {
            Err(PumpError::ClosedReceiver(AcpError::Timeout { .. })) => {}
            other => panic!("expected a closed-receiver drain timeout, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn stream_producer_surfaces_drain_error_for_closed_receiver() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        let mut source = BlockOnceThen {
            after: AfterBlock::Fail("session stream closed"),
            reads: 0,
            terminal_reads: 0,
        };
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream(
                &mut source,
                &mut canceller,
                "session-error",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
            ),
        )
        .await
        .expect("a drain read error must end the producer promptly");

        assert_eq!(canceller.cancelled, vec!["session-error".to_string()]);
        match result {
            Err(PumpError::ClosedReceiver(AcpError::Protocol { message })) => {
                assert!(message.contains("session stream closed"));
            }
            other => panic!("expected a closed-receiver drain error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn drain_before_prompt_consumes_marked_turn_and_clears_mark() {
        let mut source = ScriptedSource::new(vec![
            StreamEvent::Updates(vec![AcpStreamUpdate::TextDelta {
                session_id: "session-marked".to_string(),
                text: "stale".to_string(),
            }]),
            StreamEvent::Terminal(NexusStopReason::Cancelled),
        ]);
        let mut needs_drain =
            std::collections::HashMap::from([("session-marked".to_string(), 0_u8)]);

        let result = AcpSdkAdapter::drain_before_prompt(
            &mut source,
            &mut needs_drain,
            "session-marked",
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;

        assert!(result.is_ok());
        assert_eq!(
            source.terminal_reads, 1,
            "the marked session's stale terminal must be consumed"
        );
        assert!(
            needs_drain.is_empty(),
            "a successful pre-prompt drain must clear the mark"
        );
    }

    #[tokio::test]
    async fn drain_before_prompt_keeps_mark_and_retries_after_timeout() {
        let mut source = BlockOnceThen {
            after: AfterBlock::Terminal(NexusStopReason::Cancelled),
            reads: 0,
            terminal_reads: 0,
        };
        let mut needs_drain =
            std::collections::HashMap::from([("session-retry".to_string(), 0_u8)]);

        let first = AcpSdkAdapter::drain_before_prompt(
            &mut source,
            &mut needs_drain,
            "session-retry",
            std::time::Duration::from_millis(50),
        )
        .await;
        assert!(
            matches!(first, Err(AcpError::Timeout { .. })),
            "the first deferred drain must time out, got {first:?}"
        );
        assert_eq!(
            needs_drain.get("session-retry"),
            Some(&1),
            "a failed drain must keep the mark and count the attempt"
        );

        let second = AcpSdkAdapter::drain_before_prompt(
            &mut source,
            &mut needs_drain,
            "session-retry",
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;
        assert!(second.is_ok(), "the retry must consume the queued terminal");
        assert_eq!(source.terminal_reads, 1);
        assert!(
            needs_drain.is_empty(),
            "a successful retry must clear the mark"
        );
    }

    #[tokio::test]
    async fn drain_before_prompt_is_noop_when_unmarked() {
        let mut source =
            ScriptedSource::new(vec![StreamEvent::Terminal(NexusStopReason::Cancelled)]);
        let mut needs_drain = std::collections::HashMap::new();

        let result = AcpSdkAdapter::drain_before_prompt(
            &mut source,
            &mut needs_drain,
            "session-fresh",
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;

        assert!(result.is_ok());
        assert_eq!(source.reads, 0, "unmarked sessions must not be drained");
        assert_eq!(source.terminal_reads, 0);
        assert!(needs_drain.is_empty());
    }

    #[tokio::test]
    async fn drain_consumes_terminal_error() {
        let mut source = ScriptedSource::new(vec![
            StreamEvent::Updates(vec![AcpStreamUpdate::TextDelta {
                session_id: "session-error-turn".to_string(),
                text: "partial".to_string(),
            }]),
            StreamEvent::TerminalError(AcpError::protocol("agent rejected prompt")),
        ]);

        let result = AcpSdkAdapter::drain_until_terminal(&mut source).await;

        assert!(
            result.is_ok(),
            "a terminal prompt error ends the turn and must be consumed"
        );
        assert_eq!(source.terminal_reads, 1);
    }

    #[tokio::test]
    async fn drain_before_prompt_clears_mark_on_terminal_error() {
        let mut source = ScriptedSource::new(vec![StreamEvent::TerminalError(AcpError::protocol(
            "agent rejected prompt",
        ))]);
        let mut needs_drain =
            std::collections::HashMap::from([("session-error-turn".to_string(), 0_u8)]);

        let drained = AcpSdkAdapter::drain_before_prompt(
            &mut source,
            &mut needs_drain,
            "session-error-turn",
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;
        assert!(drained.is_ok());
        assert_eq!(source.terminal_reads, 1);
        assert!(
            needs_drain.is_empty(),
            "a terminal error must clear the deferred-drain mark"
        );

        let reads_after_drain = source.reads;
        let next = AcpSdkAdapter::drain_before_prompt(
            &mut source,
            &mut needs_drain,
            "session-error-turn",
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;
        assert!(next.is_ok(), "the next prompt may proceed");
        assert_eq!(
            source.reads, reads_after_drain,
            "the next prompt must not drain the cleared session again"
        );
    }

    #[tokio::test]
    async fn stream_producer_surfaces_prompt_error_as_source_error() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut source = ScriptedSource::new(vec![StreamEvent::TerminalError(AcpError::protocol(
            "agent rejected prompt",
        ))]);
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = AcpSdkAdapter::pump_stream(
            &mut source,
            &mut canceller,
            "session-prompt-error",
            &tx,
            &terminal_sent,
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await;

        match result {
            Err(PumpError::Source(AcpError::Protocol { message })) => {
                assert!(message.contains("agent rejected prompt"));
            }
            other => panic!("expected a source prompt error, got {other:?}"),
        }
        assert!(
            canceller.cancelled.is_empty(),
            "a terminal prompt error ends the turn and must not cancel"
        );
        assert_eq!(source.terminal_reads, 1);
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn drain_before_prompt_exhausts_bounded_attempts() {
        let mut source = ScriptedSource::new(Vec::new());
        let mut needs_drain =
            std::collections::HashMap::from([("session-stuck".to_string(), 0_u8)]);
        let short_timeout = std::time::Duration::from_millis(20);

        for attempt in 1..MAX_DEFERRED_DRAIN_ATTEMPTS {
            let result = AcpSdkAdapter::drain_before_prompt(
                &mut source,
                &mut needs_drain,
                "session-stuck",
                short_timeout,
            )
            .await;
            assert!(
                matches!(result, Err(AcpError::Timeout { .. })),
                "attempt {attempt} must return the original drain error"
            );
            assert_eq!(needs_drain.get("session-stuck"), Some(&attempt));
        }

        let final_result = AcpSdkAdapter::drain_before_prompt(
            &mut source,
            &mut needs_drain,
            "session-stuck",
            short_timeout,
        )
        .await;
        match final_result {
            Err(AcpError::Protocol { message }) => {
                assert!(message.contains("became unusable"));
                assert!(message.contains("a new session is required"));
                assert!(
                    message.contains("draining the previous turn before the next prompt"),
                    "the exhaustion error must preserve the underlying drain cause: {message}"
                );
            }
            other => panic!("expected the bounded-attempt protocol error, got {other:?}"),
        }
        assert_eq!(
            needs_drain.get("session-stuck"),
            Some(&MAX_DEFERRED_DRAIN_ATTEMPTS)
        );
    }

    #[tokio::test]
    async fn stream_producer_treats_empty_updates_with_closed_receiver_as_closed() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        drop(rx);
        let mut events: Vec<StreamEvent> =
            (0..5).map(|_| StreamEvent::Updates(Vec::new())).collect();
        events.push(StreamEvent::Terminal(NexusStopReason::Cancelled));
        let mut source = ScriptedSource::new(events);
        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            AcpSdkAdapter::pump_stream(
                &mut source,
                &mut canceller,
                "session-empty",
                &tx,
                &terminal_sent,
                STREAM_CANCEL_DRAIN_TIMEOUT,
            ),
        )
        .await
        .expect("a closed receiver must stop an endless empty-update stream");

        assert!(result.is_ok());
        assert_eq!(
            canceller.cancelled,
            vec!["session-empty".to_string()],
            "exactly one cancel for the closed receiver"
        );
        assert_eq!(
            source.terminal_reads, 1,
            "the cancelled turn must still be drained"
        );
    }

    #[test]
    fn session_lookup_error_distinguishes_tombstoned_from_unknown() {
        let unusable = std::collections::HashSet::from(["session-dead".to_string()]);

        let tombstoned = AcpSdkAdapter::session_lookup_error(&unusable, "session-dead");
        let unknown = AcpSdkAdapter::session_lookup_error(&unusable, "session-never-existed");

        match &tombstoned {
            AcpError::Protocol { message } => {
                assert!(message.contains("became unusable"));
                assert!(message.contains("a new session is required"));
            }
            other => panic!("expected a protocol error, got {other:?}"),
        }
        match &unknown {
            AcpError::Protocol { message } => {
                assert!(message
                    .contains("No active session found for session_id: session-never-existed"));
            }
            other => panic!("expected a protocol error, got {other:?}"),
        }
        assert_ne!(
            format!("{tombstoned:?}"),
            format!("{unknown:?}"),
            "tombstoned and unknown ids must surface different errors"
        );
    }

    /// Stream source that yields scripted events, then errors once exhausted.
    struct ScriptedStream {
        events: std::collections::VecDeque<StreamEvent>,
    }

    impl StreamEventSource for ScriptedStream {
        // Scripted events resolve immediately; this test source never awaits.
        #[allow(clippy::unused_async_trait_impl)]
        async fn next_event(&mut self) -> AcpResult<StreamEvent> {
            self.events
                .pop_front()
                .ok_or_else(|| crate::AcpError::protocol("scripted stream exhausted"))
        }
    }

    #[tokio::test]
    async fn stream_pump_emits_exactly_one_stopped_on_success() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let mut source = ScriptedStream {
            events: [
                StreamEvent::Updates(vec![AcpStreamUpdate::TextDelta {
                    session_id: "s".to_string(),
                    text: "hello".to_string(),
                }]),
                StreamEvent::Terminal(NexusStopReason::EndTurn),
            ]
            .into_iter()
            .collect(),
        };

        let mut canceller = RecordingCanceller::default();
        let terminal_sent = AtomicBool::new(false);
        AcpSdkAdapter::pump_stream(
            &mut source,
            &mut canceller,
            "s",
            &tx,
            &terminal_sent,
            STREAM_CANCEL_DRAIN_TIMEOUT,
        )
        .await
        .expect("a terminal event must end the pump without error");
        assert!(
            canceller.cancelled.is_empty(),
            "a normal terminal must not cancel the turn"
        );
        assert!(
            terminal_sent.load(Ordering::Acquire),
            "a delivered Stopped must mark the terminal update as sent"
        );
        drop(tx);

        let mut stopped = 0;
        while let Some(update) = rx.recv().await {
            match update {
                AcpStreamUpdate::Stopped { stop_reason, .. } => {
                    assert_eq!(stop_reason, NexusStopReason::EndTurn);
                    stopped += 1;
                }
                AcpStreamUpdate::Failed { .. } => {
                    panic!("successful stream must not emit Failed");
                }
                _ => {}
            }
        }

        assert_eq!(stopped, 1, "success must end with exactly one Stopped");
    }

    #[tokio::test]
    async fn stream_prompt_without_connection_emits_exactly_one_failed() {
        let adapter = AcpSdkAdapter::new(
            "test-agent",
            PathBuf::from("/usr/bin/test-agent"),
            LocalSetBridge::new(),
        );

        let mut rx = adapter
            .stream_prompt(
                NexusPromptRequest::new(NexusSessionId::new("nonexistent-session"), vec![]),
                None,
            )
            .await
            .expect("stream_prompt returns its receiver before the producer runs");

        let mut failed = 0;
        loop {
            let received = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                .await
                .expect("failure stream must close instead of stalling");
            let Some(update) = received else { break };
            match update {
                AcpStreamUpdate::Failed {
                    session_id,
                    error_category,
                    error_message,
                } => {
                    assert_eq!(session_id, "nonexistent-session");
                    assert!(
                        !error_category.is_empty(),
                        "failure terminal must carry an error category"
                    );
                    assert!(
                        error_message.contains("Connection not established"),
                        "unexpected failure message: {error_message}"
                    );
                    failed += 1;
                }
                other => panic!("failure stream emitted a non-terminal update: {other:?}"),
            }
        }

        assert_eq!(failed, 1, "failure must end with exactly one Failed");
    }

    #[tokio::test]
    async fn failure_terminal_is_suppressed_after_stopped() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let terminal_sent = AtomicBool::new(true);

        AcpSdkAdapter::send_failed_unless_terminal(
            &tx,
            &terminal_sent,
            "session-done".to_string(),
            "bridge failed after Stopped".to_string(),
        )
        .await;
        drop(tx);

        assert!(
            rx.recv().await.is_none(),
            "a late bridge failure must not add Failed after Stopped"
        );
    }

    #[tokio::test]
    async fn failure_terminal_is_emitted_before_stopped() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let terminal_sent = AtomicBool::new(false);

        AcpSdkAdapter::send_failed_unless_terminal(
            &tx,
            &terminal_sent,
            "session-failed".to_string(),
            "producer failed".to_string(),
        )
        .await;
        drop(tx);

        match rx.recv().await.expect("one Failed terminal update") {
            AcpStreamUpdate::Failed {
                session_id,
                error_category,
                error_message,
            } => {
                assert_eq!(session_id, "session-failed");
                assert!(
                    !error_category.is_empty(),
                    "failure terminal must carry an error category"
                );
                assert_eq!(error_message, "producer failed");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        assert!(
            rx.recv().await.is_none(),
            "the failure must be the single terminal update"
        );
    }
}
