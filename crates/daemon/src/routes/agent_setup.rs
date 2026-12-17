//! Agent setup for onboarding: the rules block in each app's global instructions, the
//! Claude Code session-start hook, and a feed of recent MCP tool calls.

use crate::state::{ApiError, ApiResult, DaemonState};
use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use thatthing_core::{
    claude_hook_command, claude_hook_status, install_claude_hook, install_rules,
    parse_rules_harnesses, remove_claude_hook, remove_rules, rules_status,
};
use thatthing_mcp::audit::{self, AuditEntry, AuditQuery};
use thatthing_protocol::{
    AgentActivityCapture, AgentActivityItem, AgentActivityResponse, HarnessId, HookStatus,
    RulesChangeRequest, RulesStatus,
};

const DEFAULT_ACTIVITY: usize = 20;
const MAX_ACTIVITY: usize = 200;

pub(crate) async fn api_rules_status(State(st): State<DaemonState>) -> ApiResult<RulesStatus> {
    Ok(Json(rules_status(&st.harness_home()?)))
}

fn rules_request(body: &Bytes) -> Result<Vec<HarnessId>, ApiError> {
    let req: RulesChangeRequest = if body.iter().all(u8::is_ascii_whitespace) {
        RulesChangeRequest::default()
    } else {
        serde_json::from_slice(body)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid body: {e}")))?
    };
    parse_rules_harnesses(&req.harnesses)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))
}

/// `POST /api/agents/rules/install`. An empty or missing list means every installed app
/// with a rules file.
pub(crate) async fn api_rules_install(
    State(st): State<DaemonState>,
    body: Bytes,
) -> ApiResult<RulesStatus> {
    let harnesses = rules_request(&body)?;
    Ok(Json(install_rules(&st.harness_home()?, &harnesses)))
}

pub(crate) async fn api_rules_remove(
    State(st): State<DaemonState>,
    body: Bytes,
) -> ApiResult<RulesStatus> {
    let harnesses = rules_request(&body)?;
    Ok(Json(remove_rules(&st.harness_home()?, &harnesses)))
}

fn hook_command(st: &DaemonState) -> Result<String, ApiError> {
    let bin = std::env::current_exe()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(claude_hook_command(
        &bin.to_string_lossy(),
        &st.store.paths().root.to_string_lossy(),
    ))
}

pub(crate) async fn api_hook_status(State(st): State<DaemonState>) -> ApiResult<HookStatus> {
    Ok(Json(claude_hook_status(
        &st.harness_home()?,
        &hook_command(&st)?,
    )))
}

/// Install and remove report a settings file they could not change in `error` with a
/// 200, so the app can show it next to the switch.
fn hook_change(
    st: &DaemonState,
    change: fn(&std::path::Path, &str) -> anyhow::Result<HookStatus>,
) -> ApiResult<HookStatus> {
    let home = st.harness_home()?;
    let command = hook_command(st)?;
    Ok(Json(change(&home, &command).unwrap_or_else(|e| {
        HookStatus {
            error: Some(format!("{e:#}")),
            ..claude_hook_status(&home, &command)
        }
    })))
}

pub(crate) async fn api_hook_install(State(st): State<DaemonState>) -> ApiResult<HookStatus> {
    hook_change(&st, install_claude_hook)
}

pub(crate) async fn api_hook_remove(State(st): State<DaemonState>) -> ApiResult<HookStatus> {
    hook_change(&st, remove_claude_hook)
}

#[derive(Deserialize)]
pub(crate) struct ActivityParams {
    since: Option<String>,
    limit: Option<usize>,
}

fn client_name(entry: &AuditEntry) -> String {
    // `thing connect` launches each app with its own slug as the profile, which names the
    // app better than its MCP client name (Codex calls itself "codex-mcp-client").
    let profile = HarnessId::parse(&entry.profile);
    if !matches!(profile, HarnessId::Custom(_)) {
        return profile.display_name().to_string();
    }
    match entry.client.as_deref().map(str::trim) {
        // "mcp" is the placeholder for clients that never named themselves.
        Some(c) if !c.is_empty() && c != "mcp" => match HarnessId::parse(c) {
            // Known slugs such as Claude Code's "claude-code" read better as the app's name.
            HarnessId::Custom(_) => c.to_string(),
            known => known.display_name().to_string(),
        },
        _ => HarnessId::parse(&entry.profile).display_name().to_string(),
    }
}

/// `GET /api/agents/activity?since=&limit=`: recent MCP tool calls, newest first, with
/// the saves each one touched. Saves deleted since are left out.
pub(crate) async fn api_agent_activity(
    State(st): State<DaemonState>,
    Query(p): Query<ActivityParams>,
) -> ApiResult<AgentActivityResponse> {
    let since = match p.since.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            DateTime::parse_from_rfc3339(raw)
                .map_err(|_| {
                    ApiError::new(StatusCode::BAD_REQUEST, "since must be an RFC 3339 time")
                })?
                .with_timezone(&Utc),
        ),
        None => None,
    };
    let limit = p.limit.unwrap_or(DEFAULT_ACTIVITY).clamp(1, MAX_ACTIVITY);
    let entries = audit::recent(
        st.store.paths(),
        &AuditQuery {
            limit,
            ..Default::default()
        },
    )?;
    let entries: Vec<AuditEntry> = entries
        .into_iter()
        .filter(|e| {
            since.is_none_or(|since| {
                DateTime::parse_from_rfc3339(&e.ts).is_ok_and(|ts| ts.with_timezone(&Utc) >= since)
            })
        })
        .collect();

    let ids: Vec<&str> = entries
        .iter()
        .flat_map(|e| e.captures.iter().map(String::as_str))
        .collect();
    let found: HashMap<String, AgentActivityCapture> = if ids.is_empty() {
        HashMap::new()
    } else {
        st.store
            .read(|idx| idx.hits_by_ids(&ids))?
            .into_iter()
            .map(|h| {
                let capture = AgentActivityCapture {
                    id: h.id.clone(),
                    title: h.title,
                    intent: h.intent,
                    space: h.space,
                };
                (h.id, capture)
            })
            .collect()
    };

    let items = entries
        .iter()
        .map(|e| AgentActivityItem {
            ts: e.ts.clone(),
            tool: e.tool.clone(),
            profile: e.profile.clone(),
            client: client_name(e),
            query: e.query.clone(),
            project: e.project.clone(),
            allowed: e.allowed,
            captures: e
                .captures
                .iter()
                .filter_map(|id| found.get(id).cloned())
                .collect(),
        })
        .collect();
    Ok(Json(AgentActivityResponse { items }))
}
