//! Shared capture pipeline (enrich → classify → write → index) used by the CLI,
//! the daemon HTTP API and the MCP server.

use crate::classifier::{build_classifier, ClassifyInput};
use crate::enrich::{enrich_url, EnrichedContent};
use crate::sqlite::BrainIndex;
use anyhow::Result;
use engram_core::{
    count_words, detect_capture_type, extract_domain, extract_url_from_content,
    refresh_derived_metadata, sanitize_attachment_ext, write_capture, VaultPaths,
};
use engram_protocol::{CaptureItem, CaptureRequest, CaptureType, EngramConfig, SearchHit};

pub struct CaptureOutcome {
    pub item: CaptureItem,
    pub runner_up_space: Option<String>,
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
    let url = req
        .source_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extract_url_from_content(&req.content));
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
                    content: req.content.clone(),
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

/// Existing active capture of the same link, if any.
pub fn find_duplicate(index: &BrainIndex, req: &CaptureRequest) -> Result<Option<SearchHit>> {
    let url = req
        .source_url
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| extract_url_from_content(&req.content));
    match url {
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

    if let Some(t) = enriched.title {
        if is_noisy_title(&fm.title, &url) || fm.title.len() < 4 || fm.title == fm.intent {
            fm.title = t;
        }
    }
    if fm.author.is_none() {
        fm.author = enriched.author;
    }
    if let Some(st) = enriched.suggested_type {
        if matches!(fm.capture_type, CaptureType::Link | CaptureType::Note) || fm.capture_type == st {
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

    fn serde_yaml_frontmatter() -> engram_protocol::CaptureFrontmatter {
        serde_json::from_value(serde_json::json!({
            "id": "01X", "type": "link", "title": "https://youtu.be/abc",
            "source_url": "https://youtu.be/abc", "captured_at": "2025-01-01T00:00:00Z",
            "space": "inbox", "intent": "watch later"
        }))
        .unwrap()
    }
}
