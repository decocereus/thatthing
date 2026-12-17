//! Short titles for notes saved without one.
//!
//! A note saved with no title takes the first 80 characters of its intent or text, which reads
//! as a sentence fragment in lists. After the save, the daemon asks an installed agent harness for
//! a few-word title, or falls back to [`short_title_fallback`].

use crate::pipeline::update_capture;
use crate::sqlite::BrainIndex;
use anyhow::Result;
use thatthing_core::{VaultPaths, collapse_whitespace, derive_title};
use thatthing_protocol::{CaptureItem, CaptureType};

/// Titles longer than this many words get a shorter one.
pub const SHORT_TITLE_MAX_WORDS: usize = 6;
const SHORT_TITLE_MAX_CHARS: usize = 60;
const PROMPT_TEXT_CHARS: usize = 1_500;
const TRAILING_FILLER: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "to", "of", "for", "with", "in", "on", "at", "by",
    "from", "is", "are", "was", "my", "her", "his", "their", "our", "your", "that", "this",
    "about", "as",
];

/// A note whose title was derived from its text (no title from the user, an agent or a page)
/// and is longer than a few words.
pub fn needs_short_title(item: &CaptureItem) -> bool {
    let fm = &item.frontmatter;
    fm.capture_type == CaptureType::Note
        && fm.status != "archived"
        && fm.source_url.is_none()
        && fm.title == derive_title(None, &fm.intent, &item.body, fm.source_url.as_deref())
        && (fm.title.split_whitespace().count() > SHORT_TITLE_MAX_WORDS
            || fm.title.chars().count() > SHORT_TITLE_MAX_CHARS)
        && short_title_source(item).is_some()
}

/// The text a title should summarize: the note itself, or its intent when the body is empty.
pub fn short_title_source(item: &CaptureItem) -> Option<String> {
    let body = collapse_whitespace(&item.body);
    let text = if body.trim().is_empty() {
        collapse_whitespace(&item.frontmatter.intent)
    } else {
        body
    };
    let text: String = text.chars().take(PROMPT_TEXT_CHARS).collect();
    (!text.trim().is_empty()).then_some(text)
}

pub fn short_title_prompt(text: &str) -> String {
    format!(
        "Write a title of 2 to {SHORT_TITLE_MAX_WORDS} words for the note below. Use the note's own \
         words where possible. Reply with the title only: no quotes, no trailing period.\n\nNote:\n{text}"
    )
}

/// First sentence of `text`, cut at a word boundary to at most [`SHORT_TITLE_MAX_WORDS`] words,
/// without a dangling "to" or "and" at the end.
pub fn short_title_fallback(text: &str) -> Option<String> {
    let text = collapse_whitespace(text);
    let sentence_end = text
        .char_indices()
        .find(|(i, c)| {
            matches!(c, '.' | '!' | '?' | ':' | ';')
                && text[i + c.len_utf8()..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
                // "e.g." and "Dr." do not end a sentence that has barely started.
                && text[..*i].split_whitespace().count() >= 2
        })
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let mut words: Vec<&str> = text[..sentence_end]
        .split_whitespace()
        .take(SHORT_TITLE_MAX_WORDS)
        .collect();
    while words.len() > 2
        && words.last().is_some_and(|w| {
            TRAILING_FILLER.contains(
                &w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
                    .as_str(),
            )
        })
    {
        words.pop();
    }
    let mut title = words.join(" ");
    while title.chars().count() > SHORT_TITLE_MAX_CHARS {
        match title.rfind(' ') {
            Some(i) => title.truncate(i),
            None => title = title.chars().take(SHORT_TITLE_MAX_CHARS).collect(),
        }
    }
    let title = title
        .trim_end_matches([',', '-', '–', '—', '(', '"', '\''])
        .trim()
        .to_string();
    (!title.is_empty()).then_some(title)
}

/// A harness reply cut down to a usable title, or `None` if it does not look like one.
pub fn clean_generated_title(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = line
        .strip_prefix("Title:")
        .or_else(|| line.strip_prefix("title:"))
        .unwrap_or(line)
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '*' | '`' | '“' | '”'))
        .trim_end_matches('.')
        .trim();
    let words = line.split_whitespace().count();
    ((1..=SHORT_TITLE_MAX_WORDS + 2).contains(&words)
        && line.chars().count() <= SHORT_TITLE_MAX_CHARS)
        .then(|| line.to_string())
}

/// Sets the title only while it is still `expected`, so an edit made meanwhile wins.
pub fn set_generated_title(
    paths: &VaultPaths,
    index: &BrainIndex,
    id: &str,
    expected: &str,
    title: &str,
) -> Result<Option<CaptureItem>> {
    let mut changed = false;
    let item = update_capture(paths, index, id, |item| {
        if item.frontmatter.title != expected || item.frontmatter.title == title {
            return Ok(false);
        }
        item.frontmatter.title = title.to_string();
        changed = true;
        Ok(true)
    })?;
    Ok(item.filter(|_| changed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use thatthing_protocol::CaptureFrontmatter;

    fn note(intent: &str, body: &str) -> CaptureItem {
        let frontmatter: CaptureFrontmatter = serde_json::from_value(serde_json::json!({
            "id": "01N",
            "type": "note",
            "title": derive_title(None, intent, body, None),
            "captured_at": "2026-12-01T00:00:00Z",
            "space": "inbox",
            "intent": intent,
        }))
        .unwrap();
        CaptureItem {
            frontmatter,
            body: body.into(),
            rel_path: String::new(),
        }
    }

    #[test]
    fn fallback_takes_a_few_words_of_the_first_sentence() {
        assert_eq!(
            short_title_fallback(
                "Maya wants to move to Lisbon next year and keep working remotely. She is worried."
            )
            .as_deref(),
            Some("Maya wants to move to Lisbon")
        );
        assert_eq!(
            short_title_fallback("Call Maya on Friday about her pitch deck for the studio.")
                .as_deref(),
            Some("Call Maya on Friday")
        );
        assert_eq!(
            short_title_fallback("Gym routine").as_deref(),
            Some("Gym routine")
        );
        assert_eq!(short_title_fallback("   "), None);
        assert_eq!(
            short_title_fallback("e.g. this works: fine").as_deref(),
            Some("e.g. this works")
        );
    }

    #[test]
    fn only_long_derived_note_titles_are_shortened() {
        let long = note(
            "",
            "Maya wants to move to Lisbon next year and keep working remotely with clients.",
        );
        assert!(needs_short_title(&long));
        let short = note("", "Gym routine");
        assert!(!needs_short_title(&short));
        let mut titled = long.clone();
        titled.frontmatter.title = "Lisbon".into();
        assert!(!needs_short_title(&titled));
        let mut link = long.clone();
        link.frontmatter.capture_type = CaptureType::Article;
        assert!(!needs_short_title(&link));
    }

    #[test]
    fn generated_titles_are_cleaned_or_rejected() {
        assert_eq!(
            clean_generated_title("\"Maya's Lisbon move.\"\n").as_deref(),
            Some("Maya's Lisbon move")
        );
        assert_eq!(
            clean_generated_title("Title: Ceramics studio plan").as_deref(),
            Some("Ceramics studio plan")
        );
        assert_eq!(clean_generated_title(""), None);
        assert_eq!(
            clean_generated_title(
                "Here is a long explanation of what I think a good title would be for this note"
            ),
            None
        );
    }
}
