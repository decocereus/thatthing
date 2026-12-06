use anyhow::{Context, Result};
use axum::{
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::stream;
use std::convert::Infallible;
use uuid::Uuid;
use clap::{Parser, Subcommand};
use engram_core::{
    apply_reconcile_plan, default_vault_dir, detect_capture_type, extract_url_from_content,
    init_vault, list_captures, load_or_init_config, plan_reconcile, read_capture_by_id,
    register_engram_mcp, save_capture_item, save_config, scan_machine, write_capture, VaultPaths,
};
use engram_crypto::VaultKey;
use engram_index::{build_classifier, enrich_url, BrainIndex, ClassifyInput};
use engram_mcp::McpServer;
use engram_protocol::{
    CaptureRequest, CaptureType, DaemonStatus, HarnessId, SourceMountConfig,
};
use engram_sync::SyncEngine;
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;
use tower_http::cors::CorsLayer;

#[derive(Parser)]
#[command(
    name = "engram",
    version,
    about = "Engram — portable Second Brain & multi-harness AI setup manager"
)]
struct Cli {
    /// Path to your Engram vault folder (defaults to ~/Engram or $ENGRAM_VAULT)
    #[arg(long, global = true, env = "ENGRAM_VAULT")]
    vault: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize an Engram vault folder and optionally mount existing external repos (e.g. agent-toolkit)
    Init {
        /// External source folders/repos to mount non-destructively (repeatable)
        #[arg(long = "mount")]
        mounts: Vec<String>,
    },
    /// Scan connected AI harnesses (Claude Code, Codex, OpenCode, Antigravity) for skills, rules, MCPs, and drift
    Scan {
        #[arg(long)]
        json: bool,
    },
    /// Show vault, Brain, and sync status summary
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Reconcile managed skills and rules into enabled harnesses (dry-run unless --apply is passed)
    SyncHarnesses {
        #[arg(long)]
        apply: bool,
    },
    /// Register the `engram mcp` server inside one or all supported harnesses
    RegisterMcp {
        /// Harness name (claude-code, codex, opencode, antigravity, or all)
        #[arg(default_value = "all")]
        harness: String,
    },
    /// Capture a link, video, tweet, screenshot, or note with intent into your Second Brain
    Capture {
        /// URL, quote, or note content
        content: String,
        /// Why you saved this / when agents should surface it
        #[arg(short, long, default_value = "")]
        intent: String,
        #[arg(short, long)]
        title: Option<String>,
        #[arg(short, long)]
        space: Option<String>,
        #[arg(long = "type")]
        capture_type: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        file: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Search your Second Brain using boosted full-text search
    Search {
        query: String,
        #[arg(short, long)]
        space: Option<String>,
        #[arg(long = "type")]
        capture_type: Option<String>,
        #[arg(short, long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Read a full capture by ID (or unique prefix)
    Get {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// List Spaces and capture counts
    Spaces {
        #[arg(long)]
        json: bool,
    },
    /// Rebuild the local SQLite index from markdown files on disk
    Reindex,
    /// Fetch tweet/article/video text for existing bare-URL captures (and optionally re-classify inbox items)
    Enrich {
        #[arg(long)]
        reclassify: bool,
    },
    /// Run the fast stdio MCP server (used by Claude Code, Codex, OpenCode, Antigravity, T3 Code)
    Mcp,
    /// Print or generate a bearer token for securing the Streamable HTTP `/mcp` endpoint (e.g. for Grok Bot via tunnel)
    McpToken {
        #[arg(long)]
        rotate: bool,
    },
    /// Connect this device to an Engram sync server
    Login {
        #[arg(long, default_value = "http://127.0.0.1:47890")]
        server: String,
        /// Existing vault ID to join from another device (omit to create a new vault)
        #[arg(long)]
        vault_id: Option<String>,
    },
    /// Run a one-shot E2EE pull/push sync cycle
    Sync {
        #[arg(long, env = "ENGRAM_PASSPHRASE")]
        passphrase: String,
    },
    /// Run the local background daemon + HTTP API (used by the SwiftUI Mac app & Linux VPS background sync)
    Daemon {
        #[arg(long, default_value = "127.0.0.1:47821")]
        bind: String,
        #[arg(long, env = "ENGRAM_PASSPHRASE")]
        passphrase: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "engram=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let vault_root = cli.vault.unwrap_or_else(default_vault_dir);

    match cli.command {
        Commands::Init { mounts } => {
            let mount_cfgs: Vec<SourceMountConfig> = mounts
                .into_iter()
                .enumerate()
                .map(|(i, path)| {
                    let name = PathBuf::from(&path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("source-{i}"));
                    SourceMountConfig {
                        name,
                        path,
                        kind: "skills_repo".into(),
                        enabled: true,
                    }
                })
                .collect();
            let cfg = init_vault(&vault_root, mount_cfgs)?;
            println!("Initialized Engram vault at {}", cfg.vault_dir);
            println!("  device_id: {}", cfg.device_id);
            println!("  spaces:    {}", cfg.spaces.len());
            println!("  mounts:    {}", cfg.sources.len());
        }
        Commands::Scan { json } => {
            let paths = VaultPaths::from_root(&vault_root);
            let report = scan_machine(paths.config_file.exists().then_some(&paths))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_scan_report(&report);
            }
        }
        Commands::Status { json } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            if idx.count()? == 0 {
                let _ = idx.reindex_from_vault(&paths);
            }
            let sync = SyncEngine::new(paths.clone());
            let status = DaemonStatus {
                version: env!("CARGO_PKG_VERSION").into(),
                vault_dir: cfg.vault_dir.clone(),
                device_id: cfg.device_id.clone(),
                device_name: cfg.device_name.clone(),
                capture_count: idx.count()?,
                space_counts: idx.space_counts(&cfg.spaces)?,
                sync: sync.status_summary(&cfg),
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("Engram v{}", status.version);
                println!("  Vault:    {}", status.vault_dir);
                println!("  Device:   {} ({})", status.device_name, status.device_id);
                println!("  Captures: {}", status.capture_count);
                println!(
                    "  Sync:     {} (rev {}, {} pending)",
                    if status.sync.enabled {
                        status.sync.server_url.as_deref().unwrap_or("enabled")
                    } else {
                        "local-only"
                    },
                    status.sync.last_synced_rev,
                    status.sync.pending_changes
                );
            }
        }
        Commands::SyncHarnesses { apply } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let home = dirs::home_dir().context("could not find home dir")?;
            let plan = plan_reconcile(&home, &paths, &cfg)?;
            if plan.actions.is_empty() {
                println!("All enabled harnesses are already reconciled.");
                return Ok(());
            }
            for a in &plan.actions {
                println!(
                    "[{:>12}] {:<14} {}  ({})",
                    a.harness.as_str(),
                    a.kind,
                    a.target_path,
                    a.reason
                );
            }
            if apply {
                let n = apply_reconcile_plan(&plan)?;
                println!("\nApplied {n} link(s).");
            } else {
                println!("\nDry run only. Re-run with `--apply` to create symlinks.");
            }
        }
        Commands::RegisterMcp { harness } => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let home = dirs::home_dir().context("could not find home dir")?;
            let bin = std::env::current_exe()?
                .to_string_lossy()
                .to_string();
            let targets = if harness.eq_ignore_ascii_case("all") {
                vec![
                    HarnessId::ClaudeCode,
                    HarnessId::Codex,
                    HarnessId::OpenCode,
                    HarnessId::Antigravity,
                ]
            } else {
                vec![HarnessId::parse(&harness)]
            };
            for h in targets {
                match register_engram_mcp(&home, &h, &bin, &paths.root.to_string_lossy()) {
                    Ok(p) => println!("Registered `engram` MCP in {} ({})", h.display_name(), p.display()),
                    Err(e) => eprintln!("Skipped {}: {e}", h.display_name()),
                }
            }
        }
        Commands::Capture {
            content,
            intent,
            title,
            space,
            capture_type,
            url,
            file,
            tags,
            json,
        } => {
            let item = perform_capture(
                &vault_root,
                CaptureRequest {
                    content,
                    intent,
                    title,
                    author: None,
                    source_url: url,
                    space,
                    capture_type: capture_type.as_deref().map(CaptureType::parse),
                    tags,
                    attachment_path: file,
                },
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&item)?);
            } else {
                println!(
                    "Saved [{}] -> space:`{}` ({:.0}% conf) {}",
                    item.frontmatter.capture_type.as_str(),
                    item.frontmatter.space,
                    item.frontmatter.confidence * 100.0,
                    item.frontmatter.id
                );
                println!("  Title:  {}", item.frontmatter.title);
                if !item.frontmatter.intent.is_empty() {
                    println!("  Intent: {}", item.frontmatter.intent);
                }
                println!("  File:   {}", item.rel_path);
            }
        }
        Commands::Search {
            query,
            space,
            capture_type,
            limit,
            json,
        } => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            if idx.count()? == 0 {
                let _ = idx.reindex_from_vault(&paths);
            }
            let hits = idx.search(&query, space.as_deref(), capture_type.as_deref(), limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else if hits.is_empty() {
                println!("No matches for \"{query}\".");
            } else {
                for h in hits {
                    println!(
                        "{}  [{} | {}]  {}",
                        &h.id[..10.min(h.id.len())],
                        h.space,
                        h.capture_type.as_str(),
                        h.title
                    );
                    if !h.intent.is_empty() {
                        println!("    intent: {}", h.intent);
                    }
                    if let Some(u) = &h.source_url {
                        println!("    url:    {u}");
                    }
                }
            }
        }
        Commands::Get { id, json } => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let item = read_capture_by_id(&paths, &id)?
                .with_context(|| format!("capture not found: {id}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&item)?);
            } else {
                println!("ID:      {}", item.frontmatter.id);
                println!("Title:   {}", item.frontmatter.title);
                println!("Space:   {}", item.frontmatter.space);
                println!("Type:    {}", item.frontmatter.capture_type.as_str());
                println!("Intent:  {}", item.frontmatter.intent);
                if let Some(u) = &item.frontmatter.source_url {
                    println!("URL:     {u}");
                }
                if !item.frontmatter.tags.is_empty() {
                    println!("Tags:    {}", item.frontmatter.tags.join(", "));
                }
                println!("\n{}", item.body);
            }
        }
        Commands::Spaces { json } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            if idx.count()? == 0 {
                let _ = idx.reindex_from_vault(&paths);
            }
            let counts = idx.space_counts(&cfg.spaces)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&counts)?);
            } else {
                for sp in counts {
                    println!("{:<16} {:>4}  {}", sp.slug, sp.count, sp.name);
                }
            }
        }
        Commands::Reindex => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            let n = idx.reindex_from_vault(&paths)?;
            println!("Reindexed {n} capture(s) into {}", paths.index_db.display());
        }
        Commands::Enrich { reclassify } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            let cls = build_classifier(&cfg.classifier);
            let mut updated = 0usize;
            for mut item in list_captures(&paths)? {
                let Some(url) = item.frontmatter.source_url.clone() else {
                    continue;
                };
                let body_is_bare_url = item.body.trim() == url.trim() || item.body.trim().len() < 120;
                let has_legacy_header = item.body.starts_with("Author:")
                    || item.body.starts_with("Video:")
                    || item.frontmatter.author.is_none();
                if !body_is_bare_url && !has_legacy_header && !(reclassify && item.frontmatter.space == "inbox") {
                    continue;
                }
                let enriched = enrich_url(&url, &item.frontmatter.capture_type).await;
                let mut changed = false;
                if let Some(t) = enriched.title {
                    if item.frontmatter.title != t {
                        item.frontmatter.title = t;
                        changed = true;
                    }
                }
                if let Some(a) = enriched.author {
                    if item.frontmatter.author.as_deref() != Some(a.as_str()) {
                        item.frontmatter.author = Some(a);
                        changed = true;
                    }
                }
                if let Some(st) = enriched.suggested_type {
                    if item.frontmatter.capture_type != st {
                        item.frontmatter.capture_type = st;
                        changed = true;
                    }
                }
                if let Some(b) = enriched.body {
                    if body_is_bare_url || has_legacy_header {
                        if item.body != b {
                            item.body = b;
                            changed = true;
                        }
                    }
                }
                if reclassify && (item.frontmatter.space == "inbox" || changed) {
                    if let Ok(res) = cls
                        .classify(&ClassifyInput {
                            content: item.body.clone(),
                            intent: item.frontmatter.intent.clone(),
                            title: Some(item.frontmatter.title.clone()),
                            source_url: Some(url.clone()),
                            capture_type: item.frontmatter.capture_type.clone(),
                            spaces: cfg.spaces.clone(),
                        })
                        .await
                    {
                        if item.frontmatter.space == "inbox" && res.space != "inbox" {
                            item.frontmatter.space = res.space;
                            item.frontmatter.confidence = res.confidence;
                            changed = true;
                        } else if item.frontmatter.confidence == 0.0 && res.confidence > 0.0 {
                            item.frontmatter.confidence = res.confidence;
                            changed = true;
                        }
                        for tag in res.tags {
                            if !item.frontmatter.tags.contains(&tag) {
                                item.frontmatter.tags.push(tag);
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    save_capture_item(&paths, &item)?;
                    idx.upsert_capture(&item)?;
                    updated += 1;
                    println!(
                        "Enriched [{}] -> space:`{}` author:{:?} ({} chars): {}",
                        item.frontmatter.capture_type.as_str(),
                        item.frontmatter.space,
                        item.frontmatter.author,
                        item.body.len(),
                        item.frontmatter.title
                    );
                }
            }
            println!("Enriched {updated} capture(s).");
        }
        Commands::Mcp => {
            let server = McpServer::new(vault_root);
            server.run_stdio().await?;
        }
        Commands::McpToken { rotate } => {
            let (paths, mut cfg) = load_or_init_config(&vault_root)?;
            if rotate || cfg.mcp_http_token.is_none() {
                let tok = format!("eng_mcp_{}", Uuid::new_v4().simple());
                cfg.mcp_http_token = Some(tok);
                save_config(&paths, &cfg)?;
            }
            println!("{}", cfg.mcp_http_token.unwrap_or_default());
        }
        Commands::Login { server, vault_id } => {
            let (paths, mut cfg) = load_or_init_config(&vault_root)?;
            let engine = SyncEngine::new(paths);
            let reg = engine
                .register_device(&mut cfg, &server, vault_id)
                .await?;
            println!("Connected device to {server}");
            println!("  vault_id:   {}", reg.vault_id);
            println!("  latest_rev: {}", reg.latest_rev);
            println!("  next step:  run `engram sync --passphrase <your-passphrase>`");
        }
        Commands::Sync { passphrase } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let salt = cfg
                .sync
                .key_salt_b64
                .as_deref()
                .context("vault key salt missing (run `engram login` first)")?;
            let key = VaultKey::derive_from_passphrase(&passphrase, salt)?;
            let engine = SyncEngine::new(paths);
            let rep = engine.sync_once(&cfg, &key).await?;
            println!(
                "Synced vault (rev {}): pulled {}, pushed {}, conflicts {}",
                rep.latest_rev,
                rep.pulled,
                rep.pushed,
                rep.conflicts.len()
            );
        }
        Commands::Daemon { bind, passphrase } => {
            run_daemon(vault_root, &bind, passphrase).await?;
        }
    }

    Ok(())
}

async fn perform_capture(
    vault_root: &PathBuf,
    mut req: CaptureRequest,
) -> Result<engram_protocol::CaptureItem> {
    let (paths, cfg) = load_or_init_config(vault_root)?;
    let url_for_enrich = req
        .source_url
        .clone()
        .or_else(|| extract_url_from_content(&req.content));
    let mut ctype = req.capture_type.clone().unwrap_or_else(|| {
        detect_capture_type(
            url_for_enrich.as_deref(),
            req.attachment_path.as_deref(),
            &req.content,
        )
    });

    // Best-effort metadata & text enrichment (tweets, X Articles, YouTube, web pages)
    if let Some(u) = &url_for_enrich {
        let enriched = enrich_url(u, &ctype).await;
        if let Some(t) = enriched.title {
            // Prefer clean oEmbed/article title over noisy browser tab titles like "(1) ... - YouTube"
            let replace_title = req.title.as_deref().map_or(true, |existing| {
                existing.trim().is_empty()
                    || existing.contains(" - YouTube")
                    || existing.ends_with(" / X")
            });
            if replace_title {
                req.title = Some(t);
            }
        }
        if req.author.is_none() {
            req.author = enriched.author;
        }
        if req.capture_type.is_none() {
            if let Some(st) = enriched.suggested_type {
                ctype = st.clone();
                req.capture_type = Some(st);
            }
        }
        if let Some(rich_body) = enriched.body {
            if req.content.trim() == u.trim() || req.content.trim().is_empty() {
                req.content = rich_body;
            } else {
                req.content = format!("{}\n\n{rich_body}", req.content.trim());
            }
        }
    }

    let (space, auto_tags, confidence) = if let Some(sp) = &req.space {
        (sp.clone(), Vec::new(), 1.0)
    } else {
        let cls = build_classifier(&cfg.classifier);
        let res = cls
            .classify(&ClassifyInput {
                content: req.content.clone(),
                intent: req.intent.clone(),
                title: req.title.clone(),
                source_url: url_for_enrich.clone(),
                capture_type: ctype,
                spaces: cfg.spaces.clone(),
            })
            .await?;
        (res.space, res.tags, res.confidence)
    };

    let item = write_capture(&paths, &req, space, auto_tags, confidence)?;
    let idx = BrainIndex::open(&paths.index_db)?;
    idx.upsert_capture(&item)?;
    Ok(item)
}

fn print_scan_report(report: &engram_protocol::ScanReport) {
    println!("=== Engram Harness Scan ===");
    for h in &report.harnesses {
        let state = if h.detected { "DETECTED" } else { "not found" };
        println!("\n{} [{}]  ({})", h.display_name, state, h.root_dir);
        if !h.detected {
            continue;
        }
        if let Some(r) = &h.rules {
            let kind_str = match &r.kind {
                Some(engram_protocol::LinkKind::Symlink { target }) => format!("symlink -> {target}"),
                Some(engram_protocol::LinkKind::File) => "standalone file".into(),
                Some(engram_protocol::LinkKind::BrokenSymlink { target }) => {
                    format!("BROKEN symlink -> {target}")
                }
                _ => "missing".into(),
            };
            println!("  Rules:   {} ({})", r.path, kind_str);
        }
        println!("  Skills:  {}", h.skills.len());
        println!(
            "  MCPs:    {} ({})",
            h.mcps.len(),
            h.mcps
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if !h.plugins.is_empty() {
            println!("  Plugins: {}", h.plugins.len());
        }
        for w in &h.warnings {
            println!("  Warn:    {w}");
        }
    }

    if !report.detected_sources.is_empty() {
        println!("\n=== Detected External Sources (Adoptable In-Place) ===");
        for src in &report.detected_sources {
            let refs: Vec<&str> = src.referenced_by.iter().map(|h| h.as_str()).collect();
            println!(
                "  {} [{}] — {} skill(s), linked by: {}",
                src.path,
                src.kind,
                src.skill_count,
                refs.join(", ")
            );
        }
    }

    if report.shared_agents_skills_count > 0 {
        println!(
            "\nShared ~/.agents/skills: {} skill(s)",
            report.shared_agents_skills_count
        );
    }

    let rules_drift = report.drift.iter().filter(|d| d.category == "rules").count();
    let skill_drift = report.drift.iter().filter(|d| d.category == "skill").count();
    let mcp_drift = report.drift.iter().filter(|d| d.category == "mcp").count();
    println!(
        "\n=== Drift Summary ===\n  Rules: {rules_drift} | Skills: {skill_drift} | MCPs: {mcp_drift}"
    );
    for d in report.drift.iter().filter(|d| d.category != "skill").take(15) {
        let missing: Vec<&str> = d.missing_in.iter().map(|h| h.as_str()).collect();
        println!("  [{}] {}: {} (missing in: {})", d.category, d.name, d.detail, missing.join(", "));
    }
}

// ============================================================================
// Local Daemon HTTP API (consumed by the native SwiftUI Mac app)
// ============================================================================

#[derive(Clone)]
struct DaemonState {
    vault_root: PathBuf,
    vault_key: Arc<Mutex<Option<VaultKey>>>,
}

async fn run_daemon(vault_root: PathBuf, bind: &str, passphrase: Option<String>) -> Result<()> {
    let (paths, cfg) = load_or_init_config(&vault_root)?;
    let idx = BrainIndex::open(&paths.index_db)?;
    let _ = idx.reindex_from_vault(&paths);

    let initial_key = match (passphrase, cfg.sync.key_salt_b64.as_deref()) {
        (Some(pass), Some(salt)) if !pass.is_empty() => {
            VaultKey::derive_from_passphrase(&pass, salt).ok()
        }
        _ => None,
    };

    let state = DaemonState {
        vault_root: vault_root.clone(),
        vault_key: Arc::new(Mutex::new(initial_key)),
    };

    // Background periodic sync loop when sync + passphrase are enabled
    let bg_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            interval.tick().await;
            let key_opt = bg_state.vault_key.lock().await.clone();
            if let Some(key) = key_opt {
                if let Ok((paths, cfg)) = load_or_init_config(&bg_state.vault_root) {
                    if cfg.sync.enabled {
                        let engine = SyncEngine::new(paths);
                        if let Err(e) = engine.sync_once(&cfg, &key).await {
                            tracing::warn!("background sync error: {e}");
                        }
                    }
                }
            }
        }
    });

    let local_api = Router::new()
        .route("/api/health", get(|| async { Json(serde_json::json!({"ok": true})) }))
        .route("/api/status", get(api_status))
        .route("/api/scan", get(api_scan))
        .route("/api/spaces", get(api_spaces))
        .route("/api/captures", get(api_captures))
        .route("/api/search", get(api_search))
        .route("/api/capture", post(api_capture))
        .route("/api/sync", post(api_sync))
        .route("/api/harnesses/reconcile", post(api_reconcile))
        .route("/api/harnesses/register-mcp", post(api_register_mcp))
        .route("/api/mounts", post(api_add_mount))
        .layer(middleware::from_fn(require_localhost_host));

    let app = Router::new()
        .merge(local_api)
        // Streamable HTTP MCP endpoint (for Grok Bot, Cursor, Claude/Codex HTTP, remote boxes)
        .route("/mcp", post(mcp_http_post).get(mcp_http_get).delete(mcp_http_delete))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("Engram daemon listening on http://{addr} (vault: {})", vault_root.display());
    axum::serve(listener, app).await?;
    Ok(())
}

async fn require_localhost_host(req: Request, next: Next) -> Result<Response, StatusCode> {
    if let Some(host) = req.headers().get("host").and_then(|v| v.to_str().ok()) {
        let bare = host.split(':').next().unwrap_or(host);
        if bare != "127.0.0.1" && bare != "localhost" && bare != "[::1]" {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(next.run(req).await)
}

async fn api_status(State(st): State<DaemonState>) -> Result<Json<DaemonStatus>, StatusCode> {
    let (paths, cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let idx = BrainIndex::open(&paths.index_db).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let sync = SyncEngine::new(paths);
    Ok(Json(DaemonStatus {
        version: env!("CARGO_PKG_VERSION").into(),
        vault_dir: cfg.vault_dir.clone(),
        device_id: cfg.device_id.clone(),
        device_name: cfg.device_name.clone(),
        capture_count: idx.count().unwrap_or(0),
        space_counts: idx.space_counts(&cfg.spaces).unwrap_or_default(),
        sync: sync.status_summary(&cfg),
    }))
}

async fn api_scan(State(st): State<DaemonState>) -> Result<Json<engram_protocol::ScanReport>, StatusCode> {
    let paths = VaultPaths::from_root(&st.vault_root);
    let report = scan_machine(paths.config_file.exists().then_some(&paths))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(report))
}

async fn api_spaces(State(st): State<DaemonState>) -> Result<Json<Vec<engram_protocol::SpaceCount>>, StatusCode> {
    let (paths, cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let idx = BrainIndex::open(&paths.index_db).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let counts = idx.space_counts(&cfg.spaces).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(counts))
}

#[derive(Deserialize)]
struct SearchParams {
    #[serde(default)]
    q: String,
    space: Option<String>,
    #[serde(rename = "type")]
    capture_type: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize {
    50
}

async fn api_captures(
    State(st): State<DaemonState>,
    Query(p): Query<SearchParams>,
) -> Result<Json<Vec<engram_protocol::SearchHit>>, StatusCode> {
    let (paths, _cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let idx = BrainIndex::open(&paths.index_db).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let hits = idx
        .list_recent(p.space.as_deref(), p.limit)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(hits))
}

async fn api_search(
    State(st): State<DaemonState>,
    Query(p): Query<SearchParams>,
) -> Result<Json<Vec<engram_protocol::SearchHit>>, StatusCode> {
    let (paths, _cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let idx = BrainIndex::open(&paths.index_db).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let hits = idx
        .search(&p.q, p.space.as_deref(), p.capture_type.as_deref(), p.limit)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(hits))
}

async fn api_capture(
    State(st): State<DaemonState>,
    Json(req): Json<CaptureRequest>,
) -> Result<Json<engram_protocol::CaptureItem>, StatusCode> {
    let item = perform_capture(&st.vault_root, req)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(item))
}

#[derive(Deserialize)]
struct SyncTriggerRequest {
    passphrase: Option<String>,
}

async fn api_sync(
    State(st): State<DaemonState>,
    Json(req): Json<SyncTriggerRequest>,
) -> Result<Json<engram_sync::SyncCycleReport>, StatusCode> {
    let (paths, cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let salt = cfg.sync.key_salt_b64.as_deref().ok_or(StatusCode::BAD_REQUEST)?;
    let key = if let Some(pass) = req.passphrase.filter(|s| !s.is_empty()) {
        let derived = VaultKey::derive_from_passphrase(&pass, salt).map_err(|_| StatusCode::BAD_REQUEST)?;
        *st.vault_key.lock().await = Some(derived.clone());
        derived
    } else {
        st.vault_key.lock().await.clone().ok_or(StatusCode::UNAUTHORIZED)?
    };
    let engine = SyncEngine::new(paths);
    let rep = engine
        .sync_once(&cfg, &key)
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(Json(rep))
}

#[derive(Deserialize)]
struct ReconcileReq {
    #[serde(default)]
    apply: bool,
}

async fn api_reconcile(
    State(st): State<DaemonState>,
    Json(req): Json<ReconcileReq>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let (paths, cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let home = dirs::home_dir().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let plan = plan_reconcile(&home, &paths, &cfg).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let applied = if req.apply {
        apply_reconcile_plan(&plan).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    } else {
        0
    };
    Ok(Json(serde_json::json!({ "plan": plan, "applied": applied })))
}

#[derive(Deserialize)]
struct RegisterMcpReq {
    harness: String,
}

async fn api_register_mcp(
    State(st): State<DaemonState>,
    Json(req): Json<RegisterMcpReq>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let (paths, _cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let home = dirs::home_dir().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let bin = std::env::current_exe()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .to_string_lossy()
        .to_string();
    let h = HarnessId::parse(&req.harness);
    let written = register_engram_mcp(&home, &h, &bin, &paths.root.to_string_lossy())
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    Ok(Json(serde_json::json!({ "registered": h.as_str(), "file": written })))
}

#[derive(Deserialize)]
struct AddMountReq {
    name: String,
    path: String,
    #[serde(default = "default_mount_kind")]
    kind: String,
}
fn default_mount_kind() -> String {
    "skills_repo".into()
}

async fn api_add_mount(
    State(st): State<DaemonState>,
    Json(req): Json<AddMountReq>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let (paths, mut cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !cfg.sources.iter().any(|s| s.path == req.path) {
        cfg.sources.push(SourceMountConfig {
            name: req.name,
            path: req.path,
            kind: req.kind,
            enabled: true,
        });
        save_config(&paths, &cfg).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    Ok(Json(serde_json::json!({ "sources": cfg.sources })))
}

// ============================================================================
// Streamable HTTP MCP Endpoint (`POST/GET/DELETE /mcp`)
// ============================================================================

#[derive(Deserialize, Default)]
struct McpQuery {
    token: Option<String>,
}

fn check_mcp_http_auth(
    vault_root: &PathBuf,
    headers: &HeaderMap,
    query: &McpQuery,
) -> Result<String, StatusCode> {
    let (_, cfg) = load_or_init_config(vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let expected = std::env::var("ENGRAM_MCP_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or(cfg.mcp_http_token);

    if let Some(secret) = expected {
        let header_tok = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")));
        let provided = header_tok.or(query.token.as_deref());
        if provided != Some(secret.as_str()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    Ok(cfg.device_id)
}

async fn mcp_http_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Response, StatusCode> {
    let session_id = check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    let server = McpServer::new(st.vault_root.clone());

    match server.handle_value(payload).await {
        Some(reply) => {
            let mut resp = Json(reply).into_response();
            if let Ok(val) = HeaderValue::from_str(&session_id) {
                resp.headers_mut().insert("Mcp-Session-Id", val);
            }
            Ok(resp)
        }
        None => {
            let mut resp = StatusCode::ACCEPTED.into_response();
            if let Ok(val) = HeaderValue::from_str(&session_id) {
                resp.headers_mut().insert("Mcp-Session-Id", val);
            }
            Ok(resp)
        }
    }
}

async fn mcp_http_get(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
) -> Result<Response, StatusCode> {
    let _session_id = check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    let accepts_sse = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(false);
    if !accepts_sse {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    let stream = stream::pending::<Result<Event, Infallible>>();
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()).into_response())
}

async fn mcp_http_delete(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
) -> Result<StatusCode, StatusCode> {
    let _ = check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    Ok(StatusCode::NO_CONTENT)
}

