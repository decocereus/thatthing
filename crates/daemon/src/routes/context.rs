//! Agent startup must never inherit the local app's access or a fallback rule.
use crate::state::DaemonState;
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
};
use serde::{Deserialize, Serialize};
use thatthing_core::{load_profile, remote_client_for_token};
use thatthing_index::CaptureFilter;
use thatthing_mcp::policy::{ProfileAccess, SpaceScope, load_policy_file};

#[derive(Deserialize)]
pub(crate) struct ContextQuery {
    project: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct AgentContext {
    pub profile: String,
    pub saves: Vec<ContextSave>,
}

#[derive(Serialize, Deserialize)]
pub struct ContextSave {
    pub id: String,
    pub title: String,
    pub intent: String,
}

pub(crate) async fn api_context(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<ContextQuery>,
) -> Result<Json<AgentContext>, StatusCode> {
    let mut auth = headers.get_all(header::AUTHORIZATION).iter();
    let token = auth
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| !s.is_empty() && auth.next().is_none())
        .ok_or(StatusCode::UNAUTHORIZED)?
        .to_owned();
    let paths = st.store.paths().clone();
    let (profile, rule) = tokio::task::spawn_blocking(move || {
        let name = remote_client_for_token(&paths, &token)
            .map_err(|_| StatusCode::UNAUTHORIZED)?
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let mut file = load_policy_file(&paths)
            .ok()
            .flatten()
            .ok_or(StatusCode::FORBIDDEN)?;
        let rule = file.profiles.remove(&name).ok_or(StatusCode::FORBIDDEN)?;
        let profile = if rule.profile != ProfileAccess::None {
            load_profile(&paths)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .content
        } else {
            String::new()
        };
        Ok::<_, StatusCode>((profile, rule))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;

    let mut saves = Vec::new();
    if let Some(project) = query.project.filter(|p| rule.read && !p.trim().is_empty()) {
        let scope = rule.scope();
        let filter = CaptureFilter {
            limit: 5,
            allowed_spaces: match &scope {
                SpaceScope::All => None,
                SpaceScope::Only(spaces) => Some(spaces.iter().cloned().collect()),
            },
            ..Default::default()
        };
        let hits = super::captures::search(&st, &project, &filter)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        saves = hits
            .into_iter()
            .filter(|hit| scope.allows(&hit.space))
            .map(|hit| ContextSave {
                id: hit.id,
                title: hit.title,
                intent: hit.intent,
            })
            .collect();
    }
    Ok(Json(AgentContext { profile, saves }))
}
