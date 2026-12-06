use anyhow::{Context, Result};
use async_trait::async_trait;
use engram_protocol::{CaptureType, ClassifierConfig, SearchHit, SpaceDef};
use serde_json::{json, Value};
use std::time::Duration;
use tracing::warn;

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

#[async_trait]
pub trait Classifier: Send + Sync {
    async fn classify(&self, input: &ClassifyInput) -> Result<Classification>;
    async fn rerank(&self, _query: &str, hits: Vec<SearchHit>) -> Vec<SearchHit> {
        hits
    }
}

/// Instant, offline deterministic classifier using explicit `#space` hints and Space keyword matching.
#[derive(Debug, Default, Clone)]
pub struct LocalClassifier {
    pub confidence_threshold: f32,
}

impl LocalClassifier {
    pub fn new(confidence_threshold: f32) -> Self {
        Self {
            confidence_threshold,
        }
    }

    pub fn classify_sync(&self, input: &ClassifyInput) -> Classification {
        let combined = format!(
            "{} {} {} {}",
            input.intent,
            input.title.as_deref().unwrap_or(""),
            input.source_url.as_deref().unwrap_or(""),
            input.content
        )
        .to_ascii_lowercase();

        let mut tags = Vec::new();
        if combined.contains("inspo")
            || combined.contains("inspiration")
            || combined.contains("reference")
        {
            tags.push("inspiration".to_string());
        }
        if combined.contains("todo")
            || combined.contains("try")
            || combined.contains("build")
            || combined.contains("implement")
        {
            tags.push("actionable".to_string());
        }
        if matches!(input.capture_type, CaptureType::Video) {
            tags.push("video".to_string());
        }
        if matches!(input.capture_type, CaptureType::Tweet) {
            tags.push("tweet".to_string());
        }

        // 1. Check explicit `#space-slug` mention in intent/content.
        for sp in &input.spaces {
            if sp.slug == "inbox" {
                continue;
            }
            if combined.contains(&format!("#{}", sp.slug)) {
                return Classification {
                    space: sp.slug.clone(),
                    runner_up_space: None,
                    tags,
                    confidence: 1.0,
                    provider: "local".into(),
                };
            }
        }

        // 2. Score each non-inbox space by overlapping tokens from slug, name, and description.
        let mut scored: Vec<(String, f32)> = Vec::new();
        let mut total_score = 0.0f32;

        for sp in &input.spaces {
            if sp.slug == "inbox" {
                continue;
            }
            let mut score = 0.0f32;
            let slug_spaced = sp.slug.replace('-', " ");
            if combined.contains(&slug_spaced) || combined.contains(&sp.name.to_ascii_lowercase()) {
                score += 4.0;
            }

            let extra_synonyms: &[&str] = match sp.slug.as_str() {
                "reading" => &[
                    "article", "essay", "storytelling", "masterclass", "thread", "learn",
                    "learning", "book", "guide", "psychology", "writing", "newsletter", "read",
                ],
                "video-editing" => &[
                    "video", "edit", "editing", "viral", "cuts", "pacing", "hooks", "retention",
                    "thumbnail", "reel", "short", "montage", "sound", "b-roll", "filmmaking",
                ],
                "agency" => &[
                    "agency", "client", "clients", "sales", "selling", "outreach", "lead",
                    "leads", "revenue", "pricing", "offer", "closing", "marketing", "growth",
                ],
                "building" => &[
                    "code", "coding", "rust", "typescript", "swift", "agent", "agents", "mcp",
                    "llm", "api", "sdk", "github", "repo", "harness", "architecture", "ship",
                ],
                _ => &[],
            };

            let vocab = format!("{} {} {}", sp.slug, sp.name, sp.description).to_ascii_lowercase();
            let mut seen = std::collections::HashSet::new();
            for token in vocab
                .split(|c: char| !c.is_ascii_alphanumeric())
                .filter(|t| t.len() >= 4)
                .chain(extra_synonyms.iter().copied())
            {
                if !seen.insert(token) {
                    continue;
                }
                if combined.contains(token) {
                    // Weight matches inside intent higher than body.
                    if input.intent.to_ascii_lowercase().contains(token) {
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

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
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
                // Fell back to inbox — expose the top candidate as runner-up so agents can offer to re-file!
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

#[async_trait]
impl Classifier for LocalClassifier {
    async fn classify(&self, input: &ClassifyInput) -> Result<Classification> {
        Ok(self.classify_sync(input))
    }
}

/// TypeSafe AI Jev ("System One") decision model classifier.
/// Sends a single parallel decision call (`Choice` for Space + `Noul` booleans for attributes),
/// falling back cleanly to `LocalClassifier` if the API key is missing or the network fails.
pub struct JevClassifier {
    config: ClassifierConfig,
    http: reqwest::Client,
    fallback: LocalClassifier,
}

impl JevClassifier {
    pub fn new(config: ClassifierConfig) -> Self {
        let fallback = LocalClassifier::new(config.confidence_threshold);
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_default();
        Self {
            config,
            http,
            fallback,
        }
    }

    fn api_key(&self) -> Option<String> {
        std::env::var(&self.config.api_key_env)
            .ok()
            .or_else(|| std::env::var("OPENROUTER_API_KEY").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    async fn call_jev(&self, api_key: &str, input: &ClassifyInput) -> Result<Classification> {
        let space_choices: Vec<Value> = input
            .spaces
            .iter()
            .map(|s| {
                json!({
                    "value": s.slug,
                    "description": format!("{}: {}", s.name, s.description)
                })
            })
            .collect();

        let state = json!({
            "capture_type": input.capture_type.as_str(),
            "intent": input.intent,
            "title": input.title,
            "source_url": input.source_url,
            "content": input.content.chars().take(4000).collect::<String>(),
        });

        let payload = json!({
            "model": self.config.model,
            "state": state,
            "questions": [
                {
                    "id": "space",
                    "type": "choice",
                    "prompt": "Which Space best fits this capture given the user's intent and content?",
                    "options": space_choices
                },
                {
                    "id": "is_inspiration",
                    "type": "noul",
                    "prompt": "Is the user saving this primarily as creative, design, or video inspiration?"
                },
                {
                    "id": "is_reference",
                    "type": "noul",
                    "prompt": "Is this a factual/technical reference, tool, or article to consult later?"
                },
                {
                    "id": "is_actionable",
                    "type": "noul",
                    "prompt": "Does this capture describe a concrete task, idea, or experiment to act on?"
                }
            ]
        });

        let resp = self
            .http
            .post(&self.config.endpoint)
            .bearer_auth(api_key)
            .json(&payload)
            .send()
            .await
            .context("Jev API request failed")?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            anyhow::bail!("Jev API error {status}: {text}");
        }

        let body: Value = resp.json().await.context("failed to decode Jev response")?;
        let answers = body
            .get("answers")
            .or_else(|| body.get("results"))
            .unwrap_or(&body);

        let (raw_space, confidence) = extract_choice(answers, "space")
            .unwrap_or_else(|| ("inbox".to_string(), 0.0));

        let (space, runner_up_space) = if confidence >= self.config.confidence_threshold {
            (raw_space, None)
        } else {
            let candidate = (raw_space != "inbox").then_some(raw_space);
            ("inbox".to_string(), candidate)
        };

        let mut tags = Vec::new();
        for (qid, tag) in [
            ("is_inspiration", "inspiration"),
            ("is_reference", "reference"),
            ("is_actionable", "actionable"),
        ] {
            if extract_noul(answers, qid).unwrap_or(0.0) >= 0.65 {
                tags.push(tag.to_string());
            }
        }

        Ok(Classification {
            space,
            runner_up_space,
            tags,
            confidence,
            provider: format!("jev:{}", self.config.model),
        })
    }
}

fn extract_choice(answers: &Value, id: &str) -> Option<(String, f32)> {
    let entry = if let Some(obj) = answers.as_object() {
        obj.get(id)?
    } else if let Some(arr) = answers.as_array() {
        arr.iter().find(|v| v.get("id").and_then(|x| x.as_str()) == Some(id))?
    } else {
        return None;
    };

    let val = entry
        .get("value")
        .or_else(|| entry.get("choice"))
        .and_then(|v| v.as_str())?
        .to_string();
    let conf = entry
        .get("confidence")
        .or_else(|| entry.get("probability"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.8) as f32;
    Some((val, conf))
}

fn extract_noul(answers: &Value, id: &str) -> Option<f32> {
    let entry = if let Some(obj) = answers.as_object() {
        obj.get(id)?
    } else if let Some(arr) = answers.as_array() {
        arr.iter().find(|v| v.get("id").and_then(|x| x.as_str()) == Some(id))?
    } else {
        return None;
    };

    if let Some(p) = entry
        .get("probability")
        .or_else(|| entry.get("score"))
        .and_then(|v| v.as_f64())
    {
        return Some(p as f32);
    }
    entry
        .get("value")
        .and_then(|v| v.as_bool())
        .map(|b| if b { 1.0 } else { 0.0 })
}

#[async_trait]
impl Classifier for JevClassifier {
    async fn classify(&self, input: &ClassifyInput) -> Result<Classification> {
        if let Some(key) = self.api_key() {
            match self.call_jev(&key, input).await {
                Ok(res) => return Ok(res),
                Err(e) => {
                    warn!("Jev classification failed, falling back to local classifier: {e}");
                }
            }
        }
        self.fallback.classify(input).await
    }
}

pub fn build_classifier(config: &ClassifierConfig) -> Box<dyn Classifier> {
    match config.provider.as_str() {
        "jev" => Box::new(JevClassifier::new(config.clone())),
        _ => Box::new(LocalClassifier::new(config.confidence_threshold)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_core::default_spaces;

    #[tokio::test]
    async fn local_classifier_routes_video_editing_inspo() {
        let cls = LocalClassifier::new(0.75);
        let res = cls
            .classify(&ClassifyInput {
                content: "https://youtube.com/watch?v=abc123 fast pacing and jump cut hooks".into(),
                intent: "save this video and show me when I ask for video editing inspiration".into(),
                title: None,
                source_url: Some("https://youtube.com/watch?v=abc123".into()),
                capture_type: CaptureType::Video,
                spaces: default_spaces(),
            })
            .await
            .unwrap();

        assert_eq!(res.space, "video-editing");
        assert!(res.tags.contains(&"inspiration".to_string()));
        assert!(res.confidence > 0.5);
    }
}
