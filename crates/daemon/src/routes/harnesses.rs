use crate::state::{ApiCaller, ApiError, ApiResult, DaemonState};
use crate::{build_status, connect_harnesses};
use axum::{
    Extension, Json,
    extract::State,
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{Stream, StreamExt, stream};
use serde::Deserialize;
use std::convert::Infallible;
use std::time::Duration;
use thatthing_core::{scan_machine_with_home, unregister_mcp};
use thatthing_protocol::{
    DaemonEvent, DaemonEventKind, DaemonStatus, HarnessId, RegisterMcpResponse, ScanReport,
    UnregisterMcpResponse,
};
use tokio::sync::broadcast;

/// `GET /api/events`: a server-sent event per vault change, starting with `connected`.
/// A subscriber that falls more than `EVENT_BUFFER` events behind gets `vault_reindexed`
/// snapped to the latest revision and re-subscribes at the tail so revisions stay monotonic.
pub(crate) async fn api_events(
    State(st): State<DaemonState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (rx, current_rev) = st.events.subscribe_with_revision();
    let weak_bus = st.events.downgrade();
    let shutdown = st.shutdown.subscribe();
    let connected = DaemonEvent {
        kind: DaemonEventKind::Connected,
        id: None,
        agent: None,
        revision: current_rev,
    };
    let live = stream::unfold(
        (rx, weak_bus, shutdown),
        |(mut rx, bus, mut shutdown)| async move {
            if *shutdown.borrow() {
                return None;
            }
            let recv = tokio::select! {
                biased;
                _ = shutdown.changed() => return None,
                res = rx.recv() => res,
            };
            let event = match recv {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let (new_rx, snapped_rev) = bus.resubscribe_with_revision()?;
                    rx = new_rx;
                    DaemonEvent {
                        kind: DaemonEventKind::VaultReindexed,
                        id: None,
                        agent: None,
                        revision: snapped_rev,
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            };
            Some((event, (rx, bus, shutdown)))
        },
    );
    let events = stream::once(async { connected }).chain(live).map(|event| {
        Ok(Event::default()
            .event(event.kind.as_str())
            .json_data(&event)
            .expect("DaemonEvent serializes to JSON"))
    });
    Sse::new(events).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(20))
            .text("ping"),
    )
}

pub(crate) async fn api_status(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
) -> ApiResult<DaemonStatus> {
    caller.require_read()?;
    let cfg = st.store.load_config()?;
    let semantic = st.semantic();
    let decisions_provider = st.decisions().provider_name().to_string();
    let status = st.store.read(|idx| {
        let mut status = build_status(&cfg, idx, &st.sync_engine);
        if caller.is_scoped() {
            status
                .space_counts
                .retain(|sc| caller.allows_space(&sc.slug));
            status.capture_count = status.space_counts.iter().map(|sc| sc.count).sum();
        }
        if let Some(engine) = &semantic {
            status.embedded_count = Some(idx.embedding_count(engine.model_id())?);
            status.embedding_model = Some(engine.model_id().to_string());
        }
        status.decisions_provider = Some(decisions_provider);
        Ok(status)
    })?;
    Ok(Json(status))
}

pub(crate) async fn api_scan(State(st): State<DaemonState>) -> ApiResult<ScanReport> {
    let home = st.harness_home()?;
    let report = scan_machine_with_home(&home)?;
    Ok(Json(report))
}

#[derive(Deserialize)]
pub(crate) struct RegisterMcpReq {
    #[serde(default = "default_harness_all")]
    harness: String,
}

fn default_harness_all() -> String {
    "all".into()
}

pub(crate) async fn api_register_mcp(
    State(st): State<DaemonState>,
    Json(req): Json<RegisterMcpReq>,
) -> ApiResult<RegisterMcpResponse> {
    let paths = st.store.paths();
    let home = st.harness_home()?;
    let bin = std::env::current_exe()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .to_string_lossy()
        .to_string();
    let all = req.harness.trim().eq_ignore_ascii_case("all");
    let results = connect_harnesses(&home, &req.harness, &bin, &paths.root.to_string_lossy());
    if !all && let Some(err) = results.first().and_then(|r| r.error.clone()) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, err));
    }
    let registered = if all {
        "all".to_string()
    } else {
        HarnessId::parse(&req.harness).as_str().to_string()
    };
    let file = results.iter().find_map(|r| r.file.clone());
    Ok(Json(RegisterMcpResponse {
        registered,
        file,
        results,
    }))
}

#[derive(Deserialize)]
pub(crate) struct UnregisterMcpReq {
    harness: String,
}

pub(crate) async fn api_unregister_mcp(
    State(st): State<DaemonState>,
    Json(req): Json<UnregisterMcpReq>,
) -> ApiResult<UnregisterMcpResponse> {
    let harness = HarnessId::parse(&req.harness);
    if !HarnessId::builtins().contains(&harness) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("unknown harness {:?}", req.harness.trim()),
        ));
    }
    let home = st.harness_home()?;
    let out = unregister_mcp(&home, &harness)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(UnregisterMcpResponse {
        unregistered: out.harness.as_str().to_string(),
        display_name: out.display_name,
        file: out.file,
        removed: out.removed,
    }))
}
