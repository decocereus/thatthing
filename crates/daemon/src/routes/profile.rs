use super::APP_EDITOR;
use crate::state::{ApiCaller, ApiError, ApiResult, DaemonState, emit_if_loopback};
use axum::{Extension, Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use thatthing_core::{
    DEFAULT_PROFILE_TEMPLATE, HARNESS_PROFILE_SNIPPET, PROFILE_EXPORT_PROMPT_V1,
    PROFILE_EXPORT_VERSION, PROFILE_INTERVIEW_PROMPT_V1, PROFILE_INTERVIEW_VERSION, ProfileEdit,
    ProfileSnapshot, ProfileWriteOutcome, edit_profile, load_profile,
};
use thatthing_protocol::DaemonEventKind;

#[derive(Deserialize)]
pub(crate) struct PutProfileReq {
    content: String,
    #[serde(default)]
    check_expected: bool,
    #[serde(default)]
    expected_updated_at: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ProfilePayload {
    exists: bool,
    path: String,
    updated_at: Option<String>,
    content: String,
    char_count: usize,
    word_count: usize,
    interview_prompt_version: String,
    interview_prompt: &'static str,
    export_prompt_version: &'static str,
    export_prompt: &'static str,
    harness_snippet: &'static str,
    template: &'static str,
    load_error: Option<String>,
}

fn profile_payload(snap: ProfileSnapshot, load_error: Option<String>) -> ProfilePayload {
    ProfilePayload {
        exists: snap.exists,
        path: snap.path,
        updated_at: snap.updated_at,
        content: snap.content,
        char_count: snap.char_count,
        word_count: snap.word_count,
        interview_prompt_version: snap.interview_prompt_version,
        interview_prompt: PROFILE_INTERVIEW_PROMPT_V1,
        export_prompt_version: PROFILE_EXPORT_VERSION,
        export_prompt: PROFILE_EXPORT_PROMPT_V1,
        harness_snippet: HARNESS_PROFILE_SNIPPET,
        template: DEFAULT_PROFILE_TEMPLATE,
        load_error,
    }
}

pub(crate) async fn api_get_profile(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
) -> ApiResult<ProfilePayload> {
    caller.require_profile_read()?;
    let paths = st.store.paths().clone();
    let path_str = paths.profile_file.to_string_lossy().into_owned();
    let res = tokio::task::spawn_blocking(move || load_profile(&paths))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match res {
        Ok(snap) => Ok(Json(profile_payload(snap, None))),
        Err(e) => {
            let empty = ProfileSnapshot {
                exists: false,
                path: path_str,
                updated_at: None,
                content: String::new(),
                char_count: 0,
                word_count: 0,
                interview_prompt_version: PROFILE_INTERVIEW_VERSION.to_string(),
            };
            Ok(Json(profile_payload(empty, Some(format!("{e:#}")))))
        }
    }
}

pub(crate) async fn api_put_profile(
    State(st): State<DaemonState>,
    Extension(caller): Extension<ApiCaller>,
    Json(req): Json<PutProfileReq>,
) -> ApiResult<ProfilePayload> {
    caller.require_profile_write()?;
    let paths = st.store.paths().clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let expected = req
            .check_expected
            .then_some(req.expected_updated_at.as_deref());
        edit_profile(
            &paths,
            &ProfileEdit::Replace(req.content),
            APP_EDITOR,
            expected,
        )
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;

    match outcome {
        ProfileWriteOutcome::Saved(snap) => {
            st.emit(DaemonEventKind::ProfileChanged, None);
            Ok(Json(profile_payload(snap, None)))
        }
        ProfileWriteOutcome::Conflict { .. } => Err(ApiError::new(
            StatusCode::CONFLICT,
            "profile.md changed elsewhere since you opened it. Reload the latest version or overwrite explicitly.",
        )),
    }
}

pub(crate) async fn api_notify_profile_changed(
    State(st): State<DaemonState>,
    extensions: axum::http::Extensions,
) -> StatusCode {
    emit_if_loopback(&st, &extensions, DaemonEventKind::ProfileChanged)
}
