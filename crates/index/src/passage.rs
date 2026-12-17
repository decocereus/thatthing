use crate::enrich::is_youtube_url;
use crate::hybrid::{QueryPlan, stem};
use thatthing_protocol::{CaptureType, SourceAnchor};

const MAX_SCAN_BYTES: usize = 256 * 1024;
const PREFIX_MATCH_MIN_CHARS: usize = 4;
const COMPOUND_MATCH_MIN_CHARS: usize = 6;

pub(crate) struct PassageMatch {
    pub snippet: String,
    pub anchor: SourceAnchor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Body,
    Description,
    Transcript,
    Ocr,
}

struct Passage<'a> {
    lines: Vec<(usize, &'a str)>,
    heading: bool,
    section: Section,
}

struct Token {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PassageScore {
    literal_terms: usize,
    phrase: bool,
    prose: bool,
    expansion_terms: usize,
    literal_hits: usize,
    timed: bool,
}

struct Scored {
    score: PassageScore,
    first_hit: (usize, usize),
}

struct LineSpan {
    start: usize,
    end: usize,
    line: usize,
}

struct Best<'a> {
    scored: Scored,
    passage: Passage<'a>,
    display: String,
    spans: Vec<LineSpan>,
}

pub(crate) fn locate_passage(
    body: &str,
    plan: &QueryPlan,
    max_chars: usize,
    capture_type: &CaptureType,
    source_url: Option<&str>,
) -> Option<PassageMatch> {
    if plan.terms.is_empty() && plan.expansions.is_empty() {
        return None;
    }
    let term_stems: Vec<String> = plan.terms.iter().map(|t| stem(t)).collect();
    let expansion_stems: Vec<String> = plan.expansions.iter().map(|e| stem(e)).collect();

    let mut best: Option<Best<'_>> = None;
    for passage in segment(body) {
        let timed = passage_seconds(&passage, capture_type).is_some();
        let (display, spans) = display_text(&passage, timed);
        if display.is_empty() {
            continue;
        }
        let tokens = tokenize_with_offsets(&display);
        let Some(mut scored) = score_passage(&tokens, plan, &term_stems, &expansion_stems) else {
            continue;
        };
        scored.score.prose = !passage.heading;
        scored.score.timed = timed;
        if best.as_ref().is_none_or(|b| scored.score > b.scored.score) {
            best = Some(Best {
                scored,
                passage,
                display,
                spans,
            });
        }
    }
    let Best {
        scored,
        passage,
        display,
        spans,
    } = best?;

    let chars: Vec<char> = display.chars().collect();
    let (start, end) = snippet_window(&chars, scored.first_hit, max_chars);
    let window: String = chars[start..end].iter().collect();
    let mut snippet = thatthing_core::collapse_whitespace(&window);
    if start > 0 {
        snippet.insert(0, '…');
    }
    if end < chars.len() {
        snippet.push('…');
    }

    let covered: Vec<usize> = spans
        .iter()
        .filter(|span| span.start < end && span.end > start)
        .map(|span| span.line)
        .collect();
    let first_line = covered.first().copied().unwrap_or(passage.lines[0].0);
    let last_line = covered.last().copied().unwrap_or(first_line);

    let seconds = passage_seconds(&passage, capture_type);
    let url = seconds.and_then(|secs| youtube_deep_link(source_url?, secs));
    Some(PassageMatch {
        snippet,
        anchor: SourceAnchor {
            line: to_line_number(first_line),
            end_line: to_line_number(last_line),
            seconds,
            url,
        },
    })
}

fn to_line_number(index: usize) -> u32 {
    u32::try_from(index + 1).unwrap_or(u32::MAX)
}

fn flush<'a>(cur: &mut Vec<(usize, &'a str)>, out: &mut Vec<Passage<'a>>, section: Section) {
    if !cur.is_empty() {
        out.push(Passage {
            lines: std::mem::take(cur),
            heading: false,
            section,
        });
    }
}

fn segment(body: &str) -> Vec<Passage<'_>> {
    let mut out = Vec::new();
    let mut cur: Vec<(usize, &str)> = Vec::new();
    let mut section = Section::Body;
    let mut in_fence = false;
    let mut scanned = 0usize;
    for (idx, raw) in body.lines().enumerate() {
        scanned += raw.len() + 1;
        if scanned > MAX_SCAN_BYTES {
            break;
        }
        let line = raw.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            flush(&mut cur, &mut out, section);
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            if line.is_empty() {
                flush(&mut cur, &mut out, section);
            } else {
                cur.push((idx, line));
            }
            continue;
        }
        if line.is_empty() || is_thematic_break(line) {
            flush(&mut cur, &mut out, section);
            continue;
        }
        // Ticket, subscribe and sponsor lines are never the passage a search is looking for.
        if section == Section::Description && crate::enrich::is_promo_line(line) {
            flush(&mut cur, &mut out, section);
            continue;
        }
        if let Some(text) = heading_text(line) {
            flush(&mut cur, &mut out, section);
            let lower = text.to_lowercase();
            section = match lower.as_str() {
                "transcript" => Section::Transcript,
                "text in image" => Section::Ocr,
                "description" => Section::Description,
                _ => Section::Body,
            };
            if !matches!(
                lower.as_str(),
                "transcript" | "text in image" | "description"
            ) {
                out.push(Passage {
                    lines: vec![(idx, line)],
                    heading: true,
                    section,
                });
            }
            continue;
        }
        if timestamp_prefix(line).is_some() || list_item_rest(line).is_some() {
            flush(&mut cur, &mut out, section);
        }
        cur.push((idx, line));
        if section == Section::Ocr {
            flush(&mut cur, &mut out, section);
        }
    }
    flush(&mut cur, &mut out, section);
    out
}

fn is_thematic_break(line: &str) -> bool {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
}

fn heading_text(line: &str) -> Option<&str> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &line[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let text = rest.trim().trim_end_matches('#').trim_end();
    (!text.is_empty()).then_some(text)
}

fn list_item_rest(line: &str) -> Option<&str> {
    for bullet in ["- ", "* ", "+ ", "• "] {
        if let Some(rest) = line.strip_prefix(bullet) {
            return Some(rest.trim_start());
        }
    }
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=3).contains(&digits) {
        let rest = &line[digits..];
        for marker in [". ", ") ", "/ "] {
            if let Some(after) = rest.strip_prefix(marker) {
                return Some(after.trim_start());
            }
        }
    }
    None
}

fn timestamp_prefix(line: &str) -> Option<(u64, &str)> {
    let inner_end = line.strip_prefix('[')?.find(']')? + 1;
    let inner = &line[1..inner_end];
    let rest = &line[inner_end + 1..];
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let parts: Vec<&str> = inner.split(':').collect();
    if !(2..=3).contains(&parts.len())
        || parts
            .iter()
            .any(|p| p.is_empty() || p.len() > 3 || !p.chars().all(|c| c.is_ascii_digit()))
        || parts[1..].iter().any(|p| p.len() != 2)
    {
        return None;
    }
    let nums: Vec<u64> = parts.iter().filter_map(|p| p.parse().ok()).collect();
    if nums[1..].iter().any(|n| *n >= 60) {
        return None;
    }
    let secs = nums.iter().fold(0u64, |acc, n| acc * 60 + n);
    Some((secs, rest.trim_start()))
}

fn display_line(line: &str, strip_timestamp: bool) -> &str {
    if let Some(text) = heading_text(line) {
        return text;
    }
    let mut s = line;
    while let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
    }
    if strip_timestamp && let Some((_, rest)) = timestamp_prefix(s) {
        s = rest;
    }
    if let Some(rest) = list_item_rest(s) {
        s = rest;
    }
    s
}

fn display_text(passage: &Passage<'_>, strip_timestamp: bool) -> (String, Vec<LineSpan>) {
    let mut text = String::new();
    let mut chars = 0usize;
    let mut spans = Vec::with_capacity(passage.lines.len());
    for (idx, line) in &passage.lines {
        let shown = display_line(line, strip_timestamp);
        if shown.is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
            chars += 1;
        }
        let len = shown.chars().count();
        spans.push(LineSpan {
            start: chars,
            end: chars + len,
            line: *idx,
        });
        text.push_str(shown);
        chars += len;
    }
    (text, spans)
}

fn starts_url(chars: &[char], i: usize) -> bool {
    if i > 0 && chars[i - 1].is_alphanumeric() {
        return false;
    }
    ["https://", "http://"].iter().any(|scheme| {
        scheme.chars().enumerate().all(|(k, sc)| {
            chars
                .get(i + k)
                .is_some_and(|c| c.to_ascii_lowercase() == sc)
        })
    })
}

fn tokenize_with_offsets(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if starts_url(&chars, i) {
            while i < chars.len()
                && !chars[i].is_whitespace()
                && !matches!(chars[i], ')' | ']' | '>')
            {
                i += 1;
            }
            continue;
        }
        if chars[i].is_alphanumeric() {
            let start = i;
            while i < chars.len() && chars[i].is_alphanumeric() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            tokens.push(Token {
                start,
                end: i,
                text: word.to_lowercase(),
            });
            continue;
        }
        i += 1;
    }
    tokens
}

fn literal_match(token: &str, token_stem: &str, term: &str, term_stem: &str) -> bool {
    token == term
        || token_stem == term_stem
        || (term.chars().count() >= PREFIX_MATCH_MIN_CHARS && token.starts_with(term))
}

fn score_passage(
    tokens: &[Token],
    plan: &QueryPlan,
    term_stems: &[String],
    expansion_stems: &[String],
) -> Option<Scored> {
    let mut literal_seen = vec![false; plan.terms.len()];
    let mut expansion_seen = vec![false; plan.expansions.len()];
    let mut literal_hits = 0usize;
    let mut first_literal: Option<(usize, usize)> = None;
    let mut first_expansion: Option<(usize, usize)> = None;
    let mut matched_term_at: Vec<Option<usize>> = Vec::with_capacity(tokens.len());

    for (i, tok) in tokens.iter().enumerate() {
        let tok_stem = stem(&tok.text);
        let literal = plan
            .terms
            .iter()
            .zip(term_stems)
            .position(|(t, s)| literal_match(&tok.text, &tok_stem, t, s));
        let compound = literal.is_none().then(|| {
            tokens.get(i + 1).and_then(|next| {
                let joined = format!("{}{}", tok.text, next.text);
                plan.terms
                    .iter()
                    .position(|t| t.chars().count() >= COMPOUND_MATCH_MIN_CHARS && joined == *t)
            })
        });
        let hit = literal.or(compound.flatten());
        matched_term_at.push(literal);
        if let Some(t) = hit {
            literal_seen[t] = true;
            literal_hits += 1;
            if first_literal.is_none() {
                let end = if literal.is_some() {
                    tok.end
                } else {
                    tokens[i + 1].end
                };
                first_literal = Some((tok.start, end));
            }
            continue;
        }
        if let Some(e) = plan
            .expansions
            .iter()
            .zip(expansion_stems)
            .position(|(e, s)| tok.text == *e || tok_stem == *s)
        {
            expansion_seen[e] = true;
            first_expansion.get_or_insert((tok.start, tok.end));
        }
    }

    let first_hit = first_literal.or(first_expansion)?;
    let phrase = plan.terms.len() >= 2
        && matched_term_at
            .windows(plan.terms.len())
            .any(|w| w.iter().enumerate().all(|(k, m)| *m == Some(k)));
    Some(Scored {
        score: PassageScore {
            literal_terms: literal_seen.iter().filter(|s| **s).count(),
            phrase,
            prose: true,
            expansion_terms: expansion_seen.iter().filter(|s| **s).count(),
            literal_hits: literal_hits.min(3),
            timed: false,
        },
        first_hit,
    })
}

fn snippet_window(chars: &[char], first_hit: (usize, usize), max_chars: usize) -> (usize, usize) {
    let total = chars.len();
    if total <= max_chars {
        return (0, total);
    }
    let (hit_start, hit_end) = first_hit;
    let mut start = hit_start.saturating_sub(max_chars / 3);
    if start + max_chars > total {
        start = total - max_chars;
    }
    if start > 0
        && !chars[start - 1].is_whitespace()
        && let Some(ws) = (start..hit_start).find(|&i| chars[i].is_whitespace())
    {
        start = ws + 1;
    }
    let mut end = (start + max_chars).min(total).max(hit_end.min(total));
    if end < total
        && !chars[end].is_whitespace()
        && let Some(ws) = (hit_end..end).rev().find(|&i| chars[i].is_whitespace())
    {
        end = ws;
    }
    (start, end)
}

fn passage_seconds(passage: &Passage<'_>, capture_type: &CaptureType) -> Option<u64> {
    if passage.heading
        || !(passage.section == Section::Transcript || *capture_type == CaptureType::Video)
    {
        return None;
    }
    timestamp_prefix(passage.lines.first()?.1).map(|(secs, _)| secs)
}

fn youtube_deep_link(source_url: &str, seconds: u64) -> Option<String> {
    let parsed = url::Url::parse(source_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let id = is_youtube_url(&parsed)?;
    Some(format!("https://www.youtube.com/watch?v={id}&t={seconds}s"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hybrid::plan_query;

    #[test]
    fn description_promo_lines_are_never_the_snippet() {
        let body = "Agents that write correct code — by AI Engineer\n\n## Description\n\n\
            How a team ships safely with coding agents in production.\n\n\
            Join us at AI Engineer Europe in London this April. Get tickets →\n\
            Subscribe for more talks from AI Engineer.\n\n## Transcript\n\n\
            [00:00] Thanks everyone for coming to AI Engineer. Today: agents and TLA+ specs.";
        let found = locate(body, "AI Engineer agents", CaptureType::Video, None);
        assert!(!found.snippet.contains("tickets"), "{}", found.snippet);
        assert!(!found.snippet.contains("Subscribe"), "{}", found.snippet);
    }

    fn locate(body: &str, query: &str, kind: CaptureType, url: Option<&str>) -> PassageMatch {
        locate_passage(body, &plan_query(query), 180, &kind, url)
            .unwrap_or_else(|| panic!("no passage for {query:?}"))
    }

    fn anchor(line: u32, end_line: u32) -> SourceAnchor {
        SourceAnchor {
            line,
            end_line,
            seconds: None,
            url: None,
        }
    }

    #[test]
    fn article_picks_the_paragraph_that_covers_the_most_query_terms() {
        let body = "# Retention playbook\n\nIntro about editing in general.\n\n\
                    Open with the payoff, then cut every pause.\nRetention hooks live in the first three seconds.\n\n\
                    Closing thoughts.";
        let found = locate(body, "retention hooks", CaptureType::Article, None);
        assert_eq!(
            found.snippet,
            "Open with the payoff, then cut every pause. Retention hooks live in the first three seconds."
        );
        assert_eq!(found.anchor, anchor(5, 6));
    }

    #[test]
    fn literal_match_beats_concept_expansion() {
        let body = "We talk about pacing and cuts and transitions here.\n\nThe real hook is the question you open with.";
        let found = locate(body, "hook", CaptureType::Article, None);
        assert_eq!(
            found.snippet,
            "The real hook is the question you open with."
        );
        assert_eq!(found.anchor, anchor(3, 3));

        let only_concept = locate("Tighter pacing wins.", "hook", CaptureType::Note, None);
        assert_eq!(only_concept.snippet, "Tighter pacing wins.");
        assert_eq!(only_concept.anchor, anchor(1, 1));
    }

    #[test]
    fn headings_lose_to_prose_with_the_same_terms() {
        let body = "## Why hooks matter\n\nGood hooks keep viewers watching.";
        let found = locate(body, "hooks", CaptureType::Article, None);
        assert_eq!(found.snippet, "Good hooks keep viewers watching.");
        assert_eq!(found.anchor, anchor(3, 3));
    }

    #[test]
    fn x_thread_posts_are_separate_passages() {
        let body = "1/ Thread on cold outreach.\n2/ Personalize the first line.\n3/ Send follow ups on day three.\n\n\
                    > Quoted @someone:\n> Follow ups double reply rates";
        let found = locate(body, "follow ups", CaptureType::Tweet, None);
        assert_eq!(found.snippet, "Send follow ups on day three.");
        assert_eq!(found.anchor, anchor(3, 3));
    }

    #[test]
    fn screenshot_ocr_points_at_the_matching_line() {
        let body = "My pricing note.\n\n## Text in Image\n\nStarter $9/mo\nEnterprise tier $99/mo\nContact sales";
        let found = locate(body, "enterprise", CaptureType::Screenshot, None);
        assert_eq!(found.snippet, "Enterprise tier $99/mo");
        assert_eq!(found.anchor, anchor(6, 6));
    }

    #[test]
    fn transcript_hit_carries_seconds_and_a_youtube_deep_link() {
        let body = "Hook Masterclass — by Editor\n\n## Transcript\n\n[00:00] welcome back\n\n\
                    [01:04] today we talk hooks and the cold open\n\n[1:02:03] thanks for watching";
        let found = locate(
            body,
            "hooks",
            CaptureType::Video,
            Some("https://youtu.be/dQw4w9WgXcQ?si=abc"),
        );
        assert_eq!(found.snippet, "today we talk hooks and the cold open");
        assert_eq!(
            found.anchor,
            SourceAnchor {
                line: 7,
                end_line: 7,
                seconds: Some(64),
                url: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=64s".into()),
            }
        );

        let late = locate(body, "thanks watching", CaptureType::Video, None);
        assert_eq!(late.anchor.seconds, Some(3723));
        assert_eq!(late.anchor.url, None);
    }

    #[test]
    fn timestamps_outside_transcripts_and_non_youtube_sources_stay_unlinked() {
        let ocr = "## Text in Image\n\n[04:12] Retention Hook";
        let found = locate(ocr, "retention", CaptureType::Screenshot, None);
        assert_eq!(found.snippet, "[04:12] Retention Hook");
        assert_eq!(found.anchor, anchor(3, 3));

        let body = "## Transcript\n\n[00:30] the hook lands here";
        let found = locate(
            body,
            "hook",
            CaptureType::Video,
            Some("https://vimeo.com/123"),
        );
        assert_eq!(found.anchor.seconds, Some(30));
        assert_eq!(found.anchor.url, None);
        let found = locate(
            body,
            "hook",
            CaptureType::Video,
            Some("javascript:alert(1)//youtube.com/watch?v=x"),
        );
        assert_eq!(found.anchor.url, None);
    }

    #[test]
    fn long_passages_window_around_the_match_and_narrow_lines() {
        let filler = "lorem ipsum dolor sit amet ".repeat(12);
        let body = format!("{filler}\n{filler}\nthe secret ingredient is patience\n{filler}");
        let found = locate(&body, "ingredient", CaptureType::Note, None);
        assert!(found.snippet.starts_with('…'), "{}", found.snippet);
        assert!(found.snippet.contains("the secret ingredient is patience"));
        assert!(found.snippet.chars().count() <= 182, "{}", found.snippet);
        assert_eq!(found.anchor.line, 2);
        assert_eq!(found.anchor.end_line, 4);
    }

    #[test]
    fn urls_do_not_count_as_matches_and_compounds_do() {
        let body =
            "Read more at https://example.com/hooks-guide\n\nGreat hooks start with a question.";
        let found = locate(body, "hooks", CaptureType::Article, None);
        assert_eq!(found.snippet, "Great hooks start with a question.");
        assert_eq!(found.anchor, anchor(3, 3));

        let found = locate(
            "Three-line cold email framework.",
            "coldemail",
            CaptureType::Article,
            None,
        );
        assert_eq!(found.snippet, "Three-line cold email framework.");
        assert_eq!(found.anchor, anchor(1, 1));
    }

    #[test]
    fn no_match_yields_no_anchor() {
        assert!(
            locate_passage(
                "Nothing relevant here.",
                &plan_query("sourdough"),
                180,
                &CaptureType::Note,
                None
            )
            .is_none()
        );
    }
}
