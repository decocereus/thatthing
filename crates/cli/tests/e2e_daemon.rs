use serde_json::{json, Value};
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
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

/// Start a daemon on a free port and wait for `GET /api/health`. Returns the guard and base URL.
async fn start_daemon(vault: &Path, http: &reqwest::Client) -> (DaemonGuard, String) {
    start_daemon_with_env(vault, http, &[]).await
}

/// [`start_daemon`] with extra environment variables. Real Decisions API keys from the test
/// runner's environment are never passed on, so no test calls a real API, and the secret store
/// is off unless `env` sets `ENGRAM_KEYCHAIN_BACKEND`, so no test writes to the real Keychain.
async fn start_daemon_with_env(vault: &Path, http: &reqwest::Client, env: &[(&str, &str)]) -> (DaemonGuard, String) {
    let bind = format!("127.0.0.1:{}", free_port());
    let base = format!("http://{bind}");
    let child = Command::new(env!("CARGO_BIN_EXE_engram"))
        .arg("--vault")
        .arg(vault)
        .arg("daemon")
        .arg("--bind")
        .arg(&bind)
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
            if resp.status().is_success() {
                let body: Value = resp.json().await.expect("health json");
                if body["ok"] == true {
                    return (guard, base);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("daemon did not become healthy on {base}");
}

#[tokio::test]
async fn live_daemon_e2e_http_and_mcp() {
    let vault = TempDir::new().expect("temp vault");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("reqwest client");

    // 1. Start the daemon and wait for GET /api/health
    let (_guard, base) = start_daemon(vault.path(), &http).await;

    // 2. GET /api/status
    let status: Value = http
        .get(format!("{base}/api/status"))
        .send()
        .await
        .expect("status request")
        .error_for_status()
        .expect("status 200")
        .json()
        .await
        .expect("status json");
    assert_eq!(status["capture_count"], 0);
    assert_eq!(status["pinned_count"], 0);
    assert!(status["type_counts"].is_object());
    assert!(status["space_counts"].is_array());
    assert!(status["sync"]["enabled"].is_boolean());

    // 3. GET /api/scan
    let scan: Value = http
        .get(format!("{base}/api/scan"))
        .send()
        .await
        .expect("scan request")
        .error_for_status()
        .expect("scan 200")
        .json()
        .await
        .expect("scan json");
    let harnesses = scan["harnesses"].as_array().expect("harnesses array");
    assert!(!harnesses.is_empty());
    let opencode = harnesses
        .iter()
        .find(|h| h["display_name"] == "OpenCode")
        .expect("OpenCode harness present");
    assert_eq!(opencode["id"], "opencode");
    assert!(opencode["detected"].is_boolean());
    assert!(opencode["engram_connected"].is_boolean());
    assert!(opencode["root_dir"].is_string());
    assert!(opencode["mcps"].is_array());

    // 4. POST /api/spaces + GET /api/spaces + DELETE /api/spaces/{slug}
    let created_spaces: Value = http
        .post(format!("{base}/api/spaces"))
        .json(&json!({
            "name": "Typography Lab",
            "description": "Type systems, optical sizing, and kerning notes"
        }))
        .send()
        .await
        .expect("add space")
        .error_for_status()
        .expect("add space 200")
        .json()
        .await
        .expect("spaces json");
    assert!(created_spaces
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["slug"] == "typography-lab"));

    let listed_spaces: Value = http
        .get(format!("{base}/api/spaces"))
        .send()
        .await
        .expect("list spaces")
        .error_for_status()
        .expect("list spaces 200")
        .json()
        .await
        .expect("spaces json");
    assert!(listed_spaces
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["slug"] == "typography-lab"));

    let after_delete_spaces: Value = http
        .delete(format!("{base}/api/spaces/typography-lab"))
        .send()
        .await
        .expect("delete space")
        .error_for_status()
        .expect("delete space 200")
        .json()
        .await
        .expect("spaces json");
    assert!(!after_delete_spaces
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["slug"] == "typography-lab"));

    // 5. POST /api/preview returns `capture_type` and `suggested_space`
    let preview: Value = http
        .post(format!("{base}/api/preview"))
        .json(&json!({ "url": "http://127.0.0.1:9/optical-typography-guide" }))
        .send()
        .await
        .expect("preview request")
        .error_for_status()
        .expect("preview 200")
        .json()
        .await
        .expect("preview json");
    assert_eq!(preview["capture_type"], "link");
    assert!(preview.get("type").is_none(), "preview must serialize capture_type, not type");
    assert!(preview["suggested_space"].as_str().is_some());
    assert!(preview["already_saved_id"].is_null());

    // 6. POST /api/capture with extension-shaped article payload (`skip_enrich: true`)
    let article: Value = http
        .post(format!("{base}/api/capture"))
        .json(&json!({
            "content": "# Optical Sizing in Variable Fonts\n\nDetailed typography guide covering kerning pairs, optical sizing axes, and display legibility across retina displays.",
            "intent": "reference when designing editorial headings",
            "title": "Optical Sizing in Variable Fonts",
            "author": "Jane Typographer",
            "source_url": "http://127.0.0.1:9/optical-typography-guide?utm_source=newsletter",
            "thumbnail_url": "https://example.com/thumb.jpg",
            "space": "design",
            "capture_type": "article",
            "tags": ["typography", "fonts"],
            "skip_enrich": true
        }))
        .send()
        .await
        .expect("capture article")
        .error_for_status()
        .expect("capture article 200")
        .json()
        .await
        .expect("article json");
    let article_id = article["frontmatter"]["id"]
        .as_str()
        .expect("article id")
        .to_string();
    assert!(
        article["frontmatter"].get("enrichment_status").is_none(),
        "synchronous captures carry no enrichment_status"
    );
    assert_eq!(article["frontmatter"]["type"], "article");
    assert_eq!(article["frontmatter"]["space"], "design");
    assert_eq!(article["frontmatter"]["author"], "Jane Typographer");

    // Preview of normalized URL now detects duplicate
    let dup_preview: Value = http
        .post(format!("{base}/api/preview"))
        .json(&json!({ "url": "http://127.0.0.1:9/optical-typography-guide/" }))
        .send()
        .await
        .expect("dup preview")
        .error_for_status()
        .expect("dup preview 200")
        .json()
        .await
        .expect("dup preview json");
    assert_eq!(dup_preview["already_saved_id"], article_id.as_str());

    // 7. POST /api/capture with Mac-app-shaped base64 PNG screenshot payload
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let shot: Value = http
        .post(format!("{base}/api/capture"))
        .json(&json!({
            "content": "Minimal pricing table screenshot",
            "intent": "clean pricing hierarchy inspiration",
            "title": "Pricing Table Screenshot",
            "capture_type": "screenshot",
            "tags": ["pricing", "ui"],
            "attachment_base64": png_b64,
            "attachment_ext": "png"
        }))
        .send()
        .await
        .expect("capture screenshot")
        .error_for_status()
        .expect("capture screenshot 200")
        .json()
        .await
        .expect("screenshot json");
    let shot_id = shot["frontmatter"]["id"]
        .as_str()
        .expect("screenshot id")
        .to_string();
    assert_eq!(shot["frontmatter"]["type"], "screenshot");
    let att_path = shot["frontmatter"]["attachment_path"]
        .as_str()
        .expect("attachment_path");
    let att_filename = att_path.strip_prefix("attachments/").expect("attachments/ prefix");

    // 8. GET /api/attachments/{filename} returns image/png with valid PNG magic bytes
    let att_resp = http
        .get(format!("{base}/api/attachments/{att_filename}"))
        .send()
        .await
        .expect("get attachment")
        .error_for_status()
        .expect("attachment 200");
    assert_eq!(
        att_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    let att_bytes = att_resp.bytes().await.expect("attachment bytes");
    assert_eq!(&att_bytes[..4], &[0x89, b'P', b'N', b'G']);

    // 9. GET /api/captures/{id}
    let fetched: Value = http
        .get(format!("{base}/api/captures/{article_id}"))
        .send()
        .await
        .expect("get capture")
        .error_for_status()
        .expect("get capture 200")
        .json()
        .await
        .expect("capture json");
    assert_eq!(fetched["frontmatter"]["id"], article_id.as_str());

    // 10. PATCH /api/captures/{id} (title, intent, space, tags, pinned, status, capture_type)
    let patched: Value = http
        .patch(format!("{base}/api/captures/{article_id}"))
        .json(&json!({
            "title": "Variable Fonts & Optical Sizing",
            "intent": "editorial typography handbook",
            "space": "building",
            "tags": ["typography", "#VariableFonts"],
            "pinned": true,
            "status": "archived"
        }))
        .send()
        .await
        .expect("patch capture")
        .error_for_status()
        .expect("patch capture 200")
        .json()
        .await
        .expect("patched json");
    assert_eq!(patched["frontmatter"]["title"], "Variable Fonts & Optical Sizing");
    assert_eq!(patched["frontmatter"]["intent"], "editorial typography handbook");
    assert_eq!(patched["frontmatter"]["space"], "building");
    assert_eq!(patched["frontmatter"]["pinned"], true);
    assert_eq!(patched["frontmatter"]["status"], "archived");
    assert_eq!(
        patched["frontmatter"]["tags"],
        json!(["typography", "variablefonts"])
    );

    // Archived items are hidden unless include_archived=true
    let archived_list: Value = http
        .get(format!("{base}/api/captures?include_archived=true"))
        .send()
        .await
        .expect("list archived")
        .error_for_status()
        .expect("list archived 200")
        .json()
        .await
        .expect("archived json");
    assert_eq!(archived_list.as_array().unwrap().len(), 2);

    // Restore to active so search & MCP find it
    let restored: Value = http
        .patch(format!("{base}/api/captures/{article_id}"))
        .json(&json!({ "status": "active", "capture_type": "article" }))
        .send()
        .await
        .expect("restore capture")
        .error_for_status()
        .expect("restore capture 200")
        .json()
        .await
        .expect("restored json");
    assert_eq!(restored["frontmatter"]["status"], "active");
    assert_eq!(restored["frontmatter"]["type"], "article");

    // 11. GET /api/search?q=... including typo recall ("typogrphy")
    let search_hits: Value = http
        .get(format!("{base}/api/search?q=typogrphy&pinned=true"))
        .send()
        .await
        .expect("search typo")
        .error_for_status()
        .expect("search typo 200")
        .json()
        .await
        .expect("search json");
    let hits = search_hits.as_array().expect("search hits array");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["id"], article_id.as_str());
    assert_eq!(hits[0]["pinned"], true);

    // 12. POST /mcp Streamable HTTP: initialize, tools/list, brain_search, brain_recent
    let init_resp = http
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        }))
        .send()
        .await
        .expect("mcp initialize")
        .error_for_status()
        .expect("mcp initialize 200");
    assert!(init_resp.headers().contains_key("mcp-session-id"));
    let init_json: Value = init_resp.json().await.expect("mcp init json");
    assert_eq!(init_json["result"]["serverInfo"]["name"], "engram");

    let tools_json: Value = http
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .send()
        .await
        .expect("mcp tools/list")
        .error_for_status()
        .expect("mcp tools/list 200")
        .json()
        .await
        .expect("mcp tools json");
    let tool_names: Vec<&str> = tools_json["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"brain_search"));
    assert!(tool_names.contains(&"brain_recent"));

    let mcp_search: Value = http
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "brain_search",
                "arguments": { "query": "typogrphy" }
            }
        }))
        .send()
        .await
        .expect("mcp brain_search")
        .error_for_status()
        .expect("mcp brain_search 200")
        .json()
        .await
        .expect("mcp search json");
    let mcp_search_text = mcp_search["result"]["content"][0]["text"]
        .as_str()
        .expect("search text");
    assert!(mcp_search_text.contains(&article_id), "{mcp_search_text}");

    let mcp_recent: Value = http
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "brain_recent",
                "arguments": { "limit": 5 }
            }
        }))
        .send()
        .await
        .expect("mcp brain_recent")
        .error_for_status()
        .expect("mcp brain_recent 200")
        .json()
        .await
        .expect("mcp recent json");
    let mcp_recent_text = mcp_recent["result"]["content"][0]["text"]
        .as_str()
        .expect("recent text");
    let mcp_recent_payload: Value =
        serde_json::from_str(mcp_recent_text).expect("recent payload json");
    let recent_results = mcp_recent_payload["results"]
        .as_array()
        .expect("recent results");
    assert_eq!(recent_results.len(), 2);
    // Pinned capture appears first
    assert_eq!(recent_results[0]["id"], article_id.as_str());

    // 13. DELETE /api/captures/{id}
    for id in [&article_id, &shot_id] {
        let del: Value = http
            .delete(format!("{base}/api/captures/{id}"))
            .send()
            .await
            .expect("delete capture")
            .error_for_status()
            .expect("delete capture 200")
            .json()
            .await
            .expect("delete json");
        assert_eq!(del["deleted"], true);
        assert_eq!(del["id"], id.as_str());
    }

    let att_after_del = http
        .get(format!("{base}/api/attachments/{att_filename}"))
        .send()
        .await
        .expect("attachment after delete");
    assert_eq!(att_after_del.status(), reqwest::StatusCode::NOT_FOUND);

    let final_list: Value = http
        .get(format!("{base}/api/captures"))
        .send()
        .await
        .expect("final list")
        .error_for_status()
        .expect("final list 200")
        .json()
        .await
        .expect("final list json");
    assert!(final_list.as_array().unwrap().is_empty());
}

const SLOW_ARTICLE_TITLE: &str = "Why Pacing Beats Polish";
const SLOW_ARTICLE_DELAY: Duration = Duration::from_millis(600);

/// A local HTTP server that waits `SLOW_ARTICLE_DELAY` before serving an article page.
async fn spawn_slow_article_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind mock server");
    let addr = listener.local_addr().expect("mock addr");
    let paragraph = "Editors who cut for rhythm keep viewers watching longer than editors who polish every frame, \
        because pacing sets expectations, rewards attention, and makes each new shot feel earned by the one before it.";
    let paragraphs: String = (0..8).map(|i| format!("<p>Point {i}. {paragraph}</p>\n")).collect();
    let html = format!(
        "<!doctype html><html><head><title>{SLOW_ARTICLE_TITLE}</title>\
         <meta property=\"og:title\" content=\"{SLOW_ARTICLE_TITLE}\">\
         <meta name=\"author\" content=\"Mock Author\"></head>\
         <body><article><h1>{SLOW_ARTICLE_TITLE}</h1>\n{paragraphs}</article></body></html>"
    );
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let html = html.clone();
            tokio::spawn(async move {
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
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

async fn get_capture(http: &reqwest::Client, base: &str, id: &str) -> Value {
    http.get(format!("{base}/api/captures/{id}"))
        .send()
        .await
        .expect("get capture")
        .error_for_status()
        .expect("get capture 200")
        .json()
        .await
        .expect("capture json")
}

#[tokio::test]
async fn live_daemon_async_capture_saves_instantly_and_enriches_in_background() {
    let vault = TempDir::new().expect("temp vault");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("reqwest client");
    let (_guard, base) = start_daemon(vault.path(), &http).await;
    let mock = spawn_slow_article_server().await;

    // 1. Two async captures of slow pages return before the page has even been served.
    let mut ids = Vec::new();
    for path in ["untouched", "edited"] {
        let started = Instant::now();
        let saved: Value = http
            .post(format!("{base}/api/capture"))
            .json(&json!({
                "content": format!("{mock}/{path}"),
                "intent": "look at this later",
                "async_enrich": true
            }))
            .send()
            .await
            .expect("async capture")
            .error_for_status()
            .expect("async capture 200")
            .json()
            .await
            .expect("async capture json");
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(300), "async capture took {elapsed:?}");
        let fm = &saved["frontmatter"];
        assert_eq!(fm["enrichment_status"], "pending");
        assert_eq!(fm["title"], "look at this later");
        assert_eq!(fm["source_url"], format!("{mock}/{path}"));
        ids.push(fm["id"].as_str().expect("capture id").to_string());
    }
    let (untouched_id, edited_id) = (&ids[0], &ids[1]);

    let listed: Value = http
        .get(format!("{base}/api/captures"))
        .send()
        .await
        .expect("list captures")
        .json()
        .await
        .expect("list json");
    assert!(listed
        .as_array()
        .unwrap()
        .iter()
        .all(|h| h["enrichment_status"] == "pending"));

    // 2. Edit one capture while its enrichment is still in flight.
    let patched: Value = http
        .patch(format!("{base}/api/captures/{edited_id}"))
        .json(&json!({
            "title": "My pacing reference",
            "intent": "cite in the pacing essay",
            "pinned": true,
            "tags": ["essay"]
        }))
        .send()
        .await
        .expect("patch capture")
        .error_for_status()
        .expect("patch 200")
        .json()
        .await
        .expect("patch json");
    assert_eq!(patched["frontmatter"]["enrichment_status"], "pending");
    assert_eq!(patched["frontmatter"]["pinned"], true);

    // 3. Both finish enriching within ~2s.
    let deadline = Instant::now() + Duration::from_secs(3);
    let (untouched, edited) = loop {
        let a = get_capture(&http, &base, untouched_id).await;
        let b = get_capture(&http, &base, edited_id).await;
        let done = |v: &Value| v["frontmatter"]["enrichment_status"] != "pending";
        if done(&a) && done(&b) {
            break (a, b);
        }
        assert!(Instant::now() < deadline, "enrichment still pending: {a} {b}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    let fm = &untouched["frontmatter"];
    assert_eq!(fm["enrichment_status"], "done");
    assert_eq!(fm["title"], SLOW_ARTICLE_TITLE);
    assert_eq!(fm["author"], "Mock Author");
    assert_eq!(fm["type"], "article");
    assert!(untouched["body"].as_str().unwrap().contains("Editors who cut for rhythm"));

    // The edit made mid-flight survives; the article body is still merged in.
    let fm = &edited["frontmatter"];
    assert_eq!(fm["enrichment_status"], "done");
    assert_eq!(fm["title"], "My pacing reference");
    assert_eq!(fm["intent"], "cite in the pacing essay");
    assert_eq!(fm["pinned"], true);
    assert_eq!(fm["tags"], json!(["essay"]));
    assert!(edited["body"].as_str().unwrap().contains("Editors who cut for rhythm"));

    // 4. The index agrees with the files.
    let pinned: Value = http
        .get(format!("{base}/api/captures?pinned=true"))
        .send()
        .await
        .expect("pinned list")
        .json()
        .await
        .expect("pinned json");
    let pinned = pinned.as_array().unwrap();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0]["id"], edited_id.as_str());
    assert_eq!(pinned[0]["title"], "My pacing reference");
    assert_eq!(pinned[0]["enrichment_status"], "done");

    // 5. Without async_enrich the request still waits for enrichment.
    let started = Instant::now();
    let sync_saved: Value = http
        .post(format!("{base}/api/capture"))
        .json(&json!({ "content": format!("{mock}/sync"), "intent": "look at this later" }))
        .send()
        .await
        .expect("sync capture")
        .error_for_status()
        .expect("sync capture 200")
        .json()
        .await
        .expect("sync capture json");
    assert!(started.elapsed() >= SLOW_ARTICLE_DELAY);
    assert_eq!(sync_saved["frontmatter"]["title"], SLOW_ARTICLE_TITLE);
    assert!(sync_saved["frontmatter"].get("enrichment_status").is_none());
}

/// A client of the daemon's `GET /api/events` stream that checks revisions only ever increase.
struct EventStream {
    resp: reqwest::Response,
    buf: String,
    last_revision: Option<u64>,
}

impl EventStream {
    async fn open(base: &str) -> Self {
        // No overall timeout: the stream stays open for the whole test.
        let resp = reqwest::Client::new()
            .get(format!("{base}/api/events"))
            .header("accept", "text/event-stream")
            .send()
            .await
            .expect("open event stream")
            .error_for_status()
            .expect("event stream 200");
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        Self { resp, buf: String::new(), last_revision: None }
    }

    /// The next event as `(kind, data)`, or `None` if nothing arrives within `wait`.
    /// Keep-alive comments are skipped.
    async fn next_within(&mut self, wait: Duration) -> Option<(String, Value)> {
        let deadline = Instant::now() + wait;
        loop {
            while let Some(end) = self.buf.find("\n\n") {
                let frame: String = self.buf.drain(..end + 2).collect();
                let field = |name: &str| frame.lines().find_map(|l| l.strip_prefix(name)).map(str::to_string);
                let (Some(kind), Some(data)) = (field("event: "), field("data: ")) else {
                    continue;
                };
                let data: Value = serde_json::from_str(&data).expect("event data is JSON");
                assert_eq!(data["kind"], kind.as_str(), "SSE event name matches its kind");
                let revision = data["revision"].as_u64().expect("event revision");
                if let Some(last) = self.last_revision {
                    assert!(revision > last, "revision went from {last} to {revision} ({kind})");
                }
                self.last_revision = Some(revision);
                return Some((kind, data));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let chunk = tokio::time::timeout(left, self.resp.chunk()).await.ok()?;
            let chunk = chunk.expect("read event stream").expect("event stream stays open");
            self.buf.push_str(std::str::from_utf8(&chunk).expect("utf-8 event stream"));
        }
    }

    /// Asserts the very next event is `kind` (with `id`, when given) and arrives within `wait`.
    async fn expect_next(&mut self, kind: &str, id: Option<&str>, wait: Duration) -> Value {
        let (got, data) = self
            .next_within(wait)
            .await
            .unwrap_or_else(|| panic!("no `{kind}` event within {wait:?}"));
        assert_eq!(got, kind, "unexpected event {data}");
        if let Some(id) = id {
            assert_eq!(data["id"], id, "event for the wrong capture: {data}");
        }
        data
    }

    /// Skips events until `kind` for `id` arrives within `wait`.
    async fn expect_eventually(&mut self, kind: &str, id: &str, wait: Duration) -> Value {
        let deadline = Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.next_within(left).await {
                Some((got, data)) if got == kind && data["id"] == id => return data,
                Some(_) => {}
                None => panic!("no `{kind}` event for {id} within {wait:?}"),
            }
        }
    }

    /// Reads until no event arrives for `quiet`, absorbing the file watcher's echoes of earlier writes.
    async fn drain_until_quiet(&mut self, quiet: Duration) {
        while self.next_within(quiet).await.is_some() {}
    }
}

#[tokio::test]
async fn live_daemon_streams_vault_changes_over_sse() {
    // Long enough for the 400ms file watcher debounce to flush its echo of an API write.
    const QUIET: Duration = Duration::from_millis(800);
    const REALTIME: Duration = Duration::from_millis(500);

    let vault = TempDir::new().expect("temp vault");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("reqwest client");
    let (_guard, base) = start_daemon(vault.path(), &http).await;
    let mock = spawn_slow_article_server().await;

    // 1. The stream opens with `connected` right away.
    let mut events = EventStream::open(&base).await;
    let connected = events.expect_next("connected", None, REALTIME).await;
    assert!(connected["revision"].is_u64());
    assert!(connected.get("id").is_none());

    // 2. An async capture announces itself as soon as it is saved, then again once enriched.
    let started = Instant::now();
    let saved: Value = http
        .post(format!("{base}/api/capture"))
        .json(&json!({ "content": format!("{mock}/live"), "intent": "watch live", "async_enrich": true }))
        .send()
        .await
        .expect("async capture")
        .error_for_status()
        .expect("async capture 200")
        .json()
        .await
        .expect("async capture json");
    let id = saved["frontmatter"]["id"].as_str().expect("capture id").to_string();
    events.expect_next("capture_created", Some(&id), REALTIME).await;
    assert!(started.elapsed() < REALTIME, "capture_created took {:?}", started.elapsed());
    events
        .expect_eventually("capture_enriched", &id, SLOW_ARTICLE_DELAY + Duration::from_secs(3))
        .await;
    events.drain_until_quiet(QUIET).await;

    // 3. PATCH, add a space, and DELETE each arrive as the next event, in real time.
    let started = Instant::now();
    http.patch(format!("{base}/api/captures/{id}"))
        .json(&json!({ "title": "Live title" }))
        .send()
        .await
        .expect("patch capture")
        .error_for_status()
        .expect("patch 200");
    events.expect_next("capture_updated", Some(&id), REALTIME).await;
    assert!(started.elapsed() < REALTIME, "capture_updated took {:?}", started.elapsed());
    events.drain_until_quiet(QUIET).await;

    let started = Instant::now();
    http.post(format!("{base}/api/spaces"))
        .json(&json!({ "name": "Live Space" }))
        .send()
        .await
        .expect("add space")
        .error_for_status()
        .expect("add space 200");
    let spaces = events.expect_next("spaces_changed", None, REALTIME).await;
    assert!(spaces.get("id").is_none());
    assert!(started.elapsed() < REALTIME, "spaces_changed took {:?}", started.elapsed());
    events.drain_until_quiet(QUIET).await;

    let started = Instant::now();
    http.delete(format!("{base}/api/captures/{id}"))
        .send()
        .await
        .expect("delete capture")
        .error_for_status()
        .expect("delete 200");
    events.expect_next("capture_deleted", Some(&id), REALTIME).await;
    assert!(started.elapsed() < REALTIME, "capture_deleted took {:?}", started.elapsed());
    events.drain_until_quiet(QUIET).await;

    // 4. Files written outside the daemon (stdio MCP, the CLI, Obsidian) reach the stream through
    //    the file watcher.
    let file = vault.path().join("captures/01OUTSIDE-note.md");
    std::fs::write(
        &file,
        "---\nid: 01OUTSIDE\ntype: note\ntitle: Written elsewhere\ncaptured_at: 2025-01-01T00:00:00Z\n\
         space: inbox\nintent: from another process\n---\n\nnotes about kerning",
    )
    .expect("write external capture");
    events.expect_eventually("capture_updated", "01OUTSIDE", Duration::from_secs(3)).await;
    std::fs::remove_file(&file).expect("remove external capture");
    events.expect_eventually("capture_deleted", "01OUTSIDE", Duration::from_secs(3)).await;
}

async fn mcp_brain_search(http: &reqwest::Client, base: &str, query: &str) -> String {
    let resp: Value = http
        .post(format!("{base}/mcp"))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "brain_search", "arguments": { "query": query } }
        }))
        .send()
        .await
        .expect("mcp brain_search")
        .error_for_status()
        .expect("mcp brain_search 200")
        .json()
        .await
        .expect("mcp search json");
    resp["result"]["content"][0]["text"].as_str().expect("search text").to_string()
}

async fn search_ids(http: &reqwest::Client, base: &str, q: &str) -> Vec<String> {
    let hits: Value = http
        .get(format!("{base}/api/search"))
        .query(&[("q", q)])
        .send()
        .await
        .expect("search")
        .error_for_status()
        .expect("search 200")
        .json()
        .await
        .expect("search json");
    hits.as_array()
        .expect("hits array")
        .iter()
        .filter_map(|h| h["id"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn live_daemon_screenshot_ocr_text_is_searchable() {
    const REALTIME: Duration = Duration::from_millis(500);
    const QUIET: Duration = Duration::from_millis(800);
    // A real 1×1 PNG.
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    let vault = TempDir::new().expect("temp vault");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("reqwest client");
    let (_guard, base) = start_daemon(vault.path(), &http).await;
    let mut events = EventStream::open(&base).await;
    events.expect_next("connected", None, REALTIME).await;

    // 1. OCR finished before save: one request carries the image and its text.
    let saved: Value = http
        .post(format!("{base}/api/capture"))
        .json(&json!({
            "content": "hook timing",
            "intent": "hook timing",
            "attachment_base64": PNG_B64,
            "attachment_ext": "png",
            "ocr_text": "Engram Creative Brain — Retention Hook 04:12\nPlatypus cut lands on beat three.",
            "skip_enrich": true
        }))
        .send()
        .await
        .expect("capture with ocr")
        .error_for_status()
        .expect("capture with ocr 200")
        .json()
        .await
        .expect("capture json");
    let first = saved["frontmatter"]["id"].as_str().expect("id").to_string();
    assert_eq!(saved["frontmatter"]["type"], "screenshot");
    assert!(saved["body"].as_str().unwrap().starts_with("## Text in Image\n\nEngram Creative Brain"));
    assert!(saved["frontmatter"]["word_count"].as_u64().unwrap() > 0);
    let md = std::fs::read_to_string(vault.path().join(saved["rel_path"].as_str().unwrap())).unwrap();
    assert!(md.contains("## Text in Image\n\nEngram Creative Brain — Retention Hook 04:12"), "{md}");
    assert_eq!(search_ids(&http, &base, "platypus").await, vec![first.clone()]);
    assert!(mcp_brain_search(&http, &base, "platypus beat").await.contains(&first));
    events.drain_until_quiet(QUIET).await;

    // 2. OCR still running at save: instant save, then a PATCH adds the text.
    let note = "Compare against our pricing page.";
    let saved: Value = http
        .post(format!("{base}/api/capture"))
        .json(&json!({
            "content": note,
            "intent": "pricing grid",
            "attachment_base64": PNG_B64,
            "attachment_ext": "png",
            "skip_enrich": true
        }))
        .send()
        .await
        .expect("capture without ocr")
        .error_for_status()
        .expect("capture without ocr 200")
        .json()
        .await
        .expect("capture json");
    let second = saved["frontmatter"]["id"].as_str().expect("id").to_string();
    assert!(search_ids(&http, &base, "narwhal").await.is_empty());
    events.drain_until_quiet(QUIET).await;

    let ocr = json!({ "ocr_text": "Narwhal Team plan\n$29 per seat, billed yearly" });
    let expected_body = format!("{note}\n\n## Text in Image\n\nNarwhal Team plan\n$29 per seat, billed yearly");
    let patched: Value = http
        .patch(format!("{base}/api/captures/{second}"))
        .json(&ocr)
        .send()
        .await
        .expect("ocr patch")
        .error_for_status()
        .expect("ocr patch 200")
        .json()
        .await
        .expect("patch json");
    events.expect_next("capture_updated", Some(&second), REALTIME).await;
    events.drain_until_quiet(QUIET).await;
    assert_eq!(patched["body"], expected_body);

    // A duplicate OCR retry is a true no-op: no duplicate section and no spurious SSE event.
    let retry: Value = http
        .patch(format!("{base}/api/captures/{second}"))
        .json(&ocr)
        .send()
        .await
        .expect("ocr retry patch")
        .error_for_status()
        .expect("ocr retry 200")
        .json()
        .await
        .expect("retry json");
    assert_eq!(retry["body"], expected_body);
    assert!(
        events.next_within(Duration::from_millis(400)).await.is_none(),
        "no-op duplicate OCR patch must not emit SSE events"
    );
    let got = get_capture(&http, &base, &second).await;
    assert_eq!(got["body"].as_str().unwrap().matches("## Text in Image").count(), 1);
    assert_eq!(got["frontmatter"]["intent"], "pricing grid");
    assert_eq!(search_ids(&http, &base, "narwhal").await, vec![second.clone()]);
    assert!(mcp_brain_search(&http, &base, "narwhal seat").await.contains(&second));
}

/// Real daemon + Apple's on-device `NLContextualEmbedding`: saves stay instant, vectors are
/// built in the background, and conceptual queries with no shared keywords find the right
/// capture over `GET /api/search` and Streamable HTTP MCP, while absent words still find nothing.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn live_daemon_semantic_hybrid_search_over_http_and_mcp() {
    if tokio::task::spawn_blocking(engram_index::AppleContextualEmbedder::load)
        .await
        .unwrap()
        .is_none()
    {
        eprintln!("skipping: NLContextualEmbedding assets unavailable on this Mac");
        return;
    }
    let vault = TempDir::new().expect("temp vault");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("reqwest client");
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
        let saved: Value = http
            .post(format!("{base}/api/capture"))
            .json(&json!({ "content": note, "intent": "", "skip_enrich": true }))
            .send()
            .await
            .expect("capture")
            .error_for_status()
            .expect("capture 200")
            .json()
            .await
            .expect("capture json");
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(300), "capture took {elapsed:?}");
        ids.push(saved["frontmatter"]["id"].as_str().expect("id").to_string());
    }

    // Background embedding catches up and is reported by /api/status.
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        let status: Value = http
            .get(format!("{base}/api/status"))
            .send()
            .await
            .expect("status")
            .json()
            .await
            .expect("status json");
        if status["embedded_count"] == 4 {
            break status;
        }
        assert!(Instant::now() < deadline, "embeddings never caught up: {status}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(status["embedding_model"], "apple-nl-contextual-en-v1");
    assert_eq!(status["capture_count"], 4);

    for (query, want) in [
        ("hook viewers in first 3 seconds", 1),
        ("midnight landing page idea", 0),
        ("concurrency lock bug in backend code", 2),
    ] {
        let started = Instant::now();
        let hits = search_ids(&http, &base, query).await;
        eprintln!("GET /api/search {query:?}: {} hit(s) in {:?}", hits.len(), started.elapsed());
        assert_eq!(hits.first(), Some(&ids[want]), "{query:?} -> {hits:?}");
        let mcp: Value = serde_json::from_str(&mcp_brain_search(&http, &base, query).await).expect("mcp json");
        assert_eq!(mcp["results"][0]["id"], ids[want].as_str(), "MCP {query:?}: {mcp}");
    }

    for absent in ["quokka", "narwhal"] {
        assert!(search_ids(&http, &base, absent).await.is_empty(), "{absent:?} matched");
        let mcp = mcp_brain_search(&http, &base, absent).await;
        let results: Value = serde_json::from_str(&mcp).expect("mcp json");
        assert_eq!(results["results"], json!([]), "{absent:?} matched over MCP");
    }

    // An edit refreshes the capture's vector in the background.
    let patched = http
        .patch(format!("{base}/api/captures/{}", ids[3]))
        .json(&json!({
            "title": "Annual pricing table with three plan tiers",
            "body": "Annual pricing table with three plan tiers"
        }))
        .send()
        .await
        .expect("patch");
    assert!(patched.status().is_success());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let hits = search_ids(&http, &base, "subscription cost comparison grid").await;
        if hits.first() == Some(&ids[3]) {
            break;
        }
        assert!(Instant::now() < deadline, "edited capture never re-embedded: {hits:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Concept axes the embeddings stub scores text on.
const STUB_AXES: &[&[&str]] = &[&["hook", "retention", "cold open"], &["pricing", "billing"], &["sourdough", "bread"]];

/// A local OpenAI-compatible `/v1/embeddings` endpoint returning concept-axis vectors, so the
/// real daemon embeds (and auto-links) deterministically.
async fn spawn_embeddings_stub() -> String {
    async fn embeddings(axum::Json(req): axum::Json<Value>) -> axum::Json<Value> {
        let text = req["input"].as_str().unwrap_or_default().to_lowercase();
        let mut v: Vec<f32> = STUB_AXES
            .iter()
            .map(|words| words.iter().filter(|w| text.contains(*w)).count() as f32)
            .collect();
        v.push(0.2);
        axum::Json(json!({ "data": [{ "embedding": v }] }))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind embeddings stub");
    let addr = listener.local_addr().expect("stub addr");
    let app = axum::Router::new().route("/v1/embeddings", axum::routing::post(embeddings));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1/embeddings")
}

async fn get_json(http: &reqwest::Client, url: String) -> (u16, Value) {
    let resp = http.get(url).send().await.expect("GET");
    (resp.status().as_u16(), resp.json().await.unwrap_or(Value::Null))
}

async fn post_json(http: &reqwest::Client, url: String, body: Value) -> (u16, Value) {
    let resp = http.post(url).json(&body).send().await.expect("POST");
    (resp.status().as_u16(), resp.json().await.unwrap_or(Value::Null))
}

async fn mcp_tool(http: &reqwest::Client, base: &str, tool: &str, args: Value) -> Value {
    let (status, resp) = post_json(
        http,
        format!("{base}/mcp"),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } }),
    )
    .await;
    assert_eq!(status, 200);
    assert!(resp["result"]["isError"].is_null(), "{tool}: {resp}");
    serde_json::from_str(resp["result"]["content"][0]["text"].as_str().expect("tool text")).expect("tool json")
}

/// Poll `GET {url}` until `ready` accepts the body (10s budget).
async fn wait_for(http: &reqwest::Client, url: String, what: &str, ready: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, body) = get_json(http, url.clone()).await;
        if ready(&body) {
            return body;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}: {body}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The real daemon binary: groups and media categories on save, Tier 1 cross-area auto-linking
/// after background embedding (with the file watcher running), the brain graph at every zoom
/// level, link and access endpoints, and the graph MCP tools over `/mcp`.
#[tokio::test]
async fn live_daemon_brain_graph_auto_links_and_mcp_graph_tools() {
    let vault = TempDir::new().expect("temp vault");
    let mut cfg = engram_core::init_vault(vault.path(), vec![]).expect("init vault");
    cfg.embeddings.provider = "openai".into();
    cfg.embeddings.endpoint = spawn_embeddings_stub().await;
    cfg.embeddings.model = "stub-axes".into();
    let paths = engram_core::VaultPaths::from_root(&cfg.vault_dir);
    engram_core::save_config(&paths, &cfg).expect("save config");
    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().expect("reqwest client");
    let (_guard, base) = start_daemon(vault.path(), &http).await;
    wait_for(&http, format!("{base}/api/status"), "embedder", |s| s["embedding_model"] == "stub-axes").await;

    let save = |body: Value| {
        let (http, base) = (http.clone(), base.clone());
        async move {
            let (status, item) = post_json(&http, format!("{base}/api/capture"), body).await;
            assert_eq!(status, 200, "{item}");
            item
        }
    };
    let a = save(json!({
        "content": "Cold open hook with a retention spike", "intent": "hook reference",
        "space": "video-editing", "group": "Storytelling/Hooks", "media_category": "Tweet", "skip_enrich": true
    }))
    .await;
    assert_eq!(a["frontmatter"]["group"], "storytelling/hooks");
    assert_eq!(a["frontmatter"]["media_category"], "tweet");
    let a = a["frontmatter"]["id"].as_str().expect("id").to_string();
    wait_for(&http, format!("{base}/api/status"), "first embedding", |s| s["embedded_count"] == 1).await;

    let b = save(json!({
        "content": "Onboarding checklist that opens with a hook for retention", "intent": "activation",
        "space": "building", "skip_enrich": true
    }))
    .await["frontmatter"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let c = save(json!({
        "content": "Sourdough bread starter schedule", "intent": "weekend", "space": "personal", "skip_enrich": true
    }))
    .await["frontmatter"]["id"]
        .as_str()
        .expect("id")
        .to_string();

    // B is auto-linked to A across areas once it is embedded.
    let item = wait_for(&http, format!("{base}/api/captures/{b}"), "auto link", |i| {
        i["frontmatter"]["links"].as_array().is_some_and(|l| !l.is_empty())
    })
    .await;
    let links = item["frontmatter"]["links"].as_array().expect("links");
    assert_eq!(links.len(), 1, "{links:?}");
    assert_eq!((links[0]["target"].as_str(), links[0]["source"].as_str()), (Some(a.as_str()), Some("auto")));
    let raw = std::fs::read_to_string(vault.path().join(item["rel_path"].as_str().expect("rel_path"))).expect("read md");
    assert!(raw.contains("source: auto"), "{raw}");
    // The link write (seen by the watcher) does not set off another embed or more links.
    wait_for(&http, format!("{base}/api/status"), "all embedded", |s| s["embedded_count"] == 3).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let (_, again) = get_json(&http, format!("{base}/api/captures/{b}")).await;
    assert_eq!(again["frontmatter"]["links"], item["frontmatter"]["links"]);
    let (_, unrelated) = get_json(&http, format!("{base}/api/captures/{c}")).await;
    assert!(unrelated["frontmatter"].get("links").is_none(), "{unrelated}");

    // Filters by group (nested) and media category.
    let (_, listed) = get_json(&http, format!("{base}/api/captures?group=storytelling&media_category=tweet")).await;
    assert_eq!(listed.as_array().map(|l| l.len()), Some(1));
    assert_eq!(listed[0]["link_count"], 1);

    // Brain → area → group.
    let (status, g) = get_json(&http, format!("{base}/api/brain/graph?root=brain")).await;
    assert_eq!(status, 200, "{g}");
    assert_eq!((g["total_captures"].as_u64(), g["total_links"].as_u64(), g["growth_stage"].as_str()), (Some(3), Some(1), Some("seed")));
    assert!(g["edges"].as_array().expect("edges").iter().any(|e| e["source"] == "space:building" && e["target"] == "space:video-editing"));
    for n in g["nodes"].as_array().expect("nodes") {
        for axis in ["x", "y", "z"] {
            assert!(n[axis].as_f64().expect("coord").abs() <= 1.0, "{n}");
        }
    }
    let (_, again) = get_json(&http, format!("{base}/api/brain/graph?root=brain")).await;
    assert_eq!(again, g, "layout is deterministic");
    let (_, area) = get_json(&http, format!("{base}/api/brain/graph?root=space:video-editing")).await;
    assert_eq!(area["nodes"][0]["id"], "group:video-editing/storytelling");
    assert_eq!(area["cross_area_anchors"][0]["space"], "building");
    let (_, hooks) = get_json(&http, format!("{base}/api/brain/graph?root=group:video-editing/storytelling/hooks")).await;
    assert_eq!(hooks["nodes"][0]["id"], a.as_str());
    assert_eq!(hooks["breadcrumbs"].as_array().map(|b| b.len()), Some(4));
    let (status, _) = get_json(&http, format!("{base}/api/brain/graph?root=group:video-editing/missing")).await;
    assert_eq!(status, 404);

    // Related, links and access over HTTP.
    let (_, related) = get_json(&http, format!("{base}/api/captures/{a}/related?limit=5")).await;
    assert_eq!(related[0]["hit"]["id"], b.as_str());
    assert!(related[0]["similarity"].as_f64().expect("similarity") > 0.9);
    let (status, _) = post_json(&http, format!("{base}/api/captures/{a}/links"), json!({"target": c, "reason": "weekend hook"})).await;
    assert_eq!(status, 200);
    let (_, related) = get_json(&http, format!("{base}/api/captures/{a}/related")).await;
    assert_eq!(related[0]["hit"]["id"], c.as_str());
    let deleted = http.delete(format!("{base}/api/captures/{a}/links/{c}")).send().await.expect("DELETE");
    assert_eq!(deleted.status().as_u16(), 200);

    // MCP graph tools; agent reads count toward maturity.
    let got = mcp_tool(&http, &base, "brain_get", json!({"id": a})).await;
    assert_eq!(got["activity"]["agent_reads"], 1);
    let linked = mcp_tool(&http, &base, "brain_link", json!({"source_id": c, "target": "building", "target_kind": "space", "reason": "team snacks"})).await;
    assert_eq!(linked["link"]["source"], "agent");
    let rel = mcp_tool(&http, &base, "brain_related", json!({"id": b})).await;
    assert_eq!(rel["results"][0]["id"], a.as_str());
    let graph = mcp_tool(&http, &base, "brain_graph", json!({})).await;
    assert_eq!(graph["total_links"], 2);
    let (_, acc) = post_json(&http, format!("{base}/api/captures/{a}/access"), json!({})).await;
    assert_eq!((acc["access_count"].as_u64(), acc["agent_reads"].as_u64()), (Some(2), Some(1)));
}

/// A local Gemini Decisions endpoint: files every capture under `reading/storytelling`, calls
/// images UI designs, links to Instagram Content and to every neighbor it is asked about.
/// Rejects requests without the expected `x-goog-api-key` header or with a query string.
async fn spawn_decisions_stub() -> String {
    async fn decide(headers: axum::http::HeaderMap, uri: axum::http::Uri, axum::Json(body): axum::Json<Value>) -> (axum::http::StatusCode, axum::Json<Value>) {
        let key = headers.get("x-goog-api-key").and_then(|v| v.to_str().ok());
        if key != Some(DECISIONS_KEY) || uri.query().is_some() || body["model"] != "gemini-decision-1" {
            return (axum::http::StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": "bad request" })));
        }
        // Delay screenshot decisions so the test proves POST /api/capture returns before Decisions finishes.
        if body["questions"].get("image_category").is_some() {
            tokio::time::sleep(Duration::from_millis(600)).await;
        }
        let mut answers = json!({
            "space": { "choice": "reading", "confidence": 0.94 },
            "group": { "choice": "reading/storytelling", "confidence": 0.9 },
            "is_inspiration": { "probability": 0.88 },
            "connect_space:instagram-content": { "probability": 0.86 },
            "connect_space:building": { "probability": 0.15 }
        });
        let ids: Vec<String> = body["questions"].as_object().map(|q| q.keys().cloned().collect()).unwrap_or_default();
        for id in ids {
            if id == "image_category" && body["input"][1]["inline_data"]["mime_type"] == "image/png" {
                answers[id.as_str()] = json!({ "choice": "ui-design", "confidence": 0.9 });
            } else if id.starts_with("connect_cap:") {
                answers[id.as_str()] = json!({ "probability": 0.83 });
            }
        }
        (axum::http::StatusCode::OK, axum::Json(json!({ "answers": answers })))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind decisions stub");
    let addr = listener.local_addr().expect("stub addr");
    let app = axum::Router::new().route("/v1beta/decisions", axum::routing::post(decide));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1beta/decisions")
}

const DECISIONS_KEY: &str = "e2e-decisions-key";

/// The real daemon binary with `[decisions] provider = "gemini-decisions"` pointed at a local
/// stub: saves stay instant, then a background pass files a screenshot, sets its group and
/// image category, and links it to another area and a neighbor capture, live over SSE and in
/// the brain graph.
#[tokio::test]
async fn live_daemon_decisions_route_screenshots_and_connect_areas() {
    let vault = TempDir::new().expect("temp vault");
    let mut cfg = engram_core::init_vault(vault.path(), vec![]).expect("init vault");
    cfg.embeddings.provider = "openai".into();
    cfg.embeddings.endpoint = spawn_embeddings_stub().await;
    cfg.embeddings.model = "stub-axes".into();
    cfg.decisions.provider = "gemini-decisions".into();
    cfg.decisions.endpoint = Some(spawn_decisions_stub().await);
    cfg.decisions.api_key_env = Some("ENGRAM_E2E_DECISIONS_KEY".into());
    cfg.spaces.push(engram_protocol::SpaceDef {
        slug: "instagram-content".into(),
        name: "Instagram Content".into(),
        description: "Reels, carousels and captions for the Instagram page.".into(),
    });
    let paths = engram_core::VaultPaths::from_root(&cfg.vault_dir);
    engram_core::save_config(&paths, &cfg).expect("save config");
    let raw_config = std::fs::read_to_string(&paths.config_file).expect("read config");
    assert!(raw_config.contains("[decisions]") && !raw_config.contains(DECISIONS_KEY), "{raw_config}");

    let http = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().expect("reqwest client");
    let (_guard, base) = start_daemon_with_env(vault.path(), &http, &[("ENGRAM_E2E_DECISIONS_KEY", DECISIONS_KEY)]).await;
    let status = wait_for(&http, format!("{base}/api/status"), "embedder", |s| s["embedding_model"] == "stub-axes").await;
    assert_eq!(status["decisions_provider"], "gemini-decisions");

    // A storytelling article the user filed: Decisions keeps its space, links it to Instagram.
    let (status, article) = post_json(&http, format!("{base}/api/capture"), json!({
        "content": "Storytelling article: the cold open hook that keeps readers going",
        "intent": "storytelling reference", "space": "reading", "group": "storytelling", "skip_enrich": true
    }))
    .await;
    assert_eq!(status, 200, "{article}");
    let article_id = article["frontmatter"]["id"].as_str().expect("id").to_string();
    let article = wait_for(&http, format!("{base}/api/captures/{article_id}"), "article space link", |i| {
        i["frontmatter"]["links"].as_array().is_some_and(|l| !l.is_empty())
    })
    .await;
    assert_eq!(article["frontmatter"]["space"], "reading");
    assert_eq!(article["frontmatter"]["links"][0]["target"], "instagram-content");
    assert_eq!(article["frontmatter"]["links"][0]["target_kind"], "space");
    assert_eq!(article["frontmatter"]["links"][0]["reason"], "Connected to Instagram Content");
    wait_for(&http, format!("{base}/api/status"), "article embedded", |s| s["embedded_count"] == 1).await;

    // A screenshot saves instantly into the inbox.
    let mut events = EventStream::open(&base).await;
    events.expect_next("connected", None, Duration::from_secs(2)).await;
    let started = Instant::now();
    let (status, shot) = post_json(&http, format!("{base}/api/capture"), json!({
        "content": "Screenshot", "intent": "hook layout",
        "attachment_base64": "iVBORw0KGgo=", "attachment_ext": "png", "skip_enrich": true
    }))
    .await;
    let elapsed = started.elapsed();
    assert_eq!(status, 200, "{shot}");
    assert!(elapsed < Duration::from_millis(500), "save waited for Decisions: {elapsed:?}");
    assert_eq!(shot["frontmatter"]["space"], "inbox");
    let shot_id = shot["frontmatter"]["id"].as_str().expect("id").to_string();

    // The background pass files it and connects it, announced over SSE.
    events.expect_eventually("capture_updated", &shot_id, Duration::from_secs(10)).await;
    let item = wait_for(&http, format!("{base}/api/captures/{shot_id}"), "screenshot decisions", |i| {
        i["frontmatter"]["media_category"] == "ui-design" && i["frontmatter"]["links"].as_array().is_some_and(|l| l.len() >= 2)
    })
    .await;
    let fm = &item["frontmatter"];
    assert_eq!((fm["space"].as_str(), fm["group"].as_str()), (Some("reading"), Some("storytelling")));
    assert!(fm["tags"].as_array().expect("tags").iter().any(|t| t == "inspiration"), "{fm}");
    let links = fm["links"].as_array().expect("links");
    let space_link = links.iter().find(|l| l["target_kind"] == "space").expect("space link");
    assert_eq!((space_link["target"].as_str(), space_link["source"].as_str()), (Some("instagram-content"), Some("auto")));
    let cap_link = links.iter().find(|l| l["target_kind"] == "capture").expect("capture link");
    assert_eq!((cap_link["target"].as_str(), cap_link["source"].as_str()), (Some(article_id.as_str()), Some("auto")));
    assert!(cap_link["reason"].as_str().expect("reason").starts_with("Related to "), "{cap_link}");

    // Both connections show up in the brain graph.
    let (status, g) = get_json(&http, format!("{base}/api/brain/graph?root=brain")).await;
    assert_eq!(status, 200, "{g}");
    let edges = g["edges"].as_array().expect("edges");
    assert!(edges.iter().any(|e| e["source"] == shot_id.as_str() && e["target"] == "space:instagram-content"), "{g}");
    assert!(edges.iter().any(|e| e["source"] == shot_id.as_str() && e["target"] == article_id.as_str()), "{g}");
    assert!(edges.iter().any(|e| e["source"] == "space:instagram-content" || e["target"] == "space:instagram-content"));

    // On demand: nothing new to change; unknown ids are 404.
    let (status, again) = post_json(&http, format!("{base}/api/captures/{shot_id}/analyze"), json!({})).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["frontmatter"]["media_category"], "ui-design");
    let (status, _) = post_json(&http, format!("{base}/api/captures/NOPE/analyze"), json!({})).await;
    assert_eq!(status, 404);
}

// ---------------------------------------------------------------------------
// Agent bridge (harness status, BYOS Ask, T3 Code handoff) and in-app sync onboarding
// ---------------------------------------------------------------------------

/// Write an executable via `cp`, so no write handle of this process can leak into a child
/// forked concurrently (exec would fail with ETXTBSY).
fn write_exec(dir: &Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let src = dir.join(format!(".{name}.src"));
    std::fs::write(&src, body).expect("write script source");
    assert!(Command::new("/bin/cp").arg(&src).arg(dir.join(name)).status().expect("cp").success());
    std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// A T3 Code MCP endpoint whose `t3_thread_create` returns thread `thr_live`.
async fn spawn_t3_stub() -> String {
    async fn mcp(axum::Json(req): axum::Json<Value>) -> axum::response::Response {
        use axum::response::IntoResponse;
        let result = match req["method"].as_str().unwrap_or("") {
            "initialize" => json!({"protocolVersion": "2024-11-05", "serverInfo": {"name": "t3", "version": "1.0"}}),
            "tools/list" => json!({"tools": [{"name": "t3_thread_create", "inputSchema": {"properties": {"title": {}, "prompt": {}}}}]}),
            "tools/call" => json!({"content": [{"type": "text", "text": "{\"threadId\":\"thr_live\",\"threadUrl\":\"t3code://thread/thr_live\"}"}]}),
            _ => return axum::http::StatusCode::ACCEPTED.into_response(),
        };
        axum::Json(json!({"jsonrpc": "2.0", "id": req["id"], "result": result})).into_response()
    }
    let app = axum::Router::new().route("/mcp", axum::routing::post(mcp));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind t3 stub");
    let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("t3 stub") });
    url
}

/// Read `POST /api/ask` server-sent events until `done` or `error`.
async fn ask_events(base: &str, body: Value) -> Vec<(String, Value)> {
    let mut resp = reqwest::Client::new()
        .post(format!("{base}/api/ask"))
        .json(&body)
        .send()
        .await
        .expect("ask request");
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
    let (mut buf, mut out) = (String::new(), Vec::new());
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(30), resp.chunk())
            .await
            .expect("ask event within 30s")
            .expect("read ask stream")
            .expect("ask stream ended before done");
        buf.push_str(std::str::from_utf8(&chunk).expect("utf-8"));
        while let Some(end) = buf.find("\n\n") {
            let frame: String = buf.drain(..end + 2).collect();
            let field = |name: &str| frame.lines().find_map(|l| l.strip_prefix(name)).map(str::to_string);
            if let (Some(kind), Some(data)) = (field("event: "), field("data: ")) {
                let last = kind == "done" || kind == "error";
                out.push((kind, serde_json::from_str(&data).expect("ask data is JSON")));
                if last {
                    return out;
                }
            }
        }
    }
}

#[tokio::test]
async fn live_daemon_agent_bridge_handoff_and_sync_register() {
    let vault = TempDir::new().expect("vault");
    let bin = TempDir::new().expect("harness bin");
    let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().expect("client");

    // Freshly written scripts can take seconds on first exec while macOS scans them.
    let mut cfg = engram_core::init_vault(vault.path(), vec![]).expect("init vault");
    cfg.agent_bridge.probe_timeout_secs = 15;
    engram_core::save_config(&engram_core::VaultPaths::from_root(vault.path()), &cfg).expect("save config");

    let state = bin.path().display().to_string();
    write_exec(
        bin.path(),
        "claude",
        &format!(
            r#"#!/bin/sh
case "$1" in
  --version) echo "2.1.0 (Claude Code)" ;;
  auth) if [ -f "{state}/logged_in" ]; then echo '{{"loggedIn": true}}'; else echo '{{"loggedIn": false}}'; exit 1; fi ;;
  -p)
    cat > /dev/null
    echo '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Start on motion."}}]}}}}'
    echo '{{"type":"result","subtype":"success","is_error":false,"result":"Start on motion."}}' ;;
esac
"#
        ),
    );
    let t3_url = spawn_t3_stub().await;
    let search_path = bin.path().to_str().expect("utf-8 path").to_string();
    // A file stands in for the macOS Keychain.
    let secrets = TempDir::new().expect("secrets dir");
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

    // 1. Harness status: only the pinned search path counts, so host CLIs never leak in.
    let (status, all) = get_json(&http, format!("{base}/api/harnesses/status")).await;
    assert_eq!(status, 200, "{all}");
    let find = |all: &Value, id: &str| all.as_array().unwrap().iter().find(|h| h["id"] == id).cloned().unwrap();
    assert_eq!(find(&all, "claude")["installed"], true);
    assert_eq!(find(&all, "claude")["auth_state"], "unauthenticated");
    assert_eq!(find(&all, "codex")["installed"], false);
    assert_eq!(find(&all, "t3-code")["auth_state"], "authenticated");

    std::fs::write(bin.path().join("logged_in"), "").expect("sign in");
    let (status, all) = post_json(&http, format!("{base}/api/harnesses/recheck"), json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(find(&all, "claude")["auth_state"], "authenticated");

    // 2. Ask: sources (search hit + linked neighbor), then the streamed answer.
    let (_, neighbor) = post_json(&http, format!("{base}/api/capture"), json!({"content": "Pricing grid with tiers", "intent": "pricing", "skip_enrich": true})).await;
    let neighbor = neighbor["frontmatter"]["id"].as_str().expect("id").to_string();
    let (_, hook) = post_json(
        &http,
        format!("{base}/api/capture"),
        json!({"content": "Cold open hook on motion", "intent": "hooks", "skip_enrich": true, "links": [{"target": neighbor}]}),
    )
    .await;
    let hook = hook["frontmatter"]["id"].as_str().expect("id").to_string();
    let events = ask_events(&base, json!({"query": "cold open hook"})).await;
    let kinds: Vec<&str> = events.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(kinds, ["sources", "delta", "done"], "{events:?}");
    let ids: Vec<&str> = events[0].1["hits"].as_array().unwrap().iter().map(|h| h["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [hook.as_str(), neighbor.as_str()]);
    assert_eq!(events[2].1["full_text"], "Start on motion.");

    // 3. Handoff goes to T3 Code (configured through the environment) and is recorded.
    let (status, resp) = post_json(&http, format!("{base}/api/handoff"), json!({"capture_ids": [hook], "instruction": "Build a demo"})).await;
    assert_eq!(status, 200, "{resp}");
    assert_eq!((resp["harness"].as_str(), resp["launched"].as_bool()), (Some("t3-code"), Some(true)));
    assert_eq!(resp["thread_id"], "thr_live");
    assert_eq!(resp["handoffs_recorded"], 1);
    let item = get_capture(&http, &base, &hook).await;
    assert_eq!(item["frontmatter"]["handoffs"][0]["thread_url"], "t3code://thread/thr_live");

    // 4. In-app sync onboarding against a real sync server.
    let server_dir = TempDir::new().expect("server dir");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind sync server");
    let sync_base = format!("http://{}", listener.local_addr().expect("addr"));
    let server_state = engram_server::build_state_from_env(server_dir.path().to_path_buf(), sync_base.clone())
        .await
        .expect("sync server state");
    let router = engram_server::build_router(server_state);
    tokio::spawn(async move { axum::serve(listener, router).await.expect("sync server") });
    let resp = http
        .post(format!("{base}/api/sync/register"))
        .json(&json!({"server_url": sync_base, "passphrase": "live passphrase"}))
        .send()
        .await
        .expect("register");
    assert_eq!(resp.status(), 200);
    let raw = resp.text().await.expect("body");
    assert!(!raw.contains("live passphrase"));
    let reg: Value = serde_json::from_str(&raw).expect("json");
    assert_eq!(reg["synced"], true, "{reg}");
    let (_, status) = get_json(&http, format!("{base}/api/status")).await;
    assert_eq!(status["sync"]["enabled"], true);
    assert_eq!(status["sync"]["pending_changes"], 0, "{status}");

    // 5. The sync token went to the (stand-in) Keychain, not engram.toml.
    let toml = std::fs::read_to_string(vault.path().join("engram.toml")).expect("engram.toml");
    assert!(!toml.contains("auth_token"), "{toml}");
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(&keychain_file).expect("keychain file")).expect("json");
    let token = stored.as_object().unwrap().values().next().and_then(Value::as_str).expect("stored token").to_string();
    assert!(token.starts_with("eng_"), "{stored}");
    let (status, settings) = get_json(&http, format!("{base}/api/config/settings")).await;
    assert_eq!(status, 200);
    assert_eq!(settings["sync"]["token_in_keychain"], true, "{settings}");
    assert!(!settings.to_string().contains(&token));
    let resp = http.post(format!("{base}/api/sync")).json(&json!({})).send().await.expect("sync");
    assert_eq!(resp.status(), 200, "a manual sync authenticates with the stored token");
}

#[tokio::test]
async fn live_stdio_mcp_brain_get_emits_agent_read_sse_event() {
    use std::io::Write;

    let vault = TempDir::new().expect("temp vault");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("reqwest client");
    let (_guard, base) = start_daemon(vault.path(), &http).await;

    let (status, created) = post_json(
        &http,
        format!("{base}/api/capture"),
        json!({ "content": "Stdio MCP read test note", "intent": "verify SSE", "skip_enrich": true }),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let id = created["frontmatter"]["id"].as_str().expect("id").to_string();

    let mut events = EventStream::open(&base).await;
    events.expect_next("connected", None, Duration::from_secs(5)).await;

    // Run the registered stdio MCP command (`engram --vault <tmp> mcp`) without setting
    // ENGRAM_DAEMON_URL so it discovers the daemon through <vault>/.engram/daemon.url.
    let mut child = Command::new(env!("CARGO_BIN_EXE_engram"))
        .arg("--vault")
        .arg(vault.path())
        .arg("mcp")
        .env_remove("ENGRAM_DAEMON_URL")
        .env("ENGRAM_KEYCHAIN_BACKEND", "none")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn engram mcp");

    {
        let mut stdin = child.stdin.take().expect("mcp stdin");
        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "claude-code", "version": "1.0" }
            }
        });
        let get = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "brain_get", "arguments": { "id": id } }
        });
        writeln!(stdin, "{init}").expect("write init");
        writeln!(stdin, "{get}").expect("write brain_get");
    }

    let output = tokio::task::spawn_blocking(move || child.wait_with_output().expect("wait mcp"))
        .await
        .expect("join mcp");
    assert!(
        output.status.success(),
        "engram mcp failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let data = events
        .expect_next("agent_read", Some(&id), Duration::from_secs(5))
        .await;
    assert_eq!(data["agent"], "claude-code", "{data}");

    let (status, rows) = get_json(&http, format!("{base}/api/activity?capture_id={id}")).await;
    assert_eq!(status, 200, "{rows}");
    assert_eq!(rows[0]["agent_reads"].as_u64(), Some(1));
    assert_eq!(rows[0]["agent_counts"], json!({ "claude-code": 1 }));
}

#[tokio::test]
async fn live_stdio_mcp_space_crud_emits_spaces_changed_sse() {
    use std::io::Write;

    let vault = TempDir::new().expect("temp vault");
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("reqwest client");
    let (_guard, base) = start_daemon(vault.path(), &http).await;

    let mut events = EventStream::open(&base).await;
    events.expect_next("connected", None, Duration::from_secs(5)).await;

    let mut child = Command::new(env!("CARGO_BIN_EXE_engram"))
        .arg("--vault")
        .arg(vault.path())
        .arg("mcp")
        .env_remove("ENGRAM_DAEMON_URL")
        .env("ENGRAM_KEYCHAIN_BACKEND", "none")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn engram mcp");

    {
        let mut stdin = child.stdin.take().expect("mcp stdin");
        let create = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "brain_space_create", "arguments": { "name": "Temp Space" } }
        });
        let delete = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "brain_space_delete", "arguments": { "slug": "temp-space" } }
        });
        writeln!(stdin, "{create}").expect("write create");
        writeln!(stdin, "{delete}").expect("write delete");
    }

    let output = tokio::task::spawn_blocking(move || child.wait_with_output().expect("wait mcp"))
        .await
        .expect("join mcp");
    assert!(
        output.status.success(),
        "engram mcp failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    events
        .expect_next("spaces_changed", None, Duration::from_secs(5))
        .await;
    events
        .expect_next("spaces_changed", None, Duration::from_secs(5))
        .await;
}
