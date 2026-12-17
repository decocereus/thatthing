use std::collections::HashSet;
use thatthing_protocol::{CaptureType, SpaceDef};

#[derive(Debug, Clone)]
pub struct ClassifyInput {
    pub content: String,
    pub intent: String,
    pub title: Option<String>,
    pub source_url: Option<String>,
    pub capture_type: CaptureType,
    pub spaces: Vec<SpaceDef>,
}

#[derive(Debug, Clone)]
pub struct Classification {
    pub space: String,
    pub runner_up_space: Option<String>,
    pub tags: Vec<String>,
    pub confidence: f32,
    pub provider: String,
}

#[derive(Debug, Default, Clone)]
pub struct LocalClassifier {
    pub confidence_threshold: f32,
}

fn tokenize_ascii_words(text: &str) -> HashSet<&str> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect()
}

fn contains_token(combined: &str, words: &HashSet<&str>, token: &str) -> bool {
    if token.contains('-') || token.contains(' ') {
        combined.contains(token)
    } else {
        words.contains(token)
    }
}

fn has_hashtag(text: &str, slug: &str) -> bool {
    for tok in text.split_whitespace() {
        if let Some(rest) = tok.strip_prefix('#') {
            let cleaned = rest.trim_end_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
            if cleaned == slug {
                return true;
            }
        }
    }
    false
}

impl LocalClassifier {
    pub fn new(confidence_threshold: f32) -> Self {
        Self {
            confidence_threshold,
        }
    }

    /// Picks a space from topic words. Evidence is weighted by where it appears: the user's
    /// intent counts most, then the title and link path, then the body (which for videos is a
    /// long transcript that mentions many topics in passing). What kind of capture it is (a
    /// video, an article) and which site it came from (youtube.com) are not topic evidence. A
    /// space is chosen only when the confidence reaches `confidence_threshold`; otherwise the
    /// capture stays in `inbox` with the best guess as `runner_up_space`.
    pub fn classify_sync(&self, input: &ClassifyInput) -> Classification {
        let intent_lower = input.intent.to_ascii_lowercase();
        let title_lower = format!(
            "{} {}",
            input.title.as_deref().unwrap_or("").to_ascii_lowercase(),
            input
                .source_url
                .as_deref()
                .map(url_path_words)
                .unwrap_or_default()
        );
        let body_lower = strip_url_hosts(&input.content.to_ascii_lowercase());
        let combined = format!("{intent_lower} {title_lower} {body_lower}");
        let words = tokenize_ascii_words(&combined);
        let intent_words = tokenize_ascii_words(&intent_lower);
        let title_words = tokenize_ascii_words(&title_lower);
        let body_words = tokenize_ascii_words(&body_lower);
        // A note's body is the user's own words and a screenshot's is the text in the image, so
        // they count like a title. Other captures carry a fetched page or transcript, which
        // mentions many topics in passing: it counts least, and only up to a cap.
        let fetched_body = !matches!(
            input.capture_type,
            CaptureType::Note | CaptureType::Screenshot
        );
        // (points, found only in a fetched body)
        let found = |token: &str, weights: [f32; 3]| -> (f32, bool) {
            if contains_token(&intent_lower, &intent_words, token) {
                (weights[0], false)
            } else if contains_token(&title_lower, &title_words, token) {
                (weights[1], false)
            } else if contains_token(&body_lower, &body_words, token) {
                if fetched_body {
                    (weights[2], true)
                } else {
                    (weights[1], false)
                }
            } else {
                (0.0, false)
            }
        };

        let mut tags = Vec::new();
        if ["inspo", "inspiration", "reference"]
            .iter()
            .any(|w| words.contains(w))
        {
            tags.push("inspiration".to_string());
        }
        if ["todo", "try", "build", "implement"]
            .iter()
            .any(|w| words.contains(w))
        {
            tags.push("actionable".to_string());
        }
        if matches!(input.capture_type, CaptureType::Video) {
            tags.push("video".to_string());
        }
        if matches!(input.capture_type, CaptureType::Tweet) {
            tags.push("tweet".to_string());
        }

        let text_for_hashtags = format!("{} {}", intent_lower, input.content.to_ascii_lowercase());
        for sp in &input.spaces {
            if sp.slug != "inbox" && has_hashtag(&text_for_hashtags, &sp.slug) {
                return Classification {
                    space: sp.slug.clone(),
                    runner_up_space: None,
                    tags,
                    confidence: 1.0,
                    provider: "local".into(),
                };
            }
        }

        let mut scored: Vec<(String, f32)> = Vec::new();
        let mut total_score = 0.0f32;

        for sp in &input.spaces {
            if sp.slug == "inbox" {
                continue;
            }
            let slug_spaced = sp.slug.replace('-', " ");
            let name_lower = sp.name.to_ascii_lowercase();
            let (mut score, mut body_score) = (0.0f32, 0.0f32);
            let mut add = |(points, from_fetched_body): (f32, bool)| {
                if from_fetched_body {
                    body_score += points;
                } else {
                    score += points;
                }
            };
            let by_slug = found(&slug_spaced, NAME_WEIGHTS);
            let by_name = found(&name_lower, NAME_WEIGHTS);
            add(if by_name.0 > by_slug.0 {
                by_name
            } else {
                by_slug
            });

            let vocab = format!("{} {} {}", sp.slug, sp.name, sp.description).to_ascii_lowercase();
            let mut seen = HashSet::new();
            for token in vocab
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|t| t.len() >= 4 && !MEDIUM_WORDS.contains(t))
                .chain(space_synonyms(&sp.slug).iter().copied())
            {
                if seen.insert(token) {
                    add(found(token, WORD_WEIGHTS));
                }
            }
            let score = score + body_score.min(BODY_EVIDENCE_CAP);

            if score > 0.0 {
                total_score += score;
                scored.push((sp.slug.clone(), score));
            }
        }

        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let (best_space, best_score) = scored
            .first()
            .cloned()
            .unwrap_or_else(|| ("inbox".to_string(), 0.0));
        let second_space = scored.get(1).map(|(s, _)| s.clone());

        let confidence = if best_score <= 0.0 {
            0.0
        } else {
            let dominance = best_score / total_score.max(best_score);
            ((best_score / (best_score + 2.0)) * (0.5 + 0.5 * dominance)).clamp(0.0, 0.96)
        };

        let (final_space, runner_up_space) =
            if confidence >= self.confidence_threshold && best_score >= 2.0 {
                (best_space, second_space)
            } else {
                let candidate = (best_space != "inbox").then_some(best_space);
                ("inbox".to_string(), candidate)
            };

        Classification {
            space: final_space,
            runner_up_space,
            tags,
            confidence,
            provider: "local".into(),
        }
    }
}

/// Score for a space's slug or name, found in the intent, the title or the body.
const NAME_WEIGHTS: [f32; 3] = [5.0, 4.0, 2.0];
/// Score for one of a space's words or synonyms.
const WORD_WEIGHTS: [f32; 3] = [3.0, 1.5, 0.75];
/// At most this much of a space's score may come from a fetched body (page or transcript) alone.
const BODY_EVIDENCE_CAP: f32 = 3.0;

/// Words that describe the medium rather than the topic. Every YouTube transcript says "video",
/// so they are not evidence for a space even when a space's description uses them.
const MEDIUM_WORDS: &[&str] = &[
    "video",
    "videos",
    "youtube",
    "article",
    "articles",
    "tweet",
    "tweets",
    "post",
    "posts",
    "link",
    "links",
    "page",
    "pages",
    "screenshot",
    "screenshots",
    "image",
    "images",
    "watch",
    "channel",
];

fn space_synonyms(slug: &str) -> &'static [&'static str] {
    match slug {
        "reading" => &[
            "essay",
            "storytelling",
            "masterclass",
            "learn",
            "learning",
            "book",
            "guide",
            "psychology",
            "writing",
            "newsletter",
            "read",
        ],
        "video-editing" => &[
            "edit",
            "editing",
            "viral",
            "cuts",
            "pacing",
            "hooks",
            "retention",
            "thumbnail",
            "reel",
            "montage",
            "b-roll",
            "filmmaking",
        ],
        "agency" => &[
            "agency",
            "client",
            "clients",
            "sales",
            "selling",
            "outreach",
            "lead",
            "leads",
            "revenue",
            "pricing",
            "offer",
            "closing",
            "marketing",
            "growth",
        ],
        "building" => &[
            "code",
            "coding",
            "rust",
            "typescript",
            "swift",
            "agent",
            "agents",
            "mcp",
            "llm",
            "api",
            "sdk",
            "github",
            "repo",
            "harness",
            "architecture",
            "ship",
        ],
        _ => &[],
    }
}

/// The words in a link's path and query (`/blog/storytelling-hooks` -> `blog storytelling hooks`),
/// without the site, which says where a page lives rather than what it is about.
fn url_path_words(url: &str) -> String {
    let lower = url.split('#').next().unwrap_or(url).to_ascii_lowercase();
    let rest = lower
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(lower.as_str());
    match rest.find('/') {
        Some(i) => rest[i..].replace(['/', '-', '_', '?', '=', '&', '.'], " "),
        None => String::new(),
    }
}

/// Replaces every `http(s)://host/path` in `text` with its path words.
fn strip_url_hosts(text: &str) -> String {
    text.split_whitespace()
        .map(|w| {
            if w.starts_with("http://") || w.starts_with("https://") {
                url_path_words(w)
            } else {
                w.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use thatthing_core::default_spaces;

    #[test]
    fn local_classifier_routes_and_respects_word_boundaries() {
        let cls = LocalClassifier::new(0.75);
        let res = cls.classify_sync(&ClassifyInput {
            content: "https://youtube.com/watch?v=abc123 fast pacing and jump cut hooks".into(),
            intent: "save this video and show me when I ask for video editing inspiration".into(),
            title: None,
            source_url: Some("https://youtube.com/watch?v=abc123".into()),
            capture_type: CaptureType::Video,
            spaces: default_spaces(),
        });
        assert_eq!(res.space, "video-editing");
        assert!(res.tags.contains(&"inspiration".to_string()));
        assert!(res.confidence > 0.5);

        let false_pos = cls.classify_sync(&ClassifyInput {
            content: "Exploring country roads and freelance credit options on reddit".into(),
            intent: "random diary entry".into(),
            title: None,
            source_url: Some("https://example.com/page#reading".into()),
            capture_type: CaptureType::Note,
            spaces: default_spaces(),
        });
        assert_eq!(false_pos.space, "inbox");
        assert!(!false_pos.tags.contains(&"actionable".to_string()));
    }

    fn input(
        intent: &str,
        title: &str,
        url: Option<&str>,
        kind: CaptureType,
        body: &str,
    ) -> ClassifyInput {
        ClassifyInput {
            content: body.into(),
            intent: intent.into(),
            title: Some(title.into()),
            source_url: url.map(str::to_string),
            capture_type: kind,
            spaces: default_spaces(),
        }
    }

    #[test]
    fn configured_threshold_is_respected_above_sixty_percent() {
        let note = input(
            "agency outreach",
            "Outreach plan",
            None,
            CaptureType::Note,
            "Outreach to twenty founders a week, follow up on leads, review pricing.",
        );
        let open = LocalClassifier::new(0.0).classify_sync(&note);
        assert_eq!(open.space, "agency");
        let c = open.confidence;
        assert!(c > 0.6 && c < 0.96, "{c}");
        // The old code capped every threshold at 0.60, so this filed at 0.6x against a 0.7 setting.
        let strict = LocalClassifier::new(c + 0.01).classify_sync(&note);
        assert_eq!(strict.space, "inbox");
        assert_eq!(strict.runner_up_space.as_deref(), Some("agency"));
        assert_eq!(LocalClassifier::new(c).classify_sync(&note).space, "agency");
    }

    #[test]
    fn a_youtube_talk_about_coding_agents_is_not_video_editing() {
        let transcript = "In this video I show how our coding agents write code. Let me edit the \
            file, cut the retries, and you can see the short version in the next video. The agent \
            runs the tests, the harness gives it a shell, and we ship the fix. Subscribe to the \
            channel for more videos.";
        let talk = input(
            "how they keep coding agents honest",
            "Agents that write correct code",
            Some("https://www.youtube.com/watch?v=abc123"),
            CaptureType::Video,
            &format!("https://www.youtube.com/watch?v=abc123\n\n## Transcript\n\n{transcript}"),
        );
        let cls = LocalClassifier::new(0.7).classify_sync(&talk);
        assert_ne!(cls.space, "video-editing");
        assert_eq!(
            LocalClassifier::new(0.0).classify_sync(&talk).space,
            "building"
        );
        assert!(
            cls.tags.contains(&"video".to_string()),
            "the medium is still a tag"
        );

        // Being a video, or on youtube.com, is no evidence on its own.
        let bare = input(
            "",
            "",
            Some("https://youtube.com/watch?v=xyz"),
            CaptureType::Video,
            "https://youtube.com/watch?v=xyz",
        );
        assert_eq!(
            LocalClassifier::new(0.0).classify_sync(&bare).space,
            "inbox"
        );
        let article = input(
            "",
            "",
            Some("https://example.com/post"),
            CaptureType::Article,
            "Hello there.",
        );
        assert_eq!(
            LocalClassifier::new(0.0).classify_sync(&article).space,
            "inbox"
        );
    }

    #[test]
    fn intent_outweighs_transcript() {
        let body = "agents code coding rust api sdk github repo harness llm mcp swift typescript";
        let talk = input(
            "storytelling and writing ideas for my newsletter",
            "",
            None,
            CaptureType::Video,
            body,
        );
        assert_eq!(
            LocalClassifier::new(0.0).classify_sync(&talk).space,
            "reading"
        );
    }
}
