//! Agent bridge routes: harness status/recheck, BYOS Ask SSE, and capture handoffs.

use crate::state::{ApiError, ApiResult, DaemonState, SEARCH_EMBED_TIMEOUT};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
};
use engram_agent_bridge::build_ask_prompt;
use engram_index::CaptureFilter;
use engram_protocol::{
    AskEvent, AskRequest, CaptureHandoff, DaemonEventKind, HandoffRequest, HandoffResponse,
    HarnessStatus, LinkTargetKind, SearchHit,
};
use futures_util::{Stream, StreamExt, stream};
use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;

const ASK_DEFAULT_SOURCES: usize = 8;
const ASK_MAX_SOURCES: usize = 20;

/// Pick up `[agent_bridge]` edits in `engram.toml`.
fn refresh_bridge_config(st: &DaemonState) {
    if let Ok(cfg) = st.store.load_config() {
        st.agent_bridge.set_config(cfg.agent_bridge);
    }
}

/// `GET /api/harnesses/status`: installed harnesses and sign-in state (cached after first probe).
pub(crate) async fn api_harness_status(
    State(st): State<DaemonState>,
) -> ApiResult<Vec<HarnessStatus>> {
    Ok(Json(st.agent_bridge.status().await))
}

/// `POST /api/harnesses/recheck`: probe again now, e.g. after the user signs in to a harness.
pub(crate) async fn api_harness_recheck(
    State(st): State<DaemonState>,
) -> ApiResult<Vec<HarnessStatus>> {
    refresh_bridge_config(&st);
    Ok(Json(st.agent_bridge.recheck().await))
}

/// Grounding for an Ask: the given captures, or a hybrid search, plus captures linked to them
/// (one hop). Deduplicated, seeds first. Archived neighbors are left out.
async fn ask_sources(
    st: &DaemonState,
    query: &str,
    req: &AskRequest,
) -> Result<Vec<SearchHit>, ApiError> {
    let limit = req
        .limit
        .unwrap_or(ASK_DEFAULT_SOURCES)
        .clamp(1, ASK_MAX_SOURCES);
    let explicit: Option<&Vec<String>> = req.capture_ids.as_ref().filter(|ids| !ids.is_empty());
    // Embed before acquiring a reader so no SQLite connection is held across an await.
    let engine = st.semantic().filter(|_| explicit.is_none());
    let vector = match &engine {
        Some(e) => e.query_vector_within(query, SEARCH_EMBED_TIMEOUT).await,
        None => None,
    };
    let semantic = engine
        .as_deref()
        .zip(vector.as_deref())
        .map(|(e, v)| e.semantic_query(v));

    let idx = st.store.pool().read()?;
    let seeds = match explicit {
        Some(raw_ids) => {
            if raw_ids.len() > ASK_MAX_SOURCES {
                return Err(ApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("at most {ASK_MAX_SOURCES} capture_ids are allowed"),
                ));
            }
            let mut ids: Vec<String> = Vec::new();
            for raw in raw_ids {
                let id = idx.resolve_id(raw)?.ok_or_else(|| {
                    ApiError::new(StatusCode::NOT_FOUND, format!("capture not found: {raw}"))
                })?;
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
            idx.hits_by_ids(&refs)?
        }
        None => {
            let filter = CaptureFilter {
                space: req.space.clone().filter(|s| !s.trim().is_empty()),
                limit,
                ..Default::default()
            };
            idx.search_hybrid(query, &filter, semantic)?
        }
    };
    let mut seen: HashSet<String> = seeds.iter().map(|h| h.id.clone()).collect();
    let mut neighbor_ids: Vec<String> = Vec::new();
    for hit in &seeds {
        for link in idx.links_for_capture(&hit.id)? {
            if link.target_kind == LinkTargetKind::Capture && seen.insert(link.target.clone()) {
                neighbor_ids.push(link.target);
            }
        }
    }
    let refs: Vec<&str> = neighbor_ids.iter().map(String::as_str).collect();
    let neighbors = idx
        .hits_by_ids(&refs)?
        .into_iter()
        .filter(|h| h.status != "archived")
        .take(limit);
    Ok(seeds.into_iter().chain(neighbors).collect())
}

/// `POST /api/ask`: answer a question through the user's own harness, as server-sent events:
/// `sources` first, then `delta`s, then one `done` or `error`. Closing the stream stops the
/// harness. A bad request or an unusable harness fails with a JSON error before streaming.
pub(crate) async fn api_ask(
    State(st): State<DaemonState>,
    Json(req): Json<AskRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let query = req.query.trim().to_string();
    if query.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "query is required"));
    }
    refresh_bridge_config(&st);
    let harness = st
        .agent_bridge
        .select_ask_harness(req.harness.as_deref())
        .await?;
    let hits = ask_sources(&st, &query, &req).await?;
    let prompt = build_ask_prompt(&query, &hits);

    let (tx, rx) = tokio::sync::mpsc::channel::<AskEvent>(64);
    let bridge = st.agent_bridge.clone();
    let sources = AskEvent::Sources {
        hits,
        harness: harness.id.clone(),
        protocol: harness.protocol,
    };
    tokio::spawn(async move {
        if tx.send(sources).await.is_ok() {
            bridge.stream_prompt(&harness, prompt, tx).await;
        }
    });
    let events = stream::unfold(
        rx,
        |mut rx| async move { rx.recv().await.map(|ev| (ev, rx)) },
    )
    .map(|ev| {
        Ok(Event::default()
            .event(ev.event_name())
            .json_data(&ev)
            .expect("AskEvent serializes to JSON"))
    });
    Ok(Sse::new(events).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}

/// `POST /api/handoff`: hand captures to an agent thread (T3 Code) or get a command to run.
/// A started thread is recorded on each capture (Markdown + SQLite), once per thread.
pub(crate) async fn api_handoff(
    State(st): State<DaemonState>,
    Json(req): Json<HandoffRequest>,
) -> ApiResult<HandoffResponse> {
    if req.capture_ids.is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "capture_ids is required",
        ));
    }
    if req.capture_ids.len() > ASK_MAX_SOURCES {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("at most {ASK_MAX_SOURCES} capture_ids are allowed"),
        ));
    }
    if req.instruction.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "instruction is required",
        ));
    }
    refresh_bridge_config(&st);
    let (ids, items) = {
        let ids = {
            let idx = st.store.pool().read()?;
            let mut ids: Vec<String> = Vec::new();
            for raw in &req.capture_ids {
                let id = idx.resolve_id(raw)?.ok_or_else(|| {
                    ApiError::new(StatusCode::NOT_FOUND, format!("capture not found: {raw}"))
                })?;
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            ids
        };
        let mut items = Vec::with_capacity(ids.len());
        for id in &ids {
            items.push(
                st.store
                    .read_capture(id)?
                    .ok_or_else(|| ApiError::not_found("capture"))?,
            );
        }
        (ids, items)
    };

    let mut resp = st.agent_bridge.handoff(&req, &items).await?;
    if resp.launched {
        let record = CaptureHandoff {
            harness: resp.harness.clone(),
            thread_id: resp.thread_id.clone(),
            thread_url: resp.thread_url.clone(),
            started_at: chrono::Utc::now(),
        };
        for id in &ids {
            let mut added = false;
            match st.store.update_capture(id, |item| {
                let duplicate =
                    record.thread_id.is_some()
                        && item.frontmatter.handoffs.iter().any(|h| {
                            h.harness == record.harness && h.thread_id == record.thread_id
                        });
                added = !duplicate;
                if added {
                    item.frontmatter.handoffs.push(record.clone());
                }
                Ok(added)
            }) {
                Ok(_) => {
                    if added {
                        resp.handoffs_recorded += 1;
                        st.emit(DaemonEventKind::CaptureUpdated, Some(id.clone()));
                    }
                }
                Err(e) => {
                    tracing::warn!("could not record handoff on capture {id}: {e:#}");
                }
            }
        }
    }
    Ok(Json(resp))
}
