mod agent_setup;
mod agents;
mod context;
mod focus;
mod remote;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use thatthing_core::{
    VaultPaths, default_vault_dir, init_vault, list_captures, load_or_init_config, lock_config,
    read_capture_by_id, save_config, scan_machine,
};
use thatthing_crypto::VaultKey;
use thatthing_daemon::{
    VaultStoreIndexSink, build_status, connect_harnesses, resolve_stdio_daemon_url, run_daemon,
};
use thatthing_index::{
    BrainIndex, CaptureFilter, ClassifyInput, LocalClassifier, ReindexReport, SemanticEngine,
    VaultStore, capture_with_enrichment, enrich_capture_by_id, update_capture,
};
use thatthing_mcp::McpServer;
use thatthing_protocol::{CaptureItem, CaptureRequest, CaptureType};
use thatthing_sync::SyncEngine;
use uuid::Uuid;

const CLI_EMBED_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Parser)]
#[command(
    name = "thing",
    bin_name = "thing",
    version,
    about = "That Thing saves and searches your personal library on this Mac. https://thatthing.app"
)]
struct Cli {
    /// Path to your That Thing vault folder (defaults to ~/ThatThing or $THATTHING_VAULT)
    #[arg(long, global = true, env = "THATTHING_VAULT")]
    vault: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize a That Thing vault folder
    Init,
    /// Scan installed AI harnesses (Claude Desktop, Claude Code, Cursor, Codex, Windsurf, OpenCode, Antigravity) for MCP connections
    Scan {
        #[arg(long)]
        json: bool,
    },
    /// Show vault, Brain, and sync status summary
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Connect the `thing mcp` server to one or all installed AI apps (alias: `connect`)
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
    Mcp {
        /// Agent permission profile from .thatthing/agent-policy.toml; `thing connect` sets this per app
        #[arg(long)]
        profile: Option<String>,
    },
    /// Set what each AI app may do through MCP and see what agents read
    Agents {
        #[command(subcommand)]
        command: agents::AgentsCommand,
    },
    /// Add or remove That Thing's rules in each AI app's global instructions file
    Rules {
        #[command(subcommand)]
        command: agent_setup::RulesCommand,
    },
    /// Add or remove the Claude Code hook that starts each session with your context
    Hook {
        #[command(subcommand)]
        command: agent_setup::HookCommand,
    },
    /// Print authorized project context (requires THING_CONTEXT_TOKEN and a named rule)
    Context(context::ContextArgs),
    /// Active cross-harness focus monitor, daily commitments, passes, hooks, and diagnostics
    Focus {
        #[command(subcommand)]
        command: focus::FocusCommand,
    },
    /// Fast fail-open turn hook handler called by Claude Code, Codex, and Antigravity
    #[command(hide = true)]
    FocusHook(focus::FocusHookArgs),
    /// Connect this machine (CLI, Focus hooks, Mac app) to a central remote vault host
    Remote {
        #[command(subcommand)]
        command: remote::RemoteCommand,
    },
    /// Print or generate a bearer token for securing the Streamable HTTP `/mcp` endpoint (e.g. for Grok Bot via tunnel)
    McpToken {
        #[arg(long)]
        rotate: bool,
    },
    /// Connect this device to a That Thing sync server
    Login {
        #[arg(long, default_value = "http://127.0.0.1:47890")]
        server: String,
        /// Existing vault ID to join from another device (omit to create a new vault)
        #[arg(long)]
        vault_id: Option<String>,
    },
    /// Run a one-shot E2EE pull/push sync cycle
    Sync {
        #[arg(long, env = "THATTHING_PASSPHRASE")]
        passphrase: String,
    },
    /// Run the local background daemon + HTTP API (used by the SwiftUI Mac app & Linux VPS background sync)
    Daemon {
        #[arg(long, default_value = "127.0.0.1:47821")]
        bind: String,
        #[arg(long, env = "THATTHING_PASSPHRASE")]
        passphrase: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "thing=info,thatthing_daemon=info,thatthing_mcp=warn".into()),
        )
        .init();

    let cli = Cli::parse();
    let vault_root = cli.vault.unwrap_or_else(default_vault_dir);

    match cli.command {
        Commands::Init => {
            let cfg = init_vault(&vault_root)?;
            println!("Initialized That Thing vault at {}", cfg.vault_dir);
            println!("  device_id: {}", cfg.device_id);
            println!("  spaces:    {}", cfg.spaces.len());
        }
        Commands::Scan { json } => {
            let report = scan_machine()?;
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
                lazy_reindex(&idx, &paths);
            }
            let sync = SyncEngine::new(paths);
            let status = build_status(&cfg, &idx, &sync);
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("That Thing v{}", status.version);
                println!("  Vault:    {}", status.vault_dir);
                println!("  Device:   {} ({})", status.device_name, status.device_id);
                println!(
                    "  Captures: {} ({} pinned)",
                    status.capture_count, status.pinned_count
                );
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
        Commands::RegisterMcp { harness } => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let home = dirs::home_dir().context("could not find home dir")?;
            let bin = std::env::current_exe()?.to_string_lossy().to_string();
            let results = connect_harnesses(&home, &harness, &bin, &paths.root.to_string_lossy());
            if results.is_empty() {
                println!(
                    "No supported AI apps detected. Install one (Claude Desktop, Cursor, …) or name it explicitly, e.g. `thing connect cursor`."
                );
            }
            for r in results {
                match (&r.file, &r.error) {
                    (Some(f), _) => println!("Connected That Thing to {} ({f})", r.display_name),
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
                    lazy_reindex(&idx, &paths);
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
            let semantic = engine
                .as_deref()
                .zip(vector.as_deref())
                .map(|(e, v)| e.semantic_query(v));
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
                lazy_reindex(&idx, &paths);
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
            let report = BrainIndex::open(&paths.index_db)?.reindex_from_vault(&paths)?;
            let n = report.indexed;
            println!("Reindexed {n} capture(s) into {}", paths.index_db.display());
            if !report.removed.is_empty() {
                println!(
                    "Removed {} capture(s) whose files are gone",
                    report.removed.len()
                );
            }
            print_reindex_warnings(&report);
            if let Some(engine) = load_semantic(&cfg).await {
                let model = engine.model_id();
                match engine.backfill(&paths.index_db).await {
                    Ok(written) => {
                        let total = BrainIndex::open(&paths.index_db)?.embedding_count(model)?;
                        println!(
                            "Embedded {written} capture(s) with {model} ({total}/{n} have embeddings)"
                        );
                    }
                    Err(e) => eprintln!("Embedding skipped: {e:#}"),
                }
            }
        }
        Commands::Enrich { reclassify } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            let cls = LocalClassifier::new(cfg.decisions.confidence_threshold);
            let mut updated = 0usize;
            for item in list_captures(&paths)? {
                if item.frontmatter.status == "archived" {
                    continue;
                }
                let Some(url) = item.frontmatter.source_url.clone() else {
                    continue;
                };
                let body_is_bare_url =
                    item.body.trim() == url.trim() || item.body.trim().len() < 120;
                let needs_enrich = body_is_bare_url || item.frontmatter.author.is_none();
                let needs_reclassify = reclassify
                    && item.frontmatter.space == "inbox"
                    && item.frontmatter.confidence < 1.0;
                if !needs_enrich && !needs_reclassify {
                    continue;
                }
                let id = item.frontmatter.id.clone();
                let mut changed = false;
                let mut current = item;
                if needs_enrich {
                    let before_len = current.body.len();
                    let before_author = current.frontmatter.author.clone();
                    if let Some(enriched) = enrich_capture_by_id(&paths, &cfg, &id).await? {
                        changed = enriched.body.len() != before_len
                            || enriched.frontmatter.author != before_author;
                        current = enriched;
                    } else {
                        continue;
                    }
                }
                if reclassify
                    && current.frontmatter.status != "archived"
                    && (current.frontmatter.space == "inbox" || changed)
                {
                    let mut reclassified = false;
                    if let Some(updated_item) = update_capture(&paths, &idx, &id, |live| {
                        if live.frontmatter.status == "archived" {
                            return Ok(false);
                        }
                        let res = cls.classify_sync(&ClassifyInput {
                            content: live.body.clone(),
                            intent: live.frontmatter.intent.clone(),
                            title: Some(live.frontmatter.title.clone()),
                            source_url: Some(url.clone()),
                            capture_type: live.frontmatter.capture_type.clone(),
                            spaces: cfg.spaces.clone(),
                        });
                        if live.frontmatter.space == "inbox"
                            && live.frontmatter.confidence < 1.0
                            && res.space != "inbox"
                        {
                            live.frontmatter.space = res.space;
                            live.frontmatter.confidence = res.confidence;
                            reclassified = true;
                        } else if live.frontmatter.confidence == 0.0 && res.confidence > 0.0 {
                            live.frontmatter.confidence = res.confidence;
                            reclassified = true;
                        }
                        for tag in res.tags {
                            if !live.frontmatter.tags.contains(&tag) {
                                live.frontmatter.tags.push(tag);
                                reclassified = true;
                            }
                        }
                        Ok(reclassified)
                    })? {
                        current = updated_item;
                        changed |= reclassified;
                    }
                }
                if changed {
                    updated += 1;
                    println!(
                        "Enriched [{}] -> space:`{}` author:{:?} ({} chars): {}",
                        current.frontmatter.capture_type.as_str(),
                        current.frontmatter.space,
                        current.frontmatter.author,
                        current.body.len(),
                        current.frontmatter.title
                    );
                }
            }
            println!("Enriched {updated} capture(s).");
        }
        Commands::Agents { command } => agents::run(&vault_root, command)?,
        Commands::Rules { command } => agent_setup::run_rules(command)?,
        Commands::Hook { command } => agent_setup::run_hook(&vault_root, command)?,
        Commands::Context(args) => context::run(&vault_root, args).await,
        Commands::Focus { command } => focus::run_focus(&vault_root, command).await?,
        Commands::FocusHook(args) => focus::run_focus_hook(&vault_root, args).await,
        Commands::Remote { command } => remote::run_remote(command).await?,
        Commands::Mcp { profile } => {
            let pending: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
            let http = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_millis(500))
                .timeout(Duration::from_secs(1))
                .build()
                .ok();
            let notify = |http: Option<reqwest::Client>,
                          vault: PathBuf,
                          pending: Arc<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
                          path: String,
                          body: Option<serde_json::Value>| {
                let (Some(http), Some(base)) = (http, resolve_stdio_daemon_url(&vault)) else {
                    return;
                };
                let url = format!("{base}{path}");
                let handle = tokio::spawn(async move {
                    let req = http.post(url);
                    let req = if let Some(b) = body {
                        req.json(&b)
                    } else {
                        req
                    };
                    let _ = req.send().await;
                });
                let mut list = pending.lock().unwrap_or_else(|p| p.into_inner());
                list.retain(|h| !h.is_finished());
                list.push(handle);
            };
            let (read_http, read_vault, read_pending) =
                (http.clone(), vault_root.clone(), pending.clone());
            let (space_http, space_vault, space_pending) =
                (http.clone(), vault_root.clone(), pending.clone());
            let (profile_http, profile_vault, profile_pending) =
                (http, vault_root.clone(), pending.clone());
            let mut server = McpServer::new(vault_root)
                .with_read_observer(Arc::new(move |capture_id, agent| {
                    notify(
                        read_http.clone(),
                        read_vault.clone(),
                        read_pending.clone(),
                        format!("/api/captures/{capture_id}/agent-read"),
                        Some(serde_json::json!({ "agent": agent })),
                    );
                }))
                .with_space_observer(Arc::new(move || {
                    notify(
                        space_http.clone(),
                        space_vault.clone(),
                        space_pending.clone(),
                        "/api/spaces/notify".into(),
                        None,
                    );
                }))
                .with_profile_observer(Arc::new(move || {
                    notify(
                        profile_http.clone(),
                        profile_vault.clone(),
                        profile_pending.clone(),
                        "/api/profile/notify".into(),
                        None,
                    );
                }));
            if let Some(profile) = profile {
                server = server.with_launch_profile(&profile)?;
            }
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
            let reg = engine.register_device(&mut cfg, &server, vault_id).await?;
            println!("Connected device to {server}");
            println!("  vault_id:   {}", reg.vault_id);
            println!("  latest_rev: {}", reg.latest_rev);
            println!("  next step:  run `thing sync --passphrase <your-passphrase>`");
        }
        Commands::Sync { passphrase } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let salt = cfg
                .sync
                .key_salt_b64
                .as_deref()
                .context("vault key salt missing (run `thing login` first)")?;
            let key = VaultKey::derive_from_passphrase(&passphrase, salt)?;
            let store = Arc::new(VaultStore::open(&vault_root)?);
            let engine =
                SyncEngine::new(paths).with_index_sink(Arc::new(VaultStoreIndexSink(store)));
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

async fn load_semantic(cfg: &thatthing_protocol::ThatThingConfig) -> Option<Arc<SemanticEngine>> {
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

fn lazy_reindex(idx: &BrainIndex, paths: &VaultPaths) {
    match idx.reindex_from_vault(paths) {
        Ok(report) => print_reindex_warnings(&report),
        Err(e) => eprintln!("warning: reindex failed: {e:#}"),
    }
}

fn print_reindex_warnings(report: &ReindexReport) {
    for line in report.warnings() {
        eprintln!("warning: {line}");
    }
}

fn print_scan_report(report: &thatthing_protocol::ScanReport) {
    println!("That Thing connected apps");
    for h in &report.harnesses {
        let state = if h.detected {
            if h.connected { "CONNECTED" } else { "DETECTED" }
        } else {
            "not found"
        };
        println!("\n{} [{}]  ({})", h.display_name, state, h.root_dir);
        if !h.detected {
            continue;
        }
        println!(
            "  MCPs:    {} ({})",
            h.mcps.len(),
            h.mcps
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        for w in &h.warnings {
            println!("  Warn:    {w}");
        }
    }
}
