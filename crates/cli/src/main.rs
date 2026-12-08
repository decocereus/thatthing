use anyhow::{Context, Result};
use axum::{
    extract::{DefaultBodyLimit, Path as AxPath, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::{stream, Stream, StreamExt};
use std::convert::Infallible;
use uuid::Uuid;
use clap::{Parser, Subcommand};
use engram_core::{
    apply_reconcile_plan, default_vault_dir, extract_domain,
    extract_url_from_content, init_vault, list_captures, load_or_init_config, load_profile,
    lock_config, parse_capture_markdown, plan_reconcile, read_capture_by_id, register_engram_mcp,
    register_engram_mcp_all, save_capture_item, save_config, save_profile_checked, scan_machine,
    slugify, unregister_engram_mcp, ConfigFileLock, ProfileWriteOutcome, VaultPaths,
    DEFAULT_PROFILE_TEMPLATE, HARNESS_PROFILE_SNIPPET, PROFILE_INTERVIEW_PROMPT_V1,
    PROFILE_INTERVIEW_VERSION,
};
use engram_core::adapters::McpRegistration;
use engram_core::SecretStore;
use engram_crypto::VaultKey;
use engram_index::{
    analyze_capture_by_id, apply_auto_links, apply_enrichment_to_item, build_classifier,
    build_decision_engine, capture_with_enrichment, DecisionEngine, LocalDecisionsEngine,
    capture_without_enrichment, enrich_capture_by_id, enrich_url, enrichment_target,
    initial_capture_type, link_capture, preview_url, resolve_link_target, unlink_capture,
    update_capture, update_loaded_capture, BrainGraphOptions, BrainIndex, BrainRoot, CaptureFilter,
    ClassifyInput, LocalClassifier, SemanticEngine, ENRICHMENT_PENDING, MAX_BRAIN_POINTS,
};
use engram_agent_bridge::{build_ask_prompt, AgentBridge, BridgeError, BridgeOptions, McpEndpoint};
use engram_mcp::{apply_capture_edits, McpServer};
use engram_protocol::{
    AskEvent, AskRequest, BrainGraph, CaptureHandoff, CaptureItem, CaptureLink, CaptureRequest, CaptureType,
    DaemonEvent, DaemonEventKind, DaemonStatus, HandoffRequest, HandoffResponse, HarnessId, HarnessStatus,
    LinkSource, LinkTargetKind, PreviewRequest, PreviewResponse, RelatedHit, SearchHit, SourceMountConfig,
    SpaceCount, SpaceDef, SyncRegisterRequest, SyncRegisterResponse,
};
use engram_sync::SyncEngine;
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{broadcast, Mutex, Semaphore};
use tower_http::cors::CorsLayer;

mod auto_group;
mod settings;

#[derive(Parser)]
#[command(
    name = "engram",
    version,
    about = "Engram — your local-first Second Brain, connected to every AI app on your Mac"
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
    /// Connect the `engram mcp` server to one or all installed AI apps (alias: `connect`)
    #[command(visible_alias = "connect")]
    RegisterMcp {
        /// claude-desktop, claude-code, cursor, codex, windsurf, opencode, antigravity, or all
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
        /// Save instantly without fetching link metadata/transcripts
        #[arg(long)]
        no_enrich: bool,
        #[arg(long)]
        json: bool,
    },
    /// Search your Second Brain (hybrid FTS + fuzzy local search)
    Search {
        query: String,
        #[arg(short, long)]
        space: Option<String>,
        #[arg(long = "type")]
        capture_type: Option<String>,
        /// Only pinned captures
        #[arg(long)]
        pinned: bool,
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
            let status = build_status(&paths, &cfg, &idx);
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("Engram v{}", status.version);
                println!("  Vault:    {}", status.vault_dir);
                println!("  Device:   {} ({})", status.device_name, status.device_id);
                println!("  Captures: {} ({} pinned)", status.capture_count, status.pinned_count);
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
            let results = connect_harnesses(&home, &harness, &bin, &paths.root.to_string_lossy());
            if results.is_empty() {
                println!("No supported AI apps detected. Install one (Claude Desktop, Cursor, …) or name it explicitly, e.g. `engram connect cursor`.");
            }
            for r in results {
                match (&r.file, &r.error) {
                    (Some(f), _) => println!("Connected Engram to {} ({f})", r.display_name),
                    (None, Some(e)) => eprintln!("Skipped {}: {e}", r.display_name),
                    _ => {}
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
            no_enrich,
            json,
        } => {
            let item = perform_capture(
                &vault_root,
                CaptureRequest {
                    content,
                    intent,
                    title,
                    source_url: url,
                    space,
                    capture_type: capture_type.as_deref().map(CaptureType::parse),
                    tags,
                    attachment_path: file,
                    skip_enrich: no_enrich,
                    ..Default::default()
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
            pinned,
            limit,
            json,
        } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let has_embeddings = {
                let idx = BrainIndex::open(&paths.index_db)?;
                if idx.count()? == 0 {
                    let _ = idx.reindex_from_vault(&paths);
                }
                idx.has_any_embeddings()?
            };
            let engine = match query.trim().is_empty() || !has_embeddings {
                true => None,
                false => load_semantic(&cfg).await,
            };
            let vector = match &engine {
                Some(e) => e.query_vector_within(&query, CLI_EMBED_TIMEOUT).await,
                None => None,
            };
            let semantic = engine.as_deref().zip(vector.as_deref()).map(|(e, v)| e.semantic_query(v));
            let hits = BrainIndex::open(&paths.index_db)?.search_hybrid(
                &query,
                &CaptureFilter {
                    space,
                    capture_type,
                    pinned_only: pinned,
                    limit,
                    ..Default::default()
                },
                semantic,
            )?;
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
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let n = BrainIndex::open(&paths.index_db)?.reindex_from_vault(&paths)?;
            println!("Reindexed {n} capture(s) into {}", paths.index_db.display());
            if let Some(engine) = load_semantic(&cfg).await {
                let model = engine.model_id();
                match engine.backfill(&paths.index_db).await {
                    Ok(written) => {
                        let total = BrainIndex::open(&paths.index_db)?.embedding_count(model)?;
                        println!("Embedded {written} capture(s) with {model} ({total}/{n} have embeddings)");
                    }
                    Err(e) => eprintln!("Embedding skipped: {e:#}"),
                }
            }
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
                let mut changed = apply_enrichment_to_item(&mut item, enriched);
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
            let pending: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_millis(500))
                .timeout(Duration::from_secs(1))
                .build()
                .ok();
            let observer_vault = vault_root.clone();
            let observer_pending = pending.clone();
            let read_http = http.clone();
            let space_vault = vault_root.clone();
            let space_pending = pending.clone();
            let space_http = http.clone();
            let profile_vault = vault_root.clone();
            let profile_pending = pending.clone();
            let profile_http = http;
            let server = McpServer::new(vault_root)
                .with_read_observer(Arc::new(move |capture_id, agent| {
                    let Some(http) = read_http.clone() else {
                        return;
                    };
                    let Some(base) = resolve_stdio_daemon_url(&observer_vault) else {
                        return;
                    };
                    let url = format!("{base}/api/captures/{capture_id}/agent-read");
                    let agent = agent.to_string();
                    let handle = tokio::spawn(async move {
                        let _ = http.post(url).json(&serde_json::json!({ "agent": agent })).send().await;
                    });
                    let mut list = observer_pending.lock().unwrap_or_else(|p| p.into_inner());
                    list.retain(|h| !h.is_finished());
                    list.push(handle);
                }))
                .with_space_observer(Arc::new(move || {
                    let Some(http) = space_http.clone() else {
                        return;
                    };
                    let Some(base) = resolve_stdio_daemon_url(&space_vault) else {
                        return;
                    };
                    let url = format!("{base}/api/spaces/notify");
                    let handle = tokio::spawn(async move {
                        let _ = http.post(url).send().await;
                    });
                    let mut list = space_pending.lock().unwrap_or_else(|p| p.into_inner());
                    list.retain(|h| !h.is_finished());
                    list.push(handle);
                }))
                .with_profile_observer(Arc::new(move || {
                    let Some(http) = profile_http.clone() else {
                        return;
                    };
                    let Some(base) = resolve_stdio_daemon_url(&profile_vault) else {
                        return;
                    };
                    let url = format!("{base}/api/profile/notify");
                    let handle = tokio::spawn(async move {
                        let _ = http.post(url).send().await;
                    });
                    let mut list = profile_pending.lock().unwrap_or_else(|p| p.into_inner());
                    list.retain(|h| !h.is_finished());
                    list.push(handle);
                }));
            server.run_stdio().await?;
            let handles = std::mem::take(&mut *pending.lock().unwrap_or_else(|p| p.into_inner()));
            if !handles.is_empty() {
                let _ = tokio::time::timeout(Duration::from_secs(2), async move {
                    for h in handles {
                        let _ = h.await;
                    }
                })
                .await;
            }
        }
        Commands::McpToken { rotate } => {
            let paths = VaultPaths::from_root(&vault_root);
            let _file_lock = lock_config(&paths)?;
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

/// Load the configured embedder on a blocking thread (Apple's model takes a moment).
async fn load_semantic(cfg: &engram_protocol::EngramConfig) -> Option<Arc<SemanticEngine>> {
    let embeddings = cfg.embeddings.clone();
    tokio::task::spawn_blocking(move || SemanticEngine::from_config(&embeddings))
        .await
        .ok()
        .flatten()
}

async fn perform_capture(vault_root: &PathBuf, req: CaptureRequest) -> Result<CaptureItem> {
    let (paths, cfg) = load_or_init_config(vault_root)?;
    Ok(capture_with_enrichment(&paths, &cfg, req).await?.item)
}

fn build_status(paths: &VaultPaths, cfg: &engram_protocol::EngramConfig, idx: &BrainIndex) -> DaemonStatus {
    let sync = SyncEngine::new(paths.clone());
    DaemonStatus {
        version: env!("CARGO_PKG_VERSION").into(),
        vault_dir: cfg.vault_dir.clone(),
        device_id: cfg.device_id.clone(),
        device_name: cfg.device_name.clone(),
        capture_count: idx.count().unwrap_or(0),
        space_counts: idx.space_counts(&cfg.spaces).unwrap_or_default(),
        sync: sync.status_summary(cfg),
        pinned_count: idx.pinned_count().unwrap_or(0),
        type_counts: idx.type_counts().unwrap_or_default(),
        embedding_model: None,
        embedded_count: None,
        decisions_provider: None,
    }
}

/// Register Engram's MCP server in one harness, or every installed one for `all`.
fn connect_harnesses(home: &std::path::Path, harness: &str, bin: &str, vault_dir: &str) -> Vec<McpRegistration> {
    if harness.trim().eq_ignore_ascii_case("all") {
        return register_engram_mcp_all(home, bin, vault_dir);
    }
    let h = HarnessId::parse(harness);
    let res = register_engram_mcp(home, &h, bin, vault_dir);
    vec![McpRegistration {
        display_name: h.display_name().to_string(),
        harness: h,
        file: res.as_ref().ok().map(|p| p.to_string_lossy().to_string()),
        error: res.err().map(|e| format!("{e:#}")),
    }]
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

/// Background URL enrichments allowed to run at once, so a bulk drop can't flood the machine.
const MAX_BACKGROUND_ENRICHMENTS: usize = 4;
/// Concurrent background Decisions calls, so a burst of saves never floods the API.
const MAX_BACKGROUND_DECISIONS: usize = 4;
/// Searches fall back to lexical-only if the query cannot be embedded this fast
/// (e.g. an unreachable Ollama/OpenAI endpoint).
const SEARCH_EMBED_TIMEOUT: Duration = Duration::from_millis(1_500);
/// The one-shot CLI can wait longer, e.g. for a local Ollama model to load.
const CLI_EMBED_TIMEOUT: Duration = Duration::from_secs(5);

/// Request body cap for `POST /api/capture`: a 40 MB attachment is ~53.4 MB as base64, plus
/// the JSON around it. Every other route keeps axum's 2 MiB default.
const CAPTURE_BODY_LIMIT: usize = 56 * 1024 * 1024;

/// Events buffered per `GET /api/events` subscriber before a slow one is told to refresh.
const EVENT_BUFFER: usize = 128;

/// Broadcasts vault changes to `GET /api/events` subscribers.
#[derive(Clone)]
struct EventBus {
    tx: broadcast::Sender<DaemonEvent>,
    /// The last revision sent. Bumped and sent under one lock so subscribers see revisions in order.
    revision: Arc<std::sync::Mutex<u64>>,
}

impl EventBus {
    fn new() -> Self {
        Self {
            tx: broadcast::channel(EVENT_BUFFER).0,
            revision: Arc::new(std::sync::Mutex::new(0)),
        }
    }

    fn lock_revision(&self) -> std::sync::MutexGuard<'_, u64> {
        self.revision.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Send an event to every subscriber. Having no subscribers is not an error.
    fn emit(&self, kind: DaemonEventKind, id: Option<String>) {
        self.send(kind, id, None);
    }

    /// Tell subscribers an agent just read `capture_id` over MCP.
    fn emit_agent_read(&self, capture_id: &str, agent: &str) {
        self.send(DaemonEventKind::AgentRead, Some(capture_id.to_string()), Some(agent.to_string()));
    }

    fn send(&self, kind: DaemonEventKind, id: Option<String>, agent: Option<String>) {
        let mut revision = self.lock_revision();
        *revision += 1;
        let _ = self.tx.send(DaemonEvent { kind, id, agent, revision: *revision });
    }

    /// Atomically subscribe and snapshot the current revision under one lock so no event
    /// can slip between the `connected` banner and the first broadcast item.
    fn subscribe_with_revision(&self) -> (broadcast::Receiver<DaemonEvent>, u64) {
        let revision = self.lock_revision();
        (self.tx.subscribe(), *revision)
    }

    /// Weak handle held by active SSE streams so dropping `EventBus` closes all streams.
    fn downgrade(&self) -> WeakEventBus {
        WeakEventBus {
            tx: self.tx.downgrade(),
            revision: self.revision.clone(),
        }
    }
}

struct WeakEventBus {
    tx: broadcast::WeakSender<DaemonEvent>,
    revision: Arc<std::sync::Mutex<u64>>,
}

impl WeakEventBus {
    /// Re-subscribe at the tail and snapshot the current revision atomically, or `None` if closed.
    fn resubscribe_with_revision(&self) -> Option<(broadcast::Receiver<DaemonEvent>, u64)> {
        let tx = self.tx.upgrade()?;
        let revision = self
            .revision
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Some((tx.subscribe(), *revision))
    }
}

#[derive(Clone)]
struct DaemonState {
    vault_root: PathBuf,
    vault_key: Arc<Mutex<Option<VaultKey>>>,
    /// Serializes `sync_once` between the 15s background loop and manual `POST /api/sync`.
    sync_lock: Arc<Mutex<()>>,
    enrich_slots: Arc<Semaphore>,
    events: EventBus,
    /// Semantic embedder, set once it has loaded in the background. Empty means lexical-only.
    semantic: Arc<OnceLock<Arc<SemanticEngine>>>,
    /// Routes saved captures (space, group, image category, tags, links) in the background.
    /// Replaced in place when Settings change `[decisions]`; read it with [`DaemonState::decisions`].
    decisions: Arc<std::sync::RwLock<Arc<dyn DecisionEngine>>>,
    decision_slots: Arc<Semaphore>,
    /// Local harnesses (Claude Code, Codex, ACP agents, T3 Code) for Ask and handoffs.
    agent_bridge: Arc<AgentBridge>,
    /// Serializes read-modify-write cycles of `engram.toml` made through the API.
    config_lock: Arc<Mutex<()>>,
    /// Where the sync token lives (the macOS Keychain unless `ENGRAM_KEYCHAIN_BACKEND` says otherwise).
    secrets: SecretStore,
    /// Per-space guard and cooldown for automatic sub-grouping.
    auto_group_gate: Arc<std::sync::Mutex<auto_group::AutoGroupGate>>,
    /// Home directory whose harness configs MCP connect/disconnect edits; `None` is the real one.
    harness_home: Option<PathBuf>,
    /// Per-session agent names captured during HTTP MCP `initialize` (LRU-bounded).
    mcp_sessions: Arc<std::sync::Mutex<McpSessions>>,
}

impl DaemonState {
    fn new(vault_root: PathBuf, vault_key: Option<VaultKey>) -> Self {
        Self {
            vault_key: Arc::new(Mutex::new(vault_key)),
            sync_lock: Arc::new(Mutex::new(())),
            enrich_slots: Arc::new(Semaphore::new(MAX_BACKGROUND_ENRICHMENTS)),
            events: EventBus::new(),
            semantic: Arc::new(OnceLock::new()),
            decisions: Arc::new(std::sync::RwLock::new(Self::configured_decisions(&vault_root))),
            decision_slots: Arc::new(Semaphore::new(MAX_BACKGROUND_DECISIONS)),
            agent_bridge: Arc::new(Self::configured_bridge(&vault_root, None)),
            config_lock: Arc::new(Mutex::new(())),
            secrets: SecretStore::from_env(),
            auto_group_gate: Arc::default(),
            harness_home: None,
            mcp_sessions: Arc::default(),
            vault_root,
        }
    }

    /// Edit harness configs under `home` instead of the real home directory (tests).
    #[cfg(test)]
    fn with_harness_home(mut self, home: PathBuf) -> Self {
        self.harness_home = Some(home);
        self
    }

    /// The home directory holding harness MCP configs.
    fn harness_home(&self) -> Result<PathBuf, ApiError> {
        self.harness_home
            .clone()
            .or_else(dirs::home_dir)
            .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "no home directory"))
    }

    /// An agent bridge from `[agent_bridge]` and the environment. `mcp` is Engram's own MCP
    /// endpoint, offered to ACP agents during Ask.
    fn configured_bridge(vault_root: &std::path::Path, mcp: Option<McpEndpoint>) -> AgentBridge {
        let config = engram_core::load_config(&VaultPaths::from_root(vault_root))
            .map(|c| c.agent_bridge)
            .unwrap_or_default();
        let mut opts = BridgeOptions::from_env(config, vault_root);
        opts.mcp = mcp;
        AgentBridge::new(opts)
    }

    /// Replace the agent bridge (the daemon adds its MCP URL; tests pin harness search dirs).
    fn with_agent_bridge(mut self, bridge: Arc<AgentBridge>) -> Self {
        self.agent_bridge = bridge;
        self
    }

    /// The Decisions engine `[decisions]` asks for; local rules when the config can't be read.
    fn configured_decisions(vault_root: &std::path::Path) -> Arc<dyn DecisionEngine> {
        match engram_core::load_config(&VaultPaths::from_root(vault_root)) {
            Ok(cfg) => build_decision_engine(&cfg),
            Err(_) => Arc::new(LocalDecisionsEngine::new(Default::default())),
        }
    }

    /// Replace the Decisions engine (tests point it at a mock server).
    #[cfg(test)]
    fn with_decisions(self, engine: Arc<dyn DecisionEngine>) -> Self {
        self.set_decisions(engine);
        self
    }

    /// Keep the sync token in `secrets` (tests use a disabled or file store).
    #[cfg(test)]
    fn with_secret_store(mut self, secrets: SecretStore) -> Self {
        self.secrets = secrets;
        self
    }

    /// The Decisions engine in use now.
    fn decisions(&self) -> Arc<dyn DecisionEngine> {
        self.decisions.read().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// Switch the Decisions engine for every later decision (after a Settings change).
    fn set_decisions(&self, engine: Arc<dyn DecisionEngine>) {
        *self.decisions.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = engine;
    }

    /// A sync engine that keeps its token in this daemon's secret store.
    fn sync_engine(&self, paths: VaultPaths) -> SyncEngine {
        SyncEngine::new(paths).with_secret_store(self.secrets.clone())
    }

    fn semantic(&self) -> Option<Arc<SemanticEngine>> {
        self.semantic.get().cloned()
    }

    /// Load the configured embedder off the async workers, then embed whatever is missing or
    /// stale. Searches stay lexical until it is ready; capture saves never wait on it.
    fn init_semantic(&self) {
        let state = self.clone();
        tokio::spawn(async move {
            let Ok((paths, cfg)) = load_or_init_config(&state.vault_root) else {
                return;
            };
            let loaded = tokio::task::spawn_blocking(move || SemanticEngine::from_config(&cfg.embeddings)).await;
            let Ok(Some(engine)) = loaded else {
                tracing::info!("semantic search disabled; using lexical + fuzzy search");
                return;
            };
            if state.semantic.set(engine.clone()).is_err() {
                return;
            }
            let started = std::time::Instant::now();
            match engine.backfill(&paths.index_db).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(
                    "embedded {n} capture(s) with {} in {:?}",
                    engine.model_id(),
                    started.elapsed()
                ),
                Err(e) => tracing::warn!("embedding backfill stopped: {e:#}"),
            }
        });
    }

    /// Embed one capture in the background if its vector is missing or stale, then auto-link it
    /// to its nearest neighbors. Never blocks.
    ///
    /// Auto-linking runs only when a new vector was written. Links are not part of the embedded
    /// text, so the link write it may cause never queues another embedding.
    fn queue_embedding(&self, id: String) {
        let Some(engine) = self.semantic() else {
            return;
        };
        let state = self.clone();
        tokio::spawn(async move {
            let paths = VaultPaths::from_root(&state.vault_root);
            match engine.embed_capture(&paths.index_db, &id).await {
                Ok(true) => state.auto_link(&engine, id).await,
                Ok(false) => {}
                Err(e) => tracing::debug!("could not embed capture {id}: {e:#}"),
            }
        });
    }

    /// Tier 1 offline auto-linking for a freshly embedded capture. Emits `capture_updated` only
    /// when its links changed.
    async fn auto_link(&self, engine: &SemanticEngine, id: String) {
        let paths = VaultPaths::from_root(&self.vault_root);
        let model = engine.model_id().to_string();
        let floor = engine.auto_link_floor();
        let target = id.clone();
        let result = tokio::task::spawn_blocking(move || -> Result<Option<CaptureItem>> {
            let idx = BrainIndex::open(&paths.index_db)?;
            apply_auto_links(&paths, &idx, &target, &model, floor)
        })
        .await;
        match result {
            Ok(Ok(Some(item))) => {
                tracing::debug!("auto-linked {id} ({} link(s))", item.frontmatter.links.len());
                self.emit(DaemonEventKind::CaptureUpdated, Some(item.frontmatter.id));
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => tracing::debug!("auto-linking {id} failed: {e:#}"),
            Err(e) => tracing::debug!("auto-linking {id} panicked: {e}"),
        }
    }

    fn emit(&self, kind: DaemonEventKind, id: Option<String>) {
        self.events.emit(kind, id);
    }

    fn emit_synced(&self, rep: &engram_sync::SyncCycleReport) {
        if rep.pulled > 0 || rep.pushed > 0 {
            self.emit(DaemonEventKind::Synced, None);
        }
    }


    /// Enrich a saved capture in the background, at most `MAX_BACKGROUND_ENRICHMENTS` at a time.
    fn spawn_enrichment(&self, id: String) {
        let slots = self.enrich_slots.clone();
        let vault_root = self.vault_root.clone();
        let state = self.clone();
        tokio::spawn(async move {
            let Ok(_slot) = slots.acquire_owned().await else {
                return;
            };
            let result = match load_or_init_config(&vault_root) {
                Ok((paths, cfg)) => {
                    // Skip if archived or already enriched while waiting for a semaphore slot.
                    match read_capture_by_id(&paths, &id) {
                        Ok(Some(item))
                            if item.frontmatter.status == "archived"
                                || item.frontmatter.enrichment_status.as_deref()
                                    != Some(ENRICHMENT_PENDING) =>
                        {
                            tracing::debug!(
                                "skipping queued enrichment of {id} (status={}, enrichment={:?})",
                                item.frontmatter.status,
                                item.frontmatter.enrichment_status
                            );
                            return;
                        }
                        Ok(None) => return,
                        Ok(Some(_)) => enrich_capture_by_id(&paths, &cfg, &id).await,
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            };
            match result {
                Ok(Some(item)) => {
                    tracing::debug!(
                        "background enrichment of {id}: {:?}",
                        item.frontmatter.enrichment_status
                    );
                    state.emit(DaemonEventKind::CaptureEnriched, Some(item.frontmatter.id.clone()));
                    // Decisions embeds first (and auto-links), then decides on the enriched content.
                    state.spawn_decisions(item.frontmatter.id);
                }
                Ok(None) => tracing::debug!("capture {id} was deleted before enrichment finished"),
                Err(e) => tracing::warn!("background enrichment of {id} failed: {e:#}"),
            }
        });
    }

    /// Run the Decisions engine on a saved capture in the background, at most
    /// `MAX_BACKGROUND_DECISIONS` at a time. Embeds the capture first so its neighbors can be
    /// offered as link candidates. Emits `capture_updated` when the capture changed.
    ///
    /// Called after saves, finished enrichment and newly merged OCR text, never from the file
    /// watcher, so the write it makes cannot trigger another pass.
    fn spawn_decisions(&self, id: String) {
        let state = self.clone();
        tokio::spawn(async move {
            let Ok(_slot) = state.decision_slots.clone().acquire_owned().await else {
                return;
            };
            match state.run_decisions(&id).await {
                Ok(Some((item, changed))) => {
                    if changed {
                        tracing::debug!("decisions ({}) updated {id}", state.decisions().provider_name());
                        state.emit(DaemonEventKind::CaptureUpdated, Some(item.frontmatter.id.clone()));
                        if let Some(engine) = state.semantic() {
                            let paths = VaultPaths::from_root(&state.vault_root);
                            if let Err(e) = engine.embed_capture(&paths.index_db, &item.frontmatter.id).await {
                                tracing::debug!("could not re-embed {} after decisions: {e:#}", item.frontmatter.id);
                            }
                        }
                    }
                    // A crowded area may now be worth splitting into sub-groups.
                    state.spawn_auto_group_if_ready(item.frontmatter.space);
                }
                Ok(None) => {}
                Err(e) => tracing::warn!("decisions for {id} failed: {e:#}"),
            }
        });
    }

    async fn run_decisions(&self, id: &str) -> Result<Option<(CaptureItem, bool)>> {
        let (paths, cfg) = load_or_init_config(&self.vault_root)?;
        let semantic = self.semantic();
        if let Some(engine) = &semantic {
            match engine.embed_capture(&paths.index_db, id).await {
                // This call wrote the vector, so `queue_embedding` won't auto-link: do it here.
                Ok(true) => self.auto_link(engine, id.to_string()).await,
                Ok(false) => {}
                Err(e) => tracing::debug!("could not embed capture {id} before decisions: {e:#}"),
            }
        }
        let neighbors = semantic.as_ref().map(|e| (e.model_id(), e.auto_link_floor()));
        let engine = self.decisions();
        analyze_capture_by_id(&paths, &cfg, engine.as_ref(), neighbors, id).await
    }
}

async fn run_daemon(vault_root: PathBuf, bind: &str, passphrase: Option<String>) -> Result<()> {
    let (paths, mut cfg) = load_or_init_config(&vault_root)?;
    // Move a plaintext sync token left by an older version into the Keychain (off the async thread).
    let (migrated_paths, mut migrated_cfg) = (paths.clone(), cfg.clone());
    match tokio::task::spawn_blocking(move || {
        let moved = SecretStore::from_env().migrate_legacy_sync_token(&migrated_paths, &mut migrated_cfg)?;
        Ok::<_, anyhow::Error>((moved, migrated_cfg))
    })
    .await
    {
        Ok(Ok((true, updated))) => {
            cfg = updated;
            tracing::info!("moved the sync token from engram.toml into the Keychain");
        }
        Ok(Ok((false, _))) => {}
        Ok(Err(e)) => tracing::warn!("sync token stays in engram.toml: {e:#}"),
        Err(e) => tracing::warn!("sync token migration task failed: {e}"),
    }
    let idx = BrainIndex::open(&paths.index_db)?;
    let _ = idx.reindex_from_vault(&paths);

    let initial_key = match (passphrase, cfg.sync.key_salt_b64.as_deref()) {
        (Some(pass), Some(salt)) if !pass.is_empty() => {
            VaultKey::derive_from_passphrase(&pass, salt).ok()
        }
        _ => None,
    };

    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let local_addr = listener.local_addr()?;
    let mcp_host = match local_addr.ip() {
        ip if ip.is_unspecified() && ip.is_ipv4() => std::net::IpAddr::from([127, 0, 0, 1]),
        ip if ip.is_unspecified() => std::net::IpAddr::from(std::net::Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    let daemon_url = format!("http://{}", SocketAddr::new(mcp_host, local_addr.port()));
    let _daemon_url_guard = DaemonUrlFile::write(&paths, &daemon_url);
    let mcp = McpEndpoint {
        url: format!("{daemon_url}/mcp"),
        bearer: std::env::var("ENGRAM_MCP_TOKEN")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| cfg.mcp_http_token.clone()),
    };
    let bridge = Arc::new(DaemonState::configured_bridge(&vault_root, Some(mcp)));
    let state = DaemonState::new(vault_root.clone(), initial_key).with_agent_bridge(bridge);
    state.init_semantic();

    // Finish enrichments a previous daemon run left pending (skipping archived items).
    for item in list_captures(&paths)? {
        if item.frontmatter.status != "archived"
            && item.frontmatter.enrichment_status.as_deref() == Some(ENRICHMENT_PENDING)
        {
            state.spawn_enrichment(item.frontmatter.id);
        }
    }

    // Keep the SQLite index live when captures are edited outside Engram (Obsidian, editors, sync).
    match spawn_capture_watcher(paths.clone(), state.clone()) {
        Ok(_) => tracing::info!("watching {} for external edits", paths.captures_dir.display()),
        Err(e) => tracing::warn!("capture watcher disabled: {e:#}"),
    }

    // Background periodic sync loop when sync + passphrase are enabled
    let bg_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            interval.tick().await;
            if let Ok(_sync_guard) = bg_state.sync_lock.try_lock() {
                if let Some(key) = bg_state.vault_key.lock().await.clone() {
                    if let Ok((paths, cfg)) = load_or_init_config(&bg_state.vault_root) {
                        if cfg.sync.enabled {
                            let engine = bg_state.sync_engine(paths);
                            match engine.sync_once(&cfg, &key).await {
                                Ok(rep) => bg_state.emit_synced(&rep),
                                Err(e) => tracing::warn!("background sync error: {e}"),
                            }
                        }
                    }
                }
            }
        }
    });

    let app = build_app(state);
    tracing::info!("Engram daemon listening on http://{local_addr} (vault: {})", vault_root.display());
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await?;
    Ok(())
}

fn local_api_router() -> Router<DaemonState> {
    Router::new()
        .route("/api/health", get(|| async { Json(serde_json::json!({"ok": true})) }))
        .route("/api/status", get(api_status))
        .route("/api/events", get(api_events))
        .route("/api/scan", get(api_scan))
        .route("/api/spaces", get(api_spaces).post(api_add_space))
        .route("/api/spaces/notify", post(api_notify_spaces_changed))
        .route("/api/spaces/{slug}", axum::routing::delete(api_delete_space))
        .route("/api/profile", get(api_get_profile).put(api_put_profile))
        .route("/api/profile/notify", post(api_notify_profile_changed))
        .route("/api/spaces/{slug}/auto-group", post(auto_group::api_auto_group))
        .route("/api/classify/preview", post(settings::api_classify_preview))
        .route("/api/config/settings", get(settings::api_get_settings))
        .route("/api/config/decisions", axum::routing::patch(settings::api_patch_decisions))
        .route("/api/config/agent-bridge", axum::routing::patch(settings::api_patch_agent_bridge))
        .route("/api/captures", get(api_captures))
        .route(
            "/api/captures/{id}",
            get(api_get_capture).patch(api_patch_capture).delete(api_delete_capture),
        )
        .route("/api/captures/{id}/enrich", post(api_enrich_capture))
        .route("/api/captures/{id}/analyze", post(api_analyze_capture))
        .route("/api/captures/{id}/related", get(api_related))
        .route("/api/captures/{id}/links", post(api_add_link))
        .route("/api/captures/{id}/links/{target}", axum::routing::delete(api_remove_link))
        .route("/api/captures/{id}/access", post(api_record_access))
        .route("/api/captures/{id}/agent-read", post(api_notify_agent_read))
        .route("/api/brain/graph", get(api_brain_graph))
        .route("/api/search", get(api_search))
        // Base64 attachments (up to the 40 MB cap) need more than axum's 2 MiB default.
        .route(
            "/api/capture",
            post(api_capture).layer(DefaultBodyLimit::max(CAPTURE_BODY_LIMIT)),
        )
        .route("/api/preview", post(api_preview))
        .route("/api/attachments/{filename}", get(api_attachment))
        .route("/api/sync", post(api_sync))
        .route("/api/harnesses/status", get(api_harness_status))
        .route("/api/harnesses/recheck", post(api_harness_recheck))
        .route("/api/ask", post(api_ask))
        .route("/api/handoff", post(api_handoff))
        .route("/api/sync/register", post(api_sync_register))
        .route("/api/harnesses/reconcile", post(api_reconcile))
        .route("/api/harnesses/register-mcp", post(api_register_mcp))
        .route("/api/harnesses/unregister-mcp", post(api_unregister_mcp))
        .route("/api/activity", get(api_activity))
        .route("/api/mounts", post(api_add_mount))
        .layer(middleware::from_fn(require_localhost_host))
}

fn build_app(state: DaemonState) -> Router {
    Router::new()
        .merge(local_api_router())
        // Streamable HTTP MCP endpoint (for Grok Bot, Cursor, Claude/Codex HTTP, remote boxes)
        .route("/mcp", post(mcp_http_post).get(mcp_http_get).delete(mcp_http_delete))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

// ----------------------------------------------------------------------------
// Live filesystem watcher
// ----------------------------------------------------------------------------

/// Watch `<vault>/captures/` and upsert/remove index rows for externally changed `.md` files,
/// then tell event subscribers and refresh embeddings. This is how stdio MCP, CLI, Obsidian, and
/// sync writes reach the Mac app. The returned debouncer must stay alive; it is leaked into a
/// dedicated thread. Must be called from inside the Tokio runtime.
fn spawn_capture_watcher(paths: VaultPaths, state: DaemonState) -> Result<()> {
    use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode};

    std::fs::create_dir_all(&paths.captures_dir)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut debouncer = new_debouncer(std::time::Duration::from_millis(400), tx)?;
    let runtime = tokio::runtime::Handle::current();
    debouncer
        .watcher()
        .watch(&paths.captures_dir, RecursiveMode::Recursive)?;

    std::thread::Builder::new()
        .name("engram-capture-watcher".into())
        .spawn(move || {
            let _keep_alive = debouncer;
            let _runtime = runtime.enter();
            let bus = &state.events;
            let idx = match BrainIndex::open(&paths.index_db) {
                Ok(i) => i,
                Err(e) => {
                    tracing::warn!("watcher could not open index: {e:#}");
                    return;
                }
            };
            for res in rx {
                match res {
                    Ok(events) => {
                        let mut seen = std::collections::BTreeSet::new();
                        for ev in events {
                            if !seen.insert(ev.path.clone()) {
                                continue;
                            }
                            match sync_capture_path(&paths, &idx, &ev.path) {
                                Ok(PathChange::Ignored) => {}
                                Ok(PathChange::Upserted(id)) => {
                                    bus.emit(DaemonEventKind::CaptureUpdated, Some(id.clone()));
                                    state.queue_embedding(id);
                                }
                                Ok(PathChange::Removed(ids)) if ids.is_empty() => {
                                    bus.emit(DaemonEventKind::CaptureDeleted, None);
                                }
                                Ok(PathChange::Removed(ids)) => {
                                    for id in ids {
                                        bus.emit(DaemonEventKind::CaptureDeleted, Some(id));
                                    }
                                }
                                Err(e) => {
                                    tracing::debug!("watcher skipped {}: {e:#}", ev.path.display());
                                }
                            }
                        }
                    }
                    Err(e) => tracing::warn!("capture watcher error: {e:?}"),
                }
            }
        })?;
    Ok(())
}

/// Vault-relative path (`captures/...`) for an absolute path reported by the OS watcher.
fn vault_rel_path(paths: &VaultPaths, abs: &std::path::Path) -> Option<String> {
    let canon_root = std::fs::canonicalize(&paths.root).ok();
    let rel = abs
        .strip_prefix(&paths.root)
        .ok()
        .or_else(|| canon_root.as_ref().and_then(|r| abs.strip_prefix(r).ok()))?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}

/// What `sync_capture_path` did with a changed path.
#[derive(Debug, PartialEq, Eq)]
enum PathChange {
    Ignored,
    Upserted(String),
    /// The file is gone. Holds the IDs this call removed from the index; empty when another
    /// writer (the API, a stdio MCP process) already removed them.
    Removed(Vec<String>),
}

/// Reconcile one changed path into the index.
fn sync_capture_path(paths: &VaultPaths, idx: &BrainIndex, abs: &std::path::Path) -> Result<PathChange> {
    if abs.extension().and_then(|e| e.to_str()) != Some("md") {
        return Ok(PathChange::Ignored);
    }
    let Some(rel) = vault_rel_path(paths, abs) else {
        return Ok(PathChange::Ignored);
    };
    if !rel.starts_with("captures/") || engram_core::is_auxiliary_capture_file(&rel) {
        return Ok(PathChange::Ignored);
    }
    if !abs.exists() {
        let mut removed = Vec::new();
        for old_id in idx.ids_for_rel_path(&rel)? {
            let _write = engram_core::capture_write_lock(&old_id);
            if !abs.exists() {
                idx.delete_capture(&old_id)?;
                removed.push(old_id);
            }
        }
        if removed.is_empty() && abs.exists() {
            return Ok(PathChange::Ignored);
        }
        return Ok(PathChange::Removed(removed));
    }
    // Probe ID first, then re-read under that capture's write lock so we never overwrite newer
    // state from background enrichment/PATCH or resurrect a concurrently deleted capture.
    let probe_raw = std::fs::read_to_string(abs)?;
    let probe_item = parse_capture_markdown(&probe_raw, rel.clone())?;
    let _write = engram_core::capture_write_lock(&probe_item.frontmatter.id);
    if !abs.exists() {
        idx.delete_capture(&probe_item.frontmatter.id)?;
        return Ok(PathChange::Removed(vec![probe_item.frontmatter.id]));
    }
    let raw = std::fs::read_to_string(abs)?;
    let item = parse_capture_markdown(&raw, rel.clone())?;
    // A file whose frontmatter id changed should not leave its old row behind.
    for old in idx.ids_for_rel_path(&rel)? {
        if old != item.frontmatter.id {
            idx.delete_capture(&old)?;
        }
    }
    idx.upsert_capture(&item)?;
    Ok(PathChange::Upserted(item.frontmatter.id))
}

// ----------------------------------------------------------------------------
// Handlers
// ----------------------------------------------------------------------------

/// JSON error body: `{ "error": "..." }`.
struct ApiError(StatusCode, String);

impl ApiError {
    fn new(code: StatusCode, msg: impl Into<String>) -> Self {
        Self(code, msg.into())
    }
    fn not_found(what: &str) -> Self {
        Self(StatusCode::NOT_FOUND, format!("{what} not found"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

fn open_vault(st: &DaemonState) -> Result<(VaultPaths, engram_protocol::EngramConfig, BrainIndex), ApiError> {
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let idx = BrainIndex::open(&paths.index_db)?;
    Ok((paths, cfg, idx))
}

async fn require_localhost_host(req: Request, next: Next) -> Result<Response, StatusCode> {
    if let Some(host) = req.headers().get("host").and_then(|v| v.to_str().ok()) {
        let bare = if host.starts_with('[') {
            host.split(']').next().map(|h| format!("{h}]")).unwrap_or_default()
        } else {
            host.split(':').next().unwrap_or(host).to_string()
        };
        if bare != "127.0.0.1" && bare != "localhost" && bare != "[::1]" {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(next.run(req).await)
}

/// `GET /api/events`: a server-sent event per vault change, starting with `connected`.
/// A subscriber that falls more than `EVENT_BUFFER` events behind gets `vault_reindexed`
/// snapped to the latest revision and re-subscribes at the tail so revisions stay monotonic.
async fn api_events(
    State(st): State<DaemonState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (rx, current_rev) = st.events.subscribe_with_revision();
    let weak_bus = st.events.downgrade();
    let connected = DaemonEvent {
        kind: DaemonEventKind::Connected,
        id: None,
        agent: None,
        revision: current_rev,
    };
    let live = stream::unfold((rx, weak_bus), |(mut rx, bus)| async move {
        let event = match rx.recv().await {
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
        Some((event, (rx, bus)))
    });
    let events = stream::once(async { connected }).chain(live).map(|event| {
        Ok(Event::default()
            .event(event.kind.as_str())
            .json_data(&event)
            .expect("DaemonEvent serializes to JSON"))
    });
    Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)).text("ping"))
}

async fn api_status(State(st): State<DaemonState>) -> ApiResult<DaemonStatus> {
    let (paths, cfg, idx) = open_vault(&st)?;
    let mut status = build_status(&paths, &cfg, &idx);
    if let Some(engine) = st.semantic() {
        status.embedded_count = Some(idx.embedding_count(engine.model_id())?);
        status.embedding_model = Some(engine.model_id().to_string());
    }
    status.decisions_provider = Some(st.decisions().provider_name().to_string());
    Ok(Json(status))
}

async fn api_scan(State(st): State<DaemonState>) -> ApiResult<engram_protocol::ScanReport> {
    let paths = VaultPaths::from_root(&st.vault_root);
    let report = scan_machine(paths.config_file.exists().then_some(&paths))?;
    Ok(Json(report))
}

async fn api_spaces(State(st): State<DaemonState>) -> ApiResult<Vec<SpaceCount>> {
    let (_paths, cfg, idx) = open_vault(&st)?;
    Ok(Json(idx.space_counts(&cfg.spaces)?))
}

#[derive(Deserialize)]
struct SearchParams {
    #[serde(default)]
    q: String,
    space: Option<String>,
    #[serde(rename = "type")]
    capture_type: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    include_archived: bool,
    /// `pinned` lists pinned captures first; anything else is newest-first.
    sort: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
    /// Group path; also matches every group nested under it.
    group: Option<String>,
    media_category: Option<String>,
}
fn default_limit() -> usize {
    50
}

impl SearchParams {
    fn filter(&self) -> CaptureFilter {
        CaptureFilter {
            space: self.space.clone().filter(|s| !s.is_empty() && s != "all"),
            capture_type: self.capture_type.clone().filter(|s| !s.is_empty() && s != "all"),
            pinned_only: self.pinned,
            include_archived: self.include_archived,
            limit: self.limit,
            pinned_first: self.sort.as_deref() == Some("pinned"),
            group_prefix: self.group.clone().filter(|s| !s.is_empty()),
            media_category: self.media_category.clone().filter(|s| !s.is_empty() && s != "all"),
        }
    }
}

async fn api_captures(
    State(st): State<DaemonState>,
    Query(p): Query<SearchParams>,
) -> ApiResult<Vec<SearchHit>> {
    let (_paths, _cfg, idx) = open_vault(&st)?;
    Ok(Json(idx.list_filtered(&p.filter())?))
}

async fn api_search(
    State(st): State<DaemonState>,
    Query(p): Query<SearchParams>,
) -> ApiResult<Vec<SearchHit>> {
    let engine = st.semantic().filter(|_| !p.q.trim().is_empty());
    let vector = match &engine {
        Some(e) => e.query_vector_within(&p.q, SEARCH_EMBED_TIMEOUT).await,
        None => None,
    };
    let semantic = engine.as_deref().zip(vector.as_deref()).map(|(e, v)| e.semantic_query(v));
    let (_paths, _cfg, idx) = open_vault(&st)?;
    Ok(Json(idx.search_hybrid(&p.q, &p.filter(), semantic)?))
}

async fn api_get_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    let (paths, _cfg) = load_or_init_config(&st.vault_root)?;
    let item = read_capture_by_id(&paths, &id)?.ok_or_else(|| ApiError::not_found("capture"))?;
    Ok(Json(item))
}

async fn api_patch_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
    Json(patch): Json<serde_json::Value>,
) -> ApiResult<CaptureItem> {
    if !patch.is_object() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "expected a JSON object"));
    }
    let (paths, _cfg, idx) = open_vault(&st)?;
    let resolved_id = idx
        .resolve_id(&id)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    let validated = engram_mcp::validate_and_resolve_edit_args(
        &idx,
        &resolved_id,
        &patch,
        engram_protocol::LinkSource::User,
    )
    .map_err(|msg| ApiError::new(StatusCode::BAD_REQUEST, msg))?;
    let mut changed = false;
    let mut empty_title = false;
    let mut ocr_merged = false;
    let has_ocr = patch.get("ocr_text").and_then(|v| v.as_str()).is_some_and(|t| !t.trim().is_empty());
    let item = update_capture(&paths, &idx, &resolved_id, |item| {
        let body_before = has_ocr.then(|| item.body.clone());
        changed = apply_capture_edits(item, &validated);
        empty_title = item.frontmatter.title.trim().is_empty();
        ocr_merged = body_before.is_some_and(|b| b != item.body);
        Ok(changed && !empty_title)
    })?
    .ok_or_else(|| ApiError::not_found("capture"))?;
    if empty_title {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "title cannot be empty"));
    }
    if changed {
        st.emit(DaemonEventKind::CaptureUpdated, Some(item.frontmatter.id.clone()));
        if ocr_merged {
            // The image's text just arrived: Decisions embeds first and decides again with it.
            st.spawn_decisions(item.frontmatter.id.clone());
        } else {
            st.queue_embedding(item.frontmatter.id.clone());
        }
    }
    Ok(Json(item))
}

async fn api_delete_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<serde_json::Value> {
    let (paths, _cfg, idx) = open_vault(&st)?;
    let item = engram_index::delete_capture_locked(&paths, &idx, &id)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    st.emit(DaemonEventKind::CaptureDeleted, Some(item.frontmatter.id.clone()));
    Ok(Json(serde_json::json!({ "deleted": true, "id": item.frontmatter.id })))
}

async fn api_enrich_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let item = read_capture_by_id(&paths, &id)?.ok_or_else(|| ApiError::not_found("capture"))?;
    if item.frontmatter.source_url.as_deref().is_none_or(|u| u.trim().is_empty()) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "capture has no source_url to enrich"));
    }
    let item = enrich_capture_by_id(&paths, &cfg, &item.frontmatter.id)
        .await?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    st.emit(DaemonEventKind::CaptureEnriched, Some(item.frontmatter.id.clone()));
    st.spawn_decisions(item.frontmatter.id.clone());
    Ok(Json(item))
}

/// `POST /api/captures/{id}/analyze`: run the Decisions engine now and return the capture.
async fn api_analyze_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    let id = {
        let (_paths, _cfg, idx) = open_vault(&st)?;
        resolve_capture(&idx, &id)?
    };
    let (item, changed) = st.run_decisions(&id).await?.ok_or_else(|| ApiError::not_found("capture"))?;
    if changed {
        st.emit(DaemonEventKind::CaptureUpdated, Some(item.frontmatter.id.clone()));
        st.queue_embedding(item.frontmatter.id.clone());
    }
    Ok(Json(item))
}

#[derive(Deserialize)]
struct GraphParams {
    #[serde(default)]
    root: String,
    #[serde(default = "default_true")]
    include_captures: bool,
    #[serde(default = "default_max_points")]
    max_points: usize,
}
fn default_true() -> bool {
    true
}
fn default_max_points() -> usize {
    500
}

/// `GET /api/brain/graph?root=brain|space:<slug>|group:<slug>/<path>&include_captures=&max_points=`
async fn api_brain_graph(
    State(st): State<DaemonState>,
    Query(p): Query<GraphParams>,
) -> ApiResult<BrainGraph> {
    let root = BrainRoot::parse(&p.root).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    let (_paths, cfg, idx) = open_vault(&st)?;
    let opts = BrainGraphOptions {
        include_captures: p.include_captures,
        max_points: p.max_points.min(MAX_BRAIN_POINTS),
    };
    let graph = idx.brain_graph(&cfg.spaces, &root, &opts)?.ok_or_else(|| ApiError::not_found(&root.key()))?;
    Ok(Json(graph))
}

/// The full id of an indexed capture (exact id or unique prefix), else 404.
fn resolve_capture(idx: &BrainIndex, id: &str) -> Result<String, ApiError> {
    idx.resolve_id(id)?.ok_or_else(|| ApiError::not_found("capture"))
}

#[derive(Deserialize)]
struct RelatedParams {
    #[serde(default = "default_related_limit")]
    limit: usize,
}
fn default_related_limit() -> usize {
    8
}

/// `GET /api/captures/{id}/related`: explicit links plus nearest neighbors under the active
/// embedder (explicit links only when no embedder is loaded).
async fn api_related(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
    Query(p): Query<RelatedParams>,
) -> ApiResult<Vec<RelatedHit>> {
    let (_paths, _cfg, idx) = open_vault(&st)?;
    let id = resolve_capture(&idx, &id)?;
    let engine = st.semantic();
    let related = idx.related_captures(
        &id,
        engine.as_ref().map(|e| e.model_id()),
        engine.as_ref().map(|e| e.embedder().semantic_floor()).unwrap_or(1.0),
        p.limit.clamp(1, 50),
    )?;
    Ok(Json(related))
}

#[derive(Deserialize)]
struct AddLinkReq {
    target: String,
    target_kind: Option<LinkTargetKind>,
    reason: Option<String>,
    source: Option<LinkSource>,
    weight: Option<f32>,
}

/// `POST /api/captures/{id}/links`: add or update one link (as the user unless `source` says
/// otherwise) and return the capture.
async fn api_add_link(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
    Json(req): Json<AddLinkReq>,
) -> ApiResult<CaptureItem> {
    let (paths, _cfg, idx) = open_vault(&st)?;
    let id = resolve_capture(&idx, &id)?;
    let link = CaptureLink {
        target: req.target,
        target_kind: req.target_kind.unwrap_or_default(),
        reason: req.reason,
        source: req.source.unwrap_or(LinkSource::User),
        weight: req.weight.unwrap_or(1.0),
    };
    let link = resolve_link_target(&idx, &id, link).map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
    let (item, changed) = link_capture(&paths, &idx, &id, link)?.ok_or_else(|| ApiError::not_found("capture"))?;
    if changed {
        st.emit(DaemonEventKind::CaptureUpdated, Some(item.frontmatter.id.clone()));
    }
    Ok(Json(item))
}

#[derive(Deserialize)]
struct RemoveLinkParams {
    target_kind: Option<LinkTargetKind>,
}

/// `DELETE /api/captures/{id}/links/{target}?target_kind=capture|space`: remove a link shown on
/// this capture, whichever end stores it. 404 when there is no such link.
async fn api_remove_link(
    State(st): State<DaemonState>,
    AxPath((id, target)): AxPath<(String, String)>,
    Query(p): Query<RemoveLinkParams>,
) -> ApiResult<CaptureItem> {
    let (paths, _cfg, idx) = open_vault(&st)?;
    let id = resolve_capture(&idx, &id)?;
    let (item, changed) = unlink_capture(&paths, &idx, &id, &target, p.target_kind)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    if changed.is_empty() {
        return Err(ApiError::not_found("link"));
    }
    for changed_id in changed {
        st.emit(DaemonEventKind::CaptureUpdated, Some(changed_id));
    }
    Ok(Json(item))
}

#[derive(Deserialize)]
struct ActivityQuery {
    capture_id: Option<String>,
    agent: Option<String>,
    limit: Option<usize>,
}

/// `GET /api/activity?capture_id=&agent=&limit=`: local open counts and agent reads, most
/// recent first. `capture_id` accepts a unique prefix; an unknown one is a 404.
async fn api_activity(
    State(st): State<DaemonState>,
    Query(q): Query<ActivityQuery>,
) -> ApiResult<Vec<engram_protocol::ActivityRow>> {
    let (_paths, _cfg, idx) = open_vault(&st)?;
    let capture_id = match q.capture_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(resolve_capture(&idx, raw)?),
        None => None,
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 1_000);
    Ok(Json(idx.list_activity(capture_id.as_deref(), q.agent.as_deref(), limit)?))
}

/// `POST /api/captures/{id}/access`: count one open from the app. SQLite only, no file write.
async fn api_record_access(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<serde_json::Value> {
    let (_paths, _cfg, idx) = open_vault(&st)?;
    let id = resolve_capture(&idx, &id)?;
    if !idx.record_access(&id, false, None)? {
        return Err(ApiError::not_found("capture"));
    }
    let (access_count, agent_reads) = idx.activity(&id)?;
    Ok(Json(serde_json::json!({ "id": id, "access_count": access_count, "agent_reads": agent_reads })))
}

#[derive(Deserialize, Default)]
struct AgentReadNotice {
    agent: Option<String>,
}

/// `POST /api/captures/{id}/agent-read`: broadcast an `agent_read` SSE event for a read that a
/// stdio `engram mcp` process already recorded in SQLite (no double-counting).
async fn api_notify_agent_read(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
    Json(body): Json<AgentReadNotice>,
) -> Result<StatusCode, ApiError> {
    let (_paths, _cfg, idx) = open_vault(&st)?;
    let id = resolve_capture(&idx, &id)?;
    let agent: String = body
        .agent
        .as_deref()
        .map(|s| s.trim().chars().take(64).collect::<String>())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "mcp".to_string());
    st.events.emit_agent_read(&id, &agent);
    Ok(StatusCode::NO_CONTENT)
}

const DAEMON_URL_FILE: &str = "daemon.url";

/// Writes `<vault>/.engram/daemon.url` while the daemon is listening and removes it on drop
/// (if another daemon has not overwritten it).
struct DaemonUrlFile {
    path: PathBuf,
    value: String,
}

impl DaemonUrlFile {
    fn write(paths: &VaultPaths, url: &str) -> Option<Self> {
        let _ = std::fs::create_dir_all(&paths.local_state_dir);
        let path = paths.local_state_dir.join(DAEMON_URL_FILE);
        std::fs::write(&path, url).ok()?;
        Some(Self {
            path,
            value: url.to_string(),
        })
    }
}

impl Drop for DaemonUrlFile {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path)
            .ok()
            .map(|s| s.trim().to_string())
            .as_deref()
            == Some(self.value.as_str())
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Loopback daemon URL for a stdio `engram mcp` process, from `ENGRAM_DAEMON_URL` or the vault's
/// `.engram/daemon.url`. Returns `None` when no daemon is recorded for this vault.
fn resolve_stdio_daemon_url(vault_root: &std::path::Path) -> Option<String> {
    let raw = std::env::var("ENGRAM_DAEMON_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let file = VaultPaths::from_root(vault_root).local_state_dir.join(DAEMON_URL_FILE);
            std::fs::read_to_string(file).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
        })?;
    let parsed = url::Url::parse(&raw).ok()?;
    if parsed.scheme() != "http" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let is_loopback = matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]" | "::1"));
    if !is_loopback {
        return None;
    }
    Some(raw.trim_end_matches('/').to_string())
}

async fn api_capture(
    State(st): State<DaemonState>,
    Json(req): Json<CaptureRequest>,
) -> ApiResult<CaptureItem> {
    if req.content.trim().is_empty()
        && req.intent.trim().is_empty()
        && req.source_url.as_deref().is_none_or(|u| u.trim().is_empty())
        && req.attachment_base64.is_none()
        && req.attachment_path.is_none()
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "nothing to capture"));
    }
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let background = req.async_enrich && enrichment_target(&req).is_some();
    let outcome = if background {
        capture_without_enrichment(&paths, &cfg, req)
    } else {
        capture_with_enrichment(&paths, &cfg, req).await
    }
    .map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("base64") || msg.contains("too large") {
            ApiError::new(StatusCode::BAD_REQUEST, msg)
        } else {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
        }
    })?;
    st.emit(DaemonEventKind::CaptureCreated, Some(outcome.item.frontmatter.id.clone()));
    if outcome.item.frontmatter.enrichment_status.as_deref() == Some(ENRICHMENT_PENDING) {
        // Embed immediately so the pending capture is searchable; Decisions runs after enrichment.
        st.queue_embedding(outcome.item.frontmatter.id.clone());
        st.spawn_enrichment(outcome.item.frontmatter.id.clone());
    } else {
        st.spawn_decisions(outcome.item.frontmatter.id.clone());
    }
    Ok(Json(outcome.item))
}

/// Fast link preview for the capture sheet. Never fails on network problems.
async fn api_preview(
    State(st): State<DaemonState>,
    Json(req): Json<PreviewRequest>,
) -> ApiResult<PreviewResponse> {
    let url = extract_url_from_content(&req.url)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "url must be an http(s) URL"))?;
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;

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

    let classification = LocalClassifier::new(cfg.classifier.confidence_threshold).classify_sync(&ClassifyInput {
        content: enriched.body.clone().unwrap_or_else(|| url.clone()),
        intent: String::new(),
        title: enriched.title.clone(),
        source_url: Some(url.clone()),
        capture_type: capture_type.clone(),
        spaces: cfg.spaces.clone(),
    });
    let already_saved_id = BrainIndex::open(&paths.index_db)?
        .find_by_source_url(&url)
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

#[derive(Deserialize)]
struct AddSpaceReq {
    #[serde(default)]
    slug: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
}

pub(crate) async fn lock_vault_config(vault_root: &std::path::Path) -> Result<ConfigFileLock> {
    let paths = VaultPaths::from_root(vault_root);
    tokio::task::spawn_blocking(move || lock_config(&paths))
        .await
        .context("config lock task failed")?
}

fn is_loopback_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => v4.is_loopback(),
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

/// `POST /api/spaces/notify`: broadcast `spaces_changed` for a space edit performed by an external
/// local process (such as stdio `engram mcp`). Checks the TCP peer address, not just `Host`.
async fn api_notify_spaces_changed(
    State(st): State<DaemonState>,
    extensions: axum::http::Extensions,
) -> StatusCode {
    let Some(axum::extract::ConnectInfo(peer)) =
        extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    else {
        return StatusCode::FORBIDDEN;
    };
    if !is_loopback_ip(peer.ip()) {
        return StatusCode::FORBIDDEN;
    }
    st.emit(DaemonEventKind::SpacesChanged, None);
    StatusCode::NO_CONTENT
}

#[derive(Deserialize)]
struct PutProfileReq {
    content: String,
    /// When `check_expected` is true, `PUT /api/profile` returns 409 Conflict if `profile.md`'s
    /// current `updated_at` no longer matches `expected_updated_at`.
    #[serde(default)]
    check_expected: bool,
    #[serde(default)]
    expected_updated_at: Option<String>,
}

fn profile_payload(snap: engram_core::ProfileSnapshot, load_error: Option<String>) -> serde_json::Value {
    serde_json::json!({
        "exists": snap.exists,
        "path": snap.path,
        "updated_at": snap.updated_at,
        "content": snap.content,
        "char_count": snap.char_count,
        "word_count": snap.word_count,
        "interview_prompt_version": snap.interview_prompt_version,
        "interview_prompt": PROFILE_INTERVIEW_PROMPT_V1,
        "harness_snippet": HARNESS_PROFILE_SNIPPET,
        "template": DEFAULT_PROFILE_TEMPLATE,
        "load_error": load_error,
    })
}

async fn api_get_profile(State(st): State<DaemonState>) -> ApiResult<serde_json::Value> {
    let paths = VaultPaths::from_root(&st.vault_root);
    let path_str = paths.profile_file.to_string_lossy().into_owned();
    let res = tokio::task::spawn_blocking(move || load_profile(&paths))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match res {
        Ok(snap) => Ok(Json(profile_payload(snap, None))),
        Err(e) => {
            let empty = engram_core::ProfileSnapshot {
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

async fn api_put_profile(
    State(st): State<DaemonState>,
    Json(req): Json<PutProfileReq>,
) -> ApiResult<serde_json::Value> {
    let paths = VaultPaths::from_root(&st.vault_root);
    let outcome = tokio::task::spawn_blocking(move || {
        let expected = req
            .check_expected
            .then_some(req.expected_updated_at.as_deref());
        save_profile_checked(&paths, &req.content, expected)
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

/// `POST /api/profile/notify`: broadcast `profile_changed` for a profile edit made by a local
/// stdio `engram mcp` process. Checks the TCP peer address, not just `Host`.
async fn api_notify_profile_changed(
    State(st): State<DaemonState>,
    extensions: axum::http::Extensions,
) -> StatusCode {
    let Some(axum::extract::ConnectInfo(peer)) =
        extensions.get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
    else {
        return StatusCode::FORBIDDEN;
    };
    if !is_loopback_ip(peer.ip()) {
        return StatusCode::FORBIDDEN;
    }
    st.emit(DaemonEventKind::ProfileChanged, None);
    StatusCode::NO_CONTENT
}

async fn api_add_space(
    State(st): State<DaemonState>,
    Json(req): Json<AddSpaceReq>,
) -> ApiResult<Vec<SpaceCount>> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "space name is required"));
    }
    let slug = slugify(req.slug.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&name));
    if slug.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "space name needs letters or digits"));
    }
    let _config = st.config_lock.lock().await;
    let _file_lock = lock_vault_config(&st.vault_root).await?;
    let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
    if cfg.spaces.iter().any(|s| s.slug == slug) {
        return Err(ApiError::new(StatusCode::CONFLICT, format!("space `{slug}` already exists")));
    }
    cfg.spaces.push(SpaceDef {
        slug,
        name,
        description: req.description.trim().to_string(),
    });
    save_config(&paths, &cfg)?;
    drop(_file_lock);
    st.emit(DaemonEventKind::SpacesChanged, None);
    let idx = BrainIndex::open(&paths.index_db)?;
    Ok(Json(idx.space_counts(&cfg.spaces)?))
}

async fn api_delete_space(
    State(st): State<DaemonState>,
    AxPath(slug): AxPath<String>,
) -> ApiResult<Vec<SpaceCount>> {
    if slug == "inbox" {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "the inbox space cannot be deleted"));
    }
    let _config = st.config_lock.lock().await;
    let _file_lock = lock_vault_config(&st.vault_root).await?;
    let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
    let before = cfg.spaces.len();
    cfg.spaces.retain(|s| s.slug != slug);
    let idx = BrainIndex::open(&paths.index_db)?;
    let mut moved_ids = Vec::new();
    for item in list_captures(&paths)? {
        if item.frontmatter.space != slug {
            continue;
        }
        let mut did_move = false;
        update_loaded_capture(&paths, &idx, &item, |current| {
            let in_space = current.frontmatter.space == slug;
            if in_space {
                current.frontmatter.space = "inbox".into();
                did_move = true;
            }
            Ok(in_space)
        })?;
        if did_move {
            moved_ids.push(item.frontmatter.id);
        }
    }
    if before == cfg.spaces.len() && moved_ids.is_empty() {
        return Err(ApiError::not_found("space"));
    }
    save_config(&paths, &cfg)?;
    drop(_file_lock);
    idx.reindex_from_vault(&paths)?;
    for id in moved_ids {
        st.queue_embedding(id);
    }
    st.emit(DaemonEventKind::SpacesChanged, None);
    Ok(Json(idx.space_counts(&cfg.spaces)?))
}

/// Validate an attachment file name: a single path component, no traversal or hidden files.
fn safe_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn attachment_content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

async fn api_attachment(
    State(st): State<DaemonState>,
    AxPath(filename): AxPath<String>,
) -> Result<Response, ApiError> {
    if !safe_attachment_name(&filename) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid attachment name"));
    }
    let paths = VaultPaths::from_root(&st.vault_root);
    let path = paths.attachments_dir.join(&filename);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("attachment"))
        }
        Err(e) => return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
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

#[derive(Deserialize)]
struct SyncTriggerRequest {
    passphrase: Option<String>,
}

async fn api_sync(
    State(st): State<DaemonState>,
    Json(req): Json<SyncTriggerRequest>,
) -> ApiResult<engram_sync::SyncCycleReport> {
    let _sync_guard = st.sync_lock.lock().await;
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let salt = cfg
        .sync
        .key_salt_b64
        .as_deref()
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "sync is not configured (run `engram login` first)"))?;
    let key = if let Some(pass) = req.passphrase.filter(|s| !s.is_empty()) {
        let derived = VaultKey::derive_from_passphrase(&pass, salt)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid passphrase: {e}")))?;
        *st.vault_key.lock().await = Some(derived.clone());
        derived
    } else {
        st.vault_key
            .lock()
            .await
            .clone()
            .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "enter your vault passphrase to sync"))?
    };
    let engine = st.sync_engine(paths);
    let rep = engine
        .sync_once(&cfg, &key)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    st.emit_synced(&rep);
    Ok(Json(rep))
}

// ----------------------------------------------------------------------------
// Agent bridge: harness status, BYOS Ask, handoffs
// ----------------------------------------------------------------------------

/// Sources an Ask gets when the request sets no `limit`.
const ASK_DEFAULT_SOURCES: usize = 8;
const ASK_MAX_SOURCES: usize = 20;

fn bridge_error(e: BridgeError) -> ApiError {
    let code = match &e {
        BridgeError::UnknownHarness(_)
        | BridgeError::NotInstalled(_)
        | BridgeError::Unsupported { .. }
        | BridgeError::InvalidUrl(_) => StatusCode::BAD_REQUEST,
        BridgeError::NoHarness(_) | BridgeError::T3NotConfigured => StatusCode::SERVICE_UNAVAILABLE,
        BridgeError::Upstream(_) => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(code, e.to_string())
}

/// Pick up `[agent_bridge]` edits in `engram.toml`.
fn refresh_bridge_config(st: &DaemonState) {
    if let Ok((_paths, cfg)) = load_or_init_config(&st.vault_root) {
        st.agent_bridge.set_config(cfg.agent_bridge);
    }
}

/// `GET /api/harnesses/status`: installed harnesses and sign-in state (cached after first probe).
async fn api_harness_status(State(st): State<DaemonState>) -> ApiResult<Vec<HarnessStatus>> {
    Ok(Json(st.agent_bridge.status().await))
}

/// `POST /api/harnesses/recheck`: probe again now, e.g. after the user signs in to a harness.
async fn api_harness_recheck(State(st): State<DaemonState>) -> ApiResult<Vec<HarnessStatus>> {
    refresh_bridge_config(&st);
    Ok(Json(st.agent_bridge.recheck().await))
}

/// Grounding for an Ask: the given captures, or a hybrid search, plus captures linked to them
/// (one hop). Deduplicated, seeds first. Archived neighbors are left out.
async fn ask_sources(st: &DaemonState, query: &str, req: &AskRequest) -> Result<Vec<SearchHit>, ApiError> {
    let limit = req.limit.unwrap_or(ASK_DEFAULT_SOURCES).clamp(1, ASK_MAX_SOURCES);
    let explicit: Option<&Vec<String>> = req.capture_ids.as_ref().filter(|ids| !ids.is_empty());
    // Embed before opening the index: the index is not held across an await.
    let engine = st.semantic().filter(|_| explicit.is_none());
    let vector = match &engine {
        Some(e) => e.query_vector_within(query, SEARCH_EMBED_TIMEOUT).await,
        None => None,
    };
    let (_paths, _cfg, idx) = open_vault(st)?;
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
                let id = idx
                    .resolve_id(raw)?
                    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("capture not found: {raw}")))?;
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
            let semantic = engine.as_deref().zip(vector.as_deref()).map(|(e, v)| e.semantic_query(v));
            idx.search_hybrid(query, &filter, semantic)?
        }
    };
    let mut seen: std::collections::HashSet<String> = seeds.iter().map(|h| h.id.clone()).collect();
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
async fn api_ask(
    State(st): State<DaemonState>,
    Json(req): Json<AskRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let query = req.query.trim().to_string();
    if query.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "query is required"));
    }
    refresh_bridge_config(&st);
    let harness = st.agent_bridge.select_ask_harness(req.harness.as_deref()).await.map_err(bridge_error)?;
    let hits = ask_sources(&st, &query, &req).await?;
    let prompt = build_ask_prompt(&query, &hits);

    let (tx, rx) = tokio::sync::mpsc::channel::<AskEvent>(64);
    let bridge = st.agent_bridge.clone();
    let sources = AskEvent::Sources { hits, harness: harness.id.clone(), protocol: harness.protocol };
    tokio::spawn(async move {
        if tx.send(sources).await.is_ok() {
            bridge.stream_prompt(&harness, prompt, tx).await;
        }
    });
    let events = stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|ev| (ev, rx)) }).map(|ev| {
        Ok(Event::default()
            .event(ev.event_name())
            .json_data(&ev)
            .expect("AskEvent serializes to JSON"))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping")))
}

/// `POST /api/handoff`: hand captures to an agent thread (T3 Code) or get a command to run.
/// A started thread is recorded on each capture (Markdown + SQLite), once per thread.
async fn api_handoff(
    State(st): State<DaemonState>,
    Json(req): Json<HandoffRequest>,
) -> ApiResult<HandoffResponse> {
    if req.capture_ids.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "capture_ids is required"));
    }
    if req.capture_ids.len() > ASK_MAX_SOURCES {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("at most {ASK_MAX_SOURCES} capture_ids are allowed"),
        ));
    }
    if req.instruction.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "instruction is required"));
    }
    refresh_bridge_config(&st);
    let (ids, items) = {
        let (paths, _cfg, idx) = open_vault(&st)?;
        let mut ids: Vec<String> = Vec::new();
        for raw in &req.capture_ids {
            let id = idx
                .resolve_id(raw)?
                .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("capture not found: {raw}")))?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut items = Vec::with_capacity(ids.len());
        for id in &ids {
            items.push(read_capture_by_id(&paths, id)?.ok_or_else(|| ApiError::not_found("capture"))?);
        }
        (ids, items)
    };

    let mut resp = st.agent_bridge.handoff(&req, &items).await.map_err(bridge_error)?;
    if resp.launched {
        let record = CaptureHandoff {
            harness: resp.harness.clone(),
            thread_id: resp.thread_id.clone(),
            thread_url: resp.thread_url.clone(),
            started_at: chrono::Utc::now(),
        };
        match open_vault(&st) {
            Ok((paths, _cfg, idx)) => {
                for id in &ids {
                    let mut added = false;
                    match update_capture(&paths, &idx, id, |item| {
                        let duplicate = record.thread_id.is_some()
                            && item
                                .frontmatter
                                .handoffs
                                .iter()
                                .any(|h| h.harness == record.harness && h.thread_id == record.thread_id);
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
            Err(e) => {
                tracing::warn!("could not open vault to record handoff after launch: {}", e.1);
            }
        }
    }
    Ok(Json(resp))
}

/// `POST /api/sync/register`: connect this device to a sync server from the app, unlock the
/// vault key in memory, and run a first sync. The passphrase is never stored, logged or echoed.
/// A first sync that fails after registration succeeded still answers 200 with a `warning`.
async fn api_sync_register(
    State(st): State<DaemonState>,
    Json(req): Json<SyncRegisterRequest>,
) -> ApiResult<SyncRegisterResponse> {
    let server_url = engram_agent_bridge::validate_http_url(&req.server_url, "server_url")
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e.to_string()))?;
    let server_url = server_url.as_str().trim_end_matches('/').to_string();
    if req.passphrase.trim().is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "passphrase is required"));
    }
    let vault_id = req.vault_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);

    let sync_guard = st.sync_lock.clone().lock_owned().await;
    let (paths, initial_cfg) = load_or_init_config(&st.vault_root)?;
    let target_changed = initial_cfg.sync.enabled
        && (initial_cfg.sync.server_url.as_deref() != Some(server_url.as_str())
            || (vault_id.is_some() && initial_cfg.sync.vault_id != vault_id));
    let engine = st.sync_engine(paths.clone());

    // 1. Network registration runs outside `config_lock` so slow servers never block Settings/Spaces.
    let reg = engine
        .request_registration(&initial_cfg, &server_url, vault_id, target_changed)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;

    // 2. Derive and validate the VaultKey BEFORE mutating Keychain or `engram.toml` (zero rollback needed).
    let passphrase = req.passphrase;
    let salt = reg.key_salt_b64.clone();
    let key = tokio::task::spawn_blocking(move || VaultKey::derive_from_passphrase(&passphrase, &salt))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "could not derive the vault key from this passphrase"))?;

    // 3. Run token write, `engram.toml` commit, cursor reset, and in-memory key update in one
    //    spawned task owning `sync_guard` so request cancellation cannot leave the daemon with
    //    a new config/token paired against a stale cursor or stale key.
    let st_commit = st.clone();
    let paths_commit = paths.clone();
    let server_commit = server_url.clone();
    let reg_commit = reg.clone();
    let key_commit = key.clone();
    let (cfg, _sync_guard) = tokio::spawn(async move {
        let _config = st_commit.config_lock.lock().await;
        let cfg = st_commit
            .sync_engine(paths_commit.clone())
            .commit_registration(&server_commit, &reg_commit)
            .await?;
        if target_changed {
            let _ = std::fs::remove_file(&paths_commit.sync_state_file);
        }
        *st_commit.vault_key.lock().await = Some(key_commit);
        Ok::<_, anyhow::Error>((cfg, sync_guard))
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    let (synced, latest_rev, warning) = match engine.sync_once(&cfg, &key).await {
        Ok(rep) => {
            st.emit_synced(&rep);
            (true, Some(rep.latest_rev), None)
        }
        Err(e) => {
            tracing::warn!("first sync after registration failed: {e:#}");
            (false, Some(reg.latest_rev), Some(format!("device registered, but the first sync failed: {e:#}")))
        }
    };
    Ok(Json(SyncRegisterResponse {
        vault_id: reg.vault_id,
        device_id: cfg.device_id,
        server_url,
        synced,
        latest_rev,
        warning,
    }))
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
    #[serde(default = "default_harness_all")]
    harness: String,
}
fn default_harness_all() -> String {
    "all".into()
}

/// Connect Engram's MCP server to one harness or `all` installed ones.
/// Response: `{ "registered": "<harness|all>", "file": <path of first success>, "results": [...] }`.
async fn api_register_mcp(
    State(st): State<DaemonState>,
    Json(req): Json<RegisterMcpReq>,
) -> ApiResult<serde_json::Value> {
    let (paths, _cfg) = load_or_init_config(&st.vault_root)?;
    let home = st.harness_home()?;
    let bin = std::env::current_exe()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .to_string_lossy()
        .to_string();
    let all = req.harness.trim().eq_ignore_ascii_case("all");
    let results = connect_harnesses(&home, &req.harness, &bin, &paths.root.to_string_lossy());
    if !all {
        if let Some(err) = results.first().and_then(|r| r.error.clone()) {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, err));
        }
    }
    let registered = if all {
        "all".to_string()
    } else {
        HarnessId::parse(&req.harness).as_str().to_string()
    };
    let file = results.iter().find_map(|r| r.file.clone());
    Ok(Json(serde_json::json!({
        "registered": registered,
        "file": file,
        "results": results
    })))
}

#[derive(Deserialize)]
struct UnregisterMcpReq {
    harness: String,
}

/// Disconnect Engram's MCP server from one built-in harness, leaving its other servers alone.
/// Response: `{ "unregistered": "<harness>", "file": <path>, "removed": <bool> }`; `removed` is
/// `false` when Engram was not connected. Unknown slugs are a 400.
async fn api_unregister_mcp(
    State(st): State<DaemonState>,
    Json(req): Json<UnregisterMcpReq>,
) -> ApiResult<serde_json::Value> {
    let harness = HarnessId::parse(&req.harness);
    if !HarnessId::builtins().contains(&harness) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            format!("unknown harness {:?}", req.harness.trim()),
        ));
    }
    let home = st.harness_home()?;
    let out = unregister_engram_mcp(&home, &harness)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(serde_json::json!({
        "unregistered": out.harness.as_str(),
        "display_name": out.display_name,
        "file": out.file,
        "removed": out.removed,
    })))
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
    let _config = st.config_lock.lock().await;
    let _file_lock = lock_vault_config(&st.vault_root)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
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
    /// Names the agent behind this endpoint for read telemetry (`?agent=claude-code`).
    agent: Option<String>,
}

const MAX_MCP_SESSIONS: usize = 256;

/// Bounded LRU session map for Streamable HTTP MCP (`Mcp-Session-Id -> (agent_name, last_seen)`).
#[derive(Default)]
struct McpSessions {
    entries: std::collections::HashMap<String, (String, u64)>,
    seq: u64,
}

impl McpSessions {
    fn insert(&mut self, id: String, agent: String) {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        if self.entries.len() >= MAX_MCP_SESSIONS && !self.entries.contains_key(&id) {
            if let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, s))| *s)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(id, (agent, seq));
    }

    fn touch(&mut self, id: &str) -> Option<String> {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let entry = self.entries.get_mut(id)?;
        entry.1 = seq;
        Some(entry.0.clone())
    }

    fn remove(&mut self, id: &str) -> bool {
        self.entries.remove(id).is_some()
    }
}

fn check_mcp_http_auth(
    vault_root: &PathBuf,
    headers: &HeaderMap,
    query: &McpQuery,
) -> Result<(), StatusCode> {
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

    Ok(())
}

fn payload_has_initialize(payload: &serde_json::Value) -> bool {
    let is_init = |v: &serde_json::Value| v.get("method").and_then(|m| m.as_str()) == Some("initialize");
    match payload {
        serde_json::Value::Array(items) => items.iter().any(is_init),
        other => is_init(other),
    }
}

fn extract_initialize_client_name(payload: &serde_json::Value) -> Option<String> {
    let from_obj = |v: &serde_json::Value| -> Option<String> {
        if v.get("method").and_then(|m| m.as_str()) != Some("initialize") {
            return None;
        }
        let raw = v.pointer("/params/clientInfo/name").and_then(|n| n.as_str())?;
        let cleaned: String = raw.trim().chars().take(64).collect();
        let cleaned = cleaned.trim().to_string();
        (!cleaned.is_empty()).then_some(cleaned)
    };
    match payload {
        serde_json::Value::Array(items) => items.iter().find_map(from_obj),
        other => from_obj(other),
    }
}

async fn mcp_http_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Response, StatusCode> {
    check_mcp_http_auth(&st.vault_root, &headers, &query)?;

    let incoming_sid = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let is_init = payload_has_initialize(&payload);
    let explicit_agent = mcp_http_agent(&headers, &query);
    let init_client = extract_initialize_client_name(&payload);

    let (response_sid, effective_agent) = if is_init {
        let sid = Uuid::new_v4().to_string();
        let agent = explicit_agent
            .or(init_client)
            .unwrap_or_else(|| "mcp".to_string());
        st.mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(sid.clone(), agent.clone());
        (Some(sid), Some(agent))
    } else if let Some(sid) = incoming_sid {
        // Require expired or unknown sessions to reinitialize instead of falling back to `mcp`.
        let remembered = st
            .mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .touch(&sid)
            .ok_or(StatusCode::NOT_FOUND)?;
        (Some(sid), explicit_agent.or(Some(remembered)))
    } else {
        // Stateless single-request call without an Mcp-Session-Id.
        (None, explicit_agent.or(init_client))
    };

    let events = st.events.clone();
    let space_events = st.events.clone();
    let profile_events = st.events.clone();
    let mut server = McpServer::new(st.vault_root.clone())
        .with_semantic(st.semantic())
        .with_read_observer(Arc::new(move |capture_id: &str, agent: &str| {
            events.emit_agent_read(capture_id, agent);
        }))
        .with_space_observer(Arc::new(move || {
            space_events.emit(DaemonEventKind::SpacesChanged, None);
        }))
        .with_profile_observer(Arc::new(move || {
            profile_events.emit(DaemonEventKind::ProfileChanged, None);
        }));
    if let Some(agent) = effective_agent {
        server = server.with_agent_name(&agent);
    }

    match server.handle_value(payload).await {
        Some(reply) => {
            let mut resp = Json(reply).into_response();
            if let Some(sid) = response_sid
                && let Ok(val) = HeaderValue::from_str(&sid)
            {
                resp.headers_mut().insert("Mcp-Session-Id", val);
            }
            Ok(resp)
        }
        None => {
            let mut resp = StatusCode::ACCEPTED.into_response();
            if let Some(sid) = response_sid
                && let Ok(val) = HeaderValue::from_str(&sid)
            {
                resp.headers_mut().insert("Mcp-Session-Id", val);
            }
            Ok(resp)
        }
    }
}

/// The agent named by `?agent=` or the `X-Engram-Agent` header, if any. Otherwise the server
/// uses `clientInfo.name` remembered for this `Mcp-Session-Id` from `initialize`, then `mcp`.
fn mcp_http_agent(headers: &HeaderMap, query: &McpQuery) -> Option<String> {
    query
        .agent
        .clone()
        .or_else(|| headers.get("x-engram-agent").and_then(|v| v.to_str().ok()).map(str::to_string))
        .filter(|a| !a.trim().is_empty())
}

async fn mcp_http_get(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
) -> Result<Response, StatusCode> {
    check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    if let Some(sid) = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && st
            .mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .touch(sid)
            .is_none()
    {
        return Err(StatusCode::NOT_FOUND);
    }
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
    check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    if let Some(sid) = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !st
            .mcp_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(sid)
    {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(StatusCode::NO_CONTENT)
}


#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use tempfile::TempDir;
    use tower::ServiceExt;

    /// Daemon state with offline Decisions whatever API keys the environment holds, no secret
    /// store (the real Keychain is never touched), and an agent bridge that finds no harness.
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

    /// [`test_app`] plus the daemon state behind it.
    pub(crate) fn test_app_with_state() -> (TempDir, Router, VaultPaths, DaemonState) {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let state = test_state(paths.root.clone(), None);
        (tmp, build_app(state.clone()), paths, state)
    }

    pub(crate) async fn send(app: &Router, method: &str, uri: &str, body: Option<serde_json::Value>) -> (StatusCode, Vec<u8>, Option<String>) {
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
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, bytes.to_vec(), ct)
    }

    pub(crate) async fn send_json(app: &Router, method: &str, uri: &str, body: Option<serde_json::Value>) -> (StatusCode, serde_json::Value) {
        let (status, bytes, _) = send(app, method, uri, body).await;
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn capture_crud_pin_search_and_attachments() {
        let (_tmp, app, _paths) = test_app();

        let png_b64 = "iVBORw0KGgo="; // PNG magic bytes
        let (st, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Onboarding checklist layout",
            "intent": "ui reference for onboarding #design",
            "attachment_base64": png_b64,
            "attachment_ext": "png",
            "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
        assert_eq!(item["frontmatter"]["type"], "screenshot");
        let att = item["frontmatter"]["attachment_path"].as_str().unwrap().to_string();
        let file_name = att.strip_prefix("attachments/").unwrap();

        let (st, bytes, ct) = send(&app, "GET", &format!("/api/attachments/{file_name}"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some("image/png"));
        assert_eq!(&bytes[..4], &[0x89, b'P', b'N', b'G']);
        for bad in ["..%2Fengram.toml", ".hidden", "a%2Fb.png"] {
            let (st, _, _) = send(&app, "GET", &format!("/api/attachments/{bad}"), None).await;
            assert!(st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND, "{bad} -> {st}");
        }

        let (st, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(got["frontmatter"]["id"], id.as_str());
        let (st, _) = send_json(&app, "GET", "/api/captures/NOPE", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        let (st, patched) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(serde_json::json!({
            "pinned": true, "title": "Onboarding UI", "space": "building", "tags": ["design", "#Onboarding"],
            "body": "A clean onboarding checklist with progress dots and skip links."
        }))).await;
        assert_eq!(st, StatusCode::OK, "{patched}");
        assert_eq!(patched["frontmatter"]["pinned"], true);
        assert_eq!(patched["frontmatter"]["tags"], serde_json::json!(["design", "onboarding"]));
        assert!(patched["frontmatter"]["word_count"].as_u64().unwrap() >= 9);

        let (_, hits) = send_json(&app, "GET", "/api/search?q=onbording&pinned=true", None).await;
        assert_eq!(hits[0]["id"], id.as_str());
        assert_eq!(hits[0]["pinned"], true);
        let (_, listed) = send_json(&app, "GET", "/api/captures?type=screenshot&space=building&pinned=true", None).await;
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
        let server = engram_mcp::McpServer::new(paths.root.clone()).offline(true);
        let resp = server
            .handle_value(serde_json::json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "brain_search", "arguments": {"query": query}}
            }))
            .await
            .unwrap();
        resp["result"]["content"][0]["text"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn screenshot_with_ocr_text_is_searchable_in_one_request() {
        let (_tmp, app, paths) = test_app();
        let (st, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Retention Hook",
            "intent": "Retention Hook",
            "attachment_base64": "iVBORw0KGgo=",
            "attachment_ext": "png",
            "ocr_text": "Engram Creative Brain\nRetention Hook 04:12\n\nKeep the zebrafish metaphor before the first cut.",
            "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
        assert_eq!(item["frontmatter"]["type"], "screenshot");
        let body = item["body"].as_str().unwrap();
        assert!(body.starts_with("## Text in Image\n\nEngram Creative Brain"), "{body}");
        assert!(item["frontmatter"]["word_count"].as_u64().unwrap() > 0);
        assert!(item["frontmatter"]["summary"].as_str().unwrap().contains("Engram Creative Brain"));

        let (_, hits) = send_json(&app, "GET", "/api/search?q=zebrafish", None).await;
        assert_eq!(hits[0]["id"], id.as_str(), "{hits}");
        assert!(hits[0]["snippet"].as_str().unwrap().to_lowercase().contains("zebrafish"));
        let out = mcp_search(&paths, "zebrafish metaphor").await;
        assert!(out.contains(&id), "{out}");
        let (_, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
        assert!(got["body"].as_str().unwrap().contains("zebrafish"));
    }

    #[tokio::test]
    async fn ocr_patch_after_instant_save_merges_once_and_emits_update() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let state = test_state(paths.root.clone(), None);
        let app = build_app(state.clone());

        let (st, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "My own note: compare this pricing grid with ours.",
            "intent": "pricing reference",
            "attachment_base64": "iVBORw0KGgo=",
            "attachment_ext": "png",
            "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
        let (_, hits) = send_json(&app, "GET", "/api/search?q=quokka", None).await;
        assert!(hits.as_array().unwrap().is_empty());

        // The user edits the title and tags before OCR lands; the OCR patch must keep them.
        let (st, _) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(serde_json::json!({
            "title": "Pricing grid", "tags": ["pricing"]
        }))).await;
        assert_eq!(st, StatusCode::OK);

        let (mut rx, _) = state.events.subscribe_with_revision();
        let ocr = serde_json::json!({"ocr_text": "Quokka Pro $49/mo\nAnnual billing saves 20%"});
        let (st, patched) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(ocr.clone())).await;
        assert_eq!(st, StatusCode::OK, "{patched}");
        let expected = "My own note: compare this pricing grid with ours.\n\n## Text in Image\n\nQuokka Pro $49/mo\nAnnual billing saves 20%";
        assert_eq!(patched["body"], expected);
        assert_eq!(patched["frontmatter"]["title"], "Pricing grid");
        assert_eq!(patched["frontmatter"]["intent"], "pricing reference");
        assert_eq!(patched["frontmatter"]["tags"], serde_json::json!(["pricing"]));
        assert!(patched["frontmatter"]["word_count"].as_u64().unwrap() >= 14);
        let event = rx.try_recv().unwrap();
        assert_eq!(event.kind, DaemonEventKind::CaptureUpdated);
        assert_eq!(event.id.as_deref(), Some(id.as_str()));

        // A repeated patch (retry) does not duplicate the section or emit a spurious SSE event.
        let (st, again) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(ocr)).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(again["body"], expected);
        assert!(rx.try_recv().is_err(), "no-op OCR retry must not emit capture_updated");
        let on_disk = std::fs::read_to_string(paths.root.join(again["rel_path"].as_str().unwrap())).unwrap();
        assert_eq!(on_disk.matches("## Text in Image").count(), 1);

        // Patching `body` and `ocr_text` in the same request merges OCR below the new body.
        let (st, combo) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(serde_json::json!({
            "body": "Updated pricing note.",
            "ocr_text": "Quokka Pro $49/mo\nAnnual billing saves 20%"
        }))).await;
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
        let (st, spaces) = send_json(&app, "POST", "/api/spaces", Some(serde_json::json!({"name": "Design Systems", "description": "tokens"}))).await;
        assert_eq!(st, StatusCode::OK);
        assert!(spaces.as_array().unwrap().iter().any(|s| s["slug"] == "design-systems"));
        let (st, _) = send_json(&app, "POST", "/api/spaces", Some(serde_json::json!({"name": "design systems"}))).await;
        assert_eq!(st, StatusCode::CONFLICT);

        let (_, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Token naming", "intent": "x", "space": "design-systems", "skip_enrich": true
        }))).await;
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

        let (st, _) = send_json(&app, "DELETE", "/api/spaces/inbox", None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, spaces) = send_json(&app, "DELETE", "/api/spaces/design-systems", None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(!spaces.as_array().unwrap().iter().any(|s| s["slug"] == "design-systems"));
        let inbox = spaces.as_array().unwrap().iter().find(|s| s["slug"] == "inbox").unwrap();
        assert_eq!(inbox["count"], 1);
        let (_, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
        assert_eq!(got["frontmatter"]["space"], "inbox");
        let (st, _) = send_json(&app, "DELETE", "/api/spaces/nope", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn preview_rejects_non_urls_and_flags_duplicates_offline() {
        let (_tmp, app, _paths) = test_app();
        let (st, _) = send_json(&app, "POST", "/api/preview", Some(serde_json::json!({"url": "not a url"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Unroutable host: enrichment fails fast but the preview still answers.
        let (_, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "http://127.0.0.1:9/article?utm_source=a", "intent": "read later", "skip_enrich": true
        }))).await;
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
        let (st, prev) = send_json(&app, "POST", "/api/preview", Some(serde_json::json!({"url": "http://127.0.0.1:9/article/"}))).await;
        assert_eq!(st, StatusCode::OK, "{prev}");
        assert_eq!(prev["already_saved_id"], id.as_str());
        assert_eq!(prev["capture_type"], "link");
        assert!(prev["suggested_space"].is_string());
    }

    #[test]
    fn watcher_sync_handles_external_add_edit_delete() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let idx = BrainIndex::open(&paths.index_db).unwrap();

        let file = paths.captures_dir.join("01EXTERNAL-note.md");
        std::fs::write(&file, "---\nid: 01EXTERNAL\ntype: note\ntitle: Obsidian note\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: written in obsidian\n---\n\nfirst draft about kerning").unwrap();
        assert_eq!(sync_capture_path(&paths, &idx, &file).unwrap(), PathChange::Upserted("01EXTERNAL".into()));
        assert_eq!(idx.search("kerning", None, None, 5).unwrap().len(), 1);

        std::fs::write(&file, "---\nid: 01EXTERNAL\ntype: note\ntitle: Obsidian note\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: written in obsidian\npinned: true\n---\n\nsecond draft about ligatures").unwrap();
        sync_capture_path(&paths, &idx, &file).unwrap();
        assert!(idx.search("kerning", None, None, 5).unwrap().is_empty());
        assert!(idx.search("ligatures", None, None, 5).unwrap()[0].pinned);

        std::fs::remove_file(&file).unwrap();
        assert_eq!(sync_capture_path(&paths, &idx, &file).unwrap(), PathChange::Removed(vec!["01EXTERNAL".into()]));
        assert_eq!(idx.count().unwrap(), 0);
        // A second report of the same deletion has nothing left to remove.
        assert_eq!(sync_capture_path(&paths, &idx, &file).unwrap(), PathChange::Removed(vec![]));

        let other = paths.root.join("engram.toml");
        assert_eq!(sync_capture_path(&paths, &idx, &other).unwrap(), PathChange::Ignored);
    }

    /// Reads SSE frames from `body` until `count` non-comment events have arrived.
    async fn read_sse_events(body: &mut axum::body::BodyDataStream, count: usize) -> Vec<(String, DaemonEvent)> {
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
                    frame.lines().find_map(|l| l.strip_prefix(name)).map(str::to_string)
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
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let state = test_state(VaultPaths::from_root(&cfg.vault_dir).root, None);
        let app = build_app(state.clone());
        state.emit(DaemonEventKind::SpacesChanged, None);

        let foreign = HttpRequest::get("/api/events").header("host", "evil.example").body(Body::empty()).unwrap();
        assert_eq!(app.clone().oneshot(foreign).await.unwrap().status(), StatusCode::FORBIDDEN);

        let req = HttpRequest::get("/api/events").header("host", "127.0.0.1:47821").body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        let mut body = resp.into_body().into_data_stream();

        // Overflow the subscriber's buffer before it reads anything.
        let total = EVENT_BUFFER as u64 + 10;
        for i in 0..total {
            state.emit(DaemonEventKind::CaptureUpdated, Some(format!("cap-{i}")));
        }
        let first_two = read_sse_events(&mut body, 2).await;
        assert_eq!(first_two[0].0, "connected");
        assert_eq!(
            first_two[0].1,
            DaemonEvent { kind: DaemonEventKind::Connected, id: None, agent: None, revision: 1 }
        );
        assert_eq!(first_two[1].0, "vault_reindexed");
        assert_eq!(first_two[1].1.revision, total + 1);

        // Next emitted event after lag recovery must be strictly monotonic (revision = total + 2).
        state.emit(DaemonEventKind::CaptureUpdated, Some("cap-fresh".into()));
        let next = read_sse_events(&mut body, 1).await;
        assert_eq!(next[0].0, "capture_updated");
        assert_eq!(next[0].1.id.as_deref(), Some("cap-fresh"));
        assert_eq!(next[0].1.revision, total + 2);

        // Dropping DaemonState (the only strong Sender) must cleanly terminate the SSE stream.
        drop(state);
        let tail = tokio::time::timeout(Duration::from_secs(2), body.next()).await;
        assert!(tail.is_ok(), "SSE stream should terminate once DaemonState is dropped");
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

        // Group and media category filters on list and search.
        let (_, listed) = send_json(&app, "GET", "/api/captures?group=storytelling", None).await;
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["group"], "storytelling/hooks");
        assert_eq!(listed[0]["link_count"], 1);
        let (_, listed) = send_json(&app, "GET", "/api/captures?media_category=tweet", None).await;
        assert_eq!(listed[0]["id"], hook.as_str());
        let (_, hits) = send_json(&app, "GET", "/api/search?q=cold&group=storytelling/hooks", None).await;
        assert_eq!(hits[0]["id"], hook.as_str());
        let (_, hits) = send_json(&app, "GET", "/api/search?q=cold&group=color", None).await;
        assert!(hits.as_array().unwrap().is_empty());

        // Access telemetry is SQLite-only.
        let (st, acc) = send_json(&app, "POST", &format!("/api/captures/{hook}/access"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!((acc["access_count"].as_u64(), acc["agent_reads"].as_u64()), (Some(1), Some(0)));
        let (st, _) = send_json(&app, "POST", "/api/captures/NOPE/access", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // Graph at all three zoom levels; bad roots are 400, empty ones 404.
        let (st, g) = send_json(&app, "GET", "/api/brain/graph", None).await;
        assert_eq!(st, StatusCode::OK, "{g}");
        assert_eq!((g["root"].as_str(), g["total_links"].as_u64()), (Some("brain"), Some(1)));
        let node = |g: &serde_json::Value, id: &str| g["nodes"].as_array().unwrap().iter().find(|n| n["id"] == id).cloned().unwrap();
        assert_eq!(node(&g, &hook)["access_count"], 1);
        let (_, g) = send_json(&app, "GET", "/api/brain/graph?root=space:video-editing&include_captures=false", None).await;
        assert_eq!(g["nodes"][0]["id"], "group:video-editing/storytelling");
        assert_eq!(g["cross_area_anchors"][0]["space"], "building");
        let (_, g) = send_json(&app, "GET", "/api/brain/graph?root=group:video-editing/storytelling/hooks", None).await;
        assert_eq!(g["nodes"][0]["id"], hook.as_str());
        assert_eq!(g["breadcrumbs"].as_array().unwrap().len(), 4);
        let (st, _) = send_json(&app, "GET", "/api/brain/graph?root=lobe:x", None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, _) = send_json(&app, "GET", "/api/brain/graph?root=space:nope", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // Links: add (user by default), refuse self and unknown targets, remove from either end.
        let (st, item) = send_json(&app, "POST", &format!("/api/captures/{hook}/links"), Some(serde_json::json!({"target": "building", "target_kind": "space"}))).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        assert_eq!(item["frontmatter"]["links"][0]["source"], "user");
        let (st, _) = send_json(&app, "POST", &format!("/api/captures/{hook}/links"), Some(serde_json::json!({"target": hook}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, _) = send_json(&app, "POST", &format!("/api/captures/{hook}/links"), Some(serde_json::json!({"target": "NOPE"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (_, related) = send_json(&app, "GET", &format!("/api/captures/{hook}/related"), None).await;
        assert_eq!(related[0]["hit"]["id"], pricing.as_str());
        assert_eq!(related[0]["explicit_link"]["reason"], "same pattern");
        let (st, item) = send_json(&app, "DELETE", &format!("/api/captures/{hook}/links/{pricing}"), None).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        let (_, got) = send_json(&app, "GET", &format!("/api/captures/{pricing}"), None).await;
        assert!(got["frontmatter"].get("links").is_none(), "{got}");
        let (st, _) = send_json(&app, "DELETE", &format!("/api/captures/{hook}/links/{pricing}"), None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (st, _) = send_json(&app, "DELETE", &format!("/api/captures/{hook}/links/building?target_kind=space"), None).await;
        assert_eq!(st, StatusCode::OK);

        // PATCH edits group, media category and links; empty strings clear.
        let (st, patched) = send_json(&app, "PATCH", &format!("/api/captures/{pricing}"), Some(serde_json::json!({
            "group": "Plans / Annual", "media_category": "UI Design", "links": [hook]
        }))).await;
        assert_eq!(st, StatusCode::OK, "{patched}");
        assert_eq!(patched["frontmatter"]["group"], "plans/annual");
        assert_eq!(patched["frontmatter"]["media_category"], "ui-design");
        assert_eq!(patched["frontmatter"]["links"][0]["target"], hook.as_str());
        let (_, patched) = send_json(&app, "PATCH", &format!("/api/captures/{pricing}"), Some(serde_json::json!({"group": "", "media_category": ""}))).await;
        assert!(patched["frontmatter"].get("group").is_none() && patched["frontmatter"].get("media_category").is_none());
    }

    /// Deterministic concept-axis embedder: each concept lights up one axis.
    struct AxisEmbedder;

    const AXES: &[&[&str]] = &[&["hook", "retention", "cold open"], &["pricing", "billing"], &["sourdough", "bread"]];

    #[async_trait::async_trait]
    impl engram_index::Embedder for AxisEmbedder {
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

    /// Wait until `check` returns `Some`, polling the live daemon (5s budget).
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
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    #[tokio::test]
    async fn live_daemon_auto_links_and_serves_the_brain_graph() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let state = test_state(paths.root.clone(), None);
        assert!(state.semantic.set(Arc::new(SemanticEngine::new(Arc::new(AxisEmbedder)))).is_ok());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = build_app(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let http = reqwest::Client::new();
        let get = |path: String| {
            let (http, base) = (http.clone(), base.clone());
            async move {
                let resp = http.get(format!("{base}{path}")).send().await.unwrap();
                (resp.status().as_u16(), resp.json::<serde_json::Value>().await.unwrap_or_default())
            }
        };
        let post = |path: String, body: serde_json::Value| {
            let (http, base) = (http.clone(), base.clone());
            async move {
                let resp = http.post(format!("{base}{path}")).json(&body).send().await.unwrap();
                (resp.status().as_u16(), resp.json::<serde_json::Value>().await.unwrap_or_default())
            }
        };
        let mcp = |id: u64, tool: &'static str, args: serde_json::Value| {
            async move {
                let (st, resp) = post(
                    "/mcp".into(),
                    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": tool, "arguments": args}}),
                )
                .await;
                assert_eq!(st, 200);
                assert!(resp["result"]["isError"].is_null(), "{resp}");
                serde_json::from_str::<serde_json::Value>(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
            }
        };
        let embedded = |n: u64| {
            async move { (get("/api/status".into()).await.1["embedded_count"].as_u64() == Some(n)).then_some(()) }
        };

        let (st, a) = post("/api/capture".into(), serde_json::json!({
            "content": "Cold open hook with a retention spike", "intent": "hook reference",
            "space": "video-editing", "group": "storytelling/hooks", "media_category": "tweet", "skip_enrich": true
        })).await;
        assert_eq!(st, 200, "{a}");
        let a = a["frontmatter"]["id"].as_str().unwrap().to_string();
        eventually("first capture embedded", || embedded(1)).await;
        // A is embedded inside its Decisions pass; let that pass finish so it cannot see B as a
        // neighbor and link to it.
        eventually("first decisions pass", || {
            let idle = state.decision_slots.available_permits() == MAX_BACKGROUND_DECISIONS;
            async move { idle.then_some(()) }
        })
        .await;

        let (mut events, _) = state.events.subscribe_with_revision();
        let (_, b) = post("/api/capture".into(), serde_json::json!({
            "content": "Onboarding checklist that opens with a hook for retention", "intent": "activation",
            "space": "building", "skip_enrich": true
        })).await;
        let b = b["frontmatter"]["id"].as_str().unwrap().to_string();
        let (_, c) = post("/api/capture".into(), serde_json::json!({
            "content": "Sourdough bread starter schedule", "intent": "weekend", "space": "personal", "skip_enrich": true
        })).await;
        let c = c["frontmatter"]["id"].as_str().unwrap().to_string();

        // Tier 1: once B is embedded it gets an auto link to A in another area, on disk too.
        let links = eventually("auto link on B", || {
            let b = b.clone();
            async move {
                let (_, item) = get(format!("/api/captures/{b}")).await;
                item["frontmatter"]["links"].as_array().filter(|l| !l.is_empty()).cloned()
            }
        })
        .await;
        assert_eq!(links.len(), 1, "{links:?}");
        assert_eq!(links[0]["target"], a.as_str());
        assert_eq!(links[0]["source"], "auto");
        assert_eq!(links[0]["reason"], "similar idea in video-editing");
        assert!(links[0]["weight"].as_f64().unwrap() > 0.9);
        let on_disk = engram_core::read_capture_by_id(&paths, &b).unwrap().unwrap();
        assert_eq!(on_disk.frontmatter.links[0].source, LinkSource::Auto);
        eventually("capture_updated for the auto link", || {
            let found = std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| e.kind == DaemonEventKind::CaptureUpdated && e.id.as_deref() == Some(b.as_str()));
            async move { found.then_some(()) }
        })
        .await;
        eventually("all captures embedded", || embedded(3)).await;
        // The unrelated capture got no links; the link write did not re-embed B.
        let (_, item) = get(format!("/api/captures/{c}")).await;
        assert!(item["frontmatter"].get("links").is_none(), "{item}");
        assert!(BrainIndex::open(&paths.index_db).unwrap().embedding_job(&b, "test-axes").unwrap().is_none());

        // Brain → area → group.
        let (st, g) = get("/api/brain/graph?root=brain".into()).await;
        assert_eq!(st, 200, "{g}");
        assert_eq!((g["total_captures"].as_u64(), g["total_links"].as_u64()), (Some(3), Some(1)));
        assert!(g["edges"].as_array().unwrap().iter().any(|e| e["source"] == "space:building" && e["target"] == "space:video-editing" && e["cross_area"] == true));
        assert!(g["edges"].as_array().unwrap().iter().any(|e| e["source"] == b.as_str() && e["target"] == a.as_str() && e["link_source"] == "auto"));
        let (_, g) = get("/api/brain/graph?root=space:video-editing".into()).await;
        assert_eq!(g["nodes"][0]["id"], "group:video-editing/storytelling");
        assert_eq!(g["nodes"][0]["has_children"], true);
        assert_eq!(g["cross_area_anchors"][0]["space"], "building");
        let (_, g) = get("/api/brain/graph?root=group:video-editing/storytelling/hooks".into()).await;
        assert_eq!(g["nodes"][0]["id"], a.as_str());
        assert_eq!(g["breadcrumbs"][3]["label"], "Hooks");
        assert_eq!(g["cross_area_anchors"][0]["edge_count"], 1);

        // Related: the auto link is explicit and semantic; the bread capture is not related.
        let (_, rel) = get(format!("/api/captures/{a}/related?limit=5")).await;
        let rel = rel.as_array().unwrap();
        assert_eq!(rel.len(), 1, "{rel:?}");
        assert_eq!(rel[0]["hit"]["id"], b.as_str());
        assert!(rel[0]["similarity"].as_f64().unwrap() > 0.9);
        assert_eq!(rel[0]["explicit_link"]["source"], "auto");

        // A user link outranks it; deleting it works over HTTP.
        let (st, item) = post(format!("/api/captures/{a}/links"), serde_json::json!({"target": c, "reason": "weekend hook"})).await;
        assert_eq!(st, 200, "{item}");
        let (_, rel) = get(format!("/api/captures/{a}/related")).await;
        assert_eq!(rel[0]["hit"]["id"], c.as_str());
        let resp = http.delete(format!("{base}/api/captures/{a}/links/{c}")).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        let resp = http.delete(format!("{base}/api/captures/{a}/links/{c}")).send().await.unwrap();
        assert_eq!(resp.status().as_u16(), 404);

        // MCP over the daemon's /mcp endpoint.
        let got = mcp(1, "brain_get", serde_json::json!({"id": a})).await;
        assert_eq!(got["activity"]["agent_reads"], 1);
        assert_eq!(got["links"][0]["target"], b.as_str());
        let linked = mcp(2, "brain_link", serde_json::json!({"source_id": c, "target": "building", "target_kind": "space", "reason": "bread for the team"})).await;
        assert_eq!(linked["link"]["source"], "agent");
        let related = mcp(3, "brain_related", serde_json::json!({"id": b})).await;
        assert_eq!(related["semantic"], true);
        assert_eq!(related["results"][0]["id"], a.as_str());
        let graph = mcp(4, "brain_graph", serde_json::json!({"root": "brain"})).await;
        assert_eq!(graph["total_links"], 2);
        let (_, acc) = post(format!("/api/captures/{a}/access"), serde_json::json!({})).await;
        assert_eq!((acc["access_count"].as_u64(), acc["agent_reads"].as_u64()), (Some(2), Some(1)));
        let (_, g) = get("/api/brain/graph".into()).await;
        let node_a = g["nodes"].as_array().unwrap().iter().find(|n| n["id"] == a.as_str()).unwrap().clone();
        let node_c = g["nodes"].as_array().unwrap().iter().find(|n| n["id"] == c.as_str()).unwrap().clone();
        assert_eq!(node_a["agent_reads"], 1);
        assert!(node_a["maturity"].as_f64().unwrap() > node_c["maturity"].as_f64().unwrap());

        server.abort();
    }

    type SeenDecisions = Arc<std::sync::Mutex<Vec<(HeaderMap, serde_json::Value)>>>;

    /// Mock Gemini Decisions endpoint that gates screenshot decisions on a `watch` flag,
    /// files everything under `reading/storytelling`, calls images UI designs, and links to
    /// Instagram Content and to every neighbor capture it is asked about.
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
                if is_shot
                    && let Some(mut rx) = gate
                {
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
                for id in body["questions"].as_object().map(|q| q.keys().cloned().collect::<Vec<_>>()).unwrap_or_default() {
                    if id == "image_category" {
                        answers[id.as_str()] = serde_json::json!({ "choice": "ui-design", "confidence": 0.9 });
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
        let mut cfg = init_vault(tmp.path(), vec![]).unwrap();
        cfg.spaces.push(SpaceDef {
            slug: "instagram-content".into(),
            name: "Instagram Content".into(),
            description: "Reels, carousels and captions for the Instagram page.".into(),
        });
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        save_config(&paths, &cfg).unwrap();
        let (shot_gate_tx, shot_gate_rx) = tokio::sync::watch::channel(false);
        let (endpoint, seen) = spawn_mock_decisions(Some(shot_gate_rx)).await;
        let thresholds = engram_index::DecisionThresholds::from_config(&cfg.decisions);
        let gemini = engram_index::GeminiDecisionsEngine::new(&endpoint, "gemini-decision-1", Some("test-key".into()), thresholds).unwrap();
        let engine = engram_index::FallbackDecisionEngine::new(Arc::new(gemini), LocalDecisionsEngine::new(thresholds));
        let state = DaemonState::new(paths.root.clone(), None).with_decisions(Arc::new(engine));
        assert!(state.semantic.set(Arc::new(SemanticEngine::new(Arc::new(AxisEmbedder)))).is_ok());
        let app = build_app(state.clone());
        let (_, status) = send_json(&app, "GET", "/api/status", None).await;
        assert_eq!(status["decisions_provider"], "gemini-decisions");

        // An article the user filed: Decisions keeps its space and links it to Instagram Content.
        let (st, article) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Storytelling article: the cold open hook that keeps readers going",
            "intent": "storytelling reference", "space": "reading", "group": "storytelling", "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{article}");
        let article_id = article["frontmatter"]["id"].as_str().unwrap().to_string();
        let article = eventually("article linked to Instagram Content", || {
            let found = read_capture_by_id(&paths, &article_id).unwrap().filter(|i| !i.frontmatter.links.is_empty());
            async move { found }
        })
        .await;
        assert_eq!(article.frontmatter.space, "reading");
        assert_eq!(article.frontmatter.links[0].target, "instagram-content");
        assert_eq!(article.frontmatter.links[0].target_kind, LinkTargetKind::Space);

        // A screenshot saves immediately in the inbox even while the Decisions server is blocked.
        let (mut events, _) = state.events.subscribe_with_revision();
        let (st, shot) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Screenshot", "intent": "hook layout",
            "attachment_base64": "iVBORw0KGgo=", "attachment_ext": "png", "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{shot}");
        assert_eq!(shot["frontmatter"]["space"], "inbox");
        assert!(shot["frontmatter"].get("media_category").is_none());
        let shot_id = shot["frontmatter"]["id"].as_str().unwrap().to_string();

        // Release the mock Decisions server now that save has already returned.
        shot_gate_tx.send(true).unwrap();

        let item = eventually("screenshot routed by Decisions", || {
            let found = read_capture_by_id(&paths, &shot_id)
                .unwrap()
                .filter(|i| i.frontmatter.media_category.is_some() && i.frontmatter.links.len() >= 2);
            async move { found }
        })
        .await;
        let fm = &item.frontmatter;
        assert_eq!((fm.space.as_str(), fm.group.as_deref(), fm.media_category.as_deref()), ("reading", Some("storytelling"), Some("ui-design")));
        assert!(fm.tags.contains(&"inspiration".to_string()), "{:?}", fm.tags);
        let space_link = fm.links.iter().find(|l| l.target_kind == LinkTargetKind::Space).expect("space link");
        assert_eq!((space_link.target.as_str(), space_link.reason.as_deref()), ("instagram-content", Some("Connected to Instagram Content")));
        let cap_link = fm.links.iter().find(|l| l.target_kind == LinkTargetKind::Capture).expect("capture link");
        assert_eq!(cap_link.target, article_id);
        assert!(cap_link.reason.as_deref().unwrap().starts_with("Related to "), "{cap_link:?}");
        assert!(fm.links.iter().all(|l| l.source == LinkSource::Auto));
        eventually("capture_updated for the screenshot", || {
            let found = std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| e.kind == DaemonEventKind::CaptureUpdated && e.id.as_deref() == Some(shot_id.as_str()));
            async move { found.then_some(()) }
        })
        .await;

        // The image went inline, the key went in the header.
        let requests = seen.lock().unwrap().clone();
        let (headers, body) = requests
            .iter()
            .find(|(_, b)| b["questions"].get("image_category").is_some())
            .expect("screenshot request");
        assert_eq!(headers.get("x-goog-api-key").unwrap(), "test-key");
        assert_eq!(body["model"], "gemini-decision-1");
        assert_eq!(body["input"][1]["inline_data"]["mime_type"], "image/png");
        assert!(body["questions"].get(format!("connect_cap:{article_id}").as_str()).is_some());

        // The brain graph shows both new edges.
        let (_, g) = send_json(&app, "GET", "/api/brain/graph?root=brain", None).await;
        let edges = g["edges"].as_array().unwrap();
        assert!(edges.iter().any(|e| e["source"] == shot_id.as_str() && e["target"] == "space:instagram-content"), "{g}");
        assert!(edges.iter().any(|e| e["source"] == shot_id.as_str() && e["target"] == article_id.as_str()), "{g}");

        // Newly merged OCR text sets off another pass; a no-op repeat does not.
        let before = seen.lock().unwrap().len();
        let ocr = serde_json::json!({ "ocr_text": "Sign in  Continue  Settings" });
        send_json(&app, "PATCH", &format!("/api/captures/{shot_id}"), Some(ocr.clone())).await;
        eventually("decisions after OCR", || {
            let n = seen.lock().unwrap().len();
            async move { (n > before).then_some(()) }
        })
        .await;
        let last = seen.lock().unwrap().last().unwrap().1.clone();
        assert!(last["input"][0]["text"].as_str().unwrap().contains("Sign in"), "{last}");
        let before = seen.lock().unwrap().len();
        send_json(&app, "PATCH", &format!("/api/captures/{shot_id}"), Some(ocr)).await;

        // On demand, by id prefix.
        let (st, again) = send_json(&app, "POST", &format!("/api/captures/{}/analyze", &shot_id[..20]), None).await;
        assert_eq!(st, StatusCode::OK, "{again}");
        assert_eq!(again["frontmatter"]["id"], shot_id.as_str());
        assert_eq!(seen.lock().unwrap().len(), before + 1, "only the analyze call reached the API");
        let (st, _) = send_json(&app, "POST", "/api/captures/NOPE/analyze", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // User PATCH back to `inbox` pins `confidence = 1.0`, so Decisions never moves it out.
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
        let (st, reanalyzed) = send_json(&app, "POST", &format!("/api/captures/{shot_id}/analyze"), None).await;
        assert_eq!(st, StatusCode::OK, "{reanalyzed}");
        assert_eq!(reanalyzed["frontmatter"]["space"], "inbox", "explicit PATCH to inbox must not be overwritten");
    }

    #[test]
    fn connect_all_only_touches_installed_apps() {
        let home = TempDir::new().unwrap();
        std::fs::create_dir_all(home.path().join("Library/Application Support/Claude")).unwrap();
        let results = connect_harnesses(home.path(), "all", "/bin/engram", "/vault");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].harness, HarnessId::ClaudeDesktop);
        assert!(home.path().join("Library/Application Support/Claude/claude_desktop_config.json").exists());

        let one = connect_harnesses(home.path(), "cursor", "/bin/engram", "/vault");
        assert!(one[0].error.is_none());
        assert!(home.path().join(".cursor/mcp.json").exists());
        assert!(safe_attachment_name("01ABC.png"));
        assert!(!safe_attachment_name("../x.png"));
        assert!(!safe_attachment_name("a/b.png"));
    }
    // ------------------------------------------------------------------------
    // Agent bridge, handoff and sync onboarding
    // ------------------------------------------------------------------------

    /// Write an executable via `cp`, so no write handle of ours can leak into a concurrently
    /// forked child (which would make exec fail with ETXTBSY).
    fn write_exec(dir: &std::path::Path, name: &str, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let src = dir.join(format!(".{name}.src"));
        std::fs::write(&src, body).unwrap();
        let dst = dir.join(name);
        let _ = std::fs::remove_file(&dst);
        assert!(std::process::Command::new("/bin/cp").arg(&src).arg(&dst).status().unwrap().success());
        std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A `claude` CLI signed in while `<state>/logged_in` exists. `-p` saves the prompt and
    /// answers in stream-json.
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

    /// A vault whose agent bridge only sees harnesses in `bin`. `[agent_bridge]` is written to
    /// `engram.toml` because handlers reload it.
    fn bridge_app(bin: &std::path::Path, t3_url: Option<String>) -> (TempDir, Router, VaultPaths, DaemonState) {
        let tmp = TempDir::new().unwrap();
        let mut cfg = init_vault(tmp.path(), vec![]).unwrap();
        cfg.agent_bridge = engram_protocol::AgentBridgeConfig {
            t3_code_mcp_url: t3_url,
            probe_timeout_secs: 15,
            ask_timeout_secs: 30,
            ..Default::default()
        };
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        save_config(&paths, &cfg).unwrap();
        let mut opts = BridgeOptions::new(cfg.agent_bridge.clone(), &paths.root);
        opts.search_dirs = Some(vec![bin.to_path_buf()]);
        let state = test_state(paths.root.clone(), None).with_agent_bridge(Arc::new(AgentBridge::new(opts)));
        (tmp, build_app(state.clone()), paths, state)
    }

    fn harness<'a>(all: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
        all.as_array().unwrap().iter().find(|h| h["id"] == id).unwrap()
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

    /// `(event, data)` frames of an Ask stream, up to and including `done` or `error`.
    async fn read_ask_stream(app: &Router, body: serde_json::Value) -> Vec<(String, serde_json::Value)> {
        let req = HttpRequest::builder()
            .method("POST")
            .uri("/api/ask")
            .header("host", "127.0.0.1:47821")
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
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
                let field = |name: &str| frame.lines().find_map(|l| l.strip_prefix(name)).map(str::to_string);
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
        let pricing = save(serde_json::json!({"content": "Pricing grid with three tiers", "intent": "pricing", "space": "building", "skip_enrich": true})).await;
        let hook = save(serde_json::json!({
            "content": "Cold open hook: start on motion", "intent": "hooks", "space": "video-editing", "skip_enrich": true,
            "links": [{"target": pricing, "reason": "same pattern"}]
        }))
        .await;

        let events = read_ask_stream(&app, serde_json::json!({"query": "cold open hook"})).await;
        let kinds: Vec<&str> = events.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, ["sources", "delta", "delta", "done"], "{events:?}");
        let sources = &events[0].1;
        assert_eq!(sources["type"], "sources");
        assert_eq!((sources["harness"].as_str(), sources["protocol"].as_str()), (Some("claude"), Some("claude_cli")));
        let ids: Vec<&str> = sources["hits"].as_array().unwrap().iter().map(|h| h["id"].as_str().unwrap()).collect();
        assert_eq!(ids, [hook.as_str(), pricing.as_str()], "search hit first, then its 1-hop linked neighbor");
        let text: String = events.iter().filter(|(k, _)| k == "delta").map(|(_, v)| v["text"].as_str().unwrap()).collect();
        assert_eq!(text, "Open on \n\nmotion [1].");
        assert_eq!(events[3].1["full_text"], text.as_str());
        assert_eq!(events[3].1["harness"], "claude");
        let prompt = std::fs::read_to_string(bin.path().join("prompt.txt")).unwrap();
        assert!(prompt.contains("Question: cold open hook") && prompt.contains(&hook) && prompt.contains(&pricing));

        // Explicit captures (by prefix) replace the search; links still pull in neighbors.
        let events = read_ask_stream(&app, serde_json::json!({"query": "summarize", "capture_ids": [&pricing[..12], pricing]})).await;
        let ids: Vec<&str> = events[0].1["hits"].as_array().unwrap().iter().map(|h| h["id"].as_str().unwrap()).collect();
        assert_eq!(ids, [pricing.as_str(), hook.as_str()], "deduplicated, incoming link included");

        let (st, _) = send_json(&app, "POST", "/api/ask", Some(serde_json::json!({"query": "   "}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, err) = send_json(&app, "POST", "/api/ask", Some(serde_json::json!({"query": "q", "harness": "nope"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{err}");
        let (st, _) = send_json(&app, "POST", "/api/ask", Some(serde_json::json!({"query": "q", "harness": "codex"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "codex is not installed");
        let (st, _) = send_json(&app, "POST", "/api/ask", Some(serde_json::json!({"query": "q", "capture_ids": ["NOPE"]}))).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[derive(Clone, Default)]
    struct T3Calls(Arc<std::sync::Mutex<Vec<serde_json::Value>>>);

    /// A T3 Code MCP endpoint whose `t3_thread_create` always returns thread `thr_1`.
    async fn spawn_t3_mock() -> (String, T3Calls) {
        async fn mcp(State(calls): State<T3Calls>, Json(req): Json<serde_json::Value>) -> Response {
            let result = match req["method"].as_str().unwrap_or("") {
                "initialize" => serde_json::json!({"protocolVersion": "2024-11-05", "serverInfo": {"name": "t3", "version": "1.0"}}),
                "tools/list" => serde_json::json!({"tools": [{"name": "t3_thread_create", "inputSchema": {"properties": {"title": {}, "prompt": {}, "projectId": {}}}}]}),
                "tools/call" => {
                    calls.0.lock().unwrap().push(req["params"].clone());
                    serde_json::json!({"structuredContent": {"threadId": "thr_1", "threadUrl": "t3code://thread/thr_1"}})
                }
                _ => return StatusCode::ACCEPTED.into_response(),
            };
            Json(serde_json::json!({"jsonrpc": "2.0", "id": req["id"], "result": result})).into_response()
        }
        let calls = T3Calls::default();
        let app = Router::new().route("/mcp", post(mcp)).with_state(calls.clone());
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
            let (code, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({"content": content, "intent": "research", "skip_enrich": true}))).await;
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
            let ev = tokio::time::timeout(Duration::from_secs(5), events.recv()).await.unwrap().unwrap();
            assert_eq!((ev.kind, ev.id.as_deref()), (DaemonEventKind::CaptureUpdated, Some(id.as_str())));
            let (_, item) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
            let handoffs = item["frontmatter"]["handoffs"].as_array().unwrap();
            assert_eq!(handoffs.len(), 1);
            assert_eq!((handoffs[0]["harness"].as_str(), handoffs[0]["thread_id"].as_str()), (Some("t3-code"), Some("thr_1")));
            let markdown = std::fs::read_to_string(paths.root.join(item["rel_path"].as_str().unwrap())).unwrap();
            assert!(markdown.contains("handoffs:") && markdown.contains("thr_1"));
            let indexed = BrainIndex::open(&paths.index_db).unwrap().handoffs(id).unwrap();
            assert_eq!(indexed.len(), 1);
            assert_eq!(indexed[0].thread_url.as_deref(), Some("t3code://thread/thr_1"));
        }

        // Handing off to the same thread again records nothing new.
        let (_, again) = send_json(&app, "POST", "/api/handoff", Some(body)).await;
        assert_eq!(again["handoffs_recorded"], 0);
        assert_eq!(BrainIndex::open(&paths.index_db).unwrap().handoffs(&ids[0]).unwrap().len(), 1);

        let bad = [
            (serde_json::json!({"capture_ids": [], "instruction": "x"}), StatusCode::BAD_REQUEST),
            (serde_json::json!({"capture_ids": [ids[0]], "instruction": "  "}), StatusCode::BAD_REQUEST),
            (serde_json::json!({"capture_ids": ["NOPE"], "instruction": "x"}), StatusCode::NOT_FOUND),
            (serde_json::json!({"capture_ids": [ids[0]], "instruction": "x", "harness": "claude"}), StatusCode::BAD_REQUEST),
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
        let state = engram_server::build_state_from_env(dir.path().to_path_buf(), base.clone()).await.unwrap();
        let router = engram_server::build_router(state);
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (dir, base)
    }

    #[tokio::test]
    async fn sync_register_unlocks_the_key_and_runs_a_first_sync() {
        let (_server_dir, base) = spawn_sync_server().await;
        let (_tmp, paths) = {
            let tmp = TempDir::new().unwrap();
            let cfg = init_vault(tmp.path(), vec![]).unwrap();
            (tmp, VaultPaths::from_root(&cfg.vault_dir))
        };
        let state = test_state(paths.root.clone(), None);
        let app = build_app(state.clone());
        let (_, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({"content": "Synced from the app", "intent": "sync", "skip_enrich": true}))).await;
        let rel_path = item["rel_path"].as_str().unwrap().to_string();

        let passphrase = "correct horse battery staple";
        let (code, bytes, _) = send(&app, "POST", "/api/sync/register", Some(serde_json::json!({"server_url": format!("{base}/"), "passphrase": passphrase}))).await;
        let raw = String::from_utf8(bytes).unwrap();
        assert_eq!(code, StatusCode::OK, "{raw}");
        let resp: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let cfg = engram_core::load_config(&paths).unwrap();
        assert_eq!(resp["synced"], true);
        assert!(resp["warning"].is_null());
        assert_eq!(resp["server_url"], base.as_str());
        assert_eq!(resp["device_id"], cfg.device_id.as_str());
        assert_eq!(resp["vault_id"], cfg.sync.vault_id.as_deref().unwrap());
        assert!(resp["latest_rev"].is_i64(), "pushes do not advance the pull cursor, so 0 is fine");
        let token = cfg.sync.auth_token.clone().unwrap();
        assert!(!raw.contains(passphrase) && !raw.contains(&token), "no secrets in the response");
        assert!(!std::fs::read_to_string(&paths.config_file).unwrap().contains(passphrase));
        assert!(state.vault_key.lock().await.is_some(), "key unlocked in memory");
        let (_, status) = send_json(&app, "GET", "/api/status", None).await;
        assert_eq!(status["sync"]["pending_changes"], 0, "{status}");

        // A second device with the same passphrase decrypts what the first sync pushed.
        let other = TempDir::new().unwrap();
        let mut cfg_b = init_vault(other.path(), vec![]).unwrap();
        let paths_b = VaultPaths::from_root(other.path());
        let engine_b = SyncEngine::new(paths_b.clone()).with_secret_store(SecretStore::Disabled);
        let reg_b = engine_b.register_device(&mut cfg_b, &base, cfg.sync.vault_id.clone()).await.unwrap();
        let key_b = VaultKey::derive_from_passphrase(passphrase, &reg_b.key_salt_b64).unwrap();
        engine_b.sync_once(&cfg_b, &key_b).await.unwrap();
        assert!(std::fs::read_to_string(paths_b.root.join(&rel_path)).unwrap().contains("Synced from the app"));

        for (body, needle) in [
            (serde_json::json!({"server_url": "file:///etc/passwd", "passphrase": "p"}), "http or https"),
            (serde_json::json!({"server_url": "http://user:hunter2@127.0.0.1:1/", "passphrase": "p"}), "credentials"),
            (serde_json::json!({"server_url": base, "passphrase": "   "}), "passphrase is required"),
        ] {
            let (code, err) = send_json(&app, "POST", "/api/sync/register", Some(body)).await;
            assert_eq!(code, StatusCode::BAD_REQUEST);
            let msg = err["error"].as_str().unwrap();
            assert!(msg.contains(needle) && !msg.contains("hunter2"), "{msg}");
        }
    }

    #[tokio::test]
    async fn sync_register_reports_a_failed_first_sync_as_a_warning() {
        async fn register(Json(req): Json<engram_protocol::RegisterDeviceRequest>) -> Json<engram_protocol::RegisterDeviceResponse> {
            Json(engram_protocol::RegisterDeviceResponse {
                auth_token: "tok-should-not-leak".into(),
                vault_id: req.vault_id,
                key_salt_b64: req.key_salt_b64,
                latest_rev: 7,
            })
        }
        let app = Router::new()
            .route("/v1/devices/register", post(register))
            .route("/v1/sync/changes", get(|| async { StatusCode::SERVICE_UNAVAILABLE }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let (_tmp, daemon, _paths) = test_app();
        let (code, bytes, _) = send(&daemon, "POST", "/api/sync/register", Some(serde_json::json!({"server_url": base, "vault_id": "v1", "passphrase": "pw-should-not-leak"}))).await;
        let raw = String::from_utf8(bytes).unwrap();
        assert_eq!(code, StatusCode::OK, "{raw}");
        let resp: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(resp["synced"], false);
        assert_eq!(resp["vault_id"], "v1");
        assert_eq!(resp["latest_rev"], 7);
        assert!(resp["warning"].as_str().unwrap().contains("first sync failed"));
        assert!(!raw.contains("tok-should-not-leak") && !raw.contains("pw-should-not-leak"));
    }

    #[tokio::test]
    async fn capture_accepts_large_base64_bodies_while_other_routes_keep_the_default_cap() {
        let (_tmp, app, _paths) = test_app();
        // ~2.7 MiB of PNG-looking bytes is ~3.6 MiB of base64, past axum's 2 MiB default.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.resize(2_800_000, 0);
        let b64 = {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD.encode(&png)
        };
        assert!(b64.len() > 2_621_440 + 1_000_000);
        let (st, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Big screenshot", "intent": "large attachment",
            "attachment_base64": b64, "attachment_ext": "png", "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        assert_eq!(item["frontmatter"]["type"], "screenshot");

        // The raised cap is scoped to /api/capture.
        let (st, _) = send_json(&app, "POST", "/api/classify/preview", Some(serde_json::json!({
            "content": "x".repeat(3 * 1024 * 1024), "intent": ""
        }))).await;
        assert_eq!(st, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn unregister_mcp_removes_engram_only_and_rejects_unknown_harnesses() {
        let (_tmp, app, _paths, state) = test_app_with_state();
        let home = state.harness_home.clone().unwrap();
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        std::fs::write(home.join(".cursor/mcp.json"), r#"{"mcpServers":{"github":{"command":"gh-mcp"}}}"#).unwrap();

        let (st, reg) = send_json(&app, "POST", "/api/harnesses/register-mcp", Some(serde_json::json!({"harness": "cursor"}))).await;
        assert_eq!(st, StatusCode::OK, "{reg}");
        let read = || -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap()).unwrap()
        };
        assert!(read()["mcpServers"]["engram"].is_object());

        let (st, out) = send_json(&app, "POST", "/api/harnesses/unregister-mcp", Some(serde_json::json!({"harness": "cursor"}))).await;
        assert_eq!(st, StatusCode::OK, "{out}");
        assert_eq!((out["unregistered"].as_str(), out["removed"].as_bool()), (Some("cursor"), Some(true)));
        assert!(read()["mcpServers"].get("engram").is_none());
        assert_eq!(read()["mcpServers"]["github"]["command"], "gh-mcp");

        let (st, again) = send_json(&app, "POST", "/api/harnesses/unregister-mcp", Some(serde_json::json!({"harness": "cursor"}))).await;
        assert_eq!((st, again["removed"].as_bool()), (StatusCode::OK, Some(false)));
        for bad in ["nope", "all", ""] {
            let (st, err) = send_json(&app, "POST", "/api/harnesses/unregister-mcp", Some(serde_json::json!({"harness": bad}))).await;
            assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}: {err}");
            assert!(err["error"].as_str().unwrap().contains("unknown harness"));
        }
    }

    #[tokio::test]
    async fn mcp_http_brain_get_emits_agent_read_and_shows_in_activity() {
        let (_tmp, app, _paths, _state) = test_app_with_state();
        let (st, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Cold open hook list", "intent": "hooks", "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

        let events = HttpRequest::get("/api/events").header("host", "127.0.0.1:47821").body(Body::empty()).unwrap();
        let mut body = app.clone().oneshot(events).await.unwrap().into_body().into_data_stream();
        assert_eq!(read_sse_events(&mut body, 1).await[0].0, "connected");

        let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "brain_get", "arguments": {"id": id}}});
        let (st, reply) = send_json(&app, "POST", "/mcp?agent=claude-code", Some(call)).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        assert!(reply["result"]["isError"].as_bool() != Some(true), "{reply}");

        let got = read_sse_events(&mut body, 1).await.remove(0);
        assert_eq!(got.0, "agent_read");
        assert_eq!((got.1.id.as_deref(), got.1.agent.as_deref()), (Some(id.as_str()), Some("claude-code")));
        assert_eq!(serde_json::to_value(&got.1).unwrap()["kind"], "agent_read");

        // A failed read emits nothing; the next SSE frame is the capture_updated we trigger next.
        let missing = serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": "brain_get", "arguments": {"id": "NOPE"}}});
        send_json(&app, "POST", "/mcp", Some(missing)).await;
        let (st, _) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(serde_json::json!({"pinned": true}))).await;
        assert_eq!(st, StatusCode::OK);
        let next = read_sse_events(&mut body, 1).await.remove(0);
        assert_eq!(next.0, "capture_updated", "failed brain_get must not emit agent_read before next event");
        let (st, _) = send_json(&app, "POST", &format!("/api/captures/{id}/access"), None).await;
        assert_eq!(st, StatusCode::OK);

        let (st, rows) = send_json(&app, "GET", &format!("/api/activity?capture_id={}", &id[..id.len() - 2]), None).await;
        assert_eq!(st, StatusCode::OK, "{rows}");
        assert_eq!(rows[0]["capture_id"], id.as_str());
        assert_eq!((rows[0]["access_count"].as_u64(), rows[0]["agent_reads"].as_u64()), (Some(2), Some(1)));
        assert_eq!(rows[0]["last_agent"], "claude-code");
        assert_eq!(rows[0]["agent_counts"], serde_json::json!({"claude-code": 1}));
        let (_, by_agent) = send_json(&app, "GET", "/api/activity?agent=claude-code&limit=5", None).await;
        assert_eq!(by_agent.as_array().unwrap().len(), 1);
        let (_, none) = send_json(&app, "GET", "/api/activity?agent=cursor", None).await;
        assert_eq!(none, serde_json::json!([]));
        let (st, _) = send_json(&app, "GET", "/api/activity?capture_id=ZZZZ", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        // Search hits carry the agent telemetry.
        let (_, hits) = send_json(&app, "GET", "/api/captures", None).await;
        let hit = hits.as_array().unwrap().iter().find(|h| h["id"] == id.as_str()).unwrap().clone();
        assert_eq!((hit["agent_reads"].as_u64(), hit["last_agent"].as_str()), (Some(1), Some("claude-code")));
    }

    #[tokio::test]
    async fn mcp_http_session_retains_client_info_across_requests() {
        let (_tmp, app, _paths, _state) = test_app_with_state();
        let (st, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Retention hooks note", "intent": "hooks", "skip_enrich": true
        }))).await;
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
                let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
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
        assert_ne!(codex_sid, claude_sid, "each client initialize gets its own session ID");

        let (st, _, reply) = post_mcp(Some(&codex_sid), get_call()).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        assert!(reply["result"]["isError"].as_bool() != Some(true), "{reply}");

        let (st, _, reply) = post_mcp(Some(&claude_sid), get_call()).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        assert!(reply["result"]["isError"].as_bool() != Some(true), "{reply}");

        let (st, rows) = send_json(&app, "GET", &format!("/api/activity?capture_id={id}"), None).await;
        assert_eq!(st, StatusCode::OK, "{rows}");
        assert_eq!(rows[0]["agent_reads"].as_u64(), Some(2));
        assert_eq!(rows[0]["last_agent"], "claude-code");
        assert_eq!(
            rows[0]["agent_counts"],
            serde_json::json!({ "claude-code": 1, "codex": 1 })
        );

        // Creating more than MAX_MCP_SESSIONS new sessions evicts only the oldest idle session
        // (codex), keeping the recently used claude-code session active and rejecting evicted IDs
        // with 404 so clients reinitialize instead of being misattributed to `mcp`.
        let (st, idle_sid, _) = post_mcp(None, init("cursor")).await;
        assert_eq!(st, StatusCode::OK);
        let idle_sid = idle_sid.expect("cursor Mcp-Session-Id");

        for i in 0..MAX_MCP_SESSIONS {
            if i % 64 == 0 {
                // Keep codex active while filling the table.
                let (st, _, _) = post_mcp(Some(&codex_sid), serde_json::json!({
                    "jsonrpc": "2.0", "id": 10 + i, "method": "tools/list", "params": {}
                })).await;
                assert_eq!(st, StatusCode::OK);
            }
            let (st, _, _) = post_mcp(None, init(&format!("client-{i}"))).await;
            assert_eq!(st, StatusCode::OK);
        }

        // Active codex session is preserved and still attributes reads to codex.
        let (st, _, reply) = post_mcp(Some(&codex_sid), get_call()).await;
        assert_eq!(st, StatusCode::OK, "{reply}");
        assert!(reply["result"]["isError"].as_bool() != Some(true), "{reply}");

        // Evicted idle cursor session gets 404 on POST, GET, and DELETE.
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
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::NOT_FOUND);
        let req = HttpRequest::builder()
            .method("DELETE")
            .uri("/mcp")
            .header("host", "127.0.0.1:47821")
            .header("Mcp-Session-Id", &idle_sid)
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::NOT_FOUND);

        // Active codex session succeeds on GET (refreshing LRU) and closes cleanly on DELETE.
        let req = HttpRequest::builder()
            .method("GET")
            .uri("/mcp")
            .header("host", "127.0.0.1:47821")
            .header("accept", "text/event-stream")
            .header("Mcp-Session-Id", &codex_sid)
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
        let req = HttpRequest::builder()
            .method("DELETE")
            .uri("/mcp")
            .header("host", "127.0.0.1:47821")
            .header("Mcp-Session-Id", &codex_sid)
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::NO_CONTENT);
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
        let mut body = app.clone().oneshot(events).await.unwrap().into_body().into_data_stream();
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
        assert!(reply["result"]["isError"].as_bool() != Some(true), "{reply}");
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
        assert!(reply["result"]["isError"].as_bool() != Some(true), "{reply}");
        assert_eq!(read_sse_events(&mut body, 1).await[0].0, "spaces_changed");
    }

    #[tokio::test]
    async fn spaces_notify_requires_loopback_peer_address() {
        let (_tmp, app, _paths, _state) = test_app_with_state();

        // Missing ConnectInfo fails closed even with localhost Host header.
        let req = HttpRequest::builder()
            .method("POST")
            .uri("/api/spaces/notify")
            .header("host", "127.0.0.1:47821")
            .body(Body::empty())
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);

        // Non-loopback peer fails closed even with spoofed Host header.
        let mut remote_req = HttpRequest::builder()
            .method("POST")
            .uri("/api/spaces/notify")
            .header("host", "127.0.0.1:47821")
            .body(Body::empty())
            .unwrap();
        remote_req
            .extensions_mut()
            .insert(axum::extract::ConnectInfo("203.0.113.5:54321".parse::<std::net::SocketAddr>().unwrap()));
        assert_eq!(app.clone().oneshot(remote_req).await.unwrap().status(), StatusCode::FORBIDDEN);

        // Loopback peer succeeds and emits spaces_changed.
        let events = HttpRequest::get("/api/events")
            .header("host", "127.0.0.1:47821")
            .body(Body::empty())
            .unwrap();
        let mut body = app.clone().oneshot(events).await.unwrap().into_body().into_data_stream();
        assert_eq!(read_sse_events(&mut body, 1).await[0].0, "connected");

        let mut local_req = HttpRequest::builder()
            .method("POST")
            .uri("/api/spaces/notify")
            .header("host", "127.0.0.1:47821")
            .body(Body::empty())
            .unwrap();
        local_req
            .extensions_mut()
            .insert(axum::extract::ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()));
        assert_eq!(app.clone().oneshot(local_req).await.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(read_sse_events(&mut body, 1).await[0].0, "spaces_changed");
    }

    #[tokio::test]
    async fn profile_http_and_mcp_emit_profile_changed_and_notify_requires_loopback() {
        let (_tmp, app, _paths, _state) = test_app_with_state();

        let (st, initial) = send_json(&app, "GET", "/api/profile", None).await;
        assert_eq!(st, StatusCode::OK, "{initial}");
        assert_eq!(initial["exists"], false);
        assert_eq!(initial["interview_prompt_version"], "v1");
        assert!(initial["harness_snippet"].as_str().unwrap().contains("brain_profile_get"));

        let events = HttpRequest::get("/api/events")
            .header("host", "127.0.0.1:47821")
            .body(Body::empty())
            .unwrap();
        let mut body = app.clone().oneshot(events).await.unwrap().into_body().into_data_stream();
        assert_eq!(read_sse_events(&mut body, 1).await[0].0, "connected");

        let (st, saved) = send_json(&app, "PUT", "/api/profile", Some(serde_json::json!({
            "content": "# About Me\n\n## Focus & Projects\n- Building Engram"
        }))).await;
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
        assert!(reply["result"]["isError"].as_bool() != Some(true), "{reply}");
        assert_eq!(read_sse_events(&mut body, 1).await[0].0, "profile_changed");

        // Remote peer rejected on /api/profile/notify even with localhost Host header.
        let mut remote_req = HttpRequest::builder()
            .method("POST")
            .uri("/api/profile/notify")
            .header("host", "127.0.0.1:47821")
            .body(Body::empty())
            .unwrap();
        remote_req
            .extensions_mut()
            .insert(axum::extract::ConnectInfo("203.0.113.9:54321".parse::<std::net::SocketAddr>().unwrap()));
        assert_eq!(app.clone().oneshot(remote_req).await.unwrap().status(), StatusCode::FORBIDDEN);

        let mut local_req = HttpRequest::builder()
            .method("POST")
            .uri("/api/profile/notify")
            .header("host", "127.0.0.1:47821")
            .body(Body::empty())
            .unwrap();
        local_req
            .extensions_mut()
            .insert(axum::extract::ConnectInfo("127.0.0.1:54321".parse::<std::net::SocketAddr>().unwrap()));
        assert_eq!(app.clone().oneshot(local_req).await.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(read_sse_events(&mut body, 1).await[0].0, "profile_changed");
    }
}
