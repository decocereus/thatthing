use crate::config::VaultPaths;
use anyhow::{Context, Result};
use chrono::Utc;
use engram_protocol::{CaptureFrontmatter, CaptureItem, CaptureRequest, CaptureType};
use std::fs;
use std::path::Path;
use ulid::Ulid;
use url::Url;
use walkdir::WalkDir;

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
            if host.contains("youtube.com")
                || host == "youtu.be"
                || host.contains("vimeo.com")
                || host.contains("loom.com")
                || host.contains("tiktok.com")
                || (host.contains("instagram.com") && path.contains("/reel"))
                || path.ends_with(".mp4")
                || path.ends_with(".mov")
            {
                return CaptureType::Video;
            }
            if host == "x.com"
                || host.ends_with(".x.com")
                || host == "twitter.com"
                || host.ends_with(".twitter.com")
                || host.contains("threads.net")
                || host.contains("bsky.app")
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
pub fn derive_title(req: &CaptureRequest, source_url: Option<&str>) -> String {
    if let Some(t) = &req.title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let intent = req.intent.trim();
    if !intent.is_empty() {
        return truncate_chars(intent, 80);
    }
    let first_line = req.content.lines().next().unwrap_or("").trim();
    if !first_line.is_empty() && !first_line.starts_with("http") {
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

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in s.chars().take(60) {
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

pub fn render_capture_markdown(frontmatter: &CaptureFrontmatter, body: &str) -> Result<String> {
    let yaml = serde_yaml::to_string(frontmatter)?;
    let yaml_trimmed = yaml.trim_start_matches("---\n").trim_end();
    Ok(format!("---\n{yaml_trimmed}\n---\n\n{}\n", body.trim_end()))
}

pub fn parse_capture_markdown(raw: &str, rel_path: impl Into<String>) -> Result<CaptureItem> {
    let normalized = raw.replace("\r\n", "\n");
    let rest = normalized
        .strip_prefix("---\n")
        .context("capture markdown missing YAML frontmatter start")?;
    let (yaml_part, body_part) = rest
        .split_once("\n---\n")
        .or_else(|| rest.split_once("\n---"))
        .context("capture markdown missing YAML frontmatter terminator")?;

    let frontmatter: CaptureFrontmatter =
        serde_yaml::from_str(yaml_part).context("failed to parse capture frontmatter YAML")?;

    Ok(CaptureItem {
        frontmatter,
        body: body_part.trim().to_string(),
        rel_path: rel_path.into(),
    })
}

/// Write a new capture file to `<vault>/captures/<ulid>-<slug>.md`.
pub fn write_capture(
    paths: &VaultPaths,
    req: &CaptureRequest,
    resolved_space: String,
    resolved_tags: Vec<String>,
    confidence: f32,
) -> Result<CaptureItem> {
    paths.ensure_dirs()?;

    let id = Ulid::new().to_string();
    let source_url = req
        .source_url
        .clone()
        .or_else(|| extract_url_from_content(&req.content));
    let capture_type = req.capture_type.clone().unwrap_or_else(|| {
        detect_capture_type(
            source_url.as_deref(),
            req.attachment_path.as_deref(),
            &req.content,
        )
    });
    let title = derive_title(req, source_url.as_deref());

    let mut tags = req.tags.clone();
    tags.extend(resolved_tags);
    tags.iter_mut()
        .for_each(|t| *t = t.trim().trim_start_matches('#').to_ascii_lowercase());
    tags.retain(|t| !t.is_empty());
    tags.sort();
    tags.dedup();

    // If an external attachment path was provided, copy it into vault/attachments/ so it syncs.
    let attachment_rel = if let Some(att) = &req.attachment_path {
        let src = Path::new(att);
        if src.exists() {
            let ext = src
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("bin");
            let file_name = format!("{id}.{ext}");
            let dst = paths.attachments_dir.join(&file_name);
            fs::copy(src, &dst)
                .with_context(|| format!("failed to copy attachment {}", src.display()))?;
            Some(format!("attachments/{file_name}"))
        } else {
            Some(att.clone())
        }
    } else {
        None
    };

    let frontmatter = CaptureFrontmatter {
        id: id.clone(),
        capture_type,
        title: title.clone(),
        author: req.author.clone(),
        source_url,
        attachment_path: attachment_rel,
        captured_at: Utc::now(),
        space: resolved_space,
        intent: req.intent.trim().to_string(),
        tags,
        confidence,
        status: "active".into(),
    };

    let slug = slugify(&title);
    let file_name = if slug.is_empty() {
        format!("{id}.md")
    } else {
        format!("{id}-{slug}.md")
    };
    let rel_path = format!("captures/{file_name}");
    let full_path = paths.root.join(&rel_path);

    let rendered = render_capture_markdown(&frontmatter, &req.content)?;
    fs::write(&full_path, rendered)
        .with_context(|| format!("failed to write capture {}", full_path.display()))?;

    Ok(CaptureItem {
        frontmatter,
        body: req.content.trim().to_string(),
        rel_path,
    })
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
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(item) = parse_capture_markdown(&raw, rel) {
                items.push(item);
            }
        }
    }
    items.sort_by(|a, b| b.frontmatter.captured_at.cmp(&a.frontmatter.captured_at));
    Ok(items)
}

pub fn read_capture_by_id(paths: &VaultPaths, id: &str) -> Result<Option<CaptureItem>> {
    let target = id.trim();
    for item in list_captures(paths)? {
        if item.frontmatter.id == target || item.frontmatter.id.starts_with(target) {
            return Ok(Some(item));
        }
    }
    Ok(None)
}

/// Persist edits to an existing capture's frontmatter and/or body back to its markdown file.
pub fn save_capture_item(paths: &VaultPaths, item: &CaptureItem) -> Result<()> {
    let full_path = paths.root.join(&item.rel_path);
    let rendered = render_capture_markdown(&item.frontmatter, &item.body)?;
    fs::write(&full_path, rendered)
        .with_context(|| format!("failed to save capture {}", full_path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::init_vault;
    use tempfile::TempDir;

    #[test]
    fn capture_write_and_parse_roundtrip() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);

        let req = CaptureRequest {
            content: "https://www.youtube.com/watch?v=dQw4w9WgXcQ\nAmazing hook pacing".into(),
            intent: "save this video and show me when I ask for editing inspiration".into(),
            title: None,
            author: None,
            source_url: None,
            space: None,
            capture_type: None,
            tags: vec!["#pacing".into(), "hooks".into()],
            attachment_path: None,
        };

        let item = write_capture(&paths, &req, "video-editing".into(), vec!["inspiration".into()], 0.91).unwrap();
        assert_eq!(item.frontmatter.capture_type, CaptureType::Video);
        assert_eq!(item.frontmatter.space, "video-editing");
        assert!(item.frontmatter.tags.contains(&"pacing".to_string()));
        assert!(item.frontmatter.tags.contains(&"inspiration".to_string()));

        let loaded = read_capture_by_id(&paths, &item.frontmatter.id).unwrap().unwrap();
        assert_eq!(loaded.frontmatter.intent, req.intent);
        assert_eq!(loaded.frontmatter.source_url.as_deref(), Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    }
}
