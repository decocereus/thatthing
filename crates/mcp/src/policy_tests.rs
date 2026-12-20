use super::*;
use tempfile::TempDir;

async fn call(server: &McpServer, tool: &str, args: Value) -> (bool, String) {
    let req = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}});
    let resp = server.handle_value(req).await.unwrap();
    (
        resp["result"]["isError"].as_bool().unwrap_or(false),
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_string(),
    )
}

async fn ok(server: &McpServer, tool: &str, args: Value) -> Value {
    let (err, out) = call(server, tool, args).await;
    assert!(!err, "{tool} failed: {out}");
    serde_json::from_str(&out).unwrap()
}

async fn denied(server: &McpServer, tool: &str, args: Value) -> String {
    let (err, out) = call(server, tool, args).await;
    assert!(
        err && out.contains("permission denied"),
        "{tool} was not denied: {out}"
    );
    out
}

fn write_policy(root: &std::path::Path, body: &str) {
    let paths = VaultPaths::from_root(root);
    std::fs::create_dir_all(&paths.local_state_dir).unwrap();
    std::fs::write(policy::policy_path(&paths), body).unwrap();
}

struct Vault {
    _tmp: TempDir,
    root: PathBuf,
    store: Arc<VaultStore>,
    allowed: String,
    hidden: String,
}

impl Vault {
    fn server(&self) -> McpServer {
        McpServer::new(self.root.clone())
            .offline(true)
            .with_store(self.store.clone())
    }

    fn profiled(&self, profile: &str) -> McpServer {
        self.server().with_launch_profile(profile).unwrap()
    }
}

async fn seeded_vault() -> Vault {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    load_or_init_config(&root).unwrap();
    let store = Arc::new(VaultStore::open(&root).unwrap());
    let open = McpServer::new(root.clone())
        .offline(true)
        .with_store(store.clone());
    let allowed = ok(
        &open,
        "brain_capture",
        json!({"content": "zebra stripes layout notes", "intent": "zebra ui reference", "space": "building"}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    let hidden = ok(
        &open,
        "brain_capture",
        json!({"content": "zebra diary entry about my family", "intent": "zebra private", "space": "personal"}),
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_string();
    ok(
        &open,
        "brain_link",
        json!({"source_id": allowed, "target": hidden, "reason": "same zebra"}),
    )
    .await;
    Vault {
        _tmp: tmp,
        root,
        store,
        allowed,
        hidden,
    }
}

#[tokio::test]
async fn client_supplied_names_never_select_a_profile() {
    let v = seeded_vault().await;
    write_policy(&v.root, "[profiles.codex]\nwrite = true\n");

    let stdio = v.server();
    stdio
        .handle_raw_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"codex"}}}"#,
        )
        .await
        .unwrap();
    let msg = denied(
        &stdio,
        "brain_capture",
        json!({"content": "x", "intent": "y"}),
    )
    .await;
    assert!(msg.contains("`default`"), "{msg}");

    let http = v.server().with_agent_name("codex");
    denied(
        &http,
        "brain_capture",
        json!({"content": "x", "intent": "y"}),
    )
    .await;

    let trusted = v.profiled("codex");
    ok(
        &trusted,
        "brain_capture",
        json!({"content": "trusted note", "intent": "ok"}),
    )
    .await;

    assert!(v.server().with_launch_profile("Codex App").is_err());
    assert!(v.server().with_launch_profile("").is_err());
}

#[tokio::test]
async fn space_allowlist_covers_every_read_path() {
    let v = seeded_vault().await;
    write_policy(
        &v.root,
        "[profiles.t3]\nwrite = true\ndelete = true\nspaces = [\"building\"]\n",
    );
    let s = v.profiled("t3");
    let (a, b) = (v.allowed.as_str(), v.hidden.as_str());

    for tool in ["brain_search", "brain_recall"] {
        let args = if tool == "brain_recall" {
            json!({"context":"zebra"})
        } else {
            json!({"query":"zebra"})
        };
        let (err, out) = call(&s, tool, args).await;
        assert!(!err, "{out}");
        assert!(out.contains(a) && !out.contains(b), "{tool}: {out}");
    }
    denied(
        &s,
        "brain_search",
        json!({"query": "zebra", "space": "personal"}),
    )
    .await;

    let recent = ok(&s, "brain_recent", json!({})).await.to_string();
    assert!(recent.contains(a) && !recent.contains(b), "{recent}");

    let error = denied(&s, "brain_get", json!({"id": b})).await;
    assert!(!error.contains("personal") && !error.contains(b));
    denied(&s, "brain_get", json!({"id": &b[..10]})).await;
    let got = ok(&s, "brain_get", json!({"id": a})).await.to_string();
    assert!(!got.contains(b), "brain_get leaked a hidden link: {got}");

    let related = ok(&s, "brain_related", json!({"id": a})).await.to_string();
    assert!(!related.contains(b), "{related}");
    denied(&s, "brain_related", json!({"id": b})).await;

    let graph = ok(&s, "brain_graph", json!({})).await.to_string();
    assert!(
        !graph.contains("space:personal") && !graph.contains(b),
        "{graph}"
    );
    let zoomed = ok(
        &s,
        "brain_graph",
        json!({"root": "space:building", "include_captures": true}),
    )
    .await
    .to_string();
    assert!(
        !zoomed.contains(b) && !zoomed.contains("space:personal"),
        "{zoomed}"
    );
    denied(&s, "brain_graph", json!({"root": "space:personal"})).await;
    denied(&s, "brain_graph", json!({"root": "group:personal/family"})).await;

    let spaces = ok(&s, "brain_list_spaces", json!({})).await;
    let slugs: Vec<&str> = spaces["spaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, vec!["building"]);
    assert!(spaces.get("type_counts").is_none());

    // An unrestricted agent marks the allowed capture as replacing the hidden one, and the other way round.
    let full = McpServer::new(v.root.clone())
        .offline(true)
        .with_store(v.store.clone())
        .with_launch_profile("full")
        .unwrap();
    write_policy(
        &v.root,
        "[profiles.t3]\nspaces = [\"building\"]\n[profiles.full]\nwrite = true\n",
    );
    for (newer, older) in [(a, b), (b, a)] {
        ok(
            &full,
            "brain_update",
            json!({"id": newer, "supersedes": older}),
        )
        .await;
        for (tool, args) in [
            ("brain_review", json!({})),
            ("brain_get", json!({"id": a})),
            ("brain_recent", json!({})),
        ] {
            let out = ok(&s, tool, args).await.to_string();
            assert!(!out.contains(b), "{tool} leaked a hidden capture: {out}");
        }
        ok(
            &full,
            "brain_update",
            json!({"id": newer, "supersedes": ""}),
        )
        .await;
    }
    denied(&s, "brain_review", json!({"space": "personal"})).await;

    denied(&s, "brain_video_transcript", json!({"id": b})).await;
    denied(&s, "brain_video_frames", json!({"capture_id": b})).await;
}

#[tokio::test]
async fn space_allowlist_covers_every_write_path() {
    let v = seeded_vault().await;
    write_policy(
        &v.root,
        "[profiles.t3]\nwrite = true\ndelete = true\nspaces = [\"building\"]\n",
    );
    let s = v.profiled("t3");
    let (a, b) = (v.allowed.as_str(), v.hidden.as_str());

    denied(&s, "brain_link", json!({"source_id": a, "target": b})).await;
    denied(&s, "brain_link", json!({"source_id": b, "target": a})).await;
    denied(
        &s,
        "brain_link",
        json!({"source_id": a, "target": "personal", "target_kind": "space"}),
    )
    .await;
    denied(&s, "brain_unlink", json!({"source_id": a, "target": b})).await;
    denied(
        &s,
        "brain_link",
        json!({"source_id": a, "target": b, "remove": true}),
    )
    .await;

    denied(&s, "brain_update", json!({"id": b, "title": "renamed"})).await;
    denied(&s, "brain_update", json!({"id": a, "space": "personal"})).await;
    denied(
        &s,
        "brain_update",
        json!({"id": a, "links": [b], "links_mode": "merge"}),
    )
    .await;
    denied(&s, "brain_update", json!({"id": a, "links": []})).await;
    let updated = ok(
        &s,
        "brain_update",
        json!({"id": a, "title": "Zebra layout"}),
    )
    .await;
    assert!(!updated.to_string().contains(b));

    denied(
        &s,
        "brain_capture",
        json!({"content": "secret", "intent": "x", "space": "personal"}),
    )
    .await;
    let saved = ok(
        &s,
        "brain_capture",
        json!({"content": "a new building idea", "intent": "later"}),
    )
    .await;
    assert_eq!(saved["space"], "building");

    let batch = |space: &str, target: &str| {
        json!({
            "items": [{"content": "batched idea", "intent": "later", "key": "ideas/one", "space": space}],
            "links": [{"source": 0, "target": target}]
        })
    };
    denied(&s, "brain_capture_batch", batch("personal", a)).await;
    let (err, out) = call(&s, "brain_capture_batch", batch("building", b)).await;
    assert!(err && !out.contains("personal"), "{out}");
    assert!(v.store.resolve_id("ideas/one").unwrap().is_none());
    ok(&s, "brain_capture_batch", batch("building", a)).await;

    let replaces_hidden = json!({"content": "idea", "intent": "later", "supersedes": b});
    denied(&s, "brain_capture", replaces_hidden).await;
    denied(&s, "brain_update", json!({"id": a, "supersedes": b})).await;
    ok(&s, "brain_get", json!({"id": a, "include_history": true})).await;
    denied(&s, "brain_get", json!({"id": b, "include_history": true})).await;

    denied(&s, "brain_delete", json!({"id": b})).await;
    denied(&s, "brain_space_create", json!({"name": "Secret"})).await;
    denied(&s, "brain_space_delete", json!({"slug": "personal"})).await;

    let still = v.store.read_capture(b).unwrap().unwrap();
    assert_eq!(still.frontmatter.status, "active");
    assert!(
        v.store
            .read_capture(a)
            .unwrap()
            .unwrap()
            .frontmatter
            .links
            .iter()
            .any(|l| l.target == b),
        "hidden link was dropped"
    );
}

#[tokio::test]
async fn write_delete_and_profile_are_separate_switches() {
    let v = seeded_vault().await;
    write_policy(
        &v.root,
        "[profiles.writer]\nwrite = true\n\n[profiles.janitor]\ndelete = true\nprofile = \"none\"\n\n[profiles.biographer]\nprofile = \"write\"\n",
    );
    let a = v.allowed.as_str();

    let writer = v.profiled("writer");
    ok(&writer, "brain_update", json!({"id": a, "pinned": true})).await;
    denied(
        &writer,
        "brain_update",
        json!({"id": a, "status": "archived"}),
    )
    .await;
    denied(&writer, "brain_delete", json!({"id": a})).await;
    denied(&writer, "brain_profile_update", json!({"content": "# Me"})).await;
    let profile = ok(&writer, "brain_profile_get", json!({})).await;
    assert_eq!(profile["can_update"], false);
    assert!(
        profile["update_note"]
            .as_str()
            .unwrap()
            .contains("`writer`")
    );
    denied(
        &writer,
        "brain_profile_get",
        json!({"include_history": true}),
    )
    .await;

    let janitor = v.profiled("janitor");
    denied(
        &janitor,
        "brain_capture",
        json!({"content": "x", "intent": "y"}),
    )
    .await;
    denied(&janitor, "brain_update", json!({"id": a, "title": "t"})).await;
    denied(&janitor, "brain_profile_get", json!({})).await;
    ok(&janitor, "brain_delete", json!({"id": a})).await;

    let biographer = v.profiled("biographer");
    ok(
        &biographer,
        "brain_profile_update",
        json!({"content": "# Me\n"}),
    )
    .await;
    denied(
        &biographer,
        "brain_capture",
        json!({"content": "x", "intent": "y"}),
    )
    .await;

    let listed = writer
        .handle_raw_line(r#"{"jsonrpc":"2.0","id":9,"method":"tools/list","params":{}}"#)
        .await
        .unwrap();
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"brain_capture") && names.contains(&"brain_search"));
    assert!(!names.contains(&"brain_delete") && !names.contains(&"brain_profile_update"));
}

#[tokio::test]
async fn unknown_tools_are_denied_once_configured() {
    let v = seeded_vault().await;
    let (err, out) = call(&v.server(), "brain_made_up", json!({})).await;
    assert!(err && out.contains("unknown tool"), "{out}");
    write_policy(&v.root, "[default]\nwrite = true\ndelete = true\n");
    denied(&v.server(), "brain_made_up", json!({})).await;
}

#[tokio::test]
async fn audit_log_records_reads_and_denials_per_profile() {
    let v = seeded_vault().await;
    write_policy(&v.root, "[profiles.t3]\nspaces = [\"building\"]\n");
    let s = v.profiled("t3");
    s.handle_raw_line(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"T3 Code"}}}"#,
    )
    .await
    .unwrap();
    ok(&s, "brain_get", json!({"id": v.allowed})).await;
    denied(&s, "brain_get", json!({"id": v.hidden})).await;
    denied(
        &v.server(),
        "brain_capture",
        json!({"content": "x", "intent": "y"}),
    )
    .await;

    let paths = VaultPaths::from_root(&v.root);
    let reads = audit::recent(
        &paths,
        &audit::AuditQuery {
            profile: Some("t3".into()),
            reads_only: true,
            limit: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(reads.len(), 2);
    assert!(!reads[0].allowed && reads[0].reason.is_some());
    assert!(reads[1].allowed && reads[1].captures == vec![v.allowed.clone()]);
    assert!(
        reads
            .iter()
            .all(|e| e.trusted && e.client.as_deref() == Some("T3 Code"))
    );

    let default_denials = audit::recent(
        &paths,
        &audit::AuditQuery {
            profile: Some("default".into()),
            denied_only: true,
            limit: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(default_denials.len(), 1);
    assert!(!default_denials[0].trusted);
    assert_eq!(default_denials[0].tool, "brain_capture");
}
