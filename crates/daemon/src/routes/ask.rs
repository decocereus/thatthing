use crate::state::{ApiError, ApiResult, DaemonState, SEARCH_EMBED_TIMEOUT};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{Stream, StreamExt, stream};
use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;
use thatthing_agent_bridge::{AskTools, build_ask_prompt};
use thatthing_index::CaptureFilter;
use thatthing_protocol::{
    AskEvent, AskRequest, AskTurn, CaptureHandoff, DaemonEventKind, HandoffRequest,
    HandoffResponse, HarnessStatus, LinkTargetKind, SearchHit,
};

const ASK_DEFAULT_SOURCES: usize = 8;
const ASK_MAX_SOURCES: usize = 20;

fn refresh_bridge_config(st: &DaemonState) {
    if let Ok(cfg) = st.store.load_config() {
        st.agent_bridge.set_config(cfg.agent_bridge);
    }
}

pub(crate) async fn api_harness_status(
    State(st): State<DaemonState>,
) -> ApiResult<Vec<HarnessStatus>> {
    Ok(Json(st.agent_bridge.status().await))
}

pub(crate) async fn api_harness_recheck(
    State(st): State<DaemonState>,
) -> ApiResult<Vec<HarnessStatus>> {
    refresh_bridge_config(&st);
    Ok(Json(st.agent_bridge.recheck().await))
}

const RETRIEVAL_HISTORY_CHARS: usize = 300;

struct AskSources {
    hits: Vec<SearchHit>,
    scoped: bool,
}

/// The search text for a question: the question itself, then the recent earlier questions, so a
/// short follow-up like "which of those?" still finds the topic it refers to.
fn retrieval_query(query: &str, history: &[&AskTurn]) -> String {
    let mut out = query.to_string();
    for turn in history.iter().rev() {
        let q = turn.question.trim();
        if !q.is_empty() {
            out.push(' ');
            out.push_str(&thatthing_core::truncate_chars(q, RETRIEVAL_HISTORY_CHARS));
        }
    }
    out
}

/// Picks the sources for one question, never more than the request's total limit.
///
/// Without `capture_ids` it runs a hybrid search in the requested space, optionally filling any room left
/// with captures linked one hop from the hits, in the same space. With `capture_ids` the sources are
/// exactly those captures (those outside a requested space are dropped), carrying query-specific
/// snippets where the question matches them; linked captures are added only with `include_related`.
async fn ask_sources(
    st: &DaemonState,
    query: &str,
    req: &AskRequest,
    history: &[&AskTurn],
) -> Result<AskSources, ApiError> {
    let explicit: Option<&Vec<String>> = req.capture_ids.as_ref().filter(|ids| !ids.is_empty());
    if let Some(ids) = explicit
        && ids.len() > ASK_MAX_SOURCES
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("at most {ASK_MAX_SOURCES} capture_ids are allowed"),
        ));
    }
    let default_limit = explicit.map_or(ASK_DEFAULT_SOURCES, |ids| {
        ids.len().max(ASK_DEFAULT_SOURCES)
    });
    let limit = req.limit.unwrap_or(default_limit).clamp(1, ASK_MAX_SOURCES);
    let space = req
        .space
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let in_space = |h: &SearchHit| space.as_deref().is_none_or(|sp| h.space == sp);
    let retrieval = retrieval_query(query, history);

    let engine = st.semantic().filter(|_| explicit.is_none());
    let vector = match &engine {
        Some(e) => {
            e.query_vector_within(&retrieval, SEARCH_EMBED_TIMEOUT)
                .await
        }
        None => None,
    };
    let semantic = engine
        .as_deref()
        .zip(vector.as_deref())
        .map(|(e, v)| e.semantic_query(v));

    let idx = st.store.pool().read()?;
    let mut seeds = match explicit {
        Some(raw_ids) => {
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
            idx.focused_hits_by_ids(&refs, Some(&retrieval))?
                .into_iter()
                .filter(&in_space)
                .collect()
        }
        None => idx.search_hybrid(
            &retrieval,
            &CaptureFilter {
                space: space.clone(),
                limit,
                ..Default::default()
            },
            semantic,
        )?,
    };
    seeds.truncate(limit);

    let expand = req.include_related;
    let room = limit - seeds.len();
    if !expand || room == 0 {
        return Ok(AskSources {
            hits: seeds,
            scoped: explicit.is_some() || space.is_some(),
        });
    }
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
        .filter(|h| h.status != "archived" && in_space(h))
        .take(room);
    Ok(AskSources {
        hits: seeds.into_iter().chain(neighbors).collect(),
        scoped: explicit.is_some() || space.is_some(),
    })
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
    let history = req.recent_history();
    let selection = req
        .selection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if selection.is_some_and(|s| s.chars().count() > 12_000) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "selection exceeds 12000 characters",
        ));
    }
    let AskSources { hits, scoped } =
        if selection.is_some() && req.capture_ids.as_ref().is_none_or(Vec::is_empty) {
            AskSources {
                hits: vec![],
                scoped: true,
            }
        } else {
            ask_sources(&st, &query, &req, &history).await?
        };
    let prompt = build_ask_prompt(&query, &history, &hits, scoped, selection);
    let tools = if scoped {
        AskTools::None
    } else {
        AskTools::Brain
    };

    let (tx, rx) = tokio::sync::mpsc::channel::<AskEvent>(64);
    let bridge = st.agent_bridge.clone();
    let sources = AskEvent::Sources {
        hits,
        harness: harness.id.clone(),
        protocol: harness.protocol,
    };
    tokio::spawn(async move {
        if tx.send(sources).await.is_ok() {
            bridge.stream_prompt_with(&harness, prompt, tools, tx).await;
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
