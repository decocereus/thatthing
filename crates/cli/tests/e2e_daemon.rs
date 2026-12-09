use serde_json::{Value, json};
use std::io::Write;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct DaemonGuard {
    child: Child,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

fn http_client(timeout_secs: u64) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .expect("reqwest client")
}

async fn start_daemon(vault: &Path, http: &reqwest::Client) -> (DaemonGuard, String) {
    start_daemon_with_env(vault, http, &[]).await
}

/// Start a daemon on a free port and wait for `GET /api/health`. Real Decisions API keys are
/// never forwarded and the secret store defaults to `none` unless overridden in `env`.
async fn start_daemon_with_env(
    vault: &Path,
    http: &reqwest::Client,
    env: &[(&str, &str)],
) -> (DaemonGuard, String) {
    let bind = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{bind}");
    let child = Command::new(env!("CARGO_BIN_EXE_engram"))
        .args([
            "--vault",
            vault.to_str().unwrap(),
            "daemon",
            "--bind",
            &bind,
        ])
        .env_remove("GEMINI_API_KEY")
        .env_remove("TYPESAFE_API_KEY")
        .env("ENGRAM_KEYCHAIN_BACKEND", "none")
        .envs(env.iter().copied())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn engram daemon");
    let guard = DaemonGuard { child };

    for _ in 0..50 {
        if let Ok(resp) = http.get(format!("{base}/api/health")).send().await {
            if resp.status().is_success()
                && resp
                    .json::<Value>()
                    .await
                    .ok()
                    .is_some_and(|b| b["ok"] == true)
            {
                return (guard, base);
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("daemon did not become healthy on {base}");
}

async fn req_ok(req: reqwest::RequestBuilder) -> Value {
    req.send()
        .await
        .expect("http send")
        .error_for_status()
        .expect("http 2xx")
        .json()
        .await
        .expect("http json")
}

async fn get_ok(http: &reqwest::Client, url: String) -> Value {
    req_ok(http.get(url)).await
}

async fn post_ok(http: &reqwest::Client, url: String, body: Value) -> Value {
    req_ok(http.post(url).json(&body)).await
}

async fn patch_ok(http: &reqwest::Client, url: String, body: Value) -> Value {
    req_ok(http.patch(url).json(&body)).await
}

async fn delete_ok(http: &reqwest::Client, url: String) -> Value {
    req_ok(http.delete(url)).await
}

async fn get_json(http: &reqwest::Client, url: String) -> (u16, Value) {
    let resp = http.get(url).send().await.expect("GET");
    (
        resp.status().as_u16(),
        resp.json().await.unwrap_or(Value::Null),
    )
}

async fn post_json(http: &reqwest::Client, url: String, body: Value) -> (u16, Value) {
    let resp = http.post(url).json(&body).send().await.expect("POST");
    (
        resp.status().as_u16(),
        resp.json().await.unwrap_or(Value::Null),
    )
}

async fn mcp_tool_text(
    http: &reqwest::Client,
    base: &str,
    id: u64,
    name: &str,
    arguments: Value,
) -> String {
    let resp = post_ok(
        http,
        format!("{base}/mcp"),
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } }),
    )
    .await;
    resp["result"]["content"][0]["text"]
        .as_str()
        .expect("mcp text")
        .to_string()
}

#[tokio::test]
async fn live_daemon_e2e_http_and_mcp() {
    let vault = TempDir::new().expect("temp vault");
    let http = http_client(10);
    let (_guard, base) = start_daemon(vault.path(), &http).await;

    // Status & scan
    let status = get_ok(&http, format!("{base}/api/status")).await;
    assert_eq!(
        (&status["capture_count"], &status["pinned_count"]),
        (&json!(0), &json!(0))
    );
    assert!(
        status["type_counts"].is_object()
            && status["space_counts"].is_array()
            && status["sync"]["enabled"].is_boolean()
    );

    let scan = get_ok(&http, format!("{base}/api/scan")).await;
    let harnesses = scan["harnesses"].as_array().expect("harnesses array");
    let opencode = harnesses
        .iter()
        .find(|h| h["display_name"] == "OpenCode")
        .expect("OpenCode present");
    assert_eq!(opencode["id"], "opencode");
    assert!(
        opencode["detected"].is_boolean()
            && opencode["engram_connected"].is_boolean()
            && opencode["root_dir"].is_string()
            && opencode["mcps"].is_array()
    );

    // Spaces CRUD
    let created_spaces = post_ok(
        &http,
        format!("{base}/api/spaces"),
        json!({ "name": "Typography Lab", "description": "Type systems" }),
    )
    .await;
    assert!(
        created_spaces
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["slug"] == "typography-lab")
    );
    let listed_spaces = get_ok(&http, format!("{base}/api/spaces")).await;
    assert!(
        listed_spaces
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["slug"] == "typography-lab")
    );
    let after_del = delete_ok(&http, format!("{base}/api/spaces/typography-lab")).await;
    assert!(
        !after_del
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["slug"] == "typography-lab")
    );

    // Preview & article capture + URL dedup
    let preview = post_ok(
        &http,
        format!("{base}/api/preview"),
        json!({ "url": "http://127.0.0.1:9/optical-typography-guide" }),
    )
    .await;
    assert_eq!(preview["capture_type"], "link");
    assert!(
        preview.get("type").is_none()
            && preview["suggested_space"].is_string()
            && preview["already_saved_id"].is_null()
    );

    let article = post_ok(
        &http,
        format!("{base}/api/capture"),
        json!({
            "content": "# Optical Sizing in Variable Fonts\n\nDetailed typography guide covering kerning pairs, optical sizing axes, and display legibility.",
            "intent": "reference when designing editorial headings",
            "title": "Optical Sizing in Variable Fonts",
            "author": "Jane Typographer",
            "source_url": "http://127.0.0.1:9/optical-typography-guide?utm_source=newsletter",
            "thumbnail_url": "https://example.com/thumb.jpg",
            "space": "design",
            "capture_type": "article",
            "tags": ["typography", "fonts"],
            "skip_enrich": true
        }),
    )
    .await;
    let article_id = article["frontmatter"]["id"]
        .as_str()
        .expect("article id")
        .to_string();
    assert!(article["frontmatter"].get("enrichment_status").is_none());
    assert_eq!(article["frontmatter"]["type"], "article");
    assert_eq!(article["frontmatter"]["space"], "design");
    assert_eq!(article["frontmatter"]["author"], "Jane Typographer");

    let dup_preview = post_ok(
        &http,
        format!("{base}/api/preview"),
        json!({ "url": "http://127.0.0.1:9/optical-typography-guide/" }),
    )
    .await;
    assert_eq!(dup_preview["already_saved_id"], article_id.as_str());

    // Base64 PNG screenshot + attachment serving
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let shot = post_ok(
        &http,
        format!("{base}/api/capture"),
        json!({
            "content": "Minimal pricing table screenshot",
            "intent": "clean pricing hierarchy inspiration",
            "title": "Pricing Table Screenshot",
            "capture_type": "screenshot",
            "tags": ["pricing", "ui"],
            "attachment_base64": png_b64,
            "attachment_ext": "png"
        }),
    )
    .await;
    let shot_id = shot["frontmatter"]["id"]
        .as_str()
        .expect("shot id")
        .to_string();
    assert_eq!(shot["frontmatter"]["type"], "screenshot");
    let att_filename = shot["frontmatter"]["attachment_path"]
        .as_str()
        .unwrap()
        .strip_prefix("attachments/")
        .unwrap();
    let att_resp = http
        .get(format!("{base}/api/attachments/{att_filename}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        att_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    assert_eq!(
        &att_resp.bytes().await.unwrap()[..4],
        &[0x89, b'P', b'N', b'G']
    );

    // GET, PATCH, archive/restore, typo search
    assert_eq!(
        get_ok(&http, format!("{base}/api/captures/{article_id}")).await["frontmatter"]["id"],
        article_id.as_str()
    );
    let patched = patch_ok(
        &http,
        format!("{base}/api/captures/{article_id}"),
        json!({
            "title": "Variable Fonts & Optical Sizing",
            "intent": "editorial typography handbook",
            "space": "building",
            "tags": ["typography", "#VariableFonts"],
            "pinned": true,
            "status": "archived"
        }),
    )
    .await;
    assert_eq!(
        patched["frontmatter"]["title"],
        "Variable Fonts & Optical Sizing"
    );
    assert_eq!(patched["frontmatter"]["space"], "building");
    assert_eq!(
        (
            &patched["frontmatter"]["pinned"],
            &patched["frontmatter"]["status"]
        ),
        (&json!(true), &json!("archived"))
    );
    assert_eq!(
        patched["frontmatter"]["tags"],
        json!(["typography", "variablefonts"])
    );
    assert_eq!(
        get_ok(&http, format!("{base}/api/captures?include_archived=true"))
            .await
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let restored = patch_ok(
        &http,
        format!("{base}/api/captures/{article_id}"),
        json!({ "status": "active", "capture_type": "article" }),
    )
    .await;
    assert_eq!(
        (
            &restored["frontmatter"]["status"],
            &restored["frontmatter"]["type"]
        ),
        (&json!("active"), &json!("article"))
    );

    let hits = get_ok(&http, format!("{base}/api/search?q=typogrphy&pinned=true")).await;
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert_eq!(
        (&hits[0]["id"], &hits[0]["pinned"]),
        (&json!(article_id), &json!(true))
    );

    // Streamable HTTP MCP: initialize, tools/list, brain_search, brain_recent
    let init_resp = http
        .post(format!("{base}/mcp"))
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(init_resp.headers().contains_key("mcp-session-id"));
    assert_eq!(
        init_resp.json::<Value>().await.unwrap()["result"]["serverInfo"]["name"],
        "engram"
    );

    let tools_json = post_ok(
        &http,
        format!("{base}/mcp"),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
    )
    .await;
    let tool_names: Vec<&str> = tools_json["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"brain_search") && tool_names.contains(&"brain_recent"));

    assert!(
        mcp_tool_text(
            &http,
            &base,
            3,
            "brain_search",
            json!({ "query": "typogrphy" })
        )
        .await
        .contains(&article_id)
    );
    let recent: Value = serde_json::from_str(
        &mcp_tool_text(&http, &base, 4, "brain_recent", json!({ "limit": 5 })).await,
    )
    .unwrap();
    let recent_results = recent["results"].as_array().unwrap();
    assert_eq!(
        (recent_results.len(), recent_results[0]["id"].as_str()),
        (2, Some(article_id.as_str()))
    );

    // Delete & verify cleanup
    for id in [&article_id, &shot_id] {
        let del = delete_ok(&http, format!("{base}/api/captures/{id}")).await;
        assert_eq!((&del["deleted"], &del["id"]), (&json!(true), &json!(id)));
    }
    assert_eq!(
        http.get(format!("{base}/api/attachments/{att_filename}"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    assert!(
        get_ok(&http, format!("{base}/api/captures"))
            .await
            .as_array()
            .unwrap()
            .is_empty()
    );
}

const SLOW_ARTICLE_TITLE: &str = "Why Pacing Beats Polish";
const SLOW_ARTICLE_DELAY: Duration = Duration::from_millis(600);

async fn spawn_slow_article_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock server");
    let addr = listener.local_addr().expect("mock addr");
    let paragraph = "Editors who cut for rhythm keep viewers watching longer than editors who polish every frame, \
        because pacing sets expectations, rewards attention, and makes each new shot feel earned by the one before it.";
    let paragraphs: String = (0..8)
        .map(|i| format!("<p>Point {i}. {paragraph}</p>\n"))
        .collect();
    let html = format!(
        "<!doctype html><html><head><title>{SLOW_ARTICLE_TITLE}</title>\
         <meta property=\"og:title\" content=\"{SLOW_ARTICLE_TITLE}\"><meta name=\"author\" content=\"Mock Author\"></head>\
         <body><article><h1>{SLOW_ARTICLE_TITLE}</h1>\n{paragraphs}</article></body></html>"
    );
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let html = html.clone();
            tokio::spawn(async move {
                let (mut req, mut buf) = (Vec::new(), [0u8; 1024]);
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                tokio::time::sleep(SLOW_ARTICLE_DELAY).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                    html.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn live_daemon_async_capture_saves_instantly_and_enriches_in_background() {
    let vault = TempDir::new().expect("temp vault");
    let http = http_client(10);
    let (_guard, base) = start_daemon(vault.path(), &http).await;
    let mock = spawn_slow_article_server().await;

    let mut ids = Vec::new();
    for path in ["untouched", "edited"] {
        let started = Instant::now();
        let saved = post_ok(&http, format!("{base}/api/capture"), json!({
            "content": format!("{mock}/{path}"), "intent": "look at this later", "async_enrich": true
        })).await;
        assert!(started.elapsed() < Duration::from_millis(300));
        let fm = &saved["frontmatter"];
        assert_eq!(
            (&fm["enrichment_status"], &fm["title"], &fm["source_url"]),
            (
                &json!("pending"),
                &json!("look at this later"),
                &json!(format!("{mock}/{path}"))
            )
        );
        ids.push(fm["id"].as_str().unwrap().to_string());
    }
    let (untouched_id, edited_id) = (&ids[0], &ids[1]);
    assert!(
        get_ok(&http, format!("{base}/api/captures"))
            .await
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["enrichment_status"] == "pending")
    );

    // Edit while enrichment is in flight; mid-flight user edits must survive.
    let patched = patch_ok(&http, format!("{base}/api/captures/{edited_id}"), json!({
        "title": "My pacing reference", "intent": "cite in the pacing essay", "pinned": true, "tags": ["essay"]
    })).await;
    assert_eq!(
        (
            &patched["frontmatter"]["enrichment_status"],
            &patched["frontmatter"]["pinned"]
        ),
        (&json!("pending"), &json!(true))
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let (untouched, edited) = loop {
        let a = get_ok(&http, format!("{base}/api/captures/{untouched_id}")).await;
        let b = get_ok(&http, format!("{base}/api/captures/{edited_id}")).await;
        if a["frontmatter"]["enrichment_status"] != "pending"
            && b["frontmatter"]["enrichment_status"] != "pending"
        {
            break (a, b);
        }
        assert!(
            Instant::now() < deadline,
            "enrichment still pending: {a} {b}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    assert_eq!(
        (
            &untouched["frontmatter"]["enrichment_status"],
            &untouched["frontmatter"]["title"],
            &untouched["frontmatter"]["author"],
            &untouched["frontmatter"]["type"]
        ),
        (
            &json!("done"),
            &json!(SLOW_ARTICLE_TITLE),
            &json!("Mock Author"),
            &json!("article")
        )
    );
    assert!(
        untouched["body"]
            .as_str()
            .unwrap()
            .contains("Editors who cut for rhythm")
    );

    let fm = &edited["frontmatter"];
    assert_eq!(
        (
            &fm["enrichment_status"],
            &fm["title"],
            &fm["intent"],
            &fm["pinned"],
            &fm["tags"]
        ),
        (
            &json!("done"),
            &json!("My pacing reference"),
            &json!("cite in the pacing essay"),
            &json!(true),
            &json!(["essay"])
        )
    );
    assert!(
        edited["body"]
            .as_str()
            .unwrap()
            .contains("Editors who cut for rhythm")
    );

    let pinned = get_ok(&http, format!("{base}/api/captures?pinned=true")).await;
    assert_eq!(
        (
            pinned.as_array().unwrap().len(),
            &pinned[0]["id"],
            &pinned[0]["title"],
            &pinned[0]["enrichment_status"]
        ),
        (
            1,
            &json!(edited_id),
            &json!("My pacing reference"),
            &json!("done")
        )
    );

    // Sync capture waits for enrichment and omits enrichment_status.
    let started = Instant::now();
    let sync_saved = post_ok(
        &http,
        format!("{base}/api/capture"),
        json!({ "content": format!("{mock}/sync"), "intent": "look at this later" }),
    )
    .await;
    assert!(started.elapsed() >= SLOW_ARTICLE_DELAY);
    assert_eq!(sync_saved["frontmatter"]["title"], SLOW_ARTICLE_TITLE);
    assert!(sync_saved["frontmatter"].get("enrichment_status").is_none());
}

struct EventStream {
    resp: reqwest::Response,
    buf: String,
    last_revision: Option<u64>,
}

impl EventStream {
    async fn open(base: &str) -> Self {
        let resp = reqwest::Client::new()
            .get(format!("{base}/api/events"))
            .header("accept", "text/event-stream")
            .send()
            .await
            .expect("open event stream")
            .error_for_status()
            .expect("event stream 200");
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        Self {
            resp,
            buf: String::new(),
            last_revision: None,
        }
    }

    async fn next_within(&mut self, wait: Duration) -> Option<(String, Value)> {
        let deadline = Instant::now() + wait;
        loop {
            while let Some(end) = self.buf.find("\n\n") {
                let frame: String = self.buf.drain(..end + 2).collect();
                let field = |name: &str| {
                    frame
                        .lines()
                        .find_map(|l| l.strip_prefix(name))
                        .map(str::to_string)
                };
                let (Some(kind), Some(data)) = (field("event: "), field("data: ")) else {
                    continue;
                };
                let data: Value = serde_json::from_str(&data).expect("event json");
                assert_eq!(data["kind"], kind.as_str());
                let rev = data["revision"].as_u64().expect("event revision");
                if let Some(last) = self.last_revision {
                    assert!(rev > last, "revision went from {last} to {rev} ({kind})");
                }
                self.last_revision = Some(rev);
                return Some((kind, data));
            }
            let chunk = tokio::time::timeout(
                deadline.saturating_duration_since(Instant::now()),
                self.resp.chunk(),
            )
            .await
            .ok()?;
            self.buf.push_str(
                std::str::from_utf8(&chunk.expect("read sse").expect("sse open")).expect("utf8"),
            );
        }
    }

    async fn expect_next(&mut self, kind: &str, id: Option<&str>, wait: Duration) -> Value {
        let (got, data) = self
            .next_within(wait)
            .await
            .unwrap_or_else(|| panic!("no `{kind}` within {wait:?}"));
        assert_eq!(got, kind, "unexpected event {data}");
        if let Some(id) = id {
            assert_eq!(data["id"], id, "wrong capture: {data}");
        }
        data
    }

    async fn expect_eventually(&mut self, kind: &str, id: &str, wait: Duration) -> Value {
        let deadline = Instant::now() + wait;
        loop {
            match self
                .next_within(deadline.saturating_duration_since(Instant::now()))
                .await
            {
                Some((got, data)) if got == kind && data["id"] == id => return data,
                Some(_) => {}
                None => panic!("no `{kind}` for {id} within {wait:?}"),
            }
        }
    }

    async fn drain_until_quiet(&mut self, quiet: Duration) {
        while self.next_within(quiet).await.is_some() {}
    }
}

#[tokio::test]
async fn live_daemon_streams_vault_changes_over_sse() {
    const QUIET: Duration = Duration::from_millis(800);
    const REALTIME: Duration = Duration::from_millis(500);
    let vault = TempDir::new().expect("temp vault");
    let http = http_client(10);
    let (_guard, base) = start_daemon(vault.path(), &http).await;
    let mock = spawn_slow_article_server().await;

    let mut events = EventStream::open(&base).await;
    let connected = events.expect_next("connected", None, REALTIME).await;
    assert!(connected["revision"].is_u64() && connected.get("id").is_none());

    let started = Instant::now();
    let saved = post_ok(
        &http,
        format!("{base}/api/capture"),
        json!({ "content": format!("{mock}/live"), "intent": "watch live", "async_enrich": true }),
    )
    .await;
    let id = saved["frontmatter"]["id"].as_str().unwrap().to_string();
    events
        .expect_next("capture_created", Some(&id), REALTIME)
        .await;
    assert!(started.elapsed() < REALTIME);
    events
        .expect_eventually(
            "capture_enriched",
            &id,
            SLOW_ARTICLE_DELAY + Duration::from_secs(3),
        )
        .await;
    events.drain_until_quiet(QUIET).await;

    patch_ok(
        &http,
        format!("{base}/api/captures/{id}"),
        json!({ "title": "Live title" }),
    )
    .await;
    events
        .expect_next("capture_updated", Some(&id), REALTIME)
        .await;
    events.drain_until_quiet(QUIET).await;

    post_ok(
        &http,
        format!("{base}/api/spaces"),
        json!({ "name": "Live Space" }),
    )
    .await;
    assert!(
        events
            .expect_next("spaces_changed", None, REALTIME)
            .await
            .get("id")
            .is_none()
    );
    events.drain_until_quiet(QUIET).await;

    delete_ok(&http, format!("{base}/api/captures/{id}")).await;
    events
        .expect_next("capture_deleted", Some(&id), REALTIME)
        .await;
    events.drain_until_quiet(QUIET).await;

    // External file edits/deletes reach SSE through the watcher.
    let file = vault.path().join("captures/01OUTSIDE-note.md");
    std::fs::write(&file, "---\nid: 01OUTSIDE\ntype: note\ntitle: Written elsewhere\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: from another process\n---\n\nnotes about kerning").unwrap();
    events
        .expect_eventually("capture_updated", "01OUTSIDE", Duration::from_secs(3))
        .await;
    std::fs::remove_file(&file).unwrap();
    events
        .expect_eventually("capture_deleted", "01OUTSIDE", Duration::from_secs(3))
        .await;
}

async fn search_ids(http: &reqwest::Client, base: &str, q: &str) -> Vec<String> {
    req_ok(http.get(format!("{base}/api/search")).query(&[("q", q)]))
        .await
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|h| h["id"].as_str().map(str::to_string))
        .collect()
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn live_daemon_semantic_hybrid_search_over_http_and_mcp() {
    if tokio::task::spawn_blocking(engram_index::AppleContextualEmbedder::load)
        .await
        .unwrap()
        .is_none()
    {
        return;
    }
    let vault = TempDir::new().expect("temp vault");
    let http = http_client(10);
    let (_guard, base) = start_daemon(vault.path(), &http).await;

    let notes = [
        "Late night homepage copy draft for SaaS launch",
        "fast jump cut pacing and audience retention",
        "Rust async mutex deadlock debugging guide",
        "Homemade sourdough bread fermentation recipe",
    ];
    let mut ids = Vec::new();
    for note in notes {
        let started = Instant::now();
        let saved = post_ok(
            &http,
            format!("{base}/api/capture"),
            json!({ "content": note, "intent": "", "skip_enrich": true }),
        )
        .await;
        assert!(started.elapsed() < Duration::from_millis(300));
        ids.push(saved["frontmatter"]["id"].as_str().unwrap().to_string());
    }

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        let status = get_ok(&http, format!("{base}/api/status")).await;
        if status["embedded_count"] == 4 {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "embeddings never caught up: {status}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        (&status["embedding_model"], &status["capture_count"]),
        (&json!("apple-nl-contextual-en-v1"), &json!(4))
    );

    for (query, want) in [
        ("hook viewers in first 3 seconds", 1),
        ("midnight landing page idea", 0),
        ("concurrency lock bug in backend code", 2),
    ] {
        assert_eq!(
            search_ids(&http, &base, query).await.first(),
            Some(&ids[want]),
            "{query:?}"
        );
        let mcp: Value = serde_json::from_str(
            &mcp_tool_text(&http, &base, 1, "brain_search", json!({ "query": query })).await,
        )
        .unwrap();
        assert_eq!(mcp["results"][0]["id"], ids[want].as_str(), "MCP {query:?}");
    }
    for absent in ["quokka", "narwhal"] {
        assert!(search_ids(&http, &base, absent).await.is_empty());
        let mcp: Value = serde_json::from_str(
            &mcp_tool_text(&http, &base, 1, "brain_search", json!({ "query": absent })).await,
        )
        .unwrap();
        assert_eq!(mcp["results"], json!([]));
    }

    // Editing refreshes the capture's vector in the background.
    patch_ok(
        &http,
        format!("{base}/api/captures/{}", ids[3]),
        json!({
            "title": "Annual pricing table with three plan tiers",
            "body": "Annual pricing table with three plan tiers"
        }),
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if search_ids(&http, &base, "subscription cost comparison grid")
            .await
            .first()
            == Some(&ids[3])
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "edited capture never re-embedded"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn write_exec(dir: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let src = dir.join(format!(".{name}.src"));
    std::fs::write(&src, body).expect("write script source");
    assert!(
        Command::new("/bin/cp")
            .arg(&src)
            .arg(dir.join(name))
            .status()
            .expect("cp")
            .success()
    );
    std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755))
        .expect("chmod");
}

async fn spawn_t3_stub() -> String {
    async fn mcp(axum::Json(req): axum::Json<Value>) -> axum::response::Response {
        use axum::response::IntoResponse;
        let result = match req["method"].as_str().unwrap_or("") {
            "initialize" => {
                json!({"protocolVersion": "2024-11-05", "serverInfo": {"name": "t3", "version": "1.0"}})
            }
            "tools/list" => {
                json!({"tools": [{"name": "t3_thread_create", "inputSchema": {"properties": {"title": {}, "prompt": {}}}}]})
            }
            "tools/call" => {
                json!({"content": [{"type": "text", "text": "{\"threadId\":\"thr_live\",\"threadUrl\":\"t3code://thread/thr_live\"}"}]})
            }
            _ => return axum::http::StatusCode::ACCEPTED.into_response(),
        };
        axum::Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": result})).into_response()
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route("/mcp", axum::routing::post(mcp)),
        )
        .await
        .unwrap()
    });
    url
}

async fn ask_events(base: &str, body: Value) -> Vec<(String, Value)> {
    let mut resp = reqwest::Client::new()
        .post(format!("{base}/api/ask"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let (mut buf, mut out) = (String::new(), Vec::new());
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(30), resp.chunk())
            .await
            .unwrap()
            .unwrap()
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
                let last = kind == "done" || kind == "error";
                out.push((kind, serde_json::from_str(&data).unwrap()));
                if last {
                    return out;
                }
            }
        }
    }
}

#[tokio::test]
async fn live_daemon_agent_bridge_handoff_and_sync_register() {
    let (vault, bin, secrets, server_dir) = (
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
        TempDir::new().unwrap(),
    );
    let http = http_client(30);
    let mut cfg = engram_core::init_vault(vault.path()).unwrap();
    cfg.agent_bridge.probe_timeout_secs = 15;
    engram_core::save_config(&engram_core::VaultPaths::from_root(vault.path()), &cfg).unwrap();

    let state = bin.path().display().to_string();
    write_exec(
        bin.path(),
        "claude",
        &format!(
            "#!/bin/sh\ncase \"$1\" in\n  --version) echo \"2.1.0 (Claude Code)\" ;;\n  auth) if [ -f \"{state}/logged_in\" ]; then echo '{{\"loggedIn\": true}}'; else echo '{{\"loggedIn\": false}}'; exit 1; fi ;;\n  -p) cat > /dev/null; echo '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Start on motion.\"}}]}}}}'; echo '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"Start on motion.\"}}' ;;\nesac\n"
        ),
    );
    let t3_url = spawn_t3_stub().await;
    let search_path = bin.path().to_str().unwrap().to_string();
    let keychain_file = secrets.path().join("keychain.json");
    let keychain_backend = format!("file:{}", keychain_file.display());
    let (_guard, base) = start_daemon_with_env(
        vault.path(),
        &http,
        &[
            ("ENGRAM_HARNESS_SEARCH_PATH", search_path.as_str()),
            ("ENGRAM_T3_MCP_URL", t3_url.as_str()),
            ("ENGRAM_KEYCHAIN_BACKEND", keychain_backend.as_str()),
        ],
    )
    .await;

    let find = |all: &Value, id: &str| {
        all.as_array()
            .unwrap()
            .iter()
            .find(|h| h["id"] == id)
            .cloned()
            .unwrap()
    };
    let (st, all) = get_json(&http, format!("{base}/api/harnesses/status")).await;
    assert_eq!(st, 200);
    assert_eq!(
        (
            &find(&all, "claude")["installed"],
            &find(&all, "claude")["auth_state"],
            &find(&all, "codex")["installed"],
            &find(&all, "t3-code")["auth_state"]
        ),
        (
            &json!(true),
            &json!("unauthenticated"),
            &json!(false),
            &json!("authenticated")
        )
    );

    std::fs::write(bin.path().join("logged_in"), "").unwrap();
    let (st, all) = post_json(&http, format!("{base}/api/harnesses/recheck"), json!({})).await;
    assert_eq!(
        (st, &find(&all, "claude")["auth_state"]),
        (200, &json!("authenticated"))
    );

    // Ask (sources + linked neighbor + streamed delta) and T3 Code handoff
    let neighbor = post_ok(
        &http,
        format!("{base}/api/capture"),
        json!({"content": "Pricing grid with tiers", "intent": "pricing", "skip_enrich": true}),
    )
    .await["frontmatter"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let hook = post_ok(&http, format!("{base}/api/capture"), json!({"content": "Cold open hook on motion", "intent": "hooks", "skip_enrich": true, "links": [{"target": neighbor}]}))
        .await["frontmatter"]["id"].as_str().unwrap().to_string();
    let events = ask_events(&base, json!({"query": "cold open hook"})).await;
    assert_eq!(
        events.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["sources", "delta", "done"]
    );
    let ids: Vec<&str> = events[0].1["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        (ids, &events[2].1["full_text"]),
        (
            vec![hook.as_str(), neighbor.as_str()],
            &json!("Start on motion.")
        )
    );

    let resp = post_ok(
        &http,
        format!("{base}/api/handoff"),
        json!({"capture_ids": [hook], "instruction": "Build a demo"}),
    )
    .await;
    assert_eq!(
        (
            &resp["harness"],
            &resp["launched"],
            &resp["thread_id"],
            &resp["handoffs_recorded"]
        ),
        (
            &json!("t3-code"),
            &json!(true),
            &json!("thr_live"),
            &json!(1)
        )
    );
    assert_eq!(
        get_ok(&http, format!("{base}/api/captures/{hook}")).await["frontmatter"]["handoffs"][0]["thread_url"],
        "t3code://thread/thr_live"
    );

    // In-app sync onboarding against a real sync server + Keychain token isolation
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let sync_base = format!("http://{}", listener.local_addr().unwrap());
    let server_state =
        engram_server::build_state_from_env(server_dir.path().to_path_buf(), sync_base.clone())
            .await
            .unwrap();
    tokio::spawn(async move {
        axum::serve(listener, engram_server::build_router(server_state))
            .await
            .unwrap()
    });

    let reg_resp = http
        .post(format!("{base}/api/sync/register"))
        .json(&json!({"server_url": sync_base, "passphrase": "live passphrase"}))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_resp.status(), 200);
    let raw = reg_resp.text().await.unwrap();
    assert!(!raw.contains("live passphrase"));
    assert_eq!(serde_json::from_str::<Value>(&raw).unwrap()["synced"], true);

    let status = get_ok(&http, format!("{base}/api/status")).await;
    assert_eq!(
        (
            &status["sync"]["enabled"],
            &status["sync"]["pending_changes"]
        ),
        (&json!(true), &json!(0))
    );
    assert!(
        !std::fs::read_to_string(vault.path().join("engram.toml"))
            .unwrap()
            .contains("auth_token")
    );
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(&keychain_file).unwrap()).unwrap();
    let token = stored
        .as_object()
        .unwrap()
        .values()
        .next()
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    assert!(token.starts_with("eng_"));
    let settings = get_ok(&http, format!("{base}/api/config/settings")).await;
    assert_eq!(settings["sync"]["token_in_keychain"], true);
    assert!(!settings.to_string().contains(&token));
    assert_eq!(
        http.post(format!("{base}/api/sync"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

async fn run_stdio_mcp(vault: &Path, messages: &[Value]) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_engram"))
        .args(["--vault", vault.to_str().unwrap(), "mcp"])
        .env_remove("ENGRAM_DAEMON_URL")
        .env("ENGRAM_KEYCHAIN_BACKEND", "none")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn engram mcp");
    {
        let mut stdin = child.stdin.take().unwrap();
        for msg in messages {
            writeln!(stdin, "{msg}").unwrap();
        }
    }
    let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "engram mcp failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn live_stdio_mcp_emits_agent_read_and_space_sse_events() {
    let vault = TempDir::new().expect("temp vault");
    let http = http_client(10);
    let (_guard, base) = start_daemon(vault.path(), &http).await;

    let created = post_ok(&http, format!("{base}/api/capture"), json!({ "content": "Stdio MCP read test note", "intent": "verify SSE", "skip_enrich": true })).await;
    let id = created["frontmatter"]["id"].as_str().unwrap().to_string();

    let mut events = EventStream::open(&base).await;
    events
        .expect_next("connected", None, Duration::from_secs(5))
        .await;

    // Stdio MCP discovers daemon via <vault>/.engram/daemon.url and notifies it on reads and space CRUD.
    run_stdio_mcp(vault.path(), &[
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "claude-code", "version": "1.0"}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "brain_get", "arguments": {"id": id}}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "brain_space_create", "arguments": {"name": "Temp Space"}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "brain_space_delete", "arguments": {"slug": "temp-space"}}}),
    ]).await;

    assert_eq!(
        events
            .expect_next("agent_read", Some(&id), Duration::from_secs(5))
            .await["agent"],
        "claude-code"
    );
    events
        .expect_next("spaces_changed", None, Duration::from_secs(5))
        .await;
    events
        .expect_next("spaces_changed", None, Duration::from_secs(5))
        .await;

    let rows = get_ok(&http, format!("{base}/api/activity?capture_id={id}")).await;
    assert_eq!(
        (rows[0]["agent_reads"].as_u64(), &rows[0]["agent_counts"]),
        (Some(1), &json!({ "claude-code": 1 }))
    );
}

#[cfg(unix)]
#[tokio::test]
async fn live_daemon_sigterm_shuts_down_with_open_sse_and_removes_daemon_url() {
    let vault = TempDir::new().expect("temp vault");
    let http = http_client(10);
    let (mut guard, base) = start_daemon(vault.path(), &http).await;
    let url_file = vault.path().join(".engram/daemon.url");
    assert!(url_file.exists());

    let mut events = EventStream::open(&base).await;
    events
        .expect_next("connected", None, Duration::from_secs(5))
        .await;

    assert!(
        Command::new("/bin/kill")
            .args(["-TERM", &guard.child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = guard.child.try_wait().unwrap() {
            assert!(
                status.success(),
                "daemon should exit cleanly on SIGTERM: {status}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not exit within 5s of SIGTERM"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !url_file.exists(),
        "daemon.url must be removed on graceful shutdown"
    );
}
