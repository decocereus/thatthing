use super::{APP_EDITOR, SearchParams, cursor_error, paginated_response, resolve_capture_on};
use crate::state::{ApiCaller, ApiError, ApiResult, DaemonState, SEARCH_EMBED_TIMEOUT};
use axum::{
    Extension, Json,
    extract::{Path as AxPath, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use thatthing_core::{MAX_ATTACHMENT_BYTES, extract_domain, extract_url_from_content};
use thatthing_index::{
    CaptureFilter, ClassifyInput, ENRICHMENT_PENDING, LocalClassifier, enrichment_target,
    initial_capture_type, preview_url,
};
use thatthing_protocol::{
    CaptureItem, CapturePatchRequest, CaptureRequest, DaemonEventKind, DeleteCaptureResponse,
    LinkSource, PreviewRequest, PreviewResponse, SearchHit,
};

pub(crate) async fn api_captures(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    Query(p): Query<SearchParams>,
) -> Result<Response, ApiError> {
    caller.require_read()?;
    let mut filter = p.filter();
    caller.apply_space_filter(&mut filter);
    let (items, next_cursor) = st
        .store
        .read(|idx| idx.list_filtered_page(&filter, p.cursor.as_deref()))
        .map_err(cursor_error)?;
    Ok(paginated_response(items, next_cursor, p.paginated))
}

pub(crate) async fn api_search(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    Query(p): Query<SearchParams>,
) -> ApiResult<Vec<SearchHit>> {
    caller.require_read()?;
    let mut filter = p.filter();
    caller.apply_space_filter(&mut filter);
    Ok(Json(search(&st, &p.q, &filter).await?))
}

pub(super) async fn search(
    st: &DaemonState,
    query: &str,
    filter: &CaptureFilter,
) -> anyhow::Result<Vec<SearchHit>> {
    let engine = st.semantic().filter(|_| !query.trim().is_empty());
    let vector = match &engine {
        Some(e) => e.query_vector_within(query, SEARCH_EMBED_TIMEOUT).await,
        None => None,
    };
    let semantic = engine
        .as_deref()
        .zip(vector.as_deref())
        .map(|(e, v)| e.semantic_query(v));
    st.store
        .read(|idx| idx.search_hybrid(query, filter, semantic))
}

pub(crate) async fn api_get_capture(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    caller.require_read()?;
    let item = st
        .store
        .read_capture(&id)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    if !caller.allows_space(&item.frontmatter.space) {
        return Err(ApiError::not_found("capture"));
    }
    Ok(Json(item))
}

pub(crate) async fn api_patch_capture(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    AxPath(id): AxPath<String>,
    Json(patch): Json<CapturePatchRequest>,
) -> ApiResult<CaptureItem> {
    caller.require_write()?;
    if caller.is_scoped() {
        let existing = st
            .store
            .read_capture(&id)?
            .ok_or_else(|| ApiError::not_found("capture"))?;
        if !caller.allows_space(&existing.frontmatter.space) {
            return Err(ApiError::not_found("capture"));
        }
        if let Some(target_space) = patch.space.as_deref()
            && !caller.allows_space(target_space)
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "moving a capture to a space outside this client's allowlist is not permitted",
            ));
        }
    }
    let outcome = st
        .store
        .patch_capture(&id, &patch, LinkSource::User, APP_EDITOR)?;
    if outcome.changed {
        st.emit(
            DaemonEventKind::CaptureUpdated,
            Some(outcome.item.frontmatter.id.clone()),
        );
        if outcome.ocr_merged {
            st.spawn_decisions(outcome.item.frontmatter.id.clone());
        } else {
            st.queue_embedding(outcome.item.frontmatter.id.clone());
        }
    }
    Ok(Json(outcome.item))
}

pub(crate) async fn api_delete_capture(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    AxPath(id): AxPath<String>,
) -> ApiResult<DeleteCaptureResponse> {
    caller.require_delete()?;
    if caller.is_scoped() {
        let existing = st
            .store
            .read_capture(&id)?
            .ok_or_else(|| ApiError::not_found("capture"))?;
        if !caller.allows_space(&existing.frontmatter.space) {
            return Err(ApiError::not_found("capture"));
        }
    }
    let item = st
        .store
        .delete_capture(&id)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    st.emit(
        DaemonEventKind::CaptureDeleted,
        Some(item.frontmatter.id.clone()),
    );
    Ok(Json(DeleteCaptureResponse {
        deleted: true,
        id: item.frontmatter.id,
    }))
}

pub(crate) async fn api_enrich_capture(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    caller.require_write()?;
    let cfg = st.store.load_config()?;
    let item = st
        .store
        .read_capture(&id)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    if !caller.allows_space(&item.frontmatter.space) {
        return Err(ApiError::not_found("capture"));
    }
    if item
        .frontmatter
        .source_url
        .as_deref()
        .is_none_or(|u| u.trim().is_empty())
    {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "capture has no source_url to enrich",
        ));
    }
    let item = st
        .store
        .enrich_capture(&cfg, &item.frontmatter.id)
        .await?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    st.emit(
        DaemonEventKind::CaptureEnriched,
        Some(item.frontmatter.id.clone()),
    );
    st.spawn_decisions(item.frontmatter.id.clone());
    Ok(Json(item))
}

pub(crate) async fn api_analyze_capture(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    caller.require_write()?;
    let id = resolve_capture_on(&st, &id)?;
    if caller.is_scoped() {
        let existing = st
            .store
            .read_capture(&id)?
            .ok_or_else(|| ApiError::not_found("capture"))?;
        if !caller.allows_space(&existing.frontmatter.space) {
            return Err(ApiError::not_found("capture"));
        }
    }
    let (item, changed) = st
        .run_decisions(&id)
        .await?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    if changed {
        st.emit(
            DaemonEventKind::CaptureUpdated,
            Some(item.frontmatter.id.clone()),
        );
        st.queue_embedding(item.frontmatter.id.clone());
    }
    Ok(Json(item))
}

pub(crate) async fn api_capture(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    Json(mut req): Json<CaptureRequest>,
) -> ApiResult<CaptureItem> {
    caller.require_write()?;
    if let Some(scope) = caller.space_scope() {
        if let Some(ref s) = req.space {
            if !scope.allows(s) {
                return Err(ApiError::new(
                    StatusCode::FORBIDDEN,
                    "capturing into a space outside this client's allowlist is not permitted",
                ));
            }
        } else if let Some(first) = scope.first() {
            req.space = Some(first.to_string());
        }
    }
    if req.attachment_path.is_some() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "attachment_path is not accepted over HTTP; send attachment_base64",
        ));
    }
    if req.content.trim().is_empty()
        && req.intent.trim().is_empty()
        && req
            .source_url
            .as_deref()
            .is_none_or(|u| u.trim().is_empty())
        && req.attachment_base64.is_none()
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "nothing to capture"));
    }
    let cfg = st.store.load_config()?;
    let background = req.async_enrich && enrichment_target(&req).is_some();
    let outcome = if background {
        st.store.capture_without_enrichment(&cfg, req)
    } else {
        st.store.capture_with_enrichment(&cfg, req).await
    }
    .map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("base64") || msg.contains("too large") {
            ApiError::new(StatusCode::BAD_REQUEST, msg)
        } else {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
        }
    })?;
    st.emit(
        DaemonEventKind::CaptureCreated,
        Some(outcome.item.frontmatter.id.clone()),
    );
    if outcome.item.frontmatter.enrichment_status.as_deref() == Some(ENRICHMENT_PENDING) {
        st.queue_embedding(outcome.item.frontmatter.id.clone());
        st.spawn_enrichment(outcome.item.frontmatter.id.clone());
    } else {
        st.spawn_decisions(outcome.item.frontmatter.id.clone());
    }
    Ok(Json(outcome.item))
}

/// Look up a page without fetching it or sharing the URL with an enrichment provider.
pub(crate) async fn api_saved_source(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    Json(req): Json<PreviewRequest>,
) -> ApiResult<Option<SearchHit>> {
    caller.require_read()?;
    let url = req.url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.len() > 16384 {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "expected an HTTP(S) URL",
        ));
    }
    let hit = st
        .store
        .read(|idx| idx.find_by_source_url(url))?
        .filter(|h| caller.allows_space(&h.space));
    Ok(Json(hit))
}

pub(crate) async fn api_preview(
    State(st): State<DaemonState>,
    Json(req): Json<PreviewRequest>,
) -> ApiResult<PreviewResponse> {
    let url = extract_url_from_content(&req.url)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "url must be an http(s) URL"))?;
    let cfg = st.store.load_config()?;

    let probe = CaptureRequest {
        content: url.clone(),
        source_url: Some(url.clone()),
        ..Default::default()
    };
    let mut capture_type = initial_capture_type(&probe, Some(&url));
    let enriched = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        preview_url(&url, &capture_type),
    )
    .await
    .unwrap_or_default();
    if let Some(t) = enriched.suggested_type.clone() {
        capture_type = t;
    }

    let classification =
        LocalClassifier::new(cfg.decisions.confidence_threshold).classify_sync(&ClassifyInput {
            content: enriched.body.clone().unwrap_or_else(|| url.clone()),
            intent: String::new(),
            title: enriched.title.clone(),
            source_url: Some(url.clone()),
            capture_type: capture_type.clone(),
            spaces: cfg.spaces.clone(),
        });
    let already_saved_id = st
        .store
        .read(|idx| idx.find_by_source_url(&url))
        .ok()
        .flatten()
        .filter(|h| h.status != "archived")
        .map(|h| h.id);

    Ok(Json(PreviewResponse {
        domain: enriched.domain.clone().or_else(|| extract_domain(&url)),
        url,
        capture_type,
        title: enriched.title,
        author: enriched.author,
        thumbnail_url: enriched.thumbnail_url,
        duration_secs: enriched.duration_secs,
        summary: enriched.summary,
        already_saved_id,
        suggested_space: classification.space,
    }))
}

pub(crate) fn safe_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn attachment_content_type(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

pub(crate) async fn api_attachment(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    AxPath(filename): AxPath<String>,
) -> Result<Response, ApiError> {
    caller.require_read()?;
    if !safe_attachment_name(&filename) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid attachment name",
        ));
    }
    if caller.is_scoped() {
        let mut filter = thatthing_index::CaptureFilter {
            include_archived: true,
            limit: 1000,
            ..Default::default()
        };
        caller.apply_space_filter(&mut filter);
        let allowed = st.store.read(|idx| {
            let hits = idx.list_filtered(&filter)?;
            Ok(hits.iter().any(|h| {
                h.attachment_path
                    .as_deref()
                    .and_then(|p| p.rsplit('/').next())
                    == Some(filename.as_str())
            }))
        })?;
        if !allowed {
            return Err(ApiError::not_found("attachment"));
        }
    }
    let paths = st.store.paths();
    let path = paths.attachments_dir.join(&filename);
    let meta = match tokio::fs::symlink_metadata(&path).await {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("attachment"));
        }
        Err(e) => {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            ));
        }
    };
    if !meta.file_type().is_file() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "attachment must be a regular file",
        ));
    }
    if meta.len() > MAX_ATTACHMENT_BYTES as u64 {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "attachment exceeds size limit",
        ));
    }
    let canon_dir = tokio::fs::canonicalize(&paths.attachments_dir)
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let canon_file = tokio::fs::canonicalize(&path)
        .await
        .map_err(|_| ApiError::not_found("attachment"))?;
    if !canon_file.starts_with(&canon_dir) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid attachment path",
        ));
    }
    let bytes = match tokio::fs::read(&canon_file).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("attachment"));
        }
        Err(e) => {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                e.to_string(),
            ));
        }
    };
    Ok((
        [
            (header::CONTENT_TYPE, attachment_content_type(&filename)),
            (header::CACHE_CONTROL, "private, max-age=3600"),
        ],
        bytes,
    )
        .into_response())
}
