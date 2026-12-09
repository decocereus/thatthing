use crate::config::VaultPaths;
use crate::fs_util::{FileLock, SymlinkPolicy, atomic_write, collapse_whitespace, truncate_chars};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use engram_protocol::{
    CaptureFrontmatter, CaptureItem, CaptureLink, CaptureRequest, CaptureType, LinkTargetKind,
};
use std::borrow::Cow;
use std::fs;
use std::path::{Component, Path};
use ulid::Ulid;
use url::Url;
use walkdir::WalkDir;

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// Deterministically infer capture type from URL, attachment, or raw content.
pub fn detect_capture_type(
    source_url: Option<&str>,
    attachment_path: Option<&str>,
    content: &str,
) -> CaptureType {
    if let Some(att) = attachment_path {
        let lower = att.to_ascii_lowercase();
        if lower.ends_with(".png")
            || lower.ends_with(".jpg")
            || lower.ends_with(".jpeg")
            || lower.ends_with(".webp")
            || lower.ends_with(".gif")
        {
            return CaptureType::Screenshot;
        }
        if lower.ends_with(".mp4") || lower.ends_with(".mov") || lower.ends_with(".webm") {
            return CaptureType::Video;
        }
    }

    let url_candidate = source_url.or_else(|| {
        let trimmed = content.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            Some(trimmed.split_whitespace().next().unwrap_or(trimmed))
        } else {
            None
        }
    });

    if let Some(raw_url) = url_candidate {
        if let Ok(parsed) = Url::parse(raw_url) {
            let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
            let path = parsed.path().to_ascii_lowercase();
            if host_matches(&host, "youtube.com")
                || host == "youtu.be"
                || host_matches(&host, "vimeo.com")
                || host_matches(&host, "loom.com")
                || host_matches(&host, "tiktok.com")
                || (host_matches(&host, "instagram.com") && path.contains("/reel"))
                || path.ends_with(".mp4")
                || path.ends_with(".mov")
            {
                return CaptureType::Video;
            }
            if host_matches(&host, "x.com")
                || host_matches(&host, "twitter.com")
                || host_matches(&host, "threads.net")
                || host_matches(&host, "bsky.app")
            {
                return CaptureType::Tweet;
            }
            return CaptureType::Link;
        }
    }

    CaptureType::Note
}

/// Extract a clean URL if `source_url` wasn't explicitly set but content starts with one.
pub fn extract_url_from_content(content: &str) -> Option<String> {
    let trimmed = content.trim();
    for token in trimmed.split_whitespace() {
        if (token.starts_with("http://") || token.starts_with("https://"))
            && Url::parse(token).is_ok()
        {
            return Some(token.to_string());
        }
    }
    None
}

/// Derive a concise title if none was explicitly provided.
pub fn derive_title(
    title: Option<&str>,
    intent: &str,
    content: &str,
    source_url: Option<&str>,
) -> String {
    if let Some(t) = title.map(str::trim).filter(|t| !t.is_empty()) {
        return t.to_string();
    }
    let intent = intent.trim();
    if !intent.is_empty() {
        return truncate_chars(intent, 80);
    }
    if let Some(first_line) = content.lines().map(str::trim).find(|l| !l.is_empty())
        && !first_line.starts_with("http://")
        && !first_line.starts_with("https://")
    {
        return truncate_chars(first_line, 80);
    }
    if let Some(u) = source_url {
        if let Ok(parsed) = Url::parse(u) {
            let host = parsed.host_str().unwrap_or("link");
            let path = parsed.path().trim_matches('/');
            if path.is_empty() {
                return host.to_string();
            }
            return truncate_chars(&format!("{host}/{path}"), 80);
        }
    }
    "Untitled Capture".to_string()
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.chars() {
        if out.len() >= 60 {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

const MAX_GROUP_DEPTH: usize = 6;
const MAX_GROUP_CHARS: usize = 120;
const MAX_MEDIA_CATEGORY_CHARS: usize = 32;

/// Clean a nested group path (`" Storytelling//Hooks/ "` → `storytelling/hooks`).
///
/// Normalize tags: trim whitespace, strip leading `#`, lowercase, deduplicate, and sort.
pub fn normalize_tags(tags: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = tags
        .into_iter()
        .map(|t| t.trim().trim_start_matches('#').to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Each segment is slugified (`a-z0-9-`). Duplicate and edge slashes are dropped. `None` for an
/// empty path, a `..` segment, or a segment with nothing usable in it. Deeper paths keep their
/// first 6 segments, and segments that would pass 120 characters are dropped.
pub fn normalize_group_path(raw: &str) -> Option<String> {
    let mut segments = Vec::new();
    for segment in raw
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if segment == ".." || segment == "." {
            return None;
        }
        let slug = slugify(segment);
        if slug.is_empty() {
            return None;
        }
        segments.push(slug);
    }
    let mut out = String::new();
    for slug in segments.into_iter().take(MAX_GROUP_DEPTH) {
        let extra = if out.is_empty() {
            slug.len()
        } else {
            slug.len() + 1
        };
        if out.len() + extra > MAX_GROUP_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(&slug);
    }
    (!out.is_empty()).then_some(out)
}

/// Clean a media category to a short lowercase slug (`"UI Design"` → `ui-design`).
pub fn normalize_media_category(raw: &str) -> Option<String> {
    let slug = slugify(raw);
    let capped: String = slug.chars().take(MAX_MEDIA_CATEGORY_CHARS).collect();
    let capped = capped.trim_end_matches('-').to_string();
    (!capped.is_empty()).then_some(capped)
}

/// Trim a link's target, normalize a space target to its slug, and clamp its weight to `[0, 1]`.
/// `None` when there is no target left.
pub fn sanitize_link(mut link: CaptureLink) -> Option<CaptureLink> {
    link.target = match link.target_kind {
        LinkTargetKind::Capture => link.target.trim().to_string(),
        LinkTargetKind::Space => slugify(link.target.trim()),
    };
    if link.target.is_empty() {
        return None;
    }
    link.reason = link
        .reason
        .map(|r| collapse_whitespace(&r))
        .filter(|r| !r.is_empty())
        .map(|r| truncate_chars(&r, 200));
    link.weight = if link.weight.is_finite() {
        link.weight.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Some(link)
}

/// Merge `incoming` links into `existing`, one link per `(target, target_kind)`.
///
/// A link replaces an existing one to the same target only if its source ranks at least as
/// high (`user` > `agent` > `auto`): `auto` never touches `agent` or `user` links, `agent`
/// never touches `user` links, and `user` can update anything. Nothing is ever removed.
/// Returns whether `existing` changed.
pub fn merge_links(existing: &mut Vec<CaptureLink>, incoming: Vec<CaptureLink>) -> bool {
    let mut changed = false;
    for link in incoming.into_iter().filter_map(sanitize_link) {
        match existing
            .iter_mut()
            .find(|e| e.target == link.target && e.target_kind == link.target_kind)
        {
            Some(current) => {
                if link.source.rank() >= current.source.rank() && *current != link {
                    *current = link;
                    changed = true;
                }
            }
            None => {
                existing.push(link);
                changed = true;
            }
        }
    }
    changed
}

/// Remove links to `target` (of `kind`, or any kind when `None`). Returns whether any was removed.
pub fn remove_link(
    existing: &mut Vec<CaptureLink>,
    target: &str,
    kind: Option<LinkTargetKind>,
) -> bool {
    let target = target.trim();
    let target_slug = slugify(target);
    let before = existing.len();
    existing.retain(|l| {
        let kind_matches = kind.is_none_or(|k| k == l.target_kind);
        let target_matches = match l.target_kind {
            LinkTargetKind::Capture => l.target == target,
            LinkTargetKind::Space => l.target == target || l.target == target_slug,
        };
        !(kind_matches && target_matches)
    });
    existing.len() != before
}

pub fn render_capture_markdown(frontmatter: &CaptureFrontmatter, body: &str) -> Result<String> {
    let yaml = serde_yaml::to_string(frontmatter)?;
    let yaml_trimmed = yaml.trim_start_matches("---\n").trim_end();
    Ok(format!("---\n{yaml_trimmed}\n---\n\n{}\n", body.trim_end()))
}

pub fn parse_capture_markdown(raw: &str, rel_path: impl Into<String>) -> Result<CaptureItem> {
    let normalized: Cow<'_, str> = if raw.contains('\r') {
        Cow::Owned(raw.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(raw)
    };
    let rest = normalized
        .strip_prefix("---\n")
        .context("capture markdown missing YAML frontmatter start")?;
    let (yaml_part, body_part) = rest
        .split_once("\n---\n")
        .or_else(|| rest.strip_suffix("\n---").map(|y| (y, "")))
        .context("capture markdown missing YAML frontmatter terminator")?;

    let frontmatter: CaptureFrontmatter =
        serde_yaml::from_str(yaml_part).context("failed to parse capture frontmatter YAML")?;

    Ok(CaptureItem {
        frontmatter,
        body: body_part.trim_start_matches('\n').trim_end().to_string(),
        rel_path: rel_path.into(),
    })
}

/// Hard cap on attachment size (40 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 40 * 1024 * 1024;
const MAX_INLINE_ATTACHMENT_BYTES: usize = MAX_ATTACHMENT_BYTES;
const MAX_BASE64_PAYLOAD_BYTES: usize = (MAX_INLINE_ATTACHMENT_BYTES / 3 + 2) * 4;

/// Query parameters that only track where a link was shared from.
fn is_tracking_param(host: &str, key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.starts_with("utm_")
        || (k == "s" && host == "x.com")
        || matches!(
            k.as_str(),
            "fbclid"
                | "gclid"
                | "dclid"
                | "msclkid"
                | "si"
                | "igshid"
                | "mc_cid"
                | "mc_eid"
                | "ref_src"
                | "ref_url"
                | "feature"
        )
}

/// Normalize a URL so the same link shared from different apps dedups to one key.
///
/// Lowercases the host, drops `www.`, folds `http`→`https`, `twitter.com`→`x.com`,
/// `youtu.be/<id>`→`youtube.com/watch?v=<id>`, strips tracking params
/// (`utm_*`, `fbclid`, `gclid`, `si`, …), fragments, and trailing slashes.
pub fn normalize_url_for_dedup(raw: &str) -> String {
    let trimmed = raw.trim();
    let Ok(parsed) = Url::parse(trimmed) else {
        return trimmed.trim_end_matches('/').to_ascii_lowercase();
    };
    let mut host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if let Some(rest) = host.strip_prefix("www.") {
        host = rest.to_string();
    }
    if let Some(rest) = host.strip_prefix("m.") {
        host = rest.to_string();
    }
    if matches!(
        host.as_str(),
        "twitter.com" | "mobile.twitter.com" | "mobile.x.com"
    ) {
        host = "x.com".into();
    }

    let mut path = parsed.path().to_string();
    let mut pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !is_tracking_param(&host, k))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if host == "youtu.be" {
        let vid = path.trim_matches('/').to_string();
        if !vid.is_empty() {
            host = "youtube.com".into();
            path = "/watch".into();
            pairs.retain(|(k, _)| k != "v");
            pairs.insert(0, ("v".into(), vid));
        }
    } else if host == "youtube.com" {
        if let Some(id) = path.strip_prefix("/shorts/") {
            let id = id.trim_matches('/').to_string();
            if !id.is_empty() {
                path = "/watch".into();
                pairs.retain(|(k, _)| k != "v");
                pairs.insert(0, ("v".into(), id));
            }
        }
        // Playback position doesn't change which video it is.
        pairs.retain(|(k, _)| k != "t");
    }
    pairs.sort();

    let path = path.trim_end_matches('/');
    let scheme = match parsed.scheme() {
        "http" | "https" => "https",
        other => other,
    };
    let mut out = format!("{scheme}://{host}");
    if let Some(port) = parsed.port() {
        if !(scheme == "https" && port == 443) {
            out.push_str(&format!(":{port}"));
        }
    }
    out.push_str(path);
    if !pairs.is_empty() {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .finish();
        out.push('?');
        out.push_str(&query);
    }
    out
}

/// Bare lowercase domain (no `www.`) for display chips, e.g. `youtube.com`.
pub fn extract_domain(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = match host {
        "youtu.be" | "m.youtube.com" => "youtube.com",
        "twitter.com" | "mobile.twitter.com" => "x.com",
        other => other,
    };
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Split `#hashtags` out of a free-form intent.
///
/// Returns the readable intent (trailing hashtag runs removed, inline `#word` → `word`)
/// and the clean lowercase tags.
pub fn split_intent_hashtags(intent: &str) -> (String, Vec<String>) {
    let words: Vec<&str> = intent.split_whitespace().collect();
    let tag_of = |w: &str| -> Option<String> {
        let rest = w.strip_prefix('#')?;
        let tag: String = rest
            .trim_end_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')'))
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect::<String>()
            .to_lowercase();
        if tag.chars().any(|c| c.is_alphabetic()) {
            Some(tag)
        } else {
            None
        }
    };

    let mut tags = Vec::new();
    let mut keep_until = words.len();
    while keep_until > 0 && tag_of(words[keep_until - 1]).is_some() {
        keep_until -= 1;
    }
    let mut readable = Vec::new();
    for (i, w) in words.iter().enumerate() {
        match tag_of(w) {
            Some(tag) => {
                tags.push(tag);
                if i < keep_until {
                    readable.push(w.trim_start_matches('#').to_string());
                }
            }
            None => readable.push((*w).to_string()),
        }
    }
    (readable.join(" "), tags)
}

/// Whitespace word count of a markdown body, ignoring bare URLs.
pub fn count_words(body: &str) -> usize {
    body.split_whitespace()
        .filter(|w| !w.starts_with("http://") && !w.starts_with("https://"))
        .filter(|w| w.chars().any(|c| c.is_alphanumeric()))
        .count()
}

/// Derive a clean 1–2 sentence excerpt (≤ 280 chars) from a capture body.
pub fn derive_summary(body: &str) -> Option<String> {
    let mut text = String::new();
    let mut in_fence = false;
    for line in body.lines() {
        let line = line.trim();
        if line.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence
            || line.is_empty()
            || line.starts_with('#')
            || line.starts_with("![")
            || ((line.starts_with("http://") || line.starts_with("https://"))
                && !line.contains(' '))
        {
            continue;
        }
        let mut cleaned = line
            .trim_start_matches(|c: char| matches!(c, '>' | '-' | '*' | '•'))
            .trim();
        // Strip a leading `[00:12]` transcript timestamp.
        if cleaned.starts_with('[') {
            if let Some(end) = cleaned.find(']') {
                let inner = &cleaned[1..end];
                if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit() || c == ':') {
                    cleaned = cleaned[end + 1..].trim();
                }
            }
        }
        if cleaned.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(cleaned);
        if text.len() > 600 {
            break;
        }
    }
    let text = collapse_whitespace(&text);
    if text.chars().count() < 12 {
        return None;
    }
    Some(first_sentences(&text, 2, 280))
}

/// Take up to `max_sentences` sentences, hard-capped at `max_chars` on a word boundary.
pub fn first_sentences(text: &str, max_sentences: usize, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut sentences = 0usize;
    let mut end_byte = trimmed.len();
    let mut char_count = 0usize;
    let mut iter = trimmed.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        char_count += 1;
        let next_is_ws = iter.peek().is_none_or(|(_, n)| n.is_whitespace());
        if matches!(ch, '.' | '!' | '?') && next_is_ws && char_count > 20 {
            sentences += 1;
            if sentences >= max_sentences {
                end_byte = idx + ch.len_utf8();
                break;
            }
        }
    }
    let slice = trimmed[..end_byte].trim_end();
    if slice.chars().count() <= max_chars {
        return slice.to_string();
    }
    let mut cut: String = slice.chars().take(max_chars).collect();
    if let Some(sp) = cut.rfind(' ')
        && sp >= cut.len().saturating_sub(80)
    {
        cut.truncate(sp);
    }
    format!(
        "{}…",
        cut.trim_end_matches(|c: char| c == ',' || c == ';' || c == ':')
    )
}

/// Heading of the body section that holds text read out of a screenshot.
pub const OCR_HEADING: &str = "## Text in Image";
const MAX_OCR_CHARS: usize = 20_000;

/// Normalize OCR output: trim each line, keep at most one blank line between blocks,
/// and cap the length. `None` when nothing readable is left.
pub fn clean_ocr_text(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut pending_blank = false;
    for line in raw.lines().map(str::trim) {
        if line.is_empty() || line == OCR_HEADING {
            pending_blank = !out.is_empty();
            continue;
        }
        if !out.is_empty() {
            out.push_str(if pending_blank { "\n\n" } else { "\n" });
        }
        pending_blank = false;
        out.push_str(line);
    }
    if out.is_empty() {
        return None;
    }
    if out.chars().count() > MAX_OCR_CHARS {
        let mut cut: String = out.chars().take(MAX_OCR_CHARS).collect();
        if let Some(sp) = cut.rfind(char::is_whitespace) {
            if sp >= cut.len().saturating_sub(200) {
                cut.truncate(sp);
            }
        }
        out = format!("{}…", cut.trim_end());
    }
    Some(out)
}

/// Whether a capture body already has a `## Text in Image` section.
pub fn has_ocr_section(body: &str) -> bool {
    body.lines().any(|l| l.trim() == OCR_HEADING)
}

/// Add a `## Text in Image` section with `ocr` to a capture body.
///
/// The section goes below the user's note. A body that is only a placeholder (empty, the
/// intent repeated, or the bare word "Screenshot") is replaced by the section. Returns
/// `None` when there is nothing to add or the body already has the section.
pub fn merge_ocr_text(body: &str, intent: &str, ocr: &str) -> Option<String> {
    if has_ocr_section(body) {
        return None;
    }
    let section = format!("{OCR_HEADING}\n\n{}", clean_ocr_text(ocr)?);
    let note = body.trim();
    let placeholder =
        note.is_empty() || note == intent.trim() || note.eq_ignore_ascii_case("screenshot");
    Some(if placeholder {
        section
    } else {
        format!("{note}\n\n{section}")
    })
}

/// Map an arbitrary extension to the small set of attachment types Engram stores.
pub fn sanitize_attachment_ext(raw: &str) -> &'static str {
    let cleaned: String = raw
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    match cleaned.as_str() {
        "png" => "png",
        "jpg" => "jpg",
        "jpeg" => "jpeg",
        "webp" => "webp",
        "gif" => "gif",
        "pdf" => "pdf",
        _ => "bin",
    }
}

fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "gif")
}

const CAPTURE_LOCK_STRIPES: usize = 64;

/// Cross-process striped write lock for one capture ID (`<vault>/.engram/locks/cap-<stripe>.lock`).
/// Serializes both intra-process threads and separate OS processes (daemon, CLI, stdio MCP)
/// across read-modify-write and delete of a capture's file and index row.
pub fn capture_write_lock(paths: &VaultPaths, id: &str) -> Result<FileLock> {
    let stripe = id
        .bytes()
        .fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize))
        % CAPTURE_LOCK_STRIPES;
    FileLock::acquire(
        &paths
            .local_state_dir
            .join("locks")
            .join(format!("cap-{stripe}.lock")),
    )
}

/// Write a new capture file to `<vault>/captures/<ulid>-<slug>.md`.
pub fn write_capture(
    paths: &VaultPaths,
    req: &CaptureRequest,
    resolved_space: String,
    resolved_tags: Vec<String>,
    confidence: f32,
) -> Result<CaptureItem> {
    write_capture_with_status(paths, req, resolved_space, resolved_tags, confidence, None)
}

/// [`write_capture`] with an initial `enrichment_status` (e.g. `pending` for background enrichment).
pub fn write_capture_with_status(
    paths: &VaultPaths,
    req: &CaptureRequest,
    resolved_space: String,
    resolved_tags: Vec<String>,
    confidence: f32,
    enrichment_status: Option<String>,
) -> Result<CaptureItem> {
    if !paths.captures_dir.exists() || !paths.attachments_dir.exists() {
        paths.ensure_dirs()?;
    }

    let id = Ulid::new().to_string();
    let source_url = req
        .source_url
        .clone()
        .filter(|u| !u.trim().is_empty())
        .or_else(|| extract_url_from_content(&req.content));

    // Inline attachment bytes (pasted screenshot / dropped file) take precedence over a path.
    let mut inline_ext: Option<&'static str> = None;
    let mut attachment_rel: Option<String> = None;
    let mut written_attachment: Option<std::path::PathBuf> = None;
    if let Some(b64) = req
        .attachment_base64
        .as_deref()
        .filter(|b| !b.trim().is_empty())
    {
        use base64::Engine;
        let payload = b64.trim();
        let payload = payload
            .split_once(";base64,")
            .map(|(_, data)| data)
            .unwrap_or(payload);
        if payload.len() > MAX_BASE64_PAYLOAD_BYTES {
            bail!(
                "attachment too large (exceeds {} bytes limit)",
                MAX_INLINE_ATTACHMENT_BYTES
            );
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload.as_bytes())
            .or_else(|_| {
                base64::engine::general_purpose::STANDARD_NO_PAD.decode(payload.as_bytes())
            })
            .context("attachment_base64 is not valid base64")?;
        if bytes.len() > MAX_INLINE_ATTACHMENT_BYTES {
            bail!("attachment too large ({} bytes)", bytes.len());
        }
        let ext = sanitize_attachment_ext(req.attachment_ext.as_deref().unwrap_or("bin"));
        let file_name = format!("{id}.{ext}");
        let dst = paths.attachments_dir.join(&file_name);
        atomic_write(&dst, &bytes, None, SymlinkPolicy::Reject)
            .with_context(|| format!("failed to write attachment {}", dst.display()))?;
        inline_ext = Some(ext);
        attachment_rel = Some(format!("attachments/{file_name}"));
        written_attachment = Some(dst);
    } else if let Some(att) = &req.attachment_path {
        let src = Path::new(att);
        let meta = fs::metadata(src)
            .with_context(|| format!("attachment path does not exist: {}", src.display()))?;
        if !meta.is_file() {
            bail!("attachment path is not a regular file: {}", src.display());
        }
        if meta.len() as usize > MAX_INLINE_ATTACHMENT_BYTES {
            bail!("attachment too large ({} bytes)", meta.len());
        }
        let ext =
            sanitize_attachment_ext(src.extension().and_then(|e| e.to_str()).unwrap_or("bin"));
        let file_name = format!("{id}.{ext}");
        let dst = paths.attachments_dir.join(&file_name);
        let bytes = fs::read(src)
            .with_context(|| format!("failed to read attachment {}", src.display()))?;
        if bytes.len() > MAX_INLINE_ATTACHMENT_BYTES {
            bail!("attachment too large ({} bytes)", bytes.len());
        }
        atomic_write(&dst, &bytes, None, SymlinkPolicy::Reject)
            .with_context(|| format!("failed to copy attachment {}", src.display()))?;
        attachment_rel = Some(format!("attachments/{file_name}"));
        written_attachment = Some(dst);
    }

    let capture_type = req.capture_type.clone().unwrap_or_else(|| {
        if inline_ext.is_some_and(is_image_ext) {
            return CaptureType::Screenshot;
        }
        detect_capture_type(
            source_url.as_deref(),
            attachment_rel.as_deref(),
            &req.content,
        )
    });

    let (clean_intent, intent_tags) = split_intent_hashtags(&req.intent);
    let title = derive_title(
        req.title.as_deref(),
        &clean_intent,
        &req.content,
        source_url.as_deref(),
    );

    let mut tags = req.tags.clone();
    // A `#space-slug` hashtag routes the capture (classifier); don't also keep it as a tag.
    tags.extend(intent_tags.into_iter().filter(|t| t != &resolved_space));
    tags.extend(resolved_tags);
    tags.iter_mut()
        .for_each(|t| *t = t.trim().trim_start_matches('#').to_lowercase());
    tags.retain(|t| !t.is_empty());
    tags.sort();
    tags.dedup();

    let content = req.content.trim();
    let ocr_intent = if content == req.intent.trim() {
        req.intent.as_str()
    } else {
        clean_intent.as_str()
    };
    let body = req
        .ocr_text
        .as_deref()
        .and_then(|ocr| merge_ocr_text(content, ocr_intent, ocr))
        .unwrap_or_else(|| content.to_string());
    let word_count = count_words(&body);
    let summary = req
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| first_sentences(&collapse_whitespace(s), 2, 320))
        .or_else(|| derive_summary(&body));

    let mut frontmatter = CaptureFrontmatter {
        id: id.clone(),
        capture_type,
        title: title.clone(),
        author: req.author.clone().filter(|a| !a.trim().is_empty()),
        domain: source_url.as_deref().and_then(extract_domain),
        source_url,
        attachment_path: attachment_rel,
        captured_at: Utc::now(),
        space: resolved_space,
        intent: clean_intent,
        tags,
        confidence,
        status: "active".into(),
        thumbnail_url: req.thumbnail_url.clone().filter(|u| !u.trim().is_empty()),
        duration_secs: req.duration_secs.filter(|d| *d > 0),
        word_count: (word_count > 0).then_some(word_count),
        summary,
        pinned: false,
        enrichment_status,
        group: req.group.as_deref().and_then(normalize_group_path),
        media_category: req
            .media_category
            .as_deref()
            .and_then(normalize_media_category),
        links: Vec::new(),
        handoffs: Vec::new(),
    };
    merge_links(
        &mut frontmatter.links,
        req.links
            .iter()
            .filter(|l| !(l.target_kind == LinkTargetKind::Capture && l.target.trim() == id))
            .cloned()
            .collect(),
    );

    let slug = slugify(&title);
    let file_name = if slug.is_empty() {
        format!("{id}.md")
    } else {
        format!("{id}-{slug}.md")
    };
    let rel_path = format!("captures/{file_name}");
    let full_path = paths.root.join(&rel_path);

    let rendered = match render_capture_markdown(&frontmatter, &body) {
        Ok(r) => r,
        Err(e) => {
            if let Some(att) = written_attachment {
                let _ = fs::remove_file(att);
            }
            return Err(e);
        }
    };
    if let Err(e) = atomic_write(
        &full_path,
        rendered.as_bytes(),
        None,
        SymlinkPolicy::Replace,
    ) {
        if let Some(att) = written_attachment {
            let _ = fs::remove_file(att);
        }
        return Err(e).with_context(|| format!("failed to write capture {}", full_path.display()));
    }

    Ok(CaptureItem {
        frontmatter,
        body,
        rel_path,
    })
}

/// Recompute body-derived metadata (`word_count`, auto `summary`, `domain`) after an edit.
pub fn refresh_derived_metadata(item: &mut CaptureItem, previous_body: Option<&str>) {
    let wc = count_words(&item.body);
    item.frontmatter.word_count = (wc > 0).then_some(wc);
    if item.frontmatter.domain.is_none() {
        item.frontmatter.domain = item
            .frontmatter
            .source_url
            .as_deref()
            .and_then(extract_domain);
    }
    // Replace the summary only if it was auto-derived from the old body (or missing).
    let was_auto = match (&item.frontmatter.summary, previous_body) {
        (None, _) => true,
        (Some(existing), Some(prev)) => derive_summary(prev).as_deref() == Some(existing.as_str()),
        (Some(_), None) => false,
    };
    if was_auto {
        item.frontmatter.summary = derive_summary(&item.body);
    }
}

/// Parse one capture markdown file at an absolute path inside the vault.
pub fn load_capture_file(paths: &VaultPaths, path: &Path) -> Result<CaptureItem> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read capture {}", path.display()))?;
    let rel = path
        .strip_prefix(&paths.root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    parse_capture_markdown(&raw, rel)
}

/// Load one capture at a validated vault-relative path (`captures/...`). Returns `Ok(None)` if missing.
pub fn read_capture_at(paths: &VaultPaths, rel_path: &str) -> Result<Option<CaptureItem>> {
    let p = Path::new(rel_path);
    if p.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Ok(None);
    }
    let full = paths.root.join(p);
    if !full.is_file() {
        return Ok(None);
    }
    load_capture_file(paths, &full).map(Some)
}

/// Remove a resolved capture's files on disk. Caller MUST hold `capture_write_lock(paths, &item.frontmatter.id)`.
pub fn remove_capture_files_unlocked(
    paths: &VaultPaths,
    item: &CaptureItem,
) -> Result<Option<CaptureItem>> {
    let md_path = paths.root.join(&item.rel_path);
    if !md_path.exists() {
        // Another writer removed it after we resolved the ID.
        return Ok(None);
    }
    fs::remove_file(&md_path)
        .with_context(|| format!("failed to delete capture {}", md_path.display()))?;
    if let Some(att) = item.frontmatter.attachment_path.as_deref() {
        if let Some(file_name) = att.strip_prefix("attachments/") {
            let safe = !file_name.is_empty()
                && !file_name.contains('/')
                && !file_name.contains('\\')
                && !file_name.contains("..");
            if safe {
                let att_path = paths.attachments_dir.join(file_name);
                if att_path.is_file() {
                    let _ = fs::remove_file(att_path);
                }
            }
        }
    }
    Ok(Some(item.clone()))
}

/// Returns `true` for sync conflict copies (`*.conflict-*`) and in-flight atomic temp files
/// (`*.engram-tmp-*`) that must never be indexed as live captures or synced.
pub fn is_auxiliary_capture_file(path: &str) -> bool {
    path.contains(".conflict-") || path.contains(".engram-tmp-")
}

pub fn list_captures(paths: &VaultPaths) -> Result<Vec<CaptureItem>> {
    if !paths.captures_dir.exists() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    for entry in WalkDir::new(&paths.captures_dir)
        .min_depth(1)
        .max_depth(3)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let rel = path
            .strip_prefix(&paths.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        if is_auxiliary_capture_file(&rel) {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(item) = parse_capture_markdown(&raw, rel) {
                items.push(item);
            }
        }
    }
    items.sort_by(|a, b| b.frontmatter.captured_at.cmp(&a.frontmatter.captured_at));
    Ok(items)
}

/// Find a capture by exact ID, or by a prefix that matches exactly one capture.
///
/// Fast-paths standard `<id>-<slug>.md` filenames in `captures/` in O(1) file reads before
/// falling back to a full vault scan for hand-renamed or nested files.
pub fn read_capture_by_id(paths: &VaultPaths, id: &str) -> Result<Option<CaptureItem>> {
    let target = id.trim();
    if target.is_empty() {
        return Ok(None);
    }
    if let Ok(rd) = fs::read_dir(&paths.captures_dir) {
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !name_str.ends_with(".md") || is_auxiliary_capture_file(name_str) {
                continue;
            }
            if name_str.starts_with(target)
                && name_str
                    .as_bytes()
                    .get(target.len())
                    .is_some_and(|&b| b == b'-' || b == b'.')
                && let Ok(item) = load_capture_file(paths, &entry.path())
                && item.frontmatter.id == target
            {
                return Ok(Some(item));
            }
        }
    }
    let mut prefix_match: Option<CaptureItem> = None;
    let mut ambiguous = false;
    for item in list_captures(paths)? {
        if item.frontmatter.id == target {
            return Ok(Some(item));
        }
        if item.frontmatter.id.starts_with(target) {
            if prefix_match.is_some() {
                ambiguous = true;
            } else {
                prefix_match = Some(item);
            }
        }
    }
    Ok(if ambiguous { None } else { prefix_match })
}

/// Persist edits to an existing capture's frontmatter and/or body back to its markdown file atomically.
pub fn save_capture_item(paths: &VaultPaths, item: &CaptureItem) -> Result<()> {
    let full_path = paths.root.join(&item.rel_path);
    let rendered = render_capture_markdown(&item.frontmatter, &item.body)?;
    atomic_write(
        &full_path,
        rendered.as_bytes(),
        None,
        SymlinkPolicy::Replace,
    )
    .with_context(|| format!("failed to save capture {}", full_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::init_vault;
    use tempfile::TempDir;

    #[test]
    fn url_detection_and_rich_metadata_roundtrip() {
        assert_eq!(
            detect_capture_type(Some("https://bloom.com/pricing"), None, ""),
            CaptureType::Link,
            "bloom.com must not match loom.com"
        );
        assert_eq!(
            detect_capture_type(Some("https://www.loom.com/share/abc"), None, ""),
            CaptureType::Video
        );
        assert_eq!(
            extract_url_from_content("https://www.youtube.com/watch?v=dQw4w9WgXcQ\nAmazing hook")
                .as_deref(),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        );

        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);

        let req = CaptureRequest {
            content: "Great breakdown of retention hooks. The first three seconds decide everything for short-form video. Second sentence here.".into(),
            intent: "use this #hook pattern for edits #Editing #short-form".into(),
            source_url: Some("https://www.YouTube.com/watch?v=abc&utm_source=x".into()),
            thumbnail_url: Some("https://i.ytimg.com/vi/abc/hqdefault.jpg".into()),
            duration_secs: Some(321),
            ..Default::default()
        };
        let item = write_capture(&paths, &req, "video-editing".into(), vec![], 0.9).unwrap();
        let fm = &item.frontmatter;
        assert_eq!(fm.capture_type, CaptureType::Video);
        assert_eq!(fm.intent, "use this hook pattern for edits");
        for t in ["hook", "editing", "short-form"] {
            assert!(
                fm.tags.contains(&t.to_string()),
                "missing tag {t}: {:?}",
                fm.tags
            );
        }
        assert_eq!(fm.domain.as_deref(), Some("youtube.com"));
        assert_eq!(fm.duration_secs, Some(321));
        assert!(fm.word_count.unwrap() >= 15);
        let summary = fm.summary.as_deref().unwrap();
        assert!(summary.starts_with("Great breakdown"));
        assert!(!summary.contains("Second sentence"));
        assert!(!fm.pinned);

        let loaded = read_capture_by_id(&paths, &fm.id).unwrap().unwrap();
        assert_eq!(loaded.frontmatter.thumbnail_url, fm.thumbnail_url);
        assert_eq!(loaded.frontmatter.summary, fm.summary);
    }

    #[test]
    fn inline_base64_screenshot_is_stored_and_deleted() {
        use base64::Engine;
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let png = [0x89u8, b'P', b'N', b'G', 1, 2, 3];
        let req = CaptureRequest {
            content: "pricing page layout".into(),
            intent: "ui reference".into(),
            attachment_base64: Some(base64::engine::general_purpose::STANDARD.encode(png)),
            attachment_ext: Some("../../PNG".into()),
            ..Default::default()
        };
        let item = write_capture(&paths, &req, "building".into(), vec![], 1.0).unwrap();
        assert_eq!(item.frontmatter.capture_type, CaptureType::Screenshot);
        let rel = item.frontmatter.attachment_path.clone().unwrap();
        assert_eq!(rel, format!("attachments/{}.png", item.frontmatter.id));
        let att = paths.root.join(&rel);
        assert_eq!(fs::read(&att).unwrap(), png);

        let _lock = capture_write_lock(&paths, &item.frontmatter.id).unwrap();
        let deleted = remove_capture_files_unlocked(&paths, &item)
            .unwrap()
            .unwrap();
        assert_eq!(deleted.frontmatter.id, item.frontmatter.id);
        assert!(!att.exists());
        assert!(!paths.root.join(&item.rel_path).exists());
        assert!(
            remove_capture_files_unlocked(&paths, &item)
                .unwrap()
                .is_none()
        );
        assert!(read_capture_by_id(&paths, "").unwrap().is_none());
    }

    #[test]
    fn url_normalization_dedups_share_variants() {
        let a = normalize_url_for_dedup("https://youtu.be/dQw4w9WgXcQ?si=abc123");
        let b = normalize_url_for_dedup(
            "http://www.youtube.com/watch?v=dQw4w9WgXcQ&utm_source=share&t=42",
        );
        assert_eq!(a, b);
        assert_eq!(a, "https://youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(
            normalize_url_for_dedup("https://twitter.com/jack/status/20?s=20"),
            normalize_url_for_dedup("https://x.com/jack/status/20/")
        );
        assert_eq!(
            normalize_url_for_dedup("https://Example.com/Post/?fbclid=1&gclid=2&page=2#top"),
            "https://example.com/Post?page=2"
        );
        // Query param `s` is preserved on non-X sites (e.g. search queries) and params are canonicalized.
        assert_ne!(
            normalize_url_for_dedup("https://blog.example.com/?s=rust"),
            normalize_url_for_dedup("https://blog.example.com/?s=python")
        );
        assert_eq!(
            normalize_url_for_dedup("https://example.com/p?b=2&a=1"),
            normalize_url_for_dedup("http://example.com:443/p/?a=1&b=2")
        );
        assert_eq!(
            extract_domain("https://www.Example.com/a"),
            Some("example.com".into())
        );
        assert_eq!(extract_domain("not a url"), None);
    }

    #[test]
    fn ocr_text_is_cleaned_and_merged_once() {
        assert_eq!(clean_ocr_text("  \n \t\n"), None);
        assert_eq!(
            clean_ocr_text("  Line one  \n\n\n\n  Line two\n## Text in Image\nLine three \n"),
            Some("Line one\n\nLine two\n\nLine three".into())
        );
        let long = "word ".repeat(MAX_OCR_CHARS);
        let capped = clean_ocr_text(&long).unwrap();
        assert!(capped.chars().count() <= MAX_OCR_CHARS + 1 && capped.ends_with('…'));

        // Unspaced / CJK text with an early space must not collapse to the first word.
        let cjk = format!("序文 {}", "漢".repeat(MAX_OCR_CHARS + 50));
        let capped_cjk = clean_ocr_text(&cjk).unwrap();
        assert_eq!(capped_cjk.chars().count(), MAX_OCR_CHARS + 1);
        assert!(capped_cjk.ends_with('…'));

        // A user note stays on top; the section goes below it.
        let merged =
            merge_ocr_text("My note about hooks.", "hooks", "Retention Hook 04:12").unwrap();
        assert_eq!(
            merged,
            "My note about hooks.\n\n## Text in Image\n\nRetention Hook 04:12"
        );
        // A placeholder body (empty, the intent, or "Screenshot") becomes the section.
        for body in ["", "  ", "hooks", "Screenshot"] {
            assert_eq!(
                merge_ocr_text(body, "hooks", "Retention Hook").as_deref(),
                Some("## Text in Image\n\nRetention Hook"),
                "{body:?}"
            );
        }
        // Idempotent, and empty OCR changes nothing.
        assert_eq!(merge_ocr_text(&merged, "hooks", "Something else"), None);
        assert_eq!(merge_ocr_text("note", "", "   "), None);
    }

    #[test]
    fn screenshot_capture_with_ocr_text_gets_body_and_summary() {
        use base64::Engine;
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let req = CaptureRequest {
            content: "retention reference".into(),
            intent: "retention reference".into(),
            attachment_base64: Some(
                base64::engine::general_purpose::STANDARD.encode([0x89u8, b'P', b'N', b'G']),
            ),
            attachment_ext: Some("png".into()),
            ocr_text: Some(
                "Engram Creative Brain\nRetention Hook 04:12 keeps viewers past the first cut."
                    .into(),
            ),
            ..Default::default()
        };
        let item = write_capture(&paths, &req, "inbox".into(), vec![], 1.0).unwrap();
        assert!(
            item.body
                .starts_with("## Text in Image\n\nEngram Creative Brain")
        );
        assert!(item.frontmatter.word_count.unwrap() >= 10);
        assert!(
            item.frontmatter
                .summary
                .as_deref()
                .unwrap()
                .starts_with("Engram Creative Brain")
        );
        let on_disk = fs::read_to_string(paths.root.join(&item.rel_path)).unwrap();
        assert!(
            on_disk.contains("\n## Text in Image\n\nEngram Creative Brain\nRetention Hook 04:12")
        );

        // Hashtag intent strips cleanly and still recognizes placeholder content consistently with PATCH.
        let tagged_req = CaptureRequest {
            content: "pricing grid".into(),
            intent: "pricing grid #agency".into(),
            attachment_base64: Some(
                base64::engine::general_purpose::STANDARD.encode([0x89u8, b'P', b'N', b'G']),
            ),
            attachment_ext: Some("png".into()),
            ocr_text: Some("Enterprise tier $99/mo".into()),
            ..Default::default()
        };
        let tagged = write_capture(&paths, &tagged_req, "inbox".into(), vec![], 1.0).unwrap();
        assert_eq!(tagged.frontmatter.intent, "pricing grid");
        assert!(tagged.frontmatter.tags.contains(&"agency".to_string()));
        assert_eq!(tagged.body, "## Text in Image\n\nEnterprise tier $99/mo");
    }

    #[test]
    fn hashtag_only_intent_keeps_tags() {
        let (intent, tags) = split_intent_hashtags("#design #ui");
        assert_eq!(intent, "");
        assert_eq!(tags, vec!["design", "ui"]);
        let (intent, tags) = split_intent_hashtags("ranked #1 hook, #wow.");
        assert_eq!(intent, "ranked #1 hook,");
        assert_eq!(tags, vec!["wow"]);
    }

    #[test]
    fn list_captures_ignores_conflict_copies_and_temp_files() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let req = CaptureRequest {
            content: "live body".into(),
            intent: "live intent".into(),
            title: Some("Live Title".into()),
            ..Default::default()
        };
        let live = write_capture(&paths, &req, "inbox".into(), vec![], 1.0).unwrap();
        let live_raw = fs::read_to_string(paths.root.join(&live.rel_path)).unwrap();
        let conflict_raw = live_raw.replace("live body", "stale conflict body");
        // Write a conflict copy and a temp file carrying the exact same frontmatter.id.
        fs::write(
            paths.captures_dir.join(format!(
                "{}-live-title.conflict-mac-r1-deadbeef.md",
                live.frontmatter.id
            )),
            &conflict_raw,
        )
        .unwrap();
        fs::write(paths.captures_dir.join(".engram-tmp-123.md"), &conflict_raw).unwrap();

        let listed = list_captures(&paths).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].rel_path, live.rel_path);
        assert_eq!(listed[0].body, "live body");

        let read = read_capture_by_id(&paths, &live.frontmatter.id)
            .unwrap()
            .unwrap();
        assert_eq!(read.rel_path, live.rel_path);
        assert_eq!(read.body, "live body");
    }

    fn link(target: &str, source: engram_protocol::LinkSource, weight: f32) -> CaptureLink {
        CaptureLink {
            target: target.into(),
            target_kind: LinkTargetKind::Capture,
            reason: None,
            source,
            weight,
        }
    }

    #[test]
    fn group_paths_and_media_categories_normalize() {
        assert_eq!(
            normalize_group_path(" Storytelling//Hooks/ ").as_deref(),
            Some("storytelling/hooks")
        );
        assert_eq!(
            normalize_group_path("/a/b c/D_E/").as_deref(),
            Some("a/b-c/d-e")
        );
        assert_eq!(normalize_group_path("a\\b").as_deref(), Some("a/b"));
        for bad in ["", "  ", "///", "a/../b", "..", "a/./b", "a/!!!/b"] {
            assert_eq!(normalize_group_path(bad), None, "{bad:?}");
        }
        assert_eq!(
            normalize_group_path("1/2/3/4/5/6/7/8").as_deref(),
            Some("1/2/3/4/5/6")
        );
        let long = ["x".repeat(50), "y".repeat(50), "z".repeat(50)].join("/");
        let capped = normalize_group_path(&long).unwrap();
        assert_eq!(capped, format!("{}/{}", "x".repeat(50), "y".repeat(50)));
        assert!(capped.len() <= 120);

        assert_eq!(
            normalize_media_category(" UI Design ").as_deref(),
            Some("ui-design")
        );
        assert_eq!(normalize_media_category("!!"), None);
        assert!(
            normalize_media_category(&"long-category-".repeat(5))
                .unwrap()
                .len()
                <= 32
        );
        assert!(
            !normalize_media_category(&"long-category-".repeat(5))
                .unwrap()
                .ends_with('-')
        );
    }

    #[test]
    fn merge_links_respects_user_over_agent_over_auto() {
        use engram_protocol::LinkSource::{Agent, Auto, User};
        let mut links = vec![link("A", User, 1.0), link("B", Agent, 0.8)];

        // Auto never overwrites user or agent links, but adds new targets.
        assert!(merge_links(
            &mut links,
            vec![
                link("A", Auto, 0.9),
                link("B", Auto, 0.9),
                link("C", Auto, 0.7)
            ]
        ));
        assert_eq!(links.len(), 3);
        assert_eq!(links[0], link("A", User, 1.0));
        assert_eq!(links[1], link("B", Agent, 0.8));
        assert_eq!(links[2], link("C", Auto, 0.7));

        // Re-merging the same auto link is a no-op; a fresher auto weight updates it.
        assert!(!merge_links(&mut links, vec![link("C", Auto, 0.7)]));
        assert!(merge_links(&mut links, vec![link("C", Auto, 0.75)]));
        assert_eq!(links[2].weight, 0.75);

        // Agent can't overwrite user, but can take over an auto link.
        assert!(!merge_links(&mut links, vec![link("A", Agent, 0.1)]));
        assert!(merge_links(&mut links, vec![link("C", Agent, 1.0)]));
        assert_eq!(links[2].source, Agent);

        // User updates anything.
        assert!(merge_links(&mut links, vec![link("B", User, 0.5)]));
        assert_eq!(links[1], link("B", User, 0.5));

        // Space and capture targets with the same name are different links; junk is dropped.
        let space = CaptureLink {
            target_kind: LinkTargetKind::Space,
            target: " Video Editing ".into(),
            ..link("x", User, 5.0)
        };
        assert!(merge_links(&mut links, vec![space, link("  ", User, 1.0)]));
        assert_eq!(links.len(), 4);
        assert_eq!(links[3].target, "video-editing");
        assert_eq!(links[3].weight, 1.0);

        assert!(remove_link(
            &mut links,
            "video editing",
            Some(LinkTargetKind::Space)
        ));
        assert!(!remove_link(&mut links, "A", Some(LinkTargetKind::Space)));
        assert!(remove_link(&mut links, "A", None));
        assert_eq!(
            links.iter().map(|l| l.target.as_str()).collect::<Vec<_>>(),
            vec!["B", "C"]
        );
    }

    #[test]
    fn graph_fields_roundtrip_through_markdown() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let req = CaptureRequest {
            content: "Open on the payoff.".into(),
            intent: "hook reference".into(),
            group: Some("Storytelling / Hooks".into()),
            media_category: Some("Tweet".into()),
            links: vec![link("01TARGET", engram_protocol::LinkSource::User, 1.0)],
            ..Default::default()
        };
        let mut item = write_capture(&paths, &req, "video-editing".into(), vec![], 1.0).unwrap();
        assert_eq!(
            item.frontmatter.group.as_deref(),
            Some("storytelling/hooks")
        );
        assert_eq!(item.frontmatter.media_category.as_deref(), Some("tweet"));
        assert_eq!(item.frontmatter.links.len(), 1);

        item.frontmatter
            .handoffs
            .push(engram_protocol::CaptureHandoff {
                harness: "claude-code".into(),
                thread_id: Some("t-1".into()),
                thread_url: None,
                started_at: chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05Z")
                    .unwrap()
                    .with_timezone(&Utc),
            });
        item.frontmatter.links.push(CaptureLink {
            target: "building".into(),
            target_kind: LinkTargetKind::Space,
            reason: Some("same idea".into()),
            source: engram_protocol::LinkSource::Auto,
            weight: 0.875,
        });
        save_capture_item(&paths, &item).unwrap();
        let raw = fs::read_to_string(paths.root.join(&item.rel_path)).unwrap();
        assert!(raw.contains("group: storytelling/hooks"), "{raw}");
        assert!(raw.contains("media_category: tweet"), "{raw}");
        let loaded = read_capture_by_id(&paths, &item.frontmatter.id)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.frontmatter.group, item.frontmatter.group);
        assert_eq!(
            loaded.frontmatter.media_category,
            item.frontmatter.media_category
        );
        assert_eq!(loaded.frontmatter.links, item.frontmatter.links);
        assert_eq!(loaded.frontmatter.handoffs, item.frontmatter.handoffs);
        // Rendering what we parsed reproduces the file byte for byte.
        assert_eq!(
            render_capture_markdown(&loaded.frontmatter, &loaded.body).unwrap(),
            raw
        );

        // A hand-written link with only a target defaults to a user capture link of weight 1.
        let hand = "---\nid: 01H\ntype: note\ntitle: T\ncaptured_at: 2024-01-01T00:00:00Z\nspace: inbox\nintent: ''\nlinks:\n- target: 01OTHER\n---\n\nbody";
        let parsed = parse_capture_markdown(hand, "captures/h.md").unwrap();
        assert_eq!(
            parsed.frontmatter.links,
            vec![link("01OTHER", engram_protocol::LinkSource::User, 1.0)]
        );
    }

    #[test]
    fn legacy_markdown_renders_without_new_keys() {
        let raw = "---\nid: 01HLEGACY\ntype: link\ntitle: Old\ncaptured_at: 2024-01-01T00:00:00Z\nspace: inbox\nintent: ''\n---\n\nhello";
        let item = parse_capture_markdown(raw, "captures/old.md").unwrap();
        assert!(!item.frontmatter.pinned);
        assert!(item.frontmatter.domain.is_none());
        assert_eq!(item.frontmatter.status, "active");
        assert!(item.frontmatter.group.is_none());
        assert!(item.frontmatter.media_category.is_none());
        assert!(item.frontmatter.links.is_empty());
        assert!(item.frontmatter.handoffs.is_empty());
        let rendered = render_capture_markdown(&item.frontmatter, &item.body).unwrap();
        for key in ["group:", "media_category:", "links:", "handoffs:"] {
            assert!(!rendered.contains(key), "{key} leaked into {rendered}");
        }
    }
}
