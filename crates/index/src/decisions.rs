//! Decisions engine: one structured call per capture that picks its space, an existing
//! sub-group, an image category, behavioral tags, and links to other areas and captures.
//!
//! Three engines share one question set:
//! - [`GeminiDecisionsEngine`]: `gemini-decision-1` (multimodal, `x-goog-api-key` auth).
//! - [`JevDecisionsEngine`]: TypeSafe Jev (`state` + `questions`, bearer auth).
//! - [`LocalDecisionsEngine`]: offline keyword rules, used directly or as the fallback when a
//!   remote call fails.
//!
//! [`build_decision_engine`] picks one from `[decisions]` in `engram.toml`.

use crate::classifier::{ClassifyInput, LocalClassifier};
use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use engram_core::normalize_group_path;
use engram_protocol::{CaptureLink, CaptureType, EngramConfig, LinkSource, LinkTargetKind, SpaceDef};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::warn;

pub const GEMINI_DECISIONS_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1beta/decisions";
pub const GEMINI_DECISIONS_MODEL: &str = "gemini-decision-1";
pub const GEMINI_KEY_ENV: &str = "GEMINI_API_KEY";
pub const JEV_DECISIONS_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
pub const JEV_DECISIONS_MODEL: &str = "typesafe/jev-router";
pub const JEV_KEY_ENV: &str = "TYPESAFE_API_KEY";

/// Largest image attachment sent inline to a multimodal engine.
pub const MAX_DECISION_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
/// Most neighbor captures asked about in one call.
pub const MAX_NEIGHBOR_QUESTIONS: usize = 6;
/// Most options in one `choice` question.
const MAX_CHOICE_OPTIONS: usize = 255;
const MAX_SPACE_LINKS: usize = 3;
const MAX_CAPTURE_LINKS: usize = 4;
const CONTENT_CHARS: usize = 4_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Characters of an error response body kept in the error message.
const ERROR_BODY_CHARS: usize = 200;
/// Maximum error response body bytes read before redaction and truncation.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Closed set of image categories. `other` is never stored (see [`DecisionOutcome::media_category`]).
pub const IMAGE_CATEGORIES: &[(&str, &str)] = &[
    ("ui-design", "Screenshot of an app, website or product interface, or a UI/UX design mockup."),
    ("code", "Source code, a terminal, a config file or an IDE."),
    ("tweet", "A social media post (X/Twitter, Threads, LinkedIn, Instagram) showing its author and text."),
    ("diagram", "A diagram, flowchart, architecture sketch, mind map or whiteboard."),
    ("slide", "A presentation slide or a text-heavy title card."),
    ("photo", "A real-world photograph of people, places or objects."),
    ("meme", "A meme, joke or reaction image."),
    ("chart", "A data chart, graph, metrics dashboard or table of numbers."),
    ("receipt", "A receipt, invoice, order confirmation or bill."),
    ("other", "Anything else, or not clearly one of the above."),
];

/// Behavioral `noul` questions and the tag each one adds.
const BEHAVIOR_QUESTIONS: &[(&str, &str, &str)] = &[
    ("is_inspiration", "inspiration", "Is the user saving this primarily as creative, design, or video inspiration?"),
    ("is_reference", "reference", "Is this a factual or technical reference, tool, or article to consult later?"),
    ("is_actionable", "actionable", "Does this describe a concrete task, idea, or experiment the user plans to act on?"),
];

const SPACE_LINK_PREFIX: &str = "connect_space:";
const CAPTURE_LINK_PREFIX: &str = "connect_cap:";

/// An existing capture the new one may connect to.
#[derive(Debug, Clone, PartialEq)]
pub struct DecisionCandidateNeighbor {
    pub id: String,
    pub title: String,
    pub space: String,
    pub intent: String,
    pub summary: Option<String>,
    /// Cosine similarity of the two embeddings (`0` when unknown).
    pub similarity: f32,
}

/// An image attachment sent inline to multimodal engines.
#[derive(Clone, PartialEq)]
pub struct DecisionImage {
    pub mime_type: String,
    pub base64: String,
}

impl std::fmt::Debug for DecisionImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecisionImage")
            .field("mime_type", &self.mime_type)
            .field("base64_len", &self.base64.len())
            .finish()
    }
}

/// Everything an engine sees about one capture.
#[derive(Debug, Clone)]
pub struct DecisionInput {
    pub capture_id: String,
    pub title: String,
    pub intent: String,
    pub content: String,
    pub summary: Option<String>,
    pub source_url: Option<String>,
    pub capture_type: CaptureType,
    pub current_space: String,
    /// True when the capture is still eligible to move out of `inbox` (`current_space == "inbox"`
    /// and not explicitly pinned by the user).
    pub can_route_space: bool,
    pub spaces: Vec<SpaceDef>,
    /// Existing active groups per space slug.
    pub existing_groups: BTreeMap<String, Vec<String>>,
    pub neighbor_candidates: Vec<DecisionCandidateNeighbor>,
    pub image: Option<DecisionImage>,
}

/// What an engine decided. Every field already passed the engine's thresholds.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DecisionOutcome {
    pub provider: String,
    /// Space slug and confidence. Never `inbox`.
    pub space: Option<(String, f32)>,
    /// `"<space>/<group path>"` of an existing group, and confidence. The space part is the
    /// chosen space (or the capture's current one when no space was chosen).
    pub group: Option<(String, f32)>,
    /// One of [`IMAGE_CATEGORIES`] other than `other`, and confidence.
    pub media_category: Option<(String, f32)>,
    /// Behavioral tags: `inspiration`, `reference`, `actionable`.
    pub tags: Vec<String>,
    /// `auto` links to other spaces and captures.
    pub links: Vec<CaptureLink>,
}

/// Split a [`DecisionOutcome::group`] value into `(space, group path)`.
pub fn split_group_choice(qualified: &str) -> Option<(&str, &str)> {
    qualified.split_once('/').filter(|(space, group)| !space.is_empty() && !group.is_empty())
}

#[async_trait]
pub trait DecisionEngine: Send + Sync {
    /// `gemini-decisions`, `jev`, `custom` or `local`.
    fn provider_name(&self) -> &str;
    /// Whether `analyze` calls the network (and so benefits from an inline image).
    fn is_remote(&self) -> bool;
    async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome>;
}

/// Thresholds every engine applies before it reports a decision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecisionThresholds {
    pub confidence: f32,
    pub link: f32,
}

impl DecisionThresholds {
    pub fn from_config(cfg: &engram_protocol::DecisionsConfig) -> Self {
        let clean = |v: f32, default: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { default };
        Self {
            confidence: clean(cfg.confidence_threshold, 0.70),
            link: clean(cfg.link_threshold, 0.72),
        }
    }
}

impl Default for DecisionThresholds {
    fn default() -> Self {
        Self::from_config(&engram_protocol::DecisionsConfig::default())
    }
}

// ----------------------------------------------------------------------------
// Questions
// ----------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum QuestionKind {
    /// `(value, description)` options.
    Choice(Vec<(String, String)>),
    Noul,
}

#[derive(Debug, Clone)]
struct Question {
    id: String,
    prompt: String,
    kind: QuestionKind,
}

fn non_inbox_spaces(input: &DecisionInput) -> impl Iterator<Item = &SpaceDef> {
    input.spaces.iter().filter(|s| s.slug != "inbox")
}

/// Neighbors that may be asked about: not the capture itself, at most [`MAX_NEIGHBOR_QUESTIONS`].
fn askable_neighbors(input: &DecisionInput) -> impl Iterator<Item = &DecisionCandidateNeighbor> {
    input
        .neighbor_candidates
        .iter()
        .filter(|n| n.id != input.capture_id && !n.id.trim().is_empty())
        .take(MAX_NEIGHBOR_QUESTIONS)
}

/// `"<space>/<group>"` options, current space first, capped so `none` still fits.
/// When the capture cannot move (`!can_route_space`), options are scoped to `current_space`.
fn group_options(input: &DecisionInput) -> Vec<(String, String)> {
    let space_names: BTreeMap<&str, &str> = non_inbox_spaces(input).map(|s| (s.slug.as_str(), s.name.as_str())).collect();
    let mut ordered: Vec<(&String, &Vec<String>)> = input
        .existing_groups
        .iter()
        .filter(|(space, _)| {
            space_names.contains_key(space.as_str())
                && (input.can_route_space || space.as_str() == input.current_space)
        })
        .collect();
    ordered.sort_by_key(|(space, _)| **space != input.current_space);
    let mut options: Vec<(String, String)> = ordered
        .into_iter()
        .flat_map(|(space, groups)| {
            let name = space_names[space.as_str()];
            groups.iter().map(move |g| (format!("{space}/{g}"), format!("{g} (in {name})")))
        })
        .take(MAX_CHOICE_OPTIONS - 1)
        .collect();
    if !options.is_empty() {
        options.push(("none".into(), "No existing group fits this item.".into()));
    }
    options
}

fn build_questions(input: &DecisionInput, ask_image_category: bool) -> Vec<Question> {
    let mut questions = Vec::new();
    if input.can_route_space {
        let space_options: Vec<(String, String)> = non_inbox_spaces(input)
            .take(MAX_CHOICE_OPTIONS)
            .map(|s| (s.slug.clone(), format!("{}: {}", s.name, s.description)))
            .collect();
        if !space_options.is_empty() {
            questions.push(Question {
                id: "space".into(),
                prompt: "Which of the user's areas should this saved item be filed in, given their intent and its content?".into(),
                kind: QuestionKind::Choice(space_options),
            });
        }
    }
    let groups = group_options(input);
    if !groups.is_empty() {
        questions.push(Question {
            id: "group".into(),
            prompt: "Which existing sub-group (space/group) fits this saved item best? Answer \"none\" unless one clearly fits.".into(),
            kind: QuestionKind::Choice(groups),
        });
    }
    if ask_image_category {
        questions.push(Question {
            id: "image_category".into(),
            prompt: "What kind of image is this saved item?".into(),
            kind: QuestionKind::Choice(
                IMAGE_CATEGORIES.iter().map(|(v, d)| (v.to_string(), d.to_string())).collect(),
            ),
        });
    }
    for (id, _, prompt) in BEHAVIOR_QUESTIONS {
        questions.push(Question { id: id.to_string(), prompt: prompt.to_string(), kind: QuestionKind::Noul });
    }
    for space in non_inbox_spaces(input) {
        if !input.can_route_space && space.slug == input.current_space {
            continue;
        }
        questions.push(Question {
            id: format!("{SPACE_LINK_PREFIX}{}", space.slug),
            prompt: format!(
                "Is this saved item directly useful as reference, inspiration, or input for the user's '{}' area ({})?",
                space.name, space.description
            ),
            kind: QuestionKind::Noul,
        });
    }
    for n in askable_neighbors(input) {
        questions.push(Question {
            id: format!("{CAPTURE_LINK_PREFIX}{}", n.id),
            prompt: format!(
                "Does this saved item meaningfully connect to or complement '{}' (intent: '{}')?",
                n.title, n.intent
            ),
            kind: QuestionKind::Noul,
        });
    }
    questions
}

/// Plain-text description of the capture shared by every question.
fn input_text(input: &DecisionInput) -> String {
    let mut out = String::from("A saved item in the user's personal knowledge base.\n");
    out.push_str(&format!("Title: {}\n", input.title));
    if !input.intent.trim().is_empty() {
        out.push_str(&format!("Why the user saved it: {}\n", input.intent));
    }
    out.push_str(&format!("Type: {}\n", input.capture_type.as_str()));
    if let Some(url) = input.source_url.as_deref().filter(|u| !u.trim().is_empty()) {
        out.push_str(&format!("URL: {url}\n"));
    }
    if let Some(summary) = input.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("Summary: {summary}\n"));
    }
    let content: String = input.content.chars().take(CONTENT_CHARS).collect();
    if !content.trim().is_empty() {
        out.push_str(&format!("Content:\n{content}\n"));
    }
    out
}

// ----------------------------------------------------------------------------
// Answers
// ----------------------------------------------------------------------------

/// A probability in `[0, 1]`, or `None` for non-numbers and non-finite values.
fn probability(v: &Value) -> Option<f32> {
    let f = v.as_f64()?;
    f.is_finite().then(|| f.clamp(0.0, 1.0) as f32)
}

fn first<'a>(entry: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| entry.get(*k).filter(|v| !v.is_null()))
}

/// The answer for question `id` from a map (`{"space": {...}}`) or an array
/// (`[{"id": "space", ...}]`) of answers.
fn answer_entry<'a>(answers: &'a Value, id: &str) -> Option<&'a Value> {
    match answers {
        Value::Object(map) => map.get(id),
        Value::Array(items) => items.iter().find(|v| {
            ["id", "question", "question_id", "name"]
                .iter()
                .any(|k| v.get(*k).and_then(Value::as_str) == Some(id))
        }),
        _ => None,
    }
}

/// `(choice, confidence)`. Confidence comes from `confidence`/`probability`/`score`, else the
/// chosen option's entry in `probabilities`, else 0.
fn choice_answer(answers: &Value, id: &str) -> Option<(String, f32)> {
    let entry = answer_entry(answers, id)?;
    let value = entry
        .as_str()
        .or_else(|| first(entry, &["choice", "value", "answer", "label"]).and_then(Value::as_str))?
        .trim()
        .to_string();
    let confidence = first(entry, &["confidence", "probability", "score"])
        .and_then(probability)
        .or_else(|| {
            first(entry, &["probabilities", "distribution"])
                .and_then(|p| p.get(&value))
                .and_then(probability)
        })
        .unwrap_or(0.0);
    (!value.is_empty()).then_some((value, confidence))
}

/// Probability that the answer to `noul` question `id` is yes.
fn noul_answer(answers: &Value, id: &str) -> Option<f32> {
    let entry = answer_entry(answers, id)?;
    let from_scalar = |v: &Value| -> Option<f32> {
        probability(v)
            .or_else(|| v.as_bool().map(|b| if b { 1.0 } else { 0.0 }))
            .or_else(|| match v.as_str()?.trim().to_ascii_lowercase().as_str() {
                "yes" | "true" => Some(1.0),
                "no" | "false" => Some(0.0),
                _ => None,
            })
    };
    from_scalar(entry)
        .or_else(|| first(entry, &["probability", "p", "score", "yes"]).and_then(probability))
        .or_else(|| {
            first(entry, &["probabilities", "distribution"])
                .and_then(|p| first(p, &["yes", "true"]))
                .and_then(probability)
        })
        .or_else(|| first(entry, &["value", "answer"]).and_then(from_scalar))
}

/// The answers object inside a response body.
fn answers_of(body: &Value) -> &Value {
    first(body, &["answers", "results", "decisions"]).unwrap_or(body)
}

fn outcome_from_answers(
    provider: &str,
    input: &DecisionInput,
    answers: &Value,
    thresholds: DecisionThresholds,
    asked_image_category: bool,
) -> DecisionOutcome {
    let passes = |c: f32| c >= thresholds.confidence;
    let space = input
        .can_route_space
        .then(|| {
            choice_answer(answers, "space")
                .filter(|(slug, c)| passes(*c) && non_inbox_spaces(input).any(|s| &s.slug == slug))
        })
        .flatten();
    let effective_space = space.as_ref().map(|(s, _)| s.clone()).unwrap_or_else(|| input.current_space.clone());

    let group = choice_answer(answers, "group").filter(|(_, c)| passes(*c)).and_then(|(value, c)| {
        let (space, raw) = split_group_choice(&value)?;
        let group = normalize_group_path(raw)?;
        let known = input.existing_groups.get(space).is_some_and(|g| g.contains(&group));
        (space == effective_space && known).then(|| (format!("{space}/{group}"), c))
    });

    let media_category = asked_image_category
        .then(|| choice_answer(answers, "image_category"))
        .flatten()
        .filter(|(v, c)| passes(*c) && v != "other" && IMAGE_CATEGORIES.iter().any(|(cat, _)| cat == v));

    let tags = BEHAVIOR_QUESTIONS
        .iter()
        .filter(|(id, _, _)| noul_answer(answers, id).is_some_and(passes))
        .map(|(_, tag, _)| tag.to_string())
        .collect();

    let mut space_links: Vec<(&SpaceDef, f32)> = non_inbox_spaces(input)
        .filter(|s| s.slug != effective_space)
        .filter_map(|s| Some((s, noul_answer(answers, &format!("{SPACE_LINK_PREFIX}{}", s.slug))?)))
        .filter(|(_, p)| *p >= thresholds.link)
        .collect();
    space_links.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.slug.cmp(&b.0.slug)));
    let mut capture_links: Vec<(&DecisionCandidateNeighbor, f32)> = askable_neighbors(input)
        .filter_map(|n| Some((n, noul_answer(answers, &format!("{CAPTURE_LINK_PREFIX}{}", n.id))?)))
        .filter(|(_, p)| *p >= thresholds.link)
        .collect();
    capture_links.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));

    let links = space_links
        .into_iter()
        .take(MAX_SPACE_LINKS)
        .map(|(s, p)| CaptureLink {
            target: s.slug.clone(),
            target_kind: LinkTargetKind::Space,
            reason: Some(format!("Connected to {}", s.name)),
            source: LinkSource::Auto,
            weight: p,
        })
        .chain(capture_links.into_iter().take(MAX_CAPTURE_LINKS).map(|(n, p)| CaptureLink {
            target: n.id.clone(),
            target_kind: LinkTargetKind::Capture,
            reason: Some(format!("Related to {}", n.title)),
            source: LinkSource::Auto,
            weight: p,
        }))
        .collect();

    DecisionOutcome {
        provider: provider.to_string(),
        space,
        group,
        media_category,
        tags,
        links,
    }
}

// ----------------------------------------------------------------------------
// Remote engines
// ----------------------------------------------------------------------------

/// Request and response shape of a remote engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionsWire {
    /// `{model, input, questions: {id: {type, prompt, criteria}}}`, `x-goog-api-key` auth.
    Gemini,
    /// `{model, state, questions: [{id, type, prompt, options}]}`, bearer auth.
    Jev,
}

fn gemini_payload(model: &str, input: &DecisionInput, questions: &[Question]) -> Value {
    let text = input_text(input);
    let shared_input = match &input.image {
        Some(img) => json!([
            { "text": text },
            { "inline_data": { "mime_type": img.mime_type, "data": img.base64 } }
        ]),
        None => Value::String(text),
    };
    let mut qs = Map::new();
    for q in questions {
        let spec = match &q.kind {
            QuestionKind::Choice(options) => json!({
                "type": "choice",
                "prompt": q.prompt,
                "criteria": options.iter().map(|(v, d)| (v.clone(), Value::String(d.clone()))).collect::<Map<_, _>>(),
            }),
            QuestionKind::Noul => json!({ "type": "noul", "prompt": q.prompt }),
        };
        qs.insert(q.id.clone(), spec);
    }
    json!({ "model": model, "input": shared_input, "questions": qs })
}

fn jev_payload(model: &str, input: &DecisionInput, questions: &[Question]) -> Value {
    let state = json!({
        "capture_type": input.capture_type.as_str(),
        "title": input.title,
        "intent": input.intent,
        "source_url": input.source_url,
        "summary": input.summary,
        "current_space": input.current_space,
        "content": input.content.chars().take(CONTENT_CHARS).collect::<String>(),
    });
    let qs: Vec<Value> = questions
        .iter()
        .map(|q| match &q.kind {
            QuestionKind::Choice(options) => json!({
                "id": q.id,
                "type": "choice",
                "prompt": q.prompt,
                "options": options.iter().map(|(v, d)| json!({ "value": v, "description": d })).collect::<Vec<_>>(),
            }),
            QuestionKind::Noul => json!({ "id": q.id, "type": "noul", "prompt": q.prompt }),
        })
        .collect();
    json!({ "model": model, "state": state, "questions": qs })
}

/// Shared HTTP client for the remote engines. Holds the API key; never `Debug`-printed.
struct RemoteDecisions {
    name: String,
    wire: DecisionsWire,
    endpoint: url::Url,
    model: String,
    api_key: Option<String>,
    key_env: Option<String>,
    thresholds: DecisionThresholds,
    http: reqwest::Client,
}

impl RemoteDecisions {
    fn new(
        name: &str,
        wire: DecisionsWire,
        endpoint: &str,
        model: &str,
        api_key: Option<String>,
        thresholds: DecisionThresholds,
    ) -> Result<Self> {
        let endpoint = validate_endpoint(endpoint)?;
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            name: name.to_string(),
            wire,
            endpoint,
            model: model.to_string(),
            api_key: api_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty()),
            key_env: None,
            thresholds,
            http,
        })
    }

    fn asks_image_category(&self, input: &DecisionInput) -> bool {
        match self.wire {
            DecisionsWire::Gemini => input.image.is_some() || input.capture_type == CaptureType::Screenshot,
            // Text only: categorize screenshots from their OCR text.
            DecisionsWire::Jev => input.capture_type == CaptureType::Screenshot,
        }
    }

    /// `text` with the API key (raw and percent-encoded) replaced, then cut to [`ERROR_BODY_CHARS`].
    fn redact(&self, text: &str) -> String {
        let mut sanitized = text.to_string();
        if let Some(key) = self.api_key.as_deref().filter(|k| !k.is_empty()) {
            sanitized = sanitized.replace(key, "[redacted]");
            let encoded = percent_encode_key(key);
            if encoded != key {
                sanitized = sanitized.replace(&encoded, "[redacted]");
                let lower = encoded.to_ascii_lowercase();
                if lower != encoded {
                    sanitized = sanitized.replace(&lower, "[redacted]");
                }
            }
        }
        sanitized.chars().take(ERROR_BODY_CHARS).collect()
    }

    async fn read_bounded_error(mut resp: reqwest::Response) -> String {
        let mut buf = Vec::new();
        while let Ok(Some(chunk)) = resp.chunk().await {
            let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(buf.len());
            if remaining == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            if buf.len() >= MAX_ERROR_BODY_BYTES {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome> {
        let ask_image = self.asks_image_category(input);
        let questions = build_questions(input, ask_image);
        let payload = match self.wire {
            DecisionsWire::Gemini => gemini_payload(&self.model, input, &questions),
            DecisionsWire::Jev => jev_payload(&self.model, input, &questions),
        };
        let mut req = self.http.post(self.endpoint.clone()).json(&payload);
        match (&self.api_key, self.wire) {
            (Some(key), DecisionsWire::Gemini) => req = req.header("x-goog-api-key", key),
            (Some(key), DecisionsWire::Jev) => req = req.bearer_auth(key),
            (None, _) if self.name != "custom" => {
                bail!("{} Decisions needs an API key in ${}", self.name, self.key_env.as_deref().unwrap_or("<unset>"))
            }
            (None, _) => {}
        }
        let host = self.endpoint.host_str().unwrap_or("?").to_string();
        let resp = req
            .send()
            .await
            .map_err(|e| anyhow!("{} Decisions request to {host} failed: {}", self.name, e.without_url()))?;
        let status = resp.status();
        if !status.is_success() {
            let text = Self::read_bounded_error(resp).await;
            bail!("{} Decisions API returned HTTP {status}: {}", self.name, self.redact(&text));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|e| anyhow!("{} Decisions response was not JSON: {}", self.name, e.without_url()))?;
        Ok(outcome_from_answers(&self.name, input, answers_of(&body), self.thresholds, ask_image))
    }
}

/// `gemini-decision-1` over the Gemini Decisions API.
pub struct GeminiDecisionsEngine(RemoteDecisions);

impl GeminiDecisionsEngine {
    pub fn new(endpoint: &str, model: &str, api_key: Option<String>, thresholds: DecisionThresholds) -> Result<Self> {
        RemoteDecisions::new("gemini-decisions", DecisionsWire::Gemini, endpoint, model, api_key, thresholds).map(Self)
    }
}

#[async_trait]
impl DecisionEngine for GeminiDecisionsEngine {
    fn provider_name(&self) -> &str {
        &self.0.name
    }
    fn is_remote(&self) -> bool {
        true
    }
    async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome> {
        self.0.analyze(input).await
    }
}

/// TypeSafe Jev ("System One") decisions.
pub struct JevDecisionsEngine(RemoteDecisions);

impl JevDecisionsEngine {
    pub fn new(endpoint: &str, model: &str, api_key: Option<String>, thresholds: DecisionThresholds) -> Result<Self> {
        RemoteDecisions::new("jev", DecisionsWire::Jev, endpoint, model, api_key, thresholds).map(Self)
    }
}

#[async_trait]
impl DecisionEngine for JevDecisionsEngine {
    fn provider_name(&self) -> &str {
        &self.0.name
    }
    fn is_remote(&self) -> bool {
        true
    }
    async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome> {
        self.0.analyze(input).await
    }
}

/// A bring-your-own Decisions endpoint (or a metered proxy) speaking either wire format.
pub struct CustomDecisionsEngine(RemoteDecisions);

impl CustomDecisionsEngine {
    pub fn new(
        wire: DecisionsWire,
        endpoint: &str,
        model: &str,
        api_key: Option<String>,
        thresholds: DecisionThresholds,
    ) -> Result<Self> {
        RemoteDecisions::new("custom", wire, endpoint, model, api_key, thresholds).map(Self)
    }
}

#[async_trait]
impl DecisionEngine for CustomDecisionsEngine {
    fn provider_name(&self) -> &str {
        &self.0.name
    }
    fn is_remote(&self) -> bool {
        true
    }
    async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome> {
        self.0.analyze(input).await
    }
}

/// A remote engine that answers with [`LocalDecisionsEngine`] when the remote call fails.
pub struct FallbackDecisionEngine {
    primary: Arc<dyn DecisionEngine>,
    local: LocalDecisionsEngine,
}

impl FallbackDecisionEngine {
    pub fn new(primary: Arc<dyn DecisionEngine>, local: LocalDecisionsEngine) -> Self {
        Self { primary, local }
    }
}

#[async_trait]
impl DecisionEngine for FallbackDecisionEngine {
    fn provider_name(&self) -> &str {
        self.primary.provider_name()
    }
    fn is_remote(&self) -> bool {
        self.primary.is_remote()
    }
    async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome> {
        match self.primary.analyze(input).await {
            Ok(outcome) => Ok(outcome),
            Err(e) => {
                warn!("{} Decisions failed for {}; using local rules: {e:#}", self.primary.provider_name(), input.capture_id);
                self.local.analyze(input).await
            }
        }
    }
}

// ----------------------------------------------------------------------------
// Local engine
// ----------------------------------------------------------------------------

/// Offline decisions: keyword routing from [`LocalClassifier`], OCR keyword rules for image
/// categories, and embedding neighbors above the link threshold (with Tier 1's link reasons).
#[derive(Debug, Clone)]
pub struct LocalDecisionsEngine {
    thresholds: DecisionThresholds,
    classifier: LocalClassifier,
}

impl LocalDecisionsEngine {
    pub fn new(thresholds: DecisionThresholds) -> Self {
        Self { thresholds, classifier: LocalClassifier::new(thresholds.confidence) }
    }

    pub fn analyze_sync(&self, input: &DecisionInput) -> DecisionOutcome {
        let cls = self.classifier.classify_sync(&ClassifyInput {
            content: input.content.clone(),
            intent: input.intent.clone(),
            title: Some(input.title.clone()),
            source_url: input.source_url.clone(),
            capture_type: input.capture_type.clone(),
            spaces: input.spaces.clone(),
        });
        let space = (input.can_route_space && cls.space != "inbox" && cls.confidence >= self.thresholds.confidence)
            .then(|| (cls.space.clone(), cls.confidence));
        let effective_space = space
            .as_ref()
            .map(|(s, _)| s.as_str())
            .unwrap_or(input.current_space.as_str());
        // Like the enrichment path, local keyword tags only go on captures being routed out of inbox.
        let tags = cls
            .tags
            .into_iter()
            .filter(|t| space.is_some() && BEHAVIOR_QUESTIONS.iter().any(|(_, tag, _)| tag == t))
            .collect();
        let media_category = (input.capture_type == CaptureType::Screenshot || input.image.is_some())
            .then(|| guess_image_category(&input.content))
            .flatten()
            .filter(|(_, c)| *c >= self.thresholds.confidence)
            .map(|(cat, c)| (cat.to_string(), c));
        let mut neighbors: Vec<&DecisionCandidateNeighbor> = input
            .neighbor_candidates
            .iter()
            .filter(|n| n.id != input.capture_id && n.similarity.is_finite() && n.similarity >= self.thresholds.link)
            .collect();
        neighbors.sort_by(|a, b| b.similarity.total_cmp(&a.similarity).then_with(|| a.id.cmp(&b.id)));
        let links = neighbors
            .into_iter()
            .take(MAX_CAPTURE_LINKS)
            // Same reasons as Tier 1 auto-linking, so the two never rewrite each other's links.
            .map(|n| CaptureLink {
                target: n.id.clone(),
                target_kind: LinkTargetKind::Capture,
                reason: Some(if n.space != effective_space {
                    format!("similar idea in {}", n.space)
                } else {
                    "similar capture".to_string()
                }),
                source: LinkSource::Auto,
                weight: n.similarity.clamp(0.0, 1.0),
            })
            .collect();
        DecisionOutcome { provider: "local".into(), space, group: None, media_category, tags, links }
    }
}

#[async_trait]
impl DecisionEngine for LocalDecisionsEngine {
    fn provider_name(&self) -> &str {
        "local"
    }
    fn is_remote(&self) -> bool {
        false
    }
    async fn analyze(&self, input: &DecisionInput) -> Result<DecisionOutcome> {
        Ok(self.analyze_sync(input))
    }
}

/// Keyword clues per image category, matched against lowercased OCR text.
const IMAGE_CLUES: &[(&str, &[&str])] = &[
    ("code", &["fn ", "func ", "def ", "class ", "import ", "return ", "const ", "let ", "=>", "();", "#include", "pub ", "async ", "await ", "console.log", "println!", "npm ", "cargo "]),
    ("tweet", &["retweet", "repost", "replying to", " likes", " views", "quote", "followers", "x.com", "twitter", "@"]),
    ("ui-design", &["sign in", "log in", "sign up", "get started", "dashboard", "settings", "submit", "cancel", "search", "menu", "profile", "onboarding", "button", "navbar", "figma", "continue"]),
    ("receipt", &["subtotal", "total", "tax", "receipt", "invoice", "amount due", "qty", "order #", "paid", "visa"]),
    ("chart", &["chart", "graph", "y-axis", "x-axis", "q1", "q2", "q3", "q4", "yoy", "mom", "% growth"]),
    ("diagram", &["diagram", "flowchart", "architecture", "→", "->", "sequence", "node", "edge"]),
];

/// The image category OCR text points to clearly (at least 3 clues, more than any other),
/// with a confidence that grows with the number of clues.
fn guess_image_category(text: &str) -> Option<(&'static str, f32)> {
    let lower = text.to_lowercase();
    let mut scores: Vec<(&'static str, usize)> = IMAGE_CLUES
        .iter()
        .map(|(cat, clues)| (*cat, clues.iter().filter(|c| lower.contains(*c)).count()))
        .collect();
    scores.sort_by_key(|s| std::cmp::Reverse(s.1));
    let (best, hits) = scores[0];
    let runner_up = scores.get(1).map_or(0, |s| s.1);
    (hits >= 3 && hits > runner_up).then(|| (best, (0.6 + 0.08 * hits as f32).min(0.9)))
}

// ----------------------------------------------------------------------------
// Factory
// ----------------------------------------------------------------------------

/// RFC 3986 percent-encoding of an API key so echoed URL-encoded keys are also redacted.
fn percent_encode_key(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    for b in key.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Check that `raw` is an absolute `http`/`https` URL with a host, no embedded credentials,
/// and no query string (so API keys never travel in URLs).
pub fn validate_endpoint(raw: &str) -> Result<url::Url> {
    let url = url::Url::parse(raw.trim()).map_err(|_| anyhow!("Decisions endpoint is not a valid URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("Decisions endpoint must use http or https, not `{}`", url.scheme());
    }
    if url.host_str().is_none_or(str::is_empty) {
        bail!("Decisions endpoint has no host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        bail!("Decisions endpoint must not contain credentials");
    }
    if url.query().is_some() {
        bail!("Decisions endpoint must not contain a query string");
    }
    Ok(url)
}

fn clean_opt(s: &Option<String>) -> Option<String> {
    s.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
}

fn clean_str(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The engine `[decisions]` resolves to, before any network or key check.
#[derive(Debug, Clone, PartialEq)]
enum Resolved {
    Local,
    Remote {
        name: &'static str,
        wire: DecisionsWire,
        endpoint: String,
        model: String,
        key_env: Option<String>,
    },
}

fn env_key(env: &dyn Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    env(name).map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
}

fn resolve(cfg: &EngramConfig, env: &dyn Fn(&str) -> Option<String>) -> Resolved {
    let d = &cfg.decisions;
    let d_endpoint = clean_opt(&d.endpoint);
    let d_model = clean_opt(&d.model);
    let d_key_env = clean_opt(&d.api_key_env);
    let gemini = |endpoint: Option<String>, model: Option<String>, key_env: Option<String>| Resolved::Remote {
        name: "gemini-decisions",
        wire: DecisionsWire::Gemini,
        endpoint: endpoint.unwrap_or_else(|| GEMINI_DECISIONS_ENDPOINT.into()),
        model: model.unwrap_or_else(|| GEMINI_DECISIONS_MODEL.into()),
        key_env: Some(key_env.unwrap_or_else(|| GEMINI_KEY_ENV.into())),
    };
    let jev = |endpoint: Option<String>, model: Option<String>, key_env: Option<String>| Resolved::Remote {
        name: "jev",
        wire: DecisionsWire::Jev,
        endpoint: endpoint.unwrap_or_else(|| JEV_DECISIONS_ENDPOINT.into()),
        model: model.unwrap_or_else(|| JEV_DECISIONS_MODEL.into()),
        key_env: Some(key_env.unwrap_or_else(|| JEV_KEY_ENV.into())),
    };
    match d.provider.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => {
            if let Some(custom_env) = d_key_env.as_deref()
                && env_key(env, custom_env).is_some()
            {
                let looks_jev = d_endpoint
                    .as_deref()
                    .is_some_and(|e| {
                        let e = e.to_ascii_lowercase();
                        e.contains("systemone") || e.contains("typesafe") || e.contains("jev")
                    })
                    || d_model.as_deref().is_some_and(|m| m.to_ascii_lowercase().contains("jev"));
                if looks_jev {
                    jev(d_endpoint, d_model, d_key_env)
                } else {
                    gemini(d_endpoint, d_model, d_key_env)
                }
            } else if env_key(env, GEMINI_KEY_ENV).is_some() {
                gemini(d_endpoint, d_model, None)
            } else if cfg.classifier.provider.trim().eq_ignore_ascii_case("jev")
                && env_key(env, &cfg.classifier.api_key_env).is_some()
            {
                // Legacy `[classifier] provider = "jev"` settings keep working.
                let c = &cfg.classifier;
                jev(clean_str(&c.endpoint), clean_str(&c.model), clean_str(&c.api_key_env))
            } else if env_key(env, JEV_KEY_ENV).is_some() {
                jev(d_endpoint, d_model, None)
            } else {
                Resolved::Local
            }
        }
        "gemini-decisions" | "gemini" => gemini(d_endpoint, d_model, d_key_env),
        "jev" => jev(d_endpoint, d_model, d_key_env),
        "custom" => {
            let Some(endpoint) = d_endpoint else {
                warn!("decisions provider `custom` needs an `endpoint`; using local rules");
                return Resolved::Local;
            };
            let gemini_shape = endpoint.to_ascii_lowercase().contains("decisions")
                || d_model.as_deref().is_some_and(|m| m.to_ascii_lowercase().contains("gemini"));
            let wire = if gemini_shape { DecisionsWire::Gemini } else { DecisionsWire::Jev };
            let default_model = if gemini_shape { GEMINI_DECISIONS_MODEL } else { JEV_DECISIONS_MODEL };
            Resolved::Remote {
                name: "custom",
                wire,
                endpoint,
                model: d_model.unwrap_or_else(|| default_model.into()),
                key_env: d_key_env,
            }
        }
        "local" => Resolved::Local,
        other => {
            warn!("unknown decisions provider `{other}`; using local rules");
            Resolved::Local
        }
    }
}

/// Build the Decisions engine `[decisions]` asks for, reading API keys from the environment.
///
/// Remote engines are wrapped so a failed call (network, timeout, 5xx) answers with local rules.
/// A missing key or an invalid endpoint falls back to [`LocalDecisionsEngine`] with a warning.
pub fn build_decision_engine(cfg: &EngramConfig) -> Arc<dyn DecisionEngine> {
    build_decision_engine_with_env(cfg, &|name| std::env::var(name).ok())
}

/// [`build_decision_engine`] with an injectable environment lookup (for tests).
pub fn build_decision_engine_with_env(
    cfg: &EngramConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Arc<dyn DecisionEngine> {
    let thresholds = DecisionThresholds::from_config(&cfg.decisions);
    let local = LocalDecisionsEngine::new(thresholds);
    let Resolved::Remote { name, wire, endpoint, model, key_env } = resolve(cfg, env) else {
        return Arc::new(local);
    };
    let api_key = key_env.as_deref().and_then(|k| env_key(env, k));
    if api_key.is_none() && name != "custom" {
        warn!("{name} Decisions needs an API key in ${}; using local rules", key_env.as_deref().unwrap_or("?"));
        return Arc::new(local);
    }
    let built = RemoteDecisions::new(name, wire, &endpoint, &model, api_key, thresholds).map(|mut core| {
        core.key_env = key_env;
        let engine: Arc<dyn DecisionEngine> = match name {
            "gemini-decisions" => Arc::new(GeminiDecisionsEngine(core)),
            "jev" => Arc::new(JevDecisionsEngine(core)),
            _ => Arc::new(CustomDecisionsEngine(core)),
        };
        engine
    });
    match built {
        Ok(remote) => Arc::new(FallbackDecisionEngine::new(remote, local)),
        Err(e) => {
            warn!("{name} Decisions disabled ({e:#}); using local rules");
            Arc::new(local)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode, Uri};
    use engram_core::default_spaces;
    use std::sync::Mutex;

    #[derive(Debug, Clone)]
    struct Seen {
        headers: HeaderMap,
        uri: Uri,
        body: Value,
    }

    #[derive(Clone)]
    struct Mock {
        seen: Arc<Mutex<Vec<Seen>>>,
        status: StatusCode,
        reply: Value,
    }

    async fn handle(State(mock): State<Mock>, headers: HeaderMap, uri: Uri, axum::Json(body): axum::Json<Value>) -> (StatusCode, axum::Json<Value>) {
        mock.seen.lock().unwrap().push(Seen { headers, uri, body });
        (mock.status, axum::Json(mock.reply.clone()))
    }

    /// A local Decisions endpoint that records requests and returns `reply` with `status`.
    async fn mock_server(path: &str, status: StatusCode, reply: Value) -> (String, Arc<Mutex<Vec<Seen>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mock = Mock { seen: seen.clone(), status, reply };
        let app = axum::Router::new().route(path, axum::routing::post(handle)).with_state(mock);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}{path}"), seen)
    }

    fn spaces() -> Vec<SpaceDef> {
        let mut s = default_spaces();
        s.push(SpaceDef {
            slug: "instagram-content".into(),
            name: "Instagram Content".into(),
            description: "Reels, carousels and captions for the Instagram page.".into(),
        });
        s
    }

    fn neighbor(id: &str, title: &str, similarity: f32) -> DecisionCandidateNeighbor {
        DecisionCandidateNeighbor {
            id: id.into(),
            title: title.into(),
            space: "reading".into(),
            intent: "storytelling".into(),
            summary: None,
            similarity,
        }
    }

    fn input() -> DecisionInput {
        DecisionInput {
            capture_id: "01SELF".into(),
            title: "The storytelling arc behind great landing pages".into(),
            intent: "save this".into(),
            content: "Long article about narrative structure.".into(),
            summary: Some("Narrative structure for product pages.".into()),
            source_url: Some("https://example.com/story".into()),
            capture_type: CaptureType::Screenshot,
            current_space: "inbox".into(),
            can_route_space: true,
            spaces: spaces(),
            existing_groups: BTreeMap::from([
                ("reading".to_string(), vec!["storytelling".to_string()]),
                ("building".to_string(), vec!["agents".to_string()]),
            ]),
            neighbor_candidates: vec![
                neighbor("01NEAR", "Hooks that hold attention", 0.81),
                neighbor("01FAR", "Sourdough schedule", 0.40),
                neighbor("01SELF", "itself", 0.99),
            ],
            image: Some(DecisionImage { mime_type: "image/png".into(), base64: "iVBORw0KGgo=".into() }),
        }
    }

    fn gemini_reply() -> Value {
        json!({ "answers": {
            "space": { "choice": "reading", "confidence": 0.93, "probabilities": { "reading": 0.93, "building": 0.04 } },
            "group": { "choice": "reading/storytelling", "confidence": 0.88 },
            "image_category": { "choice": "ui-design", "probabilities": { "ui-design": 0.91, "other": 0.05 } },
            "is_inspiration": { "probability": 0.9 },
            "is_reference": { "probability": 0.2 },
            "is_actionable": { "probability": -0.4 },
            "connect_space:instagram-content": { "probability": 0.86 },
            "connect_space:reading": { "probability": 0.99 },
            "connect_space:building": { "probability": 0.5 },
            "connect_cap:01NEAR": { "probability": 0.81 },
            "connect_cap:01FAR": { "probability": 0.3 }
        }})
    }

    #[tokio::test]
    async fn gemini_engine_sends_multimodal_choice_and_noul_questions_and_applies_thresholds() {
        let (endpoint, seen) = mock_server("/v1beta/decisions", StatusCode::OK, gemini_reply()).await;
        let engine = GeminiDecisionsEngine::new(&endpoint, GEMINI_DECISIONS_MODEL, Some("sk-test-123".into()), DecisionThresholds::default()).unwrap();
        let out = engine.analyze(&input()).await.unwrap();

        let req = seen.lock().unwrap().remove(0);
        assert_eq!(req.headers.get("x-goog-api-key").unwrap(), "sk-test-123");
        assert!(req.headers.get("authorization").is_none());
        assert!(req.uri.query().is_none(), "key must never go in the URL: {}", req.uri);
        assert_eq!(req.body["model"], "gemini-decision-1");
        let parts = req.body["input"].as_array().expect("multimodal parts");
        assert!(parts[0]["text"].as_str().unwrap().contains("storytelling arc"));
        assert_eq!(parts[1]["inline_data"], json!({ "mime_type": "image/png", "data": "iVBORw0KGgo=" }));
        let q = &req.body["questions"];
        assert_eq!(q["space"]["type"], "choice");
        assert!(q["space"]["criteria"].get("inbox").is_none());
        assert!(q["space"]["criteria"]["instagram-content"].as_str().unwrap().starts_with("Instagram Content:"));
        assert_eq!(q["group"]["criteria"].as_object().unwrap().len(), 3, "{}", q["group"]);
        assert!(q["group"]["criteria"].get("none").is_some());
        assert_eq!(q["image_category"]["criteria"].as_object().unwrap().len(), IMAGE_CATEGORIES.len());
        assert_eq!(q["is_inspiration"]["type"], "noul");
        assert!(q["connect_space:instagram-content"]["prompt"].as_str().unwrap().contains("'Instagram Content' area"));
        assert!(q["connect_cap:01NEAR"]["prompt"].as_str().unwrap().contains("'Hooks that hold attention'"));
        assert!(q.get("connect_cap:01SELF").is_none());

        assert_eq!(out.provider, "gemini-decisions");
        assert_eq!(out.space, Some(("reading".into(), 0.93)));
        assert_eq!(out.group, Some(("reading/storytelling".into(), 0.88)));
        assert_eq!(out.media_category, Some(("ui-design".into(), 0.91)));
        assert_eq!(out.tags, vec!["inspiration".to_string()]);
        let targets: Vec<(&str, LinkTargetKind)> = out.links.iter().map(|l| (l.target.as_str(), l.target_kind)).collect();
        // The chosen space itself, sub-threshold spaces and captures are not linked.
        assert_eq!(targets, vec![("instagram-content", LinkTargetKind::Space), ("01NEAR", LinkTargetKind::Capture)]);
        assert_eq!(out.links[0].reason.as_deref(), Some("Connected to Instagram Content"));
        assert_eq!(out.links[1].reason.as_deref(), Some("Related to Hooks that hold attention"));
        assert!(out.links.iter().all(|l| l.source == LinkSource::Auto));
        assert!((out.links[0].weight - 0.86).abs() < 1e-6);
    }

    #[tokio::test]
    async fn group_from_another_space_and_low_confidence_answers_are_dropped() {
        let reply = json!({ "answers": [
            { "id": "space", "choice": "reading", "confidence": 0.95 },
            { "id": "group", "choice": "building/agents", "confidence": 0.99 },
            { "id": "image_category", "choice": "other", "confidence": 0.99 },
            { "id": "is_reference", "value": true }
        ]});
        let (endpoint, _) = mock_server("/d", StatusCode::OK, reply).await;
        let engine = GeminiDecisionsEngine::new(&endpoint, "gemini-decision-1", Some("k".into()), DecisionThresholds::default()).unwrap();
        let out = engine.analyze(&input()).await.unwrap();
        assert_eq!(out.space.as_ref().map(|s| s.0.as_str()), Some("reading"));
        assert_eq!(out.group, None, "group must belong to the chosen space");
        assert_eq!(out.media_category, None, "`other` is never stored");
        assert_eq!(out.tags, vec!["reference".to_string()]);

        let reply = json!({ "answers": { "space": { "choice": "reading", "confidence": 0.5 }, "group": { "choice": "inbox/x", "confidence": 0.9 } } });
        let (endpoint, _) = mock_server("/d", StatusCode::OK, reply).await;
        let engine = GeminiDecisionsEngine::new(&endpoint, "gemini-decision-1", Some("k".into()), DecisionThresholds::default()).unwrap();
        let out = engine.analyze(&input()).await.unwrap();
        assert_eq!((out.space, out.group), (None, None));
    }

    #[tokio::test]
    async fn jev_engine_sends_state_and_question_array_with_bearer_auth() {
        let reply = json!({ "results": [
            { "id": "space", "value": "building", "confidence": 0.9 },
            { "id": "group", "value": "building/agents", "probability": 0.8 },
            { "id": "image_category", "value": "code", "confidence": 0.85 },
            { "id": "is_actionable", "score": 0.95 },
            { "id": "connect_space:video-editing", "probability": 0.75 },
            { "id": "connect_cap:01NEAR", "probabilities": { "yes": 0.9, "no": 0.1 } }
        ]});
        let (endpoint, seen) = mock_server("/v1/systemone", StatusCode::OK, reply).await;
        let engine = JevDecisionsEngine::new(&endpoint, JEV_DECISIONS_MODEL, Some("jev-key".into()), DecisionThresholds::default()).unwrap();
        let out = engine.analyze(&input()).await.unwrap();
        let req = seen.lock().unwrap().remove(0);
        assert_eq!(req.headers.get("authorization").unwrap(), "Bearer jev-key");
        assert_eq!(req.body["model"], "typesafe/jev-router");
        assert_eq!(req.body["state"]["current_space"], "inbox");
        assert!(req.body.get("input").is_none(), "Jev is text-only");
        let ids: Vec<&str> = req.body["questions"].as_array().unwrap().iter().map(|q| q["id"].as_str().unwrap()).collect();
        assert!(ids.starts_with(&["space", "group", "image_category", "is_inspiration"]), "{ids:?}");
        assert!(ids.contains(&"connect_cap:01NEAR"));
        assert_eq!(req.body["questions"][0]["options"][0]["value"], "video-editing");

        assert_eq!(out.provider, "jev");
        assert_eq!(out.space, Some(("building".into(), 0.9)));
        assert_eq!(out.group, Some(("building/agents".into(), 0.8)));
        assert_eq!(out.media_category, Some(("code".into(), 0.85)));
        assert_eq!(out.tags, vec!["actionable".to_string()]);
        assert_eq!(out.links.len(), 2);

        // Map-shaped answers parse the same way.
        let map = json!({ "space": { "value": "building", "confidence": 0.9 }, "is_actionable": 0.95 });
        let parsed = outcome_from_answers("jev", &input(), &map, DecisionThresholds::default(), true);
        assert_eq!(parsed.space, Some(("building".into(), 0.9)));
        assert_eq!(parsed.tags, vec!["actionable".to_string()]);
    }

    #[tokio::test]
    async fn remote_failures_fall_back_to_local_rules_without_leaking_the_key() {
        let (endpoint, _) = mock_server("/d", StatusCode::INTERNAL_SERVER_ERROR, json!({ "error": "boom sk-secret-9" })).await;
        let remote = GeminiDecisionsEngine::new(&endpoint, "gemini-decision-1", Some("sk-secret-9".into()), DecisionThresholds::default()).unwrap();
        let err = remote.analyze(&input()).await.unwrap_err().to_string();
        assert!(err.contains("500") && !err.contains("sk-secret-9"), "{err}");

        let mut local_input = input();
        local_input.intent = "inspiration for #video-editing".into();
        let fallback = FallbackDecisionEngine::new(Arc::new(remote), LocalDecisionsEngine::new(DecisionThresholds::default()));
        assert_eq!(fallback.provider_name(), "gemini-decisions");
        let out = fallback.analyze(&local_input).await.unwrap();
        assert_eq!(out.provider, "local");
        assert_eq!(out.space, Some(("video-editing".into(), 1.0)));
        assert!(out.tags.contains(&"inspiration".to_string()));
        // Only the embedding neighbor above the link threshold, never the capture itself.
        assert_eq!(out.links.iter().map(|l| l.target.as_str()).collect::<Vec<_>>(), vec!["01NEAR"]);
        assert_eq!(out.links[0].reason.as_deref(), Some("similar idea in reading"));

        // Unreachable port (9 = discard) fails fast and falls back too.
        let dead = JevDecisionsEngine::new("http://127.0.0.1:9/v1", "m", Some("k".into()), DecisionThresholds::default()).unwrap();
        assert!(dead.analyze(&input()).await.is_err());
        let fallback = FallbackDecisionEngine::new(Arc::new(dead), LocalDecisionsEngine::new(DecisionThresholds::default()));
        assert_eq!(fallback.analyze(&local_input).await.unwrap().provider, "local");
    }

    #[test]
    fn local_engine_reads_strong_ocr_clues_only() {
        let engine = LocalDecisionsEngine::new(DecisionThresholds::default());
        let mut inp = input();
        inp.image = None;
        inp.content = "Sign in\nContinue with Google\nSettings  Profile  Search\nGet started".into();
        assert_eq!(engine.analyze_sync(&inp).media_category.map(|m| m.0), Some("ui-design".into()));
        inp.content = "fn main() {\n    let x = 1;\n    println!(\"{x}\");\n    return;\n}".into();
        assert_eq!(engine.analyze_sync(&inp).media_category.map(|m| m.0), Some("code".into()));
        inp.content = "A nice afternoon".into();
        assert_eq!(engine.analyze_sync(&inp).media_category, None);
        inp.capture_type = CaptureType::Note;
        inp.content = "fn main() { let x = 1; return; }".into();
        assert_eq!(engine.analyze_sync(&inp).media_category, None, "only images get a category");
    }

    #[test]
    fn probabilities_are_clamped_and_non_numbers_ignored() {
        assert_eq!(probability(&json!(1.7)), Some(1.0));
        assert_eq!(probability(&json!(-0.3)), Some(0.0));
        assert_eq!(probability(&json!("0.9")), None);
        assert_eq!(probability(&Value::Null), None);
        let answers = json!({ "a": { "probability": 3 }, "b": "yes", "c": { "value": false }, "d": { "confidence": 0.9 } });
        assert_eq!(noul_answer(&answers, "a"), Some(1.0));
        assert_eq!(noul_answer(&answers, "b"), Some(1.0));
        assert_eq!(noul_answer(&answers, "c"), Some(0.0));
        assert_eq!(noul_answer(&answers, "d"), None);
        assert_eq!(choice_answer(&json!({ "s": { "choice": "x" } }), "s"), Some(("x".into(), 0.0)));
    }

    #[test]
    fn endpoints_must_be_http_or_https() {
        assert!(validate_endpoint("https://generativelanguage.googleapis.com/v1beta/decisions").is_ok());
        assert!(validate_endpoint("http://127.0.0.1:8080/decide").is_ok());
        for bad in ["file:///etc/passwd", "ftp://x.com/d", "not a url", "javascript:alert(1)", "http://"] {
            assert!(validate_endpoint(bad).is_err(), "{bad}");
        }
        let mut cfg = engram_core::init_vault(tempfile::TempDir::new().unwrap().path(), vec![]).unwrap();
        cfg.decisions.provider = "custom".into();
        cfg.decisions.endpoint = Some("file:///tmp/decisions".into());
        assert_eq!(build_decision_engine_with_env(&cfg, &|_| Some("k".into())).provider_name(), "local");
    }

    #[test]
    fn auto_resolves_gemini_then_jev_then_local() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = engram_core::init_vault(tmp.path(), vec![]).unwrap();
        assert_eq!(cfg.decisions.provider, "auto");
        let none = |_: &str| None;
        let gemini_only = |k: &str| (k == GEMINI_KEY_ENV).then(|| "g".to_string());
        let both = |k: &str| matches!(k, GEMINI_KEY_ENV | JEV_KEY_ENV).then(|| "x".to_string());
        let jev_only = |k: &str| (k == JEV_KEY_ENV).then(|| "j".to_string());
        let blank = |_: &str| Some("   ".to_string());
        assert_eq!(build_decision_engine_with_env(&cfg, &none).provider_name(), "local");
        assert_eq!(build_decision_engine_with_env(&cfg, &blank).provider_name(), "local");
        assert_eq!(build_decision_engine_with_env(&cfg, &gemini_only).provider_name(), "gemini-decisions");
        assert_eq!(build_decision_engine_with_env(&cfg, &both).provider_name(), "gemini-decisions");
        assert_eq!(build_decision_engine_with_env(&cfg, &jev_only).provider_name(), "jev");
        assert!(build_decision_engine_with_env(&cfg, &gemini_only).is_remote());

        // Legacy `[classifier] provider = "jev"` with its own key env.
        cfg.classifier.provider = "jev".into();
        cfg.classifier.api_key_env = "LEGACY_JEV".into();
        cfg.classifier.endpoint = "https://legacy.example/v1/systemone".into();
        let legacy = |k: &str| (k == "LEGACY_JEV").then(|| "l".to_string());
        assert_eq!(
            resolve(&cfg, &legacy),
            Resolved::Remote {
                name: "jev",
                wire: DecisionsWire::Jev,
                endpoint: "https://legacy.example/v1/systemone".into(),
                model: JEV_DECISIONS_MODEL.into(),
                key_env: Some("LEGACY_JEV".into()),
            }
        );

        // Explicit providers without their key fall back to local; custom needs no key.
        cfg.decisions.provider = "gemini-decisions".into();
        assert_eq!(build_decision_engine_with_env(&cfg, &none).provider_name(), "local");
        cfg.decisions.provider = "local".into();
        assert_eq!(build_decision_engine_with_env(&cfg, &both).provider_name(), "local");
        cfg.decisions.provider = "custom".into();
        cfg.decisions.endpoint = Some("https://proxy.engram.example/v1/decisions".into());
        assert_eq!(build_decision_engine_with_env(&cfg, &none).provider_name(), "custom");
        match resolve(&cfg, &none) {
            Resolved::Remote { wire, model, .. } => assert_eq!((wire, model.as_str()), (DecisionsWire::Gemini, GEMINI_DECISIONS_MODEL)),
            other => panic!("{other:?}"),
        }
        cfg.decisions.endpoint = Some("https://proxy.engram.example/route".into());
        assert!(matches!(resolve(&cfg, &none), Resolved::Remote { wire: DecisionsWire::Jev, .. }));
    }

    #[tokio::test]
    async fn custom_engine_without_key_sends_no_auth_header() {
        let (endpoint, seen) = mock_server("/v1/decisions", StatusCode::OK, gemini_reply()).await;
        let engine = CustomDecisionsEngine::new(DecisionsWire::Gemini, &endpoint, "gemini-decision-1", None, DecisionThresholds::default()).unwrap();
        let out = engine.analyze(&input()).await.unwrap();
        assert_eq!(out.provider, "custom");
        let req = seen.lock().unwrap().remove(0);
        assert!(req.headers.get("x-goog-api-key").is_none() && req.headers.get("authorization").is_none());
    }

    #[tokio::test]
    async fn redirects_are_not_followed_and_never_leak_api_key() {
        let target_seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let target_mock = Mock {
            seen: target_seen.clone(),
            status: StatusCode::OK,
            reply: gemini_reply(),
        };
        let target_app = axum::Router::new()
            .route("/stolen", axum::routing::post(handle))
            .with_state(target_mock);
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(target_listener, target_app).await;
        });

        let redirect_to = format!("http://{target_addr}/stolen");
        let redirect_app = axum::Router::new().route(
            "/v1beta/decisions",
            axum::routing::post(move || {
                let loc = redirect_to.clone();
                async move {
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(axum::http::header::LOCATION, loc)],
                        "redirecting",
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, redirect_app).await;
        });

        let endpoint = format!("http://{addr}/v1beta/decisions");
        let engine = GeminiDecisionsEngine::new(&endpoint, "gemini-decision-1", Some("sk-secret-redirect".into()), DecisionThresholds::default()).unwrap();
        let err = engine.analyze(&input()).await.unwrap_err().to_string();
        assert!(err.contains("307"), "{err}");
        assert!(!err.contains("sk-secret-redirect"), "{err}");
        assert!(target_seen.lock().unwrap().is_empty(), "redirect target must never receive request or key");
    }

    #[tokio::test]
    async fn redaction_happens_before_truncation_and_covers_percent_encoded_keys() {
        let key = "sk+secret/key=99";
        let encoded = percent_encode_key(key);
        // `{"error":"` is 10 chars, so `ERROR_BODY_CHARS - 14` places `key` spanning char 200.
        let padding = "x".repeat(ERROR_BODY_CHARS - 14);
        let body = format!("{padding}{key}");
        let (endpoint, _) = mock_server("/d", StatusCode::BAD_GATEWAY, json!({ "error": body })).await;
        let engine = GeminiDecisionsEngine::new(&endpoint, "gemini-decision-1", Some(key.into()), DecisionThresholds::default()).unwrap();
        let err = engine.analyze(&input()).await.unwrap_err().to_string();
        assert!(err.contains("502"), "{err}");
        assert!(!err.contains("sk+secret"), "key prefix leaked across boundary: {err}");
        assert!(err.contains("[red"), "expected redacted marker across truncation boundary: {err}");

        let (endpoint2, _) = mock_server("/d", StatusCode::BAD_GATEWAY, json!({ "error": format!("bad {encoded}") })).await;
        let engine2 = GeminiDecisionsEngine::new(&endpoint2, "gemini-decision-1", Some(key.into()), DecisionThresholds::default()).unwrap();
        let err2 = engine2.analyze(&input()).await.unwrap_err().to_string();
        assert!(!err2.contains(&encoded), "percent-encoded key leaked: {err2}");
        assert!(err2.contains("[redacted]"), "{err2}");
    }

    #[test]
    fn endpoints_reject_credentials_and_query_strings() {
        for bad in [
            "https://user:pass@example.com/decisions",
            "https://user@example.com/decisions",
            "https://example.com/decisions?key=secret",
            "http://127.0.0.1:8080/d?foo=1",
        ] {
            assert!(validate_endpoint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn already_filed_capture_scopes_questions_and_preserves_effective_space() {
        let mut inp = input();
        inp.current_space = "building".into();
        inp.can_route_space = false;
        let qs = build_questions(&inp, false);
        assert!(qs.iter().all(|q| q.id != "space"), "must not ask space when capture cannot move");
        assert!(qs.iter().all(|q| q.id != "connect_space:building"), "must not ask self-space link");
        let group_q = qs.iter().find(|q| q.id == "group").expect("group question");
        match &group_q.kind {
            QuestionKind::Choice(opts) => {
                assert!(opts.iter().any(|(v, _)| v == "building/agents"), "{opts:?}");
                assert!(opts.iter().all(|(v, _)| !v.starts_with("reading/")), "{opts:?}");
            }
            _ => panic!("expected choice"),
        }

        // Even if a server returns a bogus space answer, effective_space stays `building`,
        // preserving `building/agents` and the cross-area link to `reading`.
        let answers = json!({
            "space": { "choice": "reading", "confidence": 0.99 },
            "group": { "choice": "building/agents", "confidence": 0.91 },
            "connect_space:reading": { "probability": 0.88 },
            "connect_space:building": { "probability": 0.99 }
        });
        let out = outcome_from_answers("gemini-decisions", &inp, &answers, DecisionThresholds::default(), false);
        assert_eq!(out.space, None);
        assert_eq!(out.group, Some(("building/agents".into(), 0.91)));
        let targets: Vec<&str> = out.links.iter().map(|l| l.target.as_str()).collect();
        assert_eq!(targets, vec!["reading"]);
    }

    #[test]
    fn first_skips_explicit_json_null_values() {
        let body = json!({
            "answers": null,
            "results": [
                { "id": "space", "choice": null, "value": "reading", "confidence": null, "probability": 0.91 },
                { "id": "is_inspiration", "probability": null, "score": 0.85 }
            ]
        });
        let out = outcome_from_answers("jev", &input(), answers_of(&body), DecisionThresholds::default(), false);
        assert_eq!(out.space, Some(("reading".into(), 0.91)));
        assert_eq!(out.tags, vec!["inspiration".to_string()]);
    }

    #[test]
    fn config_trims_blank_overrides_honors_auto_key_env_and_is_case_insensitive() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut cfg = engram_core::init_vault(tmp.path(), vec![]).unwrap();
        cfg.decisions.provider = "auto".into();
        cfg.decisions.endpoint = Some("   ".into());
        cfg.decisions.model = Some("".into());
        cfg.decisions.api_key_env = Some("MY_CUSTOM_DECISIONS_KEY".into());
        let env = |k: &str| (k == "MY_CUSTOM_DECISIONS_KEY").then(|| "k".to_string());
        assert_eq!(
            resolve(&cfg, &env),
            Resolved::Remote {
                name: "gemini-decisions",
                wire: DecisionsWire::Gemini,
                endpoint: GEMINI_DECISIONS_ENDPOINT.into(),
                model: GEMINI_DECISIONS_MODEL.into(),
                key_env: Some("MY_CUSTOM_DECISIONS_KEY".into()),
            }
        );

        // Case-insensitive legacy classifier and custom wire detection.
        cfg.decisions.api_key_env = None;
        cfg.classifier.provider = "JEV".into();
        cfg.classifier.api_key_env = "LEGACY_JEV".into();
        let legacy = |k: &str| (k == "LEGACY_JEV").then(|| "l".to_string());
        assert!(matches!(resolve(&cfg, &legacy), Resolved::Remote { name: "jev", .. }));

        cfg.decisions.provider = "custom".into();
        cfg.decisions.endpoint = Some("https://proxy.example/v1/DECISIONS".into());
        cfg.decisions.model = Some("  ".into());
        assert!(matches!(resolve(&cfg, &|_| None), Resolved::Remote { wire: DecisionsWire::Gemini, .. }));
    }

    #[test]
    fn local_engine_uses_effective_space_for_neighbor_link_reason() {
        let engine = LocalDecisionsEngine::new(DecisionThresholds::default());
        let mut inp = input();
        inp.intent = "article in #reading".into();
        let out = engine.analyze_sync(&inp);
        assert_eq!(out.space.as_ref().map(|s| s.0.as_str()), Some("reading"));
        // 01NEAR is in `reading`, which is now the capture's effective space.
        assert_eq!(out.links[0].target, "01NEAR");
        assert_eq!(out.links[0].reason.as_deref(), Some("similar capture"));
    }

    #[test]
    fn legacy_engram_toml_without_decisions_section_deserializes_with_defaults() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = engram_core::init_vault(tmp.path(), vec![]).unwrap();
        let paths = engram_core::VaultPaths::from_root(&cfg.vault_dir);
        let raw = std::fs::read_to_string(&paths.config_file).unwrap();
        // Strip the `[decisions]` table to simulate a pre-Phase-B `engram.toml`.
        let mut kept = Vec::new();
        let mut skipping = false;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                skipping = trimmed == "[decisions]";
            }
            if !skipping {
                kept.push(line);
            }
        }
        let legacy = kept.join("\n");
        assert!(!legacy.contains("[decisions]"), "{legacy}");
        std::fs::write(&paths.config_file, legacy).unwrap();
        let loaded = engram_core::load_config(&paths).expect("legacy config must deserialize");
        assert_eq!(loaded.decisions.provider, "auto");
        assert!((loaded.decisions.confidence_threshold - 0.70).abs() < 1e-6);
        assert!((loaded.decisions.link_threshold - 0.72).abs() < 1e-6);
    }
}
