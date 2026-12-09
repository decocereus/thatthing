use engram_protocol::{CaptureType, SpaceDef};
use std::collections::HashSet;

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

/// Instant, offline deterministic classifier using explicit `#space` hints and Space keyword matching.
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

    pub fn classify_sync(&self, input: &ClassifyInput) -> Classification {
        let intent_lower = input.intent.to_ascii_lowercase();
        let source_no_fragment = input
            .source_url
            .as_deref()
            .map(|u| u.split('#').next().unwrap_or(u))
            .unwrap_or("");
        let combined = format!(
            "{} {} {} {}",
            intent_lower,
            input.title.as_deref().unwrap_or("").to_ascii_lowercase(),
            source_no_fragment.to_ascii_lowercase(),
            input.content.to_ascii_lowercase()
        );
        let words = tokenize_ascii_words(&combined);
        let intent_words = tokenize_ascii_words(&intent_lower);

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

        // 1. Check explicit `#space-slug` hashtag in intent or content (not URL fragments).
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

        // 2. Score each non-inbox space by overlapping whole-word tokens from slug, name, description.
        let mut scored: Vec<(String, f32)> = Vec::new();
        let mut total_score = 0.0f32;

        for sp in &input.spaces {
            if sp.slug == "inbox" {
                continue;
            }
            let mut score = 0.0f32;
            let slug_spaced = sp.slug.replace('-', " ");
            let name_lower = sp.name.to_ascii_lowercase();
            if contains_token(&combined, &words, &slug_spaced)
                || contains_token(&combined, &words, &name_lower)
            {
                score += 4.0;
            }

            let extra_synonyms: &[&str] = match sp.slug.as_str() {
                "reading" => &[
                    "article",
                    "essay",
                    "storytelling",
                    "masterclass",
                    "thread",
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
                    "video",
                    "edit",
                    "editing",
                    "viral",
                    "cuts",
                    "pacing",
                    "hooks",
                    "retention",
                    "thumbnail",
                    "reel",
                    "short",
                    "montage",
                    "sound",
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
            };

            let vocab = format!("{} {} {}", sp.slug, sp.name, sp.description).to_ascii_lowercase();
            let mut seen = HashSet::new();
            for token in vocab
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|t| t.len() >= 4)
                .chain(extra_synonyms.iter().copied())
            {
                if !seen.insert(token) {
                    continue;
                }
                if contains_token(&combined, &words, token) {
                    if contains_token(&intent_lower, &intent_words, token) {
                        score += 2.5;
                    } else {
                        score += 1.0;
                    }
                }
            }

            if matches!(input.capture_type, CaptureType::Video) && sp.slug.contains("video") {
                score += 1.5;
            }
            if matches!(input.capture_type, CaptureType::Article) && sp.slug == "reading" {
                score += 2.0;
            }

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
            if confidence >= self.confidence_threshold.min(0.60) && best_score >= 2.0 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use engram_core::default_spaces;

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

        // Substring words like "country", "reddit", "freelance" must not trigger "try"/"edit"/"reel".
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
}
