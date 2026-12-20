use crate::state::{DaemonState, is_loopback_host_header};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::stream;
use serde::Deserialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use thatthing_core::{
    REMOTE_CLIENT_HEADER, SHARED_REMOTE_CLIENT, VaultPaths, load_or_init_config,
    record_remote_client, remote_client_for_token,
};
use thatthing_mcp::McpServer;
use thatthing_protocol::{DaemonEventKind, ThatThingConfig};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Deserialize, Default)]
pub(crate) struct McpQuery {
    agent: Option<String>,
}

pub(crate) const MAX_MCP_SESSIONS: usize = 256;

struct McpSessionEntry {
    agent: String,
    last_seen: u64,
    cancel: watch::Sender<bool>,
}

#[derive(Default)]
pub(crate) struct McpSessions {
    entries: HashMap<String, McpSessionEntry>,
    seq: u64,
}

impl McpSessions {
    pub(crate) fn insert(&mut self, id: String, agent: String) {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        if self.entries.len() >= MAX_MCP_SESSIONS
            && !self.entries.contains_key(&id)
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_seen)
                .map(|(k, _)| k.clone())
            && let Some(evicted) = self.entries.remove(&oldest)
        {
            let _ = evicted.cancel.send(true);
        }
        let (cancel, _) = watch::channel(false);
        self.entries.insert(
            id,
            McpSessionEntry {
                agent,
                last_seen: seq,
                cancel,
            },
        );
    }

    pub(crate) fn touch(&mut self, id: &str) -> Option<(String, watch::Receiver<bool>)> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let entry = self.entries.get_mut(id)?;
        entry.last_seen = seq;
        Some((entry.agent.clone(), entry.cancel.subscribe()))
    }

    pub(crate) fn remove(&mut self, id: &str) -> bool {
        if let Some(entry) = self.entries.remove(id) {
            let _ = entry.cancel.send(true);
            true
        } else {
            false
        }
    }
}

pub fn effective_mcp_token(cfg: &ThatThingConfig) -> Option<String> {
    std::env::var("THATTHING_MCP_TOKEN")
        .ok()
        .or_else(|| cfg.mcp_http_token.clone())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= (x ^ y) as usize;
    }
    diff == 0
}

/// Who is calling `/mcp`, as far as their token proves it.
#[derive(Debug, Default)]
struct Caller {
    /// Client name, when the request came through the tunnel.
    remote: Option<String>,
    /// Set only by a named token. It picks the permission profile.
    profile: Option<String>,
}

fn check_mcp_http_auth(vault_root: &Path, headers: &HeaderMap) -> Result<Caller, Response> {
    let (paths, cfg) = load_or_init_config(vault_root)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| {
            s.strip_prefix("Bearer ")
                .or_else(|| s.strip_prefix("bearer "))
        });
    let remote = headers
        .get(REMOTE_CLIENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // A damaged client list must not lock out the other tokens.
    let named = provided.and_then(|token| {
        remote_client_for_token(&paths, token).unwrap_or_else(|e| {
            tracing::warn!("could not check named remote tokens: {e:#}");
            None
        })
    });
    if named.is_some() {
        return Ok(Caller {
            remote: named.clone(),
            profile: named,
        });
    }
    // The tunnel accepted a named token that has just been revoked.
    if remote.as_deref().is_some_and(|r| r != SHARED_REMOTE_CLIENT) {
        return Err(unauthorized(true));
    }
    if let Some(secret) = effective_mcp_token(&cfg) {
        let ok = provided.is_some_and(|p| constant_time_eq(p.as_bytes(), secret.as_bytes()));
        if !ok {
            return Err(unauthorized(provided.is_some()));
        }
    } else if !is_loopback_host_header(headers) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    Ok(Caller {
        remote,
        profile: None,
    })
}

fn unauthorized(token_sent: bool) -> Response {
    let (challenge, code, message) = if token_sent {
        (
            "Bearer error=\"invalid_token\"",
            "invalid_token",
            "The bearer token is not valid.",
        )
    } else {
        (
            "Bearer",
            "missing_token",
            "Send an Authorization: Bearer header. Run `thing mcp-token` to see the token.",
        )
    };
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, challenge)],
        Json(serde_json::json!({ "error": code, "message": message })),
    )
        .into_response()
}

fn payload_has_initialize(payload: &serde_json::Value) -> bool {
    let is_init = |v: &serde_json::Value| {
        v.get("method").and_then(|m| m.as_str()) == Some("initialize")
            && v.get("id").is_some_and(|id| !id.is_null())
    };
    match payload {
        serde_json::Value::Array(items) => items.iter().any(is_init),
        other => is_init(other),
    }
}

fn extract_initialize_client_name(payload: &serde_json::Value) -> Option<String> {
    let from_obj = |v: &serde_json::Value| -> Option<String> {
        if v.get("method").and_then(|m| m.as_str()) != Some("initialize") {
            return None;
        }
        let raw = v
            .pointer("/params/clientInfo/name")
            .and_then(|n| n.as_str())?;
        let cleaned: String = raw.trim().chars().take(64).collect();
        let cleaned = cleaned.trim().to_string();
        (!cleaned.is_empty()).then_some(cleaned)
    };
    match payload {
        serde_json::Value::Array(items) => items.iter().find_map(from_obj),
        other => from_obj(other),
    }
}

fn mcp_http_agent(headers: &HeaderMap, query: &McpQuery) -> Option<String> {
    query
        .agent
        .clone()
        .or_else(|| {
            headers
                .get("x-thatthing-agent")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        })
        .filter(|a| !a.trim().is_empty())
}

pub(crate) async fn mcp_http_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Response, Response> {
    let caller = check_mcp_http_auth(&st.vault_root, &headers)?;

    let incoming_sid = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let is_init = payload_has_initialize(&payload);
    let explicit_agent = mcp_http_agent(&headers, &query);
    let init_client = extract_initialize_client_name(&payload);

    let (response_sid, effective_agent) = if is_init {
        let sid = Uuid::new_v4().to_string();
        let agent = explicit_agent
            .or(init_client)
            .unwrap_or_else(|| "mcp".to_string());
        st.mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(sid.clone(), agent.clone());
        (Some(sid), Some(agent))
    } else if let Some(sid) = incoming_sid {
        let (remembered, _) = st
            .mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .touch(&sid)
            .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
        (Some(sid), explicit_agent.or(Some(remembered)))
    } else {
        (None, explicit_agent.or(init_client))
    };

    let (read_ev, space_ev, profile_ev) = (st.events.clone(), st.events.clone(), st.events.clone());
    let mut server = McpServer::new(st.vault_root.clone())
        .with_store(st.store.clone())
        .with_semantic(st.semantic())
        .with_read_observer(Arc::new(move |capture_id: &str, agent: &str| {
            read_ev.emit_agent_read(capture_id, agent);
        }))
        .with_space_observer(Arc::new(move || {
            space_ev.emit(DaemonEventKind::SpacesChanged, None);
        }))
        .with_profile_observer(Arc::new(move || {
            profile_ev.emit(DaemonEventKind::ProfileChanged, None);
        }));
    if let Some(home) = st.harness_home_override() {
        server = server.with_harness_home(home.clone());
    }
    if let Some(name) = &caller.remote {
        let paths = VaultPaths::from_root(&st.vault_root);
        if let Err(e) = record_remote_client(&paths, name, effective_agent.as_deref()) {
            tracing::warn!("could not record the visit from remote client {name}: {e:#}");
        }
        server = server.with_remote_client(name);
    }
    if let Some(app) = &effective_agent {
        server = server.with_client_app(app);
    }
    if let Some(profile) = &caller.profile {
        // A named token proves who is calling, so its name replaces whatever the client says it is.
        server = server
            .with_launch_profile(profile)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
            .with_agent_name(profile);
    } else if let Some(agent) = effective_agent {
        server = server.with_agent_name(&agent);
    }

    let mut resp = match server.handle_value(payload).await {
        Some(reply) => Json(reply).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    };
    if let Some(sid) = response_sid
        && let Ok(val) = HeaderValue::from_str(&sid)
    {
        resp.headers_mut().insert("Mcp-Session-Id", val);
    }
    Ok(resp)
}

pub(crate) async fn mcp_http_get(
    State(st): State<DaemonState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    check_mcp_http_auth(&st.vault_root, &headers)?;
    let session_cancel = if let Some(sid) = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (_, cancel) = st
            .mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .touch(sid)
            .ok_or_else(|| StatusCode::NOT_FOUND.into_response())?;
        Some(cancel)
    } else {
        None
    };
    let accepts_sse = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(false);
    if !accepts_sse {
        return Err(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let shutdown = st.shutdown.subscribe();
    let stream = stream::unfold(
        (session_cancel, shutdown),
        |(mut session_cancel, mut shutdown)| async move {
            if *shutdown.borrow() {
                return None::<(Result<Event, Infallible>, _)>;
            }
            match session_cancel.as_mut() {
                Some(cancel) => {
                    if *cancel.borrow() {
                        return None;
                    }
                    tokio::select! {
                        _ = shutdown.changed() => None,
                        _ = cancel.changed() => None,
                    }
                }
                None => {
                    let _ = shutdown.changed().await;
                    None
                }
            }
        },
    );
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

pub(crate) async fn mcp_http_delete(
    State(st): State<DaemonState>,
    headers: HeaderMap,
) -> Result<StatusCode, Response> {
    check_mcp_http_auth(&st.vault_root, &headers)?;
    if let Some(sid) = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !st
            .mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(sid)
    {
        return Err(StatusCode::NOT_FOUND.into_response());
    }
    Ok(StatusCode::NO_CONTENT)
}
