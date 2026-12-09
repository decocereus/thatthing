//! Streamable HTTP MCP endpoint (`POST/GET/DELETE /mcp`).
//!
//! Authentication is strictly `Authorization: Bearer <token>` (query-string `?token=` is
//! deliberately unsupported so secrets never leak into URLs, shell history, or proxy logs).

use crate::state::{DaemonState, is_loopback_host_header};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use engram_core::load_or_init_config;
use engram_mcp::McpServer;
use engram_protocol::{DaemonEventKind, EngramConfig};
use futures_util::stream;
use serde::Deserialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Deserialize, Default)]
pub(crate) struct McpQuery {
    /// Names the agent behind this endpoint for read telemetry (`?agent=claude-code`).
    agent: Option<String>,
}

pub(crate) const MAX_MCP_SESSIONS: usize = 256;

struct McpSessionEntry {
    agent: String,
    last_seen: u64,
    /// Closing or setting `true` ends any `GET /mcp` SSE streams attached to this session.
    cancel: watch::Sender<bool>,
}

/// Bounded LRU session map for Streamable HTTP MCP (`Mcp-Session-Id -> entry`).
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

pub fn effective_mcp_token(cfg: &EngramConfig) -> Option<String> {
    std::env::var("ENGRAM_MCP_TOKEN")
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

fn check_mcp_http_auth(vault_root: &Path, headers: &HeaderMap) -> Result<(), StatusCode> {
    let (_, cfg) =
        load_or_init_config(vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let Some(secret) = effective_mcp_token(&cfg) {
        let provided = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| {
                s.strip_prefix("Bearer ")
                    .or_else(|| s.strip_prefix("bearer "))
            });
        let ok = provided.is_some_and(|p| constant_time_eq(p.as_bytes(), secret.as_bytes()));
        if !ok {
            return Err(StatusCode::UNAUTHORIZED);
        }
    } else if !is_loopback_host_header(headers) {
        // Without a bearer token, `/mcp` is local-only: fail closed on foreign/missing `Host`.
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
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
                .get("x-engram-agent")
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
) -> Result<Response, StatusCode> {
    check_mcp_http_auth(&st.vault_root, &headers)?;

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
            .ok_or(StatusCode::NOT_FOUND)?;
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
    if let Some(agent) = effective_agent {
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
) -> Result<Response, StatusCode> {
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
            .ok_or(StatusCode::NOT_FOUND)?;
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
        return Err(StatusCode::METHOD_NOT_ALLOWED);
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
) -> Result<StatusCode, StatusCode> {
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
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::NO_CONTENT)
}
