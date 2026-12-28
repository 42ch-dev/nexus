//! Real `hostQuery` dispatch over the ONE attached core Host authority, merged
//! with the structured JS-provider state so a JS-provider session/operation is
//! queryable with exactly the generated response shape.
//!
//! The native rows are **core-authorized**: they come from `HostHandle::query`,
//! so they carry the Actor pair (live or tombstoned) and the authority's owner
//! scoping. Native keeps no second registry of Actor authority — its own state
//! holds the provider-only JS view, which is merged after the native rows and
//! paged after the merge.

use nexus_contracts::core_host_query::{CoreHostQueryFormat, CoreHostQueryQuery};
use nexus_contracts::core_host_query_response::{
    CoreHostQueryResponse, CoreHostQueryResponseHealth, NexusAgentHostOperationResponse,
    NexusAgentHostSessionListResponse, NexusAgentHostSessionResponse, NexusPaginationInfo,
};
use nexus_contracts::CoreHostQuery;
use nexus_core::host::operation_status_wire;
use nexus_core::host::types::{HostOperationId, HostSessionId};
use nexus_core::{CoreError, HostHandle, Principal};
use uuid::Uuid;

use super::core_error;
use super::env_state::{EnvState, JsSessionRecord};

/// The page the authority is asked for while draining its native rows. The
/// merged page is what the caller's own `limit` applies to, so the drain walks
/// the authority in full rather than truncating the native side.
const NATIVE_ROW_PAGE: u64 = 250;

/// Wire shape for a JS-provider session. JS adapter ids are arbitrary strings,
/// so the wire keeps them exactly as the adapter reported them.
fn js_session_wire(record: &JsSessionRecord) -> NexusAgentHostSessionResponse {
    NexusAgentHostSessionResponse {
        session_id: record.session_id.clone(),
        provider_id: record.provider_id.clone(),
        state: if record.active_operation_id.is_some() {
            "Busy".to_string()
        } else {
            "Ready".to_string()
        },
        active_op_id: record.active_operation_id.clone(),
        model: None,
        actor_ref: None,
        viewpoint: None,
    }
}

/// A host rejection that means "not found" is what get_session/get_operation
/// report after both branches miss. Every other error propagates.
fn not_found(reason: &str) -> String {
    core_error::open_reason_not_found(reason)
}

/// Where a `get_session` id can live.
#[derive(Debug)]
enum SessionIdOwner<'a> {
    /// A UUID: the authority owns UUID session ids, so its rows are drained.
    Native(&'a str),
    /// A live JS-provider id: adapter ids are arbitrary opaque strings.
    Js(JsSessionRecord),
}

/// Resolve a `get_session` id before any native drain.
///
/// A parseable UUID takes the native authority path first: it drains the native
/// authority, with the JS view as the fallback once the native rows miss, and an
/// absent UUID is a missing session. A non-UUID id is provider-only: it is
/// looked up in the live JS registry first, so a live opaque id stays queryable;
/// an id whose session closed here and is still in the retained closed set is a
/// real absence (`not_found`); and only an id this environment never closed — or
/// closed before the retention bound evicted it — is malformed (`invalid_input`).
///
/// Both JS facts are read in one snapshot so a close landing between them cannot
/// produce a mixed answer.
fn session_id_owner<'a>(
    state: &EnvState,
    raw: Option<&'a str>,
) -> Result<SessionIdOwner<'a>, String> {
    let raw = raw
        .ok_or_else(|| core_error::open_reason_invalid_input("get_session requires session_id"))?;
    if Uuid::parse_str(raw).is_ok() {
        return Ok(SessionIdOwner::Native(raw));
    }
    let Some((live, closed)) = state.with_js_state(|s| (s.session(raw).cloned(), s.is_closed(raw)))
    else {
        return Err(core_error::open_reason_invalid_input("invalid session_id"));
    };
    if let Some(record) = live {
        return Ok(SessionIdOwner::Js(record));
    }
    if closed {
        return Err(not_found("session not found"));
    }
    Err(core_error::open_reason_invalid_input("invalid session_id"))
}

/// Refuse a raw provider id that this authority owns as an Actor id.
///
/// `providerCall`/`nextProviderEvents` are the lower-level provider-only lane;
/// technical contract §4 forbids that lane from serving a core-indexed or
/// tombstoned Actor id, so a native consumer (or an HTTP caller switched to
/// another endpoint) cannot bypass the core's admission, terminal and control
/// ownership. The check is the authority's own index — native keeps no second
/// registry — and it is a pure read.
///
/// An id the core never indexed is NOT refused: provider-only session and
/// operation ids are arbitrary strings, so they are compared as strings and
/// never UUID-parsed into a false positive, and their semantics stay exactly as
/// they were.
///
/// # Errors
///
/// Returns `forbidden` naming the Actor id when the id is indexed (live) or
/// retired (tombstoned). Without an attached authority there is no Actor index
/// to protect and nothing is refused — the provider-port lookup behind the
/// caller reports its own unavailability.
pub fn deny_actor_provider_ids(
    state: &EnvState,
    session_id: Option<&str>,
    operation_id: Option<&str>,
) -> Result<(), CoreError> {
    let Some(authority) = state.host_authority() else {
        return Ok(());
    };
    if let Some(raw) = session_id {
        if let Ok(uuid) = Uuid::parse_str(raw) {
            if authority.owns_actor_session(&HostSessionId(uuid)) {
                return Err(forbidden_actor_id("session", raw));
            }
        }
    }
    if let Some(raw) = operation_id {
        if let Ok(uuid) = Uuid::parse_str(raw) {
            if authority.owns_actor_operation(&HostOperationId(uuid)) {
                return Err(forbidden_actor_id("operation", raw));
            }
        }
    }
    Ok(())
}

/// One refusal shape for both raw entry points: the LANE is the reason (the id
/// did nothing wrong here), so the caller is told to use the Actor Host methods
/// rather than retry the provider-only path.
fn forbidden_actor_id(kind: &str, raw: &str) -> CoreError {
    CoreError::Forbidden {
        resource: format!("actor {kind} {raw} on the provider-only lane"),
    }
}

/// Deterministic merged session list: native (authority) entries share one sort
/// key with the JS entries and keep precedence on a raw session_id collision, so
/// pagination/order/not-found semantics are identical for both.
fn merge_session_wires(
    native: Vec<NexusAgentHostSessionResponse>,
    js: &[JsSessionRecord],
) -> Vec<NexusAgentHostSessionResponse> {
    let mut items = native;
    for record in js {
        if items.iter().any(|i| i.session_id == record.session_id) {
            continue;
        }
        items.push(js_session_wire(record));
    }
    items.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    items
}

fn js_sessions_snapshot(state: &EnvState) -> Vec<JsSessionRecord> {
    state
        .with_js_state(|s| s.sessions().cloned().collect::<Vec<_>>())
        .unwrap_or_default()
}

/// The attached authority and the active principal the native query paths are
/// scoped to.
///
/// `hostQuery` carries no principal handle (its signature is unchanged), and the
/// native surface has exactly one open selection — so the principal is the one
/// that open verified. Every path that calls the authority passes it, and the
/// authority re-verifies it there, which is what keeps a cached TS value from
/// bypassing the check; a request served entirely from the JS view (an opaque
/// `get_session` id) never calls `HostHandle::query`.
///
/// Both slots are released together by the open/close lifetime, so either one
/// missing is the SAME classified absence (`host_not_started`), never an
/// unprotected `invalid_input` a consumer has to tell apart by message.
async fn query_scope(state: &EnvState) -> Result<(std::sync::Arc<HostHandle>, Principal), String> {
    let authority = state
        .host_authority()
        .ok_or_else(core_error::open_reason_host_not_started)?;
    let core = state
        .journal_core()
        .ok_or_else(core_error::open_reason_host_not_started)?;
    let principal = core
        .active_principal()
        .await
        .map_err(core_error::open_reason_from_domain)?;
    Ok((authority, principal))
}

fn list_request(cursor: Option<String>) -> CoreHostQuery {
    CoreHostQuery {
        cursor,
        format: None,
        limit: std::num::NonZeroU64::new(NATIVE_ROW_PAGE),
        operation_id: None,
        query: CoreHostQueryQuery::ListSessions,
        session_id: None,
    }
}

fn single_request(query: CoreHostQueryQuery) -> CoreHostQuery {
    CoreHostQuery {
        cursor: None,
        format: None,
        limit: None,
        operation_id: None,
        query,
        session_id: None,
    }
}

/// Owner-scoped native session rows from the ONE core authority — Actor pair and
/// tombstone included — drained past `cursor`.
///
/// The authority pages its rows; the merge pages the union, so every page the
/// authority reports is drained here before the JS view joins it.
async fn native_session_rows(
    authority: &HostHandle,
    principal: &Principal,
    cursor: Option<String>,
) -> Result<Vec<NexusAgentHostSessionResponse>, String> {
    let mut rows: Vec<NexusAgentHostSessionResponse> = Vec::new();
    let mut next = cursor;
    loop {
        let response = authority
            .query(principal, list_request(next.clone()))
            .await
            .map_err(core_error::open_reason_from_domain)?;
        let list = response
            .sessions
            .ok_or_else(core_error::open_reason_internal)?;
        rows.extend(list.items);
        if !list.pagination.has_more {
            return Ok(rows);
        }
        match list.pagination.next_cursor {
            Some(cursor) => next = Some(cursor),
            None => return Ok(rows),
        }
    }
}

pub async fn dispatch_host_query(
    state: &EnvState,
    request: CoreHostQuery,
) -> Result<CoreHostQueryResponse, String> {
    let (authority, principal) = query_scope(state).await?;
    match request.query {
        CoreHostQueryQuery::Health => {
            let response = authority
                .query(&principal, single_request(CoreHostQueryQuery::Health))
                .await
                .map_err(core_error::open_reason_from_domain)?;
            let health = response
                .health
                .ok_or_else(core_error::open_reason_internal)?;
            let native = native_session_rows(&authority, &principal, None).await?;
            let js = js_sessions_snapshot(state);
            let unique_js: Vec<&JsSessionRecord> = js
                .iter()
                .filter(|s| !native.iter().any(|row| row.session_id == s.session_id))
                .collect();
            let js_sessions =
                u64::try_from(unique_js.len()).map_err(|_| core_error::open_reason_internal())?;
            let js_active_ops = u64::try_from(
                unique_js
                    .iter()
                    .filter(|s| s.active_operation_id.is_some())
                    .count(),
            )
            .map_err(|_| core_error::open_reason_internal())?;
            Ok(CoreHostQueryResponse {
                health: Some(CoreHostQueryResponseHealth {
                    running: health.running || !js.is_empty(),
                    active_sessions: health.active_sessions + js_sessions,
                    active_operations: health.active_operations + js_active_ops,
                }),
                catalog: None,
                sessions: None,
                session: None,
                operation: None,
                scan: None,
            })
        }
        CoreHostQueryQuery::Catalog => {
            let format = request.format.unwrap_or(CoreHostQueryFormat::Catalog);
            let mut native_request = single_request(CoreHostQueryQuery::Catalog);
            native_request.format = Some(format);
            let response = authority
                .query(&principal, native_request)
                .await
                .map_err(core_error::open_reason_from_domain)?;
            Ok(CoreHostQueryResponse {
                catalog: response.catalog,
                scan: response.scan,
                health: None,
                sessions: None,
                session: None,
                operation: None,
            })
        }
        CoreHostQueryQuery::ListSessions => {
            let native =
                native_session_rows(&authority, &principal, request.cursor.clone()).await?;
            let js = js_sessions_snapshot(state);
            let items_all = merge_session_wires(native, &js);
            let limit = request
                .limit
                .map_or(50, std::num::NonZero::get)
                .clamp(1, NATIVE_ROW_PAGE);
            let limit_us = usize::try_from(limit).unwrap_or(250);
            let items: Vec<NexusAgentHostSessionResponse> = items_all
                .into_iter()
                .skip_while(|s| {
                    request
                        .cursor
                        .as_ref()
                        .is_some_and(|cursor| s.session_id.as_str() <= cursor.as_str())
                })
                .take(limit_us)
                .collect();
            let next_cursor = if items.len() == limit_us {
                items.last().map(|i| i.session_id.clone())
            } else {
                None
            };
            Ok(CoreHostQueryResponse {
                sessions: Some(NexusAgentHostSessionListResponse {
                    items,
                    pagination: NexusPaginationInfo {
                        limit: i64::try_from(limit)
                            .map_err(|_| core_error::open_reason_internal())?,
                        has_more: next_cursor.is_some(),
                        next_cursor,
                    },
                }),
                health: None,
                catalog: None,
                session: None,
                operation: None,
                scan: None,
            })
        }
        CoreHostQueryQuery::GetSession => {
            let raw = match session_id_owner(state, request.session_id.as_deref())? {
                SessionIdOwner::Js(record) => {
                    return Ok(CoreHostQueryResponse {
                        session: Some(js_session_wire(&record)),
                        health: None,
                        catalog: None,
                        sessions: None,
                        operation: None,
                        scan: None,
                    });
                }
                SessionIdOwner::Native(raw) => raw,
            };
            let native = native_session_rows(&authority, &principal, None).await?;
            if let Some(row) = native.into_iter().find(|row| row.session_id == raw) {
                return Ok(CoreHostQueryResponse {
                    session: Some(row),
                    health: None,
                    catalog: None,
                    sessions: None,
                    operation: None,
                    scan: None,
                });
            }
            let js = state.with_js_state(|s| s.session(raw).cloned()).flatten();
            if let Some(record) = js {
                return Ok(CoreHostQueryResponse {
                    session: Some(js_session_wire(&record)),
                    health: None,
                    catalog: None,
                    sessions: None,
                    operation: None,
                    scan: None,
                });
            }
            Err(not_found("session not found"))
        }
        CoreHostQueryQuery::GetOperation => {
            let raw = request.operation_id.as_deref().ok_or_else(|| {
                core_error::open_reason_invalid_input("get_operation requires operation_id")
            })?;
            if let Ok(uuid) = Uuid::parse_str(raw) {
                let op_id = HostOperationId(uuid);
                let native = native_session_rows(&authority, &principal, None).await?;
                if native
                    .iter()
                    .any(|row| row.active_op_id.as_deref() == Some(raw))
                {
                    let sessions = authority
                        .runtime()
                        .list_sessions()
                        .await
                        .map_err(core_error::open_reason_from_host)?;
                    if let Some(session) = sessions
                        .iter()
                        .find(|s| s.state.active_op_id() == Some(&op_id))
                    {
                        return Ok(CoreHostQueryResponse {
                            operation: Some(NexusAgentHostOperationResponse {
                                operation_id: op_id.to_string(),
                                session_id: session.id.to_string(),
                                status: operation_status_wire(&session.state, &op_id).to_string(),
                                capture: None,
                            }),
                            health: None,
                            catalog: None,
                            sessions: None,
                            session: None,
                            scan: None,
                        });
                    }
                }
            }
            if let Some(op) = state.with_js_state(|s| s.operation(raw)).flatten() {
                return Ok(CoreHostQueryResponse {
                    operation: Some(NexusAgentHostOperationResponse {
                        operation_id: op.operation_id,
                        session_id: op.session_id,
                        status: op.status.wire().to_string(),
                        capture: None,
                    }),
                    health: None,
                    catalog: None,
                    sessions: None,
                    session: None,
                    scan: None,
                });
            }
            if let Some(core) = state.journal_core() {
                if let Ok(Some((operation_id, session_id, _provider_id, status))) =
                    core.provider_operation_row_internal(raw).await
                {
                    return Ok(CoreHostQueryResponse {
                        operation: Some(NexusAgentHostOperationResponse {
                            operation_id,
                            session_id,
                            status,
                            capture: None,
                        }),
                        health: None,
                        catalog: None,
                        sessions: None,
                        session: None,
                        scan: None,
                    });
                }
            }
            Err(not_found("operation not found"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_state::JS_MAX_CLOSED_SESSIONS;
    use nexus_contracts::{ProviderCall, ProviderEventBatch, ProviderReply};
    use nexus_provider_ports::{ProviderPort, ProviderResult};
    use serde_json::Value;

    /// The consumer-visible rejection: code, message and HTTP status exactly as
    /// `get_session` serializes them.
    fn wire(reason: &str) -> (String, String, Option<i64>) {
        let parsed: Value = serde_json::from_str(reason).expect("rejection is wire JSON");
        (
            parsed["code"].as_str().unwrap_or_default().to_string(),
            parsed["message"].as_str().unwrap_or_default().to_string(),
            parsed["http_status"].as_i64(),
        )
    }

    #[test]
    fn get_session_without_id_is_invalid_input() {
        let state = EnvState::new();
        let reason = session_id_owner(&state, None).unwrap_err();
        assert_eq!(
            wire(&reason),
            (
                "invalid_input".to_string(),
                "get_session requires session_id".to_string(),
                Some(400)
            )
        );
    }

    #[test]
    fn malformed_unknown_session_id_is_invalid_input_not_not_found() {
        let state = EnvState::new();
        let reason = session_id_owner(&state, Some("not-a-uuid")).unwrap_err();
        assert_eq!(
            wire(&reason),
            (
                "invalid_input".to_string(),
                "invalid session_id".to_string(),
                Some(400)
            ),
            "a malformed id is a caller bug, never a 404"
        );
    }

    /// BUG-01: an opaque provider id whose session closed here is a real
    /// absence, not a malformed caller value.
    #[test]
    fn closed_opaque_session_id_is_not_found_not_invalid_input() {
        let state = EnvState::new();
        state.record_js_session("sess-closed".to_string(), "mock-acp".to_string());
        state.forget_js_session("sess-closed");
        let reason = session_id_owner(&state, Some("sess-closed")).unwrap_err();
        assert_eq!(
            wire(&reason),
            (
                "not_found".to_string(),
                "session not found".to_string(),
                Some(404)
            ),
            "a closed session id must read as absent, never as invalid input"
        );
    }

    /// A provider port the query boundary never calls: `get_session` for a JS
    /// id is answered from the structured state, so reaching this is a bug.
    struct IdlePort;

    #[async_trait::async_trait]
    impl ProviderPort for IdlePort {
        async fn call(&self, _request: ProviderCall) -> ProviderResult<ProviderReply> {
            unreachable!("the query boundary never calls the provider port")
        }

        async fn next(
            &self,
            _operation_id: String,
            _max_events: u32,
            _max_bytes: u32,
        ) -> ProviderResult<ProviderEventBatch> {
            unreachable!("the query boundary never calls the provider port")
        }
    }

    /// The minimum `dispatch_host_query` needs: an open core that yields the
    /// active principal, and an attached Host authority. The manager is not
    /// started and no provider work runs — the JS-view `get_session` path never
    /// calls either one.
    async fn env_with_query_scope() -> (tempfile::TempDir, std::sync::Arc<EnvState>) {
        use nexus_core::{CoreAccess, CoreOpenOptions, CoreService};

        let tmp = tempfile::tempdir().expect("tempdir");
        let user_home = tmp.path().to_path_buf();
        let nexus_home = nexus_home_layout::nexus_root_from_home(&user_home);
        std::fs::create_dir_all(nexus_home_layout::operational_workspace_dir(
            &user_home,
            "creator-query",
            "default",
        ))
        .expect("workspace dir");
        std::fs::write(
            nexus_home.join("config.toml"),
            "active_creator_id = \"creator-query\"\n\
             [active_workspace_slug_by_creator]\n\
             \"creator-query\" = \"default\"",
        )
        .expect("config");
        let core = std::sync::Arc::new(
            CoreService::open(CoreOpenOptions {
                user_home,
                access: CoreAccess::EngineOwner,
            })
            .await
            .expect("core open"),
        );
        let port: std::sync::Arc<dyn ProviderPort> = std::sync::Arc::new(IdlePort);
        let authority = core
            .attach_host(
                nexus_core::host::host_runtime(
                    tmp.path(),
                    nexus_core::host::types::AgentHostConfig::default(),
                ),
                port,
            )
            .expect("attach host authority");
        let state = std::sync::Arc::new(EnvState::new());
        state.core.lock().expect("core mutex").replace(core);
        state
            .host
            .lock()
            .expect("host mutex")
            .replace(std::sync::Arc::new(authority));
        (tmp, state)
    }

    fn get_session(session_id: &str) -> CoreHostQuery {
        CoreHostQuery {
            cursor: None,
            format: None,
            limit: None,
            operation_id: None,
            query: CoreHostQueryQuery::GetSession,
            session_id: Some(session_id.to_string()),
        }
    }

    /// A live opaque id is served by the product query boundary with exactly the
    /// fields the JS provider reported — not merely routed to the JS view.
    #[tokio::test]
    async fn get_session_serves_a_live_opaque_js_session() {
        let (_tmp, state) = env_with_query_scope().await;
        state.record_js_session("sess-opaque".to_string(), "mock-acp".to_string());
        state.record_js_session_operation("sess-opaque", "op-1".to_string());

        let response = dispatch_host_query(&state, get_session("sess-opaque"))
            .await
            .expect("a live opaque id must be served");
        let session = response.session.expect("session payload");
        assert_eq!(session.session_id, "sess-opaque");
        assert_eq!(session.provider_id, "mock-acp");
        assert_eq!(session.state, "Busy");
        assert_eq!(session.active_op_id.as_deref(), Some("op-1"));
        assert!(
            session.actor_ref.is_none(),
            "a JS row carries no Actor pair"
        );
    }

    #[tokio::test]
    async fn get_session_absent_uuid_keeps_the_native_authority_path() {
        let (_tmp, state) = env_with_query_scope().await;
        let id = "00000000-0000-4000-8000-000000000001";

        let error = dispatch_host_query(&state, get_session(id))
            .await
            .expect_err("an absent uuid must be not found");
        assert_eq!(
            wire(&error),
            (
                "not_found".to_string(),
                "session not found".to_string(),
                Some(404)
            )
        );
    }

    /// BUG-01 at the product boundary: the same call for the id once its session
    /// closed reports the sanitized absence, and an id this environment never
    /// closed stays a caller error.
    #[tokio::test]
    async fn get_session_reports_closed_and_never_closed_ids() {
        let (_tmp, state) = env_with_query_scope().await;
        state.record_js_session("sess-closed".to_string(), "mock-acp".to_string());
        state.forget_js_session("sess-closed");

        let closed = dispatch_host_query(&state, get_session("sess-closed"))
            .await
            .expect_err("a closed session is absent");
        assert_eq!(
            wire(&closed),
            (
                "not_found".to_string(),
                "session not found".to_string(),
                Some(404)
            )
        );

        let unknown = dispatch_host_query(&state, get_session("not-a-uuid"))
            .await
            .expect_err("a never-closed id is malformed");
        assert_eq!(
            wire(&unknown),
            (
                "invalid_input".to_string(),
                "invalid session_id".to_string(),
                Some(400)
            )
        );
    }

    /// A session that stayed active through any amount of later launch and
    /// close churn is still a known absence the moment it closes: a live id
    /// never occupies a retention slot.
    #[test]
    fn just_closed_session_id_survives_launch_churn() {
        let state = EnvState::new();
        state.record_js_session("sess-late".to_string(), "mock-acp".to_string());
        for i in 0..(JS_MAX_CLOSED_SESSIONS * 2) {
            let id = format!("churn-{i}");
            state.record_js_session(id.clone(), "mock-acp".to_string());
            state.forget_js_session(&id);
        }
        state.forget_js_session("sess-late");
        assert_eq!(
            wire(&session_id_owner(&state, Some("sess-late")).unwrap_err()),
            (
                "not_found".to_string(),
                "session not found".to_string(),
                Some(404)
            ),
            "a just-closed id must not degrade to invalid input"
        );
    }

    /// The retention bound is consumer-visible: an id evicted from the closed
    /// FIFO is indistinguishable from one never closed here.
    #[test]
    fn closed_id_fifo_bound_is_observable_at_the_resolver() {
        let state = EnvState::new();
        for i in 0..=JS_MAX_CLOSED_SESSIONS {
            let id = format!("sess-{i}");
            state.record_js_session(id.clone(), "mock-acp".to_string());
            state.forget_js_session(&id);
        }
        let newest = format!("sess-{JS_MAX_CLOSED_SESSIONS}");
        assert_eq!(
            wire(&session_id_owner(&state, Some(&newest)).unwrap_err()),
            (
                "not_found".to_string(),
                "session not found".to_string(),
                Some(404)
            ),
            "the newest closed id is still a known absence"
        );
        assert_eq!(
            wire(&session_id_owner(&state, Some("sess-0")).unwrap_err()),
            (
                "invalid_input".to_string(),
                "invalid session_id".to_string(),
                Some(400)
            ),
            "the oldest id is evicted at the bound"
        );
    }
}
