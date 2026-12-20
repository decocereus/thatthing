//! Drafts a profile from what the user's AI apps already know about them: Claude Code memory,
//! global instruction files, saves tagged `about-me` and the current profile. Nothing here
//! writes the profile; the app saves the draft through the normal profile path.

use crate::agent_rules::strip_rules_block;
use crate::captures::list_captures;
use crate::config::VaultPaths;
use crate::fs_util::{collapse_whitespace, truncate_chars};
use crate::profile::load_profile;
use crate::sensitive::find_sensitive;
use serde_json::Value;
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use thatthing_protocol::{ProfileDraftLine, ProfileDraftSection, ProfileSource, ProjectSuggestion};

/// Section names in profile order, matching `DEFAULT_PROFILE_TEMPLATE`.
pub const PROFILE_SECTIONS: [&str; 5] = [
    "About Me",
    "Focus & Projects",
    "Tools & Taste",
    "Communication",
    "Working Constraints",
];
const ABOUT: usize = 0;
const FOCUS: usize = 1;
const TOOLS: usize = 2;
const COMMS: usize = 3;
const RULES: usize = 4;

pub const MAX_DRAFT_LINES_PER_SECTION: usize = 6;
pub const MAX_DRAFT_LINE_CHARS: usize = 200;
const MAX_FILE_BYTES: usize = 16 * 1024;
const MAX_TOTAL_BYTES: usize = 24 * 1024;
/// Read this much before removing That Thing's rules block, so the block never eats the budget.
const MAX_RAW_BYTES: u64 = 256 * 1024;
const MAX_MEMORY_FILES: usize = 400;
const MIN_LINE_CHARS: usize = 12;
const MAX_LINE_CHARS: usize = 220;
const MAX_PROJECT_SUGGESTIONS: usize = 6;
const MAX_PROJECT_NAME_CHARS: usize = 40;

/// (id, chip label) in the order sources are read and shown.
const SOURCES: &[(&str, &str)] = &[
    ("current-profile", "Current profile"),
    ("claude-md", "CLAUDE.md"),
    ("claude-memory", "Claude memory"),
    ("codex-agents", "Codex AGENTS.md"),
    ("opencode-agents", "OpenCode AGENTS.md"),
    ("antigravity-agents", "Antigravity AGENTS.md"),
    ("vault-about-me", "About me saves"),
];

/// The cleaned text of one source, ready to draft from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceText {
    pub id: String,
    pub label: String,
    pub text: String,
}

fn label_for(id: &str) -> &'static str {
    SOURCES
        .iter()
        .find(|(sid, _)| *sid == id)
        .map(|(_, label)| *label)
        .unwrap_or("")
}

fn single_file(home: &Path, id: &str) -> Option<PathBuf> {
    match id {
        "claude-md" => Some(home.join(".claude").join("CLAUDE.md")),
        "codex-agents" => Some(home.join(".codex").join("AGENTS.md")),
        "opencode-agents" => Some(home.join(".config").join("opencode").join("AGENTS.md")),
        "antigravity-agents" => {
            let primary = home.join(".gemini").join("AGENTS.md");
            if primary.exists() {
                Some(primary)
            } else {
                let legacy = home.join(".gemini").join("config").join("AGENTS.md");
                if legacy.exists() {
                    Some(legacy)
                } else {
                    Some(primary)
                }
            }
        }
        _ => None,
    }
}

/// `<home>/.claude/projects/*/memory/*.md`, newest first.
fn claude_memory_files(home: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(projects) = std::fs::read_dir(home.join(".claude").join("projects")) else {
        return Vec::new();
    };
    for project in projects.flatten() {
        let Ok(entries) = std::fs::read_dir(project.path().join("memory")) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_md = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("md"));
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if is_md && meta.is_file() {
                files.push((meta.modified().ok(), path));
            }
            if files.len() >= MAX_MEMORY_FILES {
                break;
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files.into_iter().map(|(_, p)| p).collect()
}

/// Text of a regular file, or `None` when it is missing, unreadable or looks binary.
fn read_text_file(path: &Path) -> Option<String> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_RAW_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    let replaced = text
        .chars()
        .filter(|&c| c == char::REPLACEMENT_CHARACTER)
        .count();
    // A cut at the read limit can split one character; more than a few means it isn't text.
    (replaced <= 4).then(|| text.into_owned())
}

fn strip_frontmatter(text: &str) -> &str {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return text;
    };
    match rest.find("\n---") {
        Some(end) => {
            let after = &rest[end + 4..];
            after.split_once('\n').map_or("", |(_, body)| body)
        }
        None => text,
    }
}

/// Drops the rules block and every line that holds a credential or payment number, then cuts
/// the text at a line boundary within `cap` bytes.
fn clean_text(text: &str, cap: usize) -> String {
    let stripped = strip_rules_block(text);
    let mut out = String::new();
    for line in stripped.lines() {
        if !find_sensitive(line).is_empty() {
            continue;
        }
        if out.len() + line.len() + 1 > cap {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn meaningful_line_count(text: &str) -> usize {
    strip_rules_block(text)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "-" && *l != "*")
        .count()
}

fn is_about_me_tag(tag: &str) -> bool {
    let squashed: String = tag
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    squashed == "aboutme"
}

fn about_me_captures(paths: &VaultPaths) -> Vec<thatthing_protocol::CaptureItem> {
    list_captures(paths)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.frontmatter.status != "archived")
        .filter(|c| c.frontmatter.tags.iter().any(|t| is_about_me_tag(t)))
        .collect()
}

/// The profile's own text, without the empty template bullets.
fn current_profile_text(paths: &VaultPaths) -> String {
    let content = load_profile(paths).map(|s| s.content).unwrap_or_default();
    if meaningful_profile_lines(&content) == 0 {
        return String::new();
    }
    content
}

fn meaningful_profile_lines(content: &str) -> usize {
    content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && *l != "-" && *l != "*")
        .count()
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn source(id: &str, detail: String, count: usize) -> ProfileSource {
    ProfileSource {
        id: id.to_string(),
        label: label_for(id).to_string(),
        detail,
        count,
        available: count > 0,
    }
}

/// What each profile source holds on this Mac. Reads `home` for the AI apps' files and the
/// vault for `about-me` saves and the current profile.
pub fn discover_profile_sources(home: &Path, paths: &VaultPaths) -> Vec<ProfileSource> {
    let order = [
        "claude-memory",
        "claude-md",
        "codex-agents",
        "opencode-agents",
        "antigravity-agents",
        "vault-about-me",
        "current-profile",
    ];
    order
        .iter()
        .map(|&id| match id {
            "claude-memory" => {
                let n = claude_memory_files(home)
                    .iter()
                    .filter(|p| read_text_file(p).is_some_and(|t| meaningful_line_count(&t) > 0))
                    .count();
                let detail = if n == 0 {
                    "No memory notes found".to_string()
                } else {
                    format!("{} in ~/.claude/projects", plural(n, "note", "notes"))
                };
                source(id, detail, n)
            }
            "vault-about-me" => {
                let n = about_me_captures(paths).len();
                let detail = if n == 0 {
                    "No saves tagged about-me".to_string()
                } else {
                    plural(n, "save", "saves")
                };
                source(id, detail, n)
            }
            "current-profile" => {
                let n = meaningful_profile_lines(&current_profile_text(paths));
                let detail = if n == 0 {
                    "Empty".to_string()
                } else {
                    plural(n, "line", "lines")
                };
                source(id, detail, n)
            }
            _ => {
                let text = single_file(home, id).and_then(|p| read_text_file(&p));
                let n = text.as_deref().map(meaningful_line_count).unwrap_or(0);
                let detail = match (&text, n) {
                    (None, _) => "Not found".to_string(),
                    (Some(_), 0) => "Empty".to_string(),
                    _ => plural(n, "line", "lines"),
                };
                source(id, detail, n)
            }
        })
        .collect()
}

fn gather(home: &Path, paths: &VaultPaths, id: &str, cap: usize) -> String {
    let cap = cap.min(MAX_FILE_BYTES);
    match id {
        "claude-memory" => {
            let mut out = String::new();
            for file in claude_memory_files(home) {
                let Some(text) = read_text_file(&file) else {
                    continue;
                };
                let room = cap.saturating_sub(out.len());
                if room < 64 {
                    break;
                }
                let cleaned = clean_text(strip_frontmatter(&text), room);
                if !cleaned.trim().is_empty() {
                    out.push_str(&cleaned);
                    out.push('\n');
                }
            }
            out
        }
        "vault-about-me" => {
            let mut out = String::new();
            for item in about_me_captures(paths) {
                let fm = &item.frontmatter;
                let text = [fm.title.as_str(), fm.intent.as_str(), item.body.as_str()]
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n");
                let room = cap.saturating_sub(out.len());
                if room < 64 {
                    break;
                }
                out.push_str(&clean_text(&text, room));
                out.push('\n');
            }
            out
        }
        "current-profile" => clean_text(&current_profile_text(paths), cap),
        _ => single_file(home, id)
            .and_then(|p| read_text_file(&p))
            .map(|t| clean_text(&t, cap))
            .unwrap_or_default(),
    }
}

/// Reads the chosen sources within the draft budget (16 KB a source, about 24 KB in all), without
/// That Thing's rules block or any line that looks like a credential. Unknown ids are ignored.
pub fn read_profile_sources(home: &Path, paths: &VaultPaths, ids: &[String]) -> Vec<SourceText> {
    let selected: Vec<(&str, &str)> = SOURCES
        .iter()
        .filter(|(id, _)| ids.iter().any(|x| x.trim() == *id))
        .copied()
        .collect();
    let mut remaining = MAX_TOTAL_BYTES;
    let mut out = Vec::new();
    for (n, (id, label)) in selected.iter().enumerate() {
        let left = selected.len() - n;
        let cap = (remaining / left).min(MAX_FILE_BYTES);
        let text = gather(home, paths, id, cap);
        remaining = remaining.saturating_sub(text.len());
        if !text.trim().is_empty() {
            out.push(SourceText {
                id: id.to_string(),
                label: label.to_string(),
                text,
            });
        }
    }
    out
}

fn section_for_heading(heading: &str) -> Option<usize> {
    let h = heading.trim().to_lowercase().replace(" and ", " & ");
    PROFILE_SECTIONS.iter().position(|s| s.to_lowercase() == h)
}

fn strip_list_marker(line: &str) -> (&str, bool) {
    for marker in ["- [ ] ", "- [x] ", "- ", "* ", "+ "] {
        if let Some(rest) = line.strip_prefix(marker) {
            return (rest, true);
        }
    }
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits > 0
        && let Some(rest) = line[digits..]
            .strip_prefix(". ")
            .or_else(|| line[digits..].strip_prefix(") "))
    {
        return (rest, true);
    }
    (line, false)
}

fn clean_inline(text: &str) -> String {
    let text = text
        .replace("**", "")
        .replace("__", "")
        .replace(['\u{2019}', '\u{2018}'], "'");
    collapse_whitespace(text.trim_start_matches('>').trim())
}

/// True when nothing but bare URLs and Markdown links (`[text](target)`) is left on the line.
fn is_link_only(text: &str) -> bool {
    let mut rest = String::new();
    let mut tail = text;
    while let Some(open) = tail.find('[') {
        let Some(close) = tail[open..].find("](").map(|i| open + i) else {
            break;
        };
        let Some(end) = tail[close..].find(')').map(|i| close + i) else {
            break;
        };
        rest.push_str(&tail[..open]);
        rest.push(' ');
        tail = &tail[end + 1..];
    }
    rest.push_str(tail);
    !rest
        .split_whitespace()
        .any(|w| !w.contains("://") && w.chars().any(char::is_alphanumeric))
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        current.push(c);
        let ends = matches!(c, '.' | '!' | '?') && chars.get(i + 1).is_none_or(|n| *n == ' ');
        if ends {
            out.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.trim().is_empty() {
        out.push(current.trim().to_string());
    }
    out
}

/// Bullet lines and short sentences worth drafting from, each with the section of the heading
/// above it when that heading is one of the profile's sections.
fn candidate_lines(text: &str) -> Vec<(String, Option<usize>)> {
    let mut out = Vec::new();
    let mut in_fence = false;
    let mut section = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || line.is_empty() || line.starts_with('|') || line.starts_with('<') {
            continue;
        }
        if line.starts_with('#') {
            section = section_for_heading(line.trim_start_matches('#'));
            continue;
        }
        let (body, bullet) = strip_list_marker(line);
        let body = clean_inline(body);
        let pieces = if bullet {
            vec![body]
        } else {
            split_sentences(&body)
        };
        for piece in pieces {
            let len = piece.chars().count();
            if (MIN_LINE_CHARS..=MAX_LINE_CHARS).contains(&len) && !is_link_only(&piece) {
                out.push((piece, section));
            }
        }
    }
    out
}

fn has_phrase(hay: &str, phrase: &str) -> bool {
    hay.match_indices(phrase).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + phrase.len()..].chars().next();
        before.is_none_or(|c| !c.is_alphanumeric()) && after.is_none_or(|c| !c.is_alphanumeric())
    })
}

const ABOUT_WORDS: &[&str] = &[
    "i am",
    "i'm",
    "my name",
    "role",
    "based in",
    "live in",
    "i live",
    "i work as",
    "i work at",
    "my job",
    "my background",
];
const FOCUS_WORDS: &[&str] = &[
    "project",
    "projects",
    "working on",
    "building",
    "build",
    "ship",
    "shipping",
    "launch",
    "launching",
    "goal",
    "goals",
    "deadline",
    "roadmap",
    "startup",
];
const TOOLS_WORDS: &[&str] = &[
    "prefer",
    "prefers",
    "preferred",
    "i use",
    "uses",
    "editor",
    "terminal",
    "stack",
    "framework",
    "font",
    "theme",
    "taste",
    "rust",
    "swift",
    "swiftui",
    "typescript",
    "javascript",
    "python",
    "golang",
    "kotlin",
    "java",
    "ruby",
    "react",
    "next.js",
    "vue",
    "svelte",
    "node",
    "deno",
    "bun",
    "pnpm",
    "npm",
    "yarn",
    "cargo",
    "xcode",
    "vim",
    "neovim",
    "emacs",
    "vscode",
    "vs code",
    "cursor",
    "zed",
    "git",
    "github",
    "docker",
    "postgres",
    "sqlite",
    "tailwind",
    "figma",
    "notion",
    "obsidian",
    "linear",
    "raycast",
    "homebrew",
    "tmux",
    "zsh",
    "macos",
    "ios",
];
const COMMS_WORDS: &[&str] = &[
    "answer",
    "answers",
    "respond",
    "response",
    "responses",
    "reply",
    "replies",
    "tone",
    "concise",
    "short",
    "brief",
    "verbose",
    "push back",
    "pushback",
    "explain",
    "explanation",
    "explanations",
    "format",
    "formatting",
    "emoji",
    "emojis",
    "jargon",
    "prose",
];
const RULE_WORDS: &[&str] = &[
    "never",
    "don't",
    "dont",
    "do not",
    "always",
    "must",
    "ask before",
    "avoid",
    "without asking",
];

/// Picks the section with the most keyword hits. Ties go to the earlier section in
/// `[Focus, About, Communication, Tools, Constraints]`, except that a line opening with "never",
/// "always" and the like is a constraint before it is a tool preference.
fn classify(text: &str) -> Option<usize> {
    let lower = text.to_lowercase();
    let hits = |words: &[&str]| words.iter().filter(|w| has_phrase(&lower, w)).count();
    let opens_with_rule = RULE_WORDS.iter().any(|w| {
        lower
            .strip_prefix(w)
            .is_some_and(|rest| rest.starts_with(' ') || rest.starts_with(','))
    });
    let order = if opens_with_rule {
        [FOCUS, ABOUT, COMMS, RULES, TOOLS]
    } else {
        [FOCUS, ABOUT, COMMS, TOOLS, RULES]
    };
    let score = |section: usize| match section {
        FOCUS => hits(FOCUS_WORDS),
        ABOUT => hits(ABOUT_WORDS),
        COMMS => hits(COMMS_WORDS),
        TOOLS => hits(TOOLS_WORDS),
        _ => hits(RULE_WORDS),
    };
    let mut best: Option<(usize, usize)> = None;
    for section in order {
        let s = score(section);
        if s > 0 && best.is_none_or(|(_, top)| s > top) {
            best = Some((section, s));
        }
    }
    best.map(|(section, _)| section)
}

fn dedupe_key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn empty_sections() -> Vec<ProfileDraftSection> {
    PROFILE_SECTIONS
        .iter()
        .map(|name| ProfileDraftSection {
            name: name.to_string(),
            lines: Vec::new(),
        })
        .collect()
}

/// Builds a draft without a model: bullet lines and short sentences from each source, sorted
/// into sections by keyword, at most six a section, earlier lines first. Lines from the current
/// profile stay in their section; `about-me` saves default to About Me.
pub fn assemble_profile_draft(sources: &[SourceText]) -> Vec<ProfileDraftSection> {
    let mut sections = empty_sections();
    let mut seen = HashSet::new();
    for src in sources {
        for (text, heading) in candidate_lines(&src.text) {
            let section = match src.id.as_str() {
                "current-profile" => heading.or_else(|| classify(&text)).or(Some(ABOUT)),
                "vault-about-me" => classify(&text).or(Some(ABOUT)),
                _ => classify(&text),
            };
            let Some(section) = section else {
                continue;
            };
            let lines = &mut sections[section].lines;
            if lines.len() >= MAX_DRAFT_LINES_PER_SECTION || !seen.insert(dedupe_key(&text)) {
                continue;
            }
            lines.push(ProfileDraftLine {
                text,
                source: src.label.clone(),
            });
        }
    }
    sections
}

/// The draft as profile Markdown with the template's headings. Empty sections are left out,
/// except About Me, which opens every profile.
pub fn render_profile_draft(sections: &[ProfileDraftSection]) -> String {
    let bullets = |name: &str| -> Vec<String> {
        sections
            .iter()
            .find(|s| s.name == name)
            .map(|s| {
                s.lines
                    .iter()
                    .map(|l| collapse_whitespace(l.text.trim_start_matches('#')))
                    .filter(|t| !t.is_empty())
                    .map(|t| format!("- {t}"))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = String::from("# About Me\n\n");
    let about = bullets(PROFILE_SECTIONS[ABOUT]);
    if !about.is_empty() {
        out.push_str(&about.join("\n"));
        out.push_str("\n\n");
    }
    for name in &PROFILE_SECTIONS[1..] {
        let lines = bullets(name);
        if lines.is_empty() {
            continue;
        }
        out.push_str(&format!("## {name}\n{}\n\n", lines.join("\n")));
    }
    format!("{}\n", out.trim_end())
}

/// Asks an agent for the draft as strict JSON, naming the source of every line.
pub fn build_profile_draft_prompt(sources: &[SourceText]) -> String {
    let labels: Vec<String> = sources.iter().map(|s| format!("\"{}\"", s.label)).collect();
    let mut prompt = format!(
        "Draft a short personal profile of the user from the notes below. They come from the \
user's own AI app settings and notes.\n\n\
Reply with JSON only, no prose and no code fence, in exactly this shape:\n\
{{\"sections\":{{\"About Me\":[{{\"text\":\"...\",\"source\":\"...\"}}],\"Focus & Projects\":[],\
\"Tools & Taste\":[],\"Communication\":[],\"Working Constraints\":[]}}}}\n\n\
Rules:\n\
- Use only facts the notes state. Do not guess or add anything.\n\
- Each line is one short fact under {MAX_DRAFT_LINE_CHARS} characters, written without \"I\" or \
\"you\", for example \"Prefers short answers with code first\".\n\
- At most {MAX_DRAFT_LINES_PER_SECTION} lines per section. Leave a section empty when the notes \
say nothing for it.\n\
- \"source\" is the label of the notes the fact came from, one of: {}.\n\
- Leave out secrets, credentials, and other people's private details.\n\
- Leave out instructions that are about That Thing itself.\n\n",
        labels.join(", ")
    );
    for src in sources {
        prompt.push_str(&format!(
            "<notes source=\"{}\">\n{}\n</notes>\n\n",
            src.label,
            src.text.trim()
        ));
    }
    prompt
}

/// The first balanced JSON object in `raw`, skipping any prose or code fence around it.
fn first_json_object(raw: &str) -> Option<Value> {
    let start = raw.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, c) in raw[start..].char_indices() {
        if in_string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return serde_json::from_str(&raw[start..start + i + 1]).ok();
                }
            }
            _ => {}
        }
    }
    None
}

fn section_lines(value: &Value) -> Vec<(usize, &Value)> {
    let sections = value.get("sections").unwrap_or(value);
    let mut out = Vec::new();
    match sections {
        Value::Object(map) => {
            for (name, lines) in map {
                if let Some(idx) = section_for_heading(name) {
                    out.push((idx, lines));
                }
            }
        }
        Value::Array(list) => {
            for entry in list {
                let idx = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .and_then(section_for_heading);
                if let (Some(idx), Some(lines)) = (idx, entry.get("lines")) {
                    out.push((idx, lines));
                }
            }
        }
        _ => {}
    }
    out
}

/// Reads an agent's reply to `build_profile_draft_prompt`. Lines without a known source, with a
/// credential, or past the per-section cap are dropped. `None` when nothing usable is left.
pub fn parse_agent_profile_draft(raw: &str, labels: &[String]) -> Option<Vec<ProfileDraftSection>> {
    let value = first_json_object(raw)?;
    let mut sections = empty_sections();
    let mut seen = HashSet::new();
    for (idx, lines) in section_lines(&value) {
        for line in lines.as_array().into_iter().flatten() {
            let (Some(text), Some(source)) = (
                line.get("text").and_then(Value::as_str),
                line.get("source").and_then(Value::as_str),
            ) else {
                continue;
            };
            let Some(label) = labels
                .iter()
                .find(|l| l.eq_ignore_ascii_case(source.trim()))
            else {
                continue;
            };
            let (text, _) = strip_list_marker(text.trim());
            let text = collapse_whitespace(text.trim_start_matches('#'));
            if text.is_empty() || !find_sensitive(&text).is_empty() {
                continue;
            }
            let text = truncate_chars(&text, MAX_DRAFT_LINE_CHARS);
            let out = &mut sections[idx].lines;
            if out.len() >= MAX_DRAFT_LINES_PER_SECTION || !seen.insert(dedupe_key(&text)) {
                continue;
            }
            out.push(ProfileDraftLine {
                text,
                source: label.clone(),
            });
        }
    }
    sections
        .iter()
        .any(|s| !s.lines.is_empty())
        .then_some(sections)
}

const PROJECT_PREFIXES: &[&str] = &[
    "working on ",
    "building ",
    "shipping ",
    "launching ",
    "currently ",
];

/// One project from a `Focus & Projects` bullet: the name before the first `:`, ` - ` or ` — `,
/// and the rest as its goal. After "Working on", "Building" and the like, a comma also ends the
/// name ("Working on Tidepool, a tide app"). A bullet with no separator counts only when it is a
/// short name.
fn project_from_bullet(text: &str) -> Option<(String, String)> {
    let text = clean_inline(text);
    let mut text = text.trim();
    let mut separators = vec![":", " - ", " \u{2014} ", " \u{2013} "];
    for prefix in PROJECT_PREFIXES {
        if text.len() > prefix.len()
            && text
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        {
            text = text[prefix.len()..].trim();
            separators.push(", ");
        }
    }
    let cut = separators
        .iter()
        .filter_map(|sep| text.find(sep).map(|i| (i, sep.len())))
        .min_by_key(|(i, _)| *i);
    let (name, goal) = match cut {
        Some((i, len)) => (
            text[..i].trim(),
            text[i + len..].trim().trim_end_matches('.'),
        ),
        None => (text.trim_end_matches('.'), ""),
    };
    let name = name.trim_matches(|c: char| c == '`' || c == '*' || c == '_' || c == '"');
    let words = name.split_whitespace().count();
    let plausible = !name.is_empty()
        && name.chars().count() <= MAX_PROJECT_NAME_CHARS
        && name.chars().any(char::is_alphanumeric)
        && words <= if goal.is_empty() { 4 } else { 6 }
        && !name.contains("://");
    plausible.then(|| (name.to_string(), goal.to_string()))
}

/// Projects named in the profile's `## Focus & Projects` bullets, at most six.
pub fn project_suggestions_from_profile(content: &str) -> Vec<ProjectSuggestion> {
    let mut out: Vec<ProjectSuggestion> = Vec::new();
    let mut in_focus = false;
    let mut seen = HashSet::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.starts_with('#') {
            in_focus = section_for_heading(line.trim_start_matches('#')) == Some(FOCUS);
            continue;
        }
        if !in_focus {
            continue;
        }
        let (body, bullet) = strip_list_marker(line);
        if !bullet {
            continue;
        }
        let Some((name, goal)) = project_from_bullet(body) else {
            continue;
        };
        if !seen.insert(dedupe_key(&name)) {
            continue;
        }
        out.push(ProjectSuggestion {
            name,
            goal,
            source: "Profile".to_string(),
        });
        if out.len() >= MAX_PROJECT_SUGGESTIONS {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::init_vault;
    use tempfile::TempDir;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn fixture_home(home: &Path) {
        write(
            &home.join(".claude/CLAUDE.md"),
            "# Global rules\n\n\
- Always answer concisely and push back when I'm wrong.\n\
- Never run pkill or killall; track exact PIDs.\n\
- I'm a product designer based in Lisbon.\n\
- OpenAI key: sk-proj-abcdefghijklmnopqrstuvwxyz123456\n\
\n\
<!-- thatthing:rules:start -->\n\
## That Thing (my personal library)\n\
- When a task touches one of my projects, call brain_recall first.\n\
<!-- thatthing:rules:end -->\n\
\n\
```sh\nnever shown because it sits in a code fence\n```\n\
| a table row that should be skipped entirely |\n\
- https://example.com/only-a-link\n",
        );
        write(
            &home.join(".codex/AGENTS.md"),
            "- Prefer Rust and SwiftUI for native apps.\n- Use pnpm, not npm.\n",
        );
        write(
            &home.join(".claude/projects/-Users-me-tidepool/memory/project.md"),
            "---\nname: tidepool\ndescription: about the project\n---\n\n\
Working on Tidepool, a tide chart app for surfers. The launch is set for March.\n",
        );
        write(
            &home.join(".claude/projects/-Users-me-other/memory/MEMORY.md"),
            "- [Tidepool](project.md)\n",
        );
        write(&home.join(".config/opencode/AGENTS.md"), "\n\n");
    }

    #[test]
    fn discovers_sources_and_counts_lines_without_the_rules_block() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        fixture_home(&home);
        let cfg = init_vault(tmp.path().join("vault")).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);

        let sources = discover_profile_sources(&home, &paths);
        let by_id = |id: &str| sources.iter().find(|s| s.id == id).unwrap().clone();
        assert_eq!(sources.len(), 7);

        let memory = by_id("claude-memory");
        assert_eq!(memory.count, 2);
        assert_eq!(memory.detail, "2 notes in ~/.claude/projects");
        assert!(memory.available);

        let claude = by_id("claude-md");
        // Heading, five bullets, the fence (3 lines) and the table; the rules block is not counted.
        assert_eq!(claude.count, 10, "{claude:?}");
        assert_eq!(claude.detail, "10 lines");
        assert_eq!(claude.label, "CLAUDE.md");

        assert_eq!(by_id("codex-agents").detail, "2 lines");
        let opencode = by_id("opencode-agents");
        assert!(!opencode.available);
        assert_eq!(opencode.detail, "Empty");
        let antigravity = by_id("antigravity-agents");
        assert!(!antigravity.available);
        assert_eq!(antigravity.detail, "Not found");
        assert!(!by_id("vault-about-me").available);
        assert!(!by_id("current-profile").available);

        // Falls back to legacy `~/.gemini/config/AGENTS.md` when `~/.gemini/AGENTS.md` is absent,
        // and prefers `~/.gemini/AGENTS.md` when present.
        write(
            &home.join(".gemini/config/AGENTS.md"),
            "I prefer concise legacy notes.\n",
        );
        let legacy_sources = discover_profile_sources(&home, &paths);
        let agy_legacy = legacy_sources
            .iter()
            .find(|s| s.id == "antigravity-agents")
            .unwrap();
        assert!(agy_legacy.available);
        assert_eq!(agy_legacy.count, 1);

        write(
            &home.join(".gemini/AGENTS.md"),
            "Primary Antigravity rule line 1.\nPrimary Antigravity rule line 2.\n",
        );
        let primary_sources = discover_profile_sources(&home, &paths);
        let agy_primary = primary_sources
            .iter()
            .find(|s| s.id == "antigravity-agents")
            .unwrap();
        assert!(agy_primary.available);
        assert_eq!(agy_primary.count, 2);
    }

    #[test]
    fn local_draft_sorts_lines_and_skips_rules_secrets_and_noise() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        fixture_home(&home);
        let cfg = init_vault(tmp.path().join("vault")).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);

        let ids: Vec<String> = ["claude-md", "codex-agents", "claude-memory", "nope"]
            .map(String::from)
            .to_vec();
        let sources = read_profile_sources(&home, &paths, &ids);
        let labels: Vec<&str> = sources.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["CLAUDE.md", "Claude memory", "Codex AGENTS.md"]);
        let all_text: String = sources.iter().map(|s| s.text.as_str()).collect();
        assert!(!all_text.contains("sk-proj"));
        assert!(!all_text.contains("brain_recall"));
        assert!(!all_text.contains("name: tidepool"));

        let sections = assemble_profile_draft(&sources);
        let names: Vec<&str> = sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, PROFILE_SECTIONS);
        let lines = |i: usize| -> Vec<(&str, &str)> {
            sections[i]
                .lines
                .iter()
                .map(|l| (l.text.as_str(), l.source.as_str()))
                .collect()
        };
        assert_eq!(
            lines(ABOUT),
            [("I'm a product designer based in Lisbon.", "CLAUDE.md")]
        );
        assert_eq!(
            lines(COMMS),
            [(
                "Always answer concisely and push back when I'm wrong.",
                "CLAUDE.md"
            )]
        );
        assert_eq!(
            lines(RULES),
            [("Never run pkill or killall; track exact PIDs.", "CLAUDE.md")]
        );
        assert_eq!(
            lines(FOCUS),
            [
                (
                    "Working on Tidepool, a tide chart app for surfers.",
                    "Claude memory"
                ),
                ("The launch is set for March.", "Claude memory"),
            ]
        );
        assert_eq!(
            lines(TOOLS),
            [
                (
                    "Prefer Rust and SwiftUI for native apps.",
                    "Codex AGENTS.md"
                ),
                ("Use pnpm, not npm.", "Codex AGENTS.md"),
            ]
        );
        let every: Vec<&str> = sections
            .iter()
            .flat_map(|s| s.lines.iter().map(|l| l.text.as_str()))
            .collect();
        assert!(every.iter().all(|t| !t.contains("code fence")
            && !t.contains("table row")
            && !t.contains("example.com")
            && !t.contains("brain_recall")));

        let content = render_profile_draft(&sections);
        assert!(content.starts_with(
            "# About Me\n\n- I'm a product designer based in Lisbon.\n\n## Focus & Projects\n- Working on Tidepool"
        ));
        assert!(content.contains("\n\n## Tools & Taste\n- Prefer Rust"));
        assert!(content.contains("\n\n## Working Constraints\n- Never run pkill"));
        assert!(content.ends_with("PIDs.\n"));
    }

    #[test]
    fn current_profile_lines_keep_their_section_and_about_me_saves_count() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path().join("vault")).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        std::fs::write(
            &paths.profile_file,
            "# About Me\n\n## Tools & Taste\n- Keeps a paper notebook for sketches\n\n## Communication\n- \n",
        )
        .unwrap();
        let req = thatthing_protocol::CaptureRequest {
            content: "I grew up in Porto and moved to Lisbon in 2019.".into(),
            intent: "about me".into(),
            tags: vec!["About Me".into()],
            ..Default::default()
        };
        crate::write_capture(&paths, &req, "personal".into(), vec![], 1.0).unwrap();

        let home = tmp.path().join("home");
        let sources = discover_profile_sources(&home, &paths);
        let about = sources.iter().find(|s| s.id == "vault-about-me").unwrap();
        assert_eq!((about.count, about.detail.as_str()), (1, "1 save"));
        let profile = sources.iter().find(|s| s.id == "current-profile").unwrap();
        assert_eq!((profile.count, profile.available), (1, true));

        let ids = ["current-profile", "vault-about-me"]
            .map(String::from)
            .to_vec();
        let sections = assemble_profile_draft(&read_profile_sources(&home, &paths, &ids));
        assert_eq!(
            sections[TOOLS].lines[0].text,
            "Keeps a paper notebook for sketches"
        );
        assert_eq!(sections[TOOLS].lines[0].source, "Current profile");
        assert!(
            sections[ABOUT]
                .lines
                .iter()
                .any(|l| l.text.starts_with("I grew up in Porto") && l.source == "About me saves")
        );
    }

    #[test]
    fn agent_reply_is_parsed_defensively() {
        let labels = vec!["CLAUDE.md".to_string(), "Claude memory".to_string()];
        let raw = r#"Here you go:
```json
{"sections": {
  "About Me": [{"text": "Product designer in Lisbon", "source": "claude.md"}],
  "Focus & Projects": [{"text": "Building Tidepool {a tide app}", "source": "Claude memory"},
                       {"text": "Made up fact", "source": "Somewhere else"}],
  "Communication": [{"text": "Key: sk-proj-abcdefghijklmnopqrstuvwxyz123456", "source": "CLAUDE.md"}],
  "Hobbies": [{"text": "Surfing", "source": "CLAUDE.md"}]
}}
```"#;
        let sections = parse_agent_profile_draft(raw, &labels).unwrap();
        assert_eq!(sections[ABOUT].lines[0].source, "CLAUDE.md");
        assert_eq!(sections[FOCUS].lines.len(), 1);
        assert_eq!(
            sections[FOCUS].lines[0].text,
            "Building Tidepool {a tide app}"
        );
        assert!(sections[COMMS].lines.is_empty());
        assert!(parse_agent_profile_draft("no json here", &labels).is_none());
        assert!(parse_agent_profile_draft(r#"{"sections":{}}"#, &labels).is_none());

        let long = "x".repeat(300);
        let many: Vec<String> = (0..9)
            .map(|n| format!(r#"{{"text":"{n}{long}","source":"CLAUDE.md"}}"#))
            .collect();
        let raw = format!(r#"{{"sections":{{"Tools & Taste":[{}]}}}}"#, many.join(","));
        let sections = parse_agent_profile_draft(&raw, &labels).unwrap();
        assert_eq!(sections[TOOLS].lines.len(), MAX_DRAFT_LINES_PER_SECTION);
        assert!(sections[TOOLS].lines[0].text.chars().count() <= MAX_DRAFT_LINE_CHARS + 1);
    }

    #[test]
    fn project_suggestions_come_from_focus_bullets() {
        let profile = "# About Me\n- Designer\n\n## Focus & Projects\n\
- **Tidepool**: ship the iOS beta by March\n\
- Working on Ledger - a budgeting tool for freelancers\n\
- Harbor — rewrite the sync layer\n\
- Working on Tidepool, a duplicate of the first one.\n\
- Building Kiln, a pottery studio site.\n\
- Spending more time on long walks with the dog and reading every evening\n\
- Quiet\n\
- \n\
## Tools & Taste\n- Rust: daily driver\n";
        let got = project_suggestions_from_profile(profile);
        let pairs: Vec<(&str, &str)> = got
            .iter()
            .map(|p| (p.name.as_str(), p.goal.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("Tidepool", "ship the iOS beta by March"),
                ("Ledger", "a budgeting tool for freelancers"),
                ("Harbor", "rewrite the sync layer"),
                ("Kiln", "a pottery studio site"),
                ("Quiet", ""),
            ]
        );
        assert!(got.iter().all(|p| p.source == "Profile"));
    }
}
