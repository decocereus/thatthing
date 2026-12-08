//! Shared capture pipeline (enrich → classify → write → index) used by the CLI,
//! the daemon HTTP API and the MCP server.

use crate::classifier::{build_classifier, Classification, ClassifyInput, LocalClassifier};
use crate::decisions::{
    split_group_choice, DecisionCandidateNeighbor, DecisionEngine, DecisionImage, DecisionInput, DecisionOutcome,
    DecisionThresholds, LocalDecisionsEngine, MAX_DECISION_IMAGE_BYTES, MAX_NEIGHBOR_QUESTIONS,
};
use crate::enrich::{enrich_url, EnrichedContent};
use crate::sqlite::BrainIndex;
use anyhow::Result;
use engram_core::{
    capture_write_lock, clean_ocr_text, count_words, derive_title, detect_capture_type,
    extract_domain, extract_url_from_content, load_capture_file, merge_links, normalize_group_path,
    normalize_media_category, read_capture_by_id,
    refresh_derived_metadata, remove_link, sanitize_attachment_ext, sanitize_link, save_capture_item,
    write_capture, write_capture_with_status, VaultPaths,
};
use engram_protocol::{
    CaptureItem, CaptureLink, CaptureRequest, CaptureType, EngramConfig, LinkSource, LinkTargetKind, SearchHit,
    SpaceDef,
};
use std::time::Duration;

/// `enrichment_status` values.
pub const ENRICHMENT_PENDING: &str = "pending";
pub const ENRICHMENT_DONE: &str = "done";
pub const ENRICHMENT_FAILED: &str = "failed";

/// Upper bound on one background enrichment (YouTube makes several requests).
const BACKGROUND_ENRICH_TIMEOUT: Duration = Duration::from_secs(30);

pub struct CaptureOutcome {
    pub item: CaptureItem,
    pub runner_up_space: Option<String>,
}

/// The link a capture request points at: `source_url`, else the first URL in `content`.
fn request_url(req: &CaptureRequest) -> Option<String> {
    req.source_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extract_url_from_content(&req.content))
}

/// The URL that saving `req` would enrich, or `None` when no network enrichment applies.
pub fn enrichment_target(req: &CaptureRequest) -> Option<String> {
    if req.skip_enrich {
        return None;
    }
    let url = request_url(req)?;
    let ctype = initial_capture_type(req, Some(&url));
    (!matches!(ctype, CaptureType::Screenshot)).then_some(url)
}

/// Text the classifier reads: the content plus any cleaned OCR text from an attached image.
pub fn classification_content(req: &CaptureRequest) -> String {
    match req.ocr_text.as_deref().and_then(clean_ocr_text) {
        Some(ocr) => format!("{}\n\n{ocr}", req.content),
        None => req.content.clone(),
    }
}

/// Capture type implied by the request before any network enrichment.
pub fn initial_capture_type(req: &CaptureRequest, url: Option<&str>) -> CaptureType {
    if let Some(t) = &req.capture_type {
        return t.clone();
    }
    if req.attachment_base64.as_deref().is_some_and(|b| !b.trim().is_empty()) {
        let ext = sanitize_attachment_ext(req.attachment_ext.as_deref().unwrap_or(""));
        if matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif") {
            return CaptureType::Screenshot;
        }
    }
    detect_capture_type(url, req.attachment_path.as_deref(), &req.content)
}

fn is_noisy_title(title: &str, url: &str) -> bool {
    let t = title.trim();
    t.is_empty()
        || t == url.trim()
        || t.starts_with("http://")
        || t.starts_with("https://")
        || t.eq_ignore_ascii_case("youtube")
        || t.eq_ignore_ascii_case("new tab")
        || t.eq_ignore_ascii_case("loading...")
        || t.contains(" - YouTube")
        || t.ends_with(" / X")
        || t.ends_with(" on X")
}

/// Merge enrichment results into a not-yet-saved capture request.
pub fn apply_enrichment_to_request(req: &mut CaptureRequest, url: &str, enriched: EnrichedContent) {
    if req.source_url.as_deref().is_none_or(|s| s.trim().is_empty()) {
        // Keep the link even if the body is replaced below.
        req.source_url = Some(url.to_string());
    }
    if let Some(t) = enriched.title {
        if req.title.as_deref().is_none_or(|existing| is_noisy_title(existing, url)) {
            req.title = Some(t);
        }
    }
    if req.author.is_none() {
        req.author = enriched.author;
    }
    if req.capture_type.is_none() {
        req.capture_type = enriched.suggested_type;
    }
    if req.thumbnail_url.is_none() {
        req.thumbnail_url = enriched.thumbnail_url;
    }
    if req.duration_secs.is_none() {
        req.duration_secs = enriched.duration_secs;
    }
    if req.summary.is_none() {
        req.summary = enriched.summary;
    }
    if let Some(rich_body) = enriched.body {
        let current = req.content.trim();
        if current.is_empty() || current == url.trim() {
            req.content = rich_body;
        } else if !rich_body.contains(current) {
            req.content = format!("{current}\n\n{rich_body}");
        }
    }
}

/// Run the full capture pipeline and index the result.
///
/// Opens its own index connection after the network work so the future stays `Send`.
pub async fn capture_with_enrichment(
    paths: &VaultPaths,
    cfg: &EngramConfig,
    mut req: CaptureRequest,
) -> Result<CaptureOutcome> {
    let url = request_url(&req);
    let mut ctype = initial_capture_type(&req, url.as_deref());

    if let Some(u) = &url {
        if !req.skip_enrich && !matches!(ctype, CaptureType::Screenshot) {
            let enriched = enrich_url(u, &ctype).await;
            apply_enrichment_to_request(&mut req, u, enriched);
            if let Some(t) = &req.capture_type {
                ctype = t.clone();
            }
        } else if req.source_url.is_none() {
            req.source_url = Some(u.clone());
        }
    }

    let explicit_space = req.space.clone().filter(|s| !s.trim().is_empty());
    let (space, runner_up_space, auto_tags, confidence) = match explicit_space {
        Some(sp) => (sp, None, Vec::new(), 1.0),
        None => {
            let cls = build_classifier(&cfg.classifier);
            let res = cls
                .classify(&ClassifyInput {
                    content: classification_content(&req),
                    intent: req.intent.clone(),
                    title: req.title.clone(),
                    source_url: url.clone(),
                    capture_type: ctype,
                    spaces: cfg.spaces.clone(),
                })
                .await?;
            (res.space, res.runner_up_space, res.tags, res.confidence)
        }
    };

    resolve_auto_group(paths, &mut req, &space);
    let item = write_capture(paths, &req, space, auto_tags, confidence)?;
    BrainIndex::open(&paths.index_db)?.upsert_capture(&item)?;
    Ok(CaptureOutcome {
        item,
        runner_up_space,
    })
}

/// Save a capture without any network work: local classification, write, index.
///
/// When the request has a link to enrich, the capture is saved with
/// `enrichment_status: pending` and the caller is expected to run
/// [`enrich_capture_by_id`] for it in the background.
pub fn capture_without_enrichment(
    paths: &VaultPaths,
    cfg: &EngramConfig,
    mut req: CaptureRequest,
) -> Result<CaptureOutcome> {
    let pending = enrichment_target(&req).is_some();
    let url = request_url(&req);
    let ctype = initial_capture_type(&req, url.as_deref());
    if req.source_url.as_deref().is_none_or(|s| s.trim().is_empty()) {
        req.source_url = url.clone();
    }

    let explicit_space = req.space.clone().filter(|s| !s.trim().is_empty());
    let (space, runner_up_space, auto_tags, confidence) = match explicit_space {
        Some(sp) => (sp, None, Vec::new(), 1.0),
        None => {
            let res = LocalClassifier::new(cfg.classifier.confidence_threshold).classify_sync(&ClassifyInput {
                content: classification_content(&req),
                intent: req.intent.clone(),
                title: req.title.clone(),
                source_url: url,
                capture_type: ctype,
                spaces: cfg.spaces.clone(),
            });
            (res.space, res.runner_up_space, res.tags, res.confidence)
        }
    };

    resolve_auto_group(paths, &mut req, &space);
    let status = pending.then(|| ENRICHMENT_PENDING.to_string());
    let item = write_capture_with_status(paths, &req, space, auto_tags, confidence, status)?;
    BrainIndex::open(&paths.index_db)?.upsert_capture(&item)?;
    Ok(CaptureOutcome {
        item,
        runner_up_space,
    })
}

/// If the caller did not specify a group and the resolved space already has a group whose name
/// appears in the capture's intent, title, or content, file directly into that group so save
/// matches `/api/classify/preview`.
fn resolve_auto_group(paths: &VaultPaths, req: &mut CaptureRequest, space: &str) {
    if req.group.as_deref().is_some_and(|g| !g.trim().is_empty()) || space == "inbox" {
        return;
    }
    let Ok(idx) = BrainIndex::open(&paths.index_db) else {
        return;
    };
    let Ok(mut by_space) = idx.distinct_groups_by_space() else {
        return;
    };
    let Some(groups) = by_space.remove(space) else {
        return;
    };
    let content = classification_content(req);
    let text = format!("{} {} {content}", req.intent, req.title.as_deref().unwrap_or(""));
    if let Some(group) = crate::grouping::match_existing_group(&groups, &text) {
        req.group = Some(group);
    }
}

/// Read-modify-write one capture under its write lock, then re-index it.
///
/// `edit` gets the capture as it is on disk now and returns whether to save it.
/// Returns `None` when no capture matches `id` (or it was deleted meanwhile).
pub fn update_capture<F>(paths: &VaultPaths, index: &BrainIndex, id: &str, edit: F) -> Result<Option<CaptureItem>>
where
    F: FnOnce(&mut CaptureItem) -> Result<bool>,
{
    match read_capture_by_id(paths, id)? {
        Some(found) => update_loaded_capture(paths, index, &found, edit),
        None => Ok(None),
    }
}

/// [`update_capture`] for a capture already loaded (e.g. from `list_captures`): skips the
/// ID lookup, still re-reads its file under the lock before `edit` runs.
pub fn update_loaded_capture<F>(
    paths: &VaultPaths,
    index: &BrainIndex,
    found: &CaptureItem,
    edit: F,
) -> Result<Option<CaptureItem>>
where
    F: FnOnce(&mut CaptureItem) -> Result<bool>,
{
    let _write = capture_write_lock(&found.frontmatter.id);
    let path = paths.root.join(&found.rel_path);
    if !path.exists() {
        return Ok(None);
    }
    let mut item = load_capture_file(paths, &path)?;
    if edit(&mut item)? {
        save_capture_item(paths, &item)?;
        index.upsert_capture(&item)?;
    }
    Ok(Some(item))
}

/// Most `auto` links one capture gets from a single auto-link pass.
pub const MAX_AUTO_LINKS: usize = 4;

/// Check and clean a link before saving it on `source_id`: a capture target must be an indexed
/// capture other than `source_id` (a unique id prefix is expanded to the full id).
pub fn resolve_link_target(index: &BrainIndex, source_id: &str, link: CaptureLink) -> Result<CaptureLink, String> {
    let mut link = sanitize_link(link).ok_or("link target is empty")?;
    if link.target_kind == LinkTargetKind::Capture {
        link.target = index
            .resolve_id(&link.target)
            .map_err(|e| format!("{e:#}"))?
            .ok_or_else(|| format!("target capture not found: {}", link.target))?;
        if link.target == source_id {
            return Err("a capture cannot link to itself".into());
        }
    }
    Ok(link)
}

/// Add or update one link on capture `source_id` (precedence as in [`merge_links`]).
/// Returns the capture and whether its links changed, or `None` when it no longer exists.
pub fn link_capture(
    paths: &VaultPaths,
    index: &BrainIndex,
    source_id: &str,
    link: CaptureLink,
) -> Result<Option<(CaptureItem, bool)>> {
    let mut changed = false;
    let item = update_capture(paths, index, source_id, |item| {
        if link.target_kind == LinkTargetKind::Capture && link.target.trim() == item.frontmatter.id {
            return Ok(false);
        }
        changed = merge_links(&mut item.frontmatter.links, vec![link.clone()]);
        Ok(changed)
    })?;
    Ok(item.map(|i| (i, changed)))
}

/// Remove the link between capture `source_id` and `target` (`kind` `None` matches either kind).
/// Resolves unique capture-ID prefixes and removes matching links from BOTH ends if a bidirectional
/// pair (`A -> B` and `B -> A`) exists.
/// Returns the source capture and the ids of captures whose links changed (empty when no link
/// matched), or `None` when the source capture no longer exists.
pub fn unlink_capture(
    paths: &VaultPaths,
    index: &BrainIndex,
    source_id: &str,
    target: &str,
    kind: Option<LinkTargetKind>,
) -> Result<Option<(CaptureItem, Vec<String>)>> {
    let resolved_other = if kind != Some(LinkTargetKind::Space) {
        index.resolve_id(target)?
    } else {
        None
    };
    let mut removed = false;
    let Some(item) = update_capture(paths, index, source_id, |item| {
        if let Some(other) = resolved_other.as_deref() {
            removed |= remove_link(&mut item.frontmatter.links, other, kind);
        }
        if resolved_other.as_deref() != Some(target) {
            removed |= remove_link(&mut item.frontmatter.links, target, kind);
        }
        Ok(removed)
    })?
    else {
        return Ok(None);
    };
    let source_id = item.frontmatter.id.clone();
    let mut changed = Vec::new();
    if removed {
        changed.push(source_id.clone());
    }
    if let Some(other) = resolved_other.filter(|t| *t != source_id) {
        let mut back = false;
        update_capture(paths, index, &other, |o| {
            back = remove_link(&mut o.frontmatter.links, &source_id, Some(LinkTargetKind::Capture));
            Ok(back)
        })?;
        if back {
            changed.push(other);
        }
    }
    Ok(Some((item, changed)))
}

/// Tier 1 offline auto-linking: merge up to [`MAX_AUTO_LINKS`] embedding neighbors of
/// `capture_id` into its links as `auto` links. `user` and `agent` links are never touched.
/// Returns the capture only when its links changed.
pub fn apply_auto_links(
    paths: &VaultPaths,
    index: &BrainIndex,
    capture_id: &str,
    model: &str,
    floor: f32,
) -> Result<Option<CaptureItem>> {
    let candidates = index.auto_link_candidates(capture_id, model, floor, MAX_AUTO_LINKS)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    let mut changed = false;
    let item = update_capture(paths, index, capture_id, |item| {
        if item.frontmatter.status == "archived" {
            return Ok(false);
        }
        changed = merge_links(&mut item.frontmatter.links, candidates);
        Ok(changed)
    })?;
    Ok(item.filter(|_| changed))
}

/// Permanently delete a capture's files and SQLite index row under the same per-capture write lock
/// so concurrent background enrichment or watcher events cannot resurrect the deleted row.
pub fn delete_capture_locked(
    paths: &VaultPaths,
    index: &BrainIndex,
    id: &str,
) -> Result<Option<CaptureItem>> {
    let Some(found) = read_capture_by_id(paths, id)? else {
        return Ok(None);
    };
    let _write = capture_write_lock(&found.frontmatter.id);
    let Some(removed) = engram_core::remove_capture_files_unlocked(paths, &found)? else {
        return Ok(None);
    };
    index.delete_capture(&removed.frontmatter.id)?;
    Ok(Some(removed))
}

/// Enrich an already-saved capture from its `source_url` and merge the result back.
///
/// The network call runs without any lock. The merge re-reads the capture from disk
/// under its write lock, so edits made while the fetch was in flight survive.
/// Returns `None` if the capture no longer exists.
pub async fn enrich_capture_by_id(
    paths: &VaultPaths,
    cfg: &EngramConfig,
    id: &str,
) -> Result<Option<CaptureItem>> {
    let Some(initial) = read_capture_by_id(paths, id)? else {
        return Ok(None);
    };
    let url = initial
        .frontmatter
        .source_url
        .clone()
        .filter(|u| !u.trim().is_empty());
    let enriched = match &url {
        Some(u) => tokio::time::timeout(
            BACKGROUND_ENRICH_TIMEOUT,
            enrich_url(u, &initial.frontmatter.capture_type),
        )
        .await
        .unwrap_or_default(),
        None => EnrichedContent::default(),
    };
    let found = has_enriched_content(&enriched);

    // Classify the enriched text before taking the lock: the classifier may call the network.
    let fm = &initial.frontmatter;
    let reclassified = if found && fm.space == "inbox" && fm.confidence < 1.0 {
        let mut preview = initial.clone();
        merge_enrichment(&initial, &mut preview, enriched.clone(), None, found);
        build_classifier(&cfg.classifier)
            .classify(&ClassifyInput {
                content: preview.body,
                intent: preview.frontmatter.intent,
                title: Some(preview.frontmatter.title),
                source_url: url,
                capture_type: preview.frontmatter.capture_type,
                spaces: cfg.spaces.clone(),
            })
            .await
            .ok()
    } else {
        None
    };

    let index = BrainIndex::open(&paths.index_db)?;
    update_loaded_capture(paths, &index, &initial, |current| {
        merge_enrichment(&initial, current, enriched, reclassified.as_ref(), found);
        Ok(true)
    })
}

/// Run the Decisions engine on a saved capture and merge what it decided.
///
/// The engine call runs without any lock or open index; the merge re-reads the capture under
/// its write lock. A failed engine call falls back to [`LocalDecisionsEngine`]. Merge rules:
/// the space only leaves `inbox` for captures the user did not file (`confidence < 1`); group
/// and media category are only set when empty; tags are only added; `auto` links never replace
/// `agent` or `user` links. `semantic` is the embedding model and similarity floor used to find
/// neighbor captures. Returns `None` when the capture is gone or archived, else the capture and
/// whether it changed.
pub async fn analyze_capture_by_id(
    paths: &VaultPaths,
    cfg: &EngramConfig,
    engine: &dyn DecisionEngine,
    semantic: Option<(&str, f32)>,
    capture_id: &str,
) -> Result<Option<(CaptureItem, bool)>> {
    let Some(initial) = read_capture_by_id(paths, capture_id)? else {
        return Ok(None);
    };
    if initial.frontmatter.status == "archived" {
        return Ok(None);
    }
    let input = {
        let index = BrainIndex::open(&paths.index_db)?;
        decision_input(paths, cfg, &index, &initial, semantic, engine.is_remote())?
    };
    let thresholds = DecisionThresholds::from_config(&cfg.decisions);
    let outcome = match engine.analyze(&input).await {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::warn!("{} Decisions failed for {capture_id}; using local rules: {e:#}", engine.provider_name());
            LocalDecisionsEngine::new(thresholds).analyze_sync(&input)
        }
    };

    let index = BrainIndex::open(&paths.index_db)?;
    let fresh_spaces = engram_core::load_config(paths)
        .map(|c| c.spaces)
        .unwrap_or_else(|_| cfg.spaces.clone());
    let capture_targets: Vec<&str> = outcome
        .links
        .iter()
        .filter(|l| l.target_kind == LinkTargetKind::Capture)
        .map(|l| l.target.as_str())
        .collect();
    let active_targets = index.active_capture_ids(&capture_targets)?;
    let mut changed = false;
    let item = update_loaded_capture(paths, &index, &initial, |item| {
        if item.frontmatter.status == "archived" {
            return Ok(false);
        }
        changed = merge_decision(item, &outcome, thresholds, &fresh_spaces, &active_targets);
        Ok(changed)
    })?;
    Ok(item.filter(|i| i.frontmatter.status != "archived").map(|i| (i, changed)))
}

/// What the Decisions engine sees for `item`: its text, the spaces and existing groups, up to
/// [`MAX_NEIGHBOR_QUESTIONS`] embedding neighbors, and (for remote engines) its image.
fn decision_input(
    paths: &VaultPaths,
    cfg: &EngramConfig,
    index: &BrainIndex,
    item: &CaptureItem,
    semantic: Option<(&str, f32)>,
    with_image: bool,
) -> Result<DecisionInput> {
    let fm = &item.frontmatter;
    let neighbor_candidates = match semantic {
        Some((model, floor)) => index
            .nearest_neighbors(&fm.id, model, floor, MAX_NEIGHBOR_QUESTIONS)?
            .into_iter()
            .map(|(hit, similarity)| DecisionCandidateNeighbor {
                id: hit.id,
                title: hit.title,
                space: hit.space,
                intent: hit.intent,
                summary: hit.summary,
                similarity,
            })
            .collect(),
        None => Vec::new(),
    };
    Ok(DecisionInput {
        capture_id: fm.id.clone(),
        title: fm.title.clone(),
        intent: fm.intent.clone(),
        content: item.body.clone(),
        summary: fm.summary.clone(),
        source_url: fm.source_url.clone(),
        capture_type: fm.capture_type.clone(),
        current_space: fm.space.clone(),
        can_route_space: fm.space == "inbox" && fm.confidence < 1.0,
        spaces: cfg.spaces.clone(),
        existing_groups: index.distinct_groups_by_space()?,
        neighbor_candidates,
        image: if with_image { load_decision_image(paths, item) } else { None },
    })
}

/// The capture's image attachment as base64, when it is a non-symlink vault image of at most 4 MB.
fn load_decision_image(paths: &VaultPaths, item: &CaptureItem) -> Option<DecisionImage> {
    use base64::Engine;
    use std::io::Read;
    let file_name = item.frontmatter.attachment_path.as_deref()?.strip_prefix("attachments/")?;
    if file_name.is_empty() || file_name.contains(['/', '\\']) || file_name.contains("..") {
        return None;
    }
    let ext = file_name.rsplit_once('.')?.1.to_ascii_lowercase();
    let mime_type = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    };
    let path = paths.attachments_dir.join(file_name);
    let sym_meta = std::fs::symlink_metadata(&path).ok()?;
    if !sym_meta.file_type().is_file() || sym_meta.len() > MAX_DECISION_IMAGE_BYTES {
        return None;
    }
    let canon_dir = std::fs::canonicalize(&paths.attachments_dir).ok()?;
    let canon_path = std::fs::canonicalize(&path).ok()?;
    if !canon_path.starts_with(&canon_dir) {
        return None;
    }
    let file = std::fs::File::open(&canon_path).ok()?;
    let open_meta = file.metadata().ok()?;
    if !open_meta.file_type().is_file() || open_meta.len() > MAX_DECISION_IMAGE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(open_meta.len().min(MAX_DECISION_IMAGE_BYTES) as usize);
    file.take(MAX_DECISION_IMAGE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_DECISION_IMAGE_BYTES {
        return None;
    }
    Some(DecisionImage {
        mime_type: mime_type.to_string(),
        base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// Merge a Decisions outcome into `item` without overriding anything the user (or an agent)
/// chose. Returns whether `item` changed.
fn merge_decision(
    item: &mut CaptureItem,
    outcome: &DecisionOutcome,
    thresholds: DecisionThresholds,
    spaces: &[SpaceDef],
    active_targets: &std::collections::HashSet<String>,
) -> bool {
    let fm = &mut item.frontmatter;
    let mut changed = false;
    let passes = |c: f32| c.is_finite() && c >= thresholds.confidence;

    if let Some((space, conf)) = &outcome.space
        && fm.space == "inbox"
        && fm.confidence < 1.0
        && passes(*conf)
        && space != "inbox"
        && spaces.iter().any(|s| &s.slug == space)
    {
        fm.space = space.clone();
        fm.confidence = conf.clamp(0.0, 1.0);
        changed = true;
    }
    if fm.group.is_none()
        && let Some((qualified, conf)) = &outcome.group
        && passes(*conf)
        && let Some((space, raw)) = split_group_choice(qualified)
        && space == fm.space
        && let Some(group) = normalize_group_path(raw)
    {
        fm.group = Some(group);
        changed = true;
    }
    if fm.media_category.is_none()
        && let Some((category, conf)) = &outcome.media_category
        && passes(*conf)
        && let Some(category) = normalize_media_category(category)
    {
        fm.media_category = Some(category);
        changed = true;
    }

    let before = fm.tags.len();
    for tag in &outcome.tags {
        let tag = tag.trim().trim_start_matches('#').to_lowercase();
        if !tag.is_empty() && !fm.tags.contains(&tag) {
            fm.tags.push(tag);
        }
    }
    if fm.tags.len() != before {
        fm.tags.sort();
        fm.tags.dedup();
        changed = true;
    }

    let links: Vec<CaptureLink> = outcome
        .links
        .iter()
        .filter(|l| {
            l.weight.is_finite()
                && l.weight >= thresholds.link
                && match l.target_kind {
                    LinkTargetKind::Capture => l.target != fm.id && active_targets.contains(&l.target),
                    LinkTargetKind::Space => {
                        l.target != fm.space && spaces.iter().any(|s| s.slug == l.target && s.slug != "inbox")
                    }
                }
        })
        .map(|l| CaptureLink { source: LinkSource::Auto, ..l.clone() })
        .collect();
    changed |= merge_links(&mut fm.links, links);
    changed
}

fn has_enriched_content(e: &EnrichedContent) -> bool {
    e.title.is_some()
        || e.body.is_some()
        || e.author.is_some()
        || e.summary.is_some()
        || e.thumbnail_url.is_some()
        || e.duration_secs.is_some()
}

/// Whether `item`'s title is the one `write_capture` derived (no title was supplied).
fn title_was_derived(item: &CaptureItem) -> bool {
    let probe = CaptureRequest {
        content: item.body.clone(),
        intent: item.frontmatter.intent.clone(),
        ..Default::default()
    };
    derive_title(&probe, item.frontmatter.source_url.as_deref()) == item.frontmatter.title
}

/// Merge enrichment fetched for `initial` into `current`, the capture as it is on disk now.
///
/// Fields the user changed between the two (title, type) keep the user's value. Intent,
/// tags, pinned and status are never touched; notes in the body are kept by
/// [`apply_enrichment_to_item`]. The space leaves `inbox` only if it is still `inbox`
/// and the classifier picked a real space.
fn merge_enrichment(
    initial: &CaptureItem,
    current: &mut CaptureItem,
    enriched: EnrichedContent,
    reclassified: Option<&Classification>,
    found: bool,
) {
    let before = &initial.frontmatter;
    let user_title = (current.frontmatter.title != before.title).then(|| current.frontmatter.title.clone());
    let user_type = (current.frontmatter.capture_type != before.capture_type)
        .then(|| current.frontmatter.capture_type.clone());
    let derived_title = title_was_derived(initial);
    let enriched_title = enriched.title.clone().filter(|t| !t.trim().is_empty());

    apply_enrichment_to_item(current, enriched);

    let fm = &mut current.frontmatter;
    match (user_title, enriched_title) {
        (Some(t), _) => fm.title = t,
        (None, Some(t)) if derived_title => fm.title = t,
        _ => {}
    }
    if let Some(t) = user_type {
        fm.capture_type = t;
    }
    if let Some(cls) = reclassified
        && before.space == "inbox"
        && fm.space == "inbox"
        && cls.space != "inbox"
    {
        fm.space = cls.space.clone();
        fm.confidence = cls.confidence;
        if fm.tags == before.tags {
            fm.tags.extend(cls.tags.iter().cloned());
            fm.tags.sort();
            fm.tags.dedup();
        }
    }
    let status = if found || fm.enrichment_status.as_deref() == Some(ENRICHMENT_DONE) {
        ENRICHMENT_DONE
    } else {
        ENRICHMENT_FAILED
    };
    fm.enrichment_status = Some(status.to_string());
}

/// Existing active capture of the same link, if any.
pub fn find_duplicate(index: &BrainIndex, req: &CaptureRequest) -> Result<Option<SearchHit>> {
    match request_url(req) {
        Some(u) => Ok(index
            .find_by_source_url(&u)?
            .filter(|h| h.status != "archived")),
        None => Ok(None),
    }
}

/// Merge fresh enrichment into an already-saved capture without losing user text.
/// Returns true when anything changed.
pub fn apply_enrichment_to_item(item: &mut CaptureItem, enriched: EnrichedContent) -> bool {
    let before = serde_json::to_string(&item.frontmatter).unwrap_or_default();
    let before_body = item.body.clone();
    let fm = &mut item.frontmatter;
    let url = fm.source_url.clone().unwrap_or_default();

    if let Some(t) = enriched.title.filter(|t| !t.trim().is_empty()) {
        if is_noisy_title(&fm.title, &url) {
            fm.title = t;
        }
    }
    if fm.author.is_none() {
        fm.author = enriched.author;
    }
    if let Some(st) = enriched.suggested_type {
        if matches!(fm.capture_type, CaptureType::Link) || fm.capture_type == st {
            fm.capture_type = st;
        }
    }
    if enriched.thumbnail_url.is_some() {
        fm.thumbnail_url = enriched.thumbnail_url;
    }
    if enriched.duration_secs.is_some() {
        fm.duration_secs = enriched.duration_secs;
    }
    if fm.domain.is_none() {
        fm.domain = enriched.domain.or_else(|| extract_domain(&url));
    }
    let new_summary = enriched.summary;

    if let Some(rich) = enriched.body {
        let body = item.body.trim();
        let replaceable = body.is_empty()
            || body == url.trim()
            || rich.contains(body)
            || body.starts_with("Author:")
            || body.starts_with("Video:");
        if body.contains(rich.trim()) {
            // Already enriched with exactly this content.
        } else if replaceable {
            item.body = rich;
        } else if body.chars().count() < 280 {
            item.body = format!("{body}\n\n{rich}");
        } else {
            // Only add genuinely new sections (e.g. a transcript that wasn't available before).
            let new_sections: Vec<&str> = rich
                .split("\n## ")
                .skip(1)
                .filter(|sec| {
                    let heading = sec.lines().next().unwrap_or("");
                    !body.contains(&format!("## {heading}"))
                })
                .collect();
            if !new_sections.is_empty() {
                let extra: Vec<String> = new_sections.iter().map(|s| format!("## {s}")).collect();
                item.body = format!("{body}\n\n{}", extra.join("\n\n"));
            }
        }
    }

    match new_summary {
        Some(s) => {
            let wc = count_words(&item.body);
            item.frontmatter.word_count = (wc > 0).then_some(wc);
            item.frontmatter.summary = Some(s);
        }
        None => refresh_derived_metadata(item, Some(&before_body)),
    }
    before != serde_json::to_string(&item.frontmatter).unwrap_or_default() || before_body != item.body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enriched() -> EnrichedContent {
        EnrichedContent {
            title: Some("Real Title".into()),
            author: Some("Author".into()),
            body: Some("Real Title — by Author\n\n## Transcript\n\n[00:00] hi".into()),
            suggested_type: Some(CaptureType::Video),
            thumbnail_url: Some("https://img/t.jpg".into()),
            duration_secs: Some(90),
            domain: Some("youtube.com".into()),
            summary: Some("A summary.".into()),
        }
    }

    #[test]
    fn request_enrichment_keeps_url_and_fills_metadata() {
        let url = "https://youtu.be/abc";
        let mut req = CaptureRequest {
            content: url.into(),
            intent: "editing".into(),
            title: Some("(1) Something - YouTube".into()),
            ..Default::default()
        };
        apply_enrichment_to_request(&mut req, url, enriched());
        assert_eq!(req.source_url.as_deref(), Some(url));
        assert_eq!(req.title.as_deref(), Some("Real Title"));
        assert_eq!(req.capture_type, Some(CaptureType::Video));
        assert_eq!(req.duration_secs, Some(90));
        assert!(req.content.starts_with("Real Title — by Author"));
    }

    #[test]
    fn item_reenrichment_appends_new_sections_without_losing_notes() {
        let long_notes = "My own notes about this video. ".repeat(12);
        let mut item = CaptureItem {
            frontmatter: serde_yaml_frontmatter(),
            body: format!("{long_notes}\n\nReal Title — by Author"),
            rel_path: "captures/x.md".into(),
        };
        assert!(apply_enrichment_to_item(&mut item, enriched()));
        assert!(item.body.starts_with("My own notes"));
        assert!(item.body.contains("## Transcript\n\n[00:00] hi"));
        assert_eq!(item.frontmatter.thumbnail_url.as_deref(), Some("https://img/t.jpg"));
        // Idempotent: a second pass adds nothing new to the body.
        let body = item.body.clone();
        apply_enrichment_to_item(&mut item, enriched());
        assert_eq!(item.body, body);
    }

    fn vault() -> (tempfile::TempDir, VaultPaths, EngramConfig) {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = engram_core::init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        (tmp, paths, cfg)
    }

    fn article() -> EnrichedContent {
        EnrichedContent {
            title: Some("How Pacing Works".into()),
            author: Some("Ana".into()),
            body: Some("How Pacing Works — by Ana\n\nLong article text about video editing and pacing.".into()),
            suggested_type: Some(CaptureType::Article),
            domain: Some("example.com".into()),
            ..Default::default()
        }
    }

    fn classified(space: &str) -> Classification {
        Classification {
            space: space.into(),
            runner_up_space: None,
            tags: vec!["video".into()],
            confidence: 0.8,
            provider: "local".into(),
        }
    }

    #[test]
    fn fast_capture_saves_pending_without_network() {
        let (_tmp, paths, cfg) = vault();
        let req = CaptureRequest {
            content: "https://example.com/slow-article".into(),
            intent: "read later".into(),
            async_enrich: true,
            ..Default::default()
        };
        let item = capture_without_enrichment(&paths, &cfg, req).unwrap().item;
        assert_eq!(item.frontmatter.enrichment_status.as_deref(), Some(ENRICHMENT_PENDING));
        assert_eq!(item.frontmatter.source_url.as_deref(), Some("https://example.com/slow-article"));
        let on_disk = read_capture_by_id(&paths, &item.frontmatter.id).unwrap().unwrap();
        assert_eq!(on_disk.frontmatter.enrichment_status.as_deref(), Some(ENRICHMENT_PENDING));
        let hits = BrainIndex::open(&paths.index_db)
            .unwrap()
            .list_filtered(&crate::CaptureFilter::default())
            .unwrap();
        assert_eq!(hits[0].enrichment_status.as_deref(), Some(ENRICHMENT_PENDING));

        // Nothing to fetch: no pending state.
        let note = CaptureRequest {
            content: "just a thought".into(),
            intent: "idea".into(),
            async_enrich: true,
            ..Default::default()
        };
        let item = capture_without_enrichment(&paths, &cfg, note).unwrap().item;
        assert!(item.frontmatter.enrichment_status.is_none());
        let skipped = CaptureRequest {
            content: "https://example.com/x".into(),
            intent: "kept as is".into(),
            skip_enrich: true,
            async_enrich: true,
            ..Default::default()
        };
        assert!(enrichment_target(&skipped).is_none());
    }

    #[test]
    fn merge_replaces_derived_title_and_files_out_of_inbox() {
        let (_tmp, paths, cfg) = vault();
        let req = CaptureRequest {
            content: "https://example.com/slow-article".into(),
            intent: "look at this later".into(),
            space: None,
            ..Default::default()
        };
        let initial = capture_without_enrichment(&paths, &cfg, req).unwrap().item;
        assert_eq!(initial.frontmatter.space, "inbox");
        let mut current = initial.clone();
        merge_enrichment(&initial, &mut current, article(), Some(&classified("video-editing")), true);
        let fm = &current.frontmatter;
        assert_eq!(fm.title, "How Pacing Works");
        assert_eq!(fm.space, "video-editing");
        assert!(fm.tags.contains(&"video".to_string()));
        assert_eq!(fm.capture_type, CaptureType::Article);
        assert!(current.body.contains("Long article text"));
        assert_eq!(fm.enrichment_status.as_deref(), Some(ENRICHMENT_DONE));
    }

    #[test]
    fn merge_keeps_edits_made_while_enrichment_was_in_flight() {
        let (_tmp, paths, cfg) = vault();
        let req = CaptureRequest {
            content: "https://example.com/slow-article".into(),
            intent: "read later".into(),
            ..Default::default()
        };
        let initial = capture_without_enrichment(&paths, &cfg, req).unwrap().item;
        let mut current = initial.clone();
        current.frontmatter.title = "My own title".into();
        current.frontmatter.intent = "cite in the pacing essay".into();
        current.frontmatter.space = "reading".into();
        current.frontmatter.tags = vec!["essay".into()];
        current.frontmatter.pinned = true;
        current.frontmatter.capture_type = CaptureType::Note;
        current.body = "https://example.com/slow-article\n\nMy notes on this.".into();

        merge_enrichment(&initial, &mut current, article(), Some(&classified("video-editing")), true);
        let fm = &current.frontmatter;
        assert_eq!(fm.title, "My own title");
        assert_eq!(fm.intent, "cite in the pacing essay");
        assert_eq!(fm.space, "reading");
        assert_eq!(fm.tags, vec!["essay".to_string()]);
        assert!(fm.pinned);
        assert_eq!(fm.capture_type, CaptureType::Note);
        assert!(current.body.contains("My notes on this."));
        assert!(current.body.contains("Long article text"));
        assert_eq!(fm.enrichment_status.as_deref(), Some(ENRICHMENT_DONE));
    }

    #[test]
    fn merge_marks_failed_only_when_nothing_was_ever_fetched() {
        let (_tmp, paths, cfg) = vault();
        let req = CaptureRequest {
            content: "https://example.com/gone".into(),
            intent: "read later".into(),
            ..Default::default()
        };
        let initial = capture_without_enrichment(&paths, &cfg, req).unwrap().item;
        let mut current = initial.clone();
        merge_enrichment(&initial, &mut current, EnrichedContent::default(), None, false);
        assert_eq!(current.frontmatter.enrichment_status.as_deref(), Some(ENRICHMENT_FAILED));
        assert_eq!(current.frontmatter.title, "read later");

        // A failed manual retry doesn't downgrade an earlier success.
        current.frontmatter.enrichment_status = Some(ENRICHMENT_DONE.into());
        let snapshot = current.clone();
        merge_enrichment(&snapshot, &mut current, EnrichedContent::default(), None, false);
        assert_eq!(current.frontmatter.enrichment_status.as_deref(), Some(ENRICHMENT_DONE));
    }

    #[tokio::test]
    async fn background_enrichment_stops_cleanly_for_deleted_captures_and_fails_unreachable_links() {
        let (_tmp, paths, cfg) = vault();
        let req = CaptureRequest {
            // Port 9 (discard) refuses connections, so this fails fast without real network.
            content: "http://127.0.0.1:9/article".into(),
            intent: "read later".into(),
            ..Default::default()
        };
        let item = capture_without_enrichment(&paths, &cfg, req).unwrap().item;
        let enriched = enrich_capture_by_id(&paths, &cfg, &item.frontmatter.id).await.unwrap().unwrap();
        assert_eq!(enriched.frontmatter.enrichment_status.as_deref(), Some(ENRICHMENT_FAILED));
        let hit = BrainIndex::open(&paths.index_db)
            .unwrap()
            .list_filtered(&crate::CaptureFilter::default())
            .unwrap()
            .remove(0);
        assert_eq!(hit.enrichment_status.as_deref(), Some(ENRICHMENT_FAILED));

        engram_core::delete_capture_by_id(&paths, &item.frontmatter.id).unwrap().unwrap();
        assert!(enrich_capture_by_id(&paths, &cfg, &item.frontmatter.id).await.unwrap().is_none());
        assert!(read_capture_by_id(&paths, &item.frontmatter.id).unwrap().is_none());
    }

    #[test]
    fn update_capture_rereads_disk_and_skips_missing_ids() {
        let (_tmp, paths, cfg) = vault();
        let req = CaptureRequest {
            content: "a note".into(),
            intent: "idea".into(),
            ..Default::default()
        };
        let item = capture_without_enrichment(&paths, &cfg, req).unwrap().item;
        let index = BrainIndex::open(&paths.index_db).unwrap();
        let updated = update_capture(&paths, &index, &item.frontmatter.id, |c| {
            c.frontmatter.pinned = true;
            Ok(true)
        })
        .unwrap()
        .unwrap();
        assert!(updated.frontmatter.pinned);
        assert!(read_capture_by_id(&paths, &item.frontmatter.id).unwrap().unwrap().frontmatter.pinned);
        assert!(update_capture(&paths, &index, "NOPE", |_| Ok(true)).unwrap().is_none());
    }

    #[test]
    fn ocr_text_routes_screenshot_via_local_classifier() {
        let (_tmp, paths, cfg) = vault();
        let req = CaptureRequest {
            content: "Screenshot".into(),
            intent: "".into(),
            capture_type: Some(CaptureType::Screenshot),
            ocr_text: Some("Video editing pacing breakdown: retention hooks, jump cuts, and montage sound".into()),
            ..Default::default()
        };
        let outcome = capture_without_enrichment(&paths, &cfg, req).unwrap();
        assert_eq!(outcome.item.frontmatter.space, "video-editing");
    }

    /// Decisions engine returning a fixed outcome (or an error) and recording its input.
    struct FixedEngine {
        outcome: Option<DecisionOutcome>,
        seen: std::sync::Mutex<Vec<DecisionInput>>,
    }

    #[async_trait::async_trait]
    impl DecisionEngine for FixedEngine {
        fn provider_name(&self) -> &str {
            "fixed"
        }
        fn is_remote(&self) -> bool {
            true
        }
        async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome> {
            self.seen.lock().unwrap().push(input.clone());
            self.outcome.clone().ok_or_else(|| anyhow::anyhow!("remote down"))
        }
    }

    fn fixed(outcome: Option<DecisionOutcome>) -> FixedEngine {
        FixedEngine { outcome, seen: Default::default() }
    }

    fn link(target: &str, kind: LinkTargetKind, source: LinkSource, reason: &str) -> CaptureLink {
        CaptureLink { target: target.into(), target_kind: kind, reason: Some(reason.into()), source, weight: 0.9 }
    }

    fn decided(other: &str) -> DecisionOutcome {
        DecisionOutcome {
            provider: "fixed".into(),
            space: Some(("reading".into(), 0.93)),
            group: Some(("reading/storytelling".into(), 0.88)),
            media_category: Some(("ui-design".into(), 0.91)),
            tags: vec!["Inspiration".into(), "pricing".into()],
            links: vec![
                link("agency", LinkTargetKind::Space, LinkSource::Auto, "Connected to Agency & Sales"),
                link(other, LinkTargetKind::Capture, LinkSource::User, "Related to other"),
            ],
        }
    }

    fn save(paths: &VaultPaths, cfg: &EngramConfig, req: CaptureRequest) -> CaptureItem {
        capture_without_enrichment(paths, cfg, req).unwrap().item
    }

    #[tokio::test]
    async fn decisions_file_unsorted_captures_and_send_the_image() {
        let (_tmp, paths, cfg) = vault();
        let other = save(&paths, &cfg, CaptureRequest { content: "other".into(), intent: "x".into(), ..Default::default() });
        let shot = save(&paths, &cfg, CaptureRequest {
            content: "Screenshot".into(),
            intent: "".into(),
            attachment_base64: Some("iVBORw0KGgo=".into()),
            attachment_ext: Some("png".into()),
            ..Default::default()
        });
        assert_eq!((shot.frontmatter.space.as_str(), shot.frontmatter.capture_type.clone()), ("inbox", CaptureType::Screenshot));

        let engine = fixed(Some(decided(&other.frontmatter.id)));
        let (item, changed) = analyze_capture_by_id(&paths, &cfg, &engine, None, &shot.frontmatter.id).await.unwrap().unwrap();
        assert!(changed);
        let fm = &item.frontmatter;
        assert_eq!((fm.space.as_str(), fm.group.as_deref(), fm.media_category.as_deref()), ("reading", Some("storytelling"), Some("ui-design")));
        assert!((fm.confidence - 0.93).abs() < 1e-6);
        assert_eq!(fm.tags, vec!["inspiration".to_string(), "pricing".to_string()]);
        // Engine links are always saved as `auto`.
        assert_eq!(fm.links.len(), 2);
        assert!(fm.links.iter().all(|l| l.source == LinkSource::Auto));
        let image = engine.seen.lock().unwrap()[0].image.clone().expect("image sent to a remote engine");
        assert_eq!((image.mime_type.as_str(), image.base64.as_str()), ("image/png", "iVBORw0KGgo="));
        let on_disk = read_capture_by_id(&paths, &fm.id).unwrap().unwrap();
        assert_eq!(on_disk.frontmatter.space, "reading");

        // Same outcome again: nothing new.
        let (_, changed) = analyze_capture_by_id(&paths, &cfg, &engine, None, &shot.frontmatter.id).await.unwrap().unwrap();
        assert!(!changed);
    }

    #[tokio::test]
    async fn decisions_never_override_user_choices() {
        let (_tmp, paths, cfg) = vault();
        let other = save(&paths, &cfg, CaptureRequest { content: "other".into(), intent: "x".into(), ..Default::default() });
        let other_id = other.frontmatter.id.clone();
        let item = save(&paths, &cfg, CaptureRequest {
            content: "my note".into(),
            intent: "keep".into(),
            space: Some("building".into()),
            group: Some("agents".into()),
            media_category: Some("code".into()),
            tags: vec!["mine".into()],
            ..Default::default()
        });
        let id = item.frontmatter.id.clone();
        let index = BrainIndex::open(&paths.index_db).unwrap();
        update_capture(&paths, &index, &id, |c| {
            c.frontmatter.links = vec![
                link("agency", LinkTargetKind::Space, LinkSource::User, "my reason"),
                link(&other_id, LinkTargetKind::Capture, LinkSource::Agent, "agent reason"),
            ];
            Ok(true)
        })
        .unwrap();

        let mut outcome = decided(&other_id);
        outcome.group = Some(("building/other".into(), 0.99));
        outcome.links.push(link("building", LinkTargetKind::Space, LinkSource::Auto, "own space"));
        outcome.links.push(link(&id, LinkTargetKind::Capture, LinkSource::Auto, "itself"));
        let engine = fixed(Some(outcome));
        let (item, changed) = analyze_capture_by_id(&paths, &cfg, &engine, None, &id).await.unwrap().unwrap();
        assert!(changed, "tags are still added");
        let fm = &item.frontmatter;
        assert_eq!(fm.space, "building");
        assert_eq!(fm.confidence, 1.0);
        assert_eq!(fm.group.as_deref(), Some("agents"));
        assert_eq!(fm.media_category.as_deref(), Some("code"));
        assert_eq!(fm.tags, vec!["inspiration".to_string(), "mine".to_string(), "pricing".to_string()]);
        assert_eq!(fm.links.len(), 2, "{:?}", fm.links);
        assert_eq!((fm.links[0].source, fm.links[0].reason.as_deref()), (LinkSource::User, Some("my reason")));
        assert_eq!((fm.links[1].source, fm.links[1].reason.as_deref()), (LinkSource::Agent, Some("agent reason")));

        // A capture the user filed in inbox explicitly stays there.
        let pinned_inbox = save(&paths, &cfg, CaptureRequest {
            content: "triage later".into(), intent: "x".into(), space: Some("inbox".into()), ..Default::default()
        });
        let (item, _) = analyze_capture_by_id(&paths, &cfg, &fixed(Some(decided(&other_id))), None, &pinned_inbox.frontmatter.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.frontmatter.space, "inbox");
        assert_eq!(item.frontmatter.group, None, "group must match the capture's space");
    }

    #[tokio::test]
    async fn decisions_skip_low_confidence_archived_and_deleted_and_survive_engine_errors() {
        let (_tmp, paths, cfg) = vault();
        let item = save(&paths, &cfg, CaptureRequest { content: "plain words".into(), intent: "hm".into(), ..Default::default() });
        let id = item.frontmatter.id.clone();
        let mut low = decided("nobody");
        low.space = Some(("reading".into(), 0.5));
        low.media_category = Some(("chart".into(), 0.69));
        low.links.clear();
        let (got, changed) = analyze_capture_by_id(&paths, &cfg, &fixed(Some(low)), None, &id).await.unwrap().unwrap();
        assert!(changed);
        assert_eq!((got.frontmatter.space.as_str(), got.frontmatter.media_category.as_deref()), ("inbox", None));

        // A failing engine falls back to local rules instead of erroring.
        let local_routed = save(&paths, &cfg, CaptureRequest { content: "notes".into(), intent: "#video-editing".into(), ..Default::default() });
        let (got, _) = analyze_capture_by_id(&paths, &cfg, &fixed(None), None, &local_routed.frontmatter.id).await.unwrap().unwrap();
        assert_eq!(got.frontmatter.space, "video-editing");

        let index = BrainIndex::open(&paths.index_db).unwrap();
        update_capture(&paths, &index, &id, |c| {
            c.frontmatter.status = "archived".into();
            Ok(true)
        })
        .unwrap();
        assert!(analyze_capture_by_id(&paths, &cfg, &fixed(Some(decided("x"))), None, &id).await.unwrap().is_none());
        engram_core::delete_capture_by_id(&paths, &id).unwrap();
        assert!(analyze_capture_by_id(&paths, &cfg, &fixed(Some(decided("x"))), None, &id).await.unwrap().is_none());
    }

    #[test]
    fn existing_groups_are_listed_per_space() {
        let (_tmp, paths, cfg) = vault();
        for (space, group) in [("reading", "storytelling/hooks"), ("reading", "essays"), ("building", "agents"), ("reading", "essays")] {
            save(&paths, &cfg, CaptureRequest {
                content: "x".into(), intent: "x".into(), space: Some(space.into()), group: Some(group.into()), ..Default::default()
            });
        }
        save(&paths, &cfg, CaptureRequest { content: "y".into(), intent: "y".into(), ..Default::default() });
        let groups = BrainIndex::open(&paths.index_db).unwrap().distinct_groups_by_space().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups["reading"], vec!["essays".to_string(), "storytelling/hooks".to_string()]);
        assert_eq!(groups["building"], vec!["agents".to_string()]);
    }

    #[test]
    fn load_decision_image_rejects_symlinks_and_oversized_files() {
        let (tmp, paths, cfg) = vault();
        let outside = tmp.path().join("secret.png");
        std::fs::write(&outside, b"secret-bytes").unwrap();

        #[cfg(unix)]
        {
            let link_path = paths.attachments_dir.join("leak.png");
            std::os::unix::fs::symlink(&outside, &link_path).unwrap();
            let mut item = save(&paths, &cfg, CaptureRequest { content: "x".into(), intent: "x".into(), ..Default::default() });
            item.frontmatter.attachment_path = Some("attachments/leak.png".into());
            assert!(load_decision_image(&paths, &item).is_none(), "symlinks inside attachments/ must be rejected");
        }

        let big_path = paths.attachments_dir.join("huge.png");
        std::fs::write(&big_path, vec![0u8; (MAX_DECISION_IMAGE_BYTES + 1) as usize]).unwrap();
        let mut item = save(&paths, &cfg, CaptureRequest { content: "x".into(), intent: "x".into(), ..Default::default() });
        item.frontmatter.attachment_path = Some("attachments/huge.png".into());
        assert!(load_decision_image(&paths, &item).is_none(), "images over 4 MB must be rejected");
    }

    #[tokio::test]
    async fn decisions_ignore_midflight_deleted_space_archived_neighbor_and_bad_weights() {
        struct MutatingEngine {
            paths: VaultPaths,
            cfg: EngramConfig,
            neighbor_id: String,
            outcome: DecisionOutcome,
        }

        #[async_trait::async_trait]
        impl DecisionEngine for MutatingEngine {
            fn provider_name(&self) -> &str {
                "mutating"
            }
            fn is_remote(&self) -> bool {
                true
            }
            async fn analyze(&self, _input: &DecisionInput) -> Result<DecisionOutcome> {
                // Simulate a user deleting `reading` and archiving the neighbor while the HTTP call is in flight.
                let mut updated = self.cfg.clone();
                updated.spaces.retain(|s| s.slug != "reading");
                engram_core::save_config(&self.paths, &updated)?;
                let idx = BrainIndex::open(&self.paths.index_db)?;
                update_capture(&self.paths, &idx, &self.neighbor_id, |c| {
                    c.frontmatter.status = "archived".into();
                    Ok(true)
                })?;
                Ok(self.outcome.clone())
            }
        }

        let (_tmp, paths, cfg) = vault();
        let neighbor = save(&paths, &cfg, CaptureRequest { content: "neighbor".into(), intent: "x".into(), ..Default::default() });
        let target = save(&paths, &cfg, CaptureRequest { content: "plain".into(), intent: "x".into(), ..Default::default() });
        let mut outcome = decided(&neighbor.frontmatter.id);
        outcome.links.push(CaptureLink {
            target: "building".into(),
            target_kind: LinkTargetKind::Space,
            reason: Some("nan weight".into()),
            source: LinkSource::Auto,
            weight: f32::NAN,
        });
        outcome.links.push(CaptureLink {
            target: "video-editing".into(),
            target_kind: LinkTargetKind::Space,
            reason: Some("below threshold".into()),
            source: LinkSource::Auto,
            weight: 0.4,
        });
        let engine = MutatingEngine {
            paths: paths.clone(),
            cfg: cfg.clone(),
            neighbor_id: neighbor.frontmatter.id.clone(),
            outcome,
        };
        let (got, _) = analyze_capture_by_id(&paths, &cfg, &engine, None, &target.frontmatter.id)
            .await
            .unwrap()
            .unwrap();
        // `reading` was deleted mid-flight -> stays in inbox, group dropped.
        assert_eq!(got.frontmatter.space, "inbox");
        assert_eq!(got.frontmatter.group, None);
        // Only the valid `agency` space link survives; archived neighbor, NaN, and low-weight links are dropped.
        let targets: Vec<&str> = got.frontmatter.links.iter().map(|l| l.target.as_str()).collect();
        assert_eq!(targets, vec!["agency"]);
    }

    fn serde_yaml_frontmatter() -> engram_protocol::CaptureFrontmatter {
        serde_json::from_value(serde_json::json!({
            "id": "01X", "type": "link", "title": "https://youtu.be/abc",
            "source_url": "https://youtu.be/abc", "captured_at": "2025-01-01T00:00:00Z",
            "space": "inbox", "intent": "watch later"
        }))
        .unwrap()
    }
}
