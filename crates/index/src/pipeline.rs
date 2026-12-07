//! Shared capture pipeline (enrich → classify → write → index) used by the CLI,
//! the daemon HTTP API and the MCP server.

use crate::classifier::{build_classifier, Classification, ClassifyInput, LocalClassifier};
use crate::enrich::{enrich_url, EnrichedContent};
use crate::sqlite::BrainIndex;
use anyhow::Result;
use engram_core::{
    capture_write_lock, clean_ocr_text, count_words, derive_title, detect_capture_type,
    extract_domain, extract_url_from_content, load_capture_file, merge_links, read_capture_by_id,
    refresh_derived_metadata, remove_link, sanitize_attachment_ext, sanitize_link, save_capture_item,
    write_capture, write_capture_with_status, VaultPaths,
};
use engram_protocol::{
    CaptureItem, CaptureLink, CaptureRequest, CaptureType, EngramConfig, LinkTargetKind, SearchHit,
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
fn classification_content(req: &CaptureRequest) -> String {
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

    let status = pending.then(|| ENRICHMENT_PENDING.to_string());
    let item = write_capture_with_status(paths, &req, space, auto_tags, confidence, status)?;
    BrainIndex::open(&paths.index_db)?.upsert_capture(&item)?;
    Ok(CaptureOutcome {
        item,
        runner_up_space,
    })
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

    fn serde_yaml_frontmatter() -> engram_protocol::CaptureFrontmatter {
        serde_json::from_value(serde_json::json!({
            "id": "01X", "type": "link", "title": "https://youtu.be/abc",
            "source_url": "https://youtu.be/abc", "captured_at": "2025-01-01T00:00:00Z",
            "space": "inbox", "intent": "watch later"
        }))
        .unwrap()
    }
}
