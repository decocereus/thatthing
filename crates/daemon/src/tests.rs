use crate::mcp_http::MAX_MCP_SESSIONS;
use crate::routes::captures::safe_attachment_name;
use crate::state::{DaemonState, EVENT_BUFFER, MAX_BACKGROUND_DECISIONS};
use crate::watcher::{PathChange, sync_capture_batch, sync_capture_path};
use crate::{build_app, connect_harnesses};
use anyhow::Result;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request as HttpRequest, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use thatthing_agent_bridge::{AgentBridge, BridgeOptions};
use thatthing_core::{SecretStore, VaultPaths, init_vault, read_capture_by_id, save_config};
use thatthing_crypto::VaultKey;
use thatthing_index::{BrainIndex, LocalDecisionsEngine, SemanticEngine};
use thatthing_protocol::{
    DaemonEvent, DaemonEventKind, HarnessId, LinkSource, LinkTargetKind, SpaceDef,
};
use thatthing_sync::SyncEngine;
use tower::ServiceExt;

pub(crate) fn test_state(vault_root: PathBuf, key: Option<VaultKey>) -> DaemonState {
    let mut bridge = BridgeOptions::new(Default::default(), &vault_root);
    bridge.search_dirs = Some(Vec::new());
    let harness_home = vault_root.join(".test-home");
    DaemonState::new(vault_root, key)
        .with_decisions(Arc::new(LocalDecisionsEngine::new(Default::default())))
        .with_secret_store(SecretStore::Disabled)
        .with_harness_home(harness_home)
        .with_agent_bridge(Arc::new(AgentBridge::new(bridge)))
}

fn test_app() -> (TempDir, Router, VaultPaths) {
    let (tmp, app, paths, _state) = test_app_with_state();
    (tmp, app, paths)
}

pub(crate) fn test_app_with_state() -> (TempDir, Router, VaultPaths, DaemonState) {
    let tmp = TempDir::new().unwrap();
    let cfg = init_vault(tmp.path()).unwrap();
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    let state = test_state(paths.root.clone(), None);
    (tmp, build_app(state.clone()), paths, state)
}

pub(crate) async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, Vec<u8>, Option<String>) {
    let (status, bytes, headers) = send_with_headers(app, method, uri, body).await;
    let ct = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (status, bytes, ct)
}

async fn send_with_headers(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, Vec<u8>, HeaderMap) {
    let mut req = HttpRequest::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:47821");
    let body = match body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&v).unwrap())
        }
        None => Body::empty(),
    };
    let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, bytes.to_vec(), headers)
}

pub(crate) async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let (status, bytes, _) = send(app, method, uri, body).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

#[tokio::test]
async fn capture_crud_pin_search_and_attachments() {
    let (_tmp, app, _paths) = test_app();

    let png_b64 = "iVBORw0KGgo=";
    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Onboarding checklist layout",
            "intent": "ui reference for onboarding #design",
            "attachment_base64": png_b64,
            "attachment_ext": "png",
            "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
    assert_eq!(item["frontmatter"]["type"], "screenshot");
    let att = item["frontmatter"]["attachment_path"]
        .as_str()
        .unwrap()
        .to_string();
    let file_name = att.strip_prefix("attachments/").unwrap();

    let (st, bytes, ct) = send(&app, "GET", &format!("/api/attachments/{file_name}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("image/png"));
    assert_eq!(&bytes[..4], &[0x89, b'P', b'N', b'G']);
    for bad in ["..%2Fthatthing.toml", ".hidden", "a%2Fb.png"] {
        let (st, _, _) = send(&app, "GET", &format!("/api/attachments/{bad}"), None).await;
        assert!(
            st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND,
            "{bad} -> {st}"
        );
    }

    let (st, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got["frontmatter"]["id"], id.as_str());
    let (st, err) = send_json(&app, "GET", "/api/captures/NOPE", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(err["code"], "not_found");

    let (st, patched) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{id}"),
        Some(serde_json::json!({
            "pinned": true, "title": "Onboarding UI", "space": "building", "tags": ["design", "#Onboarding"],
            "body": "A clean onboarding checklist with progress dots and skip links."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{patched}");
    assert_eq!(patched["frontmatter"]["pinned"], true);
    assert_eq!(
        patched["frontmatter"]["tags"],
        serde_json::json!(["design", "onboarding"])
    );
    assert!(patched["frontmatter"]["word_count"].as_u64().unwrap() >= 9);

    let (_, hits) = send_json(&app, "GET", "/api/search?q=onbording&pinned=true", None).await;
    assert_eq!(hits[0]["id"], id.as_str());
    assert_eq!(hits[0]["pinned"], true);
    let (_, listed) = send_json(
        &app,
        "GET",
        "/api/captures?type=screenshot&space=building&pinned=true",
        None,
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 1);

    let (_, status) = send_json(&app, "GET", "/api/status", None).await;
    assert_eq!(status["pinned_count"], 1);
    assert_eq!(status["type_counts"]["screenshot"], 1);

    let (st, del) = send_json(&app, "DELETE", &format!("/api/captures/{id}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del, serde_json::json!({"deleted": true, "id": id}));
    let (st, _, _) = send(&app, "GET", &format!("/api/attachments/{file_name}"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (_, listed) = send_json(&app, "GET", "/api/captures", None).await;
    assert!(listed.as_array().unwrap().is_empty());
}

async fn mcp_search(paths: &VaultPaths, query: &str) -> String {
    let server = thatthing_mcp::McpServer::new(paths.root.clone()).offline(true);
    let resp = server
        .handle_value(serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "brain_search", "arguments": {"query": query}}
        }))
        .await
        .unwrap();
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn screenshot_with_ocr_text_is_searchable_in_one_request() {
    let (_tmp, app, paths) = test_app();
    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Retention Hook",
            "intent": "Retention Hook",
            "attachment_base64": "iVBORw0KGgo=",
            "attachment_ext": "png",
            "ocr_text": "That Thing Creative Brain\nRetention Hook 04:12\n\nKeep the zebrafish metaphor before the first cut.",
            "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
    assert_eq!(item["frontmatter"]["type"], "screenshot");
    let body = item["body"].as_str().unwrap();
    assert!(
        body.starts_with("## Text in Image\n\nThat Thing Creative Brain"),
        "{body}"
    );
    assert!(item["frontmatter"]["word_count"].as_u64().unwrap() > 0);
    assert!(
        item["frontmatter"]["summary"]
            .as_str()
            .unwrap()
            .contains("That Thing Creative Brain")
    );

    let (_, hits) = send_json(&app, "GET", "/api/search?q=zebrafish", None).await;
    assert_eq!(hits[0]["id"], id.as_str(), "{hits}");
    assert!(
        hits[0]["snippet"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("zebrafish")
    );
    let out = mcp_search(&paths, "zebrafish metaphor").await;
    assert!(out.contains(&id), "{out}");
    let (_, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
    assert!(got["body"].as_str().unwrap().contains("zebrafish"));
}

#[tokio::test]
async fn ocr_patch_after_instant_save_merges_once_and_emits_update() {
    let tmp = TempDir::new().unwrap();
    let cfg = init_vault(tmp.path()).unwrap();
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    let state = test_state(paths.root.clone(), None);
    let app = build_app(state.clone());

    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "My own note: compare this pricing grid with ours.",
            "intent": "pricing reference",
            "attachment_base64": "iVBORw0KGgo=",
            "attachment_ext": "png",
            "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
    let (_, hits) = send_json(&app, "GET", "/api/search?q=quokka", None).await;
    assert!(hits.as_array().unwrap().is_empty());

    let (st, _) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{id}"),
        Some(serde_json::json!({
            "title": "Pricing grid", "tags": ["pricing"]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (mut rx, _) = state.events.subscribe_with_revision();
    let ocr = serde_json::json!({"ocr_text": "Quokka Pro $49/mo\nAnnual billing saves 20%"});
    let (st, patched) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{id}"),
        Some(ocr.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{patched}");
    let expected = "My own note: compare this pricing grid with ours.\n\n## Text in Image\n\nQuokka Pro $49/mo\nAnnual billing saves 20%";
    assert_eq!(patched["body"], expected);
    assert_eq!(patched["frontmatter"]["title"], "Pricing grid");
    assert_eq!(patched["frontmatter"]["intent"], "pricing reference");
    assert_eq!(
        patched["frontmatter"]["tags"],
        serde_json::json!(["pricing"])
    );
    assert!(patched["frontmatter"]["word_count"].as_u64().unwrap() >= 14);
    let event = rx.try_recv().unwrap();
    assert_eq!(event.kind, DaemonEventKind::CaptureUpdated);
    assert_eq!(event.id.as_deref(), Some(id.as_str()));

    let (st, again) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(ocr)).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(again["body"], expected);
    assert!(
        rx.try_recv().is_err(),
        "no-op OCR retry must not emit capture_updated"
    );
    let on_disk =
        std::fs::read_to_string(paths.root.join(again["rel_path"].as_str().unwrap())).unwrap();
    assert_eq!(on_disk.matches("## Text in Image").count(), 1);

    let (st, combo) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{id}"),
        Some(serde_json::json!({
            "body": "Updated pricing note.",
            "ocr_text": "Quokka Pro $49/mo\nAnnual billing saves 20%"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{combo}");
    assert_eq!(
        combo["body"],
        "Updated pricing note.\n\n## Text in Image\n\nQuokka Pro $49/mo\nAnnual billing saves 20%"
    );
    let event = rx.try_recv().unwrap();
    assert_eq!(event.kind, DaemonEventKind::CaptureUpdated);

    let (_, hits) = send_json(&app, "GET", "/api/search?q=quokka", None).await;
    assert_eq!(hits[0]["id"], id.as_str(), "{hits}");
    let out = mcp_search(&paths, "quokka annual billing").await;
    assert!(out.contains(&id), "{out}");
}

#[tokio::test]
async fn spaces_add_and_delete_reassigns_to_inbox() {
    let (_tmp, app, _paths) = test_app();
    let (st, spaces) = send_json(
        &app,
        "POST",
        "/api/spaces",
        Some(serde_json::json!({"name": "Design Systems", "description": "tokens"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        spaces
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["slug"] == "design-systems")
    );
    let (st, err) = send_json(
        &app,
        "POST",
        "/api/spaces",
        Some(serde_json::json!({"name": "design systems"})),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(err["code"], "conflict");

    let (_, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Token naming", "intent": "x", "space": "design-systems", "skip_enrich": true
        })),
    )
    .await;
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

    let (st, _) = send_json(&app, "DELETE", "/api/spaces/inbox", None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, spaces) = send_json(&app, "DELETE", "/api/spaces/design-systems", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !spaces
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["slug"] == "design-systems")
    );
    let inbox = spaces
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["slug"] == "inbox")
        .unwrap();
    assert_eq!(inbox["count"], 1);
    let (_, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
    assert_eq!(got["frontmatter"]["space"], "inbox");
    let (st, _) = send_json(&app, "DELETE", "/api/spaces/nope", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn recall_finds_an_x_article_by_url_even_with_a_different_saved_title() {
    let (_tmp, app, _) = test_app();
    let (_, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
        "content":"Companies are now fully bought in", "intent":"Agency pricing",
        "source_url":"https://twitter.com/author/status/123?s=20", "title":"Old title", "capture_type":"article", "skip_enrich":true
    }))).await;
    let (status, _) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
        "content":"> Companies are now fully bought in", "intent":"Separate highlight", "capture_type":"note",
        "source_url":"https://x.com/author/status/123", "skip_enrich":true
    }))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, hit) = send_json(
        &app,
        "POST",
        "/api/v1/recall/source",
        Some(serde_json::json!({
            "url":"https://x.com/author/status/123?t=tracking&s=46"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hit["id"], item["frontmatter"]["id"]);
    assert_eq!(hit["intent"], "Agency pricing");
    let (_, other) = send_json(
        &app,
        "POST",
        "/api/v1/recall/source",
        Some(serde_json::json!({
            "url":"https://x.com/author/status/124"
        })),
    )
    .await;
    assert!(other.is_null());
}

#[tokio::test]
async fn preview_rejects_non_urls_and_flags_duplicates_offline() {
    let (_tmp, app, _paths) = test_app();
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/preview",
        Some(serde_json::json!({"url": "not a url"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let (_, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "http://127.0.0.1:9/article?utm_source=a", "intent": "read later", "skip_enrich": true
        })),
    )
    .await;
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
    let (st, prev) = send_json(
        &app,
        "POST",
        "/api/preview",
        Some(serde_json::json!({"url": "http://127.0.0.1:9/article/"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{prev}");
    assert_eq!(prev["already_saved_id"], id.as_str());
    assert_eq!(prev["capture_type"], "link");
    assert!(prev["suggested_space"].is_string());
}

#[test]
fn watcher_sync_handles_external_add_edit_delete() {
    let tmp = TempDir::new().unwrap();
    let cfg = init_vault(tmp.path()).unwrap();
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    let idx = BrainIndex::open(&paths.index_db).unwrap();

    let file = paths.captures_dir.join("01EXTERNAL-note.md");
    std::fs::write(&file, "---\nid: 01EXTERNAL\ntype: note\ntitle: Obsidian note\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: written in obsidian\n---\n\nfirst draft about kerning").unwrap();
    assert_eq!(
        sync_capture_path(&paths, &idx, &file).unwrap(),
        PathChange::Upserted("01EXTERNAL".into())
    );
    assert_eq!(idx.search("kerning", None, None, 5).unwrap().len(), 1);

    std::fs::write(&file, "---\nid: 01EXTERNAL\ntype: note\ntitle: Obsidian note\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: written in obsidian\npinned: true\n---\n\nsecond draft about ligatures").unwrap();
    sync_capture_path(&paths, &idx, &file).unwrap();
    assert!(idx.search("kerning", None, None, 5).unwrap().is_empty());
    assert!(idx.search("ligatures", None, None, 5).unwrap()[0].pinned);

    std::fs::remove_file(&file).unwrap();
    assert_eq!(
        sync_capture_path(&paths, &idx, &file).unwrap(),
        PathChange::Removed(vec!["01EXTERNAL".into()])
    );
    assert_eq!(idx.count().unwrap(), 0);
    assert_eq!(
        sync_capture_path(&paths, &idx, &file).unwrap(),
        PathChange::Removed(vec![])
    );

    let other = paths.root.join("thatthing.toml");
    assert_eq!(
        sync_capture_path(&paths, &idx, &other).unwrap(),
        PathChange::Ignored
    );
}

async fn read_sse_events(
    body: &mut axum::body::BodyDataStream,
    count: usize,
) -> Vec<(String, DaemonEvent)> {
    let mut buf = String::new();
    let mut events = Vec::new();
    while events.len() < count {
        let chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
            .await
            .expect("SSE event within 5s")
            .expect("stream still open")
            .unwrap();
        buf.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(end) = buf.find("\n\n") {
            let frame: String = buf.drain(..end + 2).collect();
            let field = |name: &str| {
                frame
                    .lines()
                    .find_map(|l| l.strip_prefix(name))
                    .map(str::to_string)
            };
            if let (Some(kind), Some(data)) = (field("event: "), field("data: ")) {
                events.push((kind, serde_json::from_str(&data).unwrap()));
            }
        }
    }
    events
}

#[tokio::test]
async fn events_stream_starts_connected_and_recovers_from_lag() {
    let tmp = TempDir::new().unwrap();
    let cfg = init_vault(tmp.path()).unwrap();
    let state = test_state(VaultPaths::from_root(&cfg.vault_dir).root, None);
    let app = build_app(state.clone());
    state.emit(DaemonEventKind::SpacesChanged, None);

    let foreign = HttpRequest::get("/api/events")
        .header("host", "evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(foreign).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let req = HttpRequest::get("/api/events")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut body = resp.into_body().into_data_stream();

    let total = EVENT_BUFFER as u64 + 10;
    for i in 0..total {
        state.emit(DaemonEventKind::CaptureUpdated, Some(format!("cap-{i}")));
    }
    let first_two = read_sse_events(&mut body, 2).await;
    assert_eq!(first_two[0].0, "connected");
    assert_eq!(
        first_two[0].1,
        DaemonEvent {
            kind: DaemonEventKind::Connected,
            id: None,
            agent: None,
            revision: 1,
        }
    );
    assert_eq!(first_two[1].0, "vault_reindexed");
    assert_eq!(first_two[1].1.revision, total + 1);

    state.emit(DaemonEventKind::CaptureUpdated, Some("cap-fresh".into()));
    let next = read_sse_events(&mut body, 1).await;
    assert_eq!(next[0].0, "capture_updated");
    assert_eq!(next[0].1.id.as_deref(), Some("cap-fresh"));
    assert_eq!(next[0].1.revision, total + 2);

    drop(state);
    let tail = tokio::time::timeout(Duration::from_secs(2), body.next()).await;
    assert!(
        tail.is_ok(),
        "SSE stream should terminate once DaemonState is dropped"
    );
    assert!(tail.unwrap().is_none(), "expected EOF after EventBus drop");
}

#[tokio::test]
async fn graph_links_access_and_group_filters_over_http() {
    let (_tmp, app, _paths) = test_app();
    let save = |body: serde_json::Value| {
        let app = app.clone();
        async move {
            let (st, item) = send_json(&app, "POST", "/api/capture", Some(body)).await;
            assert_eq!(st, StatusCode::OK, "{item}");
            item["frontmatter"]["id"].as_str().unwrap().to_string()
        }
    };
    let hook = save(serde_json::json!({
        "content": "Cold open hook", "intent": "hooks", "space": "video-editing",
        "group": "Storytelling/Hooks", "media_category": "Tweet", "skip_enrich": true
    }))
    .await;
    let pricing = save(serde_json::json!({
        "content": "Pricing grid", "intent": "pricing", "space": "building", "skip_enrich": true,
        "links": [{"target": hook, "reason": "same pattern"}]
    }))
    .await;

    let (_, listed) = send_json(&app, "GET", "/api/captures?group=storytelling", None).await;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["group"], "storytelling/hooks");
    assert_eq!(listed[0]["link_count"], 1);
    let (_, listed) = send_json(&app, "GET", "/api/captures?media_category=tweet", None).await;
    assert_eq!(listed[0]["id"], hook.as_str());
    let (_, hits) = send_json(
        &app,
        "GET",
        "/api/search?q=cold&group=storytelling/hooks",
        None,
    )
    .await;
    assert_eq!(hits[0]["id"], hook.as_str());
    let (_, hits) = send_json(&app, "GET", "/api/search?q=cold&group=color", None).await;
    assert!(hits.as_array().unwrap().is_empty());

    let (st, acc) = send_json(&app, "POST", &format!("/api/captures/{hook}/access"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        (acc["access_count"].as_u64(), acc["agent_reads"].as_u64()),
        (Some(1), Some(0))
    );
    let (st, _) = send_json(&app, "POST", "/api/captures/NOPE/access", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, g) = send_json(&app, "GET", "/api/brain/graph", None).await;
    assert_eq!(st, StatusCode::OK, "{g}");
    assert_eq!(
        (g["root"].as_str(), g["total_links"].as_u64()),
        (Some("brain"), Some(1))
    );
    let node = |g: &serde_json::Value, id: &str| {
        g["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(node(&g, &hook)["access_count"], 1);
    let (_, g) = send_json(
        &app,
        "GET",
        "/api/brain/graph?root=space:video-editing&include_captures=false",
        None,
    )
    .await;
    assert_eq!(g["nodes"][0]["id"], "group:video-editing/storytelling");
    assert_eq!(g["cross_area_anchors"][0]["space"], "building");
    let (_, g) = send_json(
        &app,
        "GET",
        "/api/brain/graph?root=group:video-editing/storytelling/hooks",
        None,
    )
    .await;
    assert_eq!(g["nodes"][0]["id"], hook.as_str());
    assert_eq!(g["breadcrumbs"].as_array().unwrap().len(), 4);
    let (st, _) = send_json(&app, "GET", "/api/brain/graph?root=lobe:x", None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = send_json(&app, "GET", "/api/brain/graph?root=space:nope", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, item) = send_json(
        &app,
        "POST",
        &format!("/api/captures/{hook}/links"),
        Some(serde_json::json!({"target": "building", "target_kind": "space"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    assert_eq!(item["frontmatter"]["links"][0]["source"], "user");
    let (st, _) = send_json(
        &app,
        "POST",
        &format!("/api/captures/{hook}/links"),
        Some(serde_json::json!({"target": hook})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = send_json(
        &app,
        "POST",
        &format!("/api/captures/{hook}/links"),
        Some(serde_json::json!({"target": "NOPE"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (_, related) = send_json(&app, "GET", &format!("/api/captures/{hook}/related"), None).await;
    assert_eq!(related[0]["hit"]["id"], pricing.as_str());
    assert_eq!(related[0]["explicit_link"]["reason"], "same pattern");
    let (st, item) = send_json(
        &app,
        "DELETE",
        &format!("/api/captures/{hook}/links/{pricing}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let (_, got) = send_json(&app, "GET", &format!("/api/captures/{pricing}"), None).await;
    assert!(got["frontmatter"].get("links").is_none(), "{got}");
    let (st, _) = send_json(
        &app,
        "DELETE",
        &format!("/api/captures/{hook}/links/{pricing}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = send_json(
        &app,
        "DELETE",
        &format!("/api/captures/{hook}/links/building?target_kind=space"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, patched) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{pricing}"),
        Some(serde_json::json!({
            "group": "Plans / Annual", "media_category": "UI Design", "links": [hook]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{patched}");
    assert_eq!(patched["frontmatter"]["group"], "plans/annual");
    assert_eq!(patched["frontmatter"]["media_category"], "ui-design");
    assert_eq!(patched["frontmatter"]["links"][0]["target"], hook.as_str());
    let (_, patched) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{pricing}"),
        Some(serde_json::json!({"group": "", "media_category": ""})),
    )
    .await;
    assert!(
        patched["frontmatter"].get("group").is_none()
            && patched["frontmatter"].get("media_category").is_none()
    );
}

struct AxisEmbedder;
const AXES: &[&[&str]] = &[
    &["hook", "retention", "cold open"],
    &["pricing", "billing"],
    &["sourdough", "bread"],
];

#[async_trait::async_trait]
impl thatthing_index::Embedder for AxisEmbedder {
    fn model_id(&self) -> &str {
        "test-axes"
    }
    fn dim(&self) -> usize {
        AXES.len() + 1
    }
    fn semantic_floor(&self) -> f32 {
        0.35
    }
    fn semantic_margin(&self) -> f32 {
        0.12
    }
    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let lower = text.to_lowercase();
        let mut v: Vec<f32> = AXES
            .iter()
            .map(|words| words.iter().filter(|w| lower.contains(*w)).count() as f32)
            .collect();
        v.push(0.2);
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        Ok(v.into_iter().map(|x| x / norm).collect())
    }
}

pub(crate) async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(v) = check().await {
            return v;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn live_daemon_auto_links_and_serves_the_brain_graph() {
    let tmp = TempDir::new().unwrap();
    let cfg = init_vault(tmp.path()).unwrap();
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    let state = test_state(paths.root.clone(), None);
    assert!(
        state
            .semantic
            .set(Arc::new(SemanticEngine::new(Arc::new(AxisEmbedder))))
            .is_ok()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = build_app(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let http = reqwest::Client::new();
    let get = |path: String| {
        let (http, base) = (http.clone(), base.clone());
        async move {
            let resp = http.get(format!("{base}{path}")).send().await.unwrap();
            (
                resp.status().as_u16(),
                resp.json::<serde_json::Value>().await.unwrap_or_default(),
            )
        }
    };
    let post = |path: String, body: serde_json::Value| {
        let (http, base) = (http.clone(), base.clone());
        async move {
            let resp = http
                .post(format!("{base}{path}"))
                .json(&body)
                .send()
                .await
                .unwrap();
            (
                resp.status().as_u16(),
                resp.json::<serde_json::Value>().await.unwrap_or_default(),
            )
        }
    };
    let mcp = |id: u64, tool: &'static str, args: serde_json::Value| async move {
        let (st, resp) = post(
            "/mcp".into(),
            serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}}),
        )
        .await;
        assert_eq!(st, 200);
        assert!(resp["result"]["isError"].is_null(), "{resp}");
        serde_json::from_str::<serde_json::Value>(
            resp["result"]["content"][0]["text"].as_str().unwrap(),
        )
        .unwrap()
    };
    let embedded = |n: u64| async move {
        (get("/api/status".into()).await.1["embedded_count"].as_u64() == Some(n)).then_some(())
    };

    let (st, a) = post(
        "/api/capture".into(),
        serde_json::json!({
            "content": "Cold open hook with a retention spike", "intent": "hook reference",
            "space": "video-editing", "group": "storytelling/hooks", "media_category": "tweet", "skip_enrich": true
        }),
    )
    .await;
    assert_eq!(st, 200, "{a}");
    let a = a["frontmatter"]["id"].as_str().unwrap().to_string();
    eventually("first capture embedded", || embedded(1)).await;
    eventually("first decisions pass", || {
        let idle = state.decision_slots.available_permits() == MAX_BACKGROUND_DECISIONS;
        async move { idle.then_some(()) }
    })
    .await;

    // Similarity is measured against the library's mean, which needs at least three captures.
    let (_, c) = post(
        "/api/capture".into(),
        serde_json::json!({
            "content": "Sourdough bread starter schedule", "intent": "weekend", "space": "personal", "skip_enrich": true
        }),
    )
    .await;
    let c = c["frontmatter"]["id"].as_str().unwrap().to_string();
    eventually("second capture embedded", || embedded(2)).await;

    let (mut events, _) = state.events.subscribe_with_revision();
    let (_, b) = post(
        "/api/capture".into(),
        serde_json::json!({
            "content": "Onboarding checklist that opens with a hook for retention", "intent": "activation",
            "space": "building", "skip_enrich": true
        }),
    )
    .await;
    let b = b["frontmatter"]["id"].as_str().unwrap().to_string();

    let links = eventually("auto link on B", || {
        let b = b.clone();
        async move {
            let (_, item) = get(format!("/api/captures/{b}")).await;
            item["frontmatter"]["links"]
                .as_array()
                .filter(|l| !l.is_empty())
                .cloned()
        }
    })
    .await;
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!(links[0]["target"], a.as_str());
    assert_eq!(links[0]["source"], "auto");
    assert_eq!(links[0]["reason"], "similar idea in video-editing");
    assert!(links[0]["weight"].as_f64().unwrap() > 0.9);
    let on_disk = read_capture_by_id(&paths, &b).unwrap().unwrap();
    assert_eq!(on_disk.frontmatter.links[0].source, LinkSource::Auto);
    eventually("capture_updated for the auto link", || {
        let found = std::iter::from_fn(|| events.try_recv().ok()).any(|e| {
            e.kind == DaemonEventKind::CaptureUpdated && e.id.as_deref() == Some(b.as_str())
        });
        async move { found.then_some(()) }
    })
    .await;
    eventually("all captures embedded", || embedded(3)).await;
    let (_, item) = get(format!("/api/captures/{c}")).await;
    assert!(item["frontmatter"].get("links").is_none(), "{item}");
    assert!(
        BrainIndex::open(&paths.index_db)
            .unwrap()
            .embedding_job(&b, "test-axes")
            .unwrap()
            .is_none()
    );

    let (st, g) = get("/api/brain/graph?root=brain".into()).await;
    assert_eq!(st, 200, "{g}");
    assert_eq!(
        (g["total_captures"].as_u64(), g["total_links"].as_u64()),
        (Some(3), Some(1))
    );
    assert!(
        g["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["source"] == "space:building"
                && e["target"] == "space:video-editing"
                && e["cross_area"] == true)
    );
    assert!(
        g["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["source"] == b.as_str()
                && e["target"] == a.as_str()
                && e["link_source"] == "auto")
    );
    let (_, g) = get("/api/brain/graph?root=space:video-editing".into()).await;
    assert_eq!(g["nodes"][0]["id"], "group:video-editing/storytelling");
    assert_eq!(g["nodes"][0]["has_children"], true);
    assert_eq!(g["cross_area_anchors"][0]["space"], "building");
    let (_, g) = get("/api/brain/graph?root=group:video-editing/storytelling/hooks".into()).await;
    assert_eq!(g["nodes"][0]["id"], a.as_str());
    assert_eq!(g["breadcrumbs"][3]["label"], "Hooks");
    assert_eq!(g["cross_area_anchors"][0]["edge_count"], 1);

    let (_, rel) = get(format!("/api/captures/{a}/related?limit=5")).await;
    let rel = rel.as_array().unwrap();
    assert_eq!(rel.len(), 1, "{rel:?}");
    assert_eq!(rel[0]["hit"]["id"], b.as_str());
    assert!(rel[0]["similarity"].as_f64().unwrap() > 0.9);
    assert_eq!(rel[0]["explicit_link"]["source"], "auto");

    let (st, item) = post(
        format!("/api/captures/{a}/links"),
        serde_json::json!({"target": c, "reason": "weekend hook"}),
    )
    .await;
    assert_eq!(st, 200, "{item}");
    let (_, rel) = get(format!("/api/captures/{a}/related")).await;
    assert_eq!(rel[0]["hit"]["id"], c.as_str());
    let resp = http
        .delete(format!("{base}/api/captures/{a}/links/{c}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let resp = http
        .delete(format!("{base}/api/captures/{a}/links/{c}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 404);

    let got = mcp(1, "brain_get", serde_json::json!({"id": a})).await;
    assert_eq!(got["activity"]["agent_reads"], 1);
    assert_eq!(got["links"][0]["target"], b.as_str());
    let linked = mcp(
        2,
        "brain_link",
        serde_json::json!({"source_id": c, "target": "building", "target_kind": "space", "reason": "bread for the team"}),
    )
    .await;
    assert_eq!(linked["link"]["source"], "agent");
    let related = mcp(3, "brain_related", serde_json::json!({"id": b})).await;
    assert_eq!(related["semantic"], true);
    assert_eq!(related["results"][0]["id"], a.as_str());
    let graph = mcp(4, "brain_graph", serde_json::json!({"root": "brain"})).await;
    assert_eq!(graph["total_links"], 2);
    let (_, acc) = post(format!("/api/captures/{a}/access"), serde_json::json!({})).await;
    assert_eq!(
        (acc["access_count"].as_u64(), acc["agent_reads"].as_u64()),
        (Some(2), Some(1))
    );
    let (_, g) = get("/api/brain/graph".into()).await;
    let node_a = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == a.as_str())
        .unwrap()
        .clone();
    let node_c = g["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == c.as_str())
        .unwrap()
        .clone();
    assert_eq!(node_a["agent_reads"], 1);
    assert!(node_a["maturity"].as_f64().unwrap() > node_c["maturity"].as_f64().unwrap());

    server.abort();
}

type SeenDecisions = Arc<std::sync::Mutex<Vec<(HeaderMap, serde_json::Value)>>>;

async fn spawn_mock_decisions(
    screenshot_gate: Option<tokio::sync::watch::Receiver<bool>>,
) -> (String, SeenDecisions) {
    let seen: SeenDecisions = Arc::default();
    let record = seen.clone();
    let decide = move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
        let record = record.clone();
        let gate = screenshot_gate.clone();
        async move {
            let is_shot = body["questions"].get("image_category").is_some();
            if is_shot && let Some(mut rx) = gate {
                let _ = rx.wait_for(|open| *open).await;
            }
            let mut answers = serde_json::json!({
                "space": { "choice": "reading", "confidence": 0.94 },
                "group": { "choice": "reading/storytelling", "confidence": 0.9 },
                "is_inspiration": { "probability": 0.88 },
                "is_actionable": { "probability": 0.1 },
                "connect_space:instagram-content": { "probability": 0.86 },
                "connect_space:building": { "probability": 0.2 }
            });
            for id in body["questions"]
                .as_object()
                .map(|q| q.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
            {
                if id == "image_category" {
                    answers[id.as_str()] =
                        serde_json::json!({ "choice": "ui-design", "confidence": 0.9 });
                } else if id.starts_with("connect_cap:") {
                    answers[id.as_str()] = serde_json::json!({ "probability": 0.83 });
                }
            }
            record.lock().unwrap().push((headers, body));
            Json(serde_json::json!({ "answers": answers }))
        }
    };
    let app = Router::new().route("/v1beta/decisions", post(decide));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1beta/decisions"), seen)
}

#[tokio::test]
async fn background_decisions_route_screenshots_and_connect_areas() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = init_vault(tmp.path()).unwrap();
    cfg.spaces.push(SpaceDef {
        slug: "instagram-content".into(),
        name: "Instagram Content".into(),
        description: "Reels, carousels and captions for the Instagram page.".into(),
    });
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    save_config(&paths, &cfg).unwrap();
    let (shot_gate_tx, shot_gate_rx) = tokio::sync::watch::channel(false);
    let (endpoint, seen) = spawn_mock_decisions(Some(shot_gate_rx)).await;
    let thresholds = thatthing_index::DecisionThresholds::from_config(&cfg.decisions);
    let gemini = thatthing_index::RemoteDecisionsEngine::gemini(
        &endpoint,
        "gemini-decision-1",
        Some("test-key".into()),
        thresholds,
    )
    .unwrap();
    let engine = thatthing_index::FallbackDecisionEngine::new(
        Arc::new(gemini),
        LocalDecisionsEngine::new(thresholds),
    );
    let state = DaemonState::new(paths.root.clone(), None).with_decisions(Arc::new(engine));
    assert!(
        state
            .semantic
            .set(Arc::new(SemanticEngine::new(Arc::new(AxisEmbedder))))
            .is_ok()
    );
    let app = build_app(state.clone());
    let (_, status) = send_json(&app, "GET", "/api/status", None).await;
    assert_eq!(status["decisions_provider"], "gemini-decisions");

    let (st, article) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Storytelling article: the cold open hook that keeps readers going",
            "intent": "storytelling reference", "space": "reading", "group": "storytelling", "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{article}");
    let article_id = article["frontmatter"]["id"].as_str().unwrap().to_string();
    let article = eventually("article linked to Instagram Content", || {
        let found = read_capture_by_id(&paths, &article_id)
            .unwrap()
            .filter(|i| !i.frontmatter.links.is_empty());
        async move { found }
    })
    .await;
    assert_eq!(article.frontmatter.space, "reading");
    assert_eq!(article.frontmatter.links[0].target, "instagram-content");
    assert_eq!(
        article.frontmatter.links[0].target_kind,
        LinkTargetKind::Space
    );
    // Capture neighbours are judged against the library's mean, which needs three captures.
    let (st, other) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Sourdough bread starter schedule", "intent": "weekend",
            "space": "personal", "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{other}");
    eventually("article and note embedded", || {
        let n = BrainIndex::open(&paths.index_db)
            .unwrap()
            .embedding_count("test-axes")
            .unwrap();
        async move { (n >= 2).then_some(()) }
    })
    .await;

    let (mut events, _) = state.events.subscribe_with_revision();
    let (st, shot) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Screenshot", "intent": "hook layout",
            "attachment_base64": "iVBORw0KGgo=", "attachment_ext": "png", "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{shot}");
    assert_eq!(shot["frontmatter"]["space"], "inbox");
    assert!(shot["frontmatter"].get("media_category").is_none());
    let shot_id = shot["frontmatter"]["id"].as_str().unwrap().to_string();

    shot_gate_tx.send(true).unwrap();

    let item = eventually("screenshot routed by Decisions", || {
        let found = read_capture_by_id(&paths, &shot_id)
            .unwrap()
            .filter(|i| i.frontmatter.media_category.is_some() && i.frontmatter.links.len() >= 2);
        async move { found }
    })
    .await;
    let fm = &item.frontmatter;
    assert_eq!(
        (
            fm.space.as_str(),
            fm.group.as_deref(),
            fm.media_category.as_deref()
        ),
        ("reading", Some("storytelling"), Some("ui-design"))
    );
    assert!(
        fm.tags.contains(&"inspiration".to_string()),
        "{:?}",
        fm.tags
    );
    let space_link = fm
        .links
        .iter()
        .find(|l| l.target_kind == LinkTargetKind::Space)
        .expect("space link");
    assert_eq!(
        (space_link.target.as_str(), space_link.reason.as_deref()),
        ("instagram-content", Some("Connected to Instagram Content"))
    );
    let cap_link = fm
        .links
        .iter()
        .find(|l| l.target_kind == LinkTargetKind::Capture)
        .expect("capture link");
    assert_eq!(cap_link.target, article_id);
    assert!(
        cap_link
            .reason
            .as_deref()
            .unwrap()
            .starts_with("Related to "),
        "{cap_link:?}"
    );
    assert!(fm.links.iter().all(|l| l.source == LinkSource::Auto));
    eventually("capture_updated for the screenshot", || {
        let found = std::iter::from_fn(|| events.try_recv().ok()).any(|e| {
            e.kind == DaemonEventKind::CaptureUpdated && e.id.as_deref() == Some(shot_id.as_str())
        });
        async move { found.then_some(()) }
    })
    .await;

    let requests = seen.lock().unwrap().clone();
    let (headers, body) = requests
        .iter()
        .find(|(_, b)| b["questions"].get("image_category").is_some())
        .expect("screenshot request");
    assert_eq!(headers.get("x-goog-api-key").unwrap(), "test-key");
    assert_eq!(body["model"], "gemini-decision-1");
    assert_eq!(body["input"][1]["inline_data"]["mime_type"], "image/png");
    assert!(
        body["questions"]
            .get(format!("connect_cap:{article_id}").as_str())
            .is_some()
    );

    let (_, g) = send_json(&app, "GET", "/api/brain/graph?root=brain", None).await;
    let edges = g["edges"].as_array().unwrap();
    assert!(
        edges
            .iter()
            .any(|e| e["source"] == shot_id.as_str() && e["target"] == "space:instagram-content"),
        "{g}"
    );
    assert!(
        edges
            .iter()
            .any(|e| e["source"] == shot_id.as_str() && e["target"] == article_id.as_str()),
        "{g}"
    );

    let before = seen.lock().unwrap().len();
    let ocr = serde_json::json!({ "ocr_text": "Sign in  Continue  Settings" });
    send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{shot_id}"),
        Some(ocr.clone()),
    )
    .await;
    eventually("decisions after OCR", || {
        let n = seen.lock().unwrap().len();
        async move { (n > before).then_some(()) }
    })
    .await;
    let last = seen.lock().unwrap().last().unwrap().1.clone();
    assert!(
        last["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Sign in"),
        "{last}"
    );
    let before = seen.lock().unwrap().len();
    send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{shot_id}"),
        Some(ocr),
    )
    .await;

    let (st, again) = send_json(
        &app,
        "POST",
        &format!("/api/captures/{}/analyze", &shot_id[..20]),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{again}");
    assert_eq!(again["frontmatter"]["id"], shot_id.as_str());
    assert_eq!(
        seen.lock().unwrap().len(),
        before + 1,
        "only the analyze call reached the API"
    );
    let (st, _) = send_json(&app, "POST", "/api/captures/NOPE/analyze", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, moved) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{shot_id}"),
        Some(serde_json::json!({ "space": "inbox" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{moved}");
    assert_eq!(moved["frontmatter"]["space"], "inbox");
    assert_eq!(moved["frontmatter"]["confidence"], 1.0);
    let (st, reanalyzed) = send_json(
        &app,
        "POST",
        &format!("/api/captures/{shot_id}/analyze"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reanalyzed}");
    assert_eq!(
        reanalyzed["frontmatter"]["space"], "inbox",
        "explicit PATCH to inbox must not be overwritten"
    );
}

#[test]
fn connect_all_only_touches_installed_apps() {
    let home = TempDir::new().unwrap();
    std::fs::create_dir_all(home.path().join("Library/Application Support/Claude")).unwrap();
    let results = connect_harnesses(home.path(), "all", "/bin/thing", "/vault");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].harness, HarnessId::ClaudeDesktop);
    assert!(
        home.path()
            .join("Library/Application Support/Claude/claude_desktop_config.json")
            .exists()
    );

    let one = connect_harnesses(home.path(), "cursor", "/bin/thing", "/vault");
    assert!(one[0].error.is_none());
    assert!(home.path().join(".cursor/mcp.json").exists());
    assert!(safe_attachment_name("01ABC.png"));
    assert!(!safe_attachment_name("../x.png"));
    assert!(!safe_attachment_name("a/b.png"));
}

fn write_exec(dir: &std::path::Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let src = dir.join(format!(".{name}.src"));
    std::fs::write(&src, body).unwrap();
    let dst = dir.join(name);
    let _ = std::fs::remove_file(&dst);
    assert!(
        std::process::Command::new("/bin/cp")
            .arg(&src)
            .arg(&dst)
            .status()
            .unwrap()
            .success()
    );
    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn mock_claude_cli(bin: &std::path::Path, state: &std::path::Path) {
    let s = state.display();
    write_exec(
        bin,
        "claude",
        &format!(
            r#"#!/bin/sh
case "$1" in
  --version) echo "2.1.0 (Claude Code)" ;;
  auth) if [ -f "{s}/logged_in" ]; then echo '{{"loggedIn": true, "authMethod": "claude.ai"}}'; else echo '{{"loggedIn": false}}'; exit 1; fi ;;
  -p)
    cat > "{s}/prompt.txt"
    echo '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Open on "}}]}}}}'
    echo '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"motion [1]."}}]}}}}'
    echo '{{"type":"result","subtype":"success","is_error":false,"result":"Open on motion [1]."}}' ;;
esac
"#
        ),
    );
}

fn bridge_app(
    bin: &std::path::Path,
    t3_url: Option<String>,
) -> (TempDir, Router, VaultPaths, DaemonState) {
    let tmp = TempDir::new().unwrap();
    let mut cfg = init_vault(tmp.path()).unwrap();
    cfg.agent_bridge = thatthing_protocol::AgentBridgeConfig {
        t3_code_mcp_url: t3_url,
        probe_timeout_secs: 15,
        ask_timeout_secs: 30,
        ..Default::default()
    };
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    save_config(&paths, &cfg).unwrap();
    let mut opts = BridgeOptions::new(cfg.agent_bridge.clone(), &paths.root);
    opts.search_dirs = Some(vec![bin.to_path_buf()]);
    let state =
        test_state(paths.root.clone(), None).with_agent_bridge(Arc::new(AgentBridge::new(opts)));
    (tmp, build_app(state.clone()), paths, state)
}

fn harness<'a>(all: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    all.as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn harness_status_is_cached_until_recheck() {
    let bin = TempDir::new().unwrap();
    mock_claude_cli(bin.path(), bin.path());
    let (_tmp, app, _paths, _st) = bridge_app(bin.path(), None);

    let (st, all) = send_json(&app, "GET", "/api/harnesses/status", None).await;
    assert_eq!(st, StatusCode::OK, "{all}");
    let claude = harness(&all, "claude");
    assert_eq!(claude["installed"], true);
    assert_eq!(claude["protocol"], "claude_cli");
    assert_eq!(claude["auth_state"], "unauthenticated");
    assert_eq!(claude["login_command"], "claude auth login");
    assert_eq!(harness(&all, "codex")["installed"], false);
    assert_eq!(harness(&all, "t3-code")["installed"], false);

    std::fs::write(bin.path().join("logged_in"), "").unwrap();
    let (_, cached) = send_json(&app, "GET", "/api/harnesses/status", None).await;
    assert_eq!(harness(&cached, "claude")["auth_state"], "unauthenticated");
    let (st, fresh) = send_json(&app, "POST", "/api/harnesses/recheck", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(harness(&fresh, "claude")["auth_state"], "authenticated");
    let (_, after) = send_json(&app, "GET", "/api/harnesses/status", None).await;
    assert_eq!(harness(&after, "claude")["auth_state"], "authenticated");
}

async fn read_ask_stream(
    app: &Router,
    body: serde_json::Value,
) -> Vec<(String, serde_json::Value)> {
    let req = HttpRequest::builder()
        .method("POST")
        .uri("/api/ask")
        .header("host", "127.0.0.1:47821")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut stream = resp.into_body().into_data_stream();
    let (mut buf, mut out) = (String::new(), Vec::new());
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .expect("ask event within 30s")
            .expect("stream open")
            .unwrap();
        buf.push_str(std::str::from_utf8(&chunk).unwrap());
        while let Some(end) = buf.find("\n\n") {
            let frame: String = buf.drain(..end + 2).collect();
            let field = |name: &str| {
                frame
                    .lines()
                    .find_map(|l| l.strip_prefix(name))
                    .map(str::to_string)
            };
            if let (Some(kind), Some(data)) = (field("event: "), field("data: ")) {
                let done = kind == "done" || kind == "error";
                out.push((kind, serde_json::from_str(&data).unwrap()));
                if done {
                    return out;
                }
            }
        }
    }
}

#[tokio::test]
async fn ask_streams_grounded_sources_then_the_answer() {
    let bin = TempDir::new().unwrap();
    mock_claude_cli(bin.path(), bin.path());
    std::fs::write(bin.path().join("logged_in"), "").unwrap();
    let (_tmp, app, _paths, _st) = bridge_app(bin.path(), None);
    let save = |body: serde_json::Value| {
        let app = app.clone();
        async move {
            let (st, item) = send_json(&app, "POST", "/api/capture", Some(body)).await;
            assert_eq!(st, StatusCode::OK, "{item}");
            item["frontmatter"]["id"].as_str().unwrap().to_string()
        }
    };
    let pricing = save(serde_json::json!({
        "content": "Pricing grid with three tiers", "intent": "pricing", "space": "building", "skip_enrich": true
    }))
    .await;
    let hook = save(serde_json::json!({
        "content": "Cold open hook: start on motion", "intent": "hooks", "space": "video-editing", "skip_enrich": true,
        "links": [{"target": pricing, "reason": "same pattern"}]
    }))
    .await;

    let direct = read_ask_stream(&app, serde_json::json!({"query":"cold open hook"})).await;
    assert_eq!(direct[0].1["hits"].as_array().unwrap().len(), 1);
    let events = read_ask_stream(
        &app,
        serde_json::json!({"query": "cold open hook", "include_related": true}),
    )
    .await;
    let kinds: Vec<&str> = events.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, ["sources", "delta", "delta", "done"], "{events:?}");
    let sources = &events[0].1;
    assert_eq!(sources["type"], "sources");
    assert_eq!(
        (sources["harness"].as_str(), sources["protocol"].as_str()),
        (Some("claude"), Some("claude_cli"))
    );
    let ids: Vec<&str> = sources["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [hook.as_str(), pricing.as_str()],
        "search hit first, then its 1-hop linked neighbor"
    );
    let text: String = events
        .iter()
        .filter(|(k, _)| k == "delta")
        .map(|(_, v)| v["text"].as_str().unwrap())
        .collect();
    assert_eq!(text, "Open on \n\nmotion [1].");
    assert_eq!(events[3].1["full_text"], text.as_str());
    assert_eq!(events[3].1["harness"], "claude");
    let prompt = std::fs::read_to_string(bin.path().join("prompt.txt")).unwrap();
    assert!(
        prompt.contains("Question: cold open hook")
            && prompt.contains(&hook)
            && prompt.contains(&pricing)
    );

    let events = read_ask_stream(
        &app,
        serde_json::json!({"query": "summarize", "capture_ids": [&pricing[..12], pricing]}),
    )
    .await;
    assert_eq!(
        source_ids(&events),
        [pricing.as_str()],
        "deduplicated, exactly the requested captures by default"
    );
    let events = read_ask_stream(
        &app,
        serde_json::json!({"query": "summarize", "capture_ids": [&pricing], "include_related": true}),
    )
    .await;
    assert_eq!(
        source_ids(&events),
        [pricing.as_str(), hook.as_str()],
        "include_related adds the incoming link"
    );

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/ask",
        Some(serde_json::json!({"query": "   "})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, err) = send_json(
        &app,
        "POST",
        "/api/ask",
        Some(serde_json::json!({"query": "q", "harness": "nope"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/ask",
        Some(serde_json::json!({"query": "q", "harness": "codex"})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "codex is not installed");
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/ask",
        Some(serde_json::json!({"query": "q", "capture_ids": ["NOPE"]})),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

fn source_ids(events: &[(String, serde_json::Value)]) -> Vec<String> {
    assert_eq!(events[0].0, "sources", "{events:?}");
    events[0].1["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn ask_follow_ups_keep_history_and_stay_scoped() {
    let bin = TempDir::new().unwrap();
    mock_claude_cli(bin.path(), bin.path());
    std::fs::write(bin.path().join("logged_in"), "").unwrap();
    let (_tmp, app, _paths, _st) = bridge_app(bin.path(), None);
    let save = |body: serde_json::Value| {
        let app = app.clone();
        async move {
            let (st, item) = send_json(&app, "POST", "/api/capture", Some(body)).await;
            assert_eq!(st, StatusCode::OK, "{item}");
            item["frontmatter"]["id"].as_str().unwrap().to_string()
        }
    };
    let pricing = save(serde_json::json!({
        "content": "Pricing grid with three tiers", "intent": "pricing", "space": "building", "skip_enrich": true
    }))
    .await;
    let filler =
        "Later sections cover color grading and audio mixing at length for long form edits. "
            .repeat(4);
    let hook = save(serde_json::json!({
        "content": format!("Cold open hook. {filler}Start on a gimbal push-in."),
        "intent": "hooks", "space": "video-editing", "skip_enrich": true,
        "links": [{"target": pricing, "reason": "same pattern"}]
    }))
    .await;
    let teaser = save(serde_json::json!({
        "content": "Teaser trailer hook: tease the reveal", "intent": "hooks", "space": "video-editing", "skip_enrich": true,
        "links": [{"target": hook, "reason": "both hooks"}]
    }))
    .await;
    let prompt = || std::fs::read_to_string(bin.path().join("prompt.txt")).unwrap();

    let selection_only = read_ask_stream(
        &app,
        serde_json::json!({
            "query":"pricing", "selection":"Companies are now fully bought in"
        }),
    )
    .await;
    assert!(source_ids(&selection_only).is_empty());
    let selected_prompt = prompt();
    assert!(selected_prompt.contains("Companies are now fully bought in"));
    assert!(!selected_prompt.contains("brain_get") && !selected_prompt.contains(&pricing));

    let alone = read_ask_stream(&app, serde_json::json!({"query": "which of those?"})).await;
    assert!(
        source_ids(&alone).is_empty(),
        "a bare follow-up matches nothing"
    );
    let history = serde_json::json!([
        {"question": "old one", "answer": "dropped"},
        {"question": "pricing?", "answer": "Three tiers [1]."},
        {"question": "x", "answer": "y"},
        {"question": "what hooks did I save?", "answer": "A cold open [1] and a teaser [2]."}
    ]);
    let events = read_ask_stream(
        &app,
        serde_json::json!({"query": "which of those?", "history": history, "space": "video-editing"}),
    )
    .await;
    let ids = source_ids(&events);
    assert!(
        ids.contains(&hook) && ids.contains(&teaser) && !ids.contains(&pricing),
        "history finds the topic, space excludes the linked pricing capture: {ids:?}"
    );
    let p = prompt();
    let conv = p.find("<conversation>").expect("conversation in prompt");
    assert!(conv < p.find("Question: which of those?").unwrap());
    assert!(
        p.contains("User: what hooks did I save?\nAssistant: A cold open [1] and a teaser [2].")
    );
    assert!(!p.contains("old one"), "only the last three turns are sent");
    assert!(
        !p.contains("brain_get"),
        "Space filters must also constrain the agent"
    );

    let events = read_ask_stream(
        &app,
        serde_json::json!({"query": "which one has a gimbal?", "capture_ids": [&hook, &teaser]}),
    )
    .await;
    assert_eq!(
        source_ids(&events),
        [hook.clone(), teaser.clone()],
        "prior sources exactly, no linked expansion"
    );
    let snippet = events[0].1["hits"][0]["snippet"].as_str().unwrap();
    assert!(
        snippet.starts_with('…') && snippet.contains("gimbal push-in"),
        "the snippet is focused on the question, not the opening: {snippet}"
    );
    let p = prompt();
    assert!(p.contains("Answer only from these sources."));
    assert!(
        !p.contains("brain_get"),
        "scoped asks do not point at tools"
    );
    assert!(!p.contains(&pricing));

    let events = read_ask_stream(
        &app,
        serde_json::json!({
            "query": "which of those?", "capture_ids": [&teaser], "include_related": true,
            "space": "video-editing"
        }),
    )
    .await;
    assert_eq!(
        source_ids(&events),
        [teaser.clone(), hook.clone()],
        "one hop only, inside the space"
    );
    let events = read_ask_stream(
        &app,
        serde_json::json!({
            "query": "which of those?", "capture_ids": [&teaser, &hook], "include_related": true,
            "limit": 2
        }),
    )
    .await;
    assert_eq!(
        source_ids(&events),
        [teaser.clone(), hook.clone()],
        "the total limit caps related captures"
    );
    let events = read_ask_stream(
        &app,
        serde_json::json!({"query": "q", "capture_ids": [&pricing, &hook], "space": "building"}),
    )
    .await;
    assert_eq!(
        source_ids(&events),
        [pricing],
        "requested captures outside the space are dropped"
    );
    let too_many: Vec<String> = (0..21).map(|_| hook.clone()).collect();
    let (st, _) = send_json(
        &app,
        "POST",
        "/api/ask",
        Some(serde_json::json!({"query": "q", "capture_ids": too_many})),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[derive(Clone, Default)]
struct T3Calls(Arc<std::sync::Mutex<Vec<serde_json::Value>>>);

async fn spawn_t3_mock() -> (String, T3Calls) {
    async fn mcp(State(calls): State<T3Calls>, Json(req): Json<serde_json::Value>) -> Response {
        let result = match req["method"].as_str().unwrap_or("") {
            "initialize" => {
                serde_json::json!({"protocolVersion": "2024-11-05", "serverInfo": {"name": "t3", "version": "1.0"}})
            }
            "tools/list" => {
                serde_json::json!({"tools": [{"name": "t3_thread_create", "inputSchema": {"properties": {"title": {}, "prompt": {}, "projectId": {}}}}]})
            }
            "tools/call" => {
                calls.0.lock().unwrap().push(req["params"].clone());
                serde_json::json!({"structuredContent": {"threadId": "thr_1", "threadUrl": "t3code://thread/thr_1"}})
            }
            _ => return StatusCode::ACCEPTED.into_response(),
        };
        Json(serde_json::json!({"jsonrpc": "2.0", "id": req["id"], "result": result}))
            .into_response()
    }
    let calls = T3Calls::default();
    let app = Router::new()
        .route("/mcp", post(mcp))
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, calls)
}

#[tokio::test]
async fn handoff_to_t3_records_the_thread_once_per_capture() {
    let (t3_url, calls) = spawn_t3_mock().await;
    let bin = TempDir::new().unwrap();
    let (_tmp, app, paths, st) = bridge_app(bin.path(), Some(t3_url));
    let mut ids = Vec::new();
    for content in ["Agent memory design", "Vector index notes"] {
        let (code, item) = send_json(
            &app,
            "POST",
            "/api/capture",
            Some(
                serde_json::json!({"content": content, "intent": "research", "skip_enrich": true}),
            ),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        ids.push(item["frontmatter"]["id"].as_str().unwrap().to_string());
    }
    let (mut events, _) = st.events.subscribe_with_revision();

    let body = serde_json::json!({"capture_ids": [&ids[0][..12], ids[1], ids[0]], "instruction": "Prototype this", "project_id": "p1"});
    let (code, resp) = send_json(&app, "POST", "/api/handoff", Some(body.clone())).await;
    assert_eq!(code, StatusCode::OK, "{resp}");
    assert_eq!(resp["harness"], "t3-code");
    assert_eq!(resp["launched"], true);
    assert_eq!(resp["thread_id"], "thr_1");
    assert_eq!(resp["thread_url"], "t3code://thread/thr_1");
    assert_eq!(resp["handoffs_recorded"], 2);
    assert!(resp["prompt"].as_str().unwrap().contains(&ids[1]));
    let sent = calls.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["arguments"]["projectId"], "p1");

    for id in &ids {
        let ev = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (ev.kind, ev.id.as_deref()),
            (DaemonEventKind::CaptureUpdated, Some(id.as_str()))
        );
        let (_, item) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
        let handoffs = item["frontmatter"]["handoffs"].as_array().unwrap();
        assert_eq!(handoffs.len(), 1);
        assert_eq!(
            (
                handoffs[0]["harness"].as_str(),
                handoffs[0]["thread_id"].as_str()
            ),
            (Some("t3-code"), Some("thr_1"))
        );
        let markdown =
            std::fs::read_to_string(paths.root.join(item["rel_path"].as_str().unwrap())).unwrap();
        assert!(markdown.contains("handoffs:") && markdown.contains("thr_1"));
        let indexed = BrainIndex::open(&paths.index_db)
            .unwrap()
            .handoffs(id)
            .unwrap();
        assert_eq!(indexed.len(), 1);
        assert_eq!(
            indexed[0].thread_url.as_deref(),
            Some("t3code://thread/thr_1")
        );
    }

    let (_, again) = send_json(&app, "POST", "/api/handoff", Some(body)).await;
    assert_eq!(again["handoffs_recorded"], 0);
    assert_eq!(
        BrainIndex::open(&paths.index_db)
            .unwrap()
            .handoffs(&ids[0])
            .unwrap()
            .len(),
        1
    );

    let bad = [
        (
            serde_json::json!({"capture_ids": [], "instruction": "x"}),
            StatusCode::BAD_REQUEST,
        ),
        (
            serde_json::json!({"capture_ids": [ids[0]], "instruction": "  "}),
            StatusCode::BAD_REQUEST,
        ),
        (
            serde_json::json!({"capture_ids": ["NOPE"], "instruction": "x"}),
            StatusCode::NOT_FOUND,
        ),
        (
            serde_json::json!({"capture_ids": [ids[0]], "instruction": "x", "harness": "claude"}),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (body, want) in bad {
        let (code, err) = send_json(&app, "POST", "/api/handoff", Some(body.clone())).await;
        assert_eq!(code, want, "{body} -> {err}");
    }
}

async fn spawn_sync_server() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = thatthing_server::build_state_from_env(dir.path().to_path_buf(), base.clone())
        .await
        .unwrap();
    let router = thatthing_server::build_router(state);
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (dir, base)
}

#[tokio::test]
async fn sync_register_unlocks_the_key_and_runs_a_first_sync() {
    let (_server_dir, base) = spawn_sync_server().await;
    let (_tmp, paths) = {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        (tmp, VaultPaths::from_root(&cfg.vault_dir))
    };
    let state = test_state(paths.root.clone(), None);
    let app = build_app(state.clone());
    let (_, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({"content": "Synced from the app", "intent": "sync", "skip_enrich": true})),
    )
    .await;
    let rel_path = item["rel_path"].as_str().unwrap().to_string();

    let passphrase = "correct horse battery staple";
    let (code, bytes, _) = send(
        &app,
        "POST",
        "/api/sync/register",
        Some(serde_json::json!({"server_url": format!("{base}/"), "passphrase": passphrase})),
    )
    .await;
    let raw = String::from_utf8(bytes).unwrap();
    assert_eq!(code, StatusCode::OK, "{raw}");
    let resp: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let cfg = thatthing_core::load_config(&paths).unwrap();
    assert_eq!(resp["synced"], true);
    assert!(resp["warning"].is_null());
    assert_eq!(resp["server_url"], base.as_str());
    assert_eq!(resp["device_id"], cfg.device_id.as_str());
    assert_eq!(resp["vault_id"], cfg.sync.vault_id.as_deref().unwrap());
    assert!(resp["latest_rev"].is_i64());
    let token = cfg.sync.auth_token.clone().unwrap();
    assert!(
        !raw.contains(passphrase) && !raw.contains(&token),
        "no secrets in the response"
    );
    assert!(
        !std::fs::read_to_string(&paths.config_file)
            .unwrap()
            .contains(passphrase)
    );
    assert!(
        state.vault_key.lock().await.is_some(),
        "key unlocked in memory"
    );
    let (_, status) = send_json(&app, "GET", "/api/status", None).await;
    assert_eq!(status["sync"]["pending_changes"], 0, "{status}");

    let other = TempDir::new().unwrap();
    let mut cfg_b = init_vault(other.path()).unwrap();
    let paths_b = VaultPaths::from_root(other.path());
    let engine_b = SyncEngine::new(paths_b.clone()).with_secret_store(SecretStore::Disabled);
    let reg_b = engine_b
        .register_device(&mut cfg_b, &base, cfg.sync.vault_id.clone())
        .await
        .unwrap();
    let key_b = VaultKey::derive_from_passphrase(passphrase, &reg_b.key_salt_b64).unwrap();
    engine_b.sync_once(&cfg_b, &key_b).await.unwrap();
    assert!(
        std::fs::read_to_string(paths_b.root.join(&rel_path))
            .unwrap()
            .contains("Synced from the app")
    );

    for (body, needle) in [
        (
            serde_json::json!({"server_url": "file:///etc/passwd", "passphrase": "p"}),
            "http or https",
        ),
        (
            serde_json::json!({"server_url": "http://user:hunter2@127.0.0.1:1/", "passphrase": "p"}),
            "credentials",
        ),
        (
            serde_json::json!({"server_url": base, "passphrase": "   "}),
            "passphrase is required",
        ),
    ] {
        let (code, err) = send_json(&app, "POST", "/api/sync/register", Some(body)).await;
        assert_eq!(code, StatusCode::BAD_REQUEST);
        let msg = err["error"].as_str().unwrap();
        assert!(msg.contains(needle) && !msg.contains("hunter2"), "{msg}");
    }
}

#[tokio::test]
async fn sync_register_reports_a_failed_first_sync_as_a_warning() {
    async fn register(
        Json(req): Json<thatthing_protocol::RegisterDeviceRequest>,
    ) -> Json<thatthing_protocol::RegisterDeviceResponse> {
        Json(thatthing_protocol::RegisterDeviceResponse {
            auth_token: "tok-should-not-leak".into(),
            vault_id: req.vault_id,
            key_salt_b64: req.key_salt_b64,
            latest_rev: 7,
        })
    }
    let app = Router::new()
        .route("/v1/devices/register", post(register))
        .route(
            "/v1/sync/changes",
            get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let (_tmp, daemon, _paths) = test_app();
    let (code, bytes, _) = send(
        &daemon,
        "POST",
        "/api/sync/register",
        Some(serde_json::json!({"server_url": base, "vault_id": "v1", "passphrase": "pw-should-not-leak"})),
    )
    .await;
    let raw = String::from_utf8(bytes).unwrap();
    assert_eq!(code, StatusCode::OK, "{raw}");
    let resp: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(resp["synced"], false);
    assert_eq!(resp["vault_id"], "v1");
    assert_eq!(resp["latest_rev"], 7);
    assert!(
        resp["warning"]
            .as_str()
            .unwrap()
            .contains("first sync failed")
    );
    assert!(!raw.contains("tok-should-not-leak") && !raw.contains("pw-should-not-leak"));
}

#[tokio::test]
async fn capture_accepts_large_base64_bodies_while_other_routes_keep_the_default_cap() {
    let (_tmp, app, _paths) = test_app();
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.resize(2_800_000, 0);
    let b64 = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&png)
    };
    assert!(b64.len() > 2_621_440 + 1_000_000);
    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Big screenshot", "intent": "large attachment",
            "attachment_base64": b64, "attachment_ext": "png", "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    assert_eq!(item["frontmatter"]["type"], "screenshot");

    let (st, _) = send_json(
        &app,
        "POST",
        "/api/classify/preview",
        Some(serde_json::json!({
            "content": "x".repeat(3 * 1024 * 1024), "intent": ""
        })),
    )
    .await;
    assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn unregister_mcp_removes_ours_only_and_rejects_unknown_harnesses() {
    let (_tmp, app, _paths, state) = test_app_with_state();
    let home = state.harness_home().unwrap();
    std::fs::create_dir_all(home.join(".cursor")).unwrap();
    std::fs::write(
        home.join(".cursor/mcp.json"),
        r#"{"mcpServers":{"github":{"command":"gh-mcp"}}}"#,
    )
    .unwrap();

    let (st, reg) = send_json(
        &app,
        "POST",
        "/api/harnesses/register-mcp",
        Some(serde_json::json!({"harness": "cursor"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reg}");
    let read = || -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap())
            .unwrap()
    };
    assert!(read()["mcpServers"]["thatthing"].is_object());

    let (st, out) = send_json(
        &app,
        "POST",
        "/api/harnesses/unregister-mcp",
        Some(serde_json::json!({"harness": "cursor"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(
        (out["unregistered"].as_str(), out["removed"].as_bool()),
        (Some("cursor"), Some(true))
    );
    assert!(read()["mcpServers"].get("thatthing").is_none());
    assert_eq!(read()["mcpServers"]["github"]["command"], "gh-mcp");

    let (st, again) = send_json(
        &app,
        "POST",
        "/api/harnesses/unregister-mcp",
        Some(serde_json::json!({"harness": "cursor"})),
    )
    .await;
    assert_eq!(
        (st, again["removed"].as_bool()),
        (StatusCode::OK, Some(false))
    );
    for bad in ["nope", "all", ""] {
        let (st, err) = send_json(
            &app,
            "POST",
            "/api/harnesses/unregister-mcp",
            Some(serde_json::json!({"harness": bad})),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}: {err}");
        assert!(err["error"].as_str().unwrap().contains("unknown harness"));
    }
}

#[tokio::test]
async fn mcp_http_brain_get_emits_agent_read_and_shows_in_activity() {
    let (_tmp, app, _paths, _state) = test_app_with_state();
    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Cold open hook list", "intent": "hooks", "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

    let events = HttpRequest::get("/api/events")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    let mut body = app
        .clone()
        .oneshot(events)
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "connected");

    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "brain_get", "arguments": {"id": id}}});
    let (st, reply) = send_json(&app, "POST", "/mcp?agent=claude-code", Some(call)).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );

    let got = read_sse_events(&mut body, 1).await.remove(0);
    assert_eq!(got.0, "agent_read");
    assert_eq!(
        (got.1.id.as_deref(), got.1.agent.as_deref()),
        (Some(id.as_str()), Some("claude-code"))
    );
    assert_eq!(serde_json::to_value(&got.1).unwrap()["kind"], "agent_read");

    let missing = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": {"name": "brain_get", "arguments": {"id": "NOPE"}}});
    send_json(&app, "POST", "/mcp", Some(missing)).await;
    let (st, _) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{id}"),
        Some(serde_json::json!({"pinned": true})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let next = read_sse_events(&mut body, 1).await.remove(0);
    assert_eq!(
        next.0, "capture_updated",
        "failed brain_get must not emit agent_read before next event"
    );
    let (st, _) = send_json(&app, "POST", &format!("/api/captures/{id}/access"), None).await;
    assert_eq!(st, StatusCode::OK);

    let (st, rows) = send_json(
        &app,
        "GET",
        &format!("/api/activity?capture_id={}", &id[..id.len() - 2]),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rows}");
    assert_eq!(rows[0]["capture_id"], id.as_str());
    assert_eq!(
        (
            rows[0]["access_count"].as_u64(),
            rows[0]["agent_reads"].as_u64()
        ),
        (Some(2), Some(1))
    );
    assert_eq!(rows[0]["last_agent"], "claude-code");
    assert_eq!(
        rows[0]["agent_counts"],
        serde_json::json!({"claude-code": 1})
    );
    let (_, by_agent) =
        send_json(&app, "GET", "/api/activity?agent=claude-code&limit=5", None).await;
    assert_eq!(by_agent.as_array().unwrap().len(), 1);
    let (_, none) = send_json(&app, "GET", "/api/activity?agent=cursor", None).await;
    assert_eq!(none, serde_json::json!([]));
    let (st, _) = send_json(&app, "GET", "/api/activity?capture_id=ZZZZ", None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (_, hits) = send_json(&app, "GET", "/api/captures", None).await;
    let hit = hits
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == id.as_str())
        .unwrap()
        .clone();
    assert_eq!(
        (hit["agent_reads"].as_u64(), hit["last_agent"].as_str()),
        (Some(1), Some("claude-code"))
    );
}

#[tokio::test]
async fn mcp_http_session_retains_client_info_across_requests() {
    let (_tmp, app, _paths, _state) = test_app_with_state();
    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Retention hooks note", "intent": "hooks", "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

    let post_mcp = |sid: Option<&str>, body: serde_json::Value| {
        let app = app.clone();
        let sid = sid.map(str::to_string);
        async move {
            let mut builder = HttpRequest::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "127.0.0.1:47821")
                .header("content-type", "application/json");
            if let Some(sid) = sid {
                builder = builder.header("Mcp-Session-Id", sid);
            }
            let req = builder.body(Body::from(body.to_string())).unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let returned_sid = resp
                .headers()
                .get("mcp-session-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            (status, returned_sid, json)
        }
    };

    let init = |client: &str| {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": client, "version": "1.0" }
            }
        })
    };
    let get_call = || {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "brain_get", "arguments": { "id": id } }
        })
    };

    let (st, codex_sid, _) = post_mcp(None, init("codex")).await;
    assert_eq!(st, StatusCode::OK);
    let codex_sid = codex_sid.expect("codex Mcp-Session-Id");

    let (st, claude_sid, _) = post_mcp(None, init("claude-code")).await;
    assert_eq!(st, StatusCode::OK);
    let claude_sid = claude_sid.expect("claude Mcp-Session-Id");
    assert_ne!(codex_sid, claude_sid);

    let (st, _, reply) = post_mcp(Some(&codex_sid), get_call()).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );

    let (st, _, reply) = post_mcp(Some(&claude_sid), get_call()).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );

    let (st, rows) = send_json(&app, "GET", &format!("/api/activity?capture_id={id}"), None).await;
    assert_eq!(st, StatusCode::OK, "{rows}");
    assert_eq!(rows[0]["agent_reads"].as_u64(), Some(2));
    assert_eq!(rows[0]["last_agent"], "claude-code");
    assert_eq!(
        rows[0]["agent_counts"],
        serde_json::json!({ "claude-code": 1, "codex": 1 })
    );

    let (st, idle_sid, _) = post_mcp(None, init("cursor")).await;
    assert_eq!(st, StatusCode::OK);
    let idle_sid = idle_sid.expect("cursor Mcp-Session-Id");

    for i in 0..MAX_MCP_SESSIONS {
        if i % 64 == 0 {
            let (st, _, _) = post_mcp(
                Some(&codex_sid),
                serde_json::json!({"jsonrpc": "2.0", "id": 10 + i, "method": "tools/list", "params": {}}),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
        }
        let (st, _, _) = post_mcp(None, init(&format!("client-{i}"))).await;
        assert_eq!(st, StatusCode::OK);
    }

    let (st, _, reply) = post_mcp(Some(&codex_sid), get_call()).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );

    let (st, _, _) = post_mcp(Some(&idle_sid), get_call()).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let req = HttpRequest::builder()
        .method("GET")
        .uri("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("accept", "text/event-stream")
        .header("Mcp-Session-Id", &idle_sid)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let req = HttpRequest::builder()
        .method("DELETE")
        .uri("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("Mcp-Session-Id", &idle_sid)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let req = HttpRequest::builder()
        .method("GET")
        .uri("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("accept", "text/event-stream")
        .header("Mcp-Session-Id", &codex_sid)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::OK
    );
    let req = HttpRequest::builder()
        .method("DELETE")
        .uri("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("Mcp-Session-Id", &codex_sid)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    let (st, _, _) = post_mcp(Some(&codex_sid), get_call()).await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    let (st, rows) = send_json(&app, "GET", &format!("/api/activity?capture_id={id}"), None).await;
    assert_eq!(st, StatusCode::OK, "{rows}");
    assert_eq!(rows[0]["agent_reads"].as_u64(), Some(3));
    assert_eq!(
        rows[0]["agent_counts"],
        serde_json::json!({ "claude-code": 1, "codex": 2 })
    );
}

#[tokio::test]
async fn mcp_http_space_crud_emits_spaces_changed_sse() {
    let (_tmp, app, _paths, _state) = test_app_with_state();

    let events = HttpRequest::get("/api/events")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    let mut body = app
        .clone()
        .oneshot(events)
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "connected");

    let create = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "brain_space_create",
            "arguments": { "name": "Design Systems", "description": "UI notes" }
        }
    });
    let (st, reply) = send_json(&app, "POST", "/mcp", Some(create)).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "spaces_changed");

    let delete = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "brain_space_delete",
            "arguments": { "slug": "design-systems" }
        }
    });
    let (st, reply) = send_json(&app, "POST", "/mcp", Some(delete)).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "spaces_changed");
}

#[tokio::test]
async fn spaces_notify_requires_loopback_peer_address() {
    let (_tmp, app, _paths, _state) = test_app_with_state();

    let req = HttpRequest::builder()
        .method("POST")
        .uri("/api/spaces/notify")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let mut remote_req = HttpRequest::builder()
        .method("POST")
        .uri("/api/spaces/notify")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    remote_req
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(
            "203.0.113.5:54321".parse::<std::net::SocketAddr>().unwrap(),
        ));
    assert_eq!(
        app.clone().oneshot(remote_req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let events = HttpRequest::get("/api/events")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    let mut body = app
        .clone()
        .oneshot(events)
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "connected");

    let mut local_req = HttpRequest::builder()
        .method("POST")
        .uri("/api/spaces/notify")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    local_req
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(
            "127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap(),
        ));
    assert_eq!(
        app.clone().oneshot(local_req).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "spaces_changed");
}

#[tokio::test]
async fn profile_http_and_mcp_emit_profile_changed_and_notify_requires_loopback() {
    let (_tmp, app, _paths, _state) = test_app_with_state();

    let (st, initial) = send_json(&app, "GET", "/api/profile", None).await;
    assert_eq!(st, StatusCode::OK, "{initial}");
    assert_eq!(initial["exists"], false);
    assert_eq!(initial["interview_prompt_version"], "v1");
    assert!(
        initial["harness_snippet"]
            .as_str()
            .unwrap()
            .contains("brain_profile_get")
    );

    let events = HttpRequest::get("/api/events")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    let mut body = app
        .clone()
        .oneshot(events)
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "connected");

    let (st, saved) = send_json(
        &app,
        "PUT",
        "/api/profile",
        Some(serde_json::json!({
            "content": "# About Me\n\n## Focus & Projects\n- Building That Thing"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{saved}");
    assert_eq!(saved["exists"], true);
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "profile_changed");

    let call = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "brain_profile_update",
            "arguments": {
                "mode": "append_section",
                "section": "Communication",
                "entry": "Keep replies concise"
            }
        }
    });
    let (st, reply) = send_json(&app, "POST", "/mcp", Some(call)).await;
    assert_eq!(st, StatusCode::OK, "{reply}");
    assert!(
        reply["result"]["isError"].as_bool() != Some(true),
        "{reply}"
    );
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "profile_changed");

    let mut remote_req = HttpRequest::builder()
        .method("POST")
        .uri("/api/profile/notify")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    remote_req
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(
            "203.0.113.9:54321".parse::<std::net::SocketAddr>().unwrap(),
        ));
    assert_eq!(
        app.clone().oneshot(remote_req).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let mut local_req = HttpRequest::builder()
        .method("POST")
        .uri("/api/profile/notify")
        .header("host", "127.0.0.1:47821")
        .body(Body::empty())
        .unwrap();
    local_req
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(
            "127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap(),
        ));
    assert_eq!(
        app.clone().oneshot(local_req).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(read_sse_events(&mut body, 1).await[0].0, "profile_changed");
}

#[tokio::test]
async fn security_guards_origin_host_http_attachment_path_blank_title_and_agent_read_peer() {
    let (_tmp, app, paths, _state) = test_app_with_state();

    let no_host = HttpRequest::get("/api/health").body(Body::empty()).unwrap();
    assert_eq!(
        app.clone().oneshot(no_host).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let bad_origin = HttpRequest::get("/api/health")
        .header("host", "127.0.0.1:47821")
        .header("origin", "https://evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(bad_origin).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let mcp_foreign_host = HttpRequest::post("/mcp")
        .header("host", "evil.example")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.clone()
            .oneshot(mcp_foreign_host)
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let mcp_bad_origin = HttpRequest::post("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("origin", "https://evil.example")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(mcp_bad_origin).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let (st, err) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "steal",
            "intent": "",
            "attachment_path": "/etc/hosts",
            "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");

    let (st, item) = send_json(
        &app,
        "POST",
        "/api/capture",
        Some(serde_json::json!({
            "content": "Security note", "intent": "", "space": "design", "group": "tokens", "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{item}");
    let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

    let (st, err) = send_json(
        &app,
        "PATCH",
        &format!("/api/captures/{id}"),
        Some(serde_json::json!({ "title": "   " })),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");

    let no_peer = HttpRequest::post(format!("/api/captures/{id}/agent-read"))
        .header("host", "127.0.0.1:47821")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"agent":"claude"}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(no_peer).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let (st, _) = send_json(&app, "DELETE", "/api/spaces/design", None).await;
    assert_eq!(st, StatusCode::OK);
    let moved = read_capture_by_id(&paths, &id).unwrap().unwrap();
    assert_eq!(moved.frontmatter.space, "inbox");
    assert_eq!(moved.frontmatter.group, None);
}

#[tokio::test]
async fn mcp_delete_terminates_open_sse_stream_and_notification_init_has_no_session() {
    let (_tmp, app, _paths, _state) = test_app_with_state();

    let notif = HttpRequest::post("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","method":"initialize","params":{}}"#,
        ))
        .unwrap();
    let resp = app.clone().oneshot(notif).await.unwrap();
    assert!(resp.headers().get("mcp-session-id").is_none());

    let init = HttpRequest::post("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#))
        .unwrap();
    let resp = app.clone().oneshot(init).await.unwrap();
    let sid = resp.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_string();

    let sse_req = HttpRequest::get("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("accept", "text/event-stream")
        .header("Mcp-Session-Id", &sid)
        .body(Body::empty())
        .unwrap();
    let sse_resp = app.clone().oneshot(sse_req).await.unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut body = sse_resp.into_body().into_data_stream();

    let del = HttpRequest::delete("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("Mcp-Session-Id", &sid)
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(del).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );

    let end = tokio::time::timeout(Duration::from_secs(2), body.next()).await;
    assert!(
        end.is_ok(),
        "GET /mcp SSE stream should close on DELETE /mcp"
    );
    assert!(end.unwrap().is_none(), "expected EOF after DELETE /mcp");
}

#[test]
fn watcher_batch_rename_preserves_embeddings_and_activity() {
    let tmp = TempDir::new().unwrap();
    let cfg = init_vault(tmp.path()).unwrap();
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    let idx = BrainIndex::open(&paths.index_db).unwrap();
    let canon = std::fs::canonicalize(&paths.root).ok();

    let old_path = paths.captures_dir.join("01RENAME-a-old.md");
    let new_path = paths.captures_dir.join("01RENAME-z-new.md");
    let content = "---\nid: 01RENAME\ntype: note\ntitle: Rename test\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: test\n---\n\nbody";
    std::fs::write(&old_path, content).unwrap();
    assert_eq!(
        sync_capture_path(&paths, &idx, &old_path).unwrap(),
        PathChange::Upserted("01RENAME".into())
    );
    idx.record_access("01RENAME", true, Some("claude")).unwrap();
    let job = idx.embedding_job("01RENAME", "m1").unwrap().unwrap();
    assert!(
        idx.upsert_embedding("01RENAME", "m1", &job.content_hash, &[1.0, 0.0])
            .unwrap()
    );

    std::fs::rename(&old_path, &new_path).unwrap();
    let changes = sync_capture_batch(&paths, &idx, canon.as_deref(), [old_path, new_path]);
    assert!(
        changes.contains(&PathChange::Upserted("01RENAME".into())),
        "{changes:?}"
    );
    assert_eq!(
        idx.rel_path_for_id("01RENAME").unwrap().as_deref(),
        Some("captures/01RENAME-z-new.md")
    );
    assert_eq!(
        idx.activity("01RENAME").unwrap(),
        (1, 1),
        "activity must survive rename"
    );
    assert_eq!(
        idx.embedding_count("m1").unwrap(),
        1,
        "embedding must survive rename"
    );
}

#[tokio::test]
async fn api_v1_parity_cursor_pagination_structured_errors_and_bearer_only_mcp() {
    let (_tmp, app, paths, _state) = test_app_with_state();

    let (st, v1_health) = send_json(&app, "GET", "/api/v1/health", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v1_health, serde_json::json!({"ok": true}));

    let mut created_ids = Vec::new();
    for i in 0..3 {
        let (st, item) = send_json(
            &app,
            "POST",
            "/api/v1/capture",
            Some(serde_json::json!({
                "content": format!("Paginated note {i}"),
                "intent": "pagination test",
                "skip_enrich": true
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{item}");
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
        created_ids.push(id.clone());
        let (st, _) = send_json(&app, "POST", &format!("/api/v1/captures/{id}/access"), None).await;
        assert_eq!(st, StatusCode::OK);
    }

    let (st, bytes, headers) =
        send_with_headers(&app, "GET", "/api/v1/captures?limit=2", None).await;
    assert_eq!(st, StatusCode::OK);
    let page1: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(page1.len(), 2);
    let cursor1 = headers
        .get("x-next-cursor")
        .expect("X-Next-Cursor header on partial page")
        .to_str()
        .unwrap()
        .to_string();

    let (st, page2) = send_json(
        &app,
        "GET",
        &format!("/api/v1/captures?limit=2&paginated=true&cursor={cursor1}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{page2}");
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert!(page2["next_cursor"].is_null());

    let (st, bad_cur) =
        send_json(&app, "GET", "/api/v1/captures?cursor=!!!not-valid!!!", None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_cur}");
    assert_eq!(bad_cur["code"], "invalid_cursor");
    assert!(bad_cur["error"].is_string());

    let (st, act1) = send_json(&app, "GET", "/api/v1/activity?limit=2&paginated=true", None).await;
    assert_eq!(st, StatusCode::OK, "{act1}");
    assert_eq!(act1["items"].as_array().unwrap().len(), 2);
    let act_cursor = act1["next_cursor"].as_str().expect("activity next_cursor");
    let (st, act2) = send_json(
        &app,
        "GET",
        &format!("/api/v1/activity?limit=2&paginated=true&cursor={act_cursor}"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{act2}");
    assert_eq!(act2["items"].as_array().unwrap().len(), 1);
    assert!(act2["next_cursor"].is_null());

    let mut cfg = thatthing_core::load_config(&paths).unwrap();
    cfg.mcp_http_token = Some("eng_mcp_secret_token".into());
    save_config(&paths, &cfg).unwrap();

    let query_only = HttpRequest::post("/mcp?token=eng_mcp_secret_token")
        .header("host", "127.0.0.1:47821")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(query_only).await.unwrap().status(),
        StatusCode::UNAUTHORIZED,
        "query-string ?token= must be rejected"
    );

    let bearer = HttpRequest::post("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("authorization", "Bearer eng_mcp_secret_token")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(bearer).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn named_tokens_pick_their_own_permissions_and_show_when_they_were_seen() {
    let tmp = TempDir::new().unwrap();
    let state = test_state(tmp.path().to_path_buf(), None);
    let paths = VaultPaths::from_root(tmp.path());
    let app = build_app(state);
    let zuko = thatthing_core::create_remote_client(&paths, "zuko").unwrap();
    std::fs::write(
        thatthing_mcp::policy::policy_path(&paths),
        "[profiles.zuko]\nwrite = true\nprofile = \"write\"\n",
    )
    .unwrap();

    let call = async |bearer: Option<&str>, remote: Option<&str>, tool: &str, args: Value| {
        let body = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}});
        let mut req = HttpRequest::post("/mcp?agent=admin")
            .header("host", "127.0.0.1:47821")
            .header("content-type", "application/json");
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        if let Some(name) = remote {
            req = req.header(thatthing_core::REMOTE_CLIENT_HEADER, name);
        }
        let response = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, headers, String::from_utf8(body.to_vec()).unwrap())
    };
    let edit = |text: &str| json!({"content": text});

    // The shared remote token keeps the default, read-only profile.
    let (status, _, out) = call(None, Some("default"), "brain_profile_update", edit("# Hi")).await;
    assert!(
        status.is_success() && out.contains("permission denied"),
        "{out}"
    );
    let (_, _, out) = call(
        Some(&zuko),
        Some("zuko"),
        "brain_profile_update",
        edit("# One"),
    )
    .await;
    assert!(!out.contains("permission denied"), "{out}");
    call(
        Some(&zuko),
        Some("zuko"),
        "brain_profile_update",
        edit("# Two"),
    )
    .await;
    let versions = thatthing_core::profile_versions(&paths).unwrap();
    assert_eq!(
        versions[0].replaced_by, "zuko",
        "?agent= must not rename it"
    );

    let (_, _, out) = call(Some(&zuko), Some("zuko"), "setup_status", json!({})).await;
    let reply: Value = serde_json::from_str(&out).unwrap();
    let report: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["connection"]["connected"], true);
    assert_eq!(report["connection"]["transport"], "remote");
    assert_eq!(report["connection"]["remote_client"], "zuko");
    assert_eq!(report["connection"]["shared_token"], false);
    assert_eq!(report["connection"]["profile"], "zuko");
    assert_eq!(report["connection"]["app"], "admin");
    assert_eq!(report["harnesses_scope"], "vault_host");
    assert!(report["scope_note"].is_string());
    let names: Vec<_> = report["remote_clients"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["name"].as_str().unwrap(), c["last_seen"].is_string()))
        .collect();
    assert_eq!(names, [("default", true), ("zuko", true)]);

    // With a daemon token set, both kinds of token still work and others get a challenge.
    let mut cfg = thatthing_core::load_config(&paths).unwrap();
    cfg.mcp_http_token = Some("eng_mcp_daemon".into());
    save_config(&paths, &cfg).unwrap();
    for token in [zuko.as_str(), "eng_mcp_daemon"] {
        let (status, ..) = call(Some(token), None, "brain_list_spaces", json!({})).await;
        assert_eq!(status, StatusCode::OK);
    }
    thatthing_core::revoke_remote_client(&paths, "zuko").unwrap();
    for (token, code) in [
        (Some(zuko.as_str()), "invalid_token"),
        (None, "missing_token"),
    ] {
        let (status, headers, body) = call(token, None, "brain_list_spaces", json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(
            headers["www-authenticate"]
                .to_str()
                .unwrap()
                .starts_with("Bearer")
        );
        assert!(body.contains(code), "{body}");
    }
    std::fs::write(paths.local_state_dir.join("remote-clients.json"), "{").unwrap();
    let (status, ..) = call(Some("eng_mcp_daemon"), None, "brain_list_spaces", json!({})).await;
    assert_eq!(status, StatusCode::OK, "a damaged list must not block this");
}

#[tokio::test]
async fn a_token_revoked_on_the_way_in_is_not_treated_as_a_local_caller() {
    let tmp = TempDir::new().unwrap();
    let app = build_app(test_state(tmp.path().to_path_buf(), None));
    let req = HttpRequest::post("/mcp")
        .header("host", "127.0.0.1:47821")
        .header("content-type", "application/json")
        .header("authorization", "Bearer eng_mcp_revoked")
        .header(thatthing_core::REMOTE_CLIENT_HEADER, "zuko")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        ))
        .unwrap();
    assert_eq!(
        app.oneshot(req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn focus_e2ee_sync_merges_two_devices_without_conflicts() {
    let (_server_dir, base) = spawn_sync_server().await;
    let passphrase = "focus sync e2ee test passphrase";

    // Device A ("Astra")
    let tmp_a = TempDir::new().unwrap();
    let mut cfg_a = init_vault(tmp_a.path()).unwrap();
    cfg_a.device_name = "Astra".into();
    let paths_a = VaultPaths::from_root(&cfg_a.vault_dir);
    save_config(&paths_a, &cfg_a).unwrap();
    let state_a = test_state(paths_a.root.clone(), None);
    let app_a = build_app(state_a.clone());

    let (code, _) = send_json(
        &app_a,
        "POST",
        "/api/sync/register",
        Some(serde_json::json!({ "server_url": base, "passphrase": passphrase })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let vault_id = thatthing_core::load_config(&paths_a)
        .unwrap()
        .sync
        .vault_id
        .unwrap();

    // Configure Focus on Astra and enable E2EE Focus sync.
    let mut focus_cfg = thatthing_protocol::FocusConfig {
        mode: thatthing_protocol::FocusMode::Active,
        sync_enabled: true,
        ..Default::default()
    };
    focus_cfg.projects.restricted_repos = vec!["thatthing".into()];
    focus_cfg.commitments[0].daily_target = 2;
    let (code, _) = send_json(
        &app_a,
        "PUT",
        "/api/focus/config",
        Some(serde_json::to_value(&focus_cfg).unwrap()),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert!(thatthing_core::synced_focus_config_path(&paths_a).exists());

    // Push config to E2EE server.
    let (code, _) = send_json(&app_a, "POST", "/api/sync", Some(serde_json::json!({}))).await;
    assert_eq!(code, StatusCode::OK);

    // Device B ("Decocereus") registers against the same E2EE vault and pulls config.
    let tmp_b = TempDir::new().unwrap();
    let mut cfg_b = init_vault(tmp_b.path()).unwrap();
    cfg_b.device_name = "Decocereus".into();
    let paths_b = VaultPaths::from_root(&cfg_b.vault_dir);
    save_config(&paths_b, &cfg_b).unwrap();
    let state_b = test_state(paths_b.root.clone(), None);
    let app_b = build_app(state_b.clone());

    let (code, reg_b) = send_json(
        &app_b,
        "POST",
        "/api/sync/register",
        Some(serde_json::json!({
            "server_url": base,
            "passphrase": passphrase,
            "vault_id": vault_id
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{reg_b}");
    let (code, status_b) = send_json(&app_b, "GET", "/api/focus/status", None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(status_b["sync_enabled"], true);
    assert_eq!(status_b["mode"], "active");

    // Both devices concurrently write turns, commitments, and a pass to their own per-device JSONL.
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (code, _) = send_json(
        &app_a,
        "POST",
        "/api/focus/turn",
        Some(serde_json::json!({
            "event_id": "astra-turn-1",
            "harness": "claude",
            "session_id": "s-a",
            "actor": "human",
            "canonical_repo_id": "thatthing",
            "observed_at_ms": now_ms - 15 * 60_000
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let (code, _) = send_json(
        &app_a,
        "POST",
        "/api/focus/log",
        Some(serde_json::json!({ "action": "done", "delta": 1, "event_id": "outreach-a-1" })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    let (code, _) = send_json(
        &app_b,
        "POST",
        "/api/focus/turn",
        Some(serde_json::json!({
            "event_id": "deco-turn-1",
            "harness": "codex",
            "session_id": "s-b",
            "actor": "human",
            "canonical_repo_id": "thatthing",
            "observed_at_ms": now_ms - 2 * 60_000
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let (code, _) = send_json(
        &app_b,
        "POST",
        "/api/focus/log",
        Some(serde_json::json!({ "action": "done", "delta": 1, "event_id": "outreach-b-1" })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let (code, _) = send_json(
        &app_b,
        "POST",
        "/api/focus/pass",
        Some(serde_json::json!({
            "scope": "repo",
            "target": "character-studio",
            "duration_minutes": 90,
            "reason": "Demo prep"
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    // Sync A -> server, B <-> server, A <- server: zero conflicts because logs are per-device.
    let (code, rep_a1) = send_json(&app_a, "POST", "/api/sync", Some(serde_json::json!({}))).await;
    assert_eq!(code, StatusCode::OK, "{rep_a1}");
    assert!(
        rep_a1["conflicts"].as_array().unwrap().is_empty(),
        "{rep_a1}"
    );
    let (code, rep_b) = send_json(&app_b, "POST", "/api/sync", Some(serde_json::json!({}))).await;
    assert_eq!(code, StatusCode::OK, "{rep_b}");
    assert!(rep_b["conflicts"].as_array().unwrap().is_empty(), "{rep_b}");
    let (code, rep_a2) = send_json(&app_a, "POST", "/api/sync", Some(serde_json::json!({}))).await;
    assert_eq!(code, StatusCode::OK, "{rep_a2}");
    assert!(
        rep_a2["conflicts"].as_array().unwrap().is_empty(),
        "{rep_a2}"
    );

    // Astra now sees 2/2 completed, Decocereus's pass, and turns from both devices.
    let (code, status_a) = send_json(&app_a, "GET", "/api/focus/status", None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(status_a["commitments"][0]["state"], "completed");
    assert_eq!(status_a["commitments"][0]["count"], 2);
    assert_eq!(status_a["active_passes"].as_array().unwrap().len(), 1);
    assert_eq!(status_a["active_passes"][0]["target"], "character-studio");

    let (code, diag_a) = send_json(&app_a, "GET", "/api/focus/diagnostics?limit=10", None).await;
    assert_eq!(code, StatusCode::OK);
    let devices: std::collections::BTreeSet<String> = diag_a["recent_turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["device_name"].as_str().map(str::to_string))
        .collect();
    assert!(devices.contains("Astra"), "{diag_a}");
    assert!(devices.contains("Decocereus"), "{diag_a}");

    // A subsequent turn on Astra in restricted `thatthing` is now unlocked by Decocereus's Done.
    let (code, turn_a2) = send_json(
        &app_a,
        "POST",
        "/api/focus/turn",
        Some(serde_json::json!({
            "event_id": "astra-turn-2",
            "harness": "claude",
            "session_id": "s-a",
            "actor": "human",
            "canonical_repo_id": "thatthing",
            "observed_at_ms": now_ms
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(turn_a2["decision"], "all_commitments_completed");
    assert!(turn_a2["directive"].is_null());
}

#[tokio::test]
async fn remote_api_enforces_user_configurable_per_client_space_and_write_policy() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = init_vault(tmp.path()).unwrap();
    let paths = VaultPaths::from_root(&cfg.vault_dir);
    cfg.mcp_http_token = Some("eng_mcp_owner0123456789abcdef0123456789".into());
    save_config(&paths, &cfg).unwrap();

    let state = test_state(paths.root.clone(), None);
    let app = build_app(state.clone());

    // Put one capture in `personal` and one in `agency` (both default spaces).

    let (code, personal_item) = send_json(
        &app,
        "POST",
        "/api/v1/capture",
        Some(serde_json::json!({
            "content": "Private journal note",
            "intent": "private",
            "space": "personal",
            "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let personal_id = personal_item["frontmatter"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, agency_item) = send_json(
        &app,
        "POST",
        "/api/v1/capture",
        Some(serde_json::json!({
            "content": "Agency client proposal",
            "intent": "agency",
            "space": "agency",
            "skip_enrich": true
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let agency_id = agency_item["frontmatter"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Create named client `decocereus` with read-only access restricted to `agency` and no profile.
    let deco_tok = thatthing_core::create_remote_client(&paths, "decocereus").unwrap();
    let mut policy = thatthing_mcp::policy::AgentPolicyFile::default();
    policy.profiles.insert(
        "decocereus".into(),
        thatthing_mcp::policy::AgentRule {
            read: true,
            write: false,
            delete: false,
            video: true,
            profile: thatthing_mcp::policy::ProfileAccess::None,
            spaces: vec!["agency".into()],
        },
    );
    thatthing_mcp::policy::save_policy_file(&paths, &policy).unwrap();

    let call_remote = |method: &str, uri: &str, token: &str, body: Option<serde_json::Value>| {
        let app = app.clone();
        let method = method.to_string();
        let uri = uri.to_string();
        let token = token.to_string();
        async move {
            let mut b = HttpRequest::builder()
                .method(method.as_str())
                .uri(&uri)
                .header("host", "mcp.thatthing.app")
                .header("authorization", format!("Bearer {token}"));
            let req = if let Some(val) = body {
                b = b.header("content-type", "application/json");
                b.body(Body::from(val.to_string())).unwrap()
            } else {
                b.body(Body::empty()).unwrap()
            };
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
                .await
                .unwrap();
            let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
            (status, json)
        }
    };

    // Scoped client sees only `agency` captures & spaces, never `personal`.
    let (status, captures) = call_remote("GET", "/api/v1/captures", &deco_tok, None).await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = captures
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["id"].as_str())
        .collect();
    assert_eq!(ids, vec![agency_id.as_str()]);

    let (status, _) = call_remote(
        "GET",
        &format!("/api/v1/captures/{personal_id}"),
        &deco_tok,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call_remote(
        "GET",
        &format!("/api/v1/captures/{agency_id}"),
        &deco_tok,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, daemon_status) = call_remote("GET", "/api/v1/status", &deco_tok, None).await;
    assert_eq!(status, StatusCode::OK);
    let slugs: Vec<&str> = daemon_status["space_counts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["slug"].as_str())
        .collect();
    assert_eq!(slugs, vec!["agency"]);
    assert_eq!(daemon_status["capture_count"], 1);

    // Scoped client blocked from profile, settings, and writes.
    assert_eq!(
        call_remote("GET", "/api/v1/profile", &deco_tok, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call_remote("GET", "/api/v1/config/settings", &deco_tok, None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call_remote(
            "POST",
            "/api/v1/capture",
            &deco_tok,
            Some(serde_json::json!({"content": "blocked", "intent": "blocked", "space": "agency", "skip_enrich": true}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );

    // Scoped client CAN report Focus turns (attributed to `decocereus`) and view Focus status.
    let (status, _) = call_remote(
        "POST",
        "/api/v1/focus/turn",
        &deco_tok,
        Some(serde_json::json!({
            "event_id": "remote-deco-1",
            "harness": "claude",
            "session_id": "s-deco",
            "actor": "human",
            "canonical_repo_id": "thatthing",
            "observed_at_ms": chrono::Utc::now().timestamp_millis()
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, diag) =
        call_remote("GET", "/api/v1/focus/diagnostics?limit=5", &deco_tok, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(diag["recent_turns"][0]["device_name"], "decocereus");

    // Owner token sees everything (both spaces, profile, settings).
    let owner_tok = "eng_mcp_owner0123456789abcdef0123456789";
    let (status, all_captures) = call_remote("GET", "/api/v1/captures", owner_tok, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all_captures.as_array().unwrap().len(), 2);
    assert_eq!(
        call_remote("GET", "/api/v1/profile", owner_tok, None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call_remote("GET", "/api/v1/config/settings", owner_tok, None)
            .await
            .0,
        StatusCode::OK
    );
}
