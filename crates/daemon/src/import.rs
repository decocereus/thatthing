//! Imports browser bookmarks and Markdown notes during first-run setup: reads them without
//! fetching anything, saves them to the inbox, groups them by topic for the user to file, and
//! reads the saved pages slowly in the background.

use crate::routes::APP_EDITOR;
use crate::state::{ApiError, DaemonState};
use futures_util::StreamExt;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thatthing_core::{extract_domain, normalize_url_for_dedup, slugify};
use thatthing_index::{CenteredLibrary, SaveItem, SaveStatus, Saver, SemanticEngine};
use thatthing_protocol::{
    CapturePatchRequest, CaptureRequest, CaptureType, DaemonEventKind, ImportGroup,
    ImportGroupChoice, ImportJob, ImportJobState, ImportResult, ImportSource, LinkSource,
};

/// Most saves one import adds.
pub(crate) const MAX_IMPORT_BATCH: usize = 500;
/// Pause before reading each imported page, so an import never fetches hundreds at once.
const ENRICH_PAUSE: Duration = Duration::from_secs(4);
const MAX_GROUPS: usize = 6;
const MIN_GROUP_SIZE: usize = 5;
const MAX_LABEL_TERMS: usize = 3;
const MAX_FOLDER_TAG_CHARS: usize = 24;
const MAX_NOTE_BYTES: usize = 20 * 1024;
const MAX_MARKDOWN_FILES: usize = 5_000;
const MAX_MARKDOWN_DEPTH: usize = 12;
const SAVE_CHUNK: usize = 25;
const NOTE_BATCH: usize = 50;
const EMBED_CONCURRENCY: usize = 4;
const EMBED_TIMEOUT: Duration = Duration::from_secs(120);
/// Library-relative similarity ([`CenteredLibrary`]) a topic group must average. Centering removes
/// the similarity every pair of short titles shares (0.92 to 0.96 raw with Apple's model).
/// Measured on Apple's model: related titles average about 0.3 after centering and unrelated ones
/// about -0.15; at 0.15 unrelated leftovers start to merge.
const CENTERED_FLOOR: f32 = 0.25;
const KEEP_FINISHED_JOBS: Duration = Duration::from_secs(30 * 60);
const MAX_JOBS: usize = 8;

/// (id, label, folders under `~/Library/Application Support`).
const CHROMIUM_BROWSERS: &[(&str, &str, &[&str])] = &[
    ("chrome", "Chrome", &["Google", "Chrome"]),
    ("arc", "Arc", &["Arc", "User Data"]),
    ("brave", "Brave", &["BraveSoftware", "Brave-Browser"]),
    ("edge", "Edge", &["Microsoft Edge"]),
];
const SOURCE_IDS: &[&str] = &["chrome", "arc", "brave", "edge", "safari", "markdown"];

/// One bookmark or note to save.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ImportEntry {
    pub(crate) source: String,
    pub(crate) title: String,
    /// Set for bookmarks; always http(s).
    pub(crate) url: Option<String>,
    /// Bookmark folders or the note's directories, outermost first.
    pub(crate) folder: Vec<String>,
    /// Unix seconds.
    pub(crate) added: Option<i64>,
    /// Note text (Markdown source only).
    pub(crate) body: String,
    pub(crate) tags: Vec<String>,
    /// Stable key for notes, so importing the same folder again finds them.
    pub(crate) key: Option<String>,
}

impl ImportEntry {
    fn dedupe_key(&self) -> String {
        match (&self.url, &self.key) {
            (Some(url), _) => format!("url:{}", normalize_url_for_dedup(url)),
            (None, Some(key)) => format!("key:{key}"),
            (None, None) => format!("title:{}", self.title.to_lowercase()),
        }
    }
}

fn is_http(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && url::Url::parse(url.trim()).is_ok()
}

// ---------------------------------------------------------------------------------------------
// Chromium

fn chromium_profiles(home: &Path, rel: &[&str]) -> Vec<PathBuf> {
    let mut base = home.join("Library").join("Application Support");
    for part in rel {
        base.push(part);
    }
    let Ok(entries) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name != "System Profile" && name != "Guest Profile"
        })
        .map(|e| e.path().join("Bookmarks"))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

/// Chromium stores times as microseconds since 1601-01-01.
fn chromium_time(raw: Option<&Value>) -> Option<i64> {
    let micros: i64 = raw?.as_str()?.parse().ok()?;
    (micros > 0).then(|| micros / 1_000_000 - 11_644_473_600)
}

fn walk_chromium(node: &Value, folder: &mut Vec<String>, source: &str, out: &mut Vec<ImportEntry>) {
    match node.get("type").and_then(Value::as_str) {
        Some("url") => {
            let Some(url) = node
                .get("url")
                .and_then(Value::as_str)
                .filter(|u| is_http(u))
            else {
                return;
            };
            out.push(ImportEntry {
                source: source.to_string(),
                title: node
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string(),
                url: Some(url.trim().to_string()),
                folder: folder.clone(),
                added: chromium_time(node.get("date_added")),
                ..Default::default()
            });
        }
        Some("folder") => {
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            let pushed = !name.is_empty();
            if pushed {
                folder.push(name);
            }
            for child in node
                .get("children")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                walk_chromium(child, folder, source, out);
            }
            if pushed {
                folder.pop();
            }
        }
        _ => {}
    }
}

/// Bookmarks from a Chromium `Bookmarks` file, keeping each one's folder path. The bar,
/// "Other" and synced roots are not folders of their own.
pub(crate) fn parse_chromium_bookmarks(
    json: &str,
    source: &str,
) -> anyhow::Result<Vec<ImportEntry>> {
    let doc: Value = serde_json::from_str(json)?;
    let mut out = Vec::new();
    for root in ["bookmark_bar", "other", "synced"] {
        let Some(node) = doc.get("roots").and_then(|r| r.get(root)) else {
            continue;
        };
        for child in node
            .get("children")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            walk_chromium(child, &mut Vec::new(), source, &mut out);
        }
    }
    Ok(out)
}

fn read_chromium(home: &Path, id: &str) -> Vec<ImportEntry> {
    let Some((_, _, rel)) = CHROMIUM_BROWSERS.iter().find(|(b, _, _)| *b == id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for file in chromium_profiles(home, rel) {
        match std::fs::read_to_string(&file)
            .map_err(anyhow::Error::from)
            .and_then(|text| parse_chromium_bookmarks(&text, id))
        {
            Ok(entries) => out.extend(entries),
            Err(e) => tracing::debug!("could not read {}: {e:#}", file.display()),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Safari

fn safari_file(home: &Path) -> PathBuf {
    home.join("Library").join("Safari").join("Bookmarks.plist")
}

enum SafariAccess {
    Missing,
    NeedsAccess,
    Readable,
}

fn safari_access(home: &Path) -> SafariAccess {
    match std::fs::File::open(safari_file(home)) {
        Ok(_) => SafariAccess::Readable,
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => SafariAccess::NeedsAccess,
        Err(_) => SafariAccess::Missing,
    }
}

fn xml_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..end];
        let ch = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&tail[..=end]),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Turns `plutil -convert xml1` output into JSON values. `plutil -convert json` refuses the
/// `<date>` and `<data>` values Safari's file holds, so the XML form is read instead; dates
/// and data come through as strings.
fn plist_xml_to_json(xml: &str) -> Option<Value> {
    enum Frame {
        Dict(serde_json::Map<String, Value>, Option<String>),
        Array(Vec<Value>),
    }
    fn place(stack: &mut [Frame], root: &mut Option<Value>, value: Value) {
        match stack.last_mut() {
            Some(Frame::Dict(map, key)) => {
                if let Some(k) = key.take() {
                    map.insert(k, value);
                }
            }
            Some(Frame::Array(items)) => items.push(value),
            None => *root = Some(value),
        }
    }
    let body = &xml[xml.find("<plist")?..];
    let mut stack: Vec<Frame> = Vec::new();
    let mut root = None;
    let mut rest = body;
    while let Some(open) = rest.find('<') {
        let close = open + rest[open..].find('>')?;
        let tag = &rest[open + 1..close];
        let after = &rest[close + 1..];
        let name = tag
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        let self_closing = tag.ends_with('/');
        rest = after;
        match name {
            "dict" if self_closing => {
                place(&mut stack, &mut root, Value::Object(Default::default()))
            }
            "array" if self_closing => place(&mut stack, &mut root, Value::Array(Vec::new())),
            "dict" => stack.push(Frame::Dict(Default::default(), None)),
            "array" => stack.push(Frame::Array(Vec::new())),
            "/dict" | "/array" => {
                let value = match stack.pop()? {
                    Frame::Dict(map, _) => Value::Object(map),
                    Frame::Array(items) => Value::Array(items),
                };
                place(&mut stack, &mut root, value);
            }
            "true" | "false" => place(&mut stack, &mut root, Value::Bool(name == "true")),
            "key" | "string" | "date" | "data" | "integer" | "real" if !self_closing => {
                let end = after.find(&format!("</{name}>"))?;
                let text = xml_unescape(&after[..end]);
                rest = &after[end + name.len() + 3..];
                if name == "key" {
                    if let Some(Frame::Dict(_, key)) = stack.last_mut() {
                        *key = Some(text);
                    }
                } else {
                    place(&mut stack, &mut root, Value::String(text));
                }
            }
            "string" | "key" => {
                if name == "key" {
                    if let Some(Frame::Dict(_, key)) = stack.last_mut() {
                        *key = Some(String::new());
                    }
                } else {
                    place(&mut stack, &mut root, Value::String(String::new()));
                }
            }
            _ => {}
        }
    }
    root
}

fn walk_safari(node: &Value, folder: &mut Vec<String>, out: &mut Vec<ImportEntry>) {
    match node.get("WebBookmarkType").and_then(Value::as_str) {
        Some("WebBookmarkTypeLeaf") => {
            let Some(url) = node
                .get("URLString")
                .and_then(Value::as_str)
                .filter(|u| is_http(u))
            else {
                return;
            };
            let title = node
                .get("URIDictionary")
                .and_then(|d| d.get("title"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let added = node
                .get("ReadingList")
                .and_then(|r| r.get("DateAdded"))
                .and_then(Value::as_str)
                .and_then(|d| chrono::DateTime::parse_from_rfc3339(d).ok())
                .map(|d| d.timestamp());
            out.push(ImportEntry {
                source: "safari".into(),
                title: title.trim().to_string(),
                url: Some(url.trim().to_string()),
                folder: folder.clone(),
                added,
                ..Default::default()
            });
        }
        Some("WebBookmarkTypeList") => {
            let title = node
                .get("Title")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let name = match title {
                "" | "BookmarksBar" | "BookmarksMenu" => None,
                "com.apple.ReadingList" => Some("Reading List".to_string()),
                other => Some(other.trim().to_string()),
            };
            if let Some(n) = &name {
                folder.push(n.clone());
            }
            for child in node
                .get("Children")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                walk_safari(child, folder, out);
            }
            if name.is_some() {
                folder.pop();
            }
        }
        _ => {}
    }
}

/// Safari bookmarks and Reading List items, read through `/usr/bin/plutil`.
pub(crate) fn read_safari_plist(path: &Path) -> anyhow::Result<Vec<ImportEntry>> {
    let output = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "xml1", "-o", "-"])
        .arg(path)
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "plutil could not read {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let xml = String::from_utf8_lossy(&output.stdout);
    let root = plist_xml_to_json(&xml).ok_or_else(|| anyhow::anyhow!("unexpected plist format"))?;
    let mut out = Vec::new();
    walk_safari(&root, &mut Vec::new(), &mut out);
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Markdown

fn frontmatter_tags(front: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut in_list = false;
    for line in front.lines() {
        if in_list {
            match line.trim_start().strip_prefix("- ") {
                Some(tag) if line.starts_with(' ') || line.starts_with('-') => {
                    tags.push(tag.to_string());
                    continue;
                }
                _ => in_list = false,
            }
        }
        let Some(value) = line.strip_prefix("tags:") else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            in_list = true;
            continue;
        }
        let inner = value.trim_start_matches('[').trim_end_matches(']');
        tags.extend(inner.split(',').map(str::to_string));
    }
    tags.into_iter()
        .map(|t| t.trim().trim_matches(['"', '\'', '#']).to_lowercase())
        .filter(|t| {
            !t.is_empty()
                && t.len() <= 32
                && t.chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '/'))
        })
        .take(8)
        .collect()
}

fn floor_char_boundary(s: &str, max: usize) -> usize {
    if s.len() <= max {
        return s.len();
    }
    (0..=max)
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0)
}

fn markdown_entry(root: &Path, path: &Path) -> Option<ImportEntry> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_NOTE_BYTES as u64 * 2)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
    let (tags, body) = match text
        .strip_prefix("---\n")
        .and_then(|r| r.split_once("\n---"))
    {
        Some((front, rest)) => (
            frontmatter_tags(front),
            rest.split_once('\n').map_or("", |(_, b)| b).to_string(),
        ),
        None => (Vec::new(), text),
    };
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let title = body
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| stem.clone());
    let rel = path.strip_prefix(root).ok()?;
    let folder: Vec<String> = rel
        .parent()
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    let key_parts: Vec<String> = rel
        .with_extension("")
        .components()
        .map(|c| slugify(&c.as_os_str().to_string_lossy()))
        .collect();
    let key = (!key_parts.iter().any(String::is_empty))
        .then(|| format!("import/markdown/{}", key_parts.join("/")))
        .and_then(|k| thatthing_core::normalize_capture_key(&k).ok());
    let added = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    Some(ImportEntry {
        source: "markdown".into(),
        title,
        url: None,
        folder,
        added,
        body: body[..floor_char_boundary(body, MAX_NOTE_BYTES)].to_string(),
        tags,
        key,
    })
}

/// Every `*.md` file under `root`, skipping hidden folders, `.obsidian` and `node_modules`.
pub(crate) fn read_markdown_folder(root: &Path) -> Vec<ImportEntry> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if name.starts_with('.') || name == "node_modules" || kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                if depth < MAX_MARKDOWN_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            let is_md = Path::new(&name)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
            if !kind.is_file() || !is_md {
                continue;
            }
            seen += 1;
            if seen > MAX_MARKDOWN_FILES {
                return out;
            }
            if let Some(e) = markdown_entry(root, &entry.path()) {
                out.push(e);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Sources

fn unique_count(entries: &[ImportEntry]) -> usize {
    entries
        .iter()
        .map(ImportEntry::dedupe_key)
        .collect::<HashSet<_>>()
        .len()
}

fn bookmarks_detail(n: usize) -> String {
    match n {
        0 => "No bookmarks".to_string(),
        1 => "1 bookmark".to_string(),
        n => format!("{n} bookmarks"),
    }
}

/// What each import source holds on this Mac. Blocking: reads bookmark files.
pub(crate) fn import_sources(home: &Path) -> Vec<ImportSource> {
    let mut out = Vec::new();
    for (id, label, rel) in CHROMIUM_BROWSERS {
        let found = !chromium_profiles(home, rel).is_empty();
        let count = if found {
            unique_count(&read_chromium(home, id))
        } else {
            0
        };
        out.push(ImportSource {
            id: id.to_string(),
            label: label.to_string(),
            available: count > 0,
            count,
            detail: if found {
                bookmarks_detail(count)
            } else {
                "Not found".to_string()
            },
            needs_access: None,
        });
    }
    let mut safari = ImportSource {
        id: "safari".into(),
        label: "Safari".into(),
        available: false,
        count: 0,
        detail: "Not found".into(),
        needs_access: None,
    };
    match safari_access(home) {
        SafariAccess::Missing => {}
        SafariAccess::NeedsAccess => {
            safari.detail = "Needs Full Disk Access to read".into();
            safari.needs_access = Some("Full Disk Access".into());
        }
        SafariAccess::Readable => match read_safari_plist(&safari_file(home)) {
            Ok(entries) => {
                safari.count = unique_count(&entries);
                safari.available = safari.count > 0;
                safari.detail = bookmarks_detail(safari.count);
            }
            Err(e) => {
                tracing::debug!("could not read Safari bookmarks: {e:#}");
                safari.detail = "Could not read Safari bookmarks".into();
            }
        },
    }
    out.push(safari);
    out.push(ImportSource {
        id: "markdown".into(),
        label: "Markdown folder".into(),
        available: true,
        count: 0,
        detail: "Choose a folder".into(),
        needs_access: None,
    });
    out
}

/// Checks the request before a job starts.
pub(crate) fn validate_request(sources: &[String], folder: Option<&str>) -> Result<(), String> {
    if sources.is_empty() {
        return Err("Choose at least one source to import".into());
    }
    if let Some(bad) = sources.iter().find(|s| !SOURCE_IDS.contains(&s.as_str())) {
        return Err(format!("Unknown import source `{bad}`"));
    }
    if sources.iter().any(|s| s == "markdown") {
        let Some(folder) = folder.map(str::trim).filter(|f| !f.is_empty()) else {
            return Err("Choose a folder to import Markdown notes from".into());
        };
        if !Path::new(folder).is_dir() {
            return Err(format!("{folder} is not a folder"));
        }
    }
    Ok(())
}

fn read_entries(
    home: &Path,
    sources: &[String],
    folder: Option<&str>,
) -> Result<Vec<ImportEntry>, String> {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for id in sources {
        match id.as_str() {
            "safari" => match safari_access(home) {
                SafariAccess::Readable => match read_safari_plist(&safari_file(home)) {
                    Ok(entries) => out.extend(entries),
                    Err(e) => errors.push(format!("Could not read Safari bookmarks: {e:#}")),
                },
                SafariAccess::NeedsAccess => {
                    errors.push("Safari bookmarks need Full Disk Access".to_string())
                }
                SafariAccess::Missing => {}
            },
            "markdown" => {
                if let Some(folder) = folder {
                    out.extend(read_markdown_folder(Path::new(folder.trim())));
                }
            }
            other => out.extend(read_chromium(home, other)),
        }
    }
    if out.is_empty()
        && let Some(first) = errors.into_iter().next()
    {
        return Err(first);
    }
    Ok(out)
}

/// What one import will save.
#[derive(Debug)]
pub(crate) struct ImportPlan {
    pub(crate) entries: Vec<ImportEntry>,
    pub(crate) found: usize,
    pub(crate) skipped_duplicates: usize,
    pub(crate) capped: bool,
}

/// Drops repeats within the batch and anything already saved, then keeps the newest
/// `max_batch` (entries without a date keep their place after dated ones).
pub(crate) fn plan_import(
    entries: Vec<ImportEntry>,
    already_saved: impl Fn(&ImportEntry) -> bool,
    max_batch: usize,
) -> ImportPlan {
    let mut seen = HashSet::new();
    let unique: Vec<ImportEntry> = entries
        .into_iter()
        .filter(|e| seen.insert(e.dedupe_key()))
        .collect();
    let found = unique.len();
    let (saved, mut fresh): (Vec<_>, Vec<_>) = unique.into_iter().partition(&already_saved);
    fresh.sort_by_key(|e| std::cmp::Reverse(e.added.unwrap_or(i64::MIN)));
    let capped = fresh.len() > max_batch;
    fresh.truncate(max_batch);
    ImportPlan {
        entries: fresh,
        found,
        skipped_duplicates: saved.len(),
        capped,
    }
}

fn link_request(entry: &ImportEntry) -> CaptureRequest {
    let url = entry.url.clone().unwrap_or_default();
    let mut tags = vec!["imported".to_string(), entry.source.clone()];
    if let Some(folder) = entry.folder.last() {
        let tag = folder
            .trim()
            .to_lowercase()
            .replace(char::is_whitespace, "-");
        if !tag.is_empty() && tag.chars().count() <= MAX_FOLDER_TAG_CHARS {
            tags.push(tag);
        }
    }
    let title = Some(entry.title.trim().to_string()).filter(|t| !t.is_empty());
    CaptureRequest {
        content: url.clone(),
        intent: String::new(),
        title,
        source_url: Some(url),
        space: Some("inbox".into()),
        tags,
        ..Default::default()
    }
}

fn note_request(entry: &ImportEntry) -> CaptureRequest {
    let mut tags = vec!["imported".to_string(), "markdown".to_string()];
    tags.extend(entry.tags.iter().cloned());
    CaptureRequest {
        content: entry.body.clone(),
        intent: String::new(),
        title: Some(entry.title.clone()),
        space: Some("inbox".into()),
        capture_type: Some(CaptureType::Note),
        tags,
        skip_enrich: true,
        key: entry.key.clone(),
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------------------------
// Grouping

const STOPWORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "how",
    "what",
    "why",
    "your",
    "you",
    "from",
    "into",
    "this",
    "that",
    "are",
    "can",
    "all",
    "get",
    "new",
    "best",
    "top",
    "using",
    "use",
    "about",
    "more",
    "guide",
    "tips",
    "tip",
    "intro",
    "introduction",
    "part",
    "vs",
    "via",
    "our",
    "its",
    "his",
    "her",
    "who",
    "when",
    "where",
    "will",
    "one",
    "two",
    "out",
    "not",
    "but",
    "has",
    "have",
    "home",
    "page",
    "blog",
    "post",
    "www",
    "com",
    "http",
    "https",
    "html",
    "index",
    "welcome",
    "official",
    "site",
    "free",
    "online",
    "just",
    "make",
    "like",
    "way",
    "ways",
];

/// What grouping knows about one saved item.
#[derive(Debug, Clone)]
pub(crate) struct GroupItem {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) folder: Vec<String>,
    pub(crate) domain: Option<String>,
}

impl GroupItem {
    fn embed_text(&self) -> String {
        let mut parts = vec![self.title.clone()];
        if !self.folder.is_empty() {
            parts.push(self.folder.join(" / "));
        }
        parts.extend(self.domain.clone());
        parts.join(" — ")
    }
}

/// (normalized term, surface form) for each word of `text`, in order.
fn words(text: &str) -> Vec<(String, String)> {
    text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '+' | '#')))
        .filter(|w| !w.is_empty())
        .filter_map(|w| {
            let lower = w.to_lowercase();
            if lower.chars().count() < 3
                || lower.chars().all(|c| c.is_ascii_digit())
                || STOPWORDS.contains(&lower.as_str())
            {
                return None;
            }
            let term = match lower.strip_suffix('s') {
                Some(stem) if lower.len() > 4 && !lower.ends_with("ss") => stem.to_string(),
                _ => lower,
            };
            Some((term, w.to_string()))
        })
        .collect()
}

fn features(item: &GroupItem) -> HashSet<String> {
    let mut out: HashSet<String> = words(&item.title).into_iter().map(|(t, _)| t).collect();
    if let Some(folder) = item.folder.last() {
        out.insert(format!("folder:{}", folder.to_lowercase()));
    }
    if let Some(domain) = &item.domain {
        out.insert(format!("site:{domain}"));
    }
    out
}

/// Groups by the feature most unassigned items share: a bookmark folder first, then a title
/// word, then a site. A feature held by more than half the batch says nothing about topic.
pub(crate) fn keyword_clusters(items: &[GroupItem]) -> Vec<Vec<usize>> {
    let feats: Vec<HashSet<String>> = items.iter().map(features).collect();
    let max_df = (items.len() / 2).max(MIN_GROUP_SIZE);
    let mut unassigned: Vec<usize> = (0..items.len()).collect();
    let mut groups = Vec::new();
    while groups.len() < MAX_GROUPS {
        let mut df: HashMap<&str, usize> = HashMap::new();
        for &i in &unassigned {
            for f in &feats[i] {
                *df.entry(f.as_str()).or_default() += 1;
            }
        }
        let rank = |f: &str| {
            if f.starts_with("folder:") {
                0
            } else if f.starts_with("site:") {
                2
            } else {
                1
            }
        };
        let best = df
            .into_iter()
            .filter(|(_, n)| (MIN_GROUP_SIZE..=max_df).contains(n))
            .min_by(|(fa, na), (fb, nb)| rank(fa).cmp(&rank(fb)).then(nb.cmp(na)).then(fa.cmp(fb)))
            .map(|(f, _)| f.to_string());
        let Some(feature) = best else {
            break;
        };
        let (group, rest): (Vec<usize>, Vec<usize>) = unassigned
            .iter()
            .partition(|&&i| feats[i].contains(&feature));
        groups.push(group);
        unassigned = rest;
    }
    groups
}

async fn embedding_clusters(
    engine: Arc<SemanticEngine>,
    items: &[GroupItem],
) -> Option<Vec<Vec<usize>>> {
    let model = engine.model_id().to_string();
    let texts: Vec<String> = items.iter().map(GroupItem::embed_text).collect();
    let embeds = texts.into_iter().map(move |text| {
        let engine = engine.clone();
        async move { engine.embedder().embed(&text).await.ok() }
    });
    let embedded: Vec<Option<Vec<f32>>> = tokio::time::timeout(
        EMBED_TIMEOUT,
        futures_util::stream::iter(embeds)
            .buffered(EMBED_CONCURRENCY)
            .collect::<Vec<_>>(),
    )
    .await
    .ok()?;
    let entries: Vec<(String, Vec<f32>)> = embedded
        .into_iter()
        .enumerate()
        .filter_map(|(i, v)| v.filter(|v| !v.is_empty()).map(|v| (format!("{i:06}"), v)))
        .collect();
    if entries.len() < MIN_GROUP_SIZE {
        return None;
    }
    // Centered on this batch, not the whole library: the new saves are not embedded yet.
    let batch = CenteredLibrary::build(model, entries);
    let out: Vec<Vec<usize>> = batch
        .clusters(CENTERED_FLOOR, MIN_GROUP_SIZE)
        .into_iter()
        .map(|c| c.iter().filter_map(|id| id.parse().ok()).collect())
        .collect();
    (!out.is_empty()).then_some(out)
}

/// Clusters by meaning when the embedder is available, then groups what is left by shared
/// words, folders and sites. On-device embeddings of short titles miss some topics that share an
/// obvious word, so the keyword pass runs on the leftovers either way. Reports "embeddings" when
/// any group came from them.
async fn group_batch(
    engine: Option<Arc<SemanticEngine>>,
    items: &[GroupItem],
) -> (Vec<Vec<usize>>, &'static str) {
    let mut clusters = match engine {
        Some(engine) => embedding_clusters(engine, items).await.unwrap_or_default(),
        None => Vec::new(),
    };
    let grouped_by = if clusters.is_empty() {
        "keywords"
    } else {
        "embeddings"
    };
    let taken: HashSet<usize> = clusters.iter().flatten().copied().collect();
    let rest: Vec<usize> = (0..items.len()).filter(|i| !taken.contains(i)).collect();
    let rest_items: Vec<GroupItem> = rest.iter().map(|&i| items[i].clone()).collect();
    clusters.extend(
        keyword_clusters(&rest_items)
            .into_iter()
            .map(|c| c.into_iter().map(|j| rest[j]).collect::<Vec<_>>()),
    );
    (clusters, grouped_by)
}

/// The group's most distinctive words, scored like TF-IDF against the whole batch, in the order
/// they tend to appear in titles.
pub(crate) fn label_terms(items: &[GroupItem], group: &[usize]) -> Vec<String> {
    let mut df: HashMap<String, usize> = HashMap::new();
    for item in items {
        let terms: HashSet<String> = words(&item.title).into_iter().map(|(t, _)| t).collect();
        for t in terms {
            *df.entry(t).or_default() += 1;
        }
    }
    // Each term's (surface form, position) in the group's titles, once per title.
    let mut in_group: HashMap<String, Vec<(String, usize)>> = HashMap::new();
    for &i in group {
        let mut seen = HashSet::new();
        for (pos, (term, surface)) in words(&items[i].title).into_iter().enumerate() {
            if seen.insert(term.clone()) {
                in_group.entry(term).or_default().push((surface, pos));
            }
        }
    }
    let n = items.len().max(1) as f32;
    let size = group.len().max(1) as f32;
    let min_count = ((size * 0.3).ceil() as usize).max(2);
    let mut scored: Vec<(String, f32, f32, String)> = in_group
        .into_iter()
        .filter(|(_, seen)| seen.len() >= min_count)
        .map(|(term, seen)| {
            let count = seen.len() as f32;
            let idf = (n / *df.get(&term).unwrap_or(&1) as f32).ln();
            let mean_pos = seen.iter().map(|(_, p)| *p as f32).sum::<f32>() / count;
            let surface = display_form(&term, &seen);
            (term, count / size * idf, mean_pos, surface)
        })
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    let best = scored.first().map(|s| s.1).unwrap_or(0.0);
    // "price" and "pricing" are one word for a label; the higher-scoring form is kept.
    let mut stems = HashSet::new();
    let mut chosen: Vec<(String, f32, f32, String)> = scored
        .into_iter()
        .filter(|s| s.1 > 0.0 && s.1 >= best * 0.5)
        .filter(|s| stems.insert(label_stem(&s.0).to_string()))
        .take(MAX_LABEL_TERMS)
        .collect();
    // Names such as "SwiftUI" or "YouTube" lead ("SwiftUI animation"); otherwise keep the
    // order the words usually appear in.
    let is_name = |surface: &str| surface.chars().skip(1).any(char::is_uppercase);
    chosen.sort_by(|a, b| {
        is_name(&b.3)
            .cmp(&is_name(&a.3))
            .then(a.2.total_cmp(&b.2))
            .then(a.0.cmp(&b.0))
    });
    chosen
        .into_iter()
        .map(|(_, _, _, surface)| surface)
        .collect()
}

/// Rough stem for comparing label terms: "pricing", "priced" and "price" all give "pric".
fn label_stem(term: &str) -> &str {
    let base = ["ing", "ed"]
        .iter()
        .find_map(|suffix| term.strip_suffix(suffix).filter(|b| b.len() >= 3))
        .unwrap_or(term);
    base.strip_suffix('e')
        .filter(|b| b.len() >= 3)
        .unwrap_or(base)
}

/// How a term is written in titles: as-is when it has inner capitals ("SwiftUI"), capitalized when
/// titles capitalize it even mid-title ("Rust"), else lower case.
fn display_form(term: &str, surfaces: &[(String, usize)]) -> String {
    let most_common = |pick: &dyn Fn(&str) -> bool| {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for (s, _) in surfaces.iter().filter(|(s, _)| pick(s)) {
            *counts.entry(s.as_str()).or_default() += 1;
        }
        counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
            .map(|(s, _)| s.to_string())
    };
    if let Some(inner) = most_common(&|s: &str| s.chars().skip(1).any(char::is_uppercase)) {
        return inner;
    }
    let mid: Vec<&String> = surfaces
        .iter()
        .filter(|(_, p)| *p > 0)
        .map(|(s, _)| s)
        .collect();
    let capitalized = mid
        .iter()
        .filter(|s| s.chars().next().is_some_and(char::is_uppercase))
        .count();
    if !mid.is_empty() && capitalized * 2 > mid.len() {
        let mut chars = term.chars();
        return chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
            .unwrap_or_default();
    }
    term.to_string()
}

fn label_from_terms(terms: &[String], items: &[GroupItem], group: &[usize]) -> String {
    if terms.is_empty() {
        let folder = group.iter().find_map(|&i| items[i].folder.last().cloned());
        let domain = group.iter().find_map(|&i| items[i].domain.clone());
        return folder
            .or(domain)
            .unwrap_or_else(|| "Saved links".to_string());
    }
    let mut label = terms.join(" ");
    if let Some(first) = label.chars().next()
        && first.is_lowercase()
    {
        label = first.to_uppercase().collect::<String>() + &label[first.len_utf8()..];
    }
    label
}

/// A project the user set up: its space slug, name and the words of its name and goal.
pub(crate) struct ProjectSpace {
    pub(crate) slug: String,
    pub(crate) name: String,
    pub(crate) terms: HashSet<String>,
}

pub(crate) fn project_spaces(st: &DaemonState) -> Vec<ProjectSpace> {
    let Ok(cfg) = st.store.load_config() else {
        return Vec::new();
    };
    cfg.spaces
        .iter()
        .filter(|s| {
            st.store
                .read(|idx| idx.id_for_key(&format!("project/{}/plan", s.slug)))
                .ok()
                .flatten()
                .is_some()
        })
        .map(|s| ProjectSpace {
            slug: s.slug.clone(),
            name: s.name.clone(),
            terms: words(&format!("{} {}", s.name, s.description))
                .into_iter()
                .map(|(t, _)| t)
                .collect(),
        })
        .collect()
}

/// Groups the batch, keeps the six largest, and returns them with the ids left over.
pub(crate) fn build_groups(
    items: &[GroupItem],
    clusters: Vec<Vec<usize>>,
    projects: &[ProjectSpace],
    reading_exists: bool,
) -> (Vec<ImportGroup>, Vec<String>) {
    let mut clusters: Vec<Vec<usize>> = clusters
        .into_iter()
        .filter(|c| c.len() >= MIN_GROUP_SIZE)
        .collect();
    clusters.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    clusters.truncate(MAX_GROUPS);
    let mut grouped = HashSet::new();
    let mut groups = Vec::new();
    for (n, cluster) in clusters.iter().enumerate() {
        let terms = label_terms(items, cluster);
        let label = label_from_terms(&terms, items, cluster);
        let group_terms: HashSet<String> = {
            let mut counts: HashMap<String, usize> = HashMap::new();
            for &i in cluster {
                let ts: HashSet<String> =
                    words(&items[i].title).into_iter().map(|(t, _)| t).collect();
                for t in ts {
                    *counts.entry(t).or_default() += 1;
                }
            }
            counts
                .into_iter()
                .filter(|(_, c)| *c >= 2)
                .map(|(t, _)| t)
                .collect()
        };
        let project = projects
            .iter()
            .find(|p| p.terms.iter().any(|t| group_terms.contains(t)));
        let mut suggestions = Vec::new();
        if let Some(p) = project {
            suggestions.push(format!("Reference for {}", p.name));
        }
        suggestions.push("Study later".to_string());
        suggestions.push("Just interesting".to_string());
        let suggested_space = match project {
            Some(p) => p.slug.clone(),
            None if reading_exists => "reading".to_string(),
            None => "inbox".to_string(),
        };
        grouped.extend(cluster.iter().copied());
        groups.push(ImportGroup {
            id: format!("g{}", n + 1),
            label,
            terms: terms.iter().map(|t| t.to_lowercase()).collect(),
            count: cluster.len(),
            examples: cluster
                .iter()
                .take(3)
                .map(|&i| items[i].title.clone())
                .collect(),
            capture_ids: cluster.iter().map(|&i| items[i].id.clone()).collect(),
            suggestions,
            suggested_space,
        });
    }
    let ungrouped = (0..items.len())
        .filter(|i| !grouped.contains(i))
        .map(|i| items[i].id.clone())
        .collect();
    (groups, ungrouped)
}

// ---------------------------------------------------------------------------------------------
// Jobs

#[derive(Default)]
pub(crate) struct ImportJobs {
    jobs: Vec<(Instant, ImportJob)>,
}

impl ImportJobs {
    fn running(&self) -> Option<&ImportJob> {
        self.jobs
            .iter()
            .map(|(_, j)| j)
            .find(|j| !matches!(j.state, ImportJobState::Done | ImportJobState::Failed))
    }

    fn insert(&mut self, job: ImportJob) {
        let now = Instant::now();
        self.jobs.retain(|(at, j)| {
            let finished = matches!(j.state, ImportJobState::Done | ImportJobState::Failed);
            !finished || now.duration_since(*at) < KEEP_FINISHED_JOBS
        });
        while self.jobs.len() >= MAX_JOBS {
            self.jobs.remove(0);
        }
        self.jobs.push((now, job));
    }

    fn get(&self, id: &str) -> Option<ImportJob> {
        self.jobs
            .iter()
            .find(|(_, j)| j.id == id)
            .map(|(_, j)| j.clone())
    }

    fn update(&mut self, id: &str, f: impl FnOnce(&mut ImportJob)) {
        if let Some((at, job)) = self.jobs.iter_mut().find(|(_, j)| j.id == id) {
            f(job);
            *at = Instant::now();
        }
    }
}

fn jobs(st: &DaemonState) -> std::sync::MutexGuard<'_, ImportJobs> {
    st.import_jobs.lock().unwrap_or_else(|p| p.into_inner())
}

pub(crate) fn job(st: &DaemonState, id: &str) -> Option<ImportJob> {
    jobs(st).get(id)
}

fn set_job(st: &DaemonState, id: &str, f: impl FnOnce(&mut ImportJob)) {
    jobs(st).update(id, f);
}

/// Starts an import in the background. While one is running, returns that one instead.
pub(crate) fn start_import(
    st: &DaemonState,
    home: PathBuf,
    sources: Vec<String>,
    folder: Option<String>,
    max_batch: usize,
) -> ImportJob {
    let job = {
        let mut all = jobs(st);
        if let Some(running) = all.running() {
            return running.clone();
        }
        let job = ImportJob {
            id: uuid::Uuid::new_v4().to_string(),
            state: ImportJobState::Reading,
            done: 0,
            total: 0,
            result: None,
            error: None,
        };
        all.insert(job.clone());
        job
    };
    let state = st.clone();
    let id = job.id.clone();
    tokio::spawn(async move {
        let outcome = run_import(&state, &id, home, sources, folder, max_batch).await;
        set_job(&state, &id, |j| match outcome {
            Ok(result) => {
                j.state = ImportJobState::Done;
                j.done = j.total;
                j.result = Some(result);
            }
            Err(message) => {
                j.state = ImportJobState::Failed;
                j.error = Some(message);
            }
        });
    });
    job
}

async fn run_import(
    st: &DaemonState,
    job_id: &str,
    home: PathBuf,
    sources: Vec<String>,
    folder: Option<String>,
    max_batch: usize,
) -> Result<ImportResult, String> {
    let read =
        tokio::task::spawn_blocking(move || read_entries(&home, &sources, folder.as_deref()))
            .await
            .map_err(|e| e.to_string())??;

    let store = st.store.clone();
    let plan = tokio::task::spawn_blocking(move || {
        store.read(|idx| {
            Ok(plan_import(
                read,
                |e| match (&e.url, &e.key) {
                    (Some(url), _) => idx
                        .find_by_source_url(url)
                        .ok()
                        .flatten()
                        .is_some_and(|hit| hit.capture_type != CaptureType::Note),
                    (None, Some(key)) => idx.id_for_key(key).ok().flatten().is_some(),
                    (None, None) => false,
                },
                max_batch,
            ))
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("{e:#}"))?;

    let total = plan.entries.len();
    set_job(st, job_id, |j| {
        j.state = ImportJobState::Saving;
        j.total = total;
    });
    let (saved, duplicates_at_save) = save_entries(st, job_id, plan.entries).await?;
    if !saved.is_empty() {
        st.emit(DaemonEventKind::VaultReindexed, None);
    }

    set_job(st, job_id, |j| j.state = ImportJobState::Grouping);
    let items: Vec<GroupItem> = saved
        .iter()
        .map(|(id, e)| GroupItem {
            id: id.clone(),
            title: if e.title.is_empty() {
                e.url.clone().unwrap_or_default()
            } else {
                e.title.clone()
            },
            folder: e.folder.clone(),
            domain: e.url.as_deref().and_then(extract_domain),
        })
        .collect();
    let (clusters, grouped_by) = group_batch(st.semantic(), &items).await;
    let projects = project_spaces(st);
    let reading_exists = st
        .store
        .load_config()
        .is_ok_and(|c| c.spaces.iter().any(|s| s.slug == "reading"));
    let (groups, ungrouped_ids) = build_groups(&items, clusters, &projects, reading_exists);

    let links: Vec<String> = saved
        .iter()
        .filter(|(_, e)| e.url.is_some())
        .map(|(id, _)| id.clone())
        .collect();
    let notes: Vec<String> = saved
        .iter()
        .filter(|(_, e)| e.url.is_none())
        .map(|(id, _)| id.clone())
        .collect();
    let enrichment_queued = links.len();
    spawn_slow_enrichment(st.clone(), links, notes);

    Ok(ImportResult {
        imported: saved.len(),
        skipped_duplicates: plan.skipped_duplicates + duplicates_at_save,
        found: plan.found,
        capped: plan.capped,
        groups,
        ungrouped_ids,
        grouped_by: grouped_by.to_string(),
        enrichment_queued,
    })
}

/// Saves links without fetching them (marked pending for the slow reader below) and notes by
/// their key. Returns what was created, plus how many turned out to be saved already.
async fn save_entries(
    st: &DaemonState,
    job_id: &str,
    entries: Vec<ImportEntry>,
) -> Result<(Vec<(String, ImportEntry)>, usize), String> {
    let cfg = st.store.load_config().map_err(|e| format!("{e:#}"))?;
    let (links, notes): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.url.is_some());
    let mut saved = Vec::new();
    let mut duplicates = 0usize;
    let mut done = 0usize;

    for chunk in links.chunks(SAVE_CHUNK) {
        let store = st.store.clone();
        let cfg = cfg.clone();
        let chunk = chunk.to_vec();
        let created = tokio::task::spawn_blocking(move || {
            chunk
                .into_iter()
                .filter_map(|entry| {
                    match store.capture_without_enrichment(&cfg, link_request(&entry)) {
                        Ok(outcome) => Some((outcome.item.frontmatter.id, entry)),
                        Err(e) => {
                            tracing::warn!("could not import {:?}: {e:#}", entry.url);
                            None
                        }
                    }
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| e.to_string())?;
        done += created.len();
        saved.extend(created);
        set_job(st, job_id, |j| j.done = done);
    }

    for chunk in notes.chunks(NOTE_BATCH) {
        let items = chunk
            .iter()
            .map(|e| SaveItem {
                req: note_request(e),
                ..Default::default()
            })
            .collect();
        let allows = |_: &str| true;
        let saver = Saver {
            editor: APP_EDITOR,
            allows: &allows,
        };
        let out = st
            .store
            .save_batch(&cfg, items, Vec::new(), saver)
            .await
            .map_err(|e| format!("Could not save imported notes: {e:#}"))?;
        for (item, entry) in out.items.into_iter().zip(chunk.iter().cloned()) {
            if item.status == SaveStatus::Created {
                saved.push((item.item.frontmatter.id, entry));
            } else {
                duplicates += 1;
            }
        }
        done += chunk.len();
        set_job(st, job_id, |j| j.done = done);
    }
    Ok((saved, duplicates))
}

/// Queues imported pages for reading with a pause before each, and embeds imported notes.
/// The shared enrichment slots still cap how many pages are read at once.
/// Stops when the daemon shuts down; links left pending are picked up on the next start.
fn spawn_slow_enrichment(st: DaemonState, links: Vec<String>, notes: Vec<String>) {
    if links.is_empty() && notes.is_empty() {
        return;
    }
    tokio::spawn(async move {
        let mut shutdown = st.shutdown.subscribe();
        for id in notes {
            if *shutdown.borrow() {
                return;
            }
            if let Some(engine) = st.semantic()
                && let Ok(true) = engine.embed_capture_pool(st.store.pool(), &id).await
            {
                st.auto_link(&engine, id).await;
            }
        }
        for id in links {
            tokio::select! {
                _ = shutdown.changed() => return,
                _ = tokio::time::sleep(ENRICH_PAUSE) => {}
            }
            if *shutdown.borrow() {
                return;
            }
            st.spawn_enrichment(id);
        }
    });
}

/// Sets the chosen intent and space on each group's captures through the normal edit path.
pub(crate) fn apply_groups(
    st: &DaemonState,
    choices: &[ImportGroupChoice],
) -> Result<usize, ApiError> {
    let cfg = st.store.load_config()?;
    let mut changed_ids = Vec::new();
    for choice in choices {
        let intent = choice.intent.trim();
        let space = choice
            .space
            .as_deref()
            .map(str::trim)
            .filter(|s| cfg.spaces.iter().any(|sp| sp.slug == *s));
        if intent.is_empty() && space.is_none() {
            continue;
        }
        let patch = CapturePatchRequest {
            intent: (!intent.is_empty()).then(|| intent.to_string()),
            space: space.map(str::to_string),
            ..Default::default()
        };
        for id in &choice.capture_ids {
            match st
                .store
                .patch_capture(id, &patch, LinkSource::User, APP_EDITOR)
            {
                Ok(outcome) if outcome.changed => changed_ids.push(outcome.item.frontmatter.id),
                Ok(_) => {}
                Err(thatthing_index::PatchError::NotFound(_)) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
    let updated = changed_ids.len();
    for id in changed_ids {
        st.emit(DaemonEventKind::CaptureUpdated, Some(id.clone()));
        st.queue_embedding(id);
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_app;
    use crate::tests::{send_json, test_state};
    use axum::http::StatusCode;
    use tempfile::TempDir;
    use thatthing_core::{VaultPaths, init_vault};

    pub(crate) fn chromium_fixture() -> String {
        serde_json::json!({
            "roots": {
                "bookmark_bar": {"type": "folder", "name": "Bookmarks bar", "children": [
                    {"type": "url", "name": "Rust book", "url": "https://doc.rust-lang.org/book/",
                     "date_added": "13300000000000000"},
                    {"type": "folder", "name": "Design", "children": [
                        {"type": "folder", "name": "Type", "children": [
                            {"type": "url", "name": "Practical Typography", "url": "https://practicaltypography.com/",
                             "date_added": "13310000000000000"}
                        ]},
                        {"type": "url", "name": "Settings", "url": "chrome://settings"},
                        {"type": "url", "name": "Script", "url": "javascript:alert(1)"}
                    ]}
                ]},
                "other": {"type": "folder", "name": "Other bookmarks", "children": [
                    {"type": "url", "name": "Rust book again", "url": "https://doc.rust-lang.org/book"},
                    {"type": "url", "name": "FTP", "url": "ftp://example.com/file"}
                ]},
                "synced": {"type": "folder", "name": "Mobile bookmarks", "children": []}
            }
        })
        .to_string()
    }

    #[test]
    fn parses_chromium_bookmarks_with_folders_and_skips_non_http() {
        let entries = parse_chromium_bookmarks(&chromium_fixture(), "chrome").unwrap();
        let urls: Vec<&str> = entries.iter().filter_map(|e| e.url.as_deref()).collect();
        assert_eq!(
            urls,
            [
                "https://doc.rust-lang.org/book/",
                "https://practicaltypography.com/",
                "https://doc.rust-lang.org/book"
            ]
        );
        assert_eq!(entries[1].folder, ["Design", "Type"]);
        assert!(entries[0].folder.is_empty());
        assert_eq!(entries[0].added, Some(13_300_000_000 - 11_644_473_600));
        assert_eq!(entries[0].source, "chrome");

        let plan = plan_import(entries, |_| false, 10);
        assert_eq!(plan.found, 2, "the two Rust book URLs are one bookmark");
        assert_eq!(
            plan.entries[0].title, "Practical Typography",
            "newest first"
        );
        assert!(!plan.capped);
    }

    #[test]
    fn plan_caps_newest_first_and_skips_saved() {
        let entries: Vec<ImportEntry> = (0..12)
            .map(|n| ImportEntry {
                source: "chrome".into(),
                title: format!("Page {n}"),
                url: Some(format!("https://example.com/{n}")),
                added: Some(n),
                ..Default::default()
            })
            .collect();
        let plan = plan_import(entries, |e| e.title == "Page 11", 5);
        assert_eq!(plan.found, 12);
        assert_eq!(plan.skipped_duplicates, 1);
        assert!(plan.capped);
        let titles: Vec<&str> = plan.entries.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Page 10", "Page 9", "Page 8", "Page 7", "Page 6"]);
    }

    pub(crate) const TITLES: &[&str] = &[
        "SwiftUI animation basics",
        "Spring animations in SwiftUI",
        "SwiftUI matchedGeometryEffect animation",
        "Animating SwiftUI views",
        "SwiftUI animation timing curves",
        "SwiftUI transition and animation tips",
        "Custom SwiftUI animation modifiers",
        "Phase animator in SwiftUI",
        "Async Rust: the book",
        "Understanding async/await in Rust",
        "Rust async runtimes compared",
        "Tokio tutorial for async Rust",
        "Pinning in async Rust explained",
        "Rust futures and async streams",
        "Cancel safety in async Rust",
        "Sourdough starter from scratch",
        "Beginner sourdough bread recipe",
        "Sourdough scoring patterns",
        "High hydration sourdough",
        "Sourdough discard pancakes",
        "Troubleshooting a flat sourdough loaf",
        "Chess openings for beginners",
        "Endgame chess puzzles",
        "Chess tactics trainer",
        "Tax deadlines for freelancers",
        "Hiking trails in Portugal",
        "How to fold a fitted sheet",
        "Learn Japanese hiragana",
        "Home espresso dialing",
        "Typography for developers",
    ];

    fn fixture_items() -> Vec<GroupItem> {
        TITLES
            .iter()
            .enumerate()
            .map(|(n, t)| GroupItem {
                id: format!("id{n}"),
                title: t.to_string(),
                folder: Vec::new(),
                domain: Some(format!("site{n}.example")),
            })
            .collect()
    }

    #[test]
    fn one_word_in_two_forms_labels_once() {
        let titles = [
            "How to price a SaaS product",
            "Usage-based pricing explained",
            "Pricing page teardown: Linear",
            "Raising prices without losing customers",
            "Freemium vs free trial pricing",
            "Sourdough starter guide",
            "Rust async book",
        ];
        let items: Vec<GroupItem> = titles
            .iter()
            .enumerate()
            .map(|(n, t)| GroupItem {
                id: format!("p{n}"),
                title: t.to_string(),
                folder: Vec::new(),
                domain: None,
            })
            .collect();
        let terms = label_terms(&items, &[0, 1, 2, 3, 4]);
        assert_eq!(terms.len(), 1, "{terms:?}");
        assert_eq!(label_stem(&terms[0].to_lowercase()), "pric");
    }

    #[test]
    fn keyword_grouping_finds_topics_and_leaves_small_ones_out() {
        let items = fixture_items();
        let clusters = keyword_clusters(&items);
        let projects = vec![ProjectSpace {
            slug: "bakery".into(),
            name: "Bakery".into(),
            terms: words("Bakery open a sourdough micro bakery")
                .into_iter()
                .map(|(t, _)| t)
                .collect(),
        }];
        let (groups, ungrouped) = build_groups(&items, clusters, &projects, true);
        let summary: Vec<(&str, usize)> =
            groups.iter().map(|g| (g.label.as_str(), g.count)).collect();
        assert_eq!(
            summary,
            [
                ("SwiftUI animation", 8),
                ("Async Rust", 7),
                ("Sourdough", 6)
            ]
        );
        assert_eq!(groups[0].terms, ["swiftui", "animation"]);
        assert_eq!(groups[0].examples.len(), 3);
        assert_eq!(groups[0].suggested_space, "reading");
        assert_eq!(groups[0].suggestions, ["Study later", "Just interesting"]);
        assert_eq!(groups[2].suggested_space, "bakery");
        assert_eq!(groups[2].suggestions[0], "Reference for Bakery");
        assert_eq!(ungrouped.len(), 9, "chess (3) and one-offs stay ungrouped");
        assert!(ungrouped.contains(&"id21".to_string()));
    }

    /// Knows only SwiftUI, so the Rust and sourdough groups must come from the keyword pass.
    struct SwiftOnly;

    #[async_trait::async_trait]
    impl thatthing_index::Embedder for SwiftOnly {
        fn model_id(&self) -> &str {
            "test-swift"
        }
        fn dim(&self) -> usize {
            33
        }
        fn semantic_floor(&self) -> f32 {
            0.3
        }
        fn semantic_margin(&self) -> f32 {
            0.1
        }
        async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
            // SwiftUI titles share one axis; every other title gets an axis of its own.
            let mut v = vec![0.0; 33];
            let slot = if text.contains("SwiftUI") {
                0
            } else {
                1 + text.bytes().map(usize::from).sum::<usize>() % 32
            };
            v[slot] = 1.0;
            Ok(v)
        }
    }

    #[tokio::test]
    async fn embedding_groups_come_first_and_keywords_group_the_rest() {
        let items = fixture_items();
        let engine = Arc::new(SemanticEngine::new(Arc::new(SwiftOnly)));
        let (clusters, by) = group_batch(Some(engine), &items).await;
        assert_eq!(by, "embeddings");
        assert_eq!(clusters[0], (0..8).collect::<Vec<_>>());
        let (groups, _) = build_groups(&items, clusters, &[], true);
        let labels: Vec<&str> = groups.iter().map(|g| g.label.as_str()).collect();
        assert_eq!(labels, ["SwiftUI animation", "Async Rust", "Sourdough"]);
        let (_, by) = group_batch(None, &items).await;
        assert_eq!(by, "keywords");
    }

    #[test]
    fn folders_group_before_words_and_labels_fall_back() {
        let items: Vec<GroupItem> = (0..6)
            .map(|n| GroupItem {
                id: format!("f{n}"),
                title: format!("Untitled {n}"),
                folder: vec!["Recipes".into()],
                domain: None,
            })
            .chain((0..6).map(|n| GroupItem {
                id: format!("o{n}"),
                title: format!("Note {n}"),
                folder: Vec::new(),
                domain: None,
            }))
            .collect();
        let clusters = keyword_clusters(&items);
        let (groups, _) = build_groups(&items, clusters, &[], false);
        assert_eq!(groups[0].count, 6);
        assert!(groups[0].capture_ids.iter().all(|id| id.starts_with('f')));
        assert_eq!(groups[0].suggested_space, "inbox");
    }

    #[test]
    fn reads_markdown_folders_with_titles_tags_and_skips() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("Ideas/Deep")).unwrap();
        std::fs::create_dir_all(root.join(".obsidian")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        std::fs::write(
            root.join("Ideas/Deep/one.md"),
            "---\ntags: [design, ui]\n---\n# Grid systems\n\nNotes on grids.\n",
        )
        .unwrap();
        std::fs::write(
            root.join("two.md"),
            "---\ntitle: x\ntags:\n  - reading\n  - '#books'\n---\nNo heading here.\n",
        )
        .unwrap();
        std::fs::write(root.join(".obsidian/workspace.md"), "# hidden\n").unwrap();
        std::fs::write(root.join("node_modules/pkg/README.md"), "# readme\n").unwrap();
        std::fs::write(root.join("empty.md"), "---\ntags: a\n---\n\n").unwrap();
        std::fs::write(root.join("notes.txt"), "not markdown").unwrap();

        let mut entries = read_markdown_folder(root);
        entries.sort_by(|a, b| a.title.cmp(&b.title));
        let got: Vec<(&str, Vec<String>, Vec<String>)> = entries
            .iter()
            .map(|e| (e.title.as_str(), e.tags.clone(), e.folder.clone()))
            .collect();
        assert_eq!(
            got,
            [
                (
                    "Grid systems",
                    vec!["design".to_string(), "ui".to_string()],
                    vec!["Ideas".to_string(), "Deep".to_string()]
                ),
                (
                    "two",
                    vec!["reading".to_string(), "books".to_string()],
                    vec![]
                ),
            ]
        );
        assert_eq!(
            entries[0].key.as_deref(),
            Some("import/markdown/ideas/deep/one")
        );
        assert!(entries[0].body.contains("Notes on grids."));
    }

    #[test]
    fn plist_xml_converts_to_json_and_walks_safari_tree() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Children</key>
	<array>
		<dict>
			<key>Children</key>
			<array>
				<dict>
					<key>URIDictionary</key>
					<dict><key>title</key><string>Fish &amp; Chips</string></dict>
					<key>URLString</key><string>https://fish.example/</string>
					<key>WebBookmarkType</key><string>WebBookmarkTypeLeaf</string>
				</dict>
			</array>
			<key>Title</key><string>BookmarksBar</string>
			<key>WebBookmarkType</key><string>WebBookmarkTypeList</string>
		</dict>
		<dict>
			<key>Children</key>
			<array>
				<dict>
					<key>ReadingList</key>
					<dict><key>DateAdded</key><date>2024-05-01T10:00:00Z</date></dict>
					<key>URIDictionary</key>
					<dict><key>title</key><string>Later</string></dict>
					<key>URLString</key><string>https://later.example/a</string>
					<key>WebBookmarkType</key><string>WebBookmarkTypeLeaf</string>
					<key>Sync</key><dict><key>Data</key><data>AAEC</data></dict>
				</dict>
			</array>
			<key>Title</key><string>com.apple.ReadingList</string>
			<key>WebBookmarkType</key><string>WebBookmarkTypeList</string>
		</dict>
	</array>
	<key>Title</key><string></string>
	<key>WebBookmarkType</key><string>WebBookmarkTypeList</string>
</dict>
</plist>"#;
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("Bookmarks.plist");
        std::fs::write(&path, xml).unwrap();
        let entries = read_safari_plist(&path).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].title, "Fish & Chips");
        assert!(entries[0].folder.is_empty());
        assert_eq!(entries[1].folder, ["Reading List"]);
        assert_eq!(entries[1].added, Some(1_714_557_600));
    }

    async fn poll_done(app: &axum::Router, id: &str) -> serde_json::Value {
        for _ in 0..200 {
            let (code, job) = send_json(app, "GET", &format!("/api/v1/import/{id}"), None).await;
            assert_eq!(code, StatusCode::OK, "{job}");
            match job["state"].as_str() {
                Some("done") | Some("failed") => return job,
                _ => tokio::time::sleep(Duration::from_millis(25)).await,
            }
        }
        panic!("import did not finish");
    }

    #[tokio::test]
    async fn import_job_saves_groups_and_applies_choices() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let state = test_state(paths.root.clone(), None);
        let home = paths.root.join(".test-home");
        let children: Vec<serde_json::Value> = TITLES
            .iter()
            .enumerate()
            .map(|(n, t)| {
                serde_json::json!({"type": "url", "name": t,
                    "url": format!("https://site{n}.example/page"),
                    "date_added": format!("{}", 13_300_000_000_000_000u64 + n as u64 * 1_000_000)})
            })
            .collect();
        let bookmarks = serde_json::json!({"roots": {"bookmark_bar": {"type": "folder", "children": children}}});
        let profile = home.join("Library/Application Support/Google/Chrome/Default");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("Bookmarks"), bookmarks.to_string()).unwrap();
        let already = thatthing_protocol::CaptureRequest {
            content: "https://site0.example/page".into(),
            source_url: Some("https://site0.example/page".into()),
            intent: "saved before".into(),
            skip_enrich: true,
            ..Default::default()
        };
        let cfg_now = state.store.load_config().unwrap();
        state
            .store
            .capture_without_enrichment(&cfg_now, already)
            .unwrap();
        let app = build_app(state.clone());

        let (code, sources) = send_json(&app, "GET", "/api/import/sources", None).await;
        assert_eq!(code, StatusCode::OK, "{sources}");
        assert_eq!(sources["max_batch"], MAX_IMPORT_BATCH);
        let chrome = &sources["sources"][0];
        assert_eq!(
            (chrome["id"].as_str(), chrome["count"].as_u64()),
            (Some("chrome"), Some(30))
        );
        assert_eq!(chrome["detail"], "30 bookmarks");
        assert_eq!(sources["sources"][4]["detail"], "Not found");
        assert_eq!(sources["sources"][5]["detail"], "Choose a folder");

        let (code, err) = send_json(
            &app,
            "POST",
            "/api/import",
            Some(serde_json::json!({"sources": ["markdown"]})),
        )
        .await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "{err}");

        let (code, job) = send_json(
            &app,
            "POST",
            "/api/v1/import",
            Some(serde_json::json!({"sources": ["chrome"]})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{job}");
        assert_eq!(job["state"], "reading");
        let job = poll_done(&app, job["id"].as_str().unwrap()).await;
        assert_eq!(job["state"], "done", "{job}");
        let result = &job["result"];
        assert_eq!(result["found"], 30);
        assert_eq!(result["skipped_duplicates"], 1);
        assert_eq!(result["imported"], 29);
        assert_eq!(result["enrichment_queued"], 29);
        assert_eq!(result["grouped_by"], "keywords");
        assert_eq!(job["done"], 29);
        let labels: Vec<&str> = result["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| g["label"].as_str().unwrap())
            .collect();
        assert_eq!(labels, ["Async Rust", "SwiftUI animation", "Sourdough"]);

        let swift = &result["groups"][1];
        let first_id = swift["capture_ids"][0].as_str().unwrap().to_string();
        let item = state.store.read_capture(&first_id).unwrap().unwrap();
        assert_eq!(item.frontmatter.space, "inbox");
        assert_eq!(item.frontmatter.intent, "");
        assert_eq!(
            item.frontmatter.enrichment_status.as_deref(),
            Some(thatthing_index::ENRICHMENT_PENDING)
        );
        assert!(item.frontmatter.tags.contains(&"imported".to_string()));
        assert!(item.frontmatter.tags.contains(&"chrome".to_string()));

        let (code, applied) = send_json(
            &app,
            "POST",
            "/api/import/groups",
            Some(serde_json::json!({"groups": [
                {"capture_ids": swift["capture_ids"], "intent": "Study later", "space": "reading"},
                {"capture_ids": result["groups"][2]["capture_ids"], "intent": "", "space": "no-such-space"}
            ]})),
        )
        .await;
        assert_eq!(code, StatusCode::OK, "{applied}");
        assert_eq!(
            applied["updated"], 7,
            "the second choice names no intent and an unknown space"
        );
        let item = state.store.read_capture(&first_id).unwrap().unwrap();
        assert_eq!(item.frontmatter.space, "reading");
        assert_eq!(item.frontmatter.intent, "Study later");

        let (code, again) = send_json(
            &app,
            "POST",
            "/api/import",
            Some(serde_json::json!({"sources": ["chrome"]})),
        )
        .await;
        assert_eq!(code, StatusCode::OK);
        let again = poll_done(&app, again["id"].as_str().unwrap()).await;
        assert_eq!(again["result"]["imported"], 0);
        assert_eq!(again["result"]["skipped_duplicates"], 30);

        let (code, _) = send_json(&app, "GET", "/api/import/nope", None).await;
        assert_eq!(code, StatusCode::NOT_FOUND);
    }
}
